//! Multi-provider VRCX-compatible avatar search.
//!
//! This is the Rust counterpart of Java's `AvatarSearch`: providers are
//! queried with the VRCX `?n=&search=` contract, recent successful results
//! are cached, and failing providers are temporarily backed off so one dead
//! service cannot make every Discord command slow.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use tokio::sync::Mutex;

pub const SEARCH_N: u32 = 5_000;
/// How many searches' results are kept. Each can hold thousands of
/// avatars, and every distinct avatar name seen in a lobby is a new search,
/// so an unbounded cache grew for as long as Celeste stayed open.
const CACHE_ENTRIES: usize = 64;
/// The most a provider's reply may be. Five thousand results come to a few
/// megabytes; a reply far past that is broken or hostile, and reading it
/// whole into memory is what it would be counting on.
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
pub const BUILTIN_PROVIDERS: [&str; 5] = [
    "https://api.avtrdb.com/v2/avatar/search/vrcx",
    "https://vrcavatarsearch.nekosunevr.co.uk/vrcx_search",
    "https://vrcx.vrcdb.com/avatars/Avatar/VRCX",
    "https://paw-api.amelia.fun/vrcx_search",
    "https://avtr.fumikoecho.net/api/integrations/avatars/vrcx",
];

/// A readable name for each built-in provider, so the settings UI can offer
/// them as named databases to pick from rather than a column of URLs to
/// curate by hand. The name is the service's host, which is what a
/// moderator comparing coverage would actually recognise — not a brand name
/// invented here.
///
/// `None` for anything the user added themselves: a custom endpoint has no
/// name we can honestly give it, so the UI shows the URL for those.
pub fn provider_name(url: &str) -> Option<&'static str> {
    let url = url.to_ascii_lowercase();
    let host = |needle: &str| url.contains(needle);
    if host("avtrdb.com") {
        Some("avtrDB")
    } else if host("nekosunevr.co.uk") {
        Some("NekoSuneVR")
    } else if host("vrcdb.com") {
        Some("VRCDB")
    } else if host("amelia.fun") {
        Some("Amelia PAW")
    } else if host("fumikoecho.net") {
        Some("Fumiko Echo")
    } else {
        None
    }
}

/// The host of `url`, for showing underneath a provider's name. Falls back
/// to the whole string when it doesn't parse as a URL, which is better than
/// showing nothing.
pub fn provider_host(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AvatarPerformance {
    pub pc_rating: Option<String>,
    pub android_rating: Option<String>,
    pub ios_rating: Option<String>,
    pub has_impostor: bool,
    pub has_security_variant: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VrcxAvatar {
    pub id: String,
    pub name: Option<String>,
    pub author_id: Option<String>,
    pub author_name: Option<String>,
    pub description: Option<String>,
    pub image_url: Option<String>,
    pub thumbnail_image_url: Option<String>,
    pub release_status: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub performance: Option<AvatarPerformance>,
}

#[derive(Debug, Clone)]
struct FailureState {
    streak: u32,
    blocked_until: Instant,
}

type CacheKey = (String, u32, String);

#[derive(Default)]
struct SearchState {
    cache: HashMap<CacheKey, Arc<Vec<VrcxAvatar>>>,
    /// Cache keys oldest first, for dropping the oldest when full.
    cache_order: VecDeque<CacheKey>,
    failures: HashMap<String, FailureState>,
}

impl SearchState {
    fn remember(&mut self, key: CacheKey, results: Arc<Vec<VrcxAvatar>>) {
        if self.cache.insert(key.clone(), results).is_none() {
            self.cache_order.push_back(key);
        }
        while self.cache_order.len() > CACHE_ENTRIES {
            if let Some(oldest) = self.cache_order.pop_front() {
                self.cache.remove(&oldest);
            }
        }
    }
}

/// The back-off after another failure. The streak carries on from the last
/// one: a provider that fails again on its first try after a back-off is
/// still failing, so it waits longer each time, up to two hours.
fn next_failure(previous: Option<&FailureState>, base: Duration, now: Instant) -> FailureState {
    let streak = previous.map_or(0, |failure| failure.streak).saturating_add(1);
    let shift = streak.saturating_sub(1).min(6);
    let backoff = base
        .saturating_mul(1u32 << shift)
        .min(Duration::from_secs(2 * 60 * 60));
    FailureState {
        streak,
        blocked_until: now + backoff,
    }
}

/// What the avatar databases found between them.
#[derive(Debug, Default)]
pub struct AvatarAnswers {
    pub avatars: Vec<VrcxAvatar>,
    pub answered: usize,
    /// How many gave no answer, so that nothing found says nothing.
    pub silent: usize,
}

pub struct AvatarSearch {
    client: reqwest::Client,
    state: Mutex<SearchState>,
}

impl Default for AvatarSearch {
    fn default() -> Self {
        let client = reqwest::Client::builder()
            // The shared identity, not a string of its own. These providers
            // are small, often one-person services, and a client they
            // cannot place is one they block rather than ask about. Its own
            // string named no repository, no address and no person, and
            // differed from the one every other request sends, so nothing
            // they saw here could be matched to anything.
            .user_agent(celeste_core::identity::user_agent())
            .timeout(Duration::from_secs(30))
            .build()
            .expect("valid avatar-search HTTP client");
        Self {
            client,
            state: Mutex::new(SearchState::default()),
        }
    }
}

impl AvatarSearch {
    /// Forget cached results and provider back-offs after the provider list
    /// changes so the new selection takes effect on the next lookup.
    pub async fn clear_provider_state(&self) {
        let mut state = self.state.lock().await;
        state.cache.clear();
        state.cache_order.clear();
        state.failures.clear();
    }

    /// Read-only provider back-off snapshot for the desktop diagnostics
    /// window. `None` means a lookup currently owns the state lock; opening
    /// diagnostics never waits on or delays a network request.
    pub fn provider_backoffs(&self) -> Option<HashMap<String, u64>> {
        let state = self.state.try_lock().ok()?;
        let now = Instant::now();
        Some(state.failures.iter().map(|(provider, failure)| {
            (provider.clone(), failure.blocked_until.saturating_duration_since(now).as_secs())
        }).collect())
    }

    pub async fn search_all(&self, providers: &[String], search: &str) -> AvatarAnswers {
        let mut all = AvatarAnswers::default();
        for provider in providers {
            // The owner explicitly excluded World Balancer. Filter at the
            // request boundary as well as removing it from defaults so a
            // settings.json carried over from Java/older Rust cannot keep
            // querying it silently.
            if is_world_balancer(provider) {
                continue;
            }
            match self.search_cached(provider, SEARCH_N, search).await {
                Some(results) => {
                    all.answered += 1;
                    all.avatars.extend(results.iter().cloned());
                }
                None => all.silent += 1,
            }
        }
        all
    }

    async fn search_cached(
        &self,
        provider: &str,
        n: u32,
        search: &str,
    ) -> Option<Arc<Vec<VrcxAvatar>>> {
        if !celeste_core::misc_utils::is_encrypted_or_local_url(provider) {
            // Said once per provider, not on every lookup.
            static WARNED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
            let mut warned = WARNED.lock().unwrap_or_else(|e| e.into_inner());
            if !warned.iter().any(|seen| seen == provider) {
                warned.push(provider.to_string());
                tracing::warn!(
                    provider,
                    "Skipping this avatar search provider: it is not an https:// address, and a plain http answer can be altered on the way"
                );
            }
            return None;
        }
        let key = (provider.to_string(), n, search.to_string());
        {
            let state = self.state.lock().await;
            if let Some(cached) = state.cache.get(&key) {
                return Some(Arc::clone(cached));
            }
            if let Some(failure) = state.failures.get(provider) {
                if failure.blocked_until > Instant::now() {
                    return None;
                }
            }
            // The failure record stays until a search succeeds. Removing it
            // here, before the retry, reset the streak every time, so a dead
            // provider never waited longer than its first back-off.
        }

        let result = self.fetch(provider, n, search).await;
        let mut state = self.state.lock().await;
        match result {
            Ok(results) => {
                if state.failures.remove(provider).is_some() {
                    tracing::info!(provider, "Avatar search provider recovered");
                }
                let results = Arc::new(results);
                state.remember(key, Arc::clone(&results));
                Some(results)
            }
            Err(error) => {
                let now = Instant::now();
                let failure = next_failure(state.failures.get(provider), error.base_backoff(), now);
                let streak = failure.streak;
                let backoff = failure.blocked_until.saturating_duration_since(now);
                state.failures.insert(provider.to_string(), failure);
                if streak == 1 || streak == 3 {
                    tracing::warn!(provider, streak, backoff_seconds = backoff.as_secs(), error = %error, "Avatar search provider unavailable");
                } else {
                    tracing::debug!(provider, streak, error = %error, "Avatar search provider unavailable");
                }
                None
            }
        }
    }

    async fn fetch(
        &self,
        provider: &str,
        n: u32,
        search: &str,
    ) -> Result<Vec<VrcxAvatar>, SearchError> {
        let response = self
            .client
            .get(provider)
            .query(&[("n", n.to_string()), ("search", search.to_string())])
            .send()
            .await
            .map_err(SearchError::Network)?;
        let status = response.status();
        if !status.is_success() {
            return Err(SearchError::Http(status.as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return Err(SearchError::Shape("reply too large"));
        }
        // Read in pieces with a ceiling, since a declared length can be
        // missing or false.
        let mut response = response;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(SearchError::Network)? {
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(SearchError::Shape("reply too large"));
            }
            body.extend_from_slice(&chunk);
        }
        let json = serde_json::from_slice::<Value>(&body).map_err(SearchError::Malformed)?;
        parse_vrcx_results(&json).map_err(SearchError::Shape)
    }
}

fn is_world_balancer(provider: &str) -> bool {
    provider
        .split_once("://")
        .map_or(provider, |(_, rest)| rest)
        .split('/')
        .next()
        .is_some_and(|host| {
            let host = host.trim_end_matches('.').to_ascii_lowercase();
            host == "worldbalancer.com" || host.ends_with(".worldbalancer.com")
        })
}

#[derive(Debug, thiserror::Error)]
enum SearchError {
    #[error("network error: {0}")]
    Network(reqwest::Error),
    #[error("HTTP {0}")]
    Http(u16),
    #[error("malformed JSON: {0}")]
    Malformed(serde_json::Error),
    #[error("{0}")]
    Shape(&'static str),
}

impl SearchError {
    fn base_backoff(&self) -> Duration {
        match self {
            Self::Http(429) | Self::Malformed(_) | Self::Shape(_) => Duration::from_secs(5 * 60),
            Self::Http(code) if (400..500).contains(code) => Duration::from_secs(30 * 60),
            Self::Http(code) if *code >= 500 => Duration::from_secs(5 * 60),
            Self::Network(error) if error.is_timeout() => Duration::from_secs(45),
            // Most likely this end: a dropped connection fails every
            // provider at once, and is usually back within the minute.
            Self::Network(_) => Duration::from_secs(60),
            Self::Http(_) => Duration::from_secs(45),
        }
    }
}

pub fn parse_vrcx_results(json: &Value) -> Result<Vec<VrcxAvatar>, &'static str> {
    let array = match json {
        Value::Array(array) => array,
        Value::Object(object) => ["avatars", "results", "data", "items", "records"]
            .iter()
            .find_map(|key| object.get(*key).and_then(Value::as_array))
            .ok_or("unrecognized avatar search response shape")?,
        _ => return Err("unrecognized avatar search response shape"),
    };
    Ok(array
        .iter()
        .filter_map(Value::as_object)
        .filter_map(parse_avatar)
        .collect())
}

/// Whether a provider's id is shaped like a VRChat id. Providers are third
/// parties, and their ids go into links and API requests; anything else
/// could close a link early and open one of its own.
fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn parse_avatar(entry: &Map<String, Value>) -> Option<VrcxAvatar> {
    let id = find_string(entry, &["id", "avatarid", "vrcid"]).filter(|id| plain_id(id))?;
    let nested_author = find_value(entry, &["author", "user"]).and_then(Value::as_object);
    let author_id = find_string(entry, &["userid", "authorid"])
        .or_else(|| nested_author.and_then(|a| find_string(a, &["id", "vrcid", "userid", "authorid"])))
        .filter(|id| plain_id(id));
    let author_name = find_string(
        entry,
        &[
            "username",
            "userdisplay",
            "userdisplayname",
            "authorname",
            "authordisplay",
            "authordisplayname",
        ],
    )
    .or_else(|| {
        nested_author.and_then(|a| {
            find_string(
                a,
                &[
                    "name",
                    "display",
                    "displayname",
                    "username",
                    "userdisplay",
                    "userdisplayname",
                    "authorname",
                    "authordisplay",
                    "authordisplayname",
                ],
            )
        })
    });
    let performance = find_value(
        entry,
        &["performance", "perf", "avatarperformance", "avatarperf"],
    )
    .and_then(Value::as_object)
    .map(parse_performance);
    Some(VrcxAvatar {
        id,
        name: find_string(
            entry,
            &[
                "name",
                "display",
                "displayname",
                "avatarname",
                "avatardisplay",
                "avatardisplayname",
            ],
        ),
        author_id,
        author_name,
        description: find_string(
            entry,
            &["desc", "description", "avatardesc", "avatardescription"],
        ),
        image_url: find_string(
            entry,
            &["image", "imageurl", "avatarimage", "avatarimageurl"],
        ),
        thumbnail_image_url: find_string(
            entry,
            &[
                "thumbnail",
                "thumbnailimage",
                "thumbnailurl",
                "thumbnailimageurl",
                "avatarthumbnail",
                "avatarthumbnailimage",
                "avatarthumbnailurl",
                "avatarthumbnailimageurl",
            ],
        ),
        release_status: find_string(
            entry,
            &[
                "release",
                "status",
                "releasestatus",
                "avatarrelease",
                "avatarstatus",
                "avatarreleasestatus",
            ],
        ),
        created_at: find_string(
            entry,
            &["created", "createdat", "avatarcreated", "avatarcreatedat"],
        ),
        updated_at: find_string(
            entry,
            &["updated", "updatedat", "avatarupdated", "avatarupdatedat"],
        ),
        performance,
    })
}

fn parse_performance(entry: &Map<String, Value>) -> AvatarPerformance {
    AvatarPerformance {
        pc_rating: find_string(entry, &["pc", "pcrating"]),
        android_rating: find_string(entry, &["android", "androidrating", "quest", "questrating"]),
        ios_rating: find_string(entry, &["ios", "iosrating"]),
        has_impostor: find_bool(entry, &["hasimpostor", "impostor"]).unwrap_or(false),
        has_security_variant: find_bool(
            entry,
            &[
                "hassecurityvariant",
                "securityvariant",
                "hassecurity",
                "security",
            ],
        ),
    }
}

fn normalized(key: &str) -> String {
    key.to_ascii_lowercase().replace('_', "")
}

fn find_value<'a>(entry: &'a Map<String, Value>, aliases: &[&str]) -> Option<&'a Value> {
    entry
        .iter()
        .find(|(key, _)| aliases.contains(&normalized(key).as_str()))
        .map(|(_, value)| value)
}

fn find_string(entry: &Map<String, Value>, aliases: &[&str]) -> Option<String> {
    find_value(entry, aliases).and_then(|value| match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    })
}

fn find_bool(entry: &Map<String, Value>, aliases: &[&str]) -> Option<bool> {
    find_value(entry, aliases).and_then(|value| match value {
        Value::Bool(value) => Some(*value),
        Value::String(value)
            if value.eq_ignore_ascii_case("null") || value.eq_ignore_ascii_case("none") =>
        {
            None
        }
        Value::String(value) => Some(!value.is_empty() && !value.eq_ignore_ascii_case("false")),
        _ => None,
    })
}


/// Adapts this searcher to the event listener's
/// [`celeste_events::AvatarSearch`], so the player table's avatar status can
/// resolve through the same providers, cache and back-off the Discord
/// commands use — rather than a second client with its own cache hammering
/// the same services.
///
/// The provider list is read per search from the same settings the
/// `/vrchat-search avatar` command reads, so enabling or editing custom
/// providers takes effect without a restart.
pub struct ListenerAvatarSearch {
    search: Arc<AvatarSearch>,
    settings: Arc<celeste_core::settings::Settings>,
}

impl ListenerAvatarSearch {
    pub fn new(search: Arc<AvatarSearch>, settings: Arc<celeste_core::settings::Settings>) -> Self {
        ListenerAvatarSearch { search, settings }
    }

    fn providers(&self) -> Vec<String> {
        if self.settings.avatar_search_providers_enabled.get() {
            self.settings
                .avatar_search_providers
                .get()
                .into_iter()
                // Same exclusion the command applies.
                .filter(|url| !url.to_ascii_lowercase().contains("api.avatarrecovery.com"))
                .collect()
        } else {
            BUILTIN_PROVIDERS.iter().map(|url| (*url).to_string()).collect()
        }
    }
}

#[async_trait::async_trait]
impl celeste_events::AvatarSearch for ListenerAvatarSearch {
    async fn search_by_name(&self, avatar_display_name: &str) -> Vec<celeste_events::SearchedAvatar> {
        if !celeste_core::features::avatar_search_enabled() {
            return Vec::new();
        }
        self.search
            .search_all(&self.providers(), avatar_display_name)
            .await
            .avatars
            .into_iter()
            // Java filters to exact name equality before treating a result
            // as identification.
            .filter(|avatar| avatar.name.as_deref() == Some(avatar_display_name))
            .map(|avatar| celeste_events::SearchedAvatar {
                id: avatar.id,
                name: avatar.name,
                performance_rating: avatar
                    .performance
                    .as_ref()
                    .and_then(|performance| performance.pc_rating.clone().or_else(|| performance.android_rating.clone())),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// RUSTSEC-2026-0650: about 10 KB of this overflowed the stack, which
    /// ends the whole program. Going back to an older serde_json crashes here.
    #[test]
    fn a_crafted_answer_does_not_end_the_program() {
        let mut answer = "1".to_string();
        for _ in 0..16 {
            let nested = format!("{}{answer}{}", "[".repeat(120), "]".repeat(120));
            let text = nested.replace('\\', "\\u005c").replace('"', "\\u0022");
            answer = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
        }
        let _ = serde_json::from_slice::<Value>(answer.as_bytes());
    }

    #[test]
    fn a_provider_that_keeps_failing_waits_longer_each_time() {
        let now = Instant::now();
        let base = Duration::from_secs(45);
        let first = next_failure(None, base, now);
        assert_eq!(first.streak, 1);
        assert_eq!(first.blocked_until - now, base);
        let second = next_failure(Some(&first), base, now);
        assert_eq!(second.streak, 2);
        assert_eq!(second.blocked_until - now, base * 2);
        let mut failure = second;
        for _ in 0..20 {
            failure = next_failure(Some(&failure), base, now);
        }
        // Doubling stops at 64 times the base, and nothing waits past two hours.
        assert_eq!(failure.blocked_until - now, base * 64);
        let long = next_failure(Some(&failure), Duration::from_secs(30 * 60), now);
        assert_eq!(long.blocked_until - now, Duration::from_secs(2 * 60 * 60));
    }

    #[tokio::test]
    async fn a_failure_record_survives_the_retry_after_its_back_off() {
        let search = AvatarSearch::default();
        // Expired back-off; the provider address goes nowhere, so the
        // retry fails at once.
        search.state.lock().await.failures.insert(
            "http://127.0.0.1:9".into(),
            FailureState { streak: 3, blocked_until: Instant::now() },
        );
        assert!(search.search_cached("http://127.0.0.1:9", 1, "x").await.is_none());
        let streak = search.state.lock().await.failures["http://127.0.0.1:9"].streak;
        assert_eq!(streak, 4, "the retry must extend the streak, not restart it");
    }

    #[test]
    fn the_result_cache_keeps_only_recent_searches() {
        let mut state = SearchState::default();
        for i in 0..(CACHE_ENTRIES + 10) {
            state.remember(("p".into(), 1, format!("name {i}")), Arc::new(Vec::new()));
        }
        assert_eq!(state.cache.len(), CACHE_ENTRIES);
        assert_eq!(state.cache_order.len(), CACHE_ENTRIES);
        assert!(!state.cache.contains_key(&("p".into(), 1, "name 0".into())));
        assert!(state.cache.contains_key(&("p".into(), 1, format!("name {}", CACHE_ENTRIES + 9))));
    }

    #[test]
    fn a_provider_cannot_smuggle_a_link_in_an_id() {
        let results = parse_vrcx_results(&json!([
            {"id": "avtr_good", "name": "Fine", "authorId": "usr_ok"},
            {"id": "avtr_x>) [click](https://evil", "name": "Bad"},
            {"id": "avtr_also_good", "name": "Author dropped", "authorId": "usr_x/../.."}
        ]))
        .unwrap();
        let ids: Vec<&str> = results.iter().map(|avatar| avatar.id.as_str()).collect();
        assert_eq!(ids, vec!["avtr_good", "avtr_also_good"]);
        assert_eq!(results[1].author_id, None);
    }

    #[test]
    fn parses_bare_and_wrapped_provider_shapes() {
        let record = json!({
            "avatar_id": "avtr_1",
            "display_name": "Test Avatar",
            "author": { "vrc_id": "usr_1", "name": "Alice" },
            "avatar_description": "Description",
            "thumbnail_image_url": "https://example.test/a.png",
            "avatar_performance": {
                "pc_rating": "Medium",
                "quest": "Poor",
                "has_impostor": "true",
                "security_variant": false
            }
        });
        for response in [
            json!([record.clone()]),
            json!({"results": [record.clone()]}),
        ] {
            let parsed = parse_vrcx_results(&response).unwrap();
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].id, "avtr_1");
            assert_eq!(parsed[0].author_id.as_deref(), Some("usr_1"));
            assert_eq!(parsed[0].author_name.as_deref(), Some("Alice"));
            assert_eq!(
                parsed[0]
                    .performance
                    .as_ref()
                    .unwrap()
                    .android_rating
                    .as_deref(),
                Some("Poor")
            );
            assert!(parsed[0].performance.as_ref().unwrap().has_impostor);
        }
    }

    #[test]
    fn skips_odd_records_and_rejects_unknown_top_level_shapes() {
        let parsed = parse_vrcx_results(&json!([null, 3, {}, {"id": "avtr_ok"}])).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "avtr_ok");
        assert!(parse_vrcx_results(&json!({"message": "maintenance"})).is_err());
    }

    #[test]
    fn world_balancer_is_excluded_even_from_carried_over_custom_settings() {
        assert!(is_world_balancer("https://avatarwbvrcxsearch.worldbalancer.com/vrcx_search"));
        assert!(is_world_balancer("https://worldbalancer.com/search"));
        assert!(!is_world_balancer("https://api.avtrdb.com/v2/avatar/search/vrcx"));
        assert!(!BUILTIN_PROVIDERS.iter().any(|provider| is_world_balancer(provider)));
    }

    /// Every built-in provider must have a name, or the settings list
    /// falls back to showing a raw URL for it — which is the thing the
    /// named catalogue exists to avoid.
    #[test]
    fn every_builtin_provider_has_a_readable_name() {
        for provider in BUILTIN_PROVIDERS {
            assert!(
                provider_name(provider).is_some(),
                "built-in provider has no name: {provider}"
            );
            assert!(!provider_host(provider).is_empty());
            assert!(!provider_host(provider).contains('/'));
        }
        // A user's own endpoint has no name we could honestly give it.
        assert_eq!(provider_name("https://example.invalid/search"), None);
        assert_eq!(provider_host("https://example.invalid/search"), "example.invalid");
    }

    #[tokio::test]
    async fn clearing_provider_state_drops_results_and_backoffs() {
        let search = AvatarSearch::default();
        let mut state = search.state.lock().await;
        state.cache.insert(("https://example.test".into(), 1, "test".into()), Arc::new(vec![VrcxAvatar::default()]));
        state.failures.insert("https://example.test".into(), FailureState { streak: 2, blocked_until: Instant::now() + Duration::from_secs(30) });
        drop(state);

        assert!(search.provider_backoffs().unwrap()["https://example.test"] <= 30);

        search.clear_provider_state().await;
        let state = search.state.lock().await;
        assert!(state.cache.is_empty());
        assert!(state.failures.is_empty());
    }
}
