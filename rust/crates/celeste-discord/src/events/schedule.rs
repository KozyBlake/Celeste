//! The daily moderation reports, posted at the time of day set with
//! `/config-set`.
//!
//! The commands saved the time and answered with it, and nothing ever read
//! it. Each report goes to the channel set for its event type.

use std::collections::HashMap;
use std::sync::Arc;

use celeste_core::settings::registry::RegistryStringValued;
use celeste_core::settings::Settings;
use chrono::{DateTime, Duration, NaiveTime, TimeZone, Utc};
use serenity::builder::CreateMessage;
use serenity::model::id::ChannelId;

use crate::commands::moderation_reports::{self, Report, Sources};
use crate::data::{DiscordConfigStore, SharedHttp, SharedState, SharedVrChatClient};

/// One of the two reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Daily {
    Summary,
    Outstanding,
}

impl Daily {
    /// The event type whose channel it is posted to.
    pub(crate) fn event_type(self) -> &'static str {
        match self {
            Daily::Summary => "groupex.periodic.mod_summary",
            Daily::Outstanding => "groupex.outstanding.mod",
        }
    }

    /// When it is next due, and the time and time zone that was set.
    fn settings(self, settings: &Settings) -> (&RegistryStringValued<DateTime<Utc>>, &RegistryStringValued<String>) {
        match self {
            Daily::Summary => (&settings.next_mod_summary, &settings.mod_summary_time),
            Daily::Outstanding => (&settings.next_outstanding_mod, &settings.outstanding_mod_time),
        }
    }

    pub(crate) fn channel(self, config: &DiscordConfigStore) -> Option<ChannelId> {
        config.map_value("auditExType2channelSf", self.event_type()).and_then(crate::data::snowflake).map(ChannelId::new)
    }

    /// Sets the time of day it is posted at. Returns when that first is.
    pub(crate) fn set(self, settings: &Settings, time: &str, zone: &str) -> Result<DateTime<Utc>, String> {
        let next = next_time(time, zone, Utc::now())?;
        let (due, at) = self.settings(settings);
        at.set(Some(format!("{} {}", time.trim(), zone.trim())));
        due.set(Some(next));
        Ok(next)
    }

    /// Whether it is due at `now`.
    fn is_due(self, settings: &Settings, now: DateTime<Utc>) -> bool {
        let Some(when) = self.settings(settings).0.get_or_null() else { return false };
        // Never that far off, unless the clock was ahead when it was set. It
        // would be as long before there was a report again.
        if when > now + Duration::days(3) {
            self.move_on(settings, now);
            return false;
        }
        when <= now
    }

    /// Makes it due the next time it is that time of day after `now`.
    fn move_on(self, settings: &Settings, now: DateTime<Utc>) {
        let (due, at) = self.settings(settings);
        // By the time of day, so it stays put when the clocks change. One set
        // with an older version has only the moment.
        let next = at.get_or_null().and_then(|at| {
            let (time, zone) = at.split_once(' ')?;
            next_time(time, zone, now).ok()
        });
        let next = next.unwrap_or_else(|| {
            let when = due.get_or_null().unwrap_or(now);
            let near = when - Duration::days((when - now).num_days());
            if near > now { near } else { near + Duration::days(1) }
        });
        due.set(Some(next));
    }
}

/// When it is next `time` in `zone`, a name such as `Europe/Paris` or an
/// offset such as `+02:00`.
fn next_time(time: &str, zone: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    let (time, zone) = (time.trim(), zone.trim());
    let at = NaiveTime::parse_from_str(time, "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(time, "%H:%M:%S"))
        .map_err(|_| format!("Invalid time of day `{time}`"))?;
    if let Ok(zone) = zone.parse::<chrono_tz::Tz>() {
        return Ok(next_in(&zone, at, now));
    }
    parse_fixed_offset(zone)
        .map(|offset| next_in(&offset, at, now))
        .ok_or_else(|| format!("Invalid time zone/offset `{zone}`"))
}

fn next_in<T: TimeZone>(zone: &T, time: NaiveTime, now: DateTime<Utc>) -> DateTime<Utc> {
    let today = now.with_timezone(zone).date_naive();
    (0..3)
        .filter_map(|days| {
            let local = (today + Duration::days(days)).and_time(time);
            // When the clocks go forward an hour is missing; an hour later
            // that day will do.
            let there = zone.from_local_datetime(&local).earliest();
            there.or_else(|| zone.from_local_datetime(&(local + Duration::hours(1))).earliest())
        })
        .map(|there| there.with_timezone(&Utc))
        .find(|there| *there > now)
        .unwrap_or(now + Duration::days(1))
}

fn parse_fixed_offset(value: &str) -> Option<chrono::FixedOffset> {
    let sign = match value.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (hours, minutes) = value[1..].split_once(':')?;
    let hours: i32 = hours.parse().ok()?;
    let minutes: i32 = minutes.parse().ok()?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    chrono::FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60))
}

pub struct Schedule {
    vrchat: SharedVrChatClient,
    http: SharedHttp,
    config: Arc<DiscordConfigStore>,
    settings: Arc<Settings>,
    data: Arc<celeste_core::data::CelesteData>,
    staff: Arc<celeste_core::staff_list::StaffList>,
    secret_staff: Arc<celeste_core::staff_list::StaffList>,
}

impl Schedule {
    pub fn new(shared: &SharedState) -> Self {
        Schedule {
            vrchat: shared.vrchat_client.clone(),
            http: shared.http.clone(),
            config: shared.discord_config.clone(),
            settings: shared.settings.clone(),
            data: shared.celeste_data.clone(),
            staff: shared.staff_list.clone(),
            secret_staff: shared.secret_staff_list.clone(),
        }
    }

    /// Posts what is due. One that was missed while Celeste was closed, or
    /// that VRChat or Discord didn't answer for, is posted once when it can be.
    pub async fn run(self) {
        const TRY_AGAIN: std::time::Duration = std::time::Duration::from_secs(5 * 60);
        let mut failed: HashMap<Daily, std::time::Instant> = HashMap::new();
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            for daily in [Daily::Summary, Daily::Outstanding] {
                if failed.get(&daily).is_some_and(|at| at.elapsed() < TRY_AGAIN) {
                    continue;
                }
                if let Err(error) = self.post_if_due(daily).await {
                    tracing::warn!("Could not post the daily report \"{}\": {error}", daily.event_type());
                    failed.insert(daily, std::time::Instant::now());
                }
            }
        }
    }

    async fn post_if_due(&self, daily: Daily) -> Result<(), String> {
        let Some(channel) = daily.channel(&self.config) else { return Ok(()) };
        // Not signed in or connected yet: it stays due until both are there.
        let (Some(client), Some(http)) = (self.vrchat.read().await.clone(), self.http.read().await.clone()) else {
            return Ok(());
        };
        let group_id = self.settings.store.get_string(celeste_vrchat::client::GROUP_ID_KEY);
        let Some(group_id) = group_id.filter(|id| !id.trim().is_empty()) else { return Ok(()) };
        let end = client.now();
        if !daily.is_due(&self.settings, end) {
            return Ok(());
        }
        if daily == Daily::Outstanding && moderation_reports::nothing_watched(&self.settings) {
            daily.move_on(&self.settings, end);
            return Ok(());
        }
        let sources = Sources {
            client,
            group_id,
            data: self.data.clone(),
            settings: self.settings.clone(),
            staff: self.staff.clone(),
            secret_staff: self.secret_staff.clone(),
        };
        let Report { header, pages } = match daily {
            Daily::Summary => moderation_reports::summary(&sources, end - Duration::hours(24), end).await?,
            Daily::Outstanding => {
                let start = end - moderation_reports::outstanding_period(&self.settings);
                moderation_reports::outstanding(&sources, start, end).await?
            }
        };
        let posted = channel.send_message(&http, CreateMessage::new().embed(header)).await;
        // It stays due while Discord may take it later. After the first
        // message it doesn't, or that would be posted again.
        if !posted.as_ref().is_err_and(super::audit_poller::is_transient) {
            daily.move_on(&self.settings, end);
        }
        let header = posted.map_err(|error| error.to_string())?;
        let pages = match daily {
            Daily::Summary => moderation_reports::post_summary_pages(&http, channel, pages).await,
            Daily::Outstanding => moderation_reports::post_outstanding_pages(&http, &header, pages, end).await,
        };
        pages.map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    #[test]
    fn the_next_time_is_later_today_or_tomorrow() {
        let now = at("2026-12-24T12:00:00Z");
        assert_eq!(next_time("13:30", "UTC", now).unwrap(), at("2026-12-24T13:30:00Z"));
        assert_eq!(next_time("09:00", "UTC", now).unwrap(), at("2026-12-25T09:00:00Z"));
        assert_eq!(next_time("09:00", "America/New_York", now).unwrap(), at("2026-12-24T14:00:00Z"));
        assert_eq!(next_time("14:00:30", "+02:00", now).unwrap(), at("2026-12-24T12:00:30Z"));
        assert!(next_time("25:00", "UTC", now).is_err() && next_time("09:00", "Mars", now).is_err());
        // The hour New York skips on the day the clocks go forward.
        assert_eq!(next_time("02:30", "America/New_York", at("2026-03-08T01:00:00Z")).unwrap(), at("2026-03-08T07:30:00Z"));
    }

    #[test]
    fn a_report_comes_due_once_a_day_at_the_same_time_all_year() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::open(dir.path());
        // What the clock does, as if every post went through.
        let take = |daily: Daily, now| {
            let due = daily.is_due(&settings, now);
            if due {
                daily.move_on(&settings, now);
            }
            due
        };
        assert!(!take(Daily::Summary, Utc::now()), "never set");
        let first = Daily::Summary.set(&settings, "09:00", "America/New_York").unwrap();
        assert!(first > Utc::now() && first <= Utc::now() + Duration::days(1));

        settings.next_mod_summary.set(Some(at("2026-10-31T13:00:00Z")));
        assert!(!take(Daily::Summary, at("2026-10-31T12:59:00Z")));
        assert!(take(Daily::Summary, at("2026-10-31T13:00:10Z")));
        assert!(!take(Daily::Summary, at("2026-10-31T13:00:40Z")));
        // The clocks went back that night.
        assert_eq!(settings.next_mod_summary.get_or_null(), Some(at("2026-11-01T14:00:00Z")));
        // Closed for a week: once, not seven times.
        assert!(take(Daily::Summary, at("2026-11-08T20:00:00Z")));
        assert_eq!(settings.next_mod_summary.get_or_null(), Some(at("2026-11-09T14:00:00Z")));
        assert!(!take(Daily::Outstanding, Utc::now()));
    }

    /// Once it had been due while this PC's clock was 400 days ahead, the
    /// next report was 400 days away.
    #[test]
    fn a_time_set_while_the_clock_was_ahead_is_put_right() {
        let now = at("2026-12-24T12:00:00Z");
        for (set, next) in [(Some("20:00 UTC"), "2026-12-24T20:00:00Z"), (None, "2026-12-25T11:00:00Z")] {
            let dir = tempfile::tempdir().unwrap();
            let settings = Settings::open(dir.path());
            settings.mod_summary_time.set(set.map(str::to_string));
            settings.next_mod_summary.set(Some(at("2028-01-28T11:00:00Z")));
            assert!(!Daily::Summary.is_due(&settings, now));
            assert_eq!(settings.next_mod_summary.get_or_null(), Some(at(next)));
            assert!(Daily::Summary.is_due(&settings, at(next)));
            // Still due, for as long as it isn't posted.
            assert!(Daily::Summary.is_due(&settings, at(next) + Duration::hours(30)));
        }
    }

    /// Half a report had zeros for what couldn't be read, like a quiet day.
    #[tokio::test]
    async fn a_report_is_not_made_from_half_an_answer() {
        use wiremock::matchers::query_param_contains;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        for (moderation, membership, made) in [(200, 200, true), (500, 200, false), (200, 500, false)] {
            let server = MockServer::start().await;
            let answer = |status| {
                ResponseTemplate::new(status).set_body_json(serde_json::json!({"results": [], "totalCount": 0, "hasNext": false}))
            };
            Mock::given(query_param_contains("eventTypes", "group.instance.warn")).respond_with(answer(moderation)).mount(&server).await;
            Mock::given(query_param_contains("eventTypes", "group.member.join")).respond_with(answer(membership)).mount(&server).await;
            let dir = tempfile::tempdir().unwrap();
            let staff = |file| Arc::new(celeste_core::staff_list::StaffList::open(dir.path(), file));
            let sources = Sources {
                client: Arc::new(celeste_vrchat::client::VrChatClient::with_base_url(&server.uri()).unwrap()),
                group_id: "grp_1".to_string(),
                data: Arc::new(celeste_core::data::CelesteData::open(dir.path())),
                settings: Arc::new(Settings::open(dir.path())),
                staff: staff("staff.json"),
                secret_staff: staff("secret.json"),
            };
            let now = Utc::now();
            let report = moderation_reports::summary(&sources, now - Duration::hours(24), now).await;
            assert_eq!(report.is_ok(), made, "{:?}", report.err());
        }
    }
}
