//! Port of `net.sybyline.scarlet.ScarletEventListener`.
//!
//! One VRChat log line at a time, this maintains:
//!
//! - **instance state** — `clientLocation`, whether it belongs to the
//!   configured VRChat group, and whether it is the same instance as last
//!   time (rejoin detection);
//! - **the roster** — who is present, in join order, with UI updates
//!   deferred during catch-up and flushed in log order
//!   ([`celeste_core::instance_roster`]);
//! - **join checks** — watched users, watched groups, new accounts,
//!   suspicious pronouns, trust rank and mixed-character names, producing
//!   the row advisory/colour/priority and the spoken announcement;
//! - **audit emissions** — the group-instance-gated Discord events and the
//!   matching `CelesteData` custom events.
//!
//! ## What is ported here and what is not yet
//!
//! Ported: everything above, plus avatar-name tracking, vote-to-kick,
//! pedestal/sticker/prop spawns, video loads, and the `[API]`-logging
//! detection that tells the user their client was launched without the
//! debug flags.
//!
//! Not ported:
//!
//! - **Avatar info hydration** (`maybeHydrateAvatarInfo`,
//!   `hydrateAvatarInfoFromApi`, `rescanAvatarInfo`) needs the avatar-search
//!   provider subsystem and four more VRChat endpoints. The hooks are here
//!   ([`CelesteEventListener::rescan_avatar_info`]) and do nothing yet, so
//!   the avatar *name* shows but its performance rating does not.
//! - **`ScarletMobile` notifications** are deliberately out of scope for
//!   this port; Java's `mobile.notify*`
//!   calls have no counterpart here.
//! - **Splash-screen feedback popups** (`scarlet.splash.queueFeedbackPopup`)
//!   have no equivalent in the egui UI; those messages go to the log and the
//!   CLI tab instead.
//!
//! ## One structural change, and why
//!
//! Java runs its join checks *inside* the roster's deferred closure, so
//! during catch-up they run at flush time and are skipped for anyone who
//! already left again. A deferred closure in Rust can't await, so instead:
//! catch-up rows are added immediately with no advisory, their ids are
//! remembered, and the checks run right after the flush for the players who
//! are still present. Same API calls, same skipping, same end state — just
//! sequenced with an await instead of a callback.
//!
//! Java also calls `checkPlayer` twice for a live join: once (in "preamble"
//! mode) for the advisory text and once for the TTS line, relying on its
//! VRChat client's user cache to make the second pass free. This runs one
//! pass that produces both, which is the same result against a client that
//! doesn't cache.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{Datelike, NaiveDateTime, Utc};
use celeste_core::auto_ban_groups::{AutoBanGroup, AutoBanGroups};
use celeste_core::bot_markers::BotMarkers;
use celeste_core::data::CelesteData;
use celeste_core::instance_roster::InstanceRoster;
use celeste_core::misc_utils::log_time_to_utc;
use celeste_core::pacer::Pacer;
use celeste_core::pronoun_lists::PronounLists;
use celeste_core::rejoin_pattern::RejoinTracker;
use celeste_core::settings::Settings;
use celeste_core::staff_list::StaffList;
use celeste_core::trust_rank::TrustRank;
use celeste_core::ui::{InstanceState, PlayerJoin, CelesteUi, NO_PRIORITY};
use celeste_core::watched_entities::WatchedEntities;
use celeste_core::watched_groups::WatchedGroups;
use celeste_vrchat::client::{
    VrChatClient, PERMISSION_GROUP_AUDIT_VIEW, PERMISSION_GROUP_BANS_MANAGE,
    PERMISSION_GROUP_INSTANCE_MODERATE,
};
use celeste_vrchat::log_tail::{LogEvent, LogEventKind, TailerEvent};
use celeste_vrchat::rate_limit::VrcRateLimiter;
use tokio::sync::mpsc::error::TrySendError;

use crate::emitter::{AuditEmitter, TtsSink};

/// `GroupAuditTypeEx` ids, verbatim from the Java enum.
mod audit_type {
    pub const STAFF_JOIN: &str = "groupex.instance.staff.join";
    pub const STAFF_LEAVE: &str = "groupex.instance.staff.leave";
    pub const USER_JOIN: &str = "groupex.instance.user.join";
    pub const USER_LEAVE: &str = "groupex.instance.user.leave";
    pub const USER_AVATAR: &str = "groupex.instance.user.avatar";
    pub const VTK_START: &str = "groupex.instance.vtk";
    pub const SPAWN_PEDESTAL: &str = "groupex.instance.user.pedestal";
    pub const SPAWN_STICKER: &str = "groupex.instance.user.sticker";
    pub const SPAWN_PRINT: &str = "groupex.instance.user.print";
    pub const SPAWN_EMOJI: &str = "groupex.instance.user.emoji";
    pub const SPAWN_PROP: &str = "groupex.instance.user.prop";
    pub const USER_VIDEO: &str = "groupex.instance.user.video";
}

/// The VRChat client, shared with the Discord command handlers — `None`
/// until a login succeeds, so every use is "if we have a session".
pub type SharedVrChat = Arc<tokio::sync::RwLock<Option<Arc<VrChatClient>>>>;

/// Everything the listener needs from the rest of Celeste, matching the
/// fields Java reaches through its `Celeste` god-object.
pub struct ListenerDeps {
    pub ui: Arc<dyn CelesteUi>,
    pub vrchat: SharedVrChat,
    pub settings: Arc<Settings>,
    pub data: Arc<CelesteData>,
    pub staff_list: Arc<StaffList>,
    pub watched_users: Arc<WatchedEntities>,
    pub watched_avatars: Arc<WatchedEntities>,
    pub watched_groups: Arc<WatchedGroups>,
    pub auto_ban_groups: Arc<AutoBanGroups>,
    pub pronoun_lists: Arc<PronounLists>,
    pub bot_markers: Arc<BotMarkers>,
    pub tts: Arc<dyn TtsSink>,
    pub emitter: Arc<dyn AuditEmitter>,
    pub avatar_search: Arc<dyn crate::emitter::AvatarSearch>,
}

pub struct CelesteEventListener {
    deps: ListenerDeps,

    /// Who VRChat's log said signed in, the first time it did this session.
    client_user_id: Option<String>,
    client_location: Option<String>,
    client_location_prev: Option<String>,
    /// From the `Entering Room:` line that precedes each join.
    pending_world_name: Option<String>,
    current_world_name: Option<String>,

    user_ids_join_order: Vec<String>,
    display_name_to_user_id: HashMap<String, String>,
    display_name_to_avatar_name: HashMap<String, String>,
    avatar_name_to_display_names: HashMap<String, HashSet<String>>,
    /// Port of `clientLocation_userDisplayName2avatarBundleInfo`: the
    /// resolved avatar status per player, so a re-resolve is skipped and the
    /// UI can be refilled after a re-add.
    display_name_to_avatar_bundle_info: HashMap<String, celeste_core::ui::AvatarBundleInfo>,
    user_id_to_joined: HashMap<String, chrono::DateTime<Utc>>,
    prev_instance_user_ids: HashSet<String>,
    /// People whose checks still have to run, or run again.
    deferred_checks: Vec<DeferredCheck>,
    /// How often banning each person has failed here, to stop trying.
    auto_ban_failures: HashMap<String, u32>,
    /// Whose failed ban Discord has been told about.
    failed_bans_told: HashSet<String>,
    failed_bans: celeste_core::gather::Gatherer<FailedBan>,
    /// Said once: ranks and ages are missing from VRChat's answers.
    profiles_told: bool,
    /// This is said to be the group's instance and VRChat hasn't been asked.
    group_unconfirmed: bool,
    /// Discord's live player list still has to be told who was here already.
    player_list_due: bool,
    /// Whether a VRChat client is running; replaced in tests.
    vrchat_running: fn() -> bool,
    /// Avatar names on their way to the avatar databases, and the answers.
    analysis_requests: Option<tokio::sync::mpsc::Sender<celeste_core::versioned_file::VersionedFile>>,
    analysis_answers: (
        tokio::sync::mpsc::UnboundedSender<AnalysisAnswer>,
        Option<tokio::sync::mpsc::UnboundedReceiver<AnalysisAnswer>>,
    ),
    /// Said that avatar lookups are being turned away, this instance.
    warned_lookups: bool,
    /// Bundles already asked about this VRChat session.
    analyses_asked: HashSet<String>,
    /// Bundles named in the part of the log being caught up on.
    catch_up_analyses: Vec<celeste_core::versioned_file::VersionedFile>,
    /// What VRChat said about each avatar, by name. It asks about a bundle
    /// once and often before the wearer has joined, so the answer has to
    /// outlast that moment. `None` for a name that more than one avatar has.
    avatar_info_by_name: HashMap<String, Option<celeste_core::ui::AvatarBundleInfo>>,
    /// People whose avatar VRChat's log has said nothing about yet, and when
    /// to ask the databases instead.
    ratings_due: Vec<(std::time::Instant, AvatarRequest)>,
    avatar_requests: Option<tokio::sync::mpsc::Sender<AvatarRequest>>,
    avatar_answers: (
        tokio::sync::mpsc::UnboundedSender<AvatarAnswer>,
        Option<tokio::sync::mpsc::UnboundedReceiver<AvatarAnswer>>,
    ),

    roster: InstanceRoster,
    is_tailer_live: bool,
    has_tailer_caught_up: bool,
    is_in_group_instance: bool,
    is_same_as_previous_instance: bool,
    /// Set once this instance's log has reported more people present than
    /// VRChat lets into one instance, which only fake lines can do. Cleared
    /// on the next instance.
    log_untrusted: bool,

    /// The group's instance that the log said you left, in case it wasn't
    /// VRChat that said so.
    left_behind: Option<LeftBehind>,
    /// When the log said VRChat was closing.
    quit_at: Option<NaiveDateTime>,
    /// Things people spawned and videos they played, whose details have to be
    /// asked for.
    spawn_requests: Option<tokio::sync::mpsc::Sender<Spawn>>,

    /// One-shot, so a full instance doesn't repeat the warning per player.
    warned_no_vrchat_session: bool,
    seen_api_log_lines: bool,
    /// Tracks whether the session being tailed ended cleanly, and who was
    /// last loading an avatar if it did not.
    crash_watch: celeste_core::crash_watch::CrashWatch,
    /// Who has been cycling in and out of this instance. Per-instance: a
    /// pattern is about one room, and carrying counts across instances
    /// would accumulate them for somebody following their friends around.
    rejoins: RejoinTracker,
    /// What each live join's check learned, until that person leaves.
    /// Per-instance, like `rejoins`.
    join_facts: HashMap<String, JoinFacts>,
    raid: celeste_core::raid_watch::RaidWatch,
    /// The alert for the raid going on now was spoken, in place of a call-out
    /// for each account in it.
    raid_spoken: bool,
    /// Call-outs about somebody's rank, age or short visits, by account. A
    /// raid alert takes back the ones still waiting to be spoken.
    routine_callouts: std::collections::VecDeque<(String, String)>,
    /// How many of the raid's accounts are in the list on disk.
    raid_saved: usize,
    /// Each user's watched-group standing, from the check run on join.
    ///
    /// Kept because a crash report names a person and the next question
    /// is always "what are they in?" - the judgement moderators fall back
    /// on now that an avatar cannot be pulled and tested.
    watched_group_profiles: std::collections::HashMap<String, celeste_core::crash_watch::WatchedGroupProfile>,
    /// One automatic-ban attempt per user per instance. A repeated join log
    /// or several matching affiliations must never send several bans.
    auto_ban_attempted: HashSet<String>,
    /// Preflight result for the configured group, kept because it answers
    /// the same question for every join.
    auto_ban_preflight: Option<AutoBanPreflight>,
    /// Distinct `[ModerationManager]` shapes already reported this run.
    seen_moderation_shapes: std::collections::HashSet<String>,
    live_avatar_switches_without_api_log: u32,
    warned_missing_api_logging: bool,

    check_player_limiter: Pacer,
}

/// Steam launch options that make VRChat write the `[API]` debug log lines
/// Celeste needs for exact avatar statuses.
const VRCHAT_API_LOGGING_FLAGS: &str = "--enable-sdk-log-levels --enable-udon-debug-logging --enable-verbose-logging";
const VRCHAT_API_LOGGING_LEVELS: &str = "--log-debug-levels=API;All;Always;AssetBundleDownloadManager;ContentCreator;Errors;NetworkData;NetworkProcessing;NetworkTransport;Warnings";

/// Why someone is waiting for the join checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckReason {
    /// They were in the instance before Celeste was following it.
    AlreadyHere,
    /// Their groups, profile or both could not be read when they joined.
    Unread { groups: bool, profile: bool },
    /// They should have been banned, and it failed.
    BanFailed,
    /// Their row was lost to a fake line, and is being filled in again.
    Restored,
}

/// What a check of somebody already in the table says out loud.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Speech {
    Nothing,
    /// Everything a join would.
    Everything,
    /// Only when there is something in what wasn't known when they joined.
    /// The rest was called out then.
    News { groups: bool, profile: bool },
}

impl CheckReason {
    fn speech(self) -> Speech {
        match self {
            CheckReason::AlreadyHere => Speech::Everything,
            CheckReason::Unread { groups, profile } => Speech::News { groups, profile },
            CheckReason::BanFailed | CheckReason::Restored => Speech::Nothing,
        }
    }
}

#[derive(Debug, Clone)]
struct DeferredCheck {
    user_id: String,
    display_name: String,
    reason: CheckReason,
    attempts: u32,
    /// When they joined, for somebody Celeste saw join.
    joined: Option<NaiveDateTime>,
}

/// See [`CelesteEventListener::left_behind`].
struct LeftBehind {
    location: String,
    world_name: Option<String>,
    at: NaiveDateTime,
    /// Who was there, by account.
    people: HashMap<String, String>,
    /// Which of them the log has shown leaving since.
    gone: HashSet<String>,
    /// How often VRChat has been asked where you are.
    asked: u32,
}

/// Something spawned or played, and when and where.
struct Spawn {
    timestamp: NaiveDateTime,
    location: String,
    what: Spawned,
}

enum Spawned {
    Sticker { user_id: String, display_name: String, sticker_id: String },
    Prop { user_id: String, display_name: String, prop_id: String },
    Print { print_id: String },
    /// Only an emoji, once it is known to be one.
    InventoryItem { user_id: String, inventory_id: String },
    Video { user_id: Option<String>, display_name: String, url: String, title: String },
}

/// How often a check that keeps failing is tried, ten seconds apart.
const MAX_CHECK_ATTEMPTS: u32 = 12;
const MAX_BAN_ATTEMPTS: u32 = 5;

/// An avatar name to look up. The databases are other people's websites and
/// can take half a minute to give up on, so this never happens in line with
/// the log: joins, alerts and automatic bans used to wait behind it.
#[derive(Debug, Clone)]
struct AvatarRequest {
    display_name: String,
    user_id: String,
    avatar_name: String,
    timestamp: NaiveDateTime,
    location: String,
    /// Check it against the watched avatars and post it to Discord.
    check: bool,
    /// Work out its performance rating for the table.
    rate: bool,
}

struct AvatarAnswer {
    request: AvatarRequest,
    ids: Vec<String>,
    rating: AvatarRating,
}

enum AvatarRating {
    Unknown,
    Known(celeste_core::ui::AvatarBundleInfo),
    /// Why there is none.
    Unavailable(String),
}

fn lookup_pace() -> VrcRateLimiter {
    VrcRateLimiter::new(LOOKUPS_PER_SECOND, LOOKUPS_AT_ONCE as f64)
}

/// Answers avatar lookups one at a time, in the order they were asked, so
/// what is posted about somebody stays in order too.
async fn look_up_avatars(
    mut requests: tokio::sync::mpsc::Receiver<AvatarRequest>,
    answers: tokio::sync::mpsc::UnboundedSender<AvatarAnswer>,
    avatar_search: Arc<dyn crate::emitter::AvatarSearch>,
    vrchat: SharedVrChat,
) {
    let pace = lookup_pace();
    while let Some(request) = requests.recv().await {
        pace.acquire().await;
        let found = avatar_search.search_by_name(&request.avatar_name).await;
        let rating = if request.rate {
            let client = vrchat.read().await.clone();
            rate_avatar(client, &found, &request.avatar_name).await
        } else {
            AvatarRating::Unknown
        };
        let mut seen = HashSet::new();
        let ids = found.into_iter().map(|avatar| avatar.id).filter(|id| seen.insert(id.clone())).collect();
        if answers.send(AvatarAnswer { request, ids, rating }).is_err() {
            return;
        }
    }
}

/// Finds out about what people spawn and play, and passes it on, one at a
/// time and in order.
///
/// Each takes one or two requests to VRChat, and this used to happen in line
/// with the log. A world's scripts can write as many of these lines as they
/// like, and the next join, with its alerts and bans, waited behind them all.
async fn look_up_spawns(
    mut requests: tokio::sync::mpsc::Receiver<Spawn>,
    vrchat: SharedVrChat,
    emitter: Arc<dyn AuditEmitter>,
    data: Arc<CelesteData>,
) {
    let pace = VrcRateLimiter::new(SPAWNS_PER_SECOND, SPAWNS_AT_ONCE);
    // Who played a video, for those the log has not introduced.
    let mut found: HashMap<String, String> = HashMap::new();
    while let Some(Spawn { timestamp, location, what }) = requests.recv().await {
        pace.acquire().await;
        let client = vrchat.read().await.clone();
        let record = |kind, user_id: String, display_name: String, target: String, extra: Option<String>| {
            data.custom_event_new(kind, log_time_to_utc(timestamp), Some(user_id), Some(display_name), Some(target), extra, None);
        };
        match what {
            Spawned::Sticker { user_id, display_name, sticker_id } => {
                let file_id = if sticker_id.starts_with("file_") {
                    Some(sticker_id.clone())
                } else if let Some(client) = client.filter(|_| sticker_id.starts_with("inv_")) {
                    let item = client.get_user_inventory_item(&user_id, &sticker_id).await.ok();
                    item.as_ref()
                        .and_then(|item| json_str(item, "/imageUrl"))
                        .and_then(celeste_core::versioned_file::VersionedFile::parse)
                        .map(|file| file.id)
                } else {
                    None
                };
                emitter
                    .emit_user_spawn_sticker(timestamp, &location, &user_id, &display_name, &sticker_id, file_id.as_deref())
                    .await;
                record(audit_type::SPAWN_STICKER, user_id, display_name, sticker_id, None);
            }
            Spawned::Prop { user_id, display_name, prop_id } => {
                let prop = match client {
                    Some(client) => client.get_prop(&prop_id).await.unwrap_or_default(),
                    None => serde_json::Value::Null,
                };
                let spawned = crate::emitter::SpawnedProp {
                    id: &prop_id,
                    author_id: json_str(&prop, "/authorId"),
                    author_name: json_str(&prop, "/authorName"),
                    image_url: json_nonblank(&prop, "/thumbnailImageUrl").or_else(|| json_nonblank(&prop, "/imageUrl")),
                };
                emitter.emit_user_spawn_prop(timestamp, &location, &user_id, &display_name, spawned).await;
                record(audit_type::SPAWN_PROP, user_id, display_name, prop_id, None);
            }
            Spawned::Print { print_id } => {
                let Some(client) = client else { continue };
                let print = match client.get_print(&print_id).await {
                    Ok(print) => print,
                    Err(error) => {
                        tracing::warn!(%error, print_id, "Could not resolve spawned print");
                        continue;
                    }
                };
                let Some(owner_id) = json_str(&print, "/ownerId").map(str::to_string) else { continue };
                let display_name = name_of(&client, &owner_id).await;
                let spawned = crate::emitter::SpawnedFile {
                    id: &print_id,
                    file_id: json_str(&print, "/files/fileId"),
                    image_url: json_nonblank(&print, "/files/image"),
                };
                emitter.emit_user_spawn_print(timestamp, &location, &owner_id, &display_name, spawned).await;
                record(audit_type::SPAWN_PRINT, owner_id, display_name, print_id, None);
            }
            Spawned::InventoryItem { user_id, inventory_id } => {
                let Some(client) = client else { continue };
                let item = match client.get_user_inventory_item(&user_id, &inventory_id).await {
                    Ok(item) => item,
                    Err(error) => {
                        tracing::warn!(%error, user_id, inventory_id, "Could not resolve spawned inventory item");
                        continue;
                    }
                };
                if !json_str(&item, "/itemType").is_some_and(|kind| kind.eq_ignore_ascii_case("emoji")) {
                    continue;
                }
                let display_name = name_of(&client, &user_id).await;
                let spawned = crate::emitter::SpawnedFile {
                    id: &inventory_id,
                    file_id: json_str(&item, "/metadata/fileId"),
                    image_url: json_nonblank(&item, "/imageUrl"),
                };
                emitter.emit_user_spawn_emoji(timestamp, &location, &user_id, &display_name, spawned).await;
                record(audit_type::SPAWN_EMOJI, user_id, display_name, inventory_id, None);
            }
            Spawned::Video { user_id, display_name, url, title } => {
                let mut user_id = user_id.or_else(|| found.get(&display_name).cloned());
                if let (None, Some(client)) = (&user_id, client) {
                    let results = client.search_users(&display_name, 1, 0).await.unwrap_or_default();
                    user_id = results
                        .into_iter()
                        .find(|result| result.display_name.as_deref() == Some(display_name.as_str()))
                        .map(|result| result.id);
                    if let Some(id) = &user_id {
                        found.insert(display_name.clone(), id.clone());
                    }
                }
                let user_id = user_id.unwrap_or_default();
                emitter.emit_user_video(timestamp, &location, &user_id, &display_name, &url, &title).await;
                record(audit_type::USER_VIDEO, user_id, display_name, url, Some(title));
            }
        }
    }
}

/// Somebody's name, which the join check has usually just read, or their id.
async fn name_of(client: &VrChatClient, user_id: &str) -> String {
    client
        .get_user_cached(user_id, celeste_vrchat::entity_cache::within_1_day())
        .await
        .ok()
        .and_then(|user| user.display_name)
        .unwrap_or_else(|| user_id.to_string())
}

/// How long VRChat's own answer about an avatar is waited for before the
/// databases are asked instead.
const EXACT_RATING_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
/// The avatar lookups the log can ask for: enough at once for a full lobby,
/// then a steady trickle. A world's scripts can write as many of those lines
/// as they like, and the lookups come out of the same VRChat allowance as
/// bans and join checks.
const LOOKUPS_AT_ONCE: usize = 150;
const LOOKUPS_PER_SECOND: f64 = 0.5;
/// The same for what people spawn and play.
const SPAWNS_AT_ONCE: f64 = 60.0;
const SPAWNS_PER_SECOND: f64 = 1.0;
/// How many may be waiting. No real instance comes near it.
const MAX_WAITING_LOOKUPS: usize = 300;
/// Avatar ratings remembered by name, so one long VRChat session can't grow
/// the list without end.
const MAX_REMEMBERED_AVATARS: usize = 4_000;

/// What VRChat says about one avatar bundle it loaded.
struct AnalysisAnswer {
    file: celeste_core::versioned_file::VersionedFile,
    /// The avatar's name and details; `None` when they could not be read.
    found: Option<(String, celeste_core::ui::AvatarBundleInfo)>,
}

/// Reads the avatar bundles VRChat's log names. Celeste follows the log
/// before it has signed in, so this waits for that: everyone's rating used
/// to be thrown away when Celeste was started in the middle of an instance.
async fn look_up_analyses(
    mut requests: tokio::sync::mpsc::Receiver<celeste_core::versioned_file::VersionedFile>,
    answers: tokio::sync::mpsc::UnboundedSender<AnalysisAnswer>,
    vrchat: SharedVrChat,
) {
    let pace = lookup_pace();
    while let Some(file) = requests.recv().await {
        pace.acquire().await;
        let client = loop {
            if let Some(client) = vrchat.read().await.clone() {
                break client;
            }
            if answers.is_closed() || requests.is_closed() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        };
        let found = read_analysis(&client, &file).await;
        if answers.send(AnalysisAnswer { file, found }).is_err() {
            return;
        }
    }
}

/// Resolves the bundle's file, whose name holds the avatar's
/// (`Avatar - <name> - Asset bundle - ...`), and its performance rating.
async fn read_analysis(
    client: &VrChatClient,
    versioned: &celeste_core::versioned_file::VersionedFile,
) -> Option<(String, celeste_core::ui::AvatarBundleInfo)> {
    let file = match client.get_file(&versioned.id).await {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!("Analysis: file lookup failed for {versioned}: {err}");
            return None;
        }
    };
    let Some(name) = file.name else {
        tracing::warn!("Analysis: file.name was null for {versioned}");
        return None;
    };
    let after_prefix = name.strip_prefix("Avatar - ")?;
    let avatar_name = after_prefix[..after_prefix.rfind(" - Asset bundle - ")?].to_string();
    let performance = client
        .get_file_analysis(versioned)
        .await
        .ok()
        .and_then(|analysis| analysis.performance_rating)
        .unwrap_or_else(|| "Unknown".to_string());
    let info = celeste_core::ui::AvatarBundleInfo {
        file_id: Some(versioned.id.clone()),
        file_name: Some(name),
        performance_rating: Some(performance),
        owner_id: file.owner_id,
        // The exact path has no avatar id to offer; see the field docs.
        avatar_id: None,
    };
    Some((avatar_name, info))
}

/// What one run of the join checks produced.
#[derive(Debug)]
struct CheckOutcome {
    advisory: Option<String>,
    text_color: Option<(u8, u8, u8)>,
    priority: i32,
    pronouns: Option<String>,
    pronouns_flagged: bool,
    trust_rank: TrustRank,
    account_age: Option<(i32, i32, i32)>,
    age_verification_status: Option<String>,
    /// Every watched group this user is in, for the Groups column.
    ///
    /// Returned on the outcome rather than pushed from inside the check:
    /// the live join path runs the check *before* the row exists, and the
    /// trait's `player_update` takes a borrowed closure it cannot queue, so
    /// such an update is dropped (see `UiState`'s trait impl).
    watched_memberships: Vec<celeste_core::watched_membership::WatchedMembership>,
    auto_ban_matches: Vec<AutoBanGroup>,
    /// Why a match must not be banned, when it must not be. `None` with a
    /// non-empty `auto_ban_matches` is the ban-them case.
    auto_ban_exempt: Option<Exemption>,
    /// How many groups the account shows, when they could be read.
    group_count: Option<usize>,
    /// Their groups could not be read, and may be if asked again.
    groups_unread: bool,
    /// The same for their profile: rank, age and pronouns.
    profile_unread: bool,
    callout: Option<Callout>,
    /// What to raise a desktop notification about, by the setting each has.
    notices: Vec<Notice>,
}

/// Something about a player that has a desktop notification of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Notice {
    WatchedUser,
    WatchedGroup,
    NewPlayer,
    Name,
    Pronouns,
}

/// What a join check would say out loud.
#[derive(Debug, Clone)]
struct Callout {
    line: String,
    chime: Chime,
    /// Only about their rank, age, pronouns or bio, which a raid has dozens
    /// of. Watched, lookalike and auto-ban accounts are always called out.
    routine: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chime {
    None,
    Nuisance,
    MixedLetters,
}

/// What the join check learned about someone, kept until they leave so a
/// brief visit can be described without asking VRChat again.
#[derive(Debug, Clone, Copy)]
struct JoinFacts {
    trust_rank: TrustRank,
    account_age: Option<(i32, i32, i32)>,
    group_count: Option<usize>,
}

/// Whether a visit this short, by an account of this rank, is the shape of
/// an account harvesting instances: in and out again within seconds, often
/// in under one. Only the two ranks VRChat gives a brand-new or flagged
/// account count; a real player of any standing who leaves at once has
/// usually just landed in the wrong instance.
fn is_brief_visit(rank: TrustRank, seconds: i64, threshold_seconds: i64) -> bool {
    matches!(rank, TrustRank::Visitor | TrustRank::Nuisance) && seconds < threshold_seconds
}

/// The facts of a brief visit, said plainly: "Visitor, 0 days old, left
/// within a second, in 14 groups, wearing Robot".
fn describe_brief_visit(facts: &JoinFacts, seconds: i64, avatar: Option<&str>) -> String {
    let mut parts = vec![facts.trust_rank.label().to_string()];
    if let Some((years, months, days)) = facts.account_age {
        parts.push(match (years, months) {
            (0, 0) => format!("{days} day{} old", if days == 1 { "" } else { "s" }),
            (0, _) => format!("{months} month{} old", if months == 1 { "" } else { "s" }),
            _ => format!("{years} year{} old", if years == 1 { "" } else { "s" }),
        });
    }
    parts.push(if seconds < 1 {
        "left within a second".to_string()
    } else {
        format!("left after {seconds} second{}", if seconds == 1 { "" } else { "s" })
    });
    if let Some(groups) = facts.group_count {
        parts.push(format!("in {groups} group{}", if groups == 1 { "" } else { "s" }));
    }
    if let Some(avatar) = avatar.filter(|name| !name.trim().is_empty()) {
        parts.push(format!("wearing {avatar}"));
    }
    parts.join(", ")
}

/// Why somebody's groups are not known.
struct GroupsUnread {
    ask_again: bool,
    /// VRChat was asked, rather than there being no session to ask with.
    asked: bool,
}

#[derive(Debug, Clone, Default)]
struct GroupChecks {
    watched: Vec<WatchedGroupHit>,
    auto_ban: Vec<AutoBanGroup>,
    /// A `STAFF`-typed watched group this account is in, by the name worth
    /// showing. Free: it falls out of the memberships already fetched.
    staff_group: Option<String>,
    /// Every group the account shows, watched or not.
    total: usize,
    /// Some of them could not be read, so nothing here says what they are
    /// not in.
    incomplete: bool,
}

/// Why somebody in an auto-ban group isn't banned.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Exemption {
    /// Because of who they are.
    Staff(String),
    /// Because that can't be told yet. It is asked again.
    Unknown(String),
}

impl Exemption {
    fn reason(&self) -> &str {
        match self {
            Exemption::Staff(reason) | Exemption::Unknown(reason) => reason,
        }
    }
}

/// Somebody who should have been banned.
struct FailedBan {
    user_id: String,
    display_name: String,
    why: String,
}

/// Whether VRChat agrees `location` is an instance of `group_id`. Only a
/// definite "no" counts: VRChat reporting no such instance, or one that a
/// different owner holds. When VRChat can't be asked (a network error, a
/// rate limit), the log is trusted as before, so a VRChat outage doesn't
/// switch your group's monitoring off.
async fn group_instance_confirmed(client: &VrChatClient, location: &str, group_id: &str) -> bool {
    let Some((world_id, instance_id)) = location.split_once(':') else { return false };
    match client.get_instance(world_id, instance_id).await {
        Ok(instance) => instance.owner_id.as_deref().is_none_or(|owner| owner == group_id),
        Err(celeste_vrchat::client::VrChatError::Api { status, .. }) if status.as_u16() == 404 => false,
        Err(error) => {
            tracing::debug!(%error, location, "Could not confirm the group instance with VRChat; trusting the log");
            true
        }
    }
}

/// Where auto-ban requests go when Celeste is set to ask a moderator.
const AUTO_BAN_REQUEST_EVENT: &str = "groupex.instance.enforce";

/// More people present at once than any VRChat instance holds. VRChat's
/// hard cap is 80; the margin is for leaves that arrive a moment late.
/// A log reporting more than this is being written to by something other
/// than VRChat, almost certainly the world's own scripts, which can write
/// lines that look exactly like VRChat's join lines.
const MAX_PLAUSIBLE_PRESENT: usize = 100;

/// Group permissions that mean "this account has moderation authority
/// here", and so must never be auto-banned by it. Deliberately narrow: an
/// invite or announcement permission is not moderation authority.
const MODERATOR_PERMISSIONS: &[&str] = &[
    PERMISSION_GROUP_BANS_MANAGE,
    PERMISSION_GROUP_INSTANCE_MODERATE,
    PERMISSION_GROUP_AUDIT_VIEW,
];

/// The automatic-ban preflight for one group: which account Celeste is
/// signed in as, and whether that account may manage the group's bans.
#[derive(Debug, Clone)]
struct AutoBanPreflight {
    group_id: String,
    actor_id: String,
    actor_name: Option<String>,
    authorized: bool,
}

impl AutoBanPreflight {
    fn actor_label(&self) -> &str {
        self.actor_name.as_deref().unwrap_or(&self.actor_id)
    }
}

/// How stale a cached profile may be and still answer a join check.
///
/// Five minutes: long enough that a rejoin, or a whole instance being caught
/// up from the log preamble, costs one lookup rather than one per join;
/// short enough that a trust-rank change lands within a few minutes. Java's
/// equivalent window is unbounded — see the call site.
fn join_check_max_age() -> i64 {
    celeste_vrchat::entity_cache::now_millis() - 5 * 60 * 1000
}

impl CheckOutcome {
    fn new() -> Self {
        CheckOutcome {
            advisory: None,
            text_color: None,
            // Java starts every advisory pass at its "no priority"
            // sentinel, not zero.
            priority: NO_PRIORITY,
            pronouns: None,
            pronouns_flagged: false,
            trust_rank: TrustRank::Unknown,
            account_age: None,
            age_verification_status: None,
            watched_memberships: Vec::new(),
            auto_ban_matches: Vec::new(),
            auto_ban_exempt: None,
            group_count: None,
            groups_unread: false,
            profile_unread: false,
            callout: None,
            notices: Vec::new(),
        }
    }
}

impl CheckOutcome {
    /// Why the check has to run again, if it has to.
    fn unread(&self) -> Option<CheckReason> {
        let (groups, profile) = (self.groups_unread, self.profile_unread);
        (groups || profile).then_some(CheckReason::Unread { groups, profile })
    }

    fn facts(&self) -> JoinFacts {
        JoinFacts { trust_rank: self.trust_rank, account_age: self.account_age, group_count: self.group_count }
    }
}

impl CelesteEventListener {
    pub fn new(deps: ListenerDeps) -> Self {
        CelesteEventListener {
            deps,
            client_user_id: None,
            client_location: None,
            client_location_prev: None,
            pending_world_name: None,
            current_world_name: None,
            user_ids_join_order: Vec::new(),
            display_name_to_user_id: HashMap::new(),
            display_name_to_avatar_name: HashMap::new(),
            avatar_name_to_display_names: HashMap::new(),
            display_name_to_avatar_bundle_info: HashMap::new(),
            user_id_to_joined: HashMap::new(),
            prev_instance_user_ids: HashSet::new(),
            log_untrusted: false,
            deferred_checks: Vec::new(),
            auto_ban_failures: HashMap::new(),
            failed_bans_told: HashSet::new(),
            failed_bans: Default::default(),
            profiles_told: false,
            group_unconfirmed: false,
            player_list_due: false,
            vrchat_running: celeste_vrchat::launch::any_client_running,
            analysis_requests: None,
            analysis_answers: {
                let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
                (sender, Some(receiver))
            },
            warned_lookups: false,
            analyses_asked: HashSet::new(),
            catch_up_analyses: Vec::new(),
            avatar_info_by_name: HashMap::new(),
            ratings_due: Vec::new(),
            avatar_requests: None,
            avatar_answers: {
                let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
                (sender, Some(receiver))
            },
            roster: InstanceRoster::new(),
            is_tailer_live: false,
            has_tailer_caught_up: false,
            is_in_group_instance: false,
            is_same_as_previous_instance: false,
            warned_no_vrchat_session: false,
            seen_api_log_lines: false,
            crash_watch: celeste_core::crash_watch::CrashWatch::new(),
            rejoins: RejoinTracker::new(),
            join_facts: HashMap::new(),
            raid: Default::default(),
            raid_spoken: false,
            left_behind: None,
            quit_at: None,
            spawn_requests: None,
            routine_callouts: Default::default(),
            raid_saved: 0,
            seen_moderation_shapes: std::collections::HashSet::new(),
            watched_group_profiles: std::collections::HashMap::new(),
            auto_ban_attempted: HashSet::new(),
            auto_ban_preflight: None,
            live_avatar_switches_without_api_log: 0,
            warned_missing_api_logging: false,
            // Java: `new Pacer(500L)`.
            check_player_limiter: Pacer::new(500),
        }
    }

    /// The configured VRChat group id, which gates every audit emission.
    fn group_id(&self) -> Option<String> {
        let id = self.deps.settings.store.get_string("vrchat_group_id")?;
        if id.trim().is_empty() {
            None
        } else {
            Some(id)
        }
    }

    /// True only while this player is actually present in the current
    /// instance. Departed players stay visible in the table but must not be
    /// tracked any further — no avatar lookups, no advisory refreshes.
    fn is_player_present(&self, user_id: &str) -> bool {
        self.client_location.is_some() && self.roster.is_present(user_id)
    }

    async fn vrchat(&self) -> Option<Arc<VrChatClient>> {
        self.deps.vrchat.read().await.clone()
    }

    /// Entry point: one [`TailerEvent`] from the log tailer.
    pub async fn handle(&mut self, event: TailerEvent) {
        match event {
            TailerEvent::Init { file } => self.log_init(&file).await,
            TailerEvent::CatchUp { file } => self.log_catch_up(file.as_deref()).await,
            TailerEvent::Entry(entry) => self.handle_entry(entry).await,
            TailerEvent::WentSilent => self.log_went_silent(),
            TailerEvent::Resumed => self.log_resumed(),
        }
    }

    /// The log stopped growing while the session was live: the client is
    /// hung or gone. Reported now rather than on the next launch, because
    /// by then the person already knows they crashed — what they need is
    /// who was loading at the time, while the frozen window is still in
    /// front of them.
    fn log_went_silent(&mut self) {
        tracing::debug!("VRChat's log stopped while Celeste was watching: {}", self.crash_watch.summary());
        if let Some(report) = self.crash_watch.finish() {
            self.announce_crash(&report);
            self.deps.ui.report_vrchat_crash(report);
        }
    }

    /// The client was hung, not dead, and has started writing again.
    fn log_resumed(&mut self) {
        if self.crash_watch.resumed() {
            tracing::info!("VRChat recovered; withdrawing the crash report");
            self.deps.ui.withdraw_vrchat_crash();
            self.deps.ui.append_cli_output("VRChat started responding again - the crash report was withdrawn.");
        }
    }

    fn announce_crash(&self, report: &celeste_core::crash_watch::CrashReport) {
        match &report.last_avatar_load {
            Some(load) => tracing::warn!(
                "VRChat stopped without shutting down cleanly. Last avatar to load: {} ({}) wearing {} at {}",
                load.display_name,
                load.user_id.as_deref().unwrap_or("user id unknown"),
                load.avatar_name.as_deref().unwrap_or("an unnamed avatar"),
                load.at
            ),
            None => tracing::warn!(
                "VRChat stopped without shutting down cleanly; no avatar load was seen beforehand."
            ),
        }
    }

    /// Port of `log_init`.
    async fn log_init(&mut self, file: &std::path::Path) {
        // A new log file means VRChat started again, so whatever session
        // Celeste was tailing has ended. If it never wrote a quit line, it
        // did not end on purpose.
        // Narrate the decision either way: under test, "nothing happened"
        // needs to be distinguishable from "the check did not run".
        tracing::debug!("A previous VRChat session had ended: {}", self.crash_watch.summary());
        if let Some(report) = self.crash_watch.finish() {
            self.announce_crash(&report);
            self.deps.ui.report_vrchat_crash(report);
        }
        self.crash_watch = celeste_core::crash_watch::CrashWatch::new();
        // A client that crashed never said it left. Everyone it could see
        // used to stay "present" and be counted into the next instance.
        if self.client_location.is_some() {
            self.log_user_left(false, chrono::Local::now().naive_local()).await;
        }
        self.is_tailer_live = false;
        self.client_user_id = None;
        self.left_behind = None;
        self.quit_at = None;
        // New VRChat log file = new VRChat session: re-evaluate whether this
        // session was launched with API debug logging.
        self.seen_api_log_lines = false;
        self.live_avatar_switches_without_api_log = 0;
        self.analyses_asked.clear();
        self.catch_up_analyses.clear();
        self.avatar_info_by_name.clear();
        tracing::debug!("Started reading VRChat's log at {}", file.display());
    }

    /// Port of `log_catchUp`.
    async fn log_catch_up(&mut self, file: Option<&std::path::Path>) {
        if file.is_none() {
            // Java's `catchUp(null)`: there is no log to read. Say so once,
            // so a run on a machine with no VRChat client doesn't look like
            // a silently broken instance tab.
            if !self.has_tailer_caught_up {
                self.has_tailer_caught_up = true;
                self.deps.ui.append_cli_output(
                    "No VRChat client log found - the instance list stays empty until VRChat writes one.",
                );
            }
            return;
        }

        if self.is_tailer_live {
            // Per-log transition already happened; still flush, because each
            // VRChat session writes a new file and a restart while Celeste
            // keeps running re-queues that session's existing players.
            self.roster.flush();
            self.run_deferred_checks().await;
            return;
        }

        self.is_tailer_live = true;
        self.crash_watch.went_live();
        self.roster.flush();
        self.player_list_due = true;
        self.confirm_group_instance().await;
        self.run_deferred_checks().await;
        self.deps.ui.fire_sort();
        // Celeste often starts mid-session: players already present had
        // their avatars recorded during catch-up, where the live switch
        // trigger never fires. Hydrate their statuses now.
        self.rescan_avatar_info().await;
        self.has_tailer_caught_up = true;
    }

    async fn handle_entry(&mut self, entry: LogEvent) {
        let LogEvent { preamble, mut timestamp, kind } = entry;
        if !preamble {
            // VRChat writes the time it is. A line from the future is a fake
            // one, or this computer's clock was just put back.
            let now = chrono::Local::now().naive_local();
            if timestamp > now + chrono::Duration::minutes(2) {
                timestamp = now;
            }
            self.doubt_the_quit(timestamp);
            self.confirm_group_instance().await;
        }
        match kind {
            LogEventKind::UserAuthenticated { display_name, user_id } => {
                // VRChat writes this while signing in, before any world is
                // loaded. A world's scripts can write the same line, after
                // one that says you left, and believing it would make
                // somebody else "you": that person then skips the checks
                // Celeste doesn't run on your own account. So only the first
                // one of a session counts. Someone who changes accounts
                // without restarting VRChat is checked like anybody else.
                match &self.client_user_id {
                    None => self.client_user_id = Some(user_id),
                    Some(known) if *known == user_id => {}
                    Some(_) => tracing::warn!(
                        "VRChat's log says {display_name} ({user_id}) signed in as well. Carrying on with the first account: a world can write that line too"
                    ),
                }
            }
            LogEventKind::UserQuit { lifetime_seconds } => self.log_user_quit(timestamp, lifetime_seconds),
            LogEventKind::EnteringRoom { world_name } => {
                self.pending_world_name = Some(world_name);
            }
            LogEventKind::UserJoined { location } => self.log_user_joined(preamble, timestamp, location).await,
            LogEventKind::UserLeft => self.log_user_left(preamble, timestamp).await,
            LogEventKind::PlayerJoined { display_name, user_id } => {
                self.log_player_joined(preamble, timestamp, display_name, user_id).await
            }
            LogEventKind::PlayerLeft { display_name, user_id } => {
                self.log_player_left(preamble, timestamp, display_name, user_id).await
            }
            LogEventKind::PlayerSwitchAvatar { display_name, avatar_display_name } => {
                self.log_player_switch_avatar(preamble, timestamp, display_name, avatar_display_name).await
            }
            LogEventKind::VtkInit { target_display_name, actor_display_name } => {
                self.log_vtk_init(preamble, timestamp, target_display_name, actor_display_name).await
            }
            LogEventKind::PlayerSpawnPedestal { display_name, user_id, content_type, content_id } => {
                self.log_spawn_pedestal(preamble, timestamp, display_name, user_id, content_type, content_id).await
            }
            LogEventKind::PlayerSpawnSticker { display_name, user_id, sticker_id } => {
                self.log_spawn_sticker(preamble, timestamp, display_name, user_id, sticker_id).await
            }
            LogEventKind::PlayerSpawnProp { user_id, prop_id } => {
                self.log_spawn_prop(preamble, timestamp, user_id, prop_id).await
            }
            LogEventKind::ApiRequest { index, method, url } => {
                self.log_api_request(preamble, timestamp, index, &method, &url).await
            }
            LogEventKind::VideoLoad { display_name, url, title } => {
                self.log_video_load(preamble, timestamp, display_name, url, title).await
            }
            LogEventKind::AvatarUnpacked { avatar_name, author_name } => {
                self.crash_watch.record_avatar_author(preamble, &avatar_name, author_name.as_deref());
            }
            LogEventKind::PlayerKicked { display_name } => {
                self.log_player_kicked(preamble, timestamp, display_name)
            }
            LogEventKind::PlayerWarned { display_name } => {
                self.log_player_warned(preamble, timestamp, display_name)
            }
            LogEventKind::UnrecognizedModeration { text } => {
                self.log_unrecognized_moderation(preamble, &text)
            }
        }
    }

    /// Port of `log_userQuit`: the VRChat session ended, so drop all
    /// per-instance avatar state — nothing may look up avatars for people
    /// from a session that no longer exists.
    fn log_user_quit(&mut self, timestamp: NaiveDateTime, lifetime_seconds: f64) {
        // The one signal that says this was on purpose.
        self.crash_watch.saw_clean_quit();
        self.quit_at = Some(timestamp);
        self.display_name_to_avatar_name.clear();
        self.avatar_name_to_display_names.clear();
        self.display_name_to_avatar_bundle_info.clear();
        self.ratings_due.clear();
        // Say that the clean-exit marker was seen, not just that VRChat
        // closed. Crash detection keys on the *absence* of this line, so
        // a correct quiet exit and a check that never ran look identical
        // otherwise - and the whole thing hangs on one VRChat string. If
        // this stops appearing on a normal exit, the marker changed and
        // every ordinary exit is about to be reported as a crash.
        tracing::info!("VRChat shut down cleanly (quit marker seen); no crash will be reported for this session");
        self.deps.ui.append_cli_output(&format!(
            "VRChat closed after {lifetime_seconds:.0}s this session (clean exit - not a crash)"
        ));
    }

    /// VRChat writes nothing for long after it says it is closing. When it
    /// carries on, a world wrote that line, and a crash later on would have
    /// passed for a normal exit.
    fn doubt_the_quit(&mut self, timestamp: NaiveDateTime) {
        const CLOSING_SECONDS: i64 = 15;
        if self.quit_at.is_some_and(|at| (timestamp - at).num_seconds() > CLOSING_SECONDS) {
            self.quit_at = None;
            self.crash_watch.still_running();
            tracing::warn!("VRChat's log said it was closing, and it is still running. The world may be writing fake lines");
        }
    }

    /// Port of `log_userJoined`.
    async fn log_user_joined(&mut self, preamble: bool, timestamp: NaiveDateTime, location: String) {
        // Joining is leaving, whether or not VRChat logged it.
        if self.client_location.is_some() {
            self.log_user_left(preamble, timestamp).await;
        }
        let last_joined = self.deps.settings.last_instance_joined.get_or_null();
        if preamble {
            if last_joined.is_none_or(|previous| previous < timestamp) {
                self.deps.settings.last_instance_joined.set(Some(timestamp));
            }
        } else {
            self.deps.settings.last_instance_joined.set(Some(timestamp));
        }

        self.is_in_group_instance = match self.group_id() {
            Some(group_id) => location.contains(&format!("~group({group_id})")),
            None => false,
        };
        self.group_unconfirmed = self.is_in_group_instance;
        self.is_same_as_previous_instance = self.client_location_prev.as_deref() == Some(location.as_str());

        // Always clear the table when joining any world — this covers both
        // moving to a new instance and rejoining the same one. During
        // catch-up only clear when the instance actually changed, so data
        // still being read isn't wiped.
        if !preamble || !self.is_same_as_previous_instance {
            self.deps.ui.clear_instance();
        }

        self.current_world_name = self.pending_world_name.take();
        self.client_location = Some(location.clone());
        self.user_id_to_joined.clear();
        self.user_ids_join_order.clear();
        self.auto_ban_attempted.clear();
        self.auto_ban_failures.clear();
        self.failed_bans_told.clear();
        self.log_untrusted = false;
        self.warned_lookups = false;
        self.rejoins.reset();
        self.join_facts.clear();

        self.deps.ui.set_instance(Some(InstanceState {
            location: location.clone(),
            world_name: self.current_world_name.clone(),
            joined: timestamp,
            is_group_instance: self.is_in_group_instance,
        }));
        self.deps.ui.append_cli_output(&match &self.current_world_name {
            Some(world) => format!("Joined instance: {world} ({location})"),
            None => format!("Joined instance: {location}"),
        });
        if !preamble {
            self.confirm_group_instance().await;
        }
    }

    /// Asks VRChat, once, whether this really is the group's instance.
    ///
    /// The line saying so may be fake: a world's scripts can write lines
    /// that look exactly like VRChat's, and one naming your group would
    /// otherwise post that world's joins and leaves to your Discord as if
    /// they happened in your instance. VRChat's servers know. History is
    /// left alone, but the instance it ends in is asked about, as soon as
    /// there is a VRChat session to ask with.
    async fn confirm_group_instance(&mut self) {
        if !self.group_unconfirmed {
            return;
        }
        let (Some(group_id), Some(client), Some(location)) =
            (self.group_id(), self.vrchat().await, self.client_location.clone())
        else {
            return;
        };
        self.group_unconfirmed = false;
        if !group_instance_confirmed(&client, &location, &group_id).await {
            self.is_in_group_instance = false;
            if let Some(mut instance) = self.deps.ui.current_instance() {
                instance.is_group_instance = false;
                self.deps.ui.set_instance(Some(instance));
            }
            let message = format!(
                "The VRChat log says you joined your group's instance {location}, but VRChat says no such instance of your group exists. The world may be writing fake lines; nothing from this instance will be posted to Discord or kept as your group's."
            );
            tracing::error!("{message}");
            self.deps.ui.append_cli_output(&message);
            return;
        }
        if std::mem::take(&mut self.player_list_due) {
            let players: Vec<_> = self
                .roster
                .present_user_ids()
                .into_iter()
                .map(|user_id| {
                    let display_name = self.roster.display_name_or(&user_id, &user_id);
                    crate::emitter::PresentPlayer {
                        joined: self.user_id_to_joined.get(&user_id).copied().unwrap_or_else(Utc::now),
                        avatar_name: self.display_name_to_avatar_name.get(&display_name).cloned(),
                        display_name,
                        user_id,
                    }
                })
                .collect();
            self.deps.emitter.emit_players_present(&location, &players).await;
        }
    }

    /// Port of `log_userLeft`.
    async fn log_user_left(&mut self, preamble: bool, timestamp: NaiveDateTime) {
        if let Some(accounts) = self.raid.end() {
            self.raid_over(accounts);
        }
        if let Some(location) = self.client_location.clone().filter(|_| !preamble && self.is_in_group_instance && !self.group_unconfirmed) {
            let people = self
                .roster
                .present_user_ids()
                .into_iter()
                .map(|user_id| (user_id.clone(), self.roster.display_name_or(&user_id, &user_id)))
                .collect();
            self.left_behind = Some(LeftBehind {
                location,
                world_name: self.current_world_name.clone(),
                at: timestamp,
                people,
                gone: HashSet::new(),
                asked: 0,
            });
        }
        self.raid = Default::default();
        self.routine_callouts.clear();
        self.prev_instance_user_ids = self.roster.present_user_ids().into_iter().collect();
        self.client_location_prev = self.client_location.take();
        self.is_in_group_instance = false;
        self.group_unconfirmed = false;
        self.player_list_due = false;
        // Everyone is gone once we have left, whether or not VRChat logged a
        // leave for each of them; it often doesn't after a disconnect,
        // crash or kick. Only queued updates used to be dropped, so those
        // players stayed "present" into the next instance: counted there,
        // treated as already in the room, and never released from memory.
        // `prev_instance_user_ids` above keeps who they were.
        self.roster.reset();
        // Names are kept only for the people just left, so a name-to-account
        // lookup still works for them but the table stops growing with
        // every lobby visited this session.
        let previous = &self.prev_instance_user_ids;
        self.display_name_to_user_id
            .retain(|_, user_id| previous.contains(user_id));
        self.deferred_checks.clear();
        self.auto_ban_attempted.clear();
        self.auto_ban_failures.clear();
        self.failed_bans_told.clear();
        // The avatar state belongs to people who are no longer around. The
        // next instance's `Switching` lines rebuild it.
        self.display_name_to_avatar_name.clear();
        self.avatar_name_to_display_names.clear();
        self.display_name_to_avatar_bundle_info.clear();
        self.ratings_due.clear();
        // Clear as soon as the local client leaves — stale players from the
        // previous instance shouldn't linger while between worlds.
        if !preamble {
            self.deps.ui.clear_instance();
        }
        self.deps.ui.set_instance(None);
        self.deps.ui.append_cli_output("Left instance");
    }

    /// Whether somebody leaving shows that you never left the group's
    /// instance.
    ///
    /// A world's scripts can write VRChat's line for moving somewhere else,
    /// and Celeste then stopped posting and banning until you really did. But
    /// VRChat only logs people coming and going where you are. So when
    /// somebody from the group's instance leaves who never came to the new
    /// one, you are still with them. VRChat is asked where you are; when it
    /// can't say, three such people settle it.
    async fn never_left(&mut self, timestamp: NaiveDateTime, user_id: &str) -> bool {
        const SETTLED_SECONDS: i64 = 30;
        const ENOUGH: usize = 3;
        let came_here = self.client_location.is_some() && self.user_id_to_joined.contains_key(user_id);
        let Some(left) = &mut self.left_behind else { return false };
        if came_here || (timestamp - left.at).num_seconds() < SETTLED_SECONDS || !left.people.contains_key(user_id) {
            return false;
        }
        left.gone.insert(user_id.to_string());
        left.asked += 1;
        let (enough, ask) = (left.gone.len() >= ENOUGH, left.asked <= 5);
        let actual = if ask { self.vrchat_location().await } else { None };
        let same = |claimed: Option<&str>| {
            // World and instance number; what follows can be spelled differently.
            let place = |location: &str| location.split('~').next().unwrap_or_default().to_string();
            matches!((&actual, claimed), (Some(actual), Some(claimed)) if place(actual) == place(claimed))
        };
        if same(self.client_location.as_deref()) {
            // VRChat agrees with the move.
            self.left_behind = None;
            return false;
        }
        same(self.left_behind.as_ref().map(|left| left.location.as_str())) || (actual.is_none() && enough)
    }

    /// The instance VRChat's servers have your account in, when they say.
    async fn vrchat_location(&self) -> Option<String> {
        let (client, user_id) = (self.vrchat().await?, self.client_user_id.clone()?);
        client.get_user(&user_id).await.ok()?.location.filter(|location| location.starts_with("wrld_"))
    }

    /// Carries on in the group's instance after a fake line said you left it.
    fn go_back_to_the_group_instance(&mut self) {
        let Some(left) = self.left_behind.take() else { return };
        let message = format!(
            "VRChat's log said you left your group's instance, but people from it are still coming and going around you, so you are still in {}. The world is most likely writing fake lines. Automatic bans are held back until you change instance.",
            left.location
        );
        tracing::error!("{message}");
        self.deps.ui.append_cli_output(&message);
        self.deps.tts.speak_after_nuisance_alert(
            &marker("fake-log-lines"),
            "This world is writing fake log lines. You are still in your group's instance. Automatic bans are paused.",
        );
        self.client_location = Some(left.location.clone());
        self.current_world_name = left.world_name.clone();
        self.is_in_group_instance = true;
        self.group_unconfirmed = false;
        self.log_untrusted = true;
        self.deps.ui.set_instance(Some(InstanceState {
            location: left.location,
            world_name: left.world_name,
            joined: left.at,
            is_group_instance: true,
        }));
        for (user_id, display_name) in left.people {
            if left.gone.contains(&user_id) || self.roster.is_present(&user_id) {
                continue;
            }
            self.user_id_to_joined.insert(user_id.clone(), log_time_to_utc(left.at));
            self.user_ids_join_order.push(user_id.clone());
            self.display_name_to_user_id.insert(display_name.clone(), user_id.clone());
            let ui = Arc::clone(&self.deps.ui);
            let join = PlayerJoin::new(user_id.clone(), display_name.clone(), left.at);
            self.roster.join(&user_id, &display_name, false, move || ui.player_join(false, join));
            self.defer_check(&user_id, &display_name, CheckReason::Restored, 0, None);
        }
        self.deps.ui.fire_sort();
    }

    /// Port of `log_playerJoined`.
    async fn log_player_joined(
        &mut self,
        preamble: bool,
        timestamp: NaiveDateTime,
        display_name: String,
        user_id: String,
    ) {
        let avatar_name = self.display_name_to_avatar_name.get(&display_name).cloned();
        let joined_utc = log_time_to_utc(timestamp);
        if !self.user_ids_join_order.contains(&user_id) {
            self.user_ids_join_order.push(user_id.clone());
        }
        self.user_id_to_joined.insert(user_id.clone(), joined_utc);
        self.raid.saw_join(timestamp);
        // Only live joins: a catch-up replay of an old log would otherwise
        // manufacture a cycling pattern out of history.
        if !preamble {
            self.rejoins.record_join(&user_id, timestamp);
        }
        let is_rejoin_from_prev = self.prev_instance_user_ids.remove(&user_id) && self.is_same_as_previous_instance;
        self.display_name_to_user_id.insert(display_name.clone(), user_id.clone());

        let present_after = self.roster.present_count() + usize::from(!self.roster.is_present(&user_id));
        if present_after > MAX_PLAUSIBLE_PRESENT && !self.log_untrusted {
            self.log_untrusted = true;
            let message = format!(
                "The VRChat log now shows {present_after} people in this instance, more than VRChat allows in one. Something other than VRChat is writing join lines, most likely the world's own scripts. Automatic bans are held back until you change instance; treat this instance's joins and leaves with suspicion."
            );
            tracing::error!("{message}");
            self.deps.ui.append_cli_output(&message);
            if !preamble {
                self.deps.tts.speak_after_nuisance_alert(
                    &marker("fake-log-lines"),
                    "This world may be writing fake join lines. Automatic bans are paused for this instance.",
                );
            }
        }

        if preamble {
            // Catch-up: add the row now (in log order, via the roster) and
            // run the checks after the flush, for whoever is still present.
            let ui = Arc::clone(&self.deps.ui);
            let mut join = PlayerJoin::new(user_id.clone(), display_name.clone(), timestamp);
            join.is_rejoin_from_prev = is_rejoin_from_prev;
            join.avatar_name = avatar_name.clone();
            self.roster.join(&user_id, &display_name, true, move || ui.player_join(true, join));
            self.defer_check(&user_id, &display_name, CheckReason::AlreadyHere, 0, None);
        } else {
            let outcome = self.check_player(None, &display_name, &user_id).await;
            self.watch_for_raid(timestamp, &display_name, &user_id, &outcome);
            self.say(&user_id, outcome.callout.as_ref());
            self.notify(&user_id, &display_name, &outcome);
            self.join_facts.insert(
                user_id.clone(),
                outcome.facts(),
            );
            let ui = Arc::clone(&self.deps.ui);
            let mut join = PlayerJoin::new(user_id.clone(), display_name.clone(), timestamp);
            join.is_rejoin_from_prev = is_rejoin_from_prev;
            join.avatar_name = avatar_name.clone();
            join.advisory = outcome.advisory.clone();
            join.text_color = outcome.text_color;
            join.priority = outcome.priority;
            join.pronouns = outcome.pronouns.clone();
            join.pronouns_flagged = outcome.pronouns_flagged;
            join.trust_rank = outcome.trust_rank;
            join.account_age = outcome.account_age;
            join.age_verification_status = outcome.age_verification_status.clone();
            join.watched_memberships = outcome.watched_memberships.clone();
            join.raider = self.raid.is_raider(&user_id);
            self.roster.join(&user_id, &display_name, false, move || {
                ui.player_join(false, join);
                // Java's `playerJoin` re-sorts the table for every live
                // update (`if (visible && !initialPreamble) { fireSort();
                // updateStatusBar(); }`). Without it the row lands wherever
                // it was inserted and stays there.
                ui.fire_sort();
            });
            if let Some(reason) = outcome.unread() {
                self.defer_check(&user_id, &display_name, reason, 0, Some(timestamp));
            }
            self.enforce_auto_ban(
                &display_name,
                &user_id,
                &outcome.auto_ban_matches,
                outcome.auto_ban_exempt.as_ref(),
            )
            .await;
        }

        if Some(&user_id) == self.client_user_id.as_ref() {
            self.prev_instance_user_ids.clear();
        }

        let staff = self.deps.staff_list.is_id(&user_id);
        if !preamble && staff && self.client_user_id.as_deref() != Some(user_id.as_str()) {
            self.toast(&self.deps.settings.toast_notify_staff, &display_name, "A staff member joined.");
        }
        if !preamble && self.is_in_group_instance {
            let location = self.client_location.clone().unwrap_or_default();
            self.deps.emitter.emit_user_join(timestamp, &location, &user_id, &display_name).await;
            self.deps.data.custom_event_new(
                audit_type::USER_JOIN,
                joined_utc,
                Some(user_id.clone()),
                Some(display_name.clone()),
                Some(location.clone()),
                None,
                None,
            );
            if staff {
                self.deps.emitter.emit_staff_join(timestamp, &location, &user_id, &display_name).await;
                self.deps.data.custom_event_new(
                    audit_type::STAFF_JOIN,
                    joined_utc,
                    Some(user_id.clone()),
                    Some(display_name.clone()),
                    Some(location.clone()),
                    None,
                    None,
                );
            }
        }
        // VRChat names the avatar before it announces the join, so for most
        // people this is the first chance to rate it.
        if let (false, Some(avatar)) = (preamble, avatar_name) {
            let check = self.is_in_group_instance;
            self.request_avatar(timestamp, &display_name, &user_id, &avatar, check, true).await;
        }
    }

    /// Port of `log_playerLeft`.
    async fn log_player_left(
        &mut self,
        preamble: bool,
        timestamp: NaiveDateTime,
        display_name: String,
        user_id: String,
    ) {
        if !preamble && self.never_left(timestamp, &user_id).await {
            self.go_back_to_the_group_instance();
        }
        self.user_ids_join_order.retain(|id| id != &user_id);
        // The raid's own list says how often each of them came.
        let raider = self.covered_by_raid_alert(&user_id);

        // Harvesting bots join, record who is present and what they are
        // wearing, and leave again, on the order of a minute. That shape
        // comes out of VRChat's own log, so it costs no API request -- and
        // unlike a bio marker it still holds the day an operator stops
        // advertising, because the cycling is what the bot is for.
        //
        // Reported once per run of the pattern, not once per visit, and
        // only after several inside a window: people land in the wrong
        // instance and leave constantly, and a call-out for every brief
        // visitor is one everybody learns to ignore.
        //
        // It states what it counted and takes no action. Someone whose
        // game is crashing on load looks identical from out here, and that
        // person needs help rather than suspicion.
        if !preamble {
            let pattern = self.rejoins.record_leave(&user_id, &display_name, timestamp);
            if let Some(pattern) = pattern.filter(|_| !raider) {
                let counted = pattern.describe();
                if self.deps.settings.advisory_flag_rejoin_pattern.get() {
                    self.deps.ui.append_cli_output(&format!(
                        "\u{26a0} {display_name} {counted} - the pattern harvesting bots show. Nothing has been done about it."
                    ));
                }
                if self.deps.settings.announce_rejoin_pattern.get() {
                    self.say_routine(
                        &user_id,
                        &format!(
                            "{} {counted}.",
                            celeste_core::names::sanitize_name_for_speech(&display_name)
                        ),
                    );
                }
                tracing::warn!(
                    user_id = %user_id,
                    display_name = %display_name,
                    short_visits = pattern.short_visits,
                    span_minutes = pattern.span_minutes,
                    "Player {display_name} {counted}"
                );
            }
        }
        // An account harvesting instances often stays less than a second:
        // in, record who is here and what they wear, out. The join check
        // has already finished by now - the log is read a line at a time -
        // so its rank and age are known even for a visit that short.
        // Like the call-outs above, this reports and never acts: a new
        // player whose game crashed on load looks exactly the same.
        let facts = self.join_facts.remove(&user_id);
        if !preamble && self.client_user_id.as_deref() != Some(user_id.as_str()) {
            if let (Some(facts), Some(joined)) = (facts, self.user_id_to_joined.get(&user_id).copied()) {
                let seconds = (log_time_to_utc(timestamp) - joined).num_seconds().max(0);
                let threshold = i64::from(self.deps.settings.brief_visit_seconds.get());
                if !raider && is_brief_visit(facts.trust_rank, seconds, threshold) {
                    let avatar = self.display_name_to_avatar_name.get(&display_name).cloned();
                    let summary = describe_brief_visit(&facts, seconds, avatar.as_deref());
                    if self.deps.settings.advisory_flag_brief_visit.get() {
                        self.deps.ui.append_cli_output(&format!(
                            "\u{26a0} Brief visit: {display_name} - {summary}. Nothing has been done about it."
                        ));
                        if self.is_in_group_instance {
                            let location = self.client_location.clone().unwrap_or_default();
                            self.deps
                                .emitter
                                .emit_user_brief_visit(timestamp, &location, &user_id, &display_name, &summary)
                                .await;
                        }
                    }
                    if self.deps.settings.announce_brief_visit.get() {
                        self.say_routine(
                            &user_id,
                            &format!(
                                "Brief visit, {}, {summary}.",
                                celeste_core::names::sanitize_name_for_speech(&display_name)
                            ),
                        );
                    }
                    tracing::warn!(
                        user_id = %user_id,
                        display_name = %display_name,
                        seconds,
                        "Brief visit: {display_name} - {summary}"
                    );
                }
            }
        }

        // Their last-known avatar name, stats and name->id mapping are kept
        // deliberately, so the row still shows what they were wearing.
        // Marking them absent is what matters: any avatar change after they
        // leave is ignored.
        let ui = Arc::clone(&self.deps.ui);
        let (id_for_ui, name_for_ui) = (user_id.clone(), display_name.clone());
        self.roster.leave(&user_id, preamble, move || {
            ui.player_leave(preamble, &id_for_ui, &name_for_ui, timestamp);
            if !preamble {
                // Same as the join path: this is what moves someone who has
                // just left down below everyone still present, which the
                // sort order has always specified but nothing triggered.
                ui.fire_sort();
            }
        });

        let staff = self.deps.staff_list.is_id(&user_id);
        if !preamble && staff && self.client_user_id.as_deref() != Some(user_id.as_str()) {
            self.toast(&self.deps.settings.toast_notify_staff, &display_name, "A staff member left.");
        }
        if !preamble && self.is_in_group_instance {
            let location = self.client_location.clone().unwrap_or_default();
            let left_utc = log_time_to_utc(timestamp);
            self.deps.emitter.emit_user_leave(timestamp, &location, &user_id, &display_name).await;
            self.deps.data.custom_event_new(
                audit_type::USER_LEAVE,
                left_utc,
                Some(user_id.clone()),
                Some(display_name.clone()),
                Some(location.clone()),
                None,
                None,
            );
            if staff {
                self.deps.emitter.emit_staff_leave(timestamp, &location, &user_id, &display_name).await;
                self.deps.data.custom_event_new(
                    audit_type::STAFF_LEAVE,
                    left_utc,
                    Some(user_id),
                    Some(display_name),
                    Some(location),
                    None,
                    None,
                );
            }
        }
    }

    /// Port of `log_playerSwitchAvatar`.
    async fn log_player_switch_avatar(
        &mut self,
        preamble: bool,
        timestamp: NaiveDateTime,
        display_name: String,
        avatar_display_name: String,
    ) {
        let (display_name, avatar_display_name) = self.who_switched(display_name, avatar_display_name);
        // Remember who loaded last, in case this session is about to stop
        // without shutting down. A crasher avatar is the last thing the
        // client manages to load.
        self.crash_watch.record_avatar_load(
            preamble,
            celeste_core::crash_watch::AvatarLoad {
                display_name: display_name.clone(),
                user_id: self.display_name_to_user_id.get(&display_name).cloned(),
                avatar_name: Some(avatar_display_name.clone()),
                avatar_author: None,
                bundle_file_id: None,
                watched_groups: None,
                at: timestamp,
            },
        );
        if let Some(profile) = self
            .display_name_to_user_id
            .get(&display_name)
            .and_then(|user_id| self.watched_group_profiles.get(user_id))
            .cloned()
        {
            self.crash_watch.record_watched_groups(&display_name, profile);
        }
        self.crash_watch.set_location(self.client_location.clone());

        // Avatar statuses are built from `[API] ... analysis/file_...` log
        // lines, which VRChat only writes when launched with the debug
        // logging options. If avatars keep switching but no `[API]` lines
        // ever appear, the game was launched without them: statuses would
        // silently stay empty, so say so once.
        if !preamble && !self.seen_api_log_lines && !self.warned_missing_api_logging {
            self.live_avatar_switches_without_api_log += 1;
            if self.live_avatar_switches_without_api_log >= 3 {
                self.warned_missing_api_logging = true;
                tracing::warn!(
                    "VRChat is not logging API requests this session; avatar statuses are using the API fallback \
                     (avatar-database name lookup), which can miss private or ambiguous avatars. For exact \
                     statuses, launch VRChat through Celeste or add these Steam launch options: {} {}",
                    VRCHAT_API_LOGGING_FLAGS,
                    VRCHAT_API_LOGGING_LEVELS
                );
                self.deps.ui.append_cli_output("VRChat was launched without API logging; statuses use avatar-database lookups and may miss private avatars. See log for the launch options that enable full data.");
            }
        }

        let user_id = self.display_name_to_user_id.get(&display_name).cloned();
        // Somebody known but not here is either coming back -- VRChat names
        // the avatar before it announces the join -- or has left. Remember
        // the name for the join, and leave the row alone: a player who has
        // left keeps their last-known avatar. Dropping it here left the
        // avatar of everyone who came back, and your own in every new
        // instance, as unknown.
        if let Some(id) = &user_id {
            if !self.is_player_present(id) {
                self.set_player_avatar(&display_name, Some(&avatar_display_name));
                return;
            }
        }

        if let Some(id) = &user_id {
            let ui = Arc::clone(&self.deps.ui);
            let initial_preamble = !self.is_tailer_live;
            let new_avatar = avatar_display_name.clone();
            let id_for_ui = id.clone();
            self.roster.run_or_defer(preamble, move || {
                ui.player_update(initial_preamble, &id_for_ui, &mut |player| {
                    if player.avatar_name.as_deref() != Some(new_avatar.as_str()) {
                        // New avatar: drop the previous avatar's info until
                        // hydration fills it back in.
                        player.avatar_info = None;
                        player.avatar_info_note = None;
                    }
                    player.avatar_name = Some(new_avatar.clone());
                });
            });
        }

        self.set_player_avatar(&display_name, Some(&avatar_display_name));

        if !preamble {
            if let Some(id) = user_id.clone() {
                // The avatar table shows statuses in any instance, not just
                // the configured group's, so hydration is deliberately not
                // gated on `is_in_group_instance` (Java says the same in
                // `maybeHydrateAvatarInfo`'s docs).
                let check = self.is_in_group_instance;
                self.request_avatar(timestamp, &display_name, &id, &avatar_display_name, check, true).await;
            }
        }
    }

    /// Whose name ends where in "Switching <name> to avatar <avatar>".
    ///
    /// Either can hold " to avatar " itself. An avatar called "foo to avatar
    /// bar" used to put the split in the wrong place, and its wearer went
    /// unchecked. The log has nearly always introduced the player by then, so
    /// the split that gives a name it knows is the right one.
    fn who_switched(&self, display_name: String, avatar_name: String) -> (String, String) {
        const BETWEEN: &str = " to avatar ";
        if !avatar_name.contains(BETWEEN) {
            return (display_name, avatar_name);
        }
        let whole = format!("{display_name}{BETWEEN}{avatar_name}");
        let known = whole.match_indices(BETWEEN).find(|(at, _)| self.display_name_to_user_id.contains_key(&whole[..*at]));
        match known {
            Some((at, _)) => (whole[..at].to_string(), whole[at + BETWEEN.len()..].to_string()),
            None => (display_name, avatar_name),
        }
    }

    /// Port of `_setPlayerAvatar`.
    fn set_player_avatar(&mut self, display_name: &str, avatar_display_name: Option<&str>) {
        let Some(avatar_display_name) = avatar_display_name else {
            if let Some(old) = self.display_name_to_avatar_name.remove(display_name) {
                if let Some(names) = self.avatar_name_to_display_names.get_mut(&old) {
                    names.remove(display_name);
                }
            }
            return;
        };
        let previous = self
            .display_name_to_avatar_name
            .insert(display_name.to_string(), avatar_display_name.to_string());
        if previous.as_deref() == Some(avatar_display_name) {
            return;
        }
        if let Some(old) = previous {
            if let Some(names) = self.avatar_name_to_display_names.get_mut(&old) {
                names.remove(display_name);
            }
        }
        // The avatar changed, so the previous avatar's stats no longer
        // describe what this player is wearing.
        self.display_name_to_avatar_bundle_info.remove(display_name);
        self.avatar_name_to_display_names
            .entry(avatar_display_name.to_string())
            .or_default()
            .insert(display_name.to_string());
    }

    /// Sends an avatar name off to be looked up, if anything wants the
    /// answer; [`Self::avatar_answered`] deals with it.
    async fn request_avatar(
        &mut self,
        timestamp: NaiveDateTime,
        display_name: &str,
        user_id: &str,
        avatar_name: &str,
        check: bool,
        rate: bool,
    ) {
        let advisory = celeste_core::features::watched_avatars_enabled()
            && self.deps.settings.advisory_show_watched_avatars.get();
        let check = check && (advisory || self.deps.emitter.is_emitting(audit_type::USER_AVATAR).await);
        let mut rate = rate
            && !self.display_name_to_avatar_bundle_info.contains_key(display_name)
            && self.is_player_present(user_id);
        if rate {
            if let Some(Some(info)) = self.avatar_info_by_name.get(avatar_name).cloned() {
                self.show_avatar_info(display_name, user_id, avatar_name, &info);
                rate = false;
            }
        }
        let request = AvatarRequest {
            display_name: display_name.to_string(),
            user_id: user_id.to_string(),
            avatar_name: avatar_name.to_string(),
            timestamp,
            location: self.client_location.clone().unwrap_or_default(),
            check,
            rate,
        };
        // With `[API]` lines in the log VRChat usually names the exact
        // bundle itself; the databases are only for when it doesn't.
        if rate && self.seen_api_log_lines {
            self.ratings_due.retain(|(_, waiting)| waiting.user_id != user_id);
            let later = AvatarRequest { check: false, ..request.clone() };
            self.ratings_due.push((std::time::Instant::now() + EXACT_RATING_WAIT, later));
            rate = false;
        }
        if check || rate {
            self.send_avatar_request(AvatarRequest { rate, ..request });
        }
    }

    /// Asks the databases about the people VRChat's log never explained.
    fn send_due_ratings(&mut self) {
        let now = std::time::Instant::now();
        let (due, waiting): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.ratings_due).into_iter().partition(|(at, _)| *at <= now);
        self.ratings_due = waiting;
        for (_, request) in due {
            if self.still_wearing(&request) && !self.display_name_to_avatar_bundle_info.contains_key(&request.display_name) {
                self.send_avatar_request(request);
            }
        }
    }

    /// Whether they are still here in the avatar that was asked about.
    fn still_wearing(&self, request: &AvatarRequest) -> bool {
        self.is_player_present(&request.user_id)
            && self.client_location.as_deref() == Some(request.location.as_str())
            && self.display_name_to_avatar_name.get(&request.display_name) == Some(&request.avatar_name)
    }

    fn show_avatar_info(
        &mut self,
        display_name: &str,
        user_id: &str,
        avatar_name: &str,
        info: &celeste_core::ui::AvatarBundleInfo,
    ) {
        tracing::info!(
            "{display_name}'s chosen avatar {avatar_name} is {}",
            info.performance_rating.as_deref().unwrap_or("Unknown")
        );
        self.display_name_to_avatar_bundle_info.insert(display_name.to_string(), info.clone());
        // The same bundle id is the reportable evidence for a crash.
        if let Some(file_id) = &info.file_id {
            self.crash_watch.record_bundle_file_id(display_name, file_id);
        }
        self.deps.ui.player_update(!self.is_tailer_live, user_id, &mut |player| {
            player.avatar_info = Some(info.clone());
            player.avatar_info_note = None;
        });
    }

    fn send_avatar_request(&mut self, request: AvatarRequest) {
        let (answers, avatar_search, vrchat) =
            (self.avatar_answers.0.clone(), self.deps.avatar_search.clone(), self.deps.vrchat.clone());
        let requests = self.avatar_requests.get_or_insert_with(|| {
            let (sender, receiver) = tokio::sync::mpsc::channel(MAX_WAITING_LOOKUPS);
            tokio::spawn(look_up_avatars(receiver, answers, avatar_search, vrchat));
            sender
        });
        let sent = requests.try_send(request).map_err(|error| matches!(error, TrySendError::Full(_)));
        self.lookup_sent(sent);
    }

    async fn avatar_answered(&mut self, answer: AvatarAnswer) {
        let AvatarAnswer { request, ids, rating } = answer;
        // They may have changed again, or gone, while it was looked up.
        let still_wearing = self.still_wearing(&request);
        // VRChat's own answer, if it came in the meantime, wins.
        if still_wearing && !self.display_name_to_avatar_bundle_info.contains_key(&request.display_name) {
            match rating {
                AvatarRating::Unknown => {}
                AvatarRating::Known(info) => {
                    self.display_name_to_avatar_bundle_info.insert(request.display_name.clone(), info.clone());
                    self.deps.ui.player_update(!self.is_tailer_live, &request.user_id, &mut |player| {
                        player.avatar_info = Some(info.clone());
                        player.avatar_info_note = None;
                    });
                }
                AvatarRating::Unavailable(reason) => {
                    let note = format!("Avatar data is unavailable for {}: {reason}.", request.display_name);
                    self.deps.ui.player_update(!self.is_tailer_live, &request.user_id, &mut |player| {
                        if player.avatar_info.is_none() {
                            player.avatar_info_note = Some(note.clone());
                        }
                    });
                }
            }
        }
        if request.check {
            self.avatar_switched(&request, ids, still_wearing).await;
        }
    }

    /// Port of `switchPlayerAvatar`: the watched-avatar advisory, its TTS
    /// callout and the Discord emission.
    ///
    /// Java resolves candidate ids through its configured `AvatarSearch`
    /// providers before checking the watched-avatar list. VRChat no longer
    /// exposes the current-avatar image field needed for Java's more exact
    /// image pass, so this uses Java's fallback: exact display-name matches
    /// from the configured providers, in provider order, deduplicated.
    async fn avatar_switched(&mut self, request: &AvatarRequest, potential_ids: Vec<String>, still_wearing: bool) {
        let AvatarRequest { display_name, user_id, avatar_name: avatar_display_name, timestamp, location, .. } = request;
        let (timestamp, user_id) = (*timestamp, user_id.as_str());
        let watched_avatars_enabled = celeste_core::features::watched_avatars_enabled();
        let avatar_advisory_wanted = watched_avatars_enabled && self.deps.settings.advisory_show_watched_avatars.get();
        let tts_wanted = still_wearing && avatar_advisory_wanted && self.deps.settings.announce_watched_avatars.get();
        let discord_wanted = self.deps.emitter.is_emitting(audit_type::USER_AVATAR).await;

        let mut watched: Vec<_> = potential_ids
            .iter()
            .filter_map(|id| {
                let entity = self.deps.watched_avatars.get_watched_entity(id)?;
                self.deps.watched_avatars.record_seen_name(id, avatar_display_name);
                Some(entity)
            })
            .filter(|entity| !entity.silent)
            .collect();
        // The one that matters most speaks for the avatar.
        watched.sort_by_key(|entity| std::cmp::Reverse((entity.priority, entity.critical)));
        let watched_avatar = watched.first().cloned();

        if watched_avatars_enabled && still_wearing {
            let (advisory, color, priority) = match (&watched_avatar, avatar_advisory_wanted) {
                (Some(entity), true) => (
                    Some(watched_avatar_advisory(entity.message.as_deref())),
                    entity.r#type.text_color(),
                    entity.priority,
                ),
                _ => (None, None, NO_PRIORITY),
            };
            let initial_preamble = !self.is_tailer_live;
            self.deps.ui.player_update(initial_preamble, user_id, &mut |player| {
                player.set_avatar_advisory(advisory.clone(), color, priority);
            });
        }

        if tts_wanted {
            if let Some(entity) = &watched_avatar {
                let mut line = format!(
                    "{} may be wearing a watched avatar.",
                    celeste_core::names::sanitize_name_for_speech(display_name)
                );
                if let Some(message) = &entity.message {
                    line.push(' ');
                    line.push_str(message);
                }
                self.deps.tts.speak(&marker("wa"), &line);
            }
        }
        if let Some(entity) = watched_avatar.as_ref().filter(|_| still_wearing && avatar_advisory_wanted) {
            let advisory = watched_avatar_advisory(entity.message.as_deref());
            self.toast(&self.deps.settings.toast_notify_watched_avatars, display_name, &advisory);
        }

        if discord_wanted {
            // Discord shows only as many matches as fit in one field, so the
            // watched ones go first and are never the ones left out.
            let mut potential_ids = potential_ids;
            potential_ids.sort_by_key(|id| self.deps.watched_avatars.get_watched_entity(id).is_none());
            self.deps
                .emitter
                .emit_user_avatar(timestamp, location, user_id, display_name, avatar_display_name, &potential_ids)
                .await;
            self.deps.data.custom_event_new(
                audit_type::USER_AVATAR,
                log_time_to_utc(timestamp),
                Some(user_id.to_string()),
                Some(display_name.to_string()),
                potential_ids.first().filter(|_| potential_ids.len() == 1).cloned(),
                Some(avatar_display_name.to_string()),
                None,
            );
        }
    }

    /// Port of `rescanAvatarInfo`. See the module docs: the hydration it
    /// drives isn't ported yet, so this only enforces the privacy guard that
    /// wraps it (never look anything up unless a session is actually live).
    async fn rescan_avatar_info(&mut self) {
        // Privacy guard, ported as-is: never look up avatars unless a VRChat
        // session is actually live right now. Catch-up over a closed
        // session's log still populates the instance state, and people who
        // are no longer around must not be queried.
        let analyses = std::mem::take(&mut self.catch_up_analyses);
        if self.client_location.is_none() {
            return;
        }
        for file in analyses {
            self.request_analysis(file);
        }
        let pending: Vec<(String, String)> = self
            .display_name_to_avatar_name
            .iter()
            .map(|(display_name, avatar)| (display_name.clone(), avatar.clone()))
            .collect();
        for (display_name, avatar_name) in pending {
            let Some(user_id) = self.display_name_to_user_id.get(&display_name).cloned() else { continue };
            if !self.is_player_present(&user_id) {
                continue;
            }
            self.request_avatar(chrono::Local::now().naive_local(), &display_name, &user_id, &avatar_name, false, true).await;
        }
    }

    /// Runs the join checks queued during catch-up, for the players who are
    /// still present (see the module docs).
    async fn run_deferred_checks(&mut self) {
        // Celeste is often started while VRChat is already running. The log
        // is already written, so catch-up finishes before the unattended
        // VRChat login does, and running the checks now would fill the table
        // with Unknown ranks, blank ages and -- worse -- no watched-entity
        // or auto-ban flags at all. Because the queue was consumed either
        // way, those rows stayed wrong until each player happened to rejoin.
        //
        // Hold the queue instead and let `run` come back to it. Players who
        // have since left are dropped here, so a signed-out Celeste stops
        // retrying once the instance has turned over.
        if self.vrchat().await.is_none() {
            let mut queued = std::mem::take(&mut self.deferred_checks);
            queued.retain(|check| self.is_player_present(&check.user_id));
            self.deferred_checks = queued;
            return;
        }
        // After a crash the log still ends with people in an instance.
        // They are only called out and banned if somebody is there now.
        let running = if self.deferred_checks.iter().any(|check| check.reason == CheckReason::AlreadyHere) {
            let running = self.vrchat_running;
            tokio::task::spawn_blocking(running).await.unwrap_or(false)
        } else {
            true
        };
        // Taken out one at a time: should one crash, the others still wait.
        for _ in 0..self.deferred_checks.len() {
            if self.deferred_checks.is_empty() {
                break;
            }
            let DeferredCheck { user_id, display_name, reason, attempts, joined } = self.deferred_checks.remove(0);
            if !self.is_player_present(&user_id) {
                continue;
            }
            let act = reason != CheckReason::AlreadyHere || running;
            let speech = if act { reason.speech() } else { Speech::Nothing };
            let outcome = self.check_player(Some(speech), &display_name, &user_id).await;
            if let Some(joined) = joined {
                // They joined before Celeste could tell who they are.
                self.watch_for_raid(joined, &display_name, &user_id, &outcome);
                self.join_facts.insert(user_id.clone(), outcome.facts());
            }
            self.say(&user_id, outcome.callout.as_ref());
            if act {
                self.notify(&user_id, &display_name, &outcome);
            }
            let raider = self.raid.is_raider(&user_id);
            // Not a preamble update: the row is already on screen, and the
            // answer can arrive long after the log was caught up, so each one
            // has to re-sort the list itself.
            self.deps.ui.player_update(false, &user_id, &mut |player| {
                player.set_base_advisory(outcome.advisory.clone(), outcome.text_color, outcome.priority);
                player.pronouns = outcome.pronouns.clone();
                player.pronouns_flagged = outcome.pronouns_flagged;
                player.trust_rank = outcome.trust_rank;
                player.account_age = outcome.account_age;
                player.age_verification_status = outcome.age_verification_status.clone();
                player.raider |= raider;
            });
            if let Some(unread) = outcome.unread() {
                // What is known has been said now.
                let said = act && matches!(reason, CheckReason::Unread { .. } | CheckReason::AlreadyHere);
                let reason = if said { unread } else { reason };
                if attempts + 1 < MAX_CHECK_ATTEMPTS {
                    self.defer_check(&user_id, &display_name, reason, attempts + 1, joined);
                } else {
                    let message = match unread {
                        CheckReason::Unread { groups: false, .. } => format!(
                            "Could not read the profile of {display_name} ({user_id}), so their rank, age and pronouns were not checked."
                        ),
                        _ => format!(
                            "Could not read which groups {display_name} ({user_id}) is in, so they were not checked against the watched or auto-ban groups."
                        ),
                    };
                    tracing::warn!("{message}");
                    self.deps.ui.append_cli_output(&message);
                }
            }
            if act {
                self.enforce_auto_ban(
                    &display_name,
                    &user_id,
                    &outcome.auto_ban_matches,
                    outcome.auto_ban_exempt.as_ref(),
                )
                .await;
            }
        }
    }

    /// Queues a check, in place of any already waiting for the same person.
    fn defer_check(
        &mut self,
        user_id: &str,
        display_name: &str,
        reason: CheckReason,
        attempts: u32,
        joined: Option<NaiveDateTime>,
    ) {
        self.deferred_checks.retain(|check| check.user_id != user_id);
        self.deferred_checks.push(DeferredCheck {
            user_id: user_id.to_string(),
            display_name: display_name.to_string(),
            reason,
            attempts,
            joined,
        });
    }

    fn say(&mut self, user_id: &str, callout: Option<&Callout>) {
        let Some(Callout { line, chime, routine }) = callout else { return };
        if *routine && self.covered_by_raid_alert(user_id) {
            return;
        }
        let marker = marker("join");
        if *routine {
            self.remember_routine(user_id, &marker);
        }
        match chime {
            Chime::Nuisance => self.deps.tts.speak_after_nuisance_alert(&marker, line),
            Chime::MixedLetters => self.deps.tts.speak_mixed_character_name_alert(&marker, line),
            Chime::None => self.deps.tts.speak(&marker, line),
        }
    }

    /// One desktop notification for everything a join check found that has a
    /// switch of its own turned on.
    fn notify(&self, user_id: &str, display_name: &str, outcome: &CheckOutcome) {
        let settings = &self.deps.settings;
        let routine = |notice: &Notice| matches!(notice, Notice::NewPlayer | Notice::Pronouns);
        let wanted = outcome.notices.iter().any(|notice| {
            let setting = match notice {
                Notice::WatchedUser => &settings.toast_notify_watched_users,
                Notice::WatchedGroup => &settings.toast_notify_watched_groups,
                Notice::NewPlayer => &settings.toast_notify_new_players,
                Notice::Name => &settings.toast_notify_mixed_character_names,
                Notice::Pronouns => &settings.toast_notify_suspicious_pronouns,
            };
            setting.get() && !(routine(notice) && self.raid.is_raider(user_id))
        });
        if wanted && settings.notify_desktop_enabled.get() {
            self.deps.ui.desktop_notification(display_name, outcome.advisory.as_deref().unwrap_or("Joined the lobby."));
        }
    }

    fn toast(&self, setting: &celeste_core::settings::file_valued::FileValued<bool>, title: &str, body: &str) {
        if self.deps.settings.notify_desktop_enabled.get() && setting.get() {
            self.deps.ui.desktop_notification(title, body);
        }
    }

    fn say_routine(&mut self, user_id: &str, line: &str) {
        let marker = marker("visit");
        self.remember_routine(user_id, &marker);
        self.deps.tts.speak(&marker, line);
    }

    fn remember_routine(&mut self, user_id: &str, marker: &str) {
        const KEEP: usize = 300;
        self.routine_callouts.push_back((user_id.to_string(), marker.to_string()));
        if self.routine_callouts.len() > KEEP {
            self.routine_callouts.pop_front();
        }
    }

    /// Whether the raid alert was spoken in place of what would be said
    /// about this account.
    fn covered_by_raid_alert(&self, user_id: &str) -> bool {
        self.raid_spoken && self.raid.is_raider(user_id)
    }

    /// Whether this join makes it a raid, and if so says it once.
    fn watch_for_raid(&mut self, timestamp: NaiveDateTime, display_name: &str, user_id: &str, outcome: &CheckOutcome) {
        let settings = &self.deps.settings;
        if !settings.advisory_flag_raid.get()
            || self.client_user_id.as_deref() == Some(user_id)
            || self.deps.staff_list.is_id(user_id)
        {
            return;
        }
        let who = celeste_core::raid_watch::Arrival {
            account_age: outcome.account_age,
            trust_rank: outcome.trust_rank,
            in_bad_group: outcome
                .watched_memberships
                .iter()
                .any(|group| matches!(group.kind.as_str(), "MALICIOUS" | "NUISANCE")),
        };
        let threshold = settings.raid_accounts.get().clamp(3, 80) as usize;
        let now = std::time::Instant::now();
        let Some(start) = self.raid.record_join(user_id, display_name, timestamp, now, who, threshold) else { return };

        let written = start.written();
        tracing::warn!("{written}");
        self.deps.ui.append_cli_output(&format!("\u{26a0} {written} Nothing has been done about it."));
        self.raid_spoken = self.deps.settings.announce_raid.get();
        if self.raid_spoken {
            // They would otherwise all be read out before the alert.
            let raid = &self.raid;
            let (covered, others): (std::collections::VecDeque<_>, _) =
                std::mem::take(&mut self.routine_callouts).into_iter().partition(|(id, _)| raid.is_raider(id));
            self.routine_callouts = others;
            self.deps.tts.withdraw(&covered.into_iter().map(|(_, marker)| marker).collect::<Vec<_>>());
            self.deps.tts.speak_after_nuisance_alert(&marker("raid"), &start.spoken());
        }
        // The one joining now has no row yet, and gets its mark with it.
        for raider in self.raid.accounts().iter().filter(|raider| raider.user_id != user_id) {
            self.deps.ui.player_update(false, &raider.user_id, &mut |player| player.raider = true);
        }
        self.raid_saved = 0;
        self.save_raid(self.raid.accounts());
        self.post_raid(
            "Possible raid",
            written,
            "Celeste has done nothing about it. The full list follows when it is over.",
            Vec::new(),
        );
    }

    /// Keeps the raid's list on disk up to date, and closes it when it is
    /// over.
    fn follow_raid(&mut self, now: std::time::Instant) {
        if !self.deps.settings.advisory_flag_raid.get() {
            // Turned off in the middle of one. The list so far is on disk.
            self.raid.end();
        }
        if self.raid.accounts().len() > self.raid_saved {
            self.raid_saved = self.raid.accounts().len();
            self.save_raid(self.raid.accounts());
        }
        if let Some(accounts) = self.raid.end_if_over(now) {
            self.raid_over(accounts);
        }
    }

    /// What there is to finish before Celeste closes. A raid's list was only
    /// posted once it was over, so closing in the middle of one lost it.
    async fn close(&mut self) {
        if let Some(posted) = self.raid.end().and_then(|accounts| self.raid_over(accounts)) {
            let _ = posted.await;
        }
    }

    fn raid_over(&self, accounts: Vec<celeste_core::raid_watch::Raider>) -> Option<tokio::task::JoinHandle<()>> {
        let saved = match self.save_raid(&accounts) {
            Some(folder) => format!("The list is in {}.", folder.display()),
            None => "The list could not be saved.".to_string(),
        };
        let message = format!("The raid is over: {} accounts took part.", accounts.len());
        tracing::info!("{message}");
        // The names in it may have been written there to get those people
        // banned, so it isn't handed out ready to paste.
        if self.log_untrusted {
            self.deps.ui.append_cli_output(&format!(
                "{message} {saved} Don't ban from it: this world has been writing fake join lines, so people in it may never have been here."
            ));
            return self.post_raid(
                "Raid over",
                message,
                "The list is not attached: this world has been writing fake join lines into VRChat's log, so people in it may never have been here. It is in the `raids` folder of Celeste's data folder.",
                Vec::new(),
            );
        }
        self.deps.ui.append_cli_output(&format!("{message} {saved} Check it before banning: a real newcomer may be in it."));
        let ids = celeste_core::raid_watch::id_lists(&accounts);
        let several = ids.len() > 1;
        let mut files = vec![("raid-details.tsv".to_string(), celeste_core::raid_watch::details(&accounts))];
        files.extend(ids.into_iter().enumerate().map(|(number, list)| {
            (if several { format!("raid-ids-{}.txt", number + 1) } else { "raid-ids.txt".to_string() }, list)
        }));
        self.post_raid(
            "Raid over",
            message,
            "The ids are attached, ready for `/vrchat-user-ban-multi`, in as many files as its form needs. Read the details first: real newcomers can arrive in the middle of a raid, and joins are read from VRChat's log, which a world can write fake lines into.",
            files,
        )
    }

    /// Writes the ids alone, for pasting, and the same accounts with their
    /// details. Returns the folder.
    fn save_raid(&self, accounts: &[celeste_core::raid_watch::Raider]) -> Option<std::path::PathBuf> {
        use celeste_core::{file_backups::write_keep, raid_watch};
        let folder = self.deps.settings.data_dir.join("raids");
        let name = accounts.first()?.first_joined.format("raid-%Y-%m-%d-%H%M%S");
        // An empty line where the ban form is full.
        let ids = raid_watch::id_lists(accounts).join("\n");
        let saved = write_keep(&folder.join(format!("{name}-ids.txt")), &ids, 0)
            .and_then(|()| write_keep(&folder.join(format!("{name}-details.tsv")), &raid_watch::details(accounts), 0));
        if let Err(error) = saved {
            tracing::warn!(%error, "Could not save the raid's list");
            return None;
        }
        raid_watch::forget_old_lists(&folder);
        Some(folder)
    }

    fn post_raid(
        &self,
        title: &'static str,
        summary: String,
        advice: &'static str,
        files: Vec<(String, String)>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if !self.is_in_group_instance {
            return None;
        }
        let post = crate::emitter::RaidPost { title, summary, advice, files };
        let (emitter, ui) = (self.deps.emitter.clone(), self.deps.ui.clone());
        let location = self.client_location.clone().unwrap_or_default();
        // In its own task: Discord may take a while.
        Some(tokio::spawn(async move {
            if emitter.emit_raid(&location, &post).await == Some(false) {
                ui.append_cli_output(&format!("\"{title}\" could not be posted to Discord. The list is in the raids folder."));
            }
        }))
    }

    /// Lets a ban that failed for a reason that may pass be tried again, and
    /// says in Discord when it won't be.
    async fn retry_auto_ban(&mut self, user_id: &str, display_name: &str, why: &str) {
        self.auto_ban_attempted.remove(user_id);
        let failures = self.auto_ban_failures.entry(user_id.to_string()).or_default();
        *failures += 1;
        if *failures >= MAX_BAN_ATTEMPTS {
            self.auto_ban_failed(user_id, display_name, why).await;
        } else if !self.deferred_checks.iter().any(|check| check.user_id == user_id) {
            // Any check that is waiting already tries the ban as well.
            self.defer_check(user_id, display_name, CheckReason::BanFailed, 0, None);
        }
    }

    /// Tells Discord about a ban that failed: once for each person, and
    /// everybody after the first together. In a raid that is most of it.
    async fn auto_ban_failed(&mut self, user_id: &str, display_name: &str, why: &str) {
        if !self.failed_bans_told.insert(user_id.to_string()) {
            return;
        }
        let failed = FailedBan { user_id: user_id.to_string(), display_name: display_name.to_string(), why: why.to_string() };
        if let Some(first) = self.failed_bans.add(failed, std::time::Instant::now()) {
            self.post_failed_bans(&[first]).await;
        }
    }

    async fn post_failed_bans(&self, failed: &[FailedBan]) {
        const LISTED: usize = 10;
        match failed {
            [] => {}
            [one] => {
                self.deps.emitter.emit_action_failure("Automatic ban", Some((&one.user_id, &one.display_name)), &one.why).await;
            }
            [first, ..] => {
                let people: Vec<String> = failed.iter().map(|ban| format!("{} ({})", ban.display_name, ban.user_id)).collect();
                let why: String = first.why.chars().take(300).collect();
                let text = format!("{why}\n{}", celeste_core::gather::first_lines(&people, LISTED));
                self.deps.emitter.emit_action_failure(&format!("Automatic ban of {} people", failed.len()), None, &text).await;
            }
        }
    }

    async fn follow_failed_bans(&mut self, now: std::time::Instant) {
        let failed = self.failed_bans.take_due(now);
        self.post_failed_bans(&failed).await;
    }

    /// Whether there is anything to do that no line in the log will wake.
    fn has_something_waiting(&self) -> bool {
        self.has_pending_checks() || !self.ratings_due.is_empty() || self.raid.is_active() || self.failed_bans.is_waiting()
    }

    /// Whether any catch-up check is still waiting for a VRChat client.
    pub fn has_pending_checks(&self) -> bool {
        !self.deferred_checks.is_empty() || (self.group_unconfirmed && self.is_tailer_live)
    }

    /// Re-attempts the queued catch-up checks, now that a client may exist.
    /// A no-op that costs one lock read when it still does not.
    pub async fn retry_pending_checks(&mut self) {
        self.confirm_group_instance().await;
        if self.deferred_checks.is_empty() {
            return;
        }
        self.run_deferred_checks().await;
    }

    /// Port of `checkPlayer`: every join check, the advisory they build and
    /// the single combined TTS callout at the end.
    ///
    /// `present` is `None` for someone joining right now. Otherwise they are
    /// in the table already, the checks are paced, and it says what may be
    /// spoken.
    async fn check_player(&mut self, present: Option<Speech>, display_name: &str, user_id: &str) -> CheckOutcome {
        if present.is_some() {
            self.check_player_limiter.wait().await;
        }
        let quiet = present == Some(Speech::Nothing);

        let mut outcome = CheckOutcome::new();
        let mut advisories: Vec<String> = Vec::new();
        let mut tts_parts: Vec<String> = Vec::new();
        // When set, the combined callout is preceded by the bundled
        // nuisance alarm tone.
        let mut nuisance_chime = false;
        // When set, it is preceded by the mixed-letter alert tone instead,
        // unless the nuisance tone is also due: only one plays, and the
        // nuisance one is the more urgent.
        let mut mixed_chime = false;

        if self.client_user_id.as_deref() != Some(user_id)
            && celeste_core::names::has_mixed_letter_scripts(display_name)
        {
            let wanted = self.deps.settings.advisory_show_mixed_character_names.get();
            if wanted {
                add_advisory(&mut advisories, Some(&celeste_core::names::mixed_letter_advisory(display_name)));
                outcome.notices.push(Notice::Name);
            }
            // Part of the one combined call-out rather than a call-out of
            // its own, so the name is said once with everything else known
            // about this account: "harm342 joined the lobby. Greek letters
            // in name. Watched group: Raiders."
            if !quiet && wanted && self.deps.settings.announce_mixed_character_names.get() {
                tts_parts.push(celeste_core::names::mixed_letter_clause(display_name));
                mixed_chime = true;
            }
        }

        self.deps.staff_list.record_name(user_id, display_name);
        if self.client_user_id.as_deref() != Some(user_id)
            && !self.deps.staff_list.is_id(user_id)
            && self.deps.settings.advisory_show_mixed_character_names.get()
        {
            let speak = !quiet && self.deps.settings.announce_mixed_character_names.get();
            if let Some(likeness) = self.lookalike_of(user_id, display_name) {
                add_advisory(&mut advisories, Some(&format!("Name looks like {likeness}")));
                outcome.notices.push(Notice::Name);
                if speak {
                    tts_parts.push(format!(
                        "Name looks like {}.",
                        celeste_core::names::sanitize_name_for_speech(&likeness)
                    ));
                    mixed_chime = true;
                }
            }
            if celeste_core::names::has_hidden_characters(display_name) {
                add_advisory(&mut advisories, Some("Hidden characters in name"));
                outcome.notices.push(Notice::Name);
                if speak {
                    tts_parts.push("Hidden characters in name.".to_string());
                    mixed_chime = true;
                }
            }
        }

        // check user
        if let Some(watched_user) = self.deps.watched_users.get_watched_entity(user_id) {
            self.deps.watched_users.record_seen_name(user_id, display_name);
            if !watched_user.silent {
                let wanted = self.deps.settings.advisory_show_watched_users.get();
                if wanted {
                    add_advisory(&mut advisories, watched_user.message.as_deref());
                    outcome.priority = outcome.priority.max(watched_user.priority);
                    outcome.notices.push(Notice::WatchedUser);
                }
                if !quiet && wanted && self.deps.settings.announce_watched_users.get() {
                    if let Some(message) = watched_user.message.as_deref() {
                        if !message.trim().is_empty() {
                            tts_parts.push(end_dot(message));
                        }
                    }
                }
            }
        }

        let user = match self.vrchat().await {
            // Java's `getUser(userId)` is nominally ALWAYS_FETCH, but its
            // cache returns a too-old in-memory entry anyway — the LRU hit
            // ignores minEpoch (see `json_cache.rs`) — so in practice Java
            // fetches a given player's profile *once* and serves the rest of
            // the session from memory. This port deliberately fixed that
            // bug, which made ALWAYS_FETCH honest and, as a side effect,
            // turned the join path — the hottest path there is — into one
            // live API call per join.
            //
            // Re-fetching a profile every time the same person walks back in
            // buys nothing: trust rank and date-joined don't change minute
            // to minute. A short max-age restores Java's effective behaviour
            // without its unbounded staleness, and keeps a busy instance
            // from spending its rate limit on profiles it already has.
            Some(client) => match client
                .get_user_cached(user_id, join_check_max_age())
                .await
            {
                Ok(user) => Some(user),
                Err(err) => {
                    // This was `debug!`, so a failed lookup was invisible at
                    // any normal log level — while the visible result is a
                    // player whose trust rank reads "Unknown" and whose
                    // account age is blank, with nothing anywhere saying
                    // why. If VRChat is rate-limiting, or the session has
                    // expired, or the id is negative-cached, this is the
                    // line that says so.
                    tracing::warn!(
                        "Could not look up {user_id} for join checks, so their trust rank, \
                         account age and pronouns will be blank: {err}"
                    );
                    outcome.profile_unread = !celeste_vrchat::entity_cache::is_not_found(&err);
                    if outcome.profile_unread {
                        add_advisory(&mut advisories, Some("Profile not checked yet"));
                    }
                    None
                }
            },
            None => {
                // Everything profile-derived silently stays blank without a
                // session: account age, pronouns, trust rank, age
                // verification, and the watched-group check. Say so once,
                // rather than leaving empty columns to be interpreted as
                // "this player has no data".
                if !self.warned_no_vrchat_session {
                    self.warned_no_vrchat_session = true;
                    tracing::warn!(
                        "Not signed in to VRChat: account age, pronouns, trust rank, 18+ status and watched-group \
                         checks are unavailable until a VRChat login succeeds"
                    );
                    self.deps.ui.append_cli_output(
                        "Not signed in to VRChat - account age, pronouns, rank, 18+ and watched-group checks are \
                         unavailable until VRChat login succeeds.",
                    );
                }
                None
            }
        };

        // check groups
        let checked_groups = match self.group_checks_of(user_id).await {
            Ok(checked) => {
                if checked.incomplete {
                    outcome.groups_unread = true;
                    add_advisory(&mut advisories, Some("Groups not checked yet"));
                }
                Some(checked)
            }
            Err(GroupsUnread { ask_again, asked }) => {
                outcome.groups_unread = ask_again;
                if asked && ask_again {
                    add_advisory(&mut advisories, Some("Groups not checked yet"));
                }
                None
            }
        };
        let watched_groups = checked_groups.as_ref().map(|checked| checked.watched.clone()).unwrap_or_default();
        let auto_ban_matches = checked_groups.as_ref().map(|checked| checked.auto_ban.clone()).unwrap_or_default();
        outcome.group_count = checked_groups.as_ref().map(|checked| checked.total);
        // Record the standing only when the lookup actually succeeded.
        // "In nothing" is evidence against a lead and is worth keeping;
        // "could not check" must stay absent rather than be rendered as
        // the same thing.
        // Push the full set to the row so the desktop can lay them out
        // by type; the advisory string can only ever show the first few.
        if let Some(checked) = &checked_groups {
            let memberships: Vec<celeste_core::watched_membership::WatchedMembership> = checked
                .watched
                .iter()
                .map(|hit| celeste_core::watched_membership::WatchedMembership {
                    group_id: hit.group.id.clone(),
                    kind: hit.group.r#type.as_str().to_string(),
                    current_name: hit.current_name.clone(),
                    message: hit.group.message.clone(),
                    hidden: hit.hidden,
                    critical: hit.group.critical,
                    silent: hit.group.silent,
                })
                .collect();
            // Catch-up rows already exist (the roster adds them before the
            // deferred checks run), so push straight to them; the live path
            // has no row yet and takes delivery through the outcome.
            if present.is_some() {
                let queued = memberships.clone();
                self.deps.ui.player_update(true, user_id, &mut |player| {
                    player.watched_memberships = queued.clone();
                });
            }
            outcome.watched_memberships = memberships;
        }
        if let Some(checked) = &checked_groups {
            self.watched_group_profiles.insert(
                user_id.to_string(),
                celeste_core::crash_watch::WatchedGroupProfile::from_types(
                    checked.watched.iter().map(|hit| hit.group.r#type.as_str()),
                ),
            );
        } else {
            self.watched_group_profiles.remove(user_id);
        }
        if !watched_groups.is_empty() {
            let show_groups = self.deps.settings.advisory_show_watched_groups.get();
            if let Some(first) = watched_groups.iter().find(|hit| !hit.group.silent) {
                if !quiet && show_groups && self.deps.settings.announce_watched_groups.get() {
                    // Spoken callouts keep the moderator's own wording only:
                    // rename and visibility notes are for reading, not for
                    // lengthening every TTS line.
                    let messages: Vec<String> = watched_groups
                        .iter()
                        .filter(|hit| !hit.group.silent)
                        .filter_map(|hit| hit.group.message.clone())
                        .filter(|message| !message.trim().is_empty())
                        .collect();
                    let clause = match messages.len() {
                        0 => "in a watched group".to_string(),
                        1 => format!("Watched group: {}", messages[0]),
                        _ => format!("Watched groups: {}", messages.join(", ")),
                    };
                    tts_parts.push(end_dot(&clause));
                }
                if show_groups {
                    outcome.notices.push(Notice::WatchedGroup);
                }
                outcome.priority = outcome.priority.max(first.group.priority);
            }
            if show_groups {
                for hit in &watched_groups {
                    add_advisory(&mut advisories, watched_group_advisory(hit).as_deref());
                }
            }
            outcome.text_color = watched_groups.iter().find_map(|hit| hit.group.r#type.text_color());
        }

        if !auto_ban_matches.is_empty() {
            let labels = auto_ban_matches
                .iter()
                .map(|group| group.last_seen_name.as_deref().unwrap_or(&group.id))
                .collect::<Vec<_>>()
                .join(", ");
            // A moderator is exempt from the ban but not from the callout:
            // whoever runs Celeste should still see which lists the account
            // is in, and the row stays red at the top either way so it
            // cannot be missed.
            let staff_group = checked_groups
                .as_ref()
                .and_then(|checked| checked.staff_group.clone());
            let incomplete = checked_groups.as_ref().is_some_and(|checked| checked.incomplete);
            let exemption = self.auto_ban_exemption(user_id, staff_group, incomplete).await;
            let advisory = match &exemption {
                Some(exempt) => format!("AUTO-BAN GROUP: {labels} - NOT BANNED, {}", exempt.reason()),
                None => format!("AUTO-BAN GROUP: {labels}"),
            };
            add_advisory(&mut advisories, Some(&advisory));
            outcome.text_color = Some((235, 95, 95));
            outcome.priority = i32::MAX;
            outcome.auto_ban_exempt = exemption;
            outcome.auto_ban_matches = auto_ban_matches;
        }

        let before_profile = tts_parts.len();
        if let Some(user) = &user {
            outcome.age_verification_status = user.age_verification_status.clone();
            outcome.trust_rank = TrustRank::of(user.tags.as_deref());
            if (user.tags.is_none() || user.date_joined.is_none()) && !std::mem::replace(&mut self.profiles_told, true) {
                let message = format!("VRChat's answer about {display_name} has no rank or no account age that Celeste can read. If the table shows none for anybody, VRChat has changed something, and new accounts and ranks can't be checked until Celeste is updated.");
                tracing::warn!("{message}");
                self.deps.ui.append_cli_output(&message);
            }
            outcome.pronouns = user.pronouns.clone();

            // check new user
            let show_new = self.deps.settings.advisory_show_new_players.get();
            let announce_new = show_new && self.deps.settings.announce_new_players.get();
            if let Some(date_joined) = user.date_joined {
                let today = Utc::now().date_naive();
                let account_age_days = today.num_days_from_ce() as i64 - date_joined.num_days_from_ce() as i64;
                outcome.account_age = Some(period_between(date_joined, today));
                if (show_new || (!quiet && announce_new))
                    && account_age_days <= self.deps.settings.announce_players_newer_than_days.get() as i64
                {
                    let days = account_age_days.to_string();
                    let unit = if account_age_days == 1 { "day" } else { "days" };
                    if show_new {
                        add_advisory(
                            &mut advisories,
                            Some(&format!("New account: {days} {unit}")),
                        );
                        outcome.notices.push(Notice::NewPlayer);
                    }
                    if !quiet && announce_new {
                        tts_parts.push(format!("New, {days} {unit}."));
                    }
                }
            }

            // check pronouns
            if celeste_core::features::pronouns_enabled() && self.deps.settings.flag_suspicious_pronouns.get() {
                let flagged = celeste_core::pronoun_validator::flag_reason(
                    user.pronouns.as_deref(),
                    Some(&self.deps.pronoun_lists),
                );
                if flagged.is_some() {
                    let wanted = self.deps.settings.advisory_show_suspicious_pronouns.get();
                    outcome.pronouns_flagged = wanted;
                    if wanted {
                        add_advisory(
                            &mut advisories,
                            Some("\u{26a0} Suspicious pronouns"),
                        );
                        outcome.notices.push(Notice::Pronouns);
                    }
                    if !quiet && wanted && self.deps.settings.announce_suspicious_pronouns.get() {
                        let label = "Suspicious pronouns";
                        let pronouns = user.pronouns.as_deref().unwrap_or_default();
                        tts_parts.push(format!("{label}: {}", end_dot(&celeste_core::names::sanitize_text_for_speech(pronouns))));
                    }
                }
            }

            // check trust rank — Nuisance warrants a flag plus an alarm
            // chime; Visitor is opt-in.
            match outcome.trust_rank {
                TrustRank::Nuisance => {
                    if self.deps.settings.advisory_flag_nuisance_rank.get() {
                        add_advisory(&mut advisories, Some("\u{26a0} Nuisance rank"));
                        outcome.priority = outcome.priority.max(1000);
                    }
                    if !quiet && self.deps.settings.announce_nuisance_rank.get() {
                        tts_parts.push("Nuisance rank".to_string());
                        nuisance_chime = true;
                    }
                }
                TrustRank::Visitor => {
                    if self.deps.settings.advisory_flag_visitor_rank.get() {
                        add_advisory(&mut advisories, Some("Visitor"));
                    }
                    if !quiet && self.deps.settings.announce_visitor_rank.get() {
                        tts_parts.push("Visitor".to_string());
                    }
                }
                _ => {}
            }
        }

        // Bot indicator. Some automation services are advertised in the
        // bio of the accounts running them, which is the cheapest signal
        // there is: nothing to observe over time, just a string.
        //
        // The bio lives on the public-profile endpoint rather than on the
        // user, so this is one more request per join. It is only made
        // while one of the two settings is on, and it shares the join
        // cache's max-age with the user lookup above for the same reason:
        // a bio does not change minute to minute.
        //
        // Nothing here acts, and nothing should. A bio is text its owner
        // typed, so it can be a joke or a frame-up as easily as a
        // confession. This raises the advisory and the call-out a watched
        // group would, and a person decides what to do about it.
        let flag_bot = self.deps.settings.advisory_flag_bot_indicator.get();
        let announce_bot = self.deps.settings.announce_bot_indicator.get();
        if (flag_bot || announce_bot) && self.client_user_id.as_deref() != Some(user_id) {
            if let Some(client) = self.vrchat().await {
                match client
                    .get_public_profile_cached(user_id, join_check_max_age())
                    .await
                {
                    Ok(profile) => {
                        let bio = profile.bio.unwrap_or_default();
                        if let Some(marker) = self.deps.bot_markers.matched(&bio) {
                            if flag_bot {
                                add_advisory(
                                    &mut advisories,
                                    Some(&format!("\u{26a0} Bot indicator: {marker} in bio")),
                                );
                                outcome.priority = outcome.priority.max(1000);
                            }
                            if !quiet && announce_bot {
                                tts_parts.push(format!("Bot indicator, {marker} in bio."));
                            }
                        }
                    }
                    // Only a missing signal, and the warning for a failed
                    // user lookup above already covers a dead session.
                    Err(err) => tracing::debug!(
                        "Could not read {user_id}'s bio for the bot-indicator check: {err}"
                    ),
                }
            }
        }

        let profile_news = tts_parts.len() > before_profile;

        // One combined callout, e.g. "Vex joined the lobby. Watched groups:
        // Raiders, Trolls. New, 5 days."
        // The groups that could be read were called out the first time.
        let still_incomplete = checked_groups.as_ref().is_some_and(|checked| checked.incomplete);
        let news = match present {
            Some(Speech::News { groups, profile }) => {
                let news = (groups && !still_incomplete && outcome.watched_memberships.iter().any(|group| !group.silent)) || (profile && profile_news);
                if !news {
                    outcome.notices.clear();
                }
                news
            }
            _ => true,
        };
        if !quiet && news && !tts_parts.is_empty() {
            let mut line = format!(
                "{} {} the lobby.",
                celeste_core::names::sanitize_name_for_speech(display_name),
                if present.is_none() { "joined" } else { "is in" }
            );
            for part in &tts_parts {
                line.push(' ');
                line.push_str(part);
            }
            outcome.callout = Some(Callout {
                line,
                chime: match (nuisance_chime, mixed_chime) {
                    (true, _) => Chime::Nuisance,
                    (_, true) => Chime::MixedLetters,
                    _ => Chime::None,
                },
                routine: !mixed_chime
                    && outcome.auto_ban_matches.is_empty()
                    && self.deps.watched_users.get_watched_entity(user_id).is_none_or(|watched| watched.silent)
                    && outcome.watched_memberships.iter().all(|group| group.silent),
            });
        }

        outcome.advisory = format_advisories(&advisories);
        outcome
    }

    /// Port of `watchedGroupsOf`.
    ///
    /// One watched-group match, with the two facts that live on the
    /// *membership* rather than on the watched entry: what VRChat currently
    /// calls the group, and whether this user has hidden their membership.
    ///
    /// Both arrive in the same `/users/{id}/groups` response that produces
    /// the match, so carrying them costs nothing extra.
    ///
    /// Java additionally repeats the lookup under each configured alternate
    /// VRChat account, so a membership hidden from the main account can
    /// still be seen. Celeste has one account, so this is its view only.
    async fn group_checks_of(
        &self,
        user_id: &str,
    ) -> Result<GroupChecks, GroupsUnread> {
        // An error means Celeste could not look, which is not the same as
        // looking and finding nothing. Returning an empty list for both
        // let a failed lookup be reported as "in no watched groups" - an
        // absence of information presented as an absence of doubt, on a
        // window that names somebody.
        let Some(client) = self.vrchat().await else {
            tracing::debug!("No VRChat session; cannot check watched groups for {user_id}");
            return Err(GroupsUnread { ask_again: true, asked: false });
        };
        let groups = match client.get_user_groups(user_id).await {
            Ok(groups) => groups,
            Err(err) => {
                tracing::warn!("Could not read groups for {user_id}: {err}");
                let ask_again = !celeste_vrchat::entity_cache::is_not_found(&err);
                return Err(GroupsUnread { ask_again, asked: true });
            }
        };
        let total = groups.len();
        let mut watched: Vec<WatchedGroupHit> = Vec::new();
        let mut auto_ban = Vec::new();
        let mut staff_group = None;
        let mut incomplete = false;
        for membership in groups {
            let Some(group_id) = membership.group_id.clone() else {
                incomplete = true;
                continue;
            };

            if let Some(mut group) = self.deps.auto_ban_groups.get(&group_id) {
                if let Some(name) = membership.name.as_deref() {
                    self.deps.auto_ban_groups.record_seen_name(&group_id, name);
                    group.last_seen_name = Some(name.to_string());
                }
                auto_ban.push(group);
            }

            let Some(group) = self.deps.watched_groups.get_watched_group(&group_id) else { continue };

            if group.r#type == celeste_core::watched_groups::WatchedGroupType::Staff {
                staff_group = Some(
                    group
                        .last_seen_name
                        .clone()
                        .unwrap_or_else(|| group.id.clone()),
                );
            }

            // Learn the current name from the response we already have. A
            // watched entry is keyed by id and holds no name, so without
            // this a rename is undetectable by anyone reading the list.
            let renamed_from = membership
                .name
                .as_deref()
                .and_then(|name| self.deps.watched_groups.record_seen_name(&group_id, name));
            if let Some(previous) = &renamed_from {
                tracing::warn!(
                    group_id,
                    previous = previous.as_str(),
                    current = membership.name.as_deref().unwrap_or(""),
                    "Watched group has been renamed"
                );
            }

            watched.push(WatchedGroupHit {
                group,
                current_name: membership.name.clone(),
                renamed_from,
                hidden: membership
                    .member_visibility
                    .as_deref()
                    .is_some_and(|visibility| visibility.eq_ignore_ascii_case("hidden")),
            });
        }
        // The first one gives the row its place and colour, so the one that
        // matters most goes first.
        watched.sort_by_key(|hit| (hit.group.silent, std::cmp::Reverse((hit.group.priority, hit.group.critical))));
        auto_ban.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(GroupChecks {
            incomplete,
            watched,
            auto_ban,
            staff_group,
            total,
        })
    }

    /// Who this name is made to look like, as "staff member X" or "watched
    /// user X", when a different account with a lookalike name is on the
    /// staff list or the watched-users list.
    fn lookalike_of(&self, user_id: &str, display_name: &str) -> Option<String> {
        let skeleton = celeste_core::names::name_skeleton(display_name)?;
        let matches = |name: &str| celeste_core::names::name_skeleton(name).as_deref() == Some(skeleton.as_str());
        if let Some((_, name)) = self
            .deps
            .staff_list
            .known_names()
            .into_iter()
            .find(|(id, name)| id != user_id && matches(name))
        {
            return Some(format!("staff member {name}"));
        }
        self.deps
            .watched_users
            .get_all()
            .into_iter()
            .filter(|entity| entity.id != user_id)
            .find_map(|entity| entity.last_seen_name.filter(|name| matches(name)))
            .map(|name| format!("watched user {name}"))
    }

    /// Whether Celeste has been told where moderators come from, which is
    /// the precondition for banning anyone automatically.
    ///
    /// One source is enough: an owner who keeps a real staff list should not
    /// also have to tag a group, and an owner who runs staff through a
    /// moderation group should not have to maintain a list.
    fn auto_ban_configured(&self) -> bool {
        !self.deps.staff_list.get_ids().is_empty()
            || self.deps.watched_groups.has_staff_group()
    }

    /// Why this account must not be auto-banned, if it must not be.
    ///
    /// The staff list is free to consult, so it goes first. The group role
    /// check is there because some groups grant moderation through a role
    /// rather than through Celeste's staff list, and an owner who never
    /// filled that list in would otherwise have Celeste ban their own
    /// moderators.
    ///
    /// The secret staff list is deliberately *not* consulted. Despite the
    /// name it is not a second staff roster: it governs who may read whose
    /// moderation history (`should_redact`), not who holds authority, and
    /// nothing in the live player list consults it today.
    async fn auto_ban_exemption(
        &self,
        user_id: &str,
        staff_group: Option<String>,
        incomplete: bool,
    ) -> Option<Exemption> {
        // Asked first so the row never claims a ban the gate forbids. The
        // enforcer repeats the check to name the commands that fix it; the
        // condition itself lives in one place.
        if !self.auto_ban_configured() {
            return Some(Exemption::Staff("automatic ban is not configured".to_string()));
        }
        if self.deps.staff_list.is_id(user_id) {
            return Some(Exemption::Staff("on the staff list".to_string()));
        }
        if let Some(group) = staff_group {
            return Some(Exemption::Staff(format!("in the staff group {group}")));
        }
        // "Could not check" is not "no". Erring towards the ban would ban a
        // moderator because a lookup failed, and a ban is the harder thing
        // to undo.
        if incomplete {
            return Some(Exemption::Unknown("not all of their groups could be read".to_string()));
        }
        let group_id = self.group_id()?;
        let Some(client) = self.vrchat().await else {
            return Some(Exemption::Unknown("Celeste is not signed into VRChat".to_string()));
        };
        match client
            .user_has_any_group_permission(&group_id, user_id, MODERATOR_PERMISSIONS)
            .await
        {
            Ok(true) => Some(Exemption::Staff("holds moderator permissions in the group".to_string())),
            Ok(false) => None,
            Err(error) => {
                tracing::warn!(
                    %user_id,
                    %error,
                    "Could not check group permissions for an automatic-ban match; not banning"
                );
                Some(Exemption::Unknown("group permissions could not be checked".to_string()))
            }
        }
    }

    /// Which account Celeste is signed in as, and whether it may manage
    /// bans in `group_id`.
    ///
    /// This answers a question about the group, not about whoever just
    /// joined, but the two API calls behind it were being paid per join --
    /// during the raid this feature exists for, which is when the client
    /// can least afford them. Resolved once per group and reused; a role
    /// change mid-run is picked up on the next start.
    async fn auto_ban_preflight(
        &mut self,
        client: &VrChatClient,
        group_id: &str,
    ) -> Result<AutoBanPreflight, String> {
        if let Some(preflight) = self
            .auto_ban_preflight
            .as_ref()
            .filter(|preflight| preflight.group_id == group_id)
        {
            return Ok(preflight.clone());
        }
        let current_user = client
            .get_current_user()
            .await
            .map_err(|error| format!("Celeste's VRChat account could not be verified ({error})"))?;
        let authorized = client
            .self_has_group_permission(group_id, &current_user.id, PERMISSION_GROUP_BANS_MANAGE)
            .await
            .map_err(|error| {
                format!("Celeste's permissions in {group_id} could not be checked ({error})")
            })?;
        let preflight = AutoBanPreflight {
            group_id: group_id.to_string(),
            actor_id: current_user.id,
            actor_name: current_user.display_name,
            authorized,
        };
        // Only a yes is kept: after a no, somebody will go and grant the
        // permission, and Celeste should notice.
        if authorized {
            self.auto_ban_preflight = Some(preflight.clone());
        }
        Ok(preflight)
    }

    /// Applies the deliberately opt-in automatic group ban for a live join.
    ///
    /// VRChat's supported group API can ban a user from a group, which also
    /// prevents them re-entering its group instances. It does not expose the
    /// in-client `Kick User` action. Do not substitute `kick_group_member`
    /// here: that endpoint removes group membership and is not an instance
    /// kick.
    async fn enforce_auto_ban(
        &mut self,
        display_name: &str,
        user_id: &str,
        matches: &[AutoBanGroup],
        exempt: Option<&Exemption>,
    ) {
        if matches.is_empty() || !self.is_in_group_instance {
            return;
        }
        if !self.auto_ban_attempted.insert(user_id.to_string()) {
            return;
        }
        // The feature stays inert until Celeste has been told where
        // moderators come from, so a half-configured install cannot ban the
        // group's own staff. Phrased like the other setup refusals: say what
        // is missing and the command that fixes it.
        if !self.auto_ban_configured() {
            let message = format!(
                "Automatic ban is disabled for {display_name} ({user_id}): Celeste does not know who your staff are, so it will not ban anyone. Add them with `/staff-list add`, or mark your moderation group with `/watched-group set-type` as STAFF."
            );
            tracing::warn!("{message}");
            self.deps.ui.append_cli_output(&message);
            return;
        }

        let Some(group_id) = self.group_id() else { return };
        let matched_labels = matches
            .iter()
            .map(|group| group.last_seen_name.as_deref().unwrap_or(&group.id))
            .collect::<Vec<_>>()
            .join(", ");
        if let Some(exemption) = exempt {
            let reason = exemption.reason();
            // It is tried several times, and said once.
            if !self.auto_ban_failures.contains_key(user_id) {
                let message = format!("Automatic ban skipped for {display_name} ({user_id}): {reason}. Matched: {matched_labels}.");
                tracing::warn!("{message}");
                self.deps.ui.append_cli_output(&message);
            }
            if matches!(exemption, Exemption::Unknown(_)) {
                let why = format!("Celeste could not tell whether they are one of your moderators: {reason}.");
                self.retry_auto_ban(user_id, display_name, &why).await;
            }
            return;
        }
        if self.log_untrusted {
            let message = format!("Automatic ban held back for {display_name} ({user_id}): this instance's log has reported more joins than VRChat allows, so its joins can't be trusted. Matched: {matched_labels}.");
            tracing::warn!("{message}");
            self.deps.ui.append_cli_output(&message);
            return;
        }
        // The join that brought us here was read from VRChat's log, which a
        // world's scripts can write fake lines into. With this setting on,
        // a person decides: the request carries a Ban button, and pressing
        // it checks that moderator's own permission to ban.
        if self.deps.settings.auto_ban_asks_moderator.get() {
            let location = self.client_location.clone().unwrap_or_default();
            if self.deps.emitter.is_emitting(AUTO_BAN_REQUEST_EVENT).await {
                // In its own task: Discord may take a while, and what is
                // said should be what happened.
                let (emitter, ui, tts) = (self.deps.emitter.clone(), self.deps.ui.clone(), self.deps.tts.clone());
                let (user_id, display_name) = (user_id.to_string(), display_name.to_string());
                tokio::spawn(async move {
                    let posted = emitter.emit_auto_ban_request(&location, &user_id, &display_name, &matched_labels).await;
                    let spoken_name = celeste_core::names::sanitize_name_for_speech(&display_name);
                    if posted {
                        let message = format!("{display_name} ({user_id}) is in an auto-ban group ({matched_labels}). Asked a moderator to ban them in Discord.");
                        tracing::warn!("{message}");
                        ui.append_cli_output(&message);
                        tts.speak(&marker("auto-ban"), &format!("{spoken_name} is in an auto-ban group. Ban requested in Discord."));
                    } else {
                        let message = format!("{display_name} ({user_id}) is in an auto-ban group ({matched_labels}), but the request could not be posted to Discord. Nobody was banned.");
                        tracing::error!("{message}");
                        ui.append_cli_output(&message);
                        tts.speak_after_nuisance_alert(
                            &marker("auto-ban"),
                            &format!("{spoken_name} is in an auto-ban group. Discord could not be reached, so nobody has been asked to ban them."),
                        );
                    }
                });
            } else {
                let message = format!("{display_name} ({user_id}) is in an auto-ban group ({matched_labels}), but Celeste is set to ask a moderator and has nowhere to ask: connect Discord and set an Instance Enforcement channel. Nobody was banned.");
                tracing::warn!("{message}");
                self.deps.ui.append_cli_output(&message);
                let spoken_name = celeste_core::names::sanitize_name_for_speech(display_name);
                self.deps.tts.speak_after_nuisance_alert(
                    &marker("auto-ban"),
                    &format!("{spoken_name} is in an auto-ban group. Nobody has been asked to ban them."),
                );
            }
            return;
        }
        let Some(client) = self.vrchat().await else {
            let message = format!("Automatic ban could not run for {display_name} ({user_id}): Celeste is not signed into VRChat. Matched: {matched_labels}.");
            tracing::warn!("{message}");
            self.deps.ui.append_cli_output(&message);
            self.retry_auto_ban(user_id, display_name, "Celeste is not signed into VRChat.").await;
            return;
        };
        let preflight = match self.auto_ban_preflight(&client, &group_id).await {
            Ok(preflight) => preflight,
            Err(reason) => {
                let message = format!("Automatic ban could not run for {display_name} ({user_id}): {reason}");
                tracing::warn!("{message}");
                self.deps.ui.append_cli_output(&message);
                self.retry_auto_ban(user_id, display_name, &reason).await;
                return;
            }
        };
        if preflight.actor_id == user_id {
            let message = format!("Automatic ban skipped for {display_name} ({user_id}): this is the VRChat account signed into Celeste.");
            tracing::warn!("{message}");
            self.deps.ui.append_cli_output(&message);
            return;
        }
        if !preflight.authorized {
            let account = preflight.actor_label();
            let message = format!("Automatic ban could not run for {display_name} ({user_id}): {account} does not have permission to manage bans in {group_id}.");
            tracing::warn!("{message}");
            self.deps.ui.append_cli_output(&message);
            self.auto_ban_attempted.remove(user_id);
            self.auto_ban_failed(user_id, display_name, &format!("{account} does not have permission to manage bans in this group.")).await;
            return;
        }

        match client.ban_from_group(&group_id, user_id).await {
            Ok(_) => {
                let message = format!("Automatic group ban applied to {display_name} ({user_id}) in {group_id}; matched: {matched_labels}. VRChat will prevent re-entry. If the user remains in the current lobby, use VRChat's in-client Kick User action.");
                tracing::warn!("{message}");
                self.deps.ui.append_cli_output(&message);
                let spoken_name = celeste_core::names::sanitize_name_for_speech(display_name);
                self.deps.tts.speak(
                    &marker("auto-ban"),
                    &format!("Automatic group ban applied to {spoken_name}. If they remain in the lobby, use Kick User."),
                );
                self.deps.emitter.audit_entry_expected();
            }
            Err(error) => {
                // A ban that cleared the preflight and then failed anyway is
                // most often a role that changed underneath Celeste, so the
                // cached answer is discarded and the permission re-checked
                // live rather than trusted. Having lost ban permission
                // mid-session is the case a moderator must not miss, so it
                // carries the nuisance alarm tone rather than a log line.
                self.auto_ban_preflight = None;
                let lost_permission = match self.auto_ban_preflight(&client, &group_id).await {
                    Ok(preflight) => !preflight.authorized,
                    Err(_) => false,
                };
                if lost_permission {
                    let message = format!("Automatic group ban failed for {display_name} ({user_id}): the VRChat account signed into Celeste can no longer manage bans in {group_id}. Matched: {matched_labels}.");
                    tracing::error!("{message}");
                    self.deps.ui.append_cli_output(&message);
                    self.deps.tts.speak_after_nuisance_alert(
                        &marker("auto-ban"),
                        "Automatic ban failed. Celeste no longer has permission to ban in this group.",
                    );
                    self.auto_ban_failed(user_id, display_name, "The VRChat account signed into Celeste can no longer manage bans in this group.").await;
                } else {
                    let message = format!("Automatic group ban failed for {display_name} ({user_id}) in {group_id}; matched: {matched_labels}. VRChat reported: {error}");
                    tracing::error!("{message}");
                    self.deps.ui.append_cli_output(&message);
                    self.retry_auto_ban(user_id, display_name, &format!("VRChat reported: {error}")).await;
                }
            }
        }
    }

    /// A kick that took effect in this instance.
    ///
    /// **Not in Java**, which parses only the vote-kick line. This is the
    /// only local evidence of a kick by someone acting with VRChat-side
    /// authority instead of a group role: no `group.instance.kick` audit
    /// entry is written for it, so the audit poller cannot see it, and
    /// the target otherwise looks like they simply left.
    ///
    /// VRChat names no actor on this line, so the record says who was
    /// kicked and never by whom. Inferring an actor would be inventing a
    /// moderation record, which is worse than an incomplete one.
    fn log_player_kicked(&mut self, preamble: bool, timestamp: NaiveDateTime, display_name: String) {
        if preamble {
            return;
        }
        let user_id = self.display_name_to_user_id.get(&display_name).cloned();
        match &user_id {
            Some(user_id) => tracing::info!(
                "Kicked from the instance: {display_name} ({user_id}) at {timestamp} - VRChat does not name who kicked them"
            ),
            None => tracing::info!(
                "Kicked from the instance: {display_name} (user id unknown) at {timestamp} - VRChat does not name who kicked them"
            ),
        }
        self.deps.ui.append_cli_output(&match &user_id {
            Some(user_id) => format!("{display_name} ({user_id}) was kicked from the instance; VRChat does not record who did it."),
            None => format!("{display_name} was kicked from the instance; VRChat does not record who did it."),
        });
        if let Some(user_id) = &user_id {
            self.deps.ui.player_update(false, user_id, &mut |player| player.kicked = true);
        }
        // A group-role kick writes `group.instance.kick`; a VRChat-side one
        // writes nothing. Asking either way costs one poll and saves up to
        // a minute when there is something to find.
        self.deps.emitter.audit_entry_expected();
    }

    /// An instance warn that took effect in this instance.
    ///
    /// **Not in Java.** Unlike a kick, a group-role warn does write a
    /// `group.instance.warn` audit entry, so this is the fast half of the
    /// story and the audit poller supplies the rest: who issued it, the
    /// moderation thread, and the tags. The local line names no actor, so
    /// nothing here attributes the action -- it reports that the warn
    /// landed and brings the authoritative poll forward.
    fn log_player_warned(&mut self, preamble: bool, timestamp: NaiveDateTime, display_name: String) {
        if preamble {
            return;
        }
        let user_id = self.display_name_to_user_id.get(&display_name).cloned();
        match &user_id {
            Some(user_id) => tracing::info!(
                "Warned in the instance: {display_name} ({user_id}) at {timestamp} - the audit entry names who issued it"
            ),
            None => tracing::info!(
                "Warned in the instance: {display_name} (user id unknown) at {timestamp} - the audit entry names who issued it"
            ),
        }
        self.deps.ui.append_cli_output(&match &user_id {
            Some(user_id) => format!("{display_name} ({user_id}) was warned in the instance."),
            None => format!("{display_name} was warned in the instance."),
        });
        self.deps.emitter.audit_entry_expected();
    }

    /// Reports a `[ModerationManager]` line Celeste cannot parse — once
    /// per distinct shape, so a line repeated all session says it once.
    ///
    /// Moderation taken by someone with VRChat-side privileges rather than
    /// a group role produces no group audit entry, and locally the target
    /// just appears to leave, so there is nothing to log. If VRChat does
    /// write something, it arrives here. Shapes are keyed on the first few
    /// words, because the rest carries display names that differ every
    /// time.
    fn log_unrecognized_moderation(&mut self, preamble: bool, text: &str) {
        if preamble {
            return; // replaying old logs; don't re-report what was seen before
        }
        let shape: String = text.split_whitespace().take(6).collect::<Vec<_>>().join(" ");
        if !self.seen_moderation_shapes.insert(shape.clone()) {
            return;
        }
        tracing::warn!(
            "Unrecognized VRChat moderation line (Celeste cannot attribute this action): {text}"
        );
        self.deps.ui.append_cli_output(&format!("Unparsed moderation event from VRChat: {text}"));
        self.deps.emitter.audit_entry_expected();
    }

    /// Port of `log_vtkInit`.
    async fn log_vtk_init(
        &mut self,
        preamble: bool,
        timestamp: NaiveDateTime,
        target_display_name: String,
        actor_display_name: Option<String>,
    ) {
        if preamble {
            return;
        }
        let user_id = self.display_name_to_user_id.get(&target_display_name).cloned();
        let actor_id = actor_display_name.as_ref().and_then(|name| self.display_name_to_user_id.get(name).cloned());

        match (&actor_id, &actor_display_name) {
            (Some(actor_id), Some(actor_name)) => tracing::info!(
                "Vote-to-Kick initiated: {target_display_name} ({user_id:?}), started by {actor_name} ({actor_id})"
            ),
            _ => tracing::info!("Vote-to-Kick initiated: {target_display_name} ({user_id:?})"),
        }

        // A vote-kick is a local safety event, not a configured-group-only
        // event. Speak it in every instance when its dedicated TTS setting is
        // enabled; the visual advisory setting must not silently disable the
        // spoken warning.
        if self.deps.settings.announce_votes_to_kick.get() {
            let target = celeste_core::names::sanitize_name_for_speech(&target_display_name);
            let line = match &actor_display_name {
                Some(actor) if actor_id.is_some() => format!(
                    "Vote to kick against {target}, by {}.",
                    celeste_core::names::sanitize_name_for_speech(actor)
                ),
                _ => format!("Vote to kick against {target}."),
            };
            self.deps.tts.speak(&marker("vtk"), &line);
        }

        if self.deps.settings.advisory_show_votes_to_kick.get() {
            if let Some(user_id) = &user_id {
                self.deps.ui.player_update(false, user_id, &mut |player| player.set_vote_kick(true));
            }
        }
        self.toast(&self.deps.settings.toast_notify_votes_to_kick, &target_display_name, "A vote to kick them has started.");

        // Discord/group audit output and Celeste's stored group-moderation
        // history remain scoped to the configured group's instances.
        if !self.is_in_group_instance {
            return;
        }
        let location = self.client_location.clone().unwrap_or_default();
        self.deps
            .emitter
            .emit_vtk_initiated(
                timestamp,
                &location,
                user_id.as_deref(),
                &target_display_name,
                actor_id.as_deref(),
                actor_display_name.as_deref(),
            )
            .await;
        self.deps.data.custom_event_new(
            audit_type::VTK_START,
            log_time_to_utc(timestamp),
            actor_id,
            actor_display_name,
            user_id,
            Some(target_display_name),
            None,
        );
    }

    /// Port of `log_playerSpawnPedestal`.
    async fn log_spawn_pedestal(
        &mut self,
        preamble: bool,
        timestamp: NaiveDateTime,
        display_name: String,
        user_id: String,
        content_type: String,
        content_id: String,
    ) {
        if preamble || !self.is_in_group_instance {
            return;
        }
        let location = self.client_location.clone().unwrap_or_default();
        self.deps
            .emitter
            .emit_user_spawn_pedestal(timestamp, &location, &user_id, &display_name, &content_type, &content_id)
            .await;
        self.deps.data.custom_event_new(
            audit_type::SPAWN_PEDESTAL,
            log_time_to_utc(timestamp),
            Some(user_id),
            Some(display_name),
            Some(content_id),
            None,
            None,
        );
    }

    /// Port of `log_playerSpawnSticker`.
    async fn log_spawn_sticker(
        &mut self,
        preamble: bool,
        timestamp: NaiveDateTime,
        display_name: String,
        user_id: String,
        sticker_id: String,
    ) {
        if preamble || !self.is_in_group_instance {
            return;
        }
        self.look_up_spawn(timestamp, Spawned::Sticker { user_id, display_name, sticker_id });
    }

    /// Port of `log_playerSpawnProp`.
    ///
    async fn log_spawn_prop(&mut self, preamble: bool, timestamp: NaiveDateTime, user_id: String, prop_id: String) {
        if preamble || !self.is_in_group_instance {
            return;
        }
        let display_name = self.roster.display_name_or(&user_id, &user_id);
        self.look_up_spawn(timestamp, Spawned::Prop { user_id, display_name, prop_id });
    }

    /// Sends something off to be looked up and posted.
    fn look_up_spawn(&mut self, timestamp: NaiveDateTime, what: Spawned) {
        let (vrchat, emitter, data) = (self.deps.vrchat.clone(), self.deps.emitter.clone(), self.deps.data.clone());
        let requests = self.spawn_requests.get_or_insert_with(|| {
            let (sender, receiver) = tokio::sync::mpsc::channel(MAX_WAITING_LOOKUPS);
            tokio::spawn(look_up_spawns(receiver, vrchat, emitter, data));
            sender
        });
        let spawn = Spawn { timestamp, location: self.client_location.clone().unwrap_or_default(), what };
        let sent = requests.try_send(spawn).map_err(|error| matches!(error, TrySendError::Full(_)));
        self.lookup_sent(sent);
    }

    /// Port of `log_apiRequest`.
    ///
    async fn log_api_request(&mut self, preamble: bool, timestamp: NaiveDateTime, index: i32, method: &str, url: &str) {
        // Any [API] line proves this VRChat session has API debug logging
        // enabled, which is what the exact avatar-status path depends on.
        self.seen_api_log_lines = true;
        tracing::trace!("[API #{index}] {method} {url}");

        if !method.eq_ignore_ascii_case("get") {
            return;
        }
        let path_index = url.find("/api/1/").map(|at| at + 7).unwrap_or(0);
        let rest = &url[path_index.min(url.len())..];

        if !preamble && self.is_in_group_instance {
            if let Some(print_id) = api_print_id(rest) {
                self.look_up_spawn(timestamp, Spawned::Print { print_id: print_id.to_string() });
                return;
            }
            if let Some((user_id, inventory_id)) = api_inventory_item(rest) {
                let (user_id, inventory_id) = (user_id.to_string(), inventory_id.to_string());
                self.look_up_spawn(timestamp, Spawned::InventoryItem { user_id, inventory_id });
                return;
            }
        }

        let Some(analysis) = rest.strip_prefix("analysis/") else { return };
        if !analysis.starts_with("file_") {
            return;
        }

        if preamble {
            // Java skips catch-up analysis lines from before the instance
            // was joined (minus a minute of slack): they describe avatars
            // from an earlier session.
            if let Some(joined) = self.deps.settings.last_instance_joined.get_or_null() {
                if joined - chrono::Duration::minutes(1) > timestamp {
                    return;
                }
            }
        }

        let Some(versioned) = celeste_core::versioned_file::VersionedFile::parse(analysis) else { return };
        if preamble {
            if self.catch_up_analyses.len() < MAX_WAITING_LOOKUPS {
                self.catch_up_analyses.push(versioned);
            }
        } else {
            self.request_analysis(versioned);
        }
    }

    /// Sends a bundle off to be read, once; [`Self::analysis_answered`]
    /// deals with the answer.
    fn request_analysis(&mut self, file: celeste_core::versioned_file::VersionedFile) {
        if !self.analyses_asked.insert(file.to_string()) {
            return;
        }
        let (answers, vrchat) = (self.analysis_answers.0.clone(), self.deps.vrchat.clone());
        let requests = self.analysis_requests.get_or_insert_with(|| {
            let (sender, receiver) = tokio::sync::mpsc::channel(MAX_WAITING_LOOKUPS);
            tokio::spawn(look_up_analyses(receiver, answers, vrchat));
            sender
        });
        let name = file.to_string();
        let sent = requests.try_send(file).map_err(|error| matches!(error, TrySendError::Full(_)));
        if sent.is_err() {
            self.analyses_asked.remove(&name);
        }
        self.lookup_sent(sent);
    }

    /// Says once when lookups can't be taken on; `Err(true)` is too many.
    fn lookup_sent(&mut self, sent: Result<(), bool>) {
        let Err(too_many) = sent else { return };
        if std::mem::replace(&mut self.warned_lookups, true) {
            return;
        }
        let message = if too_many {
            "VRChat's log names far more avatars, props and videos than an instance can hold. The world may be writing fake lines; some won't be looked up."
        } else {
            "Avatar and prop lookups have stopped; restart Celeste to get them back."
        };
        tracing::warn!("{message}");
        self.deps.ui.append_cli_output(message);
    }

    /// Port of the `analysis/file_...` branch of `log_apiRequest`: apply the
    /// performance rating to everyone wearing that avatar, now or later.
    /// This is the exact path — VRChat is telling us precisely which bundle
    /// it just loaded.
    fn analysis_answered(&mut self, answer: AnalysisAnswer) {
        let AnalysisAnswer { file, found } = answer;
        let Some((avatar_name, info)) = found else {
            // It may work the next time VRChat mentions it.
            self.analyses_asked.remove(&file.to_string());
            return;
        };
        if self.avatar_info_by_name.len() >= MAX_REMEMBERED_AVATARS {
            self.avatar_info_by_name.clear();
        }
        self.avatar_info_by_name
            .entry(avatar_name.clone())
            .and_modify(|known| {
                if known.as_ref().is_some_and(|known| known.file_id != info.file_id) {
                    *known = None;
                } else if known.is_some() {
                    *known = Some(info.clone());
                }
            })
            .or_insert_with(|| Some(info.clone()));

        let wearers: Vec<String> =
            self.avatar_name_to_display_names.get(&avatar_name).map(|set| set.iter().cloned().collect()).unwrap_or_default();
        for display_name in wearers {
            let Some(user_id) = self.display_name_to_user_id.get(&display_name).cloned() else { continue };
            // Never record avatar data for someone who has left.
            if self.is_player_present(&user_id) {
                self.show_avatar_info(&display_name, &user_id, &avatar_name, &info);
            }
        }
    }

    /// Port of `log_videoLoad`.
    async fn log_video_load(
        &mut self,
        preamble: bool,
        timestamp: NaiveDateTime,
        display_name: String,
        url: String,
        title: String,
    ) {
        self.deps.ui.append_cli_output(&format!("{display_name} loaded video: {url}"));
        if preamble || !self.is_in_group_instance {
            return;
        }
        let user_id = self.display_name_to_user_id.get(&display_name).cloned();
        self.look_up_spawn(timestamp, Spawned::Video { user_id, display_name, url, title });
    }
}

/// A database's rating in VRChat's wording, or `None` for anything else: it
/// is somebody else's website, and what it says is shown as VRChat's rating.
fn known_rating(text: &str) -> Option<&'static str> {
    ["Excellent", "Good", "Medium", "Poor", "VeryPoor"].into_iter().find(|known| known.eq_ignore_ascii_case(text.trim()))
}

/// Port of `maybeHydrateAvatarInfo`'s fallback: with no `[API]` lines to
/// work from (VRChat launched without the debug logging options), ask
/// the avatar-search providers which avatars carry this name, then read
/// the rating off the one VRChat will tell us about.
///
/// Java additionally identifies the exact avatar by the user's current
/// avatar *image* file; VRChat's API no longer exposes that field (see
/// removed in its 1.21.0), so that pass can't run here
/// and this is the name-match pass only.
async fn rate_avatar(
    client: Option<Arc<VrChatClient>>,
    found: &[crate::emitter::SearchedAvatar],
    avatar_display_name: &str,
) -> AvatarRating {
    // The databases overlap: the same avatar from three of them is one.
    let mut candidates: Vec<crate::emitter::SearchedAvatar> = Vec::new();
    for avatar in found {
        match candidates.iter_mut().find(|known| known.id == avatar.id) {
            Some(known) => {
                known.performance_rating = known.performance_rating.take().or_else(|| avatar.performance_rating.clone());
            }
            None => candidates.push(avatar.clone()),
        }
    }
    if candidates.is_empty() {
        return AvatarRating::Unavailable(format!(
            "no avatar database that answered has \"{avatar_display_name}\", so it may be private"
        ));
    }
    // Java only treats a name match as identification when few enough
    // avatars share the name; more than five is a guess, not a match.
    if candidates.len() > 5 {
        return AvatarRating::Unavailable(format!(
            "too many avatars share the name \"{avatar_display_name}\" to identify which one is worn"
        ));
    }

    let mut matches = Vec::new();
    for candidate in candidates {
        let mut info = celeste_core::ui::AvatarBundleInfo {
            file_id: None,
            file_name: Some(avatar_display_name.to_string()),
            performance_rating: candidate.performance_rating.as_deref().and_then(known_rating).map(str::to_string),
            owner_id: None,
            // This path matched a catalogued avatar by name, so the author
            // and the avatar id are both real here.
            avatar_id: Some(candidate.id.clone()),
        };
        if let Some(client) = &client {
            // Java: `getAvatar(avatarId, within1day)` -- this loop fans out
            // over every avatar sharing a display name, so an uncached scan
            // is the single largest burst of API calls Celeste makes.
            if let Ok(avatar) =
                client.get_avatar_cached(&candidate.id, celeste_vrchat::entity_cache::within_1_day()).await
            {
                if avatar.name != avatar_display_name {
                    continue; // renamed since the database saw it
                }
                info.owner_id = avatar.author_id.clone();
                // VRChat's own rating. It no longer says where the bundle
                // itself is, so there is no file to look the rating up by.
                if let Some(rating) = avatar.pc_performance_rating() {
                    info.performance_rating = Some(rating.to_string());
                }
            }
        }
        if info.performance_rating.is_some() {
            matches.push(info);
        }
    }

    let Some(mut first) = matches.first().cloned() else {
        // Nothing resolvable: say why, honestly, rather than leaving the
        // column blank.
        return AvatarRating::Unavailable(format!(
            "\"{avatar_display_name}\" is in an avatar database, but neither it nor VRChat has a rating for it"
        ));
    };
    if matches.len() > 1 {
        if matches.iter().any(|other| other.performance_rating != first.performance_rating) {
            return AvatarRating::Unavailable(format!(
                "several avatars are called \"{avatar_display_name}\" and their ratings differ"
            ));
        }
        // The rating holds whichever it is. Whose avatar it is doesn't.
        first.avatar_id = None;
        first.owner_id = None;
    }
    AvatarRating::Known(first)
}

/// Lets whoever ends Celeste wait for a listener to finish.
#[derive(Clone)]
pub struct Closer(tokio::sync::mpsc::Sender<tokio::sync::oneshot::Sender<()>>);

/// The other end of a [`Closer`], for [`run`].
pub struct Closing(tokio::sync::mpsc::Receiver<tokio::sync::oneshot::Sender<()>>);

pub fn closer() -> (Closer, Closing) {
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    (Closer(sender), Closing(receiver))
}

impl Closer {
    /// Returns at once unless there is something to finish, and after a few
    /// seconds whatever happens.
    pub async fn close(&self) {
        const LONGEST: std::time::Duration = std::time::Duration::from_secs(5);
        let (done, finished) = tokio::sync::oneshot::channel();
        let close = async {
            if self.0.send(done).await.is_ok() {
                let _ = finished.await;
            }
        };
        if tokio::time::timeout(LONGEST, close).await.is_err() {
            tracing::warn!("Closing without waiting any longer for the last post to Discord");
        }
    }
}

/// Drains the tailer's events into a listener until the tailer stops.
pub async fn run(
    mut listener: CelesteEventListener,
    mut events: tokio::sync::mpsc::UnboundedReceiver<TailerEvent>,
    mut closing: Closing,
) {
    // Checks still waiting on a VRChat sign-in, or to be tried again, can't
    // rely on the log to wake this up: a quiet instance writes nothing, and
    // `WentSilent` is a one-shot edge rather than a tick.
    let mut retry = tokio::time::interval(std::time::Duration::from_secs(10));
    retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let Some(mut avatars) = listener.avatar_answers.1.take() else { return };
    let Some(mut analyses) = listener.analysis_answers.1.take() else { return };
    let mut guard = Guard { ui: listener.deps.ui.clone(), told: None };
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(event) => guard.step(listener.handle(event)).await,
                None => return,
            },
            Some(done) = closing.0.recv() => {
                guard.step(listener.close()).await;
                let _ = done.send(());
                return;
            }
            Some(answer) = avatars.recv() => guard.step(listener.avatar_answered(answer)).await,
            Some(answer) = analyses.recv() => guard.step(async { listener.analysis_answered(answer) }).await,
            _ = retry.tick(), if listener.has_something_waiting() => {
                let now = std::time::Instant::now();
                guard.step(async { listener.follow_raid(now) }).await;
                guard.step(async { listener.send_due_ratings() }).await;
                guard.step(listener.follow_failed_bans(now)).await;
                guard.step(listener.retry_pending_checks()).await;
            }
        }
    }
}

/// Keeps a crash in one step from ending all of them. The table would stay
/// open with nothing behind it: no alerts, no bans, and nobody told.
struct Guard {
    ui: Arc<dyn CelesteUi>,
    told: Option<std::time::Instant>,
}

impl Guard {
    async fn step(&mut self, work: impl std::future::Future<Output = ()>) {
        const TOLD_AGAIN: std::time::Duration = std::time::Duration::from_secs(10 * 60);
        if celeste_core::jobs::survive(work).await.is_some() || self.told.is_some_and(|told| told.elapsed() < TOLD_AGAIN) {
            return;
        }
        // The panic is in the log. What it was doing is lost, and the next
        // step goes on as usual.
        self.told = Some(std::time::Instant::now());
        self.ui.append_cli_output("Something made Celeste stumble while following VRChat's log. It carries on, and the details are in its own log.");
    }
}

fn json_str<'a>(value: &'a serde_json::Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer).and_then(serde_json::Value::as_str)
}

fn json_nonblank<'a>(value: &'a serde_json::Value, pointer: &str) -> Option<&'a str> {
    json_str(value, pointer).filter(|text| !text.trim().is_empty())
}

fn api_path_without_query(path: &str) -> &str {
    path.split(['?', '#']).next().unwrap_or(path)
}

fn api_print_id(path: &str) -> Option<&str> {
    let id = api_path_without_query(path).strip_prefix("prints/")?;
    (id.starts_with("prnt_") && !id.contains('/')).then_some(id)
}

fn api_inventory_item(path: &str) -> Option<(&str, &str)> {
    let rest = api_path_without_query(path).strip_prefix("user/")?;
    let (user_id, inventory_id) = rest.split_once("/inventory/")?;
    (user_id.starts_with("usr_") && inventory_id.starts_with("inv_") && !inventory_id.contains('/'))
        .then_some((user_id, inventory_id))
}

/// Java builds these as `"join-" + Long.toUnsignedString(System.nanoTime())`.
fn marker(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("{prefix}-{nanos}")
}

/// Port of `endDot`: trims a fragment and ensures it ends with sentence
/// punctuation, for clean concatenation.
fn end_dot(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match trimmed.chars().next_back() {
        Some('.') | Some('!') | Some('?') => trimmed.to_string(),
        _ => format!("{trimmed}."),
    }
}

/// One watched-group match plus the membership facts behind it.
#[derive(Debug, Clone)]
pub struct WatchedGroupHit {
    pub group: celeste_core::watched_groups::WatchedGroup,
    /// What VRChat currently calls the group, when it said.
    pub current_name: Option<String>,
    /// The name Celeste had recorded before, when this lookup found a
    /// different one.
    pub renamed_from: Option<String>,
    /// This user has hidden this membership from their profile.
    pub hidden: bool,
}

/// The advisory line for one watched-group hit.
///
/// The watched entry's own `message` is whatever the moderator typed when
/// they added the group, often naming it. That text cannot know the group
/// renamed, and it cannot know this particular membership is hidden — so
/// a moderator who checks the profile finds nothing and reasonably
/// concludes the flag misfired. This appends the two facts that explain
/// what they are looking at.
pub fn watched_group_advisory(hit: &WatchedGroupHit) -> Option<String> {
    let message = hit.group.message.as_deref().map(str::trim).filter(|m| !m.is_empty());
    let mut parts: Vec<String> = Vec::new();

    if let (Some(previous), Some(current)) = (hit.renamed_from.as_deref(), hit.current_name.as_deref()) {
        parts.push(format!("now \"{current}\" (was \"{previous}\")"));
    } else if let Some(current) = hit.current_name.as_deref() {
        // Only worth saying when the moderator's own text doesn't already
        // name it; repeating the name they just read is noise.
        let already_named = message.is_some_and(|m| m.to_lowercase().contains(&current.to_lowercase()));
        if !already_named {
            parts.push(format!("group \"{current}\""));
        }
    }
    if hit.hidden {
        parts.push("membership hidden on their profile".to_string());
    }

    match (message, parts.is_empty()) {
        (Some(message), true) => Some(message.to_string()),
        (Some(message), false) => Some(format!("{message} [{}]", parts.join("; "))),
        (None, true) => None,
        (None, false) => Some(parts.join("; ")),
    }
}

/// Port of `addAdvisory`.
fn add_advisory(advisories: &mut Vec<String>, advisory: Option<&str>) {
    let Some(advisory) = advisory else { return };
    let trimmed = advisory.trim();
    if !trimmed.is_empty() {
        advisories.push(trimmed.to_string());
    }
}

/// Port of `formatAdvisories`: distinct, trimmed, joined with " / ".
fn format_advisories(advisories: &[String]) -> Option<String> {
    let mut seen: Vec<&str> = Vec::new();
    for advisory in advisories {
        let trimmed = advisory.trim();
        if !trimmed.is_empty() && !seen.contains(&trimmed) {
            seen.push(trimmed);
        }
    }
    if seen.is_empty() {
        None
    } else {
        Some(seen.join(" / "))
    }
}

/// Port of `watchedAvatarAdvisory`.
fn watched_avatar_advisory(message: Option<&str>) -> String {
    match message.map(str::trim).filter(|m| !m.is_empty()) {
        Some(message) => format!("Watched avatar: {message}"),
        None => "Watched avatar".to_string(),
    }
}

/// Java's `Period.between(dateJoined, today)` as (years, months, days).
///
/// This is `LocalDate.until(LocalDate)`'s actual algorithm, not an
/// approximation: total whole months first, then the day remainder measured
/// from the start date advanced by those months — with month-end clamping
/// (2020-01-31 plus 73 months is 2026-02-28, not an invalid 2026-02-31).
/// Subtracting calendar fields directly gets this wrong by a day or two
/// around month ends, which a first attempt here did.
fn period_between(from: chrono::NaiveDate, to: chrono::NaiveDate) -> (i32, i32, i32) {
    if to < from {
        // Java returns a negative period; no caller here can produce one (a
        // VRChat account can't be created in the future), and a negative
        // "account age" in the table would be nonsense, so clamp.
        return (0, 0, 0);
    }
    let mut total_months =
        (to.year() as i64 * 12 + to.month() as i64) - (from.year() as i64 * 12 + from.month() as i64);
    let mut days = to.day() as i64 - from.day() as i64;
    if total_months > 0 && days < 0 {
        total_months -= 1;
        let advanced = from
            .checked_add_months(chrono::Months::new(total_months as u32))
            .unwrap_or(from);
        days = (to - advanced).num_days();
    }
    ((total_months / 12) as i32, (total_months % 12) as i32, days as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_support::{RecordingEmitter, RecordingTts, RecordingUi};
    use celeste_vrchat::log_tail::{LogEvent, LogEventKind, TailerEvent};
    use wiremock::{matchers::{body_json, method, path, path_regex}, Mock, MockServer, ResponseTemplate};

    const GROUP_ID: &str = "grp_11111111-1111-1111-1111-111111111111";
    const GROUP_LOCATION: &str =
        "wrld_aaaa:12345~group(grp_11111111-1111-1111-1111-111111111111)~groupAccessType(members)~region(us)";
    const PRIVATE_LOCATION: &str = "wrld_bbbb:54321~private(usr_owner)~region(us)";

    /// VRChat confirming the test group's instance, which a live join of a
    /// group location now asks about.
    async fn mount_group_instance(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path_regex("^/instances/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ownerId": GROUP_ID})))
            .mount(server)
            .await;
    }

    struct Harness {
        listener: CelesteEventListener,
        ui: RecordingUi,
        emitter: RecordingEmitter,
        tts: RecordingTts,
        _dir: tempfile::TempDir,
    }

    fn harness(with_group_id: bool) -> Harness {
        harness_with_avatar_search(with_group_id, Arc::new(crate::NoAvatarSearch))
    }

    fn harness_with_avatar_search(
        with_group_id: bool,
        avatar_search: Arc<dyn crate::AvatarSearch>,
    ) -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::open(dir.path()));
        if with_group_id {
            settings.store.set_string("vrchat_group_id", GROUP_ID);
        }
        let ui = RecordingUi::default();
        let emitter = RecordingEmitter::default();
        let tts = RecordingTts::default();
        let mut listener = CelesteEventListener::new(ListenerDeps {
            ui: Arc::new(ui.clone()),
            // No VRChat session in tests: every profile lookup is skipped,
            // which is also what a real run looks like before login
            // completes — the listener must still track the instance.
            vrchat: Arc::new(tokio::sync::RwLock::new(None)),
            settings: settings.clone(),
            data: Arc::new(CelesteData::open(dir.path())),
            staff_list: Arc::new(StaffList::open(dir.path(), "staff_list.json")),
            watched_users: Arc::new(WatchedEntities::open(
                dir.path(),
                "watched_users.json",
                celeste_core::watched_entities::is_valid_user_id,
            )),
            watched_avatars: Arc::new(WatchedEntities::open(
                dir.path(),
                "watched_avatars.json",
                celeste_core::watched_entities::is_valid_avatar_id,
            )),
            watched_groups: Arc::new(WatchedGroups::open(dir.path(), "watched_groups.json")),
            auto_ban_groups: Arc::new(AutoBanGroups::open(dir.path())),
            pronoun_lists: Arc::new(PronounLists::open(dir.path())),
            bot_markers: Arc::new(BotMarkers::open(dir.path())),
            tts: Arc::new(tts.clone()),
            avatar_search,
            emitter: Arc::new(emitter.clone()),
        });
        listener.vrchat_running = || true;
        Harness { listener, ui, emitter, tts, _dir: dir }
    }

    impl Harness {
        /// Takes in the next avatar lookup, as `run` does.
        async fn avatar_answer(&mut self) {
            let answers = self.listener.avatar_answers.1.as_mut().unwrap();
            let answer = tokio::time::timeout(std::time::Duration::from_secs(10), answers.recv()).await.unwrap().unwrap();
            self.listener.avatar_answered(answer).await;
        }
    }

    impl Harness {
        /// Waits for something posted from the background.
        async fn wait_for(&self, event: &str) {
            for _ in 0..500 {
                if self.emitter.events().iter().any(|posted| posted == event) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("{event} never came: {:?}", self.emitter.events());
        }

        async fn log(&mut self, seconds: i64, kind: LogEventKind) {
            self.listener.handle(entry(false, seconds, kind)).await;
        }
    }

    async fn sign_in(h: &Harness, server: &MockServer) {
        *h.listener.deps.vrchat.write().await = Some(Arc::new(VrChatClient::with_base_url(&server.uri()).unwrap()));
    }

    fn caught_up() -> TailerEvent {
        TailerEvent::CatchUp { file: Some(std::path::PathBuf::from("output_log_x.txt")) }
    }

    async fn mount_groups(server: &MockServer, user_id: &str, groups: &[&str]) {
        let groups: Vec<_> = groups.iter().map(|id| serde_json::json!({"groupId": id, "name": id})).collect();
        Mock::given(method("GET"))
            .and(path(format!("/users/{user_id}/groups")))
            .respond_with(ResponseTemplate::new(200).set_body_json(groups))
            .mount(server)
            .await;
    }

    const BUNDLE: &str = "file_ba180a57-a93c-4334-97d7-9d46122646a2";

    fn switches(name: &str, avatar: &str) -> LogEventKind {
        LogEventKind::PlayerSwitchAvatar { display_name: name.into(), avatar_display_name: avatar.into() }
    }

    fn analysis_line() -> LogEventKind {
        LogEventKind::ApiRequest {
            index: 1,
            method: "GET".into(),
            url: format!("https://api.vrchat.cloud/api/1/analysis/{BUNDLE}/519/security"),
        }
    }

    async fn mount_bundle(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path(format!("/file/{BUNDLE}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": BUNDLE, "name": "Avatar - Aiya Full - Asset bundle - 2022․3․22f1_4_standalonewindows_Release", "ownerId": "usr_author"
            })))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/analysis/{BUNDLE}/519/security")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"performanceRating": "VeryPoor"})))
            .expect(1)
            .mount(server)
            .await;
    }

    fn rating(h: &Harness, user_id: &str) -> Option<String> {
        h.ui.player(user_id).unwrap().avatar_info.and_then(|info| info.performance_rating)
    }

    impl Harness {
        async fn analysis_answer(&mut self) {
            let answers = self.listener.analysis_answers.1.as_mut().unwrap();
            let answer = tokio::time::timeout(std::time::Duration::from_secs(10), answers.recv()).await.unwrap().unwrap();
            self.listener.analysis_answered(answer);
        }
    }

    /// Celeste reads the log before it has signed in. The ratings it named
    /// were thrown away, and nobody already in the instance ever got one.
    #[tokio::test]
    async fn ratings_seen_before_signing_in_are_read_afterwards() {
        let server = MockServer::start().await;
        mount_bundle(&server).await;
        let mut h = harness(true);
        h.listener.handle(entry(true, 100, joined(PRIVATE_LOCATION))).await;
        h.listener.handle(entry(true, 101, switches("Me", "Aiya Full"))).await;
        h.listener.handle(entry(true, 102, analysis_line())).await;
        h.listener.handle(entry(true, 103, player_joined("Me", "usr_me"))).await;
        h.listener.handle(caught_up()).await;
        assert_eq!(rating(&h, "usr_me"), None);
        sign_in(&h, &server).await;
        h.analysis_answer().await;
        assert_eq!(rating(&h, "usr_me").as_deref(), Some("VeryPoor"));
    }

    /// In a new instance VRChat names the avatar before it announces the
    /// join, and doesn't ask about a bundle it already has. Both used to
    /// leave the row without an avatar.
    #[tokio::test]
    async fn the_avatar_and_its_rating_follow_somebody_into_the_next_instance() {
        let server = MockServer::start().await;
        mount_bundle(&server).await;
        let mut h = harness(true);
        sign_in(&h, &server).await;
        h.listener.handle(entry(false, 100, joined(PRIVATE_LOCATION))).await;
        h.listener.handle(entry(false, 101, switches("Me", "Aiya Full"))).await;
        h.listener.handle(entry(false, 102, analysis_line())).await;
        // Answered before the join is announced.
        h.analysis_answer().await;
        h.listener.handle(entry(false, 103, player_joined("Me", "usr_me"))).await;
        assert_eq!(rating(&h, "usr_me").as_deref(), Some("VeryPoor"));

        h.listener.handle(entry(false, 200, LogEventKind::UserLeft)).await;
        h.listener.handle(entry(false, 201, joined("wrld_2:2~private(usr_me)"))).await;
        h.listener.handle(entry(false, 202, switches("Me", "Aiya Full"))).await;
        h.listener.handle(entry(false, 203, player_joined("Me", "usr_me"))).await;
        assert_eq!(h.ui.player("usr_me").unwrap().avatar_name.as_deref(), Some("Aiya Full"));
        assert_eq!(rating(&h, "usr_me").as_deref(), Some("VeryPoor"));
        server.verify().await;
    }

    struct ListedAvatars(Vec<(&'static str, Option<&'static str>)>);
    #[async_trait::async_trait]
    impl crate::AvatarSearch for ListedAvatars {
        async fn search_by_name(&self, name: &str) -> Vec<crate::SearchedAvatar> {
            self.0
                .iter()
                .map(|(id, rating)| crate::SearchedAvatar {
                    id: id.to_string(),
                    name: Some(name.to_string()),
                    performance_rating: rating.map(str::to_string),
                })
                .collect()
        }
    }

    async fn mount_avatar(server: &MockServer, id: &str, rating: &str) {
        Mock::given(method("GET"))
            .and(path(format!("/avatars/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": id, "name": "Robot", "authorId": "usr_author",
                "performance": {"standalonewindows": rating, "standalonewindows-sort": 5},
                "unityPackages": [{"assetUrl": null, "platform": "standalonewindows", "unityVersion": "2022.3.22f1"}]
            })))
            .mount(server)
            .await;
    }

    /// Somebody who joins with no `[API]` lines in the log at all.
    #[tokio::test]
    async fn the_databases_name_the_avatar_and_vrchat_rates_it() {
        let server = MockServer::start().await;
        mount_avatar(&server, "avtr_1", "Poor").await;
        // Six results, all the same avatar.
        let mut h = harness_with_avatar_search(true, Arc::new(ListedAvatars(vec![("avtr_1", None); 6])));
        sign_in(&h, &server).await;
        h.listener.handle(entry(false, 100, joined(PRIVATE_LOCATION))).await;
        h.listener.handle(entry(false, 101, switches("A", "Robot"))).await;
        h.listener.handle(entry(false, 102, player_joined("A", "usr_a"))).await;
        h.avatar_answer().await;
        let info = h.ui.player("usr_a").unwrap().avatar_info.unwrap();
        assert_eq!(info.performance_rating.as_deref(), Some("Poor"));
        assert_eq!(info.avatar_id.as_deref(), Some("avtr_1"));
    }

    /// Two different avatars with one name are not told apart by guessing.
    #[tokio::test]
    async fn a_shared_name_is_rated_only_when_the_ratings_agree() {
        for (second, expected) in [("Good", None), ("Poor", Some("Poor"))] {
            let server = MockServer::start().await;
            mount_avatar(&server, "avtr_1", "Poor").await;
            mount_avatar(&server, "avtr_2", second).await;
            let client = Some(Arc::new(VrChatClient::with_base_url(&server.uri()).unwrap()));
            let found = ListedAvatars(vec![("avtr_1", None), ("avtr_2", None)]);
            let found = crate::AvatarSearch::search_by_name(&found, "Robot").await;
            match rate_avatar(client, &found, "Robot").await {
                AvatarRating::Known(info) => {
                    assert_eq!(info.performance_rating.as_deref(), expected);
                    assert_eq!(info.avatar_id, None, "which of the two it is stays unknown");
                }
                AvatarRating::Unavailable(reason) => assert!(expected.is_none(), "{reason}"),
                AvatarRating::Unknown => panic!("a reason is always given"),
            }
        }
    }

    /// With `[API]` lines on, the databases still cover whoever VRChat never
    /// explained, after giving it time to.
    #[tokio::test]
    async fn the_databases_are_asked_when_vrchat_never_says() {
        let mut h = harness_with_avatar_search(true, Arc::new(ListedAvatars(vec![("avtr_1", Some("Good"))])));
        h.listener.handle(entry(false, 100, joined(PRIVATE_LOCATION))).await;
        h.listener
            .handle(entry(false, 101, LogEventKind::ApiRequest { index: 1, method: "GET".into(), url: "https://api.vrchat.cloud/api/1/config".into() }))
            .await;
        h.listener.handle(entry(false, 102, player_joined("A", "usr_a"))).await;
        h.listener.handle(entry(false, 103, switches("A", "Robot"))).await;
        h.listener.send_due_ratings();
        assert_eq!(h.listener.ratings_due.len(), 1, "VRChat gets its chance first");
        h.listener.ratings_due[0].0 = std::time::Instant::now();
        h.listener.send_due_ratings();
        h.avatar_answer().await;
        assert_eq!(rating(&h, "usr_a").as_deref(), Some("Good"));
    }

    /// A world can write any number of these lines, each naming an avatar
    /// that doesn't exist.
    #[tokio::test]
    async fn a_flood_of_avatar_lines_leaves_the_allowance_alone() {
        let server = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(404)).mount(&server).await;
        let mut h = harness(true);
        h.listener.handle(entry(false, 100, joined(PRIVATE_LOCATION))).await;
        for number in 0..2_000 {
            let url = format!("https://api.vrchat.cloud/api/1/analysis/file_{number:08x}-0000-0000-0000-000000000000/1/security");
            h.listener.handle(entry(false, 101, LogEventKind::ApiRequest { index: 1, method: "GET".into(), url })).await;
        }
        assert!(h.listener.analyses_asked.len() <= MAX_WAITING_LOOKUPS + 1);
        assert!(h.listener.warned_lookups);

        // Once the burst is spent, the rest trickle.
        let pace = lookup_pace();
        for _ in 0..LOOKUPS_AT_ONCE {
            pace.acquire().await;
        }
        let next = tokio::time::timeout(std::time::Duration::from_millis(500), pace.acquire()).await;
        assert!(next.is_err(), "two seconds apart from then on");
    }

    #[test]
    fn a_database_can_only_give_a_rating_vrchat_has() {
        assert_eq!(known_rating("verypoor"), Some("VeryPoor"));
        assert_eq!(known_rating("Best avatar! example.com"), None);
        assert_eq!(known_rating("None"), None);
    }

    struct StuckAvatarSearch;
    #[async_trait::async_trait]
    impl crate::AvatarSearch for StuckAvatarSearch {
        async fn search_by_name(&self, _name: &str) -> Vec<crate::SearchedAvatar> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn a_stuck_avatar_database_holds_nothing_up() {
        let mut h = harness_with_avatar_search(true, Arc::new(StuckAvatarSearch));
        let switch = LogEventKind::PlayerSwitchAvatar { display_name: "A".into(), avatar_display_name: "Robot".into() };
        let everything = async {
            h.listener.handle(entry(false, 1, joined(GROUP_LOCATION))).await;
            h.listener.handle(entry(false, 2, player_joined("A", "usr_a"))).await;
            h.listener.handle(entry(false, 3, switch)).await;
            h.listener.handle(entry(false, 4, player_joined("B", "usr_b"))).await;
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), everything).await.expect("nothing waits for the database");
        assert!(h.ui.player("usr_b").is_some());
    }

    #[tokio::test]
    async fn groups_that_could_not_be_read_are_asked_for_again() {
        let server = MockServer::start().await;
        mount_group_instance(&server).await;
        Mock::given(method("GET"))
            .and(path("/users/usr_q/groups"))
            .respond_with(ResponseTemplate::new(500))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        mount_groups(&server, "usr_q", &["grp_low", "grp_high"]).await;
        let mut h = harness(true);
        for (id, priority) in [("grp_low", 1), ("grp_high", 100)] {
            let mut group = celeste_core::watched_groups::WatchedGroup::new(id);
            group.priority = priority;
            group.message = Some(id.to_string());
            h.listener.deps.watched_groups.add_watched_group(group);
        }
        sign_in(&h, &server).await;
        h.listener.handle(entry(false, 1, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 2, player_joined("Q", "usr_q"))).await;
        assert!(h.ui.player("usr_q").unwrap().advisory.unwrap().contains("Groups not checked yet"));
        assert!(h.listener.has_pending_checks());

        h.listener.retry_pending_checks().await;
        assert!(!h.listener.has_pending_checks());
        let row = h.ui.player("usr_q").unwrap();
        assert!(!row.advisory.unwrap().contains("not checked"));
        assert_eq!(row.priority, 100, "the group that matters most places the row");
        assert!(h.tts.spoken().iter().any(|line| line.starts_with("Q is in the lobby. Watched groups: grp_high")), "{:?}", h.tts.spoken());
    }

    #[tokio::test]
    async fn people_already_here_are_called_out_only_while_vrchat_runs() {
        for running in [true, false] {
            let server = MockServer::start().await;
            mount_group_instance(&server).await;
            mount_groups(&server, "usr_bad", &["grp_bad"]).await;
            let mut h = harness(true);
            if !running {
                h.listener.vrchat_running = || false;
            }
            h.listener.deps.settings.auto_ban_asks_moderator.set(Some(true), "test");
            h.listener.deps.staff_list.add_id("usr_staff");
            h.listener.deps.auto_ban_groups.add("grp_99999999-9999-9999-9999-999999999999").unwrap();
            let mut group = celeste_core::watched_groups::WatchedGroup::new("grp_bad");
            group.message = Some("Bad".into());
            h.listener.deps.watched_groups.add_watched_group(group);
            sign_in(&h, &server).await;
            h.listener.handle(entry(true, 1, joined(GROUP_LOCATION))).await;
            h.listener.handle(entry(true, 2, player_joined("Bad", "usr_bad"))).await;
            h.listener.handle(caught_up()).await;
            assert_eq!(h.tts.spoken().iter().any(|line| line.contains("Watched group: Bad")), running);
            assert!(h.ui.player("usr_bad").unwrap().advisory.is_some(), "the row is filled in either way");
            assert_eq!(h.emitter.events(), ["present:usr_bad"], "on the player list, with no join posted");
        }
    }

    #[tokio::test]
    async fn an_instance_found_at_startup_is_confirmed_too() {
        let server = MockServer::start().await;
        let mut h = harness(true);
        sign_in(&h, &server).await;
        h.listener.handle(entry(true, 1, joined(GROUP_LOCATION))).await;
        h.listener.handle(caught_up()).await;
        assert!(!h.ui.calls().instance.as_ref().unwrap().is_group_instance);
        h.listener.handle(entry(false, 5, player_joined("V", "usr_v"))).await;
        assert!(h.emitter.events().is_empty(), "{:?}", h.emitter.events());
    }

    #[tokio::test]
    async fn a_crash_takes_everyone_with_it() {
        let mut h = harness(true);
        h.listener.handle(entry(false, 1, joined(PRIVATE_LOCATION))).await;
        h.listener.handle(entry(false, 2, player_joined("Old", "usr_old"))).await;
        h.listener.handle(TailerEvent::Init { file: "output_log_2.txt".into() }).await;
        h.listener.handle(entry(true, 10, joined(PRIVATE_LOCATION))).await;
        h.listener.handle(entry(true, 11, player_joined("New", "usr_new"))).await;
        assert_eq!(h.listener.roster.present_user_ids(), ["usr_new"]);
    }

    #[tokio::test]
    async fn a_failed_automatic_ban_is_tried_again_and_reported_when_given_up() {
        const BANS: &str = "/groups/grp_11111111-1111-1111-1111-111111111111/bans";
        for (failures, reported) in [(1, false), (100, true)] {
            let server = MockServer::start().await;
            mount_group_instance(&server).await;
            mount_groups(&server, "usr_bad", &["grp_99999999-9999-9999-9999-999999999999"]).await;
            let json = |value| ResponseTemplate::new(200).set_body_json(value);
            Mock::given(path("/auth/user")).respond_with(json(serde_json::json!({"id": "usr_bot"}))).mount(&server).await;
            Mock::given(path(format!("/groups/{GROUP_ID}")))
                .respond_with(json(serde_json::json!({"id": GROUP_ID, "name": "G", "ownerId": "usr_bot", "memberCount": 1, "roles": []})))
                .mount(&server)
                .await;
            Mock::given(path(format!("/groups/{GROUP_ID}/members/usr_bad")))
                .respond_with(json(serde_json::json!({"groupId": GROUP_ID, "userId": "usr_bad", "roleIds": []})))
                .mount(&server)
                .await;
            Mock::given(method("POST")).and(path(BANS)).respond_with(ResponseTemplate::new(500)).up_to_n_times(failures).mount(&server).await;
            Mock::given(method("POST")).and(path(BANS)).respond_with(json(serde_json::json!({"userId": "usr_bad"}))).expect(u64::from(!reported)).mount(&server).await;
            let mut h = harness(true);
            h.listener.deps.staff_list.add_id("usr_staff");
            h.listener.deps.auto_ban_groups.add("grp_99999999-9999-9999-9999-999999999999").unwrap();
            sign_in(&h, &server).await;
            h.listener.handle(entry(false, 1, joined(GROUP_LOCATION))).await;
            h.listener.handle(entry(false, 2, player_joined("Bad", "usr_bad"))).await;
            assert!(h.listener.has_pending_checks());
            let mut tries = 1;
            while h.listener.has_pending_checks() {
                h.listener.retry_pending_checks().await;
                tries += 1;
            }
            assert_eq!(tries, if reported { MAX_BAN_ATTEMPTS } else { 2 });
            server.verify().await;
            let failed = h.emitter.events().iter().filter(|event| *event == "failed:Automatic ban:usr_bad").count();
            assert_eq!(failed, usize::from(reported));
        }
    }

    fn at(secs: i64) -> NaiveDateTime {
        chrono::DateTime::from_timestamp(secs, 0).unwrap().naive_utc()
    }

    fn entry(preamble: bool, secs: i64, kind: LogEventKind) -> TailerEvent {
        TailerEvent::Entry(LogEvent { preamble, timestamp: at(secs), kind })
    }

    fn joined(location: &str) -> LogEventKind {
        LogEventKind::UserJoined { location: location.to_string() }
    }

    fn player_joined(name: &str, id: &str) -> LogEventKind {
        LogEventKind::PlayerJoined { display_name: name.to_string(), user_id: id.to_string() }
    }

    fn player_left(name: &str, id: &str) -> LogEventKind {
        LogEventKind::PlayerLeft { display_name: name.to_string(), user_id: id.to_string() }
    }

    /// The reported bug: the app didn't think an instance was open. Joining
    /// one must populate instance state *and* the player table.
    #[tokio::test]
    async fn joining_an_instance_opens_it_and_players_appear() {
        let mut h = harness(true);
        assert!(h.ui.calls().instance.is_none(), "not in an instance before any log line");

        h.listener.handle(entry(false, 100, LogEventKind::EnteringRoom { world_name: "Popcorn Palace".into() })).await;
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;

        let instance = h.ui.calls().instance.clone().expect("an instance must be open after Joining");
        assert_eq!(instance.location, GROUP_LOCATION);
        assert_eq!(instance.world_name.as_deref(), Some("Popcorn Palace"), "the world name comes from Entering Room");
        assert!(instance.is_group_instance, "this location carries the configured group id");

        h.listener.handle(entry(false, 101, player_joined("Church", "usr_church"))).await;
        assert_eq!(h.ui.calls().joins.len(), 1);
        assert_eq!(h.ui.player("usr_church").unwrap().name, "Church");
    }

    /// An instance warn is visible in the local log about a second after
    /// it happens; the audit poller that carries the actor, the thread and
    /// the tags is on a 60s timer. The local line exists to pull that poll
    /// forward, so the listener must ask for a refresh -- without this the
    /// authoritative record is up to a minute late.
    #[tokio::test]
    async fn a_local_warn_asks_for_the_audit_poll_to_be_brought_forward() {
        let mut h = harness(true);
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Ｐｅｎｎｙ", "usr_penny"))).await;
        let before = h.emitter.events().len();

        h.listener
            .handle(entry(false, 102, LogEventKind::PlayerWarned { display_name: "Ｐｅｎｎｙ".into() }))
            .await;

        let new: Vec<String> = h.emitter.events().into_iter().skip(before).collect();
        assert!(
            new.iter().any(|event| event == "audit-refresh-requested"),
            "a local warn must bring the audit poll forward, got {new:?}"
        );
    }

    /// One manual, offline scenario: a mass of player joins followed by a
    /// local kick line. It times the path to the request that wakes the
    /// audit poller, using the real listener and rate limiter against a
    /// local Wiremock server. It cannot touch a VRChat account or become
    /// release behaviour.
    ///
    /// Run only when investigating a delay:
    ///
    /// ```text
    /// cargo test -p celeste-events join_backlog_doorbell_probe -- --ignored --nocapture --test-threads=1
    /// ```
    ///
    /// `CELESTE_MASS_JOIN_PROBE_JOINS` selects 1--100 joins (40 by default).
    /// `CELESTE_MASS_JOIN_PROBE_RESPONSE_MS` adds 0--250ms to every mocked
    /// profile and group response (0 by default). Comparing a zero-delay run
    /// with a delayed run explores Celeste's serial work and its configured
    /// *client-side* limiter against ordinary response latency. The mock
    /// accepts every request: this cannot measure VRChat's audit-entry
    /// availability, a real account's rate limit, or Discord delivery. It
    /// also deliberately excludes audit enrichment, asset events, and ban
    /// workflows; those need separate scenarios rather than a made-up mix.
    #[tokio::test]
    #[ignore = "manual offline latency probe; run with --ignored --nocapture"]
    async fn join_backlog_doorbell_probe() {
        fn bounded_env_usize(
            name: &str,
            default: usize,
            range: std::ops::RangeInclusive<usize>,
        ) -> usize {
            std::env::var(name)
                .ok()
                .and_then(|value| value.parse().ok())
                .filter(|value| range.contains(value))
                .unwrap_or(default)
        }

        let joins = bounded_env_usize("CELESTE_MASS_JOIN_PROBE_JOINS", 40, 1..=100);
        let response_delay_ms =
            bounded_env_usize("CELESTE_MASS_JOIN_PROBE_RESPONSE_MS", 0, 0..=250);
        let response_delay = std::time::Duration::from_millis(response_delay_ms as u64);
        let server = MockServer::start().await;
        mount_group_instance(&server).await;
        let users: Vec<(String, String)> = (0..joins)
            .map(|index| (format!("usr_probe_{index:04}"), format!("Probe {index:02}")))
            .collect();

        // The listener fetches exactly these two shapes for each ordinary
        // live join. Individual mocks keep the request count honest: a new
        // lookup, retry, or unexpected endpoint makes the probe fail loudly.
        for (user_id, display_name) in &users {
            Mock::given(method("GET"))
                .and(path(format!("/users/{user_id}")))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_delay(response_delay)
                        .set_body_json(serde_json::json!({
                            "id": user_id,
                            "displayName": display_name,
                            "tags": ["system_trust_basic"],
                            "date_joined": "2020-01-01"
                        })),
                )
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path(format!("/users/{user_id}/groups")))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_delay(response_delay)
                        .set_body_json(serde_json::json!([])),
                )
                .expect(1)
                .mount(&server)
                .await;
        }

        let h = harness(true);
        *h.listener.deps.vrchat.write().await = Some(Arc::new(
            VrChatClient::with_base_url(&server.uri()).expect("local probe client"),
        ));
        let emitter = h.emitter.clone();
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let worker = tokio::spawn(run(h.listener, receiver, closer().1));

        let batch_queued_at = std::time::Instant::now();
        sender
            .send(entry(false, 1, joined(GROUP_LOCATION)))
            .expect("listener is running");
        for (index, (user_id, display_name)) in users.iter().enumerate() {
            sender
                .send(entry(
                    false,
                    index as i64 + 2,
                    player_joined(display_name, user_id),
                ))
                .expect("listener is running");
        }
        let kick_queued_at = std::time::Instant::now();
        sender
            .send(entry(
                false,
                joins as i64 + 2,
                LogEventKind::PlayerKicked {
                    display_name: users.last().expect("at least one probe user").1.clone(),
                },
            ))
            .expect("listener is running");
        drop(sender);

        // `RecordingEmitter` is intentionally the same lightweight emitter
        // as the normal listener tests. Polling it at 1ms resolution keeps
        // this probe confined to test code while timing the real doorbell.
        let kick_to_doorbell = tokio::time::timeout(std::time::Duration::from_secs(45), async {
            loop {
                if emitter
                    .events()
                    .iter()
                    .any(|event| event == "audit-refresh-requested")
                {
                    break kick_queued_at.elapsed();
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the queued kick should reach the audit-poll doorbell");
        worker.await.expect("listener task should finish cleanly");

        let requests = server
            .received_requests()
            .await
            .expect("Wiremock request recording is enabled");
        let expected_requests = joins * 2;
        assert_eq!(
            requests.len(),
            expected_requests,
            "each live join should issue exactly one profile and one group lookup"
        );

        println!(
            "\nOffline join-backlog doorbell probe (one scenario)\n\
             \x20 joins queued before kick: {joins}\n\
             \x20 local API delay per response: {response_delay_ms}ms\n\
             \x20 Celeste client limiter exercised: {} permits/s, burst {}\n\
             \x20 profile/group requests observed: {}/{}\n\
             \x20 queueing the batch took: {:?}\n\
             \x20 kick queued → audit-poll doorbell: {:?}\n\
             \x20 entire listener drain: {:?}\n\n\
             This exercises Celeste's local policy only; the fake server has no\n\
             rate limit, so these values are not a claim about VRChat. It does\n\
             not query VRChat's audit log, establish when an audit entry becomes\n\
             visible, or post to Discord, and it excludes asset and ban workflows.\n\
             Re-run with\n\
             CELESTE_MASS_JOIN_PROBE_RESPONSE_MS=100 to compare response time\n\
             with the zero-delay baseline.",
            celeste_vrchat::rate_limit::PERMITS_PER_SECOND,
            celeste_vrchat::rate_limit::BURST,
            requests.len(),
            expected_requests,
            kick_queued_at.duration_since(batch_queued_at),
            kick_to_doorbell,
            batch_queued_at.elapsed(),
        );
    }

    /// Replaying an old log at startup must not wake the poller: those
    /// actions are long since in the audit log and already processed.
    #[tokio::test]
    async fn replaying_old_log_lines_does_not_wake_the_poller() {
        let mut h = harness(true);
        h.listener.handle(entry(true, 100, joined(GROUP_LOCATION))).await;
        h.listener
            .handle(entry(true, 101, LogEventKind::PlayerWarned { display_name: "Ｐｅｎｎｙ".into() }))
            .await;
        assert!(
            !h.emitter.events().iter().any(|event| event == "audit-refresh-requested"),
            "preamble replay must not request a refresh"
        );
    }

    #[tokio::test]
    async fn leaving_closes_the_instance_and_clears_the_table() {
        let mut h = harness(true);
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Church", "usr_church"))).await;

        h.listener.handle(entry(false, 200, LogEventKind::UserLeft)).await;
        assert!(h.ui.calls().instance.is_none(), "no instance is open after OnLeftRoom");
        assert!(h.ui.calls().players.is_empty(), "the table is cleared when the client leaves");
    }

    /// A live "Joining" line naming your group is only believed once
    /// VRChat confirms the instance is your group's.
    #[tokio::test]
    async fn a_group_instance_vrchat_does_not_know_is_not_treated_as_yours() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({"error": {"message": "not found"}})))
            .mount(&server)
            .await;
        let mut h = harness(true);
        *h.listener.deps.vrchat.write().await = Some(Arc::new(VrChatClient::with_base_url(&server.uri()).unwrap()));
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        assert!(!h.listener.is_in_group_instance);
        assert!(h.ui.calls().cli.iter().any(|line| line.contains("no such instance of your group")));
    }

    #[tokio::test]
    async fn a_group_instance_vrchat_confirms_is_yours() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ownerId": GROUP_ID, "userCount": 3})))
            .mount(&server)
            .await;
        let mut h = harness(true);
        *h.listener.deps.vrchat.write().await = Some(Arc::new(VrChatClient::with_base_url(&server.uri()).unwrap()));
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        assert!(h.listener.is_in_group_instance);
    }

    /// A name made to look like a staff member's is called out, and so is
    /// one carrying invisible characters; the staff member themselves is not.
    #[tokio::test]
    async fn a_lookalike_of_a_staff_member_is_called_out() {
        let mut h = harness(true);
        h.listener.deps.staff_list.add_id("usr_church");
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Church", "usr_church"))).await;
        h.listener.handle(entry(false, 102, player_joined("Ｃｈｕｒｃｈ", "usr_fake"))).await;
        h.listener.handle(entry(false, 103, player_joined("Bla\u{200B}ke", "usr_hidden"))).await;

        assert!(h.ui.player("usr_church").unwrap().advisory.as_deref().is_none_or(|a| !a.contains("looks like")));
        let fake = h.ui.player("usr_fake").unwrap().advisory.clone().unwrap_or_default();
        assert!(fake.contains("Name looks like staff member Church"), "{fake}");
        let hidden = h.ui.player("usr_hidden").unwrap().advisory.clone().unwrap_or_default();
        assert!(hidden.contains("Hidden characters in name"), "{hidden}");
        assert!(h.tts.spoken().iter().any(|line| line.contains("Name looks like staff member Church")));
    }

    /// With "ask a moderator" on, a matched join posts a Ban button to
    /// Discord and bans nobody.
    #[tokio::test]
    async fn auto_ban_asks_a_moderator_when_set_to() {
        let mut h = harness(true);
        h.listener.deps.staff_list.add_id("usr_staff");
        h.listener.deps.settings.auto_ban_asks_moderator.set(Some(true), "test");
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        let group = AutoBanGroup { id: "grp_raiders".into(), last_seen_name: Some("Raiders".into()) };
        h.listener.enforce_auto_ban("Raider", "usr_raider", &[group], None).await;
        while h.tts.spoken().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(h.emitter.events(), vec!["auto_ban_request:usr_raider:Raiders".to_string()]);
        assert!(h.tts.spoken().iter().any(|line| line.contains("Ban requested in Discord")));
    }

    /// A log that shows more people than an instance can hold is being
    /// written by something other than VRChat; auto-ban stops trusting it.
    #[tokio::test]
    async fn an_impossible_crowd_stops_automatic_bans() {
        let mut h = harness(true);
        h.listener.deps.staff_list.add_id("usr_staff");
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        for i in 0..=MAX_PLAUSIBLE_PRESENT {
            h.listener.roster.join(&format!("usr_fake{i}"), &format!("Fake{i}"), false, || {});
        }
        h.listener.handle(entry(false, 101, player_joined("OneTooMany", "usr_toomany"))).await;
        assert!(h.listener.log_untrusted);
        assert!(h.tts.spoken().iter().any(|line| line.contains("fake join lines")));

        let group = AutoBanGroup { id: "grp_raiders".into(), last_seen_name: None };
        h.listener.enforce_auto_ban("Raider", "usr_raider", &[group], None).await;
        assert!(h.ui.calls().cli.iter().any(|line| line.contains("Automatic ban held back")));

        // A new instance starts trusted again.
        h.listener.handle(entry(false, 200, LogEventKind::UserLeft)).await;
        h.listener.handle(entry(false, 201, joined(GROUP_LOCATION))).await;
        assert!(!h.listener.log_untrusted);
    }

    /// VRChat often logs no leave for the other players when you
    /// disconnect or are kicked. They must not carry over as present into
    /// the next instance.
    #[tokio::test]
    async fn players_never_carry_over_into_the_next_instance() {
        let mut h = harness(true);
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Church", "usr_church"))).await;
        h.listener.handle(entry(false, 102, player_joined("Stranger", "usr_stranger"))).await;
        // Straight out, with no OnPlayerLeft for either of them.
        h.listener.handle(entry(false, 200, LogEventKind::UserLeft)).await;
        h.listener.handle(entry(false, 201, joined(PRIVATE_LOCATION))).await;

        assert_eq!(h.listener.roster.present_count(), 0);
        assert!(h.listener.prev_instance_user_ids.contains("usr_church"), "the last instance is still remembered");
        assert!(h.listener.display_name_to_user_id.contains_key("Church"));

        // A second move forgets the first lobby's names.
        h.listener.handle(entry(false, 300, LogEventKind::UserLeft)).await;
        assert!(!h.listener.display_name_to_user_id.contains_key("Church"));
    }

    /// A location without the configured group id is not a group instance,
    /// which is the gate on every Discord emission and custom event.
    #[tokio::test]
    async fn only_group_instances_emit_audit_events() {
        let mut h = harness(true);
        h.listener.handle(entry(false, 100, joined(PRIVATE_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Someone", "usr_someone"))).await;
        assert!(h.emitter.events().is_empty(), "a private instance emits nothing");
        // ...but the player still shows in the table.
        assert_eq!(h.ui.calls().joins.len(), 1);

        h.listener.handle(entry(false, 200, LogEventKind::UserLeft)).await;
        h.listener.handle(entry(false, 201, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 202, player_joined("Someone", "usr_someone"))).await;
        assert_eq!(h.emitter.events(), vec!["user_join:usr_someone".to_string()]);

        h.listener.handle(entry(false, 203, player_left("Someone", "usr_someone"))).await;
        assert_eq!(
            h.emitter.events(),
            vec!["user_join:usr_someone".to_string(), "user_leave:usr_someone".to_string()]
        );
    }

    /// With no group id configured nothing is ever a group instance — the
    /// stale/blank `vrchat_group_id` failure mode that silently stops all
    /// logging in the Java build.
    #[tokio::test]
    async fn without_a_configured_group_id_nothing_is_a_group_instance() {
        let mut h = harness(false);
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Someone", "usr_someone"))).await;
        assert!(h.emitter.events().is_empty());
        assert!(
            !h.ui.calls().instance.as_ref().unwrap().is_group_instance,
            "no configured group means the instance can't be ours"
        );
    }

    /// Catch-up rows are queued and flushed in log order at `CatchUp`, so
    /// people already in the instance when Celeste starts still appear.
    #[tokio::test]
    async fn catch_up_rows_appear_when_catch_up_completes() {
        let mut h = harness(true);
        h.listener.handle(TailerEvent::Init { file: std::path::PathBuf::from("output_log_x.txt") }).await;
        h.listener.handle(entry(true, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(true, 101, player_joined("Early", "usr_early"))).await;
        h.listener.handle(entry(true, 102, player_joined("AlsoEarly", "usr_also"))).await;
        assert!(h.ui.calls().joins.is_empty(), "catch-up rows are deferred, not shown as they are read");

        h.listener.handle(TailerEvent::CatchUp { file: Some(std::path::PathBuf::from("output_log_x.txt")) }).await;
        let names: Vec<String> = h.ui.calls().joins.iter().map(|j| j.name.clone()).collect();
        assert_eq!(names, vec!["Early".to_string(), "AlsoEarly".to_string()], "flushed in log order");
        // Catch-up is silent: no announcements for people who were already
        // there before Celeste started.
        assert!(h.tts.spoken().is_empty());
        // And no Discord emission for historical joins either.
        assert!(h.emitter.events().is_empty());
    }

    /// Celeste restarted while VRChat is already running: catch-up beats the
    /// VRChat sign-in, so the checks must wait rather than burn themselves
    /// on a client that does not exist yet.
    #[tokio::test]
    async fn catch_up_checks_wait_for_a_vrchat_client_and_then_fill_in() {
        const EARLY: &str = "usr_77777777-7777-7777-7777-777777777777";
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/users/{EARLY}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": EARLY,
                "displayName": "Early",
                "tags": ["system_trust_basic"],
                "date_joined": "2020-01-01"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/users/{EARLY}/groups")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .mount(&server)
            .await;

        let mut h = harness(true);
        h.listener.handle(TailerEvent::Init { file: std::path::PathBuf::from("output_log_x.txt") }).await;
        h.listener.handle(entry(true, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(true, 101, player_joined("Early", EARLY))).await;
        // Signed out, exactly as during a restart-while-running.
        h.listener.handle(TailerEvent::CatchUp { file: Some(std::path::PathBuf::from("output_log_x.txt")) }).await;

        assert!(h.ui.player(EARLY).is_some(), "the row still appears from the log");
        assert!(
            h.listener.has_pending_checks(),
            "the check is held, not spent on a client that does not exist"
        );

        *h.listener.deps.vrchat.write().await = Some(Arc::new(
            VrChatClient::with_base_url(&server.uri()).unwrap(),
        ));
        h.listener.retry_pending_checks().await;

        assert!(!h.listener.has_pending_checks(), "the queue drains once it can");
        let row = h.ui.player(EARLY).expect("row");
        assert_ne!(row.trust_rank, TrustRank::Unknown, "rank filled in without a rejoin");
        assert!(row.account_age.is_some(), "account age filled in too");
    }

    /// A join and a leave for the same player during catch-up must flush in
    /// order — the inversion that used to leave departed players marked
    /// present and inflate the count.
    #[tokio::test]
    async fn a_catch_up_join_then_leave_ends_as_departed() {
        let mut h = harness(true);
        h.listener.handle(entry(true, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(true, 101, player_joined("Passer", "usr_passer"))).await;
        h.listener.handle(entry(true, 102, player_left("Passer", "usr_passer"))).await;
        h.listener.handle(TailerEvent::CatchUp { file: Some(std::path::PathBuf::from("x")) }).await;

        let player = h.ui.player("usr_passer").expect("the row still exists");
        assert!(player.left.is_some(), "a player who left during catch-up must not read as present");
    }

    /// Rejoining the *same* instance marks the row as a carried-over rejoin
    /// so its original join time is kept.
    #[test]
    fn only_a_low_rank_account_leaving_within_the_threshold_is_a_brief_visit() {
        assert!(is_brief_visit(TrustRank::Visitor, 0, 10));
        assert!(is_brief_visit(TrustRank::Nuisance, 9, 10));
        assert!(!is_brief_visit(TrustRank::Visitor, 10, 10));
        assert!(!is_brief_visit(TrustRank::NewUser, 0, 10));
        assert!(!is_brief_visit(TrustRank::Unknown, 0, 10), "a failed lookup is not evidence");
    }

    #[test]
    fn a_brief_visit_is_described_with_what_the_join_check_found() {
        let facts = JoinFacts {
            trust_rank: TrustRank::Visitor,
            account_age: Some((0, 0, 0)),
            group_count: Some(14),
        };
        assert_eq!(
            describe_brief_visit(&facts, 0, Some("Robot")),
            "Visitor, 0 days old, left within a second, in 14 groups, wearing Robot"
        );
        let sparse = JoinFacts { trust_rank: TrustRank::Visitor, account_age: None, group_count: None };
        assert_eq!(describe_brief_visit(&sparse, 1, None), "Visitor, left after 1 second");
    }

    async fn mount_profile(server: &MockServer, user_id: &str, tags: serde_json::Value, groups: usize) {
        Mock::given(method("GET"))
            .and(path(format!("/users/{user_id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": user_id,
                "displayName": "Snap",
                "tags": tags,
                "date_joined": Utc::now().date_naive().to_string()
            })))
            .mount(server)
            .await;
        let memberships: Vec<_> = (0..groups)
            .map(|n| serde_json::json!({ "groupId": format!("grp_{n:08}-0000-0000-0000-000000000000"), "name": format!("Group {n}") }))
            .collect();
        Mock::given(method("GET"))
            .and(path(format!("/users/{user_id}/groups")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::Value::Array(memberships)))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn a_visitor_in_and_out_within_a_second_is_called_out_spoken_and_posted() {
        const SNAP: &str = "usr_55555555-5555-5555-5555-555555555555";
        let server = MockServer::start().await;
        mount_group_instance(&server).await;
        mount_profile(&server, SNAP, serde_json::json!([]), 14).await;
        let mut h = harness(true);
        *h.listener.deps.vrchat.write().await =
            Some(Arc::new(VrChatClient::with_base_url(&server.uri()).unwrap()));
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 200, player_joined("Snap", SNAP))).await;
        h.listener.handle(entry(false, 200, player_left("Snap", SNAP))).await;

        let said = "Visitor, 0 days old, left within a second, in 14 groups";
        assert!(h.ui.calls().cli.iter().any(|line| line.contains("Brief visit: Snap") && line.contains(said)));
        assert!(h.tts.spoken().iter().any(|line| line.starts_with("Brief visit, Snap,") && line.contains(said)));
        assert!(h.emitter.events().iter().any(|event| event == &format!("brief_visit:{SNAP}:{said}")));
    }

    #[tokio::test]
    async fn an_established_account_or_a_longer_stay_is_left_alone() {
        const KNOWN: &str = "usr_66666666-6666-6666-6666-666666666666";
        const STAYER: &str = "usr_77777777-7777-7777-7777-777777777777";
        let server = MockServer::start().await;
        mount_profile(&server, KNOWN, serde_json::json!(["system_trust_basic", "system_trust_known"]), 3).await;
        mount_profile(&server, STAYER, serde_json::json!([]), 3).await;
        let mut h = harness(true);
        *h.listener.deps.vrchat.write().await =
            Some(Arc::new(VrChatClient::with_base_url(&server.uri()).unwrap()));
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 200, player_joined("Known", KNOWN))).await;
        h.listener.handle(entry(false, 200, player_left("Known", KNOWN))).await;
        h.listener.handle(entry(false, 300, player_joined("Stayer", STAYER))).await;
        h.listener.handle(entry(false, 360, player_left("Stayer", STAYER))).await;

        assert!(!h.ui.calls().cli.iter().any(|line| line.contains("Brief visit")));
        assert!(!h.tts.spoken().iter().any(|line| line.starts_with("Brief visit")));
        assert!(!h.emitter.events().iter().any(|event| event.starts_with("brief_visit:")));
    }

    fn raider(number: usize) -> (String, String) {
        (format!("raider{number}"), format!("usr_{number:08}-aaaa-bbbb-cccc-dddddddddddd"))
    }

    /// Signed in, with `count` accounts made today ready to join, and
    /// somebody ordinary having joined long before.
    async fn before_a_raid(server: &MockServer, count: usize) -> Harness {
        mount_group_instance(server).await;
        for number in 0..count {
            mount_profile(server, &raider(number).1, serde_json::json!([]), 0).await;
        }
        let mut h = harness(true);
        sign_in(&h, server).await;
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Host", "usr_host"))).await;
        h
    }

    #[tokio::test]
    async fn a_raid_is_called_out_once_and_listed() {
        const HIT: &str = "usr_99999999-9999-9999-9999-999999999999";
        let server = MockServer::start().await;
        let mut h = before_a_raid(&server, 14).await;
        mount_profile(&server, HIT, serde_json::json!([]), 0).await;
        h.listener.deps.watched_users.add_watched_entity(celeste_core::watched_entities::WatchedEntity {
            message: Some("Known raider".to_string()),
            ..celeste_core::watched_entities::WatchedEntity::new(HIT)
        });
        for number in 0..14 {
            let (name, id) = raider(number);
            h.listener.handle(entry(false, 1000, player_joined(&name, &id))).await;
        }
        h.listener.handle(entry(false, 1001, player_joined("Hit", HIT))).await;
        for number in 0..14 {
            let (name, id) = raider(number);
            h.listener.handle(entry(false, 1001, player_left(&name, &id))).await;
        }

        // The nine before it were still waiting, and are taken back.
        let spoken = h.tts.spoken();
        assert_eq!(spoken.len(), 2, "{spoken:?}");
        assert_eq!(
            spoken[0],
            "[nuisance chime] 10 new accounts joined within a second."
        );
        assert!(spoken[1].starts_with("Hit joined the lobby. Known raider."));
        // Every one of them is marked in the list, those before the alert too.
        assert!((0..14).all(|number| h.ui.player(&raider(number).1).unwrap().raider));
        assert!(h.ui.player(HIT).unwrap().raider && !h.ui.player("usr_host").unwrap().raider);
        tokio::task::yield_now().await;
        assert!(h.emitter.events().contains(&"raid:Possible raid:0".to_string()));
        assert!(!h.emitter.events().iter().any(|event| event.starts_with("brief_visit:")));

        // Leaving the instance ends it.
        h.listener.handle(entry(false, 1100, LogEventKind::UserLeft)).await;
        tokio::task::yield_now().await;
        assert!(h.ui.calls().cli.iter().any(|line| line.starts_with("The raid is over: 15 accounts took part.")));
        assert!(!h.listener.raid.is_active());
        let lists: Vec<_> = std::fs::read_dir(h.listener.deps.settings.data_dir.join("raids"))
            .unwrap()
            .map(|file| file.unwrap().path())
            .collect();
        assert_eq!(lists.len(), 2);
        let ids = lists.iter().find(|path| path.to_string_lossy().ends_with("-ids.txt")).unwrap();
        assert_eq!(std::fs::read_to_string(ids).unwrap().lines().count(), 15);
    }

    /// VRChat writes the kick just before the leave.
    #[tokio::test]
    async fn a_kick_is_marked_on_the_row_and_a_plain_leave_is_not() {
        let server = MockServer::start().await;
        let mut h = before_a_raid(&server, 2).await;
        for number in 0..2 {
            let (name, id) = raider(number);
            h.listener.handle(entry(false, 1000, player_joined(&name, &id))).await;
        }
        let kicked = LogEventKind::PlayerKicked { display_name: raider(0).0 };
        h.listener.handle(entry(false, 1001, kicked)).await;
        for number in 0..2 {
            let (name, id) = raider(number);
            h.listener.handle(entry(false, 1001, player_left(&name, &id))).await;
        }
        let row = |number| h.ui.player(&raider(number).1).unwrap();
        assert!(row(0).kicked && row(0).left.is_some());
        assert!(!row(1).kicked && row(1).left.is_some());
        assert!(!row(0).raider, "two accounts are no raid");
    }

    #[tokio::test]
    async fn a_raid_over_is_posted_with_its_list() {
        let server = MockServer::start().await;
        let mut h = before_a_raid(&server, 10).await;
        for number in 0..10 {
            let (name, id) = raider(number);
            h.listener.handle(entry(false, 1000, player_joined(&name, &id))).await;
        }
        assert!(h.listener.raid.is_active());
        let now = std::time::Instant::now();
        h.listener.follow_raid(now + std::time::Duration::from_secs(60));
        assert!(h.listener.raid.is_active());
        h.listener.follow_raid(now + std::time::Duration::from_secs(200));
        assert!(!h.listener.raid.is_active());
        tokio::task::yield_now().await;
        assert!(h.emitter.events().contains(&"raid:Raid over:10".to_string()));
    }

    /// Closing in the middle of a raid used to lose the post with its list.
    #[tokio::test]
    async fn closing_celeste_posts_the_raid_so_far() {
        let server = MockServer::start().await;
        let mut h = before_a_raid(&server, 10).await;
        for number in 0..10 {
            let (name, id) = raider(number);
            h.log(1000, player_joined(&name, &id)).await;
        }
        let emitter = h.emitter.clone();
        let (closer, closing) = closer();
        let (_log, events) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(run(h.listener, events, closing));
        closer.close().await;
        assert!(emitter.events().contains(&"raid:Raid over:10".to_string()), "{:?}", emitter.events());
        // Nobody left to answer.
        closer.close().await;
    }

    #[tokio::test]
    async fn turning_the_raid_alert_off_ends_the_one_going_on() {
        let server = MockServer::start().await;
        let mut h = before_a_raid(&server, 10).await;
        for number in 0..10 {
            let (name, id) = raider(number);
            h.log(1000, player_joined(&name, &id)).await;
        }
        h.listener.deps.settings.announce_raid.set(Some(false), "test");
        assert!(h.listener.covered_by_raid_alert(&raider(0).1), "it was spoken, so they stay quiet");
        h.listener.deps.settings.advisory_flag_raid.set(Some(false), "test");
        h.listener.follow_raid(std::time::Instant::now());
        assert!(!h.listener.raid.is_active());
    }

    /// Somebody could be named in fake join lines to get them banned.
    #[tokio::test]
    async fn a_raid_in_a_log_that_cannot_be_trusted_is_not_handed_out_for_banning() {
        let server = MockServer::start().await;
        let mut h = before_a_raid(&server, 10).await;
        for number in 0..10 {
            let (name, id) = raider(number);
            h.listener.handle(entry(false, 1000, player_joined(&name, &id))).await;
        }
        h.listener.log_untrusted = true;
        h.listener.handle(entry(false, 1100, LogEventKind::UserLeft)).await;
        tokio::task::yield_now().await;
        assert!(h.emitter.events().contains(&"raid:Raid over:0".to_string()));
        assert!(h.ui.calls().cli.iter().any(|line| line.contains("Don't ban from it")));
    }

    #[tokio::test]
    async fn without_the_spoken_alert_everybody_is_still_called_out() {
        let server = MockServer::start().await;
        let mut h = before_a_raid(&server, 12).await;
        h.listener.deps.settings.announce_raid.set(Some(false), "test");
        for number in 0..12 {
            let (name, id) = raider(number);
            h.listener.handle(entry(false, 1000, player_joined(&name, &id))).await;
        }
        assert!(h.listener.raid.is_active());
        assert_eq!(h.tts.spoken().len(), 12);
    }

    #[tokio::test]
    async fn rejoining_the_same_instance_is_flagged_as_a_rejoin() {
        let mut h = harness(true);
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Stayer", "usr_stayer"))).await;
        h.listener.handle(entry(false, 150, LogEventKind::UserLeft)).await;
        h.listener.handle(entry(false, 160, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 161, player_joined("Stayer", "usr_stayer"))).await;

        let last = h.ui.calls().joins.last().cloned().unwrap();
        assert!(last.is_rejoin_from_prev, "same location + present before = carried-over rejoin");

        // A different instance is not a rejoin.
        h.listener.handle(entry(false, 200, LogEventKind::UserLeft)).await;
        h.listener.handle(entry(false, 201, joined(PRIVATE_LOCATION))).await;
        h.listener.handle(entry(false, 202, player_joined("Stayer", "usr_stayer"))).await;
        assert!(!h.ui.calls().joins.last().unwrap().is_rejoin_from_prev);
    }

    /// The mixed-character-name check runs with no VRChat session at all,
    /// because it reads only the display name — so it works during the
    /// window before login completes.
    #[tokio::test]
    async fn a_mixed_script_name_is_flagged_and_announced() {
        let mut h = harness(true);
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        // Latin name with Cyrillic lookalikes, from a real log.
        h.listener.handle(entry(false, 101, player_joined("Вlakе", "usr_spoof"))).await;

        let advisory = h.ui.player("usr_spoof").unwrap().advisory.unwrap();
        assert_eq!(advisory, "Mixed-character name (Cyrillic)");
        assert_eq!(
            h.tts.spoken(),
            vec!["[mixed-name alert] Blake joined the lobby. Cyrillic letters in name.".to_string()]
        );
    }

    /// The local user is exempt: Celeste must not flag its own account's
    /// name on every single join.
    #[tokio::test]
    async fn the_local_users_own_name_is_not_flagged() {
        let mut h = harness(true);
        h.listener
            .handle(entry(
                false,
                90,
                LogEventKind::UserAuthenticated { display_name: "Вlakе".into(), user_id: "usr_self".into() },
            ))
            .await;
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Вlakе", "usr_self"))).await;

        assert!(h.ui.player("usr_self").unwrap().advisory.is_none());
        assert!(h.tts.spoken().is_empty());
    }

    /// A world can write VRChat's sign-in line naming a visitor. Believing
    /// it exempted that visitor from the name checks.
    #[tokio::test]
    async fn a_sign_in_line_written_by_a_world_is_ignored() {
        let auth = |id: &str| LogEventKind::UserAuthenticated { display_name: "x".into(), user_id: id.into() };
        let mut h = harness(true);
        h.listener.handle(entry(false, 90, auth("usr_self"))).await;
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, auth("usr_spoof"))).await;
        assert_eq!(h.listener.client_user_id.as_deref(), Some("usr_self"));
        h.listener.handle(entry(false, 102, player_joined("Вlakе", "usr_spoof"))).await;
        assert!(h.ui.player("usr_spoof").unwrap().advisory.is_some());

        // Nor after a line saying you left, which it can write as well.
        h.listener.handle(entry(false, 110, LogEventKind::UserLeft)).await;
        h.listener.handle(entry(false, 111, auth("usr_other"))).await;
        assert_eq!(h.listener.client_user_id.as_deref(), Some("usr_self"));
        // A new VRChat session starts over.
        h.listener.handle(entry(false, 112, joined(GROUP_LOCATION))).await;
        h.listener.handle(TailerEvent::Init { file: "output_log_new.txt".into() }).await;
        h.listener.handle(entry(false, 113, auth("usr_other"))).await;
        assert_eq!(h.listener.client_user_id.as_deref(), Some("usr_other"));
    }

    fn signed_in_as(id: &str) -> LogEventKind {
        LogEventKind::UserAuthenticated { display_name: "me".into(), user_id: id.into() }
    }

    /// Where VRChat says your account is.
    async fn mount_whereabouts(server: &MockServer, location: &str) {
        Mock::given(method("GET"))
            .and(path("/users/usr_me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "usr_me", "location": location})))
            .mount(server)
            .await;
    }

    /// You, Ann, Ben, Cat and Dee are in the group's instance, and the log
    /// says you moved to a private one.
    async fn moved_away(server: &MockServer) -> Harness {
        mount_group_instance(server).await;
        let mut h = harness(true);
        sign_in(&h, server).await;
        h.log(90, signed_in_as("usr_me")).await;
        h.log(100, joined(GROUP_LOCATION)).await;
        for (name, id) in [("me", "usr_me"), ("Ann", "usr_ann"), ("Ben", "usr_ben"), ("Cat", "usr_cat"), ("Dee", "usr_dee")] {
            h.log(101, player_joined(name, id)).await;
        }
        h.log(500, joined(PRIVATE_LOCATION)).await;
        h
    }

    /// One such line from a world used to switch Celeste off for the group's
    /// instance until you really left it.
    #[tokio::test]
    async fn a_fake_line_about_moving_does_not_lose_the_group_instance() {
        let server = MockServer::start().await;
        mount_whereabouts(&server, GROUP_LOCATION).await;
        let mut h = moved_away(&server).await;
        h.log(510, player_joined("Early", "usr_early")).await;
        assert!(!h.listener.is_in_group_instance);
        h.log(600, player_left("Ann", "usr_ann")).await;

        assert!(h.listener.is_in_group_instance && h.listener.log_untrusted);
        assert_eq!(h.listener.client_location.as_deref(), Some(GROUP_LOCATION));
        assert!(h.ui.calls().instance.as_ref().unwrap().is_group_instance);
        let mut here = h.listener.roster.present_user_ids();
        here.sort();
        assert_eq!(here, ["usr_ben", "usr_cat", "usr_dee", "usr_early", "usr_me"]);
        assert!(h.tts.spoken().iter().any(|line| line.contains("still in your group's instance")));
        assert!(h.emitter.events().contains(&"user_leave:usr_ann".to_string()));
        h.log(610, player_joined("New", "usr_new")).await;
        assert!(h.emitter.events().contains(&"user_join:usr_new".to_string()));
        // The rows are filled in again, with nothing said a second time.
        let said = h.tts.spoken().len();
        h.listener.retry_pending_checks().await;
        assert_eq!(h.tts.spoken().len(), said);
    }

    /// Without VRChat's word for it, it takes three.
    #[tokio::test]
    async fn several_people_leaving_the_old_instance_say_so_too() {
        let server = MockServer::start().await;
        mount_whereabouts(&server, "private").await;
        let mut h = moved_away(&server).await;
        h.log(600, player_left("Ann", "usr_ann")).await;
        h.log(601, player_left("Ben", "usr_ben")).await;
        assert!(!h.listener.is_in_group_instance);
        h.log(602, player_left("Cat", "usr_cat")).await;
        assert!(h.listener.is_in_group_instance);
        assert_eq!(h.listener.roster.present_count(), 2);
    }

    #[tokio::test]
    async fn really_moving_is_never_taken_back() {
        for whereabouts in [PRIVATE_LOCATION, "private", "traveling"] {
            let server = MockServer::start().await;
            mount_whereabouts(&server, whereabouts).await;
            let mut h = moved_away(&server).await;
            // The rest of the room, logged around the move.
            for (name, id) in [("Ann", "usr_ann"), ("Ben", "usr_ben"), ("Cat", "usr_cat"), ("Dee", "usr_dee")] {
                h.log(505, player_left(name, id)).await;
            }
            // Friends who came along and went again.
            for (name, id) in [("Ann", "usr_ann"), ("Ben", "usr_ben"), ("Cat", "usr_cat")] {
                h.log(700, player_joined(name, id)).await;
                h.log(900, player_left(name, id)).await;
            }
            assert!(!h.listener.is_in_group_instance, "{whereabouts}");
            assert_eq!(h.listener.client_location.as_deref(), Some(PRIVATE_LOCATION));
        }
    }

    /// The crash after it passed for a normal exit.
    #[tokio::test]
    async fn a_fake_quit_line_does_not_hide_a_crash() {
        for (carries_on, reported) in [(true, true), (false, false)] {
            let mut h = harness(true);
            h.log(100, joined(PRIVATE_LOCATION)).await;
            h.listener.handle(caught_up()).await;
            h.log(200, LogEventKind::UserQuit { lifetime_seconds: 5.0 }).await;
            h.log(205, LogEventKind::UserLeft).await;
            if carries_on {
                h.log(300, player_joined("A", "usr_a")).await;
            }
            assert_eq!(h.listener.crash_watch.finish().is_some(), reported);
        }
    }

    #[tokio::test]
    async fn an_avatar_named_like_the_line_itself_is_still_somebodys() {
        let mut h = harness(true);
        h.log(100, joined(PRIVATE_LOCATION)).await;
        h.log(101, player_joined("Mallory", "usr_m")).await;
        h.log(101, player_joined("a to avatar b", "usr_b")).await;
        for (line, id, avatar) in [
            ("Switching Mallory to avatar foo to avatar bar", "usr_m", "foo to avatar bar"),
            ("Switching a to avatar b to avatar Robot", "usr_b", "Robot"),
            ("Switching Mallory to avatar Robot", "usr_m", "Robot"),
        ] {
            let kind = celeste_vrchat::log_tail::parse_entry_text(&format!("[Behaviour] {line}")).unwrap();
            h.log(102, kind).await;
            assert_eq!(h.ui.player(id).unwrap().avatar_name.as_deref(), Some(avatar), "{line}");
        }
    }

    /// One failed lookup used to leave the rank unknown for as long as they
    /// stayed, with nothing said and nothing counted towards a raid.
    #[tokio::test]
    async fn a_profile_that_could_not_be_read_is_asked_for_again() {
        let server = MockServer::start().await;
        mount_group_instance(&server).await;
        let mut h = harness(true);
        h.listener.deps.settings.raid_accounts.set(Some(3), "test");
        for number in 0..3 {
            let id = raider(number).1;
            Mock::given(method("GET"))
                .and(path(format!("/users/{id}")))
                .respond_with(ResponseTemplate::new(500))
                .up_to_n_times(1)
                .mount(&server)
                .await;
            mount_profile(&server, &id, serde_json::json!(["system_probable_troll"]), 0).await;
        }
        sign_in(&h, &server).await;
        h.log(100, joined(GROUP_LOCATION)).await;
        h.log(101, player_joined("Host", "usr_host")).await;
        for number in 0..3 {
            let (name, id) = raider(number);
            h.log(1000, player_joined(&name, &id)).await;
        }
        let row = |h: &Harness, number| h.ui.player(&raider(number).1).unwrap();
        assert!(row(&h, 0).advisory.unwrap().contains("Profile not checked yet"));
        assert!(!h.listener.raid.is_active());

        h.listener.retry_pending_checks().await;
        assert_eq!(row(&h, 0).trust_rank, TrustRank::Nuisance);
        assert!(!row(&h, 0).advisory.unwrap().contains("not checked"));
        assert!(h.listener.raid.is_active(), "counted from when they joined");
        assert!((0..3).all(|number| row(&h, number).raider));
        assert!(!h.listener.deferred_checks.iter().any(|check| check.user_id != "usr_host"));
        assert!(h.tts.spoken().iter().any(|line| line.contains("3 new accounts joined within a second")), "{:?}", h.tts.spoken());
    }

    #[tokio::test]
    async fn what_a_late_profile_says_is_called_out_once() {
        let server = MockServer::start().await;
        let id = raider(0).1;
        Mock::given(method("GET"))
            .and(path(format!("/users/{id}")))
            .respond_with(ResponseTemplate::new(500))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        mount_profile(&server, &id, serde_json::json!(["system_probable_troll"]), 0).await;
        let mut h = harness(true);
        sign_in(&h, &server).await;
        h.log(100, joined(PRIVATE_LOCATION)).await;
        h.log(200, player_joined("Q", &id)).await;
        assert!(h.tts.spoken().is_empty());
        h.listener.retry_pending_checks().await;
        h.listener.retry_pending_checks().await;
        let spoken = h.tts.spoken();
        assert_eq!(spoken.len(), 1, "{spoken:?}");
        assert!(spoken[0].contains("Q is in the lobby.") && spoken[0].contains("Nuisance rank"));
    }

    #[tokio::test]
    async fn desktop_notifications_follow_their_switches() {
        for (on, group, expected) in [(false, true, 0), (true, true, 1), (true, false, 0)] {
            let server = MockServer::start().await;
            mount_groups(&server, "usr_bad", &["grp_bad"]).await;
            let mut h = harness(true);
            h.listener.deps.settings.notify_desktop_enabled.set(Some(on), "test");
            h.listener.deps.settings.toast_notify_watched_groups.set(Some(group), "test");
            let mut watched = celeste_core::watched_groups::WatchedGroup::new("grp_bad");
            watched.message = Some("Bad".into());
            h.listener.deps.watched_groups.add_watched_group(watched);
            sign_in(&h, &server).await;
            h.log(100, joined(PRIVATE_LOCATION)).await;
            h.log(101, player_joined("B", "usr_bad")).await;
            h.log(101, player_joined("Nobody", "usr_nobody")).await;
            let raised = h.ui.calls().notifications.clone();
            assert_eq!(raised.len(), expected, "{raised:?}");
            assert!(raised.iter().all(|text| text.starts_with("B: ") && text.contains("Bad")));
        }
    }

    #[tokio::test]
    async fn a_vote_to_kick_marks_the_row_unless_that_is_off() {
        for on in [true, false] {
            let mut h = harness(true);
            h.listener.deps.settings.advisory_show_votes_to_kick.set(Some(on), "test");
            h.listener.deps.settings.notify_desktop_enabled.set(Some(true), "test");
            h.log(100, joined(PRIVATE_LOCATION)).await;
            h.log(101, player_joined("T", "usr_t")).await;
            h.log(102, LogEventKind::VtkInit { target_display_name: "T".into(), actor_display_name: None }).await;
            let row = h.ui.player("usr_t").unwrap();
            assert_eq!(row.advisory.is_some_and(|text| text.contains("Vote to kick started")), on);
            assert_eq!(h.ui.calls().notifications, ["T: A vote to kick them has started."]);
        }
    }

    /// A watched user's message becomes the row advisory and is spoken.
    #[tokio::test]
    async fn a_watched_user_produces_an_advisory_and_a_callout() {
        let h_dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::open(h_dir.path()));
        settings.store.set_string("vrchat_group_id", GROUP_ID);
        let watched_users = Arc::new(WatchedEntities::open(
            h_dir.path(),
            "watched_users.json",
            celeste_core::watched_entities::is_valid_user_id,
        ));
        let mut entity = celeste_core::watched_entities::WatchedEntity::new("usr_11111111-1111-1111-1111-111111111111");
        entity.message = Some("Known ban evader".to_string());
        entity.priority = 500;
        watched_users.add_watched_entity(entity);

        let ui = RecordingUi::default();
        let tts = RecordingTts::default();
        let mut listener = CelesteEventListener::new(ListenerDeps {
            ui: Arc::new(ui.clone()),
            vrchat: Arc::new(tokio::sync::RwLock::new(None)),
            settings,
            data: Arc::new(CelesteData::open(h_dir.path())),
            staff_list: Arc::new(StaffList::open(h_dir.path(), "staff_list.json")),
            watched_users,
            watched_avatars: Arc::new(WatchedEntities::open(
                h_dir.path(),
                "watched_avatars.json",
                celeste_core::watched_entities::is_valid_avatar_id,
            )),
            watched_groups: Arc::new(WatchedGroups::open(h_dir.path(), "watched_groups.json")),
            auto_ban_groups: Arc::new(AutoBanGroups::open(h_dir.path())),
            pronoun_lists: Arc::new(PronounLists::open(h_dir.path())),
            bot_markers: Arc::new(BotMarkers::open(h_dir.path())),
            tts: Arc::new(tts.clone()),
            avatar_search: Arc::new(crate::NoAvatarSearch),
            emitter: Arc::new(crate::NoopAuditEmitter),
        });

        listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        listener
            .handle(entry(false, 101, player_joined("Evader", "usr_11111111-1111-1111-1111-111111111111")))
            .await;

        let player = ui.player("usr_11111111-1111-1111-1111-111111111111").unwrap();
        assert_eq!(player.advisory.as_deref(), Some("Known ban evader"));
        assert_eq!(player.priority, 500, "a watched user's own priority places the row");
        assert_eq!(tts.spoken().len(), 1);
        assert!(tts.spoken()[0].contains("Evader"), "the callout names the player: {:?}", tts.spoken());
        assert!(tts.spoken()[0].contains("Known ban evader"));
    }

    /// Avatar switches update the row, and a switch by someone who has
    /// already left is ignored.
    #[tokio::test]
    async fn avatar_switches_track_present_players_only() {
        let mut h = harness(true);
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Wearer", "usr_wearer"))).await;
        h.listener
            .handle(entry(
                false,
                102,
                LogEventKind::PlayerSwitchAvatar {
                    display_name: "Wearer".into(),
                    avatar_display_name: "Thicc Catocat".into(),
                },
            ))
            .await;
        assert_eq!(h.ui.player("usr_wearer").unwrap().avatar_name.as_deref(), Some("Thicc Catocat"));

        h.listener.handle(entry(false, 103, player_left("Wearer", "usr_wearer"))).await;
        h.listener
            .handle(entry(
                false,
                104,
                LogEventKind::PlayerSwitchAvatar {
                    display_name: "Wearer".into(),
                    avatar_display_name: "Something Else".into(),
                },
            ))
            .await;
        assert_eq!(
            h.ui.player("usr_wearer").unwrap().avatar_name.as_deref(),
            Some("Thicc Catocat"),
            "a departed player's avatar is frozen, not updated"
        );
    }

    struct FixedAvatarSearch;

    #[async_trait::async_trait]
    impl crate::AvatarSearch for FixedAvatarSearch {
        async fn search_by_name(&self, avatar_display_name: &str) -> Vec<crate::SearchedAvatar> {
            assert_eq!(avatar_display_name, "Watched Avatar");
            vec![
                crate::SearchedAvatar {
                    id: "avtr_11111111-1111-1111-1111-111111111111".into(),
                    name: Some(avatar_display_name.into()),
                    performance_rating: None,
                },
                // Provider overlap must not make a single avatar ambiguous.
                crate::SearchedAvatar {
                    id: "avtr_11111111-1111-1111-1111-111111111111".into(),
                    name: Some(avatar_display_name.into()),
                    performance_rating: None,
                },
            ]
        }
    }

    /// The provider adapter was fully ported but avatar switches still
    /// called an obsolete empty stub, making every watched avatar inert.
    #[tokio::test]
    async fn avatar_switch_uses_the_configured_search_provider_for_watched_matches() {
        let mut h = harness_with_avatar_search(true, Arc::new(FixedAvatarSearch));
        let mut watched = celeste_core::watched_entities::WatchedEntity::new(
            "avtr_11111111-1111-1111-1111-111111111111",
        );
        watched.message = Some("Known crash avatar".into());
        h.listener.deps.watched_avatars.add_watched_entity(watched);

        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Wearer", "usr_wearer"))).await;
        h.listener
            .handle(entry(
                false,
                102,
                LogEventKind::PlayerSwitchAvatar {
                    display_name: "Wearer".into(),
                    avatar_display_name: "Watched Avatar".into(),
                },
            ))
            .await;
        h.avatar_answer().await;

        assert_eq!(
            h.ui.player("usr_wearer").unwrap().advisory.as_deref(),
            Some("Watched avatar: Known crash avatar")
        );
    }

    /// With no VRChat client at all, no log line may panic or stall — this
    /// is the state during startup and on a machine that never logs in.
    #[tokio::test]
    async fn every_event_kind_is_safe_without_a_vrchat_session() {
        let mut h = harness(true);
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        let events = vec![
            player_joined("A", "usr_a"),
            LogEventKind::PlayerSwitchAvatar { display_name: "A".into(), avatar_display_name: "Av".into() },
            LogEventKind::VtkInit { target_display_name: "A".into(), actor_display_name: Some("B".into()) },
            LogEventKind::PlayerSpawnPedestal {
                display_name: "A".into(),
                user_id: "usr_a".into(),
                content_type: "avatar".into(),
                content_id: "avtr_1".into(),
            },
            LogEventKind::PlayerSpawnSticker {
                display_name: "A".into(),
                user_id: "usr_a".into(),
                sticker_id: "sticker_1".into(),
            },
            LogEventKind::PlayerSpawnProp { user_id: "usr_a".into(), prop_id: "prop_1".into() },
            LogEventKind::ApiRequest { index: 1, method: "GET".into(), url: "https://api.vrchat.cloud/api/1/x".into() },
            LogEventKind::VideoLoad { display_name: "A".into(), url: "https://x/y".into(), title: String::new() },
            player_left("A", "usr_a"),
            LogEventKind::UserQuit { lifetime_seconds: 12.0 },
            LogEventKind::UserLeft,
        ];
        for (index, kind) in events.into_iter().enumerate() {
            h.listener.handle(entry(false, 200 + index as i64, kind)).await;
        }
        // Reaching here without a panic is the assertion; the emitter having
        // seen the group-instance events confirms it did real work.
        assert!(h.emitter.events().iter().any(|event| event.starts_with("user_join:")));
    }

    #[tokio::test]
    async fn vote_kick_tts_works_outside_the_configured_group_and_ignores_advisory_setting() {
        let mut h = harness(true);
        h.listener.deps.settings.advisory_show_votes_to_kick.set(Some(false), "test");
        h.listener.handle(entry(false, 100, joined(PRIVATE_LOCATION))).await;
        h.listener
            .handle(entry(
                false,
                101,
                LogEventKind::VtkInit {
                    target_display_name: "Target".into(),
                    actor_display_name: Some("Caller".into()),
                },
            ))
            .await;

        assert_eq!(h.tts.spoken().len(), 1);
        assert!(h.tts.spoken()[0].contains("Target"));
        assert!(
            !h.emitter.events().iter().any(|event| event.starts_with("vtk:")),
            "group audit output stays scoped to the configured group"
        );

        h.listener.deps.settings.announce_votes_to_kick.set(Some(false), "test");
        h.listener
            .handle(entry(
                false,
                102,
                LogEventKind::VtkInit {
                    target_display_name: "Another Target".into(),
                    actor_display_name: None,
                },
            ))
            .await;
        assert_eq!(h.tts.spoken().len(), 1, "the dedicated TTS toggle still disables the callout");
    }

    #[tokio::test]
    async fn vote_kick_is_still_spoken_inside_the_configured_group() {
        // The companion to the test above. Speaking a vote-kick now happens
        // before the group-instance check returns, so a refactor that moved
        // it back below would leave the out-of-group case passing while
        // silently muting the warning where it matters most. Both halves
        // have to be held down.
        let mut h = harness(true);
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener
            .handle(entry(
                false,
                101,
                LogEventKind::VtkInit {
                    target_display_name: "Target".into(),
                    actor_display_name: Some("Caller".into()),
                },
            ))
            .await;

        assert_eq!(h.tts.spoken().len(), 1, "a vote-kick in the group must still be spoken");
        assert!(h.tts.spoken()[0].contains("Target"));
        assert!(
            h.emitter.events().iter().any(|event| event.starts_with("vtk:")),
            "and inside the group it is still recorded for Discord and the audit history"
        );
    }

    #[tokio::test]
    async fn api_log_lines_emit_prints_and_only_emoji_inventory_items() {
        let server = MockServer::start().await;
        mount_group_instance(&server).await;
        for (request_path, body) in [
            (
                "/prints/prnt_1",
                serde_json::json!({
                    "id": "prnt_1",
                    "ownerId": "usr_owner",
                    "files": {"fileId": "file_print", "image": "https://example.test/print.png"}
                }),
            ),
            (
                "/user/usr_owner/inventory/inv_emoji",
                serde_json::json!({
                    "id": "inv_emoji",
                    "itemType": "emoji",
                    "metadata": {"fileId": "file_emoji"},
                    "imageUrl": "https://example.test/emoji.png"
                }),
            ),
            (
                "/user/usr_owner/inventory/inv_other",
                serde_json::json!({"id": "inv_other", "itemType": "sticker"}),
            ),
            (
                "/users/usr_owner",
                serde_json::json!({"id": "usr_owner", "displayName": "Owner"}),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(request_path))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
        }

        let mut h = harness(true);
        *h.listener.deps.vrchat.write().await = Some(Arc::new(VrChatClient::with_base_url(&server.uri()).unwrap()));
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        for (index, url) in [
            "https://api.vrchat.cloud/api/1/prints/prnt_1",
            "https://api.vrchat.cloud/api/1/user/usr_owner/inventory/inv_emoji",
            "https://api.vrchat.cloud/api/1/user/usr_owner/inventory/inv_other",
        ]
        .into_iter()
        .enumerate()
        {
            h.listener
                .handle(entry(
                    false,
                    101 + index as i64,
                    LogEventKind::ApiRequest { index: index as i32, method: "GET".into(), url: url.into() },
                ))
                .await;
        }

        // They are looked up in the background, in order.
        h.wait_for("emoji:usr_owner:inv_emoji").await;
        assert_eq!(
            h.emitter.events(),
            vec!["print:usr_owner:prnt_1".to_string(), "emoji:usr_owner:inv_emoji".to_string()]
        );
    }

    /// A world can write any number of these lines, and the next join used to
    /// wait for every answer.
    #[tokio::test]
    async fn a_flood_of_spawns_and_videos_does_not_hold_up_the_next_join() {
        let server = MockServer::start().await;
        mount_group_instance(&server).await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404).set_delay(std::time::Duration::from_millis(200)))
            .mount(&server)
            .await;
        let mut h = harness(true);
        sign_in(&h, &server).await;
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        let started = std::time::Instant::now();
        for number in 0..500 {
            let url = format!("https://api.vrchat.cloud/api/1/prints/prnt_{number}");
            h.listener.handle(entry(false, 101, LogEventKind::ApiRequest { index: 1, method: "GET".into(), url })).await;
            let video = LogEventKind::VideoLoad { display_name: format!("nobody{number}"), url: "https://x.test".into(), title: "t".into() };
            h.listener.handle(entry(false, 101, video)).await;
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "{:?}", started.elapsed());
        assert!(h.listener.warned_lookups, "and it is said that some were left out");
    }

    /// The Groups column is filled on the live join path.
    ///
    /// This regressed once and showed as an empty column on every row while
    /// the advisories beside it named the very same groups. The cause was
    /// ordering: `check_player` runs *before* `ui.player_join` creates the
    /// row, and the trait's `player_update` takes a borrowed closure it
    /// cannot queue, so the push was dropped for a row that did not exist
    /// yet. Delivering the set on the join outcome is what fixes it, so the
    /// assertion here is specifically that a row created by a live join
    /// already carries its memberships.
    #[tokio::test]
    async fn a_live_join_carries_the_full_watched_group_set_to_the_row() {
        const MEMBER: &str = "usr_22222222-2222-2222-2222-222222222222";
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/users/{MEMBER}/groups")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"groupId": "grp_bad", "name": "Crasher Crew", "memberVisibility": "visible"},
                {"groupId": "grp_mid", "name": "Loud Lot", "memberVisibility": "hidden"},
                {"groupId": "grp_unwatched", "name": "Some Public Group"},
            ])))
            .mount(&server)
            .await;

        let h_dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::open(h_dir.path()));
        settings.store.set_string("vrchat_group_id", GROUP_ID);
        let watched_groups = Arc::new(WatchedGroups::open(h_dir.path(), "watched_groups.json"));
        use celeste_core::watched_groups::WatchedGroupType;
        for (id, kind, message) in [
            ("grp_bad", WatchedGroupType::Malicious, "Kick on sight"),
            ("grp_mid", WatchedGroupType::Nuisance, "Watch them"),
        ] {
            let mut group = celeste_core::watched_groups::WatchedGroup::new(id);
            group.r#type = kind;
            group.message = Some(message.to_string());
            watched_groups.add_watched_group(group);
        }

        let ui = RecordingUi::default();
        let mut listener = CelesteEventListener::new(ListenerDeps {
            ui: Arc::new(ui.clone()),
            vrchat: Arc::new(tokio::sync::RwLock::new(None)),
            settings,
            data: Arc::new(CelesteData::open(h_dir.path())),
            staff_list: Arc::new(StaffList::open(h_dir.path(), "staff_list.json")),
            watched_users: Arc::new(WatchedEntities::open(
                h_dir.path(),
                "watched_users.json",
                celeste_core::watched_entities::is_valid_user_id,
            )),
            watched_avatars: Arc::new(WatchedEntities::open(
                h_dir.path(),
                "watched_avatars.json",
                celeste_core::watched_entities::is_valid_avatar_id,
            )),
            watched_groups,
            auto_ban_groups: Arc::new(AutoBanGroups::open(h_dir.path())),
            pronoun_lists: Arc::new(PronounLists::open(h_dir.path())),
            bot_markers: Arc::new(BotMarkers::open(h_dir.path())),
            tts: Arc::new(RecordingTts::default()),
            avatar_search: Arc::new(crate::NoAvatarSearch),
            emitter: Arc::new(crate::NoopAuditEmitter),
        });
        *listener.deps.vrchat.write().await = Some(Arc::new(VrChatClient::with_base_url(&server.uri()).unwrap()));

        listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        listener.handle(entry(false, 101, player_joined("Member", MEMBER))).await;

        let row = ui.player(MEMBER).expect("the join created a row");
        let labels: Vec<&str> = row.watched_memberships.iter().map(|m| m.label()).collect();
        assert_eq!(
            labels,
            vec!["Crasher Crew", "Loud Lot"],
            "both watched memberships reach the row; the unwatched group is not listed"
        );
        assert_eq!(row.watched_memberships[0].kind, "MALICIOUS");
        assert!(row.watched_memberships[1].hidden, "hidden membership keeps that fact");
        // The advisory and the column are fed from the same check, so the
        // column must never be empty while the advisory names a group.
        assert!(row.advisory.as_deref().unwrap_or_default().contains("Kick on sight"));
    }

    #[tokio::test]
    async fn a_live_auto_ban_match_bans_once_and_marks_the_row() {
        const MEMBER: &str = "usr_33333333-3333-3333-3333-333333333333";
        const MATCHED_GROUP: &str = "grp_99999999-9999-9999-9999-999999999999";
        const BOT: &str = "usr_44444444-4444-4444-4444-444444444444";
        let server = MockServer::start().await;
        mount_group_instance(&server).await;
        Mock::given(method("GET"))
            .and(path(format!("/users/{MEMBER}/groups")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "groupId": MATCHED_GROUP,
                "name": "Known Crashers",
                "memberVisibility": "visible"
            }])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/auth/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": BOT,
                "displayName": "Celeste Bot"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/groups/{GROUP_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": GROUP_ID,
                "name": "Test Group",
                "ownerId": BOT,
                "memberCount": 1,
                "roles": []
            })))
            .mount(&server)
            .await;
        // The exemption check asks whether the joining account holds a
        // moderating role here. No roles, so it does not.
        Mock::given(method("GET"))
            .and(path(format!("/groups/{GROUP_ID}/members/{MEMBER}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "groupId": GROUP_ID,
                "userId": MEMBER,
                "roleIds": []
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/groups/{GROUP_ID}/bans")))
            .and(body_json(serde_json::json!({"userId": MEMBER})))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "groupId": GROUP_ID,
                "userId": MEMBER
            })))
            .expect(1)
            .mount(&server)
            .await;

        let mut h = harness(true);
        h.listener.deps.auto_ban_groups.add(MATCHED_GROUP).unwrap();
        // The gate: Celeste bans nobody until it knows who the staff are.
        h.listener.deps.staff_list.add_id(BOT);
        *h.listener.deps.vrchat.write().await = Some(Arc::new(
            VrChatClient::with_base_url(&server.uri()).unwrap(),
        ));
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Target", MEMBER))).await;

        let row = h.ui.player(MEMBER).expect("the join created a row");
        assert_eq!(row.advisory.as_deref(), Some("AUTO-BAN GROUP: Known Crashers"));
        assert!(h.ui.calls().cli.iter().any(|line| {
            line.contains("Automatic group ban applied") && line.contains("Known Crashers")
        }));

        // A duplicate log line must not issue a second external action.
        h.listener.handle(entry(false, 102, player_joined("Target", MEMBER))).await;
        server.verify().await;
    }

    const BAD_GROUP: &str = "grp_99999999-9999-9999-9999-999999999999";

    /// Signed in as `usr_bot`, with automatic bans set up, `owner` owning the
    /// group, and everybody VRChat is asked about being in `groups` and
    /// having `member` as their membership here.
    async fn ready_to_ban(server: &MockServer, owner: &str, groups: serde_json::Value, member: serde_json::Value) -> Harness {
        let json = |value| ResponseTemplate::new(200).set_body_json(value);
        mount_group_instance(server).await;
        Mock::given(path_regex("^/users/[^/]+/groups$")).respond_with(json(groups)).mount(server).await;
        Mock::given(path("/auth/user")).respond_with(json(serde_json::json!({"id": "usr_bot"}))).mount(server).await;
        Mock::given(path(format!("/groups/{GROUP_ID}")))
            .respond_with(json(serde_json::json!({
                "id": GROUP_ID, "name": "G", "ownerId": owner, "memberCount": 1,
                "roles": [{"id": "grol_mod", "name": "Moderator", "permissions": ["group-bans-manage"]}]
            })))
            .mount(server)
            .await;
        Mock::given(path_regex("/members/")).respond_with(json(member)).mount(server).await;
        Mock::given(method("POST")).and(path_regex("/bans$")).respond_with(json(serde_json::json!({"userId": "usr"}))).mount(server).await;
        let mut h = harness(true);
        h.listener.deps.staff_list.add_id("usr_staff");
        h.listener.deps.auto_ban_groups.add(BAD_GROUP).unwrap();
        sign_in(&h, server).await;
        h.log(1, joined(GROUP_LOCATION)).await;
        h
    }

    async fn bans(server: &MockServer) -> usize {
        let requests = server.received_requests().await.unwrap();
        requests.iter().filter(|request| request.method.as_str() == "POST" && request.url.path().ends_with("/bans")).count()
    }

    /// An answer Celeste couldn't read was taken for "no roles", and a
    /// moderator in an auto-ban group was banned.
    #[tokio::test]
    async fn a_moderator_is_not_banned_because_their_roles_cannot_be_read() {
        let groups = serde_json::json!([{"groupId": BAD_GROUP, "name": "Raiders"}]);
        for (member, banned, reported) in [
            (serde_json::json!({"userId": "usr_a", "roleIds": ["grol_mod"]}), 0, 0),
            (serde_json::json!({"userId": "usr_a", "roleIds": []}), 1, 0),
            (serde_json::json!({"userId": "usr_a"}), 0, 1),
            (serde_json::json!({"userId": "usr_a", "roleIds": null}), 0, 1),
            (serde_json::json!({"userId": "usr_a", "roleIds": [{"id": "grol_mod"}]}), 0, 1),
            (serde_json::json!({"userId": "usr_a", "roleIds": ["grol_new"]}), 0, 1),
        ] {
            let server = MockServer::start().await;
            let mut h = ready_to_ban(&server, "usr_bot", groups.clone(), member.clone()).await;
            h.log(2, player_joined("A", "usr_a")).await;
            while h.listener.has_pending_checks() {
                h.listener.retry_pending_checks().await;
            }
            assert_eq!(bans(&server).await, banned, "{member}");
            let told = h.emitter.events().iter().filter(|event| *event == "failed:Automatic ban:usr_a").count();
            assert_eq!(told, reported, "{member}");
        }
    }

    /// Everybody used to look clean when VRChat's list of groups changed.
    #[tokio::test]
    async fn groups_that_cannot_be_read_are_asked_for_again() {
        for unreadable in [serde_json::json!({"groupId": {"id": BAD_GROUP}}), serde_json::json!(BAD_GROUP)] {
            let server = MockServer::start().await;
            let member = serde_json::json!({"userId": "usr_a", "roleIds": []});
            let mut h = ready_to_ban(&server, "usr_bot", serde_json::json!([unreadable, {"groupId": "grp_watched"}]), member).await;
            h.listener.deps.watched_groups.add_watched_group(celeste_core::watched_groups::WatchedGroup::new("grp_watched"));
            h.log(2, player_joined("A", "usr_a")).await;
            let row = h.ui.player("usr_a").unwrap();
            assert!(row.advisory.unwrap().contains("Groups not checked yet"));
            assert_eq!(row.watched_memberships.len(), 1, "the one that could be read still counts");
            let spoken = h.tts.spoken().len();
            assert!(h.listener.has_pending_checks());
            while h.listener.has_pending_checks() {
                h.listener.retry_pending_checks().await;
            }
            assert_eq!(h.tts.spoken().len(), spoken, "not called out again at every try");
            assert!(h.ui.calls().cli.iter().any(|line| line.contains("Could not read which groups A")));
        }
    }

    /// Unreadable ranks made everybody a Visitor, and a party of regulars a
    /// raid.
    #[tokio::test]
    async fn a_rank_that_cannot_be_read_is_unknown() {
        for (tags, rank) in [
            (serde_json::json!(["system_trust_veteran"]), TrustRank::Trusted),
            (serde_json::json!([]), TrustRank::Visitor),
            (serde_json::Value::Null, TrustRank::Unknown),
            (serde_json::json!([{"tag": "system_trust_veteran"}]), TrustRank::Unknown),
        ] {
            let server = MockServer::start().await;
            mount_group_instance(&server).await;
            for number in 0..12 {
                let id = raider(number).1;
                let profile = serde_json::json!({"id": id, "displayName": "Regular", "tags": tags, "date_joined": "2019-01-01"});
                Mock::given(path(format!("/users/{id}"))).respond_with(ResponseTemplate::new(200).set_body_json(profile)).mount(&server).await;
                mount_groups(&server, &id, &[]).await;
            }
            let mut h = harness(true);
            sign_in(&h, &server).await;
            h.log(100, joined(GROUP_LOCATION)).await;
            h.log(101, player_joined("Host", "usr_host")).await;
            for number in 0..12 {
                let (name, id) = raider(number);
                h.log(1000, player_joined(&name, &id)).await;
            }
            assert_eq!(h.ui.player(&raider(0).1).unwrap().trust_rank, rank);
            assert_eq!(h.listener.raid.is_active(), rank == TrustRank::Visitor);
            let told = h.ui.calls().cli.iter().filter(|line| line.contains("no rank or no account age")).count();
            assert_eq!(told, usize::from(rank == TrustRank::Unknown), "once, not for each of them");
        }
    }

    /// Without permission to ban, each raider at each join was a message.
    #[tokio::test]
    async fn failed_bans_are_told_once_for_each_person_and_together() {
        let server = MockServer::start().await;
        let groups = serde_json::json!([{"groupId": BAD_GROUP, "name": "Raiders"}]);
        let mut h = ready_to_ban(&server, "usr_owner", groups, serde_json::json!({"userId": "usr", "roleIds": []})).await;
        for round in 0..4 {
            for number in 0..5 {
                let (display_name, user_id) = raider(number);
                h.log(10 + round * 10, player_joined(&display_name, &user_id)).await;
                h.log(15 + round * 10, LogEventKind::PlayerLeft { display_name, user_id }).await;
            }
        }
        let told = |h: &Harness| h.emitter.events().into_iter().filter(|event| event.starts_with("failed:")).collect::<Vec<_>>();
        assert_eq!(told(&h), [format!("failed:Automatic ban:{}", raider(0).1)]);
        assert!(h.listener.has_something_waiting());
        h.listener.follow_failed_bans(std::time::Instant::now() + celeste_core::gather::TOGETHER).await;
        assert_eq!(told(&h)[1..], ["failed:Automatic ban of 4 people:"]);
        assert!(!h.listener.has_something_waiting());
    }

    /// Only new log lines were guarded. A crash in a check that was waiting
    /// ended the listener, and with it every alert and ban, without a word.
    #[tokio::test]
    async fn a_crash_in_a_waiting_check_does_not_end_the_listener() {
        let server = MockServer::start().await;
        mount_group_instance(&server).await;
        let mut h = harness(true);
        sign_in(&h, &server).await;
        h.listener.handle(entry(true, 1, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(true, 2, player_joined("Odd", "usr_odd"))).await;
        h.listener.handle(entry(true, 3, player_joined("Next", "usr_next"))).await;
        h.ui.calls().crashes_on = Some("usr_odd".to_string());
        let ui = h.ui.clone();
        let (log, events) = tokio::sync::mpsc::unbounded_channel();
        let worker = tokio::spawn(run(h.listener, events, closer().1));
        for _ in 0..500 {
            if ui.calls().cli.iter().any(|line| line.contains("stumble")) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(ui.calls().cli.iter().filter(|line| line.contains("stumble")).count(), 1);
        log.send(entry(false, 5, player_joined("Later", "usr_later"))).unwrap();
        drop(log);
        worker.await.unwrap();
        assert!(ui.player("usr_later").is_some());
    }

    #[tokio::test]
    async fn a_crash_loses_only_the_check_it_was_in() {
        let server = MockServer::start().await;
        mount_group_instance(&server).await;
        let mut h = harness(true);
        sign_in(&h, &server).await;
        h.listener.handle(entry(true, 1, joined(GROUP_LOCATION))).await;
        // Catching up is over only with the next live line, which would run
        // the checks: they are looked at before that.
        for (second, id) in [(2, "usr_odd"), (3, "usr_next")] {
            h.listener.handle(entry(true, second, player_joined(id, id))).await;
        }
        h.ui.calls().crashes_on = Some("usr_odd".to_string());
        assert!(celeste_core::jobs::survive(h.listener.run_deferred_checks()).await.is_none());
        let left: Vec<_> = h.listener.deferred_checks.iter().map(|check| check.user_id.clone()).collect();
        assert_eq!(left, ["usr_next"]);
    }

    #[tokio::test]
    async fn an_unconfigured_install_calls_out_a_match_but_bans_nobody() {
        const MEMBER: &str = "usr_66666666-6666-6666-6666-666666666666";
        const MATCHED_GROUP: &str = "grp_99999999-9999-9999-9999-999999999999";
        let server = MockServer::start().await;
        mount_group_instance(&server).await;
        Mock::given(method("GET"))
            .and(path(format!("/users/{MEMBER}/groups")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "groupId": MATCHED_GROUP,
                "name": "Known Crashers",
                "memberVisibility": "visible"
            }])))
            .mount(&server)
            .await;
        // No staff list, no STAFF group: nothing may be banned, so no ban
        // request may be sent and no account lookup is even needed.
        Mock::given(method("POST"))
            .and(path(format!("/groups/{GROUP_ID}/bans")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(0)
            .mount(&server)
            .await;

        let mut h = harness(true);
        h.listener.deps.auto_ban_groups.add(MATCHED_GROUP).unwrap();
        *h.listener.deps.vrchat.write().await = Some(Arc::new(
            VrChatClient::with_base_url(&server.uri()).unwrap(),
        ));
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Target", MEMBER))).await;

        let row = h.ui.player(MEMBER).expect("the join created a row");
        let advisory = row.advisory.as_deref().unwrap_or_default();
        assert!(advisory.contains("AUTO-BAN GROUP: Known Crashers"), "still called out: {advisory}");
        assert!(advisory.contains("not configured"), "and says why not: {advisory}");
        assert!(h.ui.calls().cli.iter().any(|line| {
            line.contains("Automatic ban is disabled") && line.contains("/staff-list add")
        }));
        server.verify().await;
    }

    #[tokio::test]
    async fn a_staff_member_in_an_auto_ban_group_is_called_out_but_never_banned() {
        const MOD: &str = "usr_55555555-5555-5555-5555-555555555555";
        const MATCHED_GROUP: &str = "grp_99999999-9999-9999-9999-999999999999";
        const BOT: &str = "usr_44444444-4444-4444-4444-444444444444";
        let server = MockServer::start().await;
        mount_group_instance(&server).await;
        Mock::given(method("GET"))
            .and(path(format!("/users/{MOD}/groups")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "groupId": MATCHED_GROUP,
                "name": "Known Crashers",
                "memberVisibility": "visible"
            }])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/auth/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": BOT,
                "displayName": "Celeste Bot"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/groups/{GROUP_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": GROUP_ID,
                "name": "Test Group",
                "ownerId": BOT,
                "memberCount": 1,
                "roles": []
            })))
            .mount(&server)
            .await;
        // The whole point: no ban request is ever sent for a moderator.
        Mock::given(method("POST"))
            .and(path(format!("/groups/{GROUP_ID}/bans")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(0)
            .mount(&server)
            .await;

        let mut h = harness(true);
        h.listener.deps.auto_ban_groups.add(MATCHED_GROUP).unwrap();
        h.listener.deps.staff_list.add_id(MOD);
        *h.listener.deps.vrchat.write().await = Some(Arc::new(
            VrChatClient::with_base_url(&server.uri()).unwrap(),
        ));
        h.listener.handle(entry(false, 100, joined(GROUP_LOCATION))).await;
        h.listener.handle(entry(false, 101, player_joined("Mod", MOD))).await;

        let row = h.ui.player(MOD).expect("the join created a row");
        let advisory = row.advisory.as_deref().unwrap_or_default();
        assert!(advisory.contains("AUTO-BAN GROUP: Known Crashers"), "still called out: {advisory}");
        assert!(advisory.contains("NOT BANNED, on the staff list"), "and marked exempt: {advisory}");
        assert!(h.ui.calls().cli.iter().any(|line| {
            line.contains("Automatic ban skipped") && line.contains("on the staff list")
        }));
        server.verify().await;
    }

    #[test]
    fn advisory_helpers_match_java() {
        assert_eq!(end_dot(" hello "), "hello.");
        assert_eq!(end_dot("done!"), "done!");
        assert_eq!(end_dot("   "), "");

        let mut advisories = Vec::new();
        add_advisory(&mut advisories, Some(" first "));
        add_advisory(&mut advisories, Some("   "));
        add_advisory(&mut advisories, None);
        add_advisory(&mut advisories, Some("first"));
        add_advisory(&mut advisories, Some("second"));
        // Duplicates collapse in the formatter, matching `distinct()`.
        assert_eq!(format_advisories(&advisories).as_deref(), Some("first / second"));
        assert_eq!(format_advisories(&[]), None);
    }

    #[test]
    fn api_spawn_paths_are_parsed_strictly() {
        assert_eq!(api_print_id("prints/prnt_123?foo=bar"), Some("prnt_123"));
        assert_eq!(api_print_id("prints/file_123"), None);
        assert_eq!(api_print_id("prints/prnt_123/extra"), None);

        assert_eq!(
            api_inventory_item("user/usr_123/inventory/inv_456?foo=bar"),
            Some(("usr_123", "inv_456"))
        );
        assert_eq!(api_inventory_item("users/usr_123/inventory/inv_456"), None);
        assert_eq!(api_inventory_item("user/usr_123/inventory/file_456"), None);
    }

    #[test]
    fn account_age_period_matches_javas_period_between() {
        use chrono::NaiveDate;
        let from = NaiveDate::from_ymd_opt(2020, 1, 31).unwrap();
        let to = NaiveDate::from_ymd_opt(2026, 3, 1).unwrap();
        // Java's Period.between(2020-01-31, 2026-03-01) is 6y 1m 1d.
        assert_eq!(period_between(from, to), (6, 1, 1));
        assert_eq!(
            period_between(NaiveDate::from_ymd_opt(2026, 9, 1).unwrap(), NaiveDate::from_ymd_opt(2026, 9, 27).unwrap()),
            (0, 0, 26)
        );
        // Month-end clamping: 2020-01-31 + 73 months lands on 2026-02-28.
        assert_eq!(
            period_between(NaiveDate::from_ymd_opt(2024, 1, 31).unwrap(), NaiveDate::from_ymd_opt(2024, 3, 1).unwrap()),
            (0, 1, 1)
        );
        // A future join date can't produce a negative age.
        assert_eq!(
            period_between(NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(), NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()),
            (0, 0, 0)
        );
    }
}

#[cfg(test)]
mod watched_group_advisory_tests {
    use super::{watched_group_advisory, WatchedGroupHit};
    use celeste_core::watched_groups::WatchedGroup;

    fn hit(message: Option<&str>, current: Option<&str>, renamed_from: Option<&str>, hidden: bool) -> WatchedGroupHit {
        let mut group = WatchedGroup::new("grp_1");
        group.message = message.map(str::to_string);
        WatchedGroupHit {
            group,
            current_name: current.map(str::to_string),
            renamed_from: renamed_from.map(str::to_string),
            hidden,
        }
    }

    /// The real case: the entry says "Black Squad is a Crasher Group", the
    /// group now calls itself masmavia, and a moderator who checks the
    /// profile sees no Black Squad and doubts a correct flag.
    #[test]
    fn a_rename_is_stated_with_both_names() {
        let advisory =
            watched_group_advisory(&hit(Some("Kick On Site. Black Squad is a Crasher Group"), Some("masmavia"), Some("Black Squad"), false))
                .unwrap();
        assert!(advisory.contains("Kick On Site. Black Squad is a Crasher Group"));
        assert!(advisory.contains("now \"masmavia\""));
        assert!(advisory.contains("was \"Black Squad\""));
    }

    #[test]
    fn a_hidden_membership_says_so() {
        let advisory = watched_group_advisory(&hit(Some("Kick On Site"), Some("Some Group"), None, true)).unwrap();
        assert!(advisory.contains("membership hidden on their profile"));
    }

    /// Repeating a name the moderator's own message already contains is
    /// noise on every single flag.
    #[test]
    fn does_not_echo_a_name_the_message_already_carries() {
        let advisory = watched_group_advisory(&hit(Some("Kick On Site. Black Squad is a Crasher Group"), Some("Black Squad"), None, false)).unwrap();
        assert_eq!(advisory, "Kick On Site. Black Squad is a Crasher Group");
    }

    #[test]
    fn an_entry_with_no_message_still_advises_when_there_is_something_to_say() {
        assert_eq!(watched_group_advisory(&hit(None, None, None, false)), None);
        let advisory = watched_group_advisory(&hit(None, Some("masmavia"), Some("Black Squad"), false)).unwrap();
        assert!(advisory.starts_with("now \"masmavia\""));
    }

    #[test]
    fn both_facts_appear_together() {
        let advisory = watched_group_advisory(&hit(Some("Kick On Site"), Some("masmavia"), Some("Black Squad"), true)).unwrap();
        assert!(advisory.contains("now \"masmavia\""));
        assert!(advisory.contains("membership hidden"));
    }
}
