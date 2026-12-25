//! Port target: `ScarletUI.java` (5,716 lines — the full Swing main window)
//! and `ScarletDiscordUI.java` (2,345 lines — Discord bot config panel).
//!
//! This covers the *shape* real-to-real: the toolbar row, the Instance/
//! Settings/CLI tab structure, the live player table with the same columns
//! as `propstable` in the Java source, and the status bar text format — all
//! driven by real state ([`crate::state::UiState`] for players/status,
//! [`celeste_core::settings`] for the Settings tab), not fixtures. What
//! The user-facing CLI commands, Create Instance, Import Groups, and Sync
//! Discord are wired to their
//! real stores/services. The table's
//! Ban/Unban/Invite actions call the shared VRChat client. TTS pause/resume, skip, and the
//! CLI `tts <text>` command are backed by the real platform TTS service.
//!
//! Toolkit: `egui`/`eframe` (see prior module docs in git history for the
//! rationale) with `egui_extras::TableBuilder` for the grid.
//!
//! **Not visually verified by me** — confirmed working by the repo owner
//! on their own machine (this container has no display server). If
//! something here looks wrong against a fresh run, that's expected until
//! iterated on further, not a regression from a "known good" state.

use std::path::PathBuf;
use std::sync::Arc;

use celeste_core::settings::file_valued::SettingDescriptor;
use celeste_core::settings::file_valued::{SettingCategory, SettingKind};
use celeste_core::settings::registry::Rectangle;
use celeste_core::settings::Settings;

use crate::state::UiState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Instance,
    Clients,
    Settings,
    Cli,
}

/// A named run of tutorial steps.
///
/// The tour is split so a first-time operator can finish something
/// coherent without sitting through operator-only material. Essential
/// chapters run end to end; advanced ones are offered afterwards and can
/// also be launched individually from Help.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TutorialChapter {
    Basics,
    InstanceAndRoster,
    VoiceAndSettings,
    HelpAndTroubleshooting,
    DiscordModeration,
    VrChatIntegrations,
    ManagedClients,
    DataAndRecovery,
}

/// What a chapter needs configured before it describes anything real.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TutorialNeeds {
    Nothing,
    Discord,
    VrChat,
}

impl TutorialChapter {
    /// Running order. Essential chapters come first so the tour has a
    /// natural end for someone who does not want the advanced material.
    const ORDER: [TutorialChapter; 8] = [
        TutorialChapter::Basics,
        TutorialChapter::InstanceAndRoster,
        TutorialChapter::VoiceAndSettings,
        TutorialChapter::HelpAndTroubleshooting,
        TutorialChapter::DiscordModeration,
        TutorialChapter::VrChatIntegrations,
        TutorialChapter::ManagedClients,
        TutorialChapter::DataAndRecovery,
    ];

    fn title(self) -> &'static str {
        match self {
            TutorialChapter::Basics => "Basics",
            TutorialChapter::InstanceAndRoster => "Your instance and roster",
            TutorialChapter::VoiceAndSettings => "Voice and settings",
            TutorialChapter::HelpAndTroubleshooting => "Help and troubleshooting",
            TutorialChapter::DiscordModeration => "Discord and moderation",
            TutorialChapter::VrChatIntegrations => "VRChat integrations",
            TutorialChapter::ManagedClients => "Managed VRChat clients",
            TutorialChapter::DataAndRecovery => "Data, CLI, and recovery",
        }
    }

    fn essential(self) -> bool {
        matches!(
            self,
            TutorialChapter::Basics
                | TutorialChapter::InstanceAndRoster
                | TutorialChapter::VoiceAndSettings
                | TutorialChapter::HelpAndTroubleshooting
        )
    }

    fn needs(self) -> TutorialNeeds {
        match self {
            TutorialChapter::DiscordModeration => TutorialNeeds::Discord,
            TutorialChapter::VrChatIntegrations => TutorialNeeds::VrChat,
            TutorialChapter::ManagedClients => TutorialNeeds::VrChat,
            _ => TutorialNeeds::Nothing,
        }
    }

    /// Steps belonging to this chapter, as indices into [`TUTORIAL_STEPS`].
    fn steps(self) -> Vec<usize> {
        TUTORIAL_STEPS
            .iter()
            .enumerate()
            .filter(|(_, step)| step.chapter == self)
            .map(|(index, _)| index)
            .collect()
    }
}

/// Something the tour can draw rather than point at.
///
/// Most steps highlight a part of Celeste's own window. The Discord
/// chapter has nothing local to highlight - the thing it describes
/// happens in a channel - so rather than tell someone that Discord
/// exists and leave them to imagine it, the tour renders a sample of
/// what Celeste posts.
///
/// This draws Celeste's content in Celeste's own styling. It is not a
/// mock of Discord: imitating someone else's application would mislead
/// people about what they are looking at, and the useful question is
/// "what will my staff channel say", not "what does Discord look like".
#[derive(Clone, Copy, PartialEq, Eq)]
enum TutorialPreview {
    None,
    /// An instance-join post, with the moderation buttons Celeste
    /// attaches to every user-targeted event.
    DiscordPost,
    /// What the slash commands are for, grouped by the job rather than
    /// listed alphabetically.
    DiscordCommands,
}

/// The slash commands worth knowing before deciding whether to set
/// Discord up, grouped by what a moderator is trying to do.
///
/// Curated rather than generated: thirty command descriptions in
/// alphabetical order answer "what exists", and the useful question is
/// "what can I do from Discord without being at my desk". A test checks
/// every name here is really registered, so the grouping can be
/// readable without drifting out of date.
const TOUR_COMMAND_GROUPS: [(&str, &str, &[&str]); 5] = [
    (
        "Act on someone",
        "Ban or unban in the group, one person or several, and look up what Celeste knows about them.",
        &[
            "vrchat-user-ban",
            "vrchat-user-unban",
            "vrchat-user-ban-multi",
            "vrchat-user-info",
            "vrchat-search",
        ],
    ),
    (
        "Keep a record",
        "Tag an event with what it actually was, then pull the history back out when you need it.",
        &["tag", "moderation-tags", "moderation-log", "export-log", "query-target-history"],
    ),
    (
        "Watch for trouble",
        "Maintain the lists that drive the advisories on your player table.",
        &["watched-user", "watched-group", "watched-avatar", "outstanding-moderation"],
    ),
    (
        "Manage the group",
        "Bans, invites, join requests, audit events, and instances, without opening VRChat.",
        &["vrchat-group"],
    ),
    (
        "Run Celeste itself",
        "Who may use it, which accounts are linked, where events are posted, and settings.",
        &[
            "celeste-discord-permissions",
            "link-vrchat-account",
            "staff-list",
            "set-audit-channel",
            "settings",
        ],
    ),
];

#[derive(Clone, Copy)]
struct TutorialStep {
    chapter: TutorialChapter,
    /// A sample of real output to draw inside the tour window, for a
    /// chapter whose subject cannot be spotlighted because it happens
    /// somewhere else entirely.
    preview: TutorialPreview,
    tab: Tab,
    target: TutorialTarget,
    settings_category: Option<SettingCategory>,
    demo_data: bool,
    title: &'static str,
    body: &'static str,
    try_it: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TutorialTarget {
    Header,
    TabBar,
    MainContent,
    InstanceCard,
    PlayerTable,
    ToolbarControls,
    SettingsSidebar,
    SettingsContent,
    StatusBar,
    Help,
}

#[derive(Default)]
struct TutorialLayout {
    header: Option<egui::Rect>,
    tab_bar: Option<egui::Rect>,
    toolbar_controls: Option<egui::Rect>,
    main_content: Option<egui::Rect>,
    instance_card: Option<egui::Rect>,
    player_table: Option<egui::Rect>,
    settings_sidebar: Option<egui::Rect>,
    settings_content: Option<egui::Rect>,
    status_bar: Option<egui::Rect>,
    help: Option<egui::Rect>,
}

struct TutorialDemo {
    state: UiState,
    directory: PathBuf,
    roster_mode: Option<TutorialRosterMode>,
    roster_scene: Option<usize>,
    roster_started: std::time::Instant,
    roster_event: usize,
    ambient_last_event: std::time::Instant,
    ambient_next_id: usize,
    ambient_present: Vec<String>,
    ambient_should_leave: bool,
    pending_scroll_target: Option<String>,
    /// Who left the quiet example and is on their way back.
    away: Option<usize>,
    raid: Option<TutorialRaid>,
}

/// The raid example while it plays.
struct TutorialRaid {
    began: std::time::Instant,
    joined: chrono::NaiveDateTime,
    shown: usize,
    /// When moderators started removing the raiders.
    removing: Option<std::time::Instant>,
    removed: usize,
}

impl TutorialRaid {
    /// With the ordinary visitors, about as many as an instance holds.
    const SIZE: usize = 60;
    /// How many of them keep leaving and coming back together.
    const WAVE: usize = 40;

    /// How many raiders are on the list after `elapsed`. All of them join
    /// within half a second, but VRChat limits how fast Celeste can check
    /// them. In a real raid, 124 people took about twenty seconds.
    fn checked(elapsed: std::time::Duration) -> usize {
        ((10.0 + 6.0 * elapsed.as_secs_f32()) as usize).min(Self::SIZE)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TutorialRosterMode {
    Lightweight,
    Busy,
    Raid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TutorialRosterCue {
    Speech(String),
    NuisanceAlert(String),
    MixedCharacterAlert(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TutorialScenarioPhase {
    WaitingForIntroduction,
    PlayingExample,
    WaitingForWrapUp,
    Complete,
}

impl TutorialRosterMode {
    fn title(self) -> &'static str {
        match self {
            Self::Lightweight => "Lightweight community instance",
            Self::Busy => "Busy instance with escalating risk",
            Self::Raid => "Sudden raid",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Lightweight => {
                "About fifteen people are present. A community moderator, a watched regular, an ordinary watched-group member, a new account and a mixed-character name arrive. Someone changes avatar, someone comes back, and one person's groups take a second try to check."
            }
            Self::Busy => {
                "Roughly 40 people are present. Arrivals include a Nuisance trust rank, a critical watched group, an account with several advisories at once, a name imitating staff, hidden characters, a risky new account and one advertising a bot service. Someone changes into a watched avatar, one account leaves within a second, and another keeps joining and leaving."
            }
            Self::Raid => {
                "An ordinary evening with about twenty people, until sixty throwaway accounts join within half a second and fill the instance. Most then leave and come back in waves, and moderators remove the rest."
            }
        }
    }
}

impl TutorialDemo {
    /// The tour's synthetic mixed-letter name. The second `a` is Cyrillic
    /// U+0430.
    const MIXED_NAME: &'static str = "Exаmple Regular";

    /// The bot service named in the tour's harvester row's bio.
    const BOT_MARKER: &'static str = celeste_core::bot_markers::DEFAULT_MARKERS[0];

    const STAFF_NAME: &'static str = "Example Community Moderator";
    /// Imitates [`Self::STAFF_NAME`]: the `l` is a capital `i`.
    const LOOKALIKE_NAME: &'static str = "ExampIe Community Moderator";
    /// Has a zero-width space in it.
    const HIDDEN_NAME: &'static str = "Example\u{200B} Quiet Account";

    const HOPPER: (&'static str, &'static str) = ("usr_tutorial_hopper", "Example In-and-Out Account");
    const BRIEF: (&'static str, &'static str) = ("usr_tutorial_brief", "Example Drive-By Account");
    const UNREAD: (&'static str, &'static str) = ("usr_tutorial_unread", "Example Latecomer");

    fn create() -> Option<Self> {
        use celeste_core::trust_rank::TrustRank;
        use celeste_core::ui::{AvatarBundleInfo, InstanceState, PlayerJoin};
        use celeste_core::watched_membership::WatchedMembership;

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "celeste-guided-tour-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&directory).ok()?;

        let fixture = serde_json::json!({
            "tutorialOnly": true,
            "instance": {
                "world": "Celeste Tutorial World",
                "location": "wrld_tutorial:42420~group(grp_tutorial)~region(us)"
            },
            "players": [
                {"id":"usr_tutorial_normal","name":"Example Visitor","kind":"ordinary"},
                {"id":"usr_tutorial_watched","name":"Example Watched User","kind":"watched"},
                {"id":"usr_tutorial_flagged","name":"Example Flagged Profile","kind":"flagged"},
                {"id":"usr_tutorial_left","name":"Example Departed Player","kind":"departed"}
            ]
        });
        let watched_users = serde_json::json!({
            "usr_tutorial_watched": {
                "message": "Tutorial: watched user and group match",
                "priority": 100
            }
        });
        let watched_groups = serde_json::json!({
            "grp_tutorial_moderators": {
                "type": "COMMUNITY",
                "message": "Tutorial community moderator — not a real moderation record"
            },
            "grp_tutorial_watched": {
                "type": "OTHER",
                "message": "Tutorial general watchlist — not a real moderation record"
            },
            "grp_tutorial_critical": {
                "type": "MALICIOUS",
                "message": "Tutorial critical watchlist — not a real moderation record"
            }
        });
        for (name, value) in [
            ("tutorial_instance.json", fixture),
            ("watched_users.json", watched_users),
            ("watched_groups.json", watched_groups),
        ] {
            let bytes = serde_json::to_vec_pretty(&value).ok()?;
            if std::fs::write(directory.join(name), bytes).is_err() {
                let _ = std::fs::remove_dir_all(&directory);
                return None;
            }
        }

        let state = UiState::new();
        let now = chrono::Local::now().naive_local();
        state.set_instance(Some(InstanceState {
            location: "wrld_tutorial:42420~group(grp_tutorial)~region(us)".to_string(),
            world_name: Some("Celeste Tutorial World — DEMO DATA".to_string()),
            joined: now - chrono::Duration::minutes(18),
            is_group_instance: true,
        }));
        state.refresh_vrchat_api_status("VRChat: tutorial data (not signed in)");

        let mut ordinary = PlayerJoin::new(
            "usr_tutorial_normal",
            "Example Visitor",
            now - chrono::Duration::minutes(12),
        );
        ordinary.pronouns = Some("they/them".to_string());
        ordinary.account_age = Some((1, 4, 8));
        ordinary.trust_rank = TrustRank::User;
        ordinary.age_verification_status = Some("18+".to_string());
        ordinary.avatar_name = Some("Tutorial Avatar".to_string());
        ordinary.avatar_info = Some(AvatarBundleInfo {
            performance_rating: Some("Good".to_string()),
            file_id: Some("file_tutorial_bundle".to_string()),
            file_name: Some("tutorial-avatar.vrca".to_string()),
            owner_id: Some("usr_tutorial_creator".to_string()),
            avatar_id: Some("avtr_tutorial".to_string()),
        });
        state.player_join(false, ordinary);

        let mut watched = PlayerJoin::new(
            "usr_tutorial_watched",
            "Example Watched User",
            now - chrono::Duration::minutes(9),
        );
        watched.pronouns = Some("she/her".to_string());
        watched.account_age = Some((0, 1, 12));
        watched.trust_rank = TrustRank::Known;
        watched.advisory = Some("DEMO: watched user; member of a watched group".to_string());
        watched.text_color = Some((255, 176, 76));
        watched.priority = 100;
        watched.watched_memberships = vec![WatchedMembership {
            group_id: "grp_tutorial_warning".to_string(),
            kind: "NUISANCE".to_string(),
            current_name: Some("Tutorial Watched Group".to_string()),
            message: Some("Demo only — inspect this membership during the tour".to_string()),
            hidden: false,
            critical: true,
            silent: false,
        }];
        state.player_join(false, watched);

        let mut flagged = PlayerJoin::new(
            "usr_tutorial_flagged",
            "Example Flagged Profile",
            now - chrono::Duration::minutes(7),
        );
        flagged.pronouns = Some("example.invalid/link".to_string());
        flagged.pronouns_flagged = true;
        flagged.account_age = Some((0, 0, 2));
        flagged.trust_rank = TrustRank::Visitor;
        flagged.advisory = Some("DEMO: new account and flagged profile text".to_string());
        flagged.text_color = Some((255, 208, 96));
        flagged.priority = 60;
        flagged.avatar_name = Some("Very Poor Tutorial Avatar".to_string());
        flagged.avatar_info = Some(AvatarBundleInfo {
            performance_rating: Some("VeryPoor".to_string()),
            ..Default::default()
        });
        state.player_join(false, flagged);

        let departed = PlayerJoin::new(
            "usr_tutorial_left",
            "Example Departed Player",
            now - chrono::Duration::minutes(15),
        );
        state.player_join(false, departed);
        state.player_leave(
            false,
            "usr_tutorial_left",
            "Example Departed Player",
            now - chrono::Duration::minutes(3),
        );
        state.fire_sort();

        Some(Self {
            state,
            directory,
            roster_mode: None,
            roster_scene: None,
            roster_started: std::time::Instant::now(),
            roster_event: 0,
            ambient_last_event: std::time::Instant::now(),
            ambient_next_id: 1,
            ambient_present: Vec::new(),
            ambient_should_leave: false,
            pending_scroll_target: None,
            away: None,
            raid: None,
        })
    }

    fn set_roster_mode(&mut self, mode: TutorialRosterMode) {
        if self.roster_mode == Some(mode) {
            return;
        }
        self.roster_mode = Some(mode);
        self.roster_started = std::time::Instant::now();
        self.roster_event = 0;
        self.ambient_last_event = std::time::Instant::now();
        self.ambient_next_id = 1;
        self.ambient_present.clear();
        self.ambient_should_leave = false;
        self.pending_scroll_target = None;
        self.away = None;
        self.raid = None;
        self.state.clear_instance();

        let now = chrono::Local::now().naive_local();
        self.state
            .set_instance(Some(celeste_core::ui::InstanceState {
                location: match mode {
                    TutorialRosterMode::Lightweight => {
                        "wrld_tutorial:42420~group(grp_tutorial)~region(us)"
                    }
                    TutorialRosterMode::Busy => {
                        "wrld_tutorial:42421~group(grp_tutorial)~region(us)"
                    }
                    TutorialRosterMode::Raid => {
                        "wrld_tutorial:42422~group(grp_tutorial)~region(us)"
                    }
                }
                .to_string(),
                world_name: Some(format!("{} — DEMO DATA", mode.title())),
                joined: now - chrono::Duration::minutes(18),
                is_group_instance: true,
            }));

        // Only the host exists when the scene opens. Generic visitors fill
        // the room one at a time while narration continues, instead of a
        // whole synthetic roster appearing in a single frame.
        let host_id = "usr_tutorial_ambient_host";
        self.join_ordinary(
            host_id,
            "Example Instance Host",
            12,
            celeste_core::trust_rank::TrustRank::Known,
        );
        self.ambient_present.push(host_id.to_string());
        self.pending_scroll_target = Some(host_id.to_string());
    }

    fn ambient_target(mode: TutorialRosterMode) -> usize {
        match mode {
            TutorialRosterMode::Lightweight => 9,
            TutorialRosterMode::Busy => 35,
            TutorialRosterMode::Raid => 18,
        }
    }

    /// Keep the fake instance moving independently of narrated warnings.
    /// These are deliberately ordinary users: they change the roster but do
    /// not enqueue speech or sounds, just like uneventful real joins/leaves.
    /// Nor do they scroll the list, which would hide the advisories on top.
    fn tick_ambient_activity(&mut self, mode: TutorialRosterMode, scene: usize) {
        if self.roster_scene != Some(scene) {
            self.roster_scene = Some(scene);
            self.roster_mode = None;
        }
        self.set_roster_mode(mode);
        self.tick_raid();

        let target = Self::ambient_target(mode);
        let filling = self.ambient_present.len() < target;
        let interval = if filling {
            match mode {
                TutorialRosterMode::Lightweight => 1.35,
                TutorialRosterMode::Busy | TutorialRosterMode::Raid => 0.72,
            }
        } else {
            3.25
        };
        if self.ambient_last_event.elapsed().as_secs_f32() < interval {
            return;
        }
        self.ambient_last_event = std::time::Instant::now();

        if !filling && self.ambient_should_leave {
            self.depart_one_ambient();
            self.ambient_should_leave = false;
            return;
        }

        self.join_next_ambient();
        if self.ambient_present.len() >= target {
            self.ambient_should_leave = true;
        }
    }

    fn join_next_ambient(&mut self) {
        let number = self.ambient_next_id;
        self.ambient_next_id += 1;
        self.join_ambient(number);
    }

    fn join_ambient(&mut self, number: usize) {
        let id = format!("usr_tutorial_ambient_{number}");
        self.join_ordinary(
            &id,
            &format!("Example Visitor {number}"),
            0,
            celeste_core::trust_rank::TrustRank::User,
        );
        self.ambient_present.push(id);
    }

    /// The raiders so far checked, and later removed.
    fn tick_raid(&mut self) {
        let Some(raid) = &self.raid else { return };
        let (due, removing) = (TutorialRaid::checked(raid.began.elapsed()), raid.removing);
        self.show_raiders(due);
        let (Some(since), Some(raid)) = (removing, &mut self.raid) else { return };
        let due = ((since.elapsed().as_secs_f32() * 4.0) as usize).min(TutorialRaid::SIZE - TutorialRaid::WAVE);
        let removed = std::mem::replace(&mut raid.removed, due);
        for number in TutorialRaid::WAVE + removed + 1..=TutorialRaid::WAVE + due {
            self.state.player_update(false, &Self::raider(number).0, |player| player.kicked = true);
            self.raider_leaves(number);
        }
    }

    fn show_raiders(&mut self, due: usize) {
        let Some(raid) = &mut self.raid else { return };
        let (shown, joined) = (raid.shown, raid.joined);
        raid.shown = shown.max(due);
        for number in shown + 1..=due {
            self.raider_joins(number, joined);
        }
    }

    /// The ones that cycle, all in the same moment. Celeste already knows
    /// them by now, so none of them has to wait for a check.
    fn wave_joins(&self) {
        let now = chrono::Local::now().naive_local();
        (1..=TutorialRaid::WAVE).for_each(|number| self.raider_joins(number, now));
    }

    fn wave_leaves(&self) {
        (1..=TutorialRaid::WAVE).for_each(|number| self.raider_leaves(number));
    }

    fn raider(number: usize) -> (String, String) {
        (format!("usr_tutorial_raider_{number}"), format!("example.bot{number}"))
    }

    fn raider_leaves(&self, number: usize) {
        let (id, name) = Self::raider(number);
        self.leave(&id, &name);
    }

    /// Throwaway accounts: days old, in no groups, in avatars anyone can
    /// pick, and with names of one shape.
    fn raider_joins(&self, number: usize, began: chrono::NaiveDateTime) {
        use celeste_core::trust_rank::TrustRank;
        let (id, name) = Self::raider(number);
        let avatar = [("Robot", "Good"), ("Traffic Cone", "Excellent"), ("Paper Bag", "Excellent")][number % 3];
        let days = (number % 3) as i32 + 1;
        let mut player = Self::example(&id, &name, (0, 0, days), TrustRank::Visitor, avatar);
        player.joined = began + chrono::Duration::milliseconds(8 * number as i64);
        player.raider = true;
        let new = format!("DEMO: New account: {days} day{}", if days == 1 { "" } else { "s" });
        match number % 10 {
            // Not brand new, so nothing flags them.
            9 => {
                player.account_age = Some((0, 8, number as i32 % 28));
                player.raider = false;
            }
            1 | 6 => {
                player.trust_rank = TrustRank::Nuisance;
                player.advisory = Some(format!("{new} / \u{26a0} Nuisance rank"));
                player.text_color = TrustRank::Nuisance.color_rgb();
                player.priority = 1000;
            }
            _ => player.advisory = Some(new),
        }
        self.join(player);
    }

    fn leave(&self, id: &str, name: &str) {
        self.state.player_leave(false, id, name, chrono::Local::now().naive_local());
        self.state.fire_sort();
    }

    /// Someone arriving now with nothing said about them yet.
    fn example(
        id: &str,
        name: &str,
        age: (i32, i32, i32),
        rank: celeste_core::trust_rank::TrustRank,
        (avatar, performance): (&str, &str),
    ) -> celeste_core::ui::PlayerJoin {
        let mut player = celeste_core::ui::PlayerJoin::new(id, name, chrono::Local::now().naive_local());
        player.account_age = Some(age);
        player.trust_rank = rank;
        player.avatar_name = Some(avatar.to_string());
        player.avatar_info = Some(celeste_core::ui::AvatarBundleInfo {
            performance_rating: Some(performance.to_string()),
            ..Default::default()
        });
        player
    }

    /// Returns the visitor's number.
    fn depart_one_ambient(&mut self) -> Option<usize> {
        let index = self
            .ambient_present
            .iter()
            .position(|id| id != "usr_tutorial_ambient_host")?;
        let id = self.ambient_present.remove(index);
        let number = id
            .rsplit('_')
            .next()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or_default();
        self.leave(&id, &format!("Example Visitor {number}"));
        Some(number)
    }

    /// The newest visitor changes avatar. Returns who.
    fn switch_avatar(&mut self, avatar: &'static str, performance: &'static str) -> Option<(String, String)> {
        let id = self.ambient_present.last()?.clone();
        let name = self.state.ordered_players().into_iter().find(|player| player.id == id)?.name;
        self.state.player_update(false, &id, move |player| {
            player.avatar_name = Some(avatar.to_string());
            player.avatar_info = Some(celeste_core::ui::AvatarBundleInfo {
                performance_rating: Some(performance.to_string()),
                ..Default::default()
            });
        });
        Some((id, name))
    }

    /// An advisory with no colour of its own, as most have.
    fn join_flagged(&mut self, mut player: celeste_core::ui::PlayerJoin, advisory: &str, priority: i32) {
        player.advisory = Some(format!("DEMO: {advisory}"));
        player.priority = priority;
        self.pending_scroll_target = Some(player.id.clone());
        self.join(player);
    }

    /// Sorted after every change, as the listener does for a real instance.
    fn join(&self, player: celeste_core::ui::PlayerJoin) {
        self.state.player_join(false, player);
        self.state.fire_sort();
    }

    fn join_ordinary(
        &self,
        id: &str,
        name: &str,
        minutes_ago: i64,
        rank: celeste_core::trust_rank::TrustRank,
    ) {
        let mut player = celeste_core::ui::PlayerJoin::new(
            id,
            name,
            chrono::Local::now().naive_local() - chrono::Duration::minutes(minutes_ago),
        );
        let seed = id.bytes().fold(0_usize, |value, byte| {
            value.wrapping_mul(31).wrapping_add(byte as usize)
        });
        let pronouns = [
            Some("he/him"),
            Some("she/her"),
            Some("they/them"),
            Some("he/they"),
            Some("she/they"),
            Some("any/all"),
            None,
        ];
        let ages = [
            (0, 2, 11),
            (0, 8, 4),
            (1, 1, 19),
            (2, 7, 3),
            (4, 0, 22),
            (6, 5, 14),
            (9, 2, 1),
        ];
        let avatars = [
            ("Neon Fox", "Good"),
            ("Cozy Robot", "Excellent"),
            ("Moonlit Cat", "Medium"),
            ("Retro Dragon", "Poor"),
            ("Tiny Astronaut", "Good"),
            ("Garden Moth", "Medium"),
            ("Fallback Tutorial Avatar", "VeryPoor"),
        ];
        let ranks = [
            celeste_core::trust_rank::TrustRank::Visitor,
            celeste_core::trust_rank::TrustRank::NewUser,
            celeste_core::trust_rank::TrustRank::User,
            celeste_core::trust_rank::TrustRank::Known,
            celeste_core::trust_rank::TrustRank::Trusted,
        ];
        player.pronouns = pronouns[seed % pronouns.len()].map(str::to_string);
        player.account_age = Some(ages[seed % ages.len()]);
        player.trust_rank = if id.ends_with("host") {
            rank
        } else {
            ranks[seed % ranks.len()]
        };
        player.age_verification_status = match seed % 4 {
            0 | 1 => Some("18+".to_string()),
            2 => Some("hidden".to_string()),
            _ => None,
        };
        let (avatar, performance) = avatars[seed % avatars.len()];
        player.avatar_name = Some(avatar.to_string());
        player.avatar_info = Some(celeste_core::ui::AvatarBundleInfo {
            performance_rating: Some(performance.to_string()),
            ..Default::default()
        });
        self.join(player);
    }

    fn join_nuisance_rank(&mut self) {
        let id = "usr_tutorial_nuisance_rank";
        let mut player = celeste_core::ui::PlayerJoin::new(
            id,
            "Example Nuisance-Rank User",
            chrono::Local::now().naive_local(),
        );
        player.pronouns = Some("they/she".to_string());
        player.account_age = Some((3, 9, 17));
        player.trust_rank = celeste_core::trust_rank::TrustRank::Nuisance;
        player.avatar_name = Some("Glitched Tutorial Avatar".to_string());
        player.avatar_info = Some(celeste_core::ui::AvatarBundleInfo {
            performance_rating: Some("Poor".to_string()),
            ..Default::default()
        });
        player.advisory = Some("DEMO: VRChat Nuisance trust rank".to_string());
        player.text_color = celeste_core::trust_rank::TrustRank::Nuisance.color_rgb();
        player.priority = 1000;
        self.join(player);
        self.pending_scroll_target = Some(id.to_string());
    }

    #[allow(clippy::too_many_arguments)]
    fn join_watched_group(
        &self,
        id: &str,
        name: &str,
        group_id: &str,
        group_name: &str,
        kind: &str,
        advisory: &str,
        critical: bool,
        priority: i32,
        color: (u8, u8, u8),
    ) {
        let mut player =
            celeste_core::ui::PlayerJoin::new(id, name, chrono::Local::now().naive_local());
        let (pronouns, age, rank, avatar, performance) = if critical {
            (
                "they/them",
                (7, 2, 18),
                celeste_core::trust_rank::TrustRank::Trusted,
                "Critical Demo Avatar",
                "VeryPoor",
            )
        } else if kind == "COMMUNITY" {
            (
                "she/her",
                (5, 6, 2),
                celeste_core::trust_rank::TrustRank::Known,
                "Community Helper Avatar",
                "Excellent",
            )
        } else {
            (
                "he/they",
                (2, 0, 27),
                celeste_core::trust_rank::TrustRank::User,
                "General Watchlist Avatar",
                "Medium",
            )
        };
        player.pronouns = Some(pronouns.to_string());
        player.account_age = Some(age);
        player.trust_rank = rank;
        player.avatar_name = Some(avatar.to_string());
        player.avatar_info = Some(celeste_core::ui::AvatarBundleInfo {
            performance_rating: Some(performance.to_string()),
            ..Default::default()
        });
        player.advisory = Some(advisory.to_string());
        player.text_color = Some(color);
        player.priority = priority;
        player.watched_memberships = vec![celeste_core::watched_membership::WatchedMembership {
            group_id: group_id.to_string(),
            kind: kind.to_string(),
            current_name: Some(group_name.to_string()),
            message: Some("Temporary guided-tour example".to_string()),
            hidden: false,
            critical,
            silent: false,
        }];
        self.join(player);
    }

    /// An account whose bio names a bot service, as the bot-indicator
    /// check sees one. The marker is the first of the shipped defaults, so
    /// the tour shows a string the real check matches out of the box.
    fn join_bot_marker(&mut self) {
        let id = "usr_tutorial_bot_marker";
        let mut player = celeste_core::ui::PlayerJoin::new(
            id,
            "Example Harvester Account",
            chrono::Local::now().naive_local(),
        );
        player.account_age = Some((0, 0, 2));
        player.trust_rank = celeste_core::trust_rank::TrustRank::Visitor;
        player.avatar_name = Some("Robot".to_string());
        player.avatar_info = Some(celeste_core::ui::AvatarBundleInfo {
            performance_rating: Some("Good".to_string()),
            ..Default::default()
        });
        player.advisory = Some(format!(
            "DEMO: \u{26a0} Bot indicator: {} in bio",
            Self::BOT_MARKER
        ));
        player.text_color = Some((255, 208, 96));
        player.priority = 80;
        self.join(player);
        self.pending_scroll_target = Some(id.to_string());
    }

    fn join_mixed_character_name(&mut self) {
        // Intentionally synthetic: it demonstrates the same mixed-script
        // impersonation check as a real local-log join without naming a
        // real VRChat account.
        let mut player = celeste_core::ui::PlayerJoin::new(
            "usr_tutorial_mixed_name",
            Self::MIXED_NAME,
            chrono::Local::now().naive_local(),
        );
        player.account_age = Some((3, 1, 9));
        player.pronouns = Some("she/they".to_string());
        player.trust_rank = celeste_core::trust_rank::TrustRank::User;
        player.avatar_name = Some("Lookalike Demo Avatar".to_string());
        player.avatar_info = Some(celeste_core::ui::AvatarBundleInfo {
            performance_rating: Some("Good".to_string()),
            ..Default::default()
        });
        player.advisory = Some("DEMO: display name contains mixed character scripts".to_string());
        player.text_color = Some((255, 208, 96));
        player.priority = 70;
        self.join(player);
        self.pending_scroll_target = Some("usr_tutorial_mixed_name".to_string());
    }

    /// Seconds before each beat of a scenario.
    fn delays(mode: TutorialRosterMode) -> &'static [f32] {
        match mode {
            TutorialRosterMode::Lightweight => &[2.0, 3.0, 2.0, 3.0, 2.0, 3.0, 2.0, 2.5, 3.0, 2.0, 3.0],
            TutorialRosterMode::Busy => &[
                2.0, 3.0, 2.0, 0.3, 0.3, 3.0, 3.0, 2.5, 3.5, 3.0, 3.5, 3.0, 0.6, 2.5, 1.0, 1.0, 1.0, 1.0, 1.0, 3.0,
            ],
            // The first waits for the instance to fill.
            TutorialRosterMode::Raid => &[13.0, 1.0, 9.0, 2.5, 0.8, 2.5, 0.8, 3.0],
        }
    }

    /// Advance one beat of the current tutorial scenario. Delays are relative
    /// to the preceding beat rather than to the start of the page, so a long
    /// callout cannot make the remaining rows rush in all at once.
    fn tick_roster(&mut self, mode: TutorialRosterMode, scene: usize) -> Option<TutorialRosterCue> {
        use celeste_core::trust_rank::TrustRank;
        use celeste_core::ui::NO_PRIORITY;

        if self.roster_scene != Some(scene) {
            self.roster_scene = Some(scene);
            self.roster_mode = None;
        }
        self.set_roster_mode(mode);
        let elapsed = self.roster_started.elapsed().as_secs_f32();
        let delays = Self::delays(mode);
        if self.roster_event < delays.len() && elapsed >= delays[self.roster_event] {
            let event = self.roster_event;
            self.roster_event += 1;
            self.roster_started = std::time::Instant::now();
            match (mode, event) {
                (TutorialRosterMode::Lightweight, 0) => {
                    self.join_watched_group(
                        "usr_tutorial_mod",
                        "Example Community Moderator",
                        "grp_tutorial_moderators",
                        "DEMO Community Moderators",
                        "COMMUNITY",
                        "DEMO: recognized community moderator",
                        false,
                        35,
                        (86, 178, 120),
                    );
                    self.pending_scroll_target = Some("usr_tutorial_mod".to_string());
                    return Some(TutorialRosterCue::Speech(
                        "Community moderator joined from Demo Community Moderators.".to_string(),
                    ));
                }
                (TutorialRosterMode::Lightweight, 1) => {
                    let mut player = Self::example(
                        "usr_tutorial_regular",
                        "Example Watched Regular",
                        (4, 3, 9),
                        TrustRank::Trusted,
                        ("Cozy Robot", "Excellent"),
                    );
                    player.pronouns = Some("he/him".to_string());
                    self.join_flagged(player, "Friendly regular", 20);
                    return Some(TutorialRosterCue::Speech(
                        "Example Watched Regular joined the lobby. Friendly regular.".to_string(),
                    ));
                }
                (TutorialRosterMode::Lightweight, 2) => {
                    self.switch_avatar("Paper Crane", "Excellent");
                }
                (TutorialRosterMode::Lightweight, 3) => {
                    self.join_watched_group(
                        "usr_tutorial_watched_group",
                        "Example Watched-Group Member",
                        "grp_tutorial_watched",
                        "DEMO General Watchlist",
                        "OTHER",
                        "DEMO: member of an ordinary watched group",
                        false,
                        60,
                        (220, 177, 78),
                    );
                    self.pending_scroll_target = Some("usr_tutorial_watched_group".to_string());
                    return Some(TutorialRosterCue::Speech(
                        "Watched-group member joined from Demo General Watchlist.".to_string(),
                    ));
                }
                (TutorialRosterMode::Lightweight, 4) => {
                    let (id, name) = Self::UNREAD;
                    let player = Self::example(id, name, (1, 8, 20), TrustRank::User, ("Moonlit Cat", "Medium"));
                    self.join_flagged(player, "Groups not checked yet", NO_PRIORITY);
                }
                (TutorialRosterMode::Lightweight, 5) => {
                    let mut player = Self::example(
                        "usr_tutorial_newcomer",
                        "Example Newcomer",
                        (0, 0, 3),
                        TrustRank::NewUser,
                        ("Neon Fox", "Good"),
                    );
                    player.pronouns = Some("she/her".to_string());
                    self.join_flagged(player, "New account: 3 days", NO_PRIORITY);
                    return Some(TutorialRosterCue::Speech(
                        "Example Newcomer joined the lobby. New, 3 days.".to_string(),
                    ));
                }
                (TutorialRosterMode::Lightweight, 6) => self.away = self.depart_one_ambient(),
                // Asked again, and in nothing that is watched.
                (TutorialRosterMode::Lightweight, 7) => {
                    self.state.player_update(false, Self::UNREAD.0, |player| {
                        player.set_base_advisory(None, None, NO_PRIORITY);
                    });
                }
                (TutorialRosterMode::Lightweight, 8) => {
                    self.join_mixed_character_name();
                    // Worded by the same functions as a real join, so the
                    // demo sounds like the call-out it demonstrates:
                    // "Example Regular joined the lobby. Cyrillic letters in
                    // name."
                    return Some(TutorialRosterCue::MixedCharacterAlert(format!(
                        "{} joined the lobby. {}",
                        celeste_core::names::sanitize_name_for_speech(Self::MIXED_NAME),
                        celeste_core::names::mixed_letter_clause(Self::MIXED_NAME),
                    )));
                }
                (TutorialRosterMode::Lightweight, 9) => {
                    if let Some(number) = self.away.take() {
                        self.join_ambient(number);
                    }
                }
                (TutorialRosterMode::Lightweight, 10) => {
                    self.depart_one_ambient();
                }
                (TutorialRosterMode::Busy, 0) => {
                    self.join_nuisance_rank();
                    return Some(TutorialRosterCue::NuisanceAlert(
                        "Warning. A user with the VRChat Nuisance trust rank joined the busy tutorial instance."
                            .to_string(),
                    ));
                }
                (TutorialRosterMode::Busy, 1) => {
                    self.join_watched_group(
                        "usr_tutorial_critical",
                        "Example Critical Group Member",
                        "grp_tutorial_critical",
                        "DEMO Critical Crasher Watchlist",
                        "MALICIOUS",
                        "DEMO: critical crasher-group match",
                        true,
                        150,
                        (214, 73, 80),
                    );
                    self.pending_scroll_target = Some("usr_tutorial_critical".to_string());
                    return Some(TutorialRosterCue::Speech(
                        "Critical warning. Crasher watchlist member joined the busy tutorial instance."
                            .to_string(),
                    ));
                }
                (TutorialRosterMode::Busy, 2..=4) => self.join_next_ambient(),
                (TutorialRosterMode::Busy, 5) => {
                    let mut player = Self::example(
                        "usr_tutorial_several",
                        "Example Repeat Troublemaker",
                        (0, 0, 4),
                        TrustRank::Nuisance,
                        ("Loud Demo Avatar", "VeryPoor"),
                    );
                    player.text_color = Some((235, 165, 65));
                    self.join_flagged(player, "Known for loud avatars / New account: 4 days / \u{26a0} Nuisance rank", 1000);
                }
                (TutorialRosterMode::Busy, 6) => {
                    let player = Self::example(
                        "usr_tutorial_lookalike",
                        Self::LOOKALIKE_NAME,
                        (0, 5, 12),
                        TrustRank::NewUser,
                        ("Community Helper Avatar", "Excellent"),
                    );
                    let likeness = format!("Name looks like staff member {}", Self::STAFF_NAME);
                    self.join_flagged(player, &likeness, NO_PRIORITY);
                    return Some(TutorialRosterCue::MixedCharacterAlert(format!(
                        "{} joined the lobby. {likeness}.",
                        celeste_core::names::sanitize_name_for_speech(Self::LOOKALIKE_NAME),
                    )));
                }
                (TutorialRosterMode::Busy, 7) => {
                    let player = Self::example(
                        "usr_tutorial_hidden",
                        Self::HIDDEN_NAME,
                        (1, 2, 6),
                        TrustRank::User,
                        ("Garden Moth", "Medium"),
                    );
                    self.join_flagged(player, "Hidden characters in name", NO_PRIORITY);
                }
                (TutorialRosterMode::Busy, 8) => {
                    let mut player = celeste_core::ui::PlayerJoin::new(
                        "usr_tutorial_risky_new",
                        "Example New Risky Account",
                        chrono::Local::now().naive_local(),
                    );
                    player.account_age = Some((0, 0, 1));
                    player.pronouns = Some("any/all".to_string());
                    player.trust_rank = celeste_core::trust_rank::TrustRank::Visitor;
                    player.advisory =
                        Some("DEMO: one-day-old account and Very Poor avatar".to_string());
                    player.text_color = Some((255, 208, 96));
                    player.priority = 65;
                    player.avatar_name = Some("Very Poor Tutorial Avatar".to_string());
                    player.avatar_info = Some(celeste_core::ui::AvatarBundleInfo {
                        performance_rating: Some("VeryPoor".to_string()),
                        ..Default::default()
                    });
                    self.join(player);
                    self.pending_scroll_target = Some("usr_tutorial_risky_new".to_string());
                    return Some(TutorialRosterCue::Speech(
                        "New-account warning in the busy tutorial instance.".to_string(),
                    ));
                }
                (TutorialRosterMode::Busy, 9) => {
                    let (id, name) = self.switch_avatar("Crasher Demo Avatar", "VeryPoor")?;
                    self.state.player_update(false, &id, |player| {
                        player.set_avatar_advisory(
                            Some("DEMO: Watched avatar: Known crasher avatar".to_string()),
                            Some((235, 95, 95)),
                            200,
                        );
                    });
                    self.pending_scroll_target = Some(id);
                    return Some(TutorialRosterCue::Speech(format!(
                        "{name} may be wearing a watched avatar. Known crasher avatar."
                    )));
                }
                (TutorialRosterMode::Busy, 10) => {
                    self.join_bot_marker();
                    // Worded like the real join call-out for an account
                    // whose bio names a bot service.
                    return Some(TutorialRosterCue::Speech(format!(
                        "Example Harvester Account joined the lobby. New, 2 days. Bot indicator, {} in bio.",
                        Self::BOT_MARKER
                    )));
                }
                (TutorialRosterMode::Busy, 11) => {
                    let (id, name) = Self::BRIEF;
                    self.join(Self::example(id, name, (0, 0, 0), TrustRank::Visitor, ("Robot", "Good")));
                }
                (TutorialRosterMode::Busy, 12) => {
                    let (id, name) = Self::BRIEF;
                    self.leave(id, name);
                    return Some(TutorialRosterCue::Speech(format!(
                        "Brief visit, {name}, Visitor, 0 days old, left within a second, in 14 groups, wearing Robot."
                    )));
                }
                (TutorialRosterMode::Busy, 13 | 15 | 17) => {
                    let (id, name) = Self::HOPPER;
                    self.join(Self::example(id, name, (0, 7, 3), TrustRank::User, ("Neon Fox", "Good")));
                }
                (TutorialRosterMode::Busy, 14 | 16) => self.leave(Self::HOPPER.0, Self::HOPPER.1),
                (TutorialRosterMode::Busy, 18) => {
                    let (id, name) = Self::HOPPER;
                    self.leave(id, name);
                    return Some(TutorialRosterCue::Speech(format!(
                        "{name} joined and left 3 times in under a minute."
                    )));
                }
                (TutorialRosterMode::Busy, 19) => {
                    self.depart_one_ambient();
                }
                (TutorialRosterMode::Raid, 0) => {
                    self.raid = Some(TutorialRaid {
                        began: std::time::Instant::now(),
                        joined: chrono::Local::now().naive_local(),
                        shown: 0,
                        removing: None,
                        removed: 0,
                    });
                    self.tick_raid();
                    let (id, name) = Self::raider(1);
                    self.pending_scroll_target = Some(id);
                    return Some(TutorialRosterCue::NuisanceAlert(format!(
                        "{name} joined the lobby. New, 2 days. Nuisance rank"
                    )));
                }
                // Worded by the same code as a real alert.
                (TutorialRosterMode::Raid, 1) => {
                    let start = celeste_core::raid_watch::RaidStart { accounts: 10, seconds: Some(0) };
                    return Some(TutorialRosterCue::NuisanceAlert(start.spoken()));
                }
                (TutorialRosterMode::Raid, 2) => {
                    self.show_raiders(TutorialRaid::SIZE);
                    self.wave_leaves();
                }
                (TutorialRosterMode::Raid, 3 | 5) => self.wave_joins(),
                (TutorialRosterMode::Raid, 4 | 6) => self.wave_leaves(),
                (TutorialRosterMode::Raid, 7) => {
                    if let Some(raid) = &mut self.raid {
                        raid.removing = Some(std::time::Instant::now());
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn roster_complete(&self, mode: TutorialRosterMode) -> bool {
        self.roster_mode == Some(mode)
            && self.roster_event >= Self::delays(mode).len()
            && self.raid.as_ref().is_none_or(|raid| raid.removed == TutorialRaid::SIZE - TutorialRaid::WAVE)
    }
}

impl Drop for TutorialDemo {
    fn drop(&mut self) {
        // `directory` is a uniquely generated child of the OS temp folder;
        // it never points at CELESTE_HOME or at the user's chosen data path.
        if self
            .directory
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("celeste-guided-tour-"))
        {
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }
}

const TUTORIAL_STEPS: [TutorialStep; 19] = [
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::Basics,
        tab: Tab::Instance,
        target: TutorialTarget::Header,
        settings_category: None,
        demo_data: false,
        title: "Your Celeste setup",
        body: "Celeste can run as a local VRChat moderation logger, add VRChat API features, connect a Discord bot, or use everything together. The summary below reflects what is configured now; anything skipped during setup can be added later without losing existing data.",
        try_it: "The tour never sends commands, changes Discord, or moderates anyone. You can exit now and replay it later from Help.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::Basics,
        tab: Tab::Instance,
        target: TutorialTarget::TabBar,
        settings_category: None,
        demo_data: false,
        title: "Finding your way around",
        body: "Instance is the live roster. Clients manages long-running VRChat coverage. Settings controls every available feature. CLI is a local maintenance console. The toolbar holds common actions, while the bottom bar reports the current local session.",
        try_it: "The tour selects each area automatically. You can use these tabs normally after the tour ends.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::Basics,
        tab: Tab::Instance,
        target: TutorialTarget::Header,
        settings_category: None,
        demo_data: false,
        title: "Three separate connections",
        body: "Local log monitoring, VRChat API sign-in, and Discord are independent. The roster can work from VRChat's local logs without an API login or Discord. Profile, group, instance-creation, invite, ban, and audit features require the appropriate VRChat sign-in and group permissions. Discord posting, commands, and Discord voice require a connected bot.",
        try_it: "The badge reports VRChat API sign-in—not whether local log monitoring is working. Celeste explains missing requirements when an action cannot run.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::InstanceAndRoster,
        tab: Tab::Instance,
        target: TutorialTarget::InstanceCard,
        settings_category: None,
        demo_data: true,
        title: "How Celeste detects an instance",
        body: "Celeste follows VRChat's local output log to learn the world, exact instance location, whether it belongs to the configured group, when it was joined, and how many players are present. Detection can take a moment immediately after VRChat joins or changes worlds.",
        try_it: "This highlighted instance and every player shown during the next lessons are clearly marked tutorial data and are never added to your real history.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::InstanceAndRoster,
        tab: Tab::Instance,
        target: TutorialTarget::PlayerTable,
        settings_category: None,
        demo_data: true,
        title: "Reading the player roster",
        body: "This lightweight community-instance simulation starts with its host, fills naturally, and settles around fifteen people as ordinary players continue to arrive and leave. Rows combine display name, user ID, pronouns, avatar and performance details, account age, join/leave times, age verification, trust rank, groups, and advisories. Present players lead the list; departed players remain dimmed so the session history stays useful.",
        try_it: "An advisory isn't always bad news: the moderator, the friendly regular and the new account are all harmless. Watch someone leave, drop to the bottom, and move back up when they return, and an advisory saying groups aren't checked yet clear once they are. Only some arrivals are read aloud, so the example stays short. None are real VRChat accounts or groups.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::InstanceAndRoster,
        tab: Tab::Instance,
        target: TutorialTarget::PlayerTable,
        settings_category: None,
        demo_data: true,
        title: "Advisories, columns, and actions",
        body: "The tour now changes to a busy instance and gradually introduces a user carrying VRChat's Nuisance trust rank, a critical watched-group member, an account with several advisories at once, a name imitating a staff member, a name with hidden characters, a risky new account, someone changing into a watched avatar, and an account whose bio advertises a bot service. Advisories can also come from watched users and pronoun validation. Three checks look for the bots that harvest instances: a bot service named in a bio, an account that keeps joining and leaving within a few minutes, and a Visitor or Nuisance account that leaves within seconds of joining. None of them act on their own; each says what it saw so a person can decide. Click a sortable heading to order rows, drag headings to reorder columns, drag an edge to resize, and right-click a heading to hide or restore columns. The search box above the table, or Ctrl+F, narrows the roster to one person while joins and leaves continue arriving: it matches display name, user ID and worn avatar, and reads decorative fonts, other writing systems and look-alike letters, so the letters visible on a nameplate are the letters to type.",
        try_it: "Compare informational community rows with the Nuisance trust-rank warning, the red critical watched-group warning, and the bot indicator as they arrive. Open Profile, Ban, Unban, Invite, and similar actions require VRChat API sign-in and suitable group permissions, so external actions remain disabled on these fake rows.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::InstanceAndRoster,
        tab: Tab::Instance,
        target: TutorialTarget::PlayerTable,
        settings_category: None,
        demo_data: true,
        title: "When a raid happens",
        body: "This instance is having an ordinary evening until sixty accounts join within half a second. The list takes some seconds to fill, because VRChat limits how fast Celeste can check people. Then most of them leave in the same moment and come back in waves, which floods everyone's game and buries anyone real. Nobody here is in a watched group: these are throwaway accounts, so look for what they share. They are days old, joined at the same time, wear avatars anyone can pick, and have names of one shape.",
        try_it: "Celeste gives one raid alert instead of a callout per account, and keeps calling out anyone you watch. It never acts on a raid by itself. Not every raider is flagged, and a real visitor can arrive in the middle of it, so check a row before acting on it. The Show only raiders button above the list narrows it to the accounts in the alert, sorted by name, and beside it is how many are still here. When a real raid is over, a list of its accounts is in the raids folder of your data folder and in Discord, ready for vrchat-user-ban-multi. Whoever leaves drops to the bottom, where the record stays.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::InstanceAndRoster,
        tab: Tab::Instance,
        target: TutorialTarget::ToolbarControls,
        settings_category: None,
        demo_data: false,
        title: "Creating instances and importing groups",
        body: "Create instance accepts a world ID or URL and lets you choose access, region, queue, age verification, and an optional name. Launching or managing the result requires VRChat sign-in and the relevant group permissions. Import groups adds watched-group data from a supported file or URL; it is not the same as importing an old Scarlet installation.",
        try_it: "Tools opens the data folder, synchronizes Discord commands when a bot is configured, and clears only the current on-screen instance roster after confirmation.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::VoiceAndSettings,
        tab: Tab::Instance,
        target: TutorialTarget::ToolbarControls,
        settings_category: None,
        demo_data: false,
        title: "Voice and notification controls",
        body: "Voice: On pauses or resumes callouts, and Skip voice stops the current announcement. TTS can use this computer's default audio device or Discord voice. Discord voice requires a configured bot and voice channel; local output does not. Notification settings decide which events become callouts, desktop notices, Discord posts, or roster advisories.",
        try_it: "Settings → Notifications can test TTS and open the operating system's sound controls if Celeste uses the wrong device.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::VoiceAndSettings,
        tab: Tab::Settings,
        target: TutorialTarget::SettingsSidebar,
        settings_category: Some(SettingCategory::General),
        demo_data: false,
        title: "Finding and saving settings",
        body: "Categories organize the available settings and show how many controls they contain. Search looks across every category. Changes save as you make them. Hover a setting's explanation to see the internal ID used by Discord's settings command.",
        try_it: "Leaving a category safely commits a value you were editing. Actions such as imports or credential resets remain explicit buttons rather than automatic settings.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::VoiceAndSettings,
        tab: Tab::Settings,
        target: TutorialTarget::SettingsContent,
        settings_category: Some(SettingCategory::General),
        demo_data: false,
        title: "Make Celeste feel like yours",
        body: "General includes UI scale, accent colour, accent-coloured section headings, interface language, departed-player dimming, confirmation preferences, and CLI visibility. Appearance changes do not alter moderation decisions or stored moderation data.",
        try_it: "Choose accent colour and Set UI scale are in the General action card. You can change them again at any time.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::HelpAndTroubleshooting,
        tab: Tab::Instance,
        target: TutorialTarget::StatusBar,
        settings_category: None,
        demo_data: false,
        title: "A quick troubleshooting order",
        body: "First check whether the bottom bar found the local instance. Then check the VRChat API badge, Discord connectivity if that feature is in use, and TTS output. A missing local instance usually concerns the VRChat log; a failed API action concerns sign-in or permissions; missing Discord output concerns the bot, channel, or routing settings.",
        try_it: "Give a fresh instance a moment to register. If it remains wrong, collect Diagnostics before restarting so the useful evidence is not lost.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::HelpAndTroubleshooting,
        tab: Tab::Instance,
        target: TutorialTarget::Help,
        settings_category: None,
        demo_data: false,
        title: "Help and diagnostics",
        body: "Help can replay this tour, generate a diagnostic report, and open project, policy, and credit links. Diagnostics is the best starting point for a bug report because it captures the relevant paths and subsystem state without exposing stored passwords or tokens. For lag or display problems it also reports the graphics renderer, frame timing, and memory use, so send it before restarting a window that has gone slow.",
        try_it: "Use Help → Diagnostics and Copy report when something goes wrong. The tour's temporary files are removed when you finish or exit.",
    },
    TutorialStep {
        preview: TutorialPreview::DiscordPost,
        chapter: TutorialChapter::DiscordModeration,
        tab: Tab::Settings,
        target: TutorialTarget::SettingsContent,
        settings_category: Some(SettingCategory::Moderation),
        demo_data: false,
        title: "Moderation, advisories, and Discord",
        body: "Moderation and Notifications control warnings, watched-list behavior, and which events become alerts. Discord controls bot behavior, event routing, voice channels, moderation tags, staff lists, and outstanding actions. Permissions are explained in one place rather than here: Help, \"Setup and permissions\" covers what the bot needs from your server and what people need from Celeste, which are two different things and the usual source of confusion.",
        try_it: "Start conservatively: enable only the notices your staff needs, then expand the notification matrix after confirming where each event is routed.",
    },
    TutorialStep {
        preview: TutorialPreview::DiscordCommands,
        chapter: TutorialChapter::DiscordModeration,
        tab: Tab::Settings,
        target: TutorialTarget::SettingsContent,
        settings_category: Some(SettingCategory::Discord),
        demo_data: false,
        title: "What your staff can do from Discord",
        body: "Celeste registers around thirty slash commands. Grouped below by the job rather than listed alphabetically, because the question worth answering is what your team can do without being at this machine. Commands only exist inside Discord, so these cannot be tried from here.",
        try_it: "Permissions are per command and per person, so you can hand out bans without handing out settings. Help, \"Setup and permissions\" covers how.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::VrChatIntegrations,
        tab: Tab::Settings,
        target: TutorialTarget::SettingsContent,
        settings_category: Some(SettingCategory::Integrations),
        demo_data: false,
        title: "VRChat and external integrations",
        body: "Integrations covers VRChat polling, avatar searches, instance following, and provider management. VRChat credentials and cached sessions are encrypted; 2FA is requested again when VRChat requires it. Group actions also need a group ID and sufficient permissions. Avatar search uses the configured providers and does not rely on World Balancer.",
        try_it: "System can reopen VRChat setup or clear credentials and the cached session if authentication becomes stuck. Clearing credentials means signing in again.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::ManagedClients,
        tab: Tab::Clients,
        target: TutorialTarget::MainContent,
        settings_category: None,
        demo_data: false,
        title: "Managed VRChat clients",
        body: "Clients is an advanced feature for long-running moderation coverage. A slot maps one numbered Steam/VRChat profile to an expected identity and exact instance. Celeste can detect a stopped process, restart that profile through the normal Steam/EAC path, and rejoin its assigned location without storing that account's password.",
        try_it: "Ordinary single-client users can leave this empty. Multi-client operators should configure and verify one slot at a time before enabling automatic restart or replacement-instance creation.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::DataAndRecovery,
        tab: Tab::Settings,
        target: TutorialTarget::SettingsContent,
        settings_category: Some(SettingCategory::System),
        demo_data: false,
        title: "Data, migration, cleanup, and recovery",
        body: "System shows Celeste's data folder and can open or move it, import legacy Scarlet data, clean old caches and logs, restart Celeste, rerun VRChat setup, or reset a broken VRChat session. On Linux it can also install or refresh Celeste in the desktop's application menu. Scarlet import is additive: existing Celeste records win, credentials and settings are skipped, and a backup is created so you can verify the result.",
        try_it: "Pronoun good/bad lists are managed from General and reloaded after editing. The bot-indicator list is bot_bio_markers.json in the data folder; edit it there, and the change applies the next time Celeste starts. Cache cleanup protects active files and does not delete durable moderation lists or history. Linux users can rerun the launcher install after downloading a newer build.",
    },
    TutorialStep {
        preview: TutorialPreview::None,
        chapter: TutorialChapter::DataAndRecovery,
        tab: Tab::Cli,
        target: TutorialTarget::MainContent,
        settings_category: None,
        demo_data: false,
        title: "Local CLI and action safety",
        body: "The CLI is Celeste's local maintenance console—not Discord chat. `help` lists commands for diagnostics, TTS tests, data-folder access, imports, ID linking, and restart. Read-only actions are immediate; destructive or moderation actions use confirmations where practical and still require the relevant connection and permissions.",
        try_it: "Try `help` safely. You can hide the CLI later from View → Show CLI tab without disabling any background moderation feature.",
    },
];

/// One column of the Instance tab's player table, matching `propstable`'s
/// `addProperty` call order in `ScarletUI.java`. Kept as an enum (rather
/// than just an index) so [`CelesteApp::column_order`] can be reordered by
/// dragging headers without the render code needing to track which index
/// currently means what.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ColumnId {
    Name,
    Id,
    Pronouns,
    Avatar,
    Performance,
    AvatarStats,
    WatchedGroups,
    AccAge,
    Joined,
    Left,
    Advisory,
    Age18,
    Rank,
    Profile,
    CopyId,
    Ban,
    Unban,
    Invite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TableSort {
    column: ColumnId,
    ascending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupAction {
    Ban,
    Unban,
    Invite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstanceKind {
    GroupPublic,
    GroupPlus,
    GroupMembers,
    Public,
    FriendsPlus,
    Friends,
    InvitePlus,
    Invite,
}

impl InstanceKind {
    const ALL: [Self; 8] = [
        Self::GroupPublic,
        Self::GroupPlus,
        Self::GroupMembers,
        Self::Public,
        Self::FriendsPlus,
        Self::Friends,
        Self::InvitePlus,
        Self::Invite,
    ];
    fn label(self) -> &'static str {
        match self {
            Self::GroupPublic => "Group Public",
            Self::GroupPlus => "Group Plus",
            Self::GroupMembers => "Group Members",
            Self::Public => "Public",
            Self::FriendsPlus => "Friends+",
            Self::Friends => "Friends",
            Self::InvitePlus => "Invite+",
            Self::Invite => "Invite",
        }
    }
    fn group(self) -> bool {
        matches!(
            self,
            Self::GroupPublic | Self::GroupPlus | Self::GroupMembers
        )
    }
    fn group_access(self) -> Option<&'static str> {
        match self {
            Self::GroupPublic => Some("public"),
            Self::GroupPlus => Some("plus"),
            Self::GroupMembers => Some("members"),
            _ => None,
        }
    }
    fn instance_type(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::FriendsPlus => "hidden",
            Self::Friends => "friends",
            Self::InvitePlus | Self::Invite => "private",
            _ => "group",
        }
    }
}

#[derive(Debug, Clone)]
struct CreateInstanceForm {
    world: String,
    kind: InstanceKind,
    region: String,
    avatar_gate: String,
    display_name: String,
    queue_enabled: bool,
    age_gate: bool,
    content_drones: bool,
    content_emoji: bool,
    content_props: bool,
    content_pedestals: bool,
    content_prints: bool,
    content_stickers: bool,
}

impl Default for CreateInstanceForm {
    fn default() -> Self {
        Self {
            world: String::new(),
            kind: InstanceKind::GroupPublic,
            region: "us".into(),
            avatar_gate: String::new(),
            display_name: String::new(),
            queue_enabled: true,
            age_gate: false,
            content_drones: true,
            content_emoji: true,
            content_props: true,
            content_pedestals: true,
            content_prints: true,
            content_stickers: true,
        }
    }
}

#[derive(Debug, Clone)]
struct CreatedInstance {
    message: String,
    link: String,
}

fn resolve_world_id(input: &str) -> Option<String> {
    let start = input.find("wrld_")?;
    let candidate = input.get(start..start + 41)?;
    let uuid = candidate.strip_prefix("wrld_")?;
    (uuid.len() == 36
        && uuid.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        }))
    .then(|| candidate.to_string())
}

fn decode_url_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = |byte: u8| match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                b'A'..=b'F' => Some(byte - b'A' + 10),
                _ => None,
            };
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                output.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        output.push(if bytes[index] == b'+' {
            b' '
        } else {
            bytes[index]
        });
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn resolve_instance_location(input: &str) -> Option<String> {
    let input = input.trim();
    if celeste_vrchat::managed_clients::split_location(input).is_some() {
        return Some(input.to_string());
    }
    let world = resolve_world_id(input)?;
    let instance_start = input.find("instanceId=")? + "instanceId=".len();
    let encoded = &input[instance_start..];
    let encoded = encoded.split(['&', '#']).next()?;
    let instance = decode_url_component(encoded);
    (!instance.trim().is_empty()).then(|| format!("{world}:{instance}"))
}

/// Where Scarlet's data is to be imported from.
enum LegacySource {
    Folder(std::path::PathBuf),
    Archive(std::path::PathBuf),
}

/// Ask for either a live Scarlet folder or a portable archive. An archive is
/// extracted to Celeste-owned staging, so the normal overlap review can use
/// the exact same import path as a folder.
fn pick_legacy_import_source(data_dir: &std::path::Path) -> Result<Option<LegacySource>, String> {
    let choice = crate::dialogs::message(
        "Celeste - choose Scarlet data",
        "Choose how to locate the legacy Scarlet data. Archives may be ZIP, 7Z, TAR, TAR.GZ, TAR.BZ2, or TAR.XZ.",
        rfd::MessageButtons::YesNoCancelCustom(
            "Choose folder".to_string(),
            "Choose archive".to_string(),
            "Cancel".to_string(),
        ),
        rfd::MessageLevel::Info,
    )?;
    let parent = Some(data_dir.parent().unwrap_or(data_dir));
    match choice {
        rfd::MessageDialogResult::Custom(label) if label.contains("folder") => {
            crate::dialogs::pick_folder("Choose the Scarlet data folder", parent)
                .map(|path| path.map(LegacySource::Folder))
        }
        rfd::MessageDialogResult::Custom(label) if label.contains("archive") => {
            crate::dialogs::pick_archive("Choose a Scarlet data archive", parent)
                .map(|path| path.map(LegacySource::Archive))
        }
        // Native backends are inconsistent about whether custom labels come
        // back as Custom/Yes/No. Preserve the visual left-to-right mapping.
        rfd::MessageDialogResult::Yes => {
            crate::dialogs::pick_folder("Choose the Scarlet data folder", parent)
                .map(|path| path.map(LegacySource::Folder))
        }
        rfd::MessageDialogResult::No => {
            crate::dialogs::pick_archive("Choose a Scarlet data archive", parent)
                .map(|path| path.map(LegacySource::Archive))
        }
        _ => Ok(None),
    }
}

fn validate_instance_display_name(name: &str) -> Result<Option<String>, String> {
    let name = name.trim();
    if name.chars().count() > 32 || name.contains(['.', '/', '\\']) {
        return Err("Instance names can be blank or up to 32 characters, and cannot contain '.', '/', or '\\'.".into());
    }
    Ok((!name.is_empty()).then(|| name.to_string()))
}

fn create_instance_request(
    form: &CreateInstanceForm,
    world_id: &str,
    owner_id: &str,
) -> Result<serde_json::Value, String> {
    let mut request = serde_json::json!({
        "worldId": world_id, "ownerId": owner_id, "type": form.kind.instance_type(), "region": form.region,
        "queueEnabled": form.queue_enabled, "hardClose": false, "ageGate": form.age_gate,
        "contentSettings": { "drones": form.content_drones, "emoji": form.content_emoji, "props": form.content_props, "pedestals": form.content_pedestals, "prints": form.content_prints, "stickers": form.content_stickers }
    });
    let object = request
        .as_object_mut()
        .expect("instance request is an object");
    if let Some(access) = form.kind.group_access() {
        object.insert("groupAccessType".into(), serde_json::json!(access));
    }
    if form.kind == InstanceKind::InvitePlus {
        object.insert("canRequestInvite".into(), serde_json::json!(true));
    }
    if let Some(name) = validate_instance_display_name(&form.display_name)? {
        object.insert("displayName".into(), serde_json::json!(name));
    }
    if !form.avatar_gate.is_empty() {
        object.insert(
            "minimumAvatarPerformance".into(),
            serde_json::json!(form.avatar_gate),
        );
    }
    Ok(request)
}

fn canonicalize_cli_command(op: &str) -> String {
    let low = op.trim().to_ascii_lowercase();
    const CANONICAL: [&str; 22] = [
        "info",
        "help",
        "check",
        "logout",
        "exit",
        "halt",
        "quit",
        "stop",
        "reboot",
        "restart",
        "explore",
        "tts",
        "link",
        "importgroups",
        "importgroupsjson",
        "repair-secure-store",
        "vrchatapi-test",
        "popup",
        "popups",
        "popup-test",
        "clear",
        "",
    ];
    if CANONICAL.contains(&low.as_str()) {
        return low;
    }
    low
}

type PendingGroupFileImport = Result<Option<(String, Vec<u8>, String)>, String>;

fn load_column_layout(
    settings: Option<&Settings>,
) -> (Vec<ColumnId>, std::collections::HashMap<ColumnId, f32>) {
    let mut widths = ColumnId::ALL
        .into_iter()
        .map(|column| (column, column.initial_width()))
        .collect::<std::collections::HashMap<_, _>>();
    let Some(saved) = settings.and_then(|settings| {
        settings
            .store
            .get_object::<std::collections::HashMap<String, UiPropsInfo>>("ui_instance_columns")
    }) else {
        return (ColumnId::DEFAULT_VISIBLE.to_vec(), widths);
    };
    if saved.is_empty() {
        return (ColumnId::DEFAULT_VISIBLE.to_vec(), widths);
    }

    let mut visible = saved
        .iter()
        .filter_map(|(id, info)| {
            let column = ColumnId::from_id(id)?;
            if info.width > 0 {
                widths.insert(column, info.width as f32);
            }
            (info.index >= 0).then_some((info.index, column))
        })
        .collect::<Vec<_>>();
    visible.sort_by_key(|(index, _)| *index);
    let mut order = visible
        .into_iter()
        .map(|(_, column)| column)
        .collect::<Vec<_>>();
    // A layout written by an older version has no entries for newly added
    // default-visible columns. Java leaves those columns at their defaults.
    for column in ColumnId::DEFAULT_VISIBLE {
        if !saved.contains_key(column.id()) && !order.contains(&column) {
            order.push(column);
        }
    }
    if order.is_empty() {
        order.push(ColumnId::Name);
    }
    (order, widths)
}

impl ColumnId {
    const ALL: [ColumnId; 18] = [
        ColumnId::Name,
        ColumnId::Id,
        ColumnId::Pronouns,
        ColumnId::Avatar,
        ColumnId::Performance,
        ColumnId::AvatarStats,
        ColumnId::AccAge,
        ColumnId::Joined,
        ColumnId::Left,
        ColumnId::Advisory,
        ColumnId::WatchedGroups,
        ColumnId::Age18,
        ColumnId::Rank,
        ColumnId::Profile,
        ColumnId::CopyId,
        ColumnId::Ban,
        ColumnId::Unban,
        ColumnId::Invite,
    ];

    const DEFAULT_VISIBLE: [ColumnId; 16] = [
        ColumnId::Name,
        ColumnId::Id,
        ColumnId::Pronouns,
        ColumnId::Avatar,
        ColumnId::Performance,
        ColumnId::AvatarStats,
        ColumnId::AccAge,
        ColumnId::Joined,
        ColumnId::Left,
        ColumnId::Advisory,
        ColumnId::WatchedGroups,
        ColumnId::Age18,
        ColumnId::Rank,
        ColumnId::Profile,
        ColumnId::CopyId,
        ColumnId::Ban,
    ];

    fn label(&self) -> &'static str {
        match self {
            ColumnId::Name => "Name",
            ColumnId::Id => "Id",
            ColumnId::Pronouns => "Pronouns",
            ColumnId::Avatar => "Avatar",
            ColumnId::Performance => "Performance",
            ColumnId::AvatarStats => "Avatar Stats",
            ColumnId::WatchedGroups => "Groups",
            ColumnId::AccAge => "Acc-Age",
            ColumnId::Joined => "Joined",
            ColumnId::Left => "Left",
            ColumnId::Advisory => "Advisory",
            ColumnId::Age18 => "18+",
            ColumnId::Rank => "Rank",
            ColumnId::Profile => "Profile",
            ColumnId::CopyId => "Copy Id",
            ColumnId::Ban => "Ban",
            ColumnId::Unban => "Unban",
            ColumnId::Invite => "Invite",
        }
    }

    fn id(self) -> &'static str {
        self.label()
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|column| column.id() == id)
    }

    /// Starting column width. These are sized so the value Java shows in
    /// each column fits on one line at the default font — a full
    /// `usr_`-prefixed id, a `2026-09-27 19:29` timestamp, an `8y 8m 8d`
    /// account age — because a column narrower than its content is what
    /// turned every row into a stacked block. Columns stay resizable, so
    /// these are a starting point rather than a cap.
    fn initial_width(&self) -> f32 {
        match self {
            ColumnId::Name => 130.0,
            ColumnId::Id => 300.0,
            ColumnId::Pronouns => 80.0,
            ColumnId::Avatar => 160.0,
            ColumnId::Performance => 90.0,
            ColumnId::AvatarStats => 60.0,
            ColumnId::WatchedGroups => 86.0,
            ColumnId::AccAge => 90.0,
            ColumnId::Joined => 125.0,
            ColumnId::Left => 125.0,
            ColumnId::Advisory => 160.0,
            ColumnId::Age18 => 55.0,
            ColumnId::Rank => 80.0,
            ColumnId::Profile => 55.0,
            ColumnId::CopyId => 55.0,
            ColumnId::Ban | ColumnId::Unban | ColumnId::Invite => 55.0,
        }
    }

    /// How far a column can be dragged in before its header stops being
    /// readable.
    fn min_width(&self) -> f32 {
        match self {
            ColumnId::Age18
            | ColumnId::Ban
            | ColumnId::Unban
            | ColumnId::Invite
            | ColumnId::Profile
            | ColumnId::CopyId
            | ColumnId::AvatarStats
            | ColumnId::WatchedGroups => 40.0,
            _ => 55.0,
        }
    }

    /// Smallest useful on-screen width when the roster has to fit inside a
    /// narrow window. This is deliberately smaller than `min_width`: saved
    /// widths describe the user's preferred layout, while the rendered table
    /// is allowed to compress those preferences so it never needs a
    /// horizontal scrollbar. Labels and values truncate with an ellipsis.
    fn fitted_min_width(&self) -> f32 {
        match self {
            ColumnId::AvatarStats
            | ColumnId::Profile
            | ColumnId::CopyId
            | ColumnId::Ban
            | ColumnId::Unban
            | ColumnId::Invite => 42.0,
            ColumnId::Age18 => 30.0,
            _ => 36.0,
        }
    }

    fn sortable(self) -> bool {
        !matches!(
            self,
            ColumnId::AvatarStats
                | ColumnId::Profile
                | ColumnId::CopyId
                | ColumnId::Ban
                | ColumnId::Unban
                | ColumnId::Invite
        )
    }
}

/// Fit every visible column into `available_width` while preserving the
/// user's saved widths as relative preferences. Long values are truncated by
/// the cell renderer, so the roster stays entirely inside its panel rather
/// than introducing a second, horizontal scrolling direction.
fn fitted_column_widths(
    columns: &[ColumnId],
    preferred: &std::collections::HashMap<ColumnId, f32>,
    available_width: f32,
) -> Vec<f32> {
    if columns.is_empty() {
        return Vec::new();
    }

    let floors = columns
        .iter()
        .map(|column| column.fitted_min_width())
        .collect::<Vec<_>>();
    let floor_total = floors.iter().sum::<f32>();
    if available_width <= floor_total {
        let scale = (available_width / floor_total).max(0.0);
        return floors.into_iter().map(|width| width * scale).collect();
    }

    let flexible = columns
        .iter()
        .zip(&floors)
        .map(|(column, floor)| {
            preferred
                .get(column)
                .copied()
                .unwrap_or_else(|| column.initial_width())
                .max(*floor)
                - *floor
        })
        .collect::<Vec<_>>();
    let flexible_total = flexible.iter().sum::<f32>();
    let extra = available_width - floor_total;
    if flexible_total <= f32::EPSILON {
        let extra_per_column = extra / columns.len() as f32;
        return floors
            .into_iter()
            .map(|width| width + extra_per_column)
            .collect();
    }

    floors
        .into_iter()
        .zip(flexible)
        .map(|(floor, preference)| floor + extra * preference / flexible_total)
        .collect()
}

/// The flexible width held back for the columns that are not being
/// dragged, in points.
const COLUMN_FLEXIBLE_RESERVE: f32 = 0.5;

/// Advance a column-resize drag by one frame's pointer movement.
///
/// egui's `drag_delta` reports how far the pointer moved *this frame*, not
/// how far it has travelled since the drag began, so it has to be summed.
/// Adding it to the width captured when the drag started instead left the
/// column one frame's travel from where it began and collapsing back to
/// its starting width the moment the pointer paused, which is what made
/// dragging a divider look like the UI undoing the drag.
fn advance_column_drag(running_width: f32, frame_delta_x: f32, floor: f32) -> f32 {
    (running_width + frame_delta_x).max(floor)
}

/// Move the column at `from` so it sits immediately before the column that
/// was at `insert_before`, shifting the rest along.
///
/// This used to be a `swap`, which flung whichever column happened to be at
/// the destination back to where the dragged one came from. Dragging a
/// column somewhere should move that column and leave the others in order.
///
/// `insert_before` indexes the list as the user sees it, before anything
/// moves, and may be one past the end to mean "after the last column".
/// Returns `None` when the drag would not change the order.
fn reordered_columns(
    columns: &[ColumnId],
    from: usize,
    insert_before: usize,
) -> Option<Vec<ColumnId>> {
    if from >= columns.len() || insert_before > columns.len() {
        return None;
    }
    // Removing the dragged column first shifts every later position down.
    let target = if from < insert_before {
        insert_before - 1
    } else {
        insert_before
    };
    if target == from {
        return None;
    }
    let mut order = columns.to_vec();
    let column = order.remove(from);
    order.insert(target, column);
    Some(order)
}

/// Convert a width chosen in the rendered, fitted table back into the
/// stored preference that will reproduce it. The table has a fixed total
/// width, so enlarging one column necessarily takes flexible space from the
/// others. Applying the pointer delta directly to the stored preference is
/// incorrect whenever the table is compressed and makes a drag appear to
/// snap back on the following frame.
fn preference_for_fitted_width(
    columns: &[ColumnId],
    preferred: &std::collections::HashMap<ColumnId, f32>,
    available_width: f32,
    resized: ColumnId,
    desired_fitted_width: f32,
) -> f32 {
    let floor_total = columns.iter().map(ColumnId::fitted_min_width).sum::<f32>();
    let extra = (available_width - floor_total).max(0.0);
    let floor = resized.fitted_min_width();
    // The other columns keep at least half a pixel of flexible width, so
    // the divisor below can never reach zero. This has to be checked
    // before the clamp rather than inside it: `f32::clamp` panics when its
    // lower bound exceeds its upper one, and a table squeezed to within
    // half a pixel of its floors would do exactly that.
    let headroom = extra - COLUMN_FLEXIBLE_RESERVE;
    if headroom <= f32::EPSILON {
        return resized.min_width();
    }

    let other_flexible = columns
        .iter()
        .copied()
        .filter(|column| *column != resized)
        .map(|column| {
            preferred
                .get(&column)
                .copied()
                .unwrap_or_else(|| column.initial_width())
                .max(column.fitted_min_width())
                - column.fitted_min_width()
        })
        .sum::<f32>();
    if other_flexible <= f32::EPSILON {
        return preferred
            .get(&resized)
            .copied()
            .unwrap_or_else(|| resized.initial_width());
    }

    // Keep at least a sliver of flexible width for the other columns. Their
    // hard floors are already protected by `fitted_column_widths`.
    let target_flexible = (desired_fitted_width - floor).clamp(0.0, headroom);
    let resized_flexible = target_flexible * other_flexible / (extra - target_flexible);
    (floor + resized_flexible).max(resized.min_width())
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
struct UiPropsInfo {
    index: i32,
    width: i32,
}

/// Width of the settings column's controls, so checkboxes, drop-downs and
/// text fields line up down the page instead of each sitting wherever its
/// label ended.
const CONTROL_WIDTH: f32 = 260.0;

/// The range Celeste will apply as a UI scale, from either the slider or
/// Ctrl+Plus / Ctrl+Minus. egui's own keyboard zoom allows 0.2..=5.0;
/// below 50% the text stops being legible and above 400% the toolbar
/// alone is taller than most displays.
const UI_SCALE_MIN: f32 = 0.5;
const UI_SCALE_MAX: f32 = 4.0;

/// Scales are compared, not matched: egui rounds keyboard steps to one
/// decimal place and the value makes a round trip through settings.json.
const UI_SCALE_EPSILON: f32 = 0.001;

/// How long to wait for the scale to settle before writing it. Holding
/// Ctrl+Minus repeats at the OS key-repeat rate and each write rewrites
/// settings.json, so a burst becomes one save.
const UI_SCALE_SAVE_DELAY: std::time::Duration = std::time::Duration::from_millis(600);

/// What the avatar-stats window shows, snapshotted when it opens so it
/// doesn't hold a borrow of the player table.
#[derive(Debug, Clone)]
pub struct AvatarStatsView {
    player_name: String,
    avatar_name: Option<String>,
    info: Option<celeste_core::ui::AvatarBundleInfo>,
    note: Option<String>,
    /// Pre-rendered report block, built when the window opens so the
    /// button is a clipboard write and nothing else.
    evidence: Option<String>,
}

/// Every watched group a player is in, for the panel that shows them
/// all at once.
pub struct WatchedGroupsView {
    player_name: String,
    user_id: String,
    memberships: Vec<celeste_core::watched_membership::WatchedMembership>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchListKind {
    Users,
    Groups,
    Avatars,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NameResolutionTarget {
    WatchedUsers,
    WatchedGroups,
    WatchedAvatars,
    AutoBanGroups,
}

struct NameResolution {
    target: NameResolutionTarget,
    id: String,
    result: Result<String, String>,
    /// VRChat answered 404 rather than the request failing. Carried as a
    /// flag because the error reaches the window as display text, and a
    /// watched group is marked gone on the strength of this: a network
    /// blip must never look like a deleted group.
    not_found: bool,
}

impl WatchListKind {
    fn label(self) -> &'static str {
        match self {
            Self::Users => "Watched users",
            Self::Groups => "Watched groups",
            Self::Avatars => "Watched avatars",
        }
    }

    fn file_name(self) -> &'static str {
        match self {
            Self::Users => "watched_users.json",
            Self::Groups => "watched_groups.json",
            Self::Avatars => "watched_avatars.json",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Users => "usr_...",
            Self::Groups => "grp_...",
            Self::Avatars => "avtr_...",
        }
    }
}

struct PendingCacheCleanup {
    files: Vec<PathBuf>,
    bytes: u64,
    retention_days: i32,
}

#[derive(Clone)]
struct AvatarProviderChoice {
    url: String,
    enabled: bool,
}

/// How long recent frames took, kept for Help → Diagnostics.
///
/// Two measurements, because they point at different causes when the window
/// starts to lag after running for a long time:
/// - `cpu`: the time Celeste itself spent building and submitting a frame
///   (eframe's own figure, which leaves out waiting for the display). If
///   this climbs, Celeste is doing more work per frame than it used to.
/// - `moving_gaps`: the wall-clock time between frames while the mouse is
///   moving, which is when a frame is drawn as fast as the system allows.
///   If this climbs while `cpu` stays low, frames are being held up after
///   Celeste hands them over -- the graphics driver or GPU, not Celeste.
struct FrameStats {
    started: std::time::Instant,
    cpu: std::collections::VecDeque<f32>,
    moving_gaps: std::collections::VecDeque<f32>,
    last_frame: Option<std::time::Instant>,
}

impl FrameStats {
    /// About ten seconds of movement at 60 frames a second.
    const KEEP: usize = 600;

    fn new() -> Self {
        FrameStats {
            started: std::time::Instant::now(),
            cpu: std::collections::VecDeque::with_capacity(Self::KEEP),
            moving_gaps: std::collections::VecDeque::with_capacity(Self::KEEP),
            last_frame: None,
        }
    }

    fn push(list: &mut std::collections::VecDeque<f32>, seconds: f32) {
        if list.len() == Self::KEEP {
            list.pop_front();
        }
        list.push_back(seconds);
    }

    fn record(&mut self, ctx: &egui::Context, cpu_seconds: Option<f32>) {
        if let Some(seconds) = cpu_seconds {
            Self::push(&mut self.cpu, seconds);
        }
        let now = std::time::Instant::now();
        if let Some(last) = self.last_frame {
            if ctx.input(|input| input.pointer.is_moving()) {
                Self::push(&mut self.moving_gaps, (now - last).as_secs_f32());
            }
        }
        self.last_frame = Some(now);
    }

    /// "avg X ms, slowest Y ms (N frames)", or a note when there is nothing
    /// recorded yet.
    fn summary(list: &std::collections::VecDeque<f32>) -> String {
        if list.is_empty() {
            return "nothing recorded yet".to_string();
        }
        let average = list.iter().sum::<f32>() / list.len() as f32;
        let slowest = list.iter().copied().fold(0.0_f32, f32::max);
        format!(
            "average {:.1} ms, slowest {:.1} ms (last {} frames)",
            average * 1000.0,
            slowest * 1000.0,
            list.len()
        )
    }
}

/// This process's resident memory in bytes, the figure Task Manager and
/// `top` show. `None` if the system would not say.
fn current_process_memory() -> Option<u64> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
    let pid = sysinfo::get_current_pid().ok()?;
    let mut system = System::new().ok()?;
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_memory(),
    );
    system.process(pid).map(|process| process.memory())
}

/// What the window is drawing with, captured once when the renderer starts
/// so Help → Diagnostics can show it. The same details go to the log at
/// startup, but nobody filing a report should have to dig them out of it.
fn describe_graphics(cc: &eframe::CreationContext<'_>, preference: &str) -> String {
    let mut text = format!(
        "  Renderer setting: {preference} ({})\n",
        crate::platform::native_renderer_label(preference)
    );
    if let Some(render_state) = &cc.wgpu_render_state {
        let adapter = render_state.adapter.get_info();
        text.push_str(&format!(
            "  In use: wgpu, {:?} backend\n  Adapter: {} ({:?})\n  Driver: {} {}\n",
            adapter.backend,
            adapter.name,
            adapter.device_type,
            adapter.driver,
            adapter.driver_info,
        ));
    } else if let Some(gl) = &cc.gl {
        use eframe::glow::HasContext as _;
        // SAFETY: plain string queries on the OpenGL context eframe has just
        // created and made current on this thread for exactly this call.
        let (vendor, renderer, version) = unsafe {
            (
                gl.get_parameter_string(eframe::glow::VENDOR),
                gl.get_parameter_string(eframe::glow::RENDERER),
                gl.get_parameter_string(eframe::glow::VERSION),
            )
        };
        text.push_str(&format!(
            "  In use: OpenGL (Glow)\n  Adapter: {renderer} ({vendor})\n  Driver: OpenGL {version}\n"
        ));
    } else {
        text.push_str("  In use: unknown (the renderer did not report itself)\n");
    }
    text
}

/// Which saved login a reset would erase.
#[derive(Clone, Copy)]
enum ResetKind {
    Discord,
    VrChat,
}

/// Whether enough of a window's title bar is on some monitor to be seen and
/// dragged. Each is (x, y, width, height).
fn title_bar_is_reachable(window: (i32, i32, i32, i32), monitors: &[(i32, i32, i32, i32)]) -> bool {
    const GRAB: i32 = 80;
    monitors.iter().any(|&(x, y, width, height)| {
        let across = (window.0 + window.2).min(x + width) - window.0.max(x);
        across >= GRAB.min(window.2) && window.1 + 8 >= y && window.1 + 24 <= y + height
    })
}

pub struct CelesteApp {
    state: UiState,
    settings: Option<Arc<Settings>>,
    data_dir: PathBuf,
    staff_mode: bool,
    runtime_handle: tokio::runtime::Handle,
    /// The first-run setup wizard (vibe-coded notice, Discord bot token,
    /// VRChat login — see `crate::setup`). `None` once it's finished (or if
    /// there's no settings store to run it against at all), at which point
    /// `update()` renders the normal toolbar/tabs/table instead.
    wizard: Option<crate::setup::SetupWizard>,
    /// Settings-only page opened from setup's finish screen. It deliberately
    /// keeps the wizard alive and hides the normal toolbar/tabs/status UI.
    setup_settings_review: bool,
    tutorial_step: Option<usize>,
    /// Showing the chapter chooser rather than a step.
    tutorial_menu: bool,
    /// Settings asked to run the full setup wizard; handled where the
    /// wizard can be constructed.
    open_full_setup: bool,
    reset_confirm: Option<ResetKind>,
    /// The folder a move was asked for, until it is confirmed.
    move_confirm: Option<PathBuf>,
    /// A window size or position not saved yet, and since when.
    unsaved_window_bounds: Option<(Rectangle, std::time::Instant)>,
    window_position_checked: bool,
    /// Ignore the setup profile and show every chapter ("Show anyway").
    tutorial_show_all: bool,
    tutorial_layout: TutorialLayout,
    tutorial_demo: Option<TutorialDemo>,
    /// Optional local narration for the current guided-tour session. This
    /// is deliberately independent of moderation callout pause/routing:
    /// tour speech is opt-in, always local, and never sent to Discord.
    tutorial_narration: bool,
    tutorial_voice: String,
    /// Filter text for the tour's voice picker. It is intentionally not a
    /// setting: each popup starts useful instead of reviving an old search.
    tutorial_voice_search: String,
    tutorial_narrated_step: Option<usize>,
    tutorial_scenario_phase: Option<(usize, TutorialScenarioPhase)>,
    /// The live roster example normally collapses the guide so it cannot
    /// cover the rows it is demonstrating. This opt-out is scoped to one
    /// step and is only set when the user explicitly asks to see it.
    tutorial_revealed_example_guide: Option<usize>,
    tutorial_tts_notice: Option<String>,
    resume_tutorial_step: Option<usize>,
    tutorial_setup_had_discord: bool,
    /// The authenticated VRChat client, shared with `celeste-discord`'s
    /// command handlers via its `TypeMap` (see `celeste_discord::data`).
    /// `None` until a login succeeds — from the wizard this session, or an
    /// unattended background login using already-stored credentials.
    vrchat_slot: celeste_discord::data::SharedVrChatClient,
    /// See `celeste_discord::data::SharedHttp` — shared with the event
    /// listener's audit emitter so both see the same connection.
    discord_http: celeste_discord::data::SharedHttp,
    avatar_search: Arc<celeste_discord::avatar_search::AvatarSearch>,
    discord_config: Arc<celeste_discord::data::DiscordConfigStore>,
    health_reporter: Arc<celeste_discord::health::OpsHealthReporter>,
    voice_manager: Arc<songbird::Songbird>,
    process_controller: Arc<celeste_discord::data::ProcessController>,
    /// Set when a background VRChat login stopped to ask for a two-factor
    /// code; drained in `update` to open the code prompt.
    two_factor_tx:
        std::sync::mpsc::Sender<(Arc<celeste_vrchat::client::VrChatClient>, Vec<String>)>,
    two_factor_rx:
        std::sync::mpsc::Receiver<(Arc<celeste_vrchat::client::VrChatClient>, Vec<String>)>,
    celeste_data: Arc<celeste_core::data::CelesteData>,
    staff_list: Arc<celeste_core::staff_list::StaffList>,
    secret_staff_list: Arc<celeste_core::staff_list::StaffList>,
    moderation_tags: Arc<celeste_core::moderation_tags::ModerationTags>,
    watched_groups: Arc<celeste_core::watched_groups::WatchedGroups>,
    auto_ban_groups: Arc<celeste_core::auto_ban_groups::AutoBanGroups>,
    watched_users: Arc<celeste_core::watched_entities::WatchedEntities>,
    watched_avatars: Arc<celeste_core::watched_entities::WatchedEntities>,
    pronoun_lists: Arc<celeste_core::pronoun_lists::PronounLists>,
    tts: Arc<crate::tts::TtsService>,
    tts_route: Arc<crate::tts::TtsSinkAdapter>,
    managed_clients: Arc<celeste_vrchat::managed_clients::ManagedClientStore>,
    tab: Tab,
    /// Java uses `DO_NOTHING_ON_CLOSE` and asks before quitting
    /// (`ScarletUI.java:1281-1288`, `uiModalExit` at `:1391-1401`), so the
    /// window's X can't kill a live moderation session by accident. `true`
    /// while that prompt is up; `exit_confirmed` lets the second close
    /// request through.
    exit_prompt_open: bool,
    /// A window-attention request is outstanding and must be reset once the
    /// operator actually looks at Celeste.
    attention_requested: bool,
    exit_confirmed: bool,
    cli_input: String,
    settings_edit_buffers: std::collections::HashMap<String, String>,
    /// Current left-to-right order of the Instance tab's columns. Starts as
    /// `ColumnId::ALL` (matching `propstable`'s declared order) and can be
    /// changed by dragging a header, matching the original Swing
    /// `JTable`'s column-reordering behavior. NOTE: Java *does* persist the
    /// layout (`ScarletUI.java:1338-1372` writes each column's display
    /// index, width and enabled flag to `ui_instance_columns` every 10s and
    /// restores it at startup); this resets on restart. Tracked as B6 in
    /// AUDIT-2026-09-28.md — the claim that Java doesn't persist it was
    /// simply wrong.
    column_order: Vec<ColumnId>,
    column_widths: std::collections::HashMap<ColumnId, f32>,
    /// Active JTable-style header sort. `None` uses Java's default player
    /// order (present, advisory priority, join time).
    table_sort: Option<TableSort>,
    /// The audit cursor last read from settings, and when this window first
    /// saw that value. A successful poll always advances the cursor, so a
    /// cursor that stops changing means polling has stopped working. The
    /// cursor's own timestamp cannot tell you that: a legitimate catch-up
    /// after downtime leaves it hours behind while advancing perfectly.
    /// When this window first expected audit polling to be running, used
    /// only until the first successful poll gives a real measurement.
    audit_watch_started: Option<std::time::Instant>,
    /// A release newer than this build, once the launch check has answered.
    update_available: Option<crate::update_check::NewRelease>,
    /// Drained once in `update`. `None` when the check is disabled, has
    /// already answered, or found nothing.
    update_check_rx: Option<std::sync::mpsc::Receiver<crate::update_check::NewRelease>>,
    /// The Instance tab's roster filter: whatever is typed in the search
    /// box above the player table. Empty means every row is shown, which is
    /// why this is a filter applied at render time rather than anything
    /// stored on the roster — joins and leaves keep arriving while it is
    /// set, and they are matched against it as they land.
    player_search: String,
    /// Which instance `player_search` was typed against, so a filter cannot
    /// outlive the instance it was meant for and silently hide the people
    /// who just joined the next one.
    player_search_instance: Option<String>,
    /// Whether only a raid's accounts are listed. Reset with the search.
    raiders_only: bool,
    /// Last native window rectangle written to Java's `uiBounds` registry
    /// key. Keeping the previous value avoids rewriting registry.json on
    /// every immediate-mode frame when the window has not moved.
    last_window_bounds: Option<Rectangle>,
    /// Which sidebar category the Settings tab currently shows, matching
    /// the reference screenshots' left-hand category list (General/
    /// Moderation/Notifications/Discord/Integrations/System) instead of one
    /// long flat list of ~90 settings.
    settings_category: SettingCategory,
    /// The "Import Groups (URL)" prompt — Java asks for the URL with a
    /// modal input box; this is the same question as an egui window.
    settings_search: String,
    /// Filters the desktop TTS picker without affecting the saved voice.
    tts_voice_search: String,
    /// Filters the visibility manager's per-engine/per-voice checklist.
    tts_hidden_voice_search: String,
    /// The player whose avatar stats are being shown (port of
    /// `ScarletUI.infoStats`), and the pending Ban confirmation (port of the
    /// row's Ban action, which Java also confirms before acting).
    avatar_stats_open: Option<AvatarStatsView>,
    watched_groups_open: Option<WatchedGroupsView>,
    watch_list_open: Option<WatchListKind>,
    watch_list_input: String,
    watch_list_search: String,
    watch_list_notice: Option<String>,
    auto_ban_groups_open: bool,
    auto_ban_group_input: String,
    auto_ban_group_search: String,
    auto_ban_group_notice: Option<String>,
    name_resolution_rx: Option<std::sync::mpsc::Receiver<NameResolution>>,
    name_resolution_progress: Option<(NameResolutionTarget, usize, usize, usize)>,
    name_resolution_queue: std::collections::VecDeque<NameResolutionTarget>,
    background_name_resolution_started: bool,
    group_action_confirm: Option<(GroupAction, String, String)>,
    create_instance_open: bool,
    create_instance_form: CreateInstanceForm,
    create_instance_error: Option<String>,
    create_instance_rx: Option<std::sync::mpsc::Receiver<Result<CreatedInstance, String>>>,
    created_instance: Option<CreatedInstance>,
    import_groups_url_open: bool,
    import_groups_url: String,
    import_groups_rx: Option<(String, std::sync::mpsc::Receiver<Result<String, String>>)>,
    import_groups_file_rx: Option<std::sync::mpsc::Receiver<PendingGroupFileImport>>,
    cache_cleanup_confirm: Option<PendingCacheCleanup>,
    cache_cleanup_rx: Option<std::sync::mpsc::Receiver<celeste_core::cache_cleanup::CleanupReport>>,
    cache_cleanup_notice: Option<String>,
    settings_notice: Option<String>,
    legacy_import_result: Option<(bool, String)>,
    /// The archive being unpacked for an import.
    legacy_archive_job: Option<crate::archive_job::ArchiveJob>,
    ui_scale_open: bool,
    ui_scale_percent: f32,
    ui_scale: f32,
    // False until the stored scale has been pushed into egui once. After
    // that the context owns the value and `sync_ui_scale` reads it back,
    // so Ctrl+Plus / Ctrl+Minus / Ctrl+0 are not overwritten every frame.
    // The title last handed to the window manager. Sending one costs a
    // repaint whether or not the text changed, so it is only sent when it
    // actually differs.
    window_title_sent: Option<String>,
    ui_scale_applied: bool,
    // Set when the keyboard changed the scale, cleared when the change has
    // been written to settings.json.
    ui_scale_save_due: Option<std::time::Instant>,
    accent_open: bool,
    accent: egui::Color32,
    accent_edit: [u8; 3],
    avatar_providers_open: bool,
    avatar_provider_choices: Vec<AvatarProviderChoice>,
    avatar_provider_input: String,
    avatar_provider_error: Option<String>,
    clear_instance_confirm: bool,
    diagnostics_open: bool,
    /// The "Setup and permissions" page: the one explanation, always
    /// reachable rather than trapped in a wizard that runs once.
    setup_guide_open: bool,
    credits_open: bool,
    visual_style_installed: bool,
    /// egui ships a deliberately compact font set. System fallbacks fill in
    /// arrows used by Celeste and, on demand, scripts appearing in VRChat
    /// display names without bundling a large world font into every build.
    font_fallbacks_installed: bool,
    font_fallback_paths: Vec<PathBuf>,
    font_fallback_attempted_chars: std::collections::HashSet<char>,
    /// The roster revision the font scan last looked at. The scan walks
    /// every character of every row, so it only runs again once the roster
    /// has actually changed.
    font_fallback_scanned: Option<(u64, Option<String>, Option<u64>)>,
    started: std::time::Instant,
    /// Frame timings for Help → Diagnostics.
    frame_stats: FrameStats,
    /// Renderer, backend and adapter, filled in once the window exists.
    graphics_info: Option<String>,
    /// This process's memory use and when it was read. Reading it walks the
    /// process table, so the Diagnostics window refreshes it at most once a
    /// second rather than on every frame it is open.
    process_memory: Option<(std::time::Instant, Option<u64>)>,
    managed_client_edit: Option<celeste_vrchat::managed_clients::ManagedClientSlot>,
    /// The instance the slot had when editing began.
    managed_client_edit_location: String,
    managed_client_error: Option<String>,
    /// One throttled process-table snapshot shared by every enabled coverage
    /// slot. Disabled slots deliberately do not monitor the machine.
    managed_profile_pids: std::collections::HashMap<u32, Vec<u32>>,
    managed_profile_scan_at: Option<std::time::Instant>,
}

impl CelesteApp {
    /// `shared` carries the data objects every subsystem must agree on —
    /// the same `CelesteData`, watched lists and VRChat session the Discord
    /// commands and the ported event listener use. They are built once by
    /// the caller and handed in; this used to open its own copies here,
    /// which meant the GUI and the event listener would have been looking
    /// at two different in-memory views of the same files.
    pub fn new(context: CelesteAppContext) -> Self {
        let CelesteAppContext {
            state,
            shared,
            data_dir,
            runtime_handle,
            tts,
            tts_route,
            pronoun_lists,
            two_factor_tx,
            two_factor_rx,
            managed_clients,
        } = context;
        let celeste_data = shared.celeste_data.clone();
        let staff_list = shared.staff_list.clone();
        let secret_staff_list = shared.secret_staff_list.clone();
        let moderation_tags = shared.moderation_tags.clone();
        let watched_groups = shared.watched_groups.clone();
        let auto_ban_groups = shared.auto_ban_groups.clone();
        let watched_users = shared.watched_users.clone();
        let watched_avatars = shared.watched_avatars.clone();
        let vrchat_slot = shared.vrchat_client.clone();
        let discord_http = shared.http.clone();
        let avatar_search = shared.avatar_search.clone();
        let discord_config = shared.discord_config.clone();
        let health_reporter = shared.health_reporter.clone();
        let voice_manager = shared.voice_manager.clone();
        let process_controller = shared.process_controller.clone();
        let settings = Some(shared.settings.clone());
        let last_window_bounds = settings
            .as_ref()
            .and_then(|settings| settings.ui_bounds.get_or_null());
        let ui_scale = settings
            .as_ref()
            .and_then(|settings| settings.store.get_object::<f32>("ui_scale"))
            .unwrap_or(1.0)
            .clamp(UI_SCALE_MIN, UI_SCALE_MAX);
        let accent = settings
            .as_ref()
            .and_then(|settings| settings.store.get_object::<Vec<u8>>("ui_accent_color"))
            .filter(|rgb| rgb.len() == 3)
            .map(|rgb| egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]))
            // Java's `Swing.DEFAULT_ACCENT` is crimson; the port had its own blue.
            .unwrap_or(crate::theme::DEFAULT_ACCENT);
        let settings_notice = tts.engine_name().is_none().then(||
            "Local text-to-speech is unavailable because no supported speech engine was found. Install eSpeak NG/eSpeak, Speech Dispatcher, or Flite on Linux; use macOS 'say'; or ensure PowerShell is available on Windows. Discord voice TTS can still work when configured.".to_string()
        );
        let legacy_import_result = celeste_core::legacy_import::take_result(&data_dir);
        if let Some((_success, message)) = &legacy_import_result {
            state.append_cli_output(message.as_str());
        }

        let wizard = settings
            .as_ref()
            .map(|s| crate::setup::SetupWizard::new(s, runtime_handle.clone()));

        // If setup already ran in an earlier session, the wizard is
        // constructed already-`done` and won't render at all -- but Discord
        // still needs to connect with whatever token is already stored,
        // which is normally the wizard's own job when it finishes *this*
        // session (see the `JustFinished` handling in `update()`).
        let staff_mode = match (&wizard, &settings) {
            (Some(wizard), Some(settings)) if wizard.is_done() => {
                let token = wizard.stored_discord_token();
                let staff_mode = token.as_deref().map(str::trim).unwrap_or("").is_empty();

                // No interactive login happened this session (the wizard
                // was already done) -- attempt an unattended login with
                // whatever VRChat credentials are stored, so Discord
                // commands still get a working client. Matches Java's own
                // unattended-re-login behavior, minus stored-TOTP-secret
                // support (see `login_until_answered`'s docs).
                spawn_unattended_vrchat_login(
                    &runtime_handle,
                    vrchat_slot.clone(),
                    settings.clone(),
                    two_factor_tx.clone(),
                );

                runtime_handle.spawn(celeste_discord::client::connect_and_serve(
                    token,
                    celeste_discord::data::SharedState {
                        vrchat_client: vrchat_slot.clone(),
                        avatar_search: avatar_search.clone(),
                        http: discord_http.clone(),
                        discord_config: discord_config.clone(),
                        health_reporter: health_reporter.clone(),
                        voice_manager: voice_manager.clone(),
                        process_controller: process_controller.clone(),
                        celeste_data: celeste_data.clone(),
                        settings: settings.clone(),
                        staff_list: staff_list.clone(),
                        secret_staff_list: secret_staff_list.clone(),
                        moderation_tags: moderation_tags.clone(),
                        watched_groups: watched_groups.clone(),
                        auto_ban_groups: auto_ban_groups.clone(),
                        watched_users: watched_users.clone(),
                        watched_avatars: watched_avatars.clone(),
                    },
                ));
                staff_mode
            }
            // Unknown until the wizard finishes (or there's no settings
            // store to check at all); the window title updates once it does.
            _ => true,
        };

        // One request, at launch, and only when the setting allows it. The
        // result arrives on a channel so a slow or unreachable GitHub can
        // never hold up the window.
        let update_check_rx = settings
            .as_ref()
            .is_none_or(|settings| settings.update_check_on_launch.get())
            .then(|| {
                let (tx, rx) = std::sync::mpsc::channel();
                runtime_handle.spawn(async move {
                    if let Some(release) =
                        crate::update_check::check(celeste_core::identity::VERSION).await
                    {
                        let _ = tx.send(release);
                    }
                });
                rx
            });

        let (column_order, column_widths) = load_column_layout(settings.as_deref());
        let installed_tutorial_voices = celeste_core::tts_voices::installed();
        let tutorial_voice = settings
            .as_ref()
            .and_then(|settings| settings.store.get_object::<String>("tutorial_tts_voice"))
            .or_else(|| {
                settings.as_ref().and_then(|settings| {
                    let voice = settings.tts_voice_name.get();
                    (!voice.trim().is_empty()).then_some(voice)
                })
            })
            .and_then(|voice| {
                celeste_core::tts_voices::resolve_legacy(&voice, &installed_tutorial_voices)
            })
            .unwrap_or_default();

        CelesteApp {
            state,
            settings,
            data_dir,
            staff_mode,
            runtime_handle,
            wizard,
            setup_settings_review: false,
            tutorial_step: None,
            tutorial_menu: false,
            open_full_setup: false,
            reset_confirm: None,
            move_confirm: None,
            unsaved_window_bounds: None,
            window_position_checked: false,
            tutorial_show_all: false,
            tutorial_layout: TutorialLayout::default(),
            tutorial_demo: None,
            tutorial_narration: false,
            tutorial_voice,
            tutorial_voice_search: String::new(),
            tutorial_narrated_step: None,
            tutorial_scenario_phase: None,
            tutorial_revealed_example_guide: None,
            tutorial_tts_notice: None,
            resume_tutorial_step: None,
            tutorial_setup_had_discord: false,
            vrchat_slot,
            avatar_search,
            discord_http,
            discord_config,
            health_reporter,
            voice_manager,
            process_controller,
            two_factor_tx,
            two_factor_rx,
            celeste_data,
            staff_list,
            secret_staff_list,
            moderation_tags,
            watched_groups,
            auto_ban_groups,
            watched_users,
            watched_avatars,
            pronoun_lists,
            tts,
            tts_route,
            managed_clients,
            tab: Tab::Instance,
            exit_prompt_open: false,
            attention_requested: false,
            exit_confirmed: false,
            cli_input: String::new(),
            settings_edit_buffers: std::collections::HashMap::new(),
            column_order,
            column_widths,
            table_sort: None,
            audit_watch_started: None,
            update_available: None,
            update_check_rx,
            player_search: String::new(),
            player_search_instance: None,
            raiders_only: false,
            last_window_bounds,
            settings_category: SettingCategory::General,
            settings_search: String::new(),
            tts_voice_search: String::new(),
            tts_hidden_voice_search: String::new(),
            avatar_stats_open: None,
            watched_groups_open: None,
            watch_list_open: None,
            watch_list_input: String::new(),
            watch_list_search: String::new(),
            watch_list_notice: None,
            auto_ban_groups_open: false,
            auto_ban_group_input: String::new(),
            auto_ban_group_search: String::new(),
            auto_ban_group_notice: None,
            name_resolution_rx: None,
            name_resolution_progress: None,
            name_resolution_queue: std::collections::VecDeque::new(),
            background_name_resolution_started: false,
            group_action_confirm: None,
            create_instance_open: false,
            create_instance_form: CreateInstanceForm::default(),
            create_instance_error: None,
            create_instance_rx: None,
            created_instance: None,
            import_groups_url_open: false,
            import_groups_url: String::new(),
            import_groups_rx: None,
            import_groups_file_rx: None,
            cache_cleanup_confirm: None,
            cache_cleanup_rx: None,
            cache_cleanup_notice: None,
            settings_notice,
            legacy_import_result,
            legacy_archive_job: None,
            ui_scale_open: false,
            ui_scale_percent: ui_scale * 100.0,
            ui_scale,
            window_title_sent: None,
            ui_scale_applied: false,
            ui_scale_save_due: None,
            accent_open: false,
            accent,
            accent_edit: [accent.r(), accent.g(), accent.b()],
            avatar_providers_open: false,
            avatar_provider_choices: Vec::new(),
            avatar_provider_input: String::new(),
            avatar_provider_error: None,
            clear_instance_confirm: false,
            diagnostics_open: false,
            setup_guide_open: false,
            credits_open: false,
            visual_style_installed: false,
            font_fallbacks_installed: false,
            font_fallback_paths: Vec::new(),
            font_fallback_attempted_chars: std::collections::HashSet::new(),
            font_fallback_scanned: None,
            started: std::time::Instant::now(),
            frame_stats: FrameStats::new(),
            graphics_info: None,
            process_memory: None,
            managed_client_edit: None,
            managed_client_edit_location: String::new(),
            managed_client_error: None,
            managed_profile_pids: std::collections::HashMap::new(),
            managed_profile_scan_at: None,
        }
    }

    /// The title of a section, in the accent colour if that is wanted.
    fn section_title(&self, text: impl Into<String>) -> egui::RichText {
        let title = egui::RichText::new(text).strong();
        if self.settings.as_ref().is_some_and(|settings| settings.ui_accent_headers.get()) {
            // Raised, since an accent dark enough for a button is too dark
            // for text on a dark window.
            title.color(crate::theme::tint(self.accent, 0.25))
        } else {
            title
        }
    }

    fn install_visual_style(&mut self, ctx: &egui::Context) {
        if self.visual_style_installed {
            return;
        }
        let mut style = (*ctx.global_style()).clone();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 7.0);
        style.spacing.window_margin = egui::Margin::same(crate::theme::PANEL_PAD);
        style.visuals.panel_fill = crate::theme::INK;
        style.visuals.window_fill = crate::theme::PANEL;
        style.visuals.extreme_bg_color = crate::theme::WELL;
        style.visuals.faint_bg_color = crate::theme::PANEL;
        style.visuals.selection.bg_fill = self.accent.gamma_multiply(0.62);
        style.visuals.selection.stroke.color = crate::theme::TEXT;
        style.visuals.window_corner_radius = egui::CornerRadius::same(crate::theme::RADIUS_PANEL);
        style.visuals.menu_corner_radius = egui::CornerRadius::same(crate::theme::RADIUS_PANEL);
        for widget in [
            &mut style.visuals.widgets.noninteractive,
            &mut style.visuals.widgets.inactive,
            &mut style.visuals.widgets.hovered,
            &mut style.visuals.widgets.active,
            &mut style.visuals.widgets.open,
        ] {
            // Only things you can press are rounded; panels stay square.
            widget.corner_radius = egui::CornerRadius::same(crate::theme::RADIUS_CONTROL);
        }
        style.visuals.widgets.inactive.weak_bg_fill = crate::theme::RAISED;
        style.visuals.widgets.hovered.weak_bg_fill = crate::theme::RULE_STRONG;
        style.visuals.widgets.active.weak_bg_fill = self.accent.gamma_multiply(0.72);

        // Setting the fills above without also setting the text and border
        // colours leaves egui's defaults on top of them. Those defaults are
        // tuned for egui's own darker, desaturated widgets, so on the
        // saturated blue pressed/selected fill the label stayed a dim grey
        // and the border kept a bright stock outline -- which is what made a
        // pressed or selected control look wrong rather than merely
        // different. A fill and the text on it have to be chosen together.
        let text_default = crate::theme::TEXT;
        let text_emphasis = crate::theme::TEXT;
        let border_subtle = crate::theme::RULE;
        style.visuals.widgets.noninteractive.fg_stroke =
            egui::Stroke::new(1.0_f32, crate::theme::TEXT_DIM);
        style.visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, border_subtle);
        style.visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0_f32, text_default);
        style.visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, border_subtle);
        style.visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0_f32, text_emphasis);
        style.visuals.widgets.hovered.bg_stroke =
            egui::Stroke::new(1.0_f32, crate::theme::RULE_STRONG);
        // On the blue, text has to be near-white to stay readable, and the
        // border has to be a lighter blue rather than a grey outline.
        style.visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0_f32, text_emphasis);
        style.visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, self.accent);
        style.visuals.widgets.open.fg_stroke = egui::Stroke::new(1.0_f32, text_emphasis);
        style.visuals.widgets.open.bg_stroke = egui::Stroke::new(1.0_f32, border_subtle);
        // `selectable_value` (the tab bar, the settings sidebar, the
        // create-instance pickers) fills with `selection.bg_fill` and draws
        // its label with `selection.stroke`, so those two must agree with
        // each other for a selected tab to read as selected rather than
        // smudged.
        style.visuals.selection.stroke = egui::Stroke::new(1.0_f32, text_emphasis);

        ctx.set_global_style(style);
        self.visual_style_installed = true;
    }

    fn ensure_font_fallbacks(&mut self, ctx: &egui::Context) {
        if !self.font_fallbacks_installed {
            self.font_fallback_paths = base_system_font_paths();
            apply_font_fallbacks(ctx, &self.font_fallback_paths);
            self.font_fallbacks_installed = true;
            ctx.request_repaint();
            return;
        }

        // Only pay for large language fonts when live VRChat data actually
        // needs them. The ordinary fallback is under 2 MiB; a CJK font can
        // be around 20 MiB, which matters for an app expected to sit open
        // beside VRChat for days.
        //
        // This used to copy and walk the whole roster on every frame. A
        // roster that has not changed cannot need a font it did not need
        // last time, so the walk only happens after a change.
        let instance = self.state.instance();
        // Names on an open watch list arrive one by one as they are looked
        // up, so an open list is looked at again every other second.
        let list = (self.watch_list_open.is_some() || self.auto_ban_groups_open)
            .then(|| self.started.elapsed().as_secs() / 2);
        let scan = (self.state.roster_revision(), instance.as_ref().map(|instance| instance.location.clone()), list);
        if self.font_fallback_scanned.as_ref() == Some(&scan) {
            return;
        }
        self.font_fallback_scanned = Some(scan);
        let players = self.state.ordered_players();
        let mut characters = std::collections::BTreeSet::new();
        for player in &players {
            for text in [
                Some(player.name.as_str()),
                player.pronouns.as_deref(),
                player.avatar_name.as_deref(),
                player.advisory.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                characters.extend(text.chars().filter(|character| !character.is_control()));
            }
        }
        let mut names: Vec<String> = instance.and_then(|instance| instance.world_name).into_iter().collect();
        names.extend(self.state.group_name());
        if self.auto_ban_groups_open {
            names.extend(self.auto_ban_groups.get_all().into_iter().filter_map(|group| group.last_seen_name));
        }
        match self.watch_list_open {
            Some(WatchListKind::Groups) => {
                names.extend(self.watched_groups.get_all().into_iter().flat_map(|group| [group.last_seen_name, group.message]).flatten());
            }
            Some(WatchListKind::Users) => {
                names.extend(self.watched_users.get_all().into_iter().flat_map(|user| [user.last_seen_name, user.message]).flatten());
            }
            Some(WatchListKind::Avatars) => {
                names.extend(self.watched_avatars.get_all().into_iter().flat_map(|avatar| [avatar.last_seen_name, avatar.message]).flatten());
            }
            None => {}
        }
        characters.extend(names.iter().flat_map(|name| name.chars()).filter(|character| !character.is_control()));
        characters.retain(|character| {
            !self.font_fallback_attempted_chars.contains(character)
                && !ctx.fonts_mut(|fonts| {
                    fonts.has_glyph(
                        &egui::FontId::proportional(crate::theme::TEXT_BODY),
                        *character,
                    )
                })
        });
        if characters.is_empty() {
            return;
        }

        self.font_fallback_attempted_chars
            .extend(characters.iter().copied());
        let mut changed = false;
        for path in system_font_paths_for(&characters) {
            if !self.font_fallback_paths.contains(&path) {
                tracing::info!(path = %path.display(), "Adding a system font fallback for VRChat text");
                self.font_fallback_paths.push(path);
                changed = true;
            }
        }
        if changed {
            apply_font_fallbacks(ctx, &self.font_fallback_paths);
            ctx.request_repaint();
        }
    }

    /// Shared visual primitives. Keeping these here prevents each newly
    /// ported screen from inventing its own shade, border and corner radius.
    fn card_frame() -> egui::Frame {
        egui::Frame::NONE
            .fill(crate::theme::PANEL)
            .stroke(egui::Stroke::new(1.0_f32, crate::theme::RULE))
            .corner_radius(egui::CornerRadius::same(crate::theme::RADIUS_PANEL))
            .inner_margin(egui::Margin::same(crate::theme::PANEL_PAD))
    }

    fn inset_frame() -> egui::Frame {
        egui::Frame::NONE
            .fill(crate::theme::WELL)
            .stroke(egui::Stroke::new(1.0_f32, crate::theme::RULE))
            .corner_radius(egui::CornerRadius::same(crate::theme::RADIUS_PANEL))
            .inner_margin(egui::Margin::same(crate::theme::PANEL_PAD))
    }

    /// Shows a window as tall as what is in it, scrolling rather than
    /// running off a small screen (or a large text size) and taking its
    /// buttons with it.
    fn show_fitted(ctx: &egui::Context, window: egui::Window<'_>, contents: impl FnOnce(&mut egui::Ui)) {
        window.show(ctx, |ui| {
            // The title bar, and a margin above and below.
            let height = (ctx.content_rect().height() - 110.0).max(120.0);
            egui::ScrollArea::vertical().max_height(height).show(ui, contents);
        });
    }

    fn primary_button(&self, label: impl Into<egui::WidgetText>) -> egui::Button<'_> {
        egui::Button::new(label)
            .fill(self.accent.gamma_multiply(0.78))
            .stroke(egui::Stroke::new(1.0_f32, self.accent))
    }

    /// The window title.
    ///
    /// Was "KozyBlake/Celeste <version> — Fork by KozyBlake — Windows &
    /// Linux", which is Scarlet-era framing: it described the project's
    /// relationship to its upstream rather than telling the operator
    /// anything about what they are looking at.
    ///
    /// Now it names the group being watched, which on a second monitor is
    /// the one question the title can usefully answer. The group comes from
    /// the `vrchat_group_id` setting and is resolved at runtime, so
    /// switching groups retitles the window on the next frame — nothing
    /// here is fixed at build time. Before a group is configured, or while
    /// its name is still resolving, it falls back to the name and version
    /// alone. Staff mode keeps its marker either way.
    fn window_title(&self) -> String {
        let base = if self.staff_mode {
            format!(
                "{} {} (staff mode)",
                celeste_core::identity::NAME,
                celeste_core::identity::VERSION
            )
        } else {
            format!(
                "{} {}",
                celeste_core::identity::NAME,
                celeste_core::identity::VERSION
            )
        };
        match self.state.group_name() {
            Some(group) if !group.trim().is_empty() => {
                format!("{base} \u{2014} {group}")
            }
            _ => base,
        }
    }

    fn persist_window_bounds(&mut self, ctx: &egui::Context) {
        if ctx.input(|input| input.viewport().minimized == Some(true)) {
            return;
        }
        let Some(bounds) = ctx.input(|input| {
            let viewport = input.viewport();
            let outer = viewport.outer_rect?;
            let inner = viewport.inner_rect?;
            Some(Rectangle {
                x: outer.min.x.round() as i32,
                y: outer.min.y.round() as i32,
                // ViewportBuilder accepts an inner size. Persisting the
                // inner dimensions prevents the decoration border from
                // being added again on every restart.
                width: inner.width().round() as i32,
                height: inner.height().round() as i32,
            })
        }) else {
            return;
        };
        if bounds.width <= 0 || bounds.height <= 0 || self.last_window_bounds == Some(bounds) {
            return;
        }
        // Dragging changes this many times a second, and a save waits for
        // the disk. Save once it has stayed put.
        let since = match self.unsaved_window_bounds {
            Some((unsaved, since)) if unsaved == bounds => since,
            _ => std::time::Instant::now(),
        };
        self.unsaved_window_bounds = Some((bounds, since));
        if since.elapsed() >= std::time::Duration::from_secs(1) {
            self.save_window_bounds();
        }
    }

    fn save_window_bounds(&mut self) {
        let Some((bounds, _)) = self.unsaved_window_bounds.take() else { return };
        if let Some(settings) = &self.settings {
            settings.ui_bounds.set(Some(bounds));
            self.last_window_bounds = Some(bounds);
        }
    }

    /// Brings the window back if the monitor it was last on is gone.
    fn rescue_window(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if self.window_position_checked {
            return;
        }
        let Some(window) = frame.winit_window() else { return };
        // Windows parks minimised windows far off-screen.
        if window.is_minimized() == Some(true) {
            return;
        }
        self.window_position_checked = true;
        // Wayland doesn't say, and places windows itself.
        let Ok(position) = window.outer_position() else { return };
        let size = window.outer_size();
        let monitors: Vec<_> = window
            .available_monitors()
            .map(|monitor| {
                let (at, size) = (monitor.position(), monitor.size());
                (at.x, at.y, size.width as i32, size.height as i32)
            })
            .collect();
        let bounds = (position.x, position.y, size.width as i32, size.height as i32);
        if let Some(&(x, y, ..)) = monitors.first().filter(|_| !title_bar_is_reachable(bounds, &monitors)) {
            tracing::info!("The saved window position isn't on any monitor; moving the window back");
            let scale = ctx.pixels_per_point();
            let position = egui::pos2((x + 100) as f32 / scale, (y + 100) as f32 / scale);
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(position));
        }
    }

    fn save_column_layout(&self) {
        let Some(settings) = &self.settings else {
            return;
        };
        let layout = ColumnId::ALL
            .into_iter()
            .map(|column| {
                let index = self
                    .column_order
                    .iter()
                    .position(|visible| *visible == column)
                    .map_or(-1, |index| index as i32);
                let width = self
                    .column_widths
                    .get(&column)
                    .copied()
                    .unwrap_or_else(|| column.initial_width())
                    .round() as i32;
                (column.id().to_string(), UiPropsInfo { index, width })
            })
            .collect::<std::collections::HashMap<_, _>>();
        settings.store.set_object("ui_instance_columns", &layout);
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let header = ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new(celeste_core::identity::NAME)
                        .strong()
                        .size(crate::theme::TEXT_HEADING),
                );
                ui.label(
                    egui::RichText::new(format!(
                        "Version {}  |  Windows & Linux",
                        celeste_core::identity::VERSION
                    ))
                    .small()
                    .weak(),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let status = self.state.connection_status();
                let signed_in = status.contains("signed in as");
                let colour = if signed_in {
                    crate::theme::OK
                } else {
                    crate::theme::WARN
                };
                let label = if status.is_empty() {
                    "VRChat: connecting"
                } else {
                    &status
                };
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgba_unmultiplied(
                        colour.r(),
                        colour.g(),
                        colour.b(),
                        28,
                    ))
                    .corner_radius(egui::CornerRadius::same(crate::theme::RADIUS_PANEL))
                    .inner_margin(egui::Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.colored_label(colour, label);
                    });
            });
        });
        self.tutorial_layout.header = Some(header.response.rect);

        ui.add_space(9.0);
        ui.separator();
        ui.add_space(3.0);
        let controls = ui.horizontal_wrapped(|ui| {
            let tabs = egui::Frame::NONE
                .fill(crate::theme::WELL)
                .corner_radius(egui::CornerRadius::same(crate::theme::RADIUS_PANEL))
                .inner_margin(egui::Margin::same(crate::theme::GAP_TIGHT as i8))
                .show(ui, |ui| self.tab_bar(ui));
            self.tutorial_layout.tab_bar = Some(tabs.response.rect);
            ui.separator();

            if ui
                .add(self.primary_button(egui::RichText::new("+ Create instance").strong()))
                .clicked()
            {
                self.create_instance_open = true;
                self.create_instance_error = None;
            }

            ui.menu_button("Import groups", |ui| {
                if ui.button("From URL...").clicked() {
                    self.import_groups_url_open = true;
                    self.import_groups_url.clear();
                    ui.close();
                }
                if ui.button("From file...").clicked() {
                    self.import_groups_from_file();
                    ui.close();
                }
            });

            ui.menu_button("Tools", |ui| {
                if ui
                    .button("Open data folder")
                    .on_hover_text("Open the KozyBlake/Celeste data directory")
                    .clicked()
                {
                    if let Err(err) = open::that(&self.data_dir) {
                        self.state
                            .append_cli_output(format!("Could not open data folder: {err}"));
                    }
                    ui.close();
                }
                if ui.button("Sync Discord").clicked() {
                    self.sync_discord_commands();
                    ui.close();
                }
                ui.separator();
                for (label, kind) in [
                    ("Watched users...", WatchListKind::Users),
                    ("Watched groups...", WatchListKind::Groups),
                    ("Watched avatars...", WatchListKind::Avatars),
                ] {
                    if ui.button(label).clicked() {
                        self.auto_ban_groups_open = false;
                        self.watch_list_open = Some(kind);
                        self.watch_list_input.clear();
                        self.watch_list_search.clear();
                        self.watch_list_notice = None;
                        ui.close();
                    }
                }
                if ui.button("Automatic ban groups...").clicked() {
                    self.watch_list_open = None;
                    self.auto_ban_groups_open = true;
                    self.auto_ban_group_search.clear();
                    self.auto_ban_group_notice = None;
                    ui.close();
                }
                ui.separator();
                if ui.button("Clear current instance").clicked() {
                    self.clear_instance_confirm = true;
                    ui.close();
                }
            });
            ui.separator();

            let tts_on = self.state.tts_enabled();
            let voice_colour = if tts_on {
                crate::theme::OK
            } else {
                ui.visuals().weak_text_color()
            };
            let button = egui::Button::new(
                egui::RichText::new(if tts_on { "Voice: On" } else { "Voice: Off" })
                    .color(voice_colour),
            );
            if ui.add(button).clicked() {
                self.state.set_tts_enabled(!tts_on);
                self.tts.set_paused(tts_on);
            }
            if ui
                .button("Skip voice")
                .on_hover_text("Skip the current TTS announcement")
                .clicked()
            {
                // Routed, not local-only: with announcements going to
                // Discord there is nothing playing on this machine to kill.
                self.state.append_cli_output(if self.tts_route.skip() {
                    "Skipped the current TTS announcement."
                } else {
                    "No TTS announcement is currently playing."
                });
            }
            ui.separator();

            ui.menu_button("View", |ui| {
                let mut show_cli = self.cli_tab_visible();
                if ui.checkbox(&mut show_cli, "Show CLI tab").changed() {
                    if let Some(settings) = &self.settings {
                        settings.show_cli_tab.set(Some(show_cli), "ui-view-menu");
                    }
                    if show_cli {
                        self.tab = Tab::Cli;
                    } else if self.tab == Tab::Cli {
                        self.tab = Tab::Instance;
                    }
                }
            });

            let help = ui.menu_button("Help", |ui| {
                let resume_at = self.tutorial_resume_step();
                if ui
                    .button(if resume_at.is_some() {
                        "Resume guided tour"
                    } else {
                        "Guided tour"
                    })
                    .clicked()
                {
                    self.start_tutorial(ui.ctx(), resume_at.unwrap_or(0));
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                    ui.close();
                }
                if resume_at.is_some() && ui.button("Start tour over").clicked() {
                    if let Some(settings) = &self.settings {
                        settings.tutorial_progress_step.set(Some(-1), "guided-tour");
                    }
                    self.start_tutorial(ui.ctx(), 0);
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                    ui.close();
                }
                if ui.button("Tour chapters…").clicked() {
                    self.stop_tutorial_narration();
                    self.tutorial_step = None;
                    self.tutorial_menu = true;
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                    ui.close();
                }
                if ui.button("Setup and permissions").clicked() {
                    self.setup_guide_open = true;
                    ui.close();
                }
                if ui.button("Diagnostics").clicked() {
                    self.diagnostics_open = true;
                    ui.close();
                }
                if ui.button("Credits / About Celeste").clicked() {
                    self.credits_open = true;
                    ui.close();
                }
                ui.separator();
                for (label, url) in [
                    ("GitHub repository", celeste_core::identity::GITHUB_URL),
                    ("License", celeste_core::identity::LICENSE_URL),
                    ("Community API docs", "https://vrchat.community/"),
                    ("VRChat Terms of Service", "https://hello.vrchat.com/legal"),
                    (
                        "VRChat Privacy Policy",
                        "https://hello.vrchat.com/privacy#7",
                    ),
                    (
                        "VRChat Community Guidelines",
                        "https://hello.vrchat.com/community-guidelines",
                    ),
                ] {
                    if ui.button(label).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                        ui.close();
                    }
                }
            });
            self.tutorial_layout.help = Some(help.response.rect);
        });
        self.tutorial_layout.toolbar_controls = Some(controls.response.rect);
    }

    /// Port of `ScarletUI.discordUpdateCommandList` ->
    /// `ScarletDiscordJDA.updateCommandList`. The gateway publishes its HTTP
    /// handle into `SharedHttp`, so the desktop action can perform the same
    /// global command reconciliation without owning serenity's `Context`.
    fn sync_discord_commands(&self) {
        let http = self.discord_http.clone();
        let state = self.state.clone();
        state.append_cli_output("Sync Discord: pushing the current command list...");
        self.runtime_handle.spawn(async move {
            let http = http.read().await.clone();
            let Some(http) = http else {
                state.append_cli_output("Sync Discord failed: the Discord bot is not connected.");
                return;
            };
            match celeste_discord::commands::register_global_commands_http(&http).await {
                Ok(count) => state.append_cli_output(format!(
                    "Sync Discord complete: registered {count} global commands."
                )),
                Err(error) => state.append_cli_output(format!("Sync Discord failed: {error}")),
            }
        });
    }

    /// Whether the CLI tab is shown, per `ui_show_cli_tab`. Java's View menu
    /// toggles this live (`ScarletUI.setCliTabVisible`, `:1374-1385`); the
    /// setting existed here but nothing read it, so the toggle did nothing.
    fn cli_tab_visible(&self) -> bool {
        self.settings
            .as_ref()
            .is_none_or(|settings| settings.show_cli_tab.get())
    }

    /// Asks the window manager for attention, and chimes, when Celeste
    /// raises a prompt that the operator is not looking at.
    ///
    /// Gated on focus, which is what makes it safe to call from anywhere: a
    /// dialog the operator opened themselves arrives with Celeste focused
    /// and stays silent. Only something Celeste raised on its own -- a
    /// close request from the taskbar, a two-factor code it cannot proceed
    /// without -- reaches the chime.
    fn request_attention(&mut self, ctx: &egui::Context, message: &str) {
        if ctx.input(|input| input.viewport().focused).unwrap_or(true) {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
            egui::UserAttentionType::Critical,
        ));
        self.attention_requested = true;
        crate::platform::desktop_notification("Celeste needs you", message);
        // Chime first, then the line: the service plays serially, so this
        // lands as an alert followed by what it was about, the same shape
        // as the nuisance-rank callout.
        if let Some(settings) = self.settings.as_ref() {
            self.tts.set_volume(settings.tts_volume_percent.get());
            if let Err(error) = self.tts.submit_attention_alert() {
                tracing::debug!("Attention chime: {error}");
            }
            // Spoken even when callouts are paused: pausing silences
            // moderation chatter, not a question Celeste is blocked on.
            if let Err(error) = self
                .tts
                .submit_accessibility(message, settings.tts_voice_name.get())
            {
                tracing::debug!("Attention speech: {error}");
            }
        }
    }

    /// Stops the taskbar flashing once Celeste is looked at.
    fn clear_attention(&mut self, ctx: &egui::Context) {
        if !self.attention_requested {
            return;
        }
        if ctx.input(|input| input.viewport().focused).unwrap_or(true) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Reset,
            ));
            self.attention_requested = false;
        }
    }

    /// Port of `ScarletUI`'s `DO_NOTHING_ON_CLOSE` + `uiModalExit`
    /// (`:1281-1288`, `:1391-1401`). eframe's equivalent is to cancel the
    /// close, ask, and only then let a second close request through — so the
    /// X can't end a live session by accident, and shutdown is ordered
    /// rather than a kill.
    ///
    /// Called from `logic`, not
    /// while drawing: closing Celeste from the taskbar while it is minimised
    /// is the case the chime and spoken prompt exist for, and eframe runs
    /// only `logic` for a minimised window.
    fn intercept_close_request(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.exit_confirmed {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.exit_prompt_open = true;
            self.request_attention(ctx, "Celeste is asking whether to quit.");
        }
    }

    fn exit_confirm_window(&mut self, ctx: &egui::Context) {
        if !self.exit_prompt_open {
            return;
        }
        let mut quit = false;
        let mut stay = false;
        Self::show_fitted(ctx, egui::Window::new("Confirm exit")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]), |ui| {
                ui.label("Are you sure you want to quit?");
                // A session with people still in the instance is the case
                // this prompt is really for; say so rather than making the
                // user remember.
                let (present, _, _) = self.state.status_counts();
                if present > 0 {
                    ui.add_space(4.0);
                    ui.weak(format!(
                        "{present} player{} still in the instance.",
                        if present == 1 { "" } else { "s" }
                    ));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Quit").clicked() {
                        quit = true;
                    }
                    if ui.button("Cancel").clicked() {
                        stay = true;
                    }
                });
            });
        if quit {
            self.exit_prompt_open = false;
            self.exit_confirmed = true;
            self.shutdown();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if stay {
            self.exit_prompt_open = false;
        }
    }

    /// Java's `scarlet.stop()` (`Scarlet.java:945-947`): flush what an
    /// orderly exit must not lose before the process goes away. The
    /// high-cardinality stores write through, while global.json/live.json
    /// retain Java's dirty-tracked behavior and require this explicit save.
    fn shutdown(&mut self) {
        self.flush_pending_setting_edits();
        self.save_window_bounds();
        if self.ui_scale_save_due.take().is_some() {
            self.persist_ui_scale();
        }
        if let Some(settings) = self.settings.as_ref() {
            settings.store.save();
        }
        self.celeste_data.save_all();
        tracing::info!("Celeste is shutting down");
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        let show_cli = self.cli_tab_visible();
        // Java hides the tab and falls back to the first one rather than
        // leaving a selected-but-invisible tab behind.
        // Same reason as the category switch: leaving the tab stops the
        // fields being drawn, with no focus-loss event.
        let leaving_settings = self.tab == Tab::Settings;
        if !show_cli && self.tab == Tab::Cli {
            self.tab = Tab::Instance;
        }
        let tabs = [
            (Tab::Instance, "Instance"),
            (Tab::Clients, "Clients"),
            (Tab::Settings, "Settings"),
            (Tab::Cli, "CLI"),
        ];
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (tab, label) in tabs {
                if tab == Tab::Cli && !show_cli {
                    continue;
                }
                let selected = self.tab == tab;
                let text = if selected {
                    egui::RichText::new(label)
                        .strong()
                        .color(crate::theme::TEXT)
                } else {
                    egui::RichText::new(label)
                };
                let response = ui.add_sized(
                    [82.0, 30.0],
                    egui::Button::new(text)
                        .fill(if selected {
                            self.accent.gamma_multiply(0.62)
                        } else {
                            egui::Color32::TRANSPARENT
                        })
                        .stroke(egui::Stroke::NONE),
                );
                if response.clicked() {
                    if leaving_settings && tab != Tab::Settings {
                        // Leaving the tab stops the settings fields being
                        // drawn, and egui delivers no focus-loss event for
                        // a widget that simply stops existing -- so a
                        // half-typed value would be discarded.
                        self.flush_pending_setting_edits();
                    }
                    self.tab = tab;
                }
            }
        });
    }

    /// A single-line cell: clipped to the column with the full value on
    /// hover, so a long id or avatar name can't make the row taller.
    fn text_cell(ui: &mut egui::Ui, text: &str) {
        let response = ui.add(egui::Label::new(text).truncate().show_tooltip_when_elided(false));
        if !text.is_empty() {
            response.on_hover_text(text);
        }
    }

    /// A performance rating in its own colour, whatever the row's is: a green
    /// row used to make a "VeryPoor" look like a good thing.
    fn rating_text(ui: &egui::Ui, rating: &str) -> egui::RichText {
        egui::RichText::new(rating).color(crate::theme::performance_rating(rating).unwrap_or(ui.visuals().text_color()))
    }

    /// A time, short enough to be read in a narrow column: the date only
    /// when it isn't today's, and all of it on hover.
    fn time_cell(ui: &mut egui::Ui, before: &str, at: Option<chrono::NaiveDateTime>) {
        let Some(at) = at else { return Self::text_cell(ui, "") };
        let today = at.date() == chrono::Local::now().date_naive();
        let short = format!("{before}{}", at.format(if today { "%H:%M:%S" } else { "%b %-d %H:%M" }));
        ui.add(egui::Label::new(short).truncate().show_tooltip_when_elided(false))
            .on_hover_text(format!("{before}{}", at.format("%Y-%m-%d %H:%M:%S")));
    }

    /// Table actions need much less horizontal padding than normal toolbar
    /// buttons, especially after the columns compress with the window.
    fn table_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
        ui.scope(|ui| {
            ui.spacing_mut().button_padding.x = 2.0;
            ui.add_sized(
                [ui.available_width(), 22.0],
                egui::Button::new(egui::RichText::new(label).small()),
            )
        })
        .inner
    }

    /// Renders one player's value for `column` into the current cell.
    /// Split out from `instance_tab` so the drag-to-reorder header can
    /// change which column an index maps to without duplicating the
    /// per-column render logic.
    fn render_cell(
        &mut self,
        ui: &mut egui::Ui,
        player: &celeste_core::ui::ConnectedPlayer,
        column: ColumnId,
        display_state: &UiState,
        external_actions_enabled: bool,
    ) {
        match column {
            ColumnId::Name => {
                Self::text_cell(ui, &player.name);
            }
            ColumnId::Id => {
                Self::text_cell(ui, &player.id);
            }
            ColumnId::Pronouns => {
                Self::text_cell(ui, player.pronouns.as_deref().unwrap_or(""));
            }
            ColumnId::Avatar => {
                Self::text_cell(ui, player.avatar_name.as_deref().unwrap_or(""));
            }
            ColumnId::Performance => {
                if let Some(rating) = player.avatar_info.as_ref().and_then(|info| info.performance_rating.as_deref()) {
                    ui.add(egui::Label::new(Self::rating_text(ui, rating)).truncate());
                }
            }
            ColumnId::AvatarStats => {
                if Self::table_button(ui, "View").clicked() {
                    let location = display_state.instance().map(|instance| instance.location);
                    self.avatar_stats_open = Some(AvatarStatsView {
                        player_name: player.name.clone(),
                        avatar_name: player.avatar_name.clone(),
                        info: player.avatar_info.clone(),
                        note: player.avatar_info_note.clone(),
                        evidence: celeste_core::report_evidence::has_avatar_evidence(player).then(
                            || celeste_core::report_evidence::render(player, location.as_deref()),
                        ),
                    });
                }
            }
            ColumnId::WatchedGroups => {
                let total = player.watched_memberships.len();
                if total == 0 {
                    Self::text_cell(ui, "");
                } else {
                    // The count is the signal moderators act on; the
                    // button is how they see which ones.
                    let worst = player
                        .watched_memberships
                        .iter()
                        .any(|m| m.kind == "MALICIOUS" || m.critical);
                    let label = if worst {
                        format!("⚠ {total}")
                    } else {
                        total.to_string()
                    };
                    if Self::table_button(ui, &label).clicked() {
                        self.watched_groups_open = Some(WatchedGroupsView {
                            player_name: player.name.clone(),
                            user_id: player.id.clone(),
                            memberships: player.watched_memberships.clone(),
                        });
                    }
                }
            }
            ColumnId::AccAge => {
                let age = player
                    .account_age
                    .map(format_account_age)
                    .unwrap_or_default();
                Self::text_cell(ui, &age);
            }
            ColumnId::Joined => {
                Self::time_cell(ui, "", Some(player.joined));
            }
            ColumnId::Left => {
                Self::time_cell(ui, if player.kicked { "Kicked " } else { "" }, player.left);
            }
            ColumnId::Advisory => {
                Self::text_cell(ui, player.advisory.as_deref().unwrap_or(""));
            }
            ColumnId::Age18 => {
                Self::text_cell(ui, player.age_verification_status.as_deref().unwrap_or(""));
            }
            ColumnId::Rank => {
                let color = player
                    .trust_rank
                    .color_rgb()
                    .map(|(r, g, b)| egui::Color32::from_rgb(r, g, b))
                    .unwrap_or(egui::Color32::GRAY);
                ui.add(
                    egui::Label::new(egui::RichText::new(player.trust_rank.label()).color(color))
                        .truncate(),
                );
            }
            ColumnId::Profile => {
                let response = ui
                    .add_enabled_ui(external_actions_enabled, |ui| {
                        Self::table_button(ui, "Open")
                    })
                    .inner
                    .on_disabled_hover_text("Disabled for temporary tutorial data");
                if response.clicked() {
                    ui.ctx().open_url(egui::OpenUrl::same_tab(format!(
                        "https://vrchat.com/home/user/{}",
                        player.id
                    )));
                }
            }
            ColumnId::CopyId => {
                if Self::table_button(ui, "Copy").clicked() {
                    ui.ctx().copy_text(player.id.clone());
                }
            }
            ColumnId::Ban => {
                let response = ui
                    .add_enabled_ui(external_actions_enabled, |ui| Self::table_button(ui, "Ban"))
                    .inner
                    .on_disabled_hover_text("Disabled for temporary tutorial data");
                if response.clicked() {
                    // Java confirms before banning from the table; so does
                    // this, because a stray click in a row list is easy.
                    self.group_action_confirm =
                        Some((GroupAction::Ban, player.id.clone(), player.name.clone()));
                }
            }
            ColumnId::Unban => {
                let response = ui
                    .add_enabled_ui(external_actions_enabled, |ui| {
                        Self::table_button(ui, "Unban")
                    })
                    .inner
                    .on_disabled_hover_text("Disabled for temporary tutorial data");
                if response.clicked() {
                    self.group_action_confirm =
                        Some((GroupAction::Unban, player.id.clone(), player.name.clone()));
                }
            }
            ColumnId::Invite => {
                let response = ui
                    .add_enabled_ui(external_actions_enabled, |ui| {
                        Self::table_button(ui, "Invite")
                    })
                    .inner
                    .on_disabled_hover_text("Disabled for temporary tutorial data");
                if response.clicked() {
                    let confirm = self
                        .settings
                        .as_ref()
                        .is_some_and(|settings| settings.confirm_group_invite.get());
                    if confirm {
                        self.group_action_confirm =
                            Some((GroupAction::Invite, player.id.clone(), player.name.clone()));
                    } else {
                        self.spawn_group_action(player.id.clone(), player.name.clone(), GroupAction::Invite);
                    }
                }
            }
        }
    }

    /// One heading of the Instance table. The whole cell is the heading:
    /// left-click sorts, right-click opens the column menu, and dragging
    /// carries the column to a new place (the payload is its `index`).
    ///
    /// This was egui's `dnd_drag_source`, whose drag-only handle sits on top
    /// of its contents and swallowed every click, so sorting and the menu
    /// never worked.
    fn column_heading(
        ui: &mut egui::Ui,
        index: usize,
        column: ColumnId,
        active_sort: Option<TableSort>,
    ) -> egui::Response {
        let cell = ui.max_rect();
        let marker = match active_sort {
            Some(TableSort {
                column: sorted,
                ascending: true,
            }) if sorted == column => " [asc]",
            Some(TableSort {
                column: sorted,
                ascending: false,
            }) if sorted == column => " [desc]",
            _ => "",
        };
        let heading = egui::RichText::new(format!("{}{marker}", column.label()))
            .strong()
            .color(crate::theme::TEXT_DIM);
        ui.add(
            egui::Label::new(heading.clone())
                .truncate()
                .selectable(false)
                .sense(egui::Sense::hover()),
        );
        let header_id = egui::Id::unique("instance_column_header").with(index);
        let response = ui
            .interact(cell, header_id, egui::Sense::click_and_drag())
            .on_hover_cursor(egui::CursorIcon::Grab);
        response.dnd_set_drag_payload(index);
        if response.dragged() {
            // A copy of the heading follows the pointer, as egui's drag
            // source did.
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            if let Some(pointer) = ui.ctx().pointer_interact_pos() {
                egui::Area::new(header_id.with("dragged"))
                    .order(egui::Order::Tooltip)
                    .fixed_pos(pointer + egui::vec2(12.0, 8.0))
                    .interactable(false)
                    .show(ui.ctx(), |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.label(heading);
                        });
                    });
            }
        }
        response
    }

    fn instance_tab(&mut self, ui: &mut egui::Ui) {
        use egui_extras::{Column, TableBuilder};

        let display_state = self.tutorial_state();
        let tutorial_demo = self.tutorial_uses_demo_data();
        let tutorial_scroll_target = tutorial_demo
            .then(|| {
                self.tutorial_demo
                    .as_mut()
                    .and_then(|demo| demo.pending_scroll_target.take())
            })
            .flatten();
        // A filter typed for the instance you were in must not carry over
        // into the one you just moved to, where it would hide an entire
        // roster that simply has nobody of that name in it.
        let current_location = display_state.instance().map(|instance| instance.location);
        if self.player_search_instance != current_location {
            self.player_search_instance = current_location;
            self.player_search.clear();
            self.raiders_only = false;
        }

        let mut players = display_state.ordered_players();
        if players.is_empty() {
            return self.instance_empty_state(ui);
        }
        // Counted before filtering: the search box reports what it is
        // hiding, so a short table is never mistaken for a quiet instance.
        let roster_total = players.len();
        let raid = RaidCounts::of(&players);
        let raiders_only = self.raiders_only && raid.is_some();
        if raiders_only {
            only_raiders(&mut players);
        }
        let searched = players.len();
        let filtered = filter_roster(&mut players, &self.player_search) || raiders_only;
        sort_players(&mut players, self.table_sort);
        let tutorial_scroll_row = tutorial_scroll_target
            .as_deref()
            .and_then(|target| players.iter().position(|player| player.id == target));
        let (present, left, total) = display_state.status_counts();
        let compact_height = ui.available_height() < 300.0;
        // Too little room for both: the players are what this tab is for,
        // and the status bar names the instance and counts them as well.
        let show_instance_card = ui.available_height() >= if raid.is_some() { 440.0 } else { 240.0 };
        let instance = display_state.instance();
        let instance_name = instance
            .as_ref()
            .and_then(|instance| instance.world_name.clone())
            .unwrap_or_else(|| "Current instance".to_string());
        let instance_card = show_instance_card.then(|| Self::card_frame()
            .inner_margin(if compact_height {
                egui::Margin::symmetric(12, 7)
            } else {
                egui::Margin::symmetric(14, 11)
            })
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(
                    egui::RichText::new("Current instance")
                        .small()
                        .color(crate::theme::INFO),
                );
                ui.label(
                    egui::RichText::new(&instance_name)
                        .strong()
                        .size(crate::theme::TEXT_HEADING),
                );
                if !compact_height {
                    if let Some(instance) = &instance {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&instance.location)
                                    .small()
                                    .weak()
                                    .monospace(),
                            )
                            .truncate()
                            .show_tooltip_when_elided(false),
                        )
                        .on_hover_text(&instance.location);
                    }
                }
                if let Some(instance) = &instance {
                    ui.add_space(7.0);
                    ui.separator();
                    ui.add_space(5.0);
                    ui.horizontal_wrapped(|ui| {
                        let kind = if instance.is_group_instance {
                            "Group instance"
                        } else {
                            "Public or private instance"
                        };
                        ui.label(egui::RichText::new(kind).small().strong());
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!(
                                "Joined {}",
                                instance.joined.format("%b %-d at %H:%M")
                            ))
                            .small()
                            .weak(),
                        );
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!("{present} present"))
                                .color(crate::theme::OK),
                        );
                        if left > 0 {
                            ui.label(
                                egui::RichText::new(format!("{left} left"))
                                    .color(crate::theme::TEXT_MUTED),
                            );
                        }
                        ui.label(egui::RichText::new(format!("{total} total")).small().weak());
                        if !compact_height {
                            ui.separator();
                            ui.label(
                                egui::RichText::new(
                                    "Drag headers to reorder  |  Right-click for columns  |  Ctrl+F to find a player",
                                )
                                .small()
                                .weak(),
                            );
                        }
                    });
                }
            }));
        if let Some(card) = instance_card {
            self.tutorial_layout.instance_card = Some(card.response.rect);
            ui.add_space(8.0);
        }
        let column_order = self.column_order.clone();
        let column_widths = self.column_widths.clone();
        // `ui_left_player_dim_percent` is how much to dim a player who has
        // left (0 = no dimming), so the fade is the user's setting rather
        // than a number baked in here.
        let dim_opacity = self
            .settings
            .as_ref()
            .map(|settings| {
                1.0 - (settings.ui_left_player_dim_percent.get() as f32 / 100.0).clamp(0.0, 0.9)
            })
            .unwrap_or(0.65);

        // Header cells are drag sources *and* drop zones at once: dropping
        // one column's drag payload (its current index) onto another
        // column's header swaps the two — matching the original Swing
        // `JTableHeader`'s drag-to-reorder behavior instead of egui_extras'
        // fixed column order.
        let mut move_column: Option<(usize, usize)> = None;
        // Copied out so the table closures do not borrow `self`.
        let accent = self.accent;
        let mut clicked_sort = None;
        let mut reset_sort = false;
        let mut toggle_column = None;
        let mut width_update = None;
        let active_sort = self.table_sort;
        let player_panel_height = ui.available_height();

        let player_table = Self::card_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            // Two margins and two borders.
            ui.set_min_height((player_panel_height - 26.0).max(0.0));
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Player details")
                        .strong()
                        .size(crate::theme::TEXT_HEADING),
                );
                ui.separator();
                if filtered {
                    ui.label(
                        egui::RichText::new(format!("{} of {roster_total} shown", players.len()))
                            .small()
                            .color(crate::theme::INFO),
                    );
                } else {
                    ui.label(
                        egui::RichText::new(format!("{} visible columns", column_order.len()))
                            .small()
                            .weak(),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Room for the Clear button, without the field pushing
                    // the headings off the edge of a narrow window.
                    let field_width = (ui.available_width() - 64.0).clamp(96.0, 240.0);
                    // The field needs a stable id for the same reason the
                    // settings search does: Clear appears with the first
                    // keystroke, which moves the field, which would change
                    // an id derived from its position — and egui would hand
                    // the keyboard focus back after exactly one character.
                    let response = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.player_search)
                                .id(player_search_id())
                                .desired_width(field_width)
                                .hint_text("Find a player  (Ctrl+F)"),
                        )
                        .on_hover_text(
                            "Matches display name, user id and worn avatar.\nDecorative fonts, other writing systems and look-alike letters are all searched, so typing the letters you can see finds the row.",
                        );
                    // Escape is the way out of a search everywhere else;
                    // only while the caret is actually in the field, so it
                    // still closes windows the rest of the time.
                    if response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Escape))
                    {
                        self.player_search.clear();
                    }
                    if !self.player_search.is_empty()
                        && ui.button("Clear").on_hover_text("Clear search").clicked()
                    {
                        self.player_search.clear();
                        // Hand the caret back rather than leaving it
                        // nowhere once the button disappears.
                        ui.memory_mut(|memory| memory.request_focus(player_search_id()));
                    }
                });
            });
            if let Some(raid) = raid {
                self.raid_strip(ui, raid, !compact_height);
            }

            if players.is_empty() {
                // A search that matches nobody must not look like an empty
                // instance: the box above stays exactly where it is, says
                // what it was looking for, and offers the way back.
                let query = self.player_search.trim().to_string();
                let mut clear_search = false;
                ui.add_space(8.0);
                let empty_panel_height = ui.available_height();
                Self::inset_frame()
                    .inner_margin(egui::Margin::same(crate::theme::GAP as i8))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.set_min_height((empty_panel_height - 12.0).max(0.0));
                        ui.vertical_centered(|ui| {
                            ui.add_space(28.0);
                            ui.label(
                                egui::RichText::new("No match in this instance")
                                    .strong()
                                    .size(crate::theme::TEXT_HEADING),
                            );
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(format!(
                                    "Nothing matches \"{query}\" — {searched} {} listed.",
                                    match (raiders_only, searched) {
                                        (true, 1) => "raider is",
                                        (true, _) => "raiders are",
                                        (false, 1) => "player is",
                                        (false, _) => "players are",
                                    }
                                ))
                                .weak(),
                            );
                            ui.add_space(10.0);
                            if ui.button("Clear search").clicked() {
                                clear_search = true;
                            }
                        });
                    });
                if clear_search {
                    self.player_search.clear();
                }
                return;
            }

            ui.add_space(8.0);
            let table_panel_height = ui.available_height();
            Self::inset_frame()
                .inner_margin(egui::Margin::same(crate::theme::GAP as i8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.set_min_height((table_panel_height - 18.0).max(0.0));
                    let table_view_width = ui.available_width();
                    // The heading row is on top of what the table is given.
                    // Without taking it off, the last rows ran on beneath
                    // the status bar, where nothing could scroll to them.
                    const HEADING_HEIGHT: f32 = 28.0;
                    let table_view_height =
                        (table_panel_height - 18.0 - HEADING_HEIGHT - ui.spacing().item_spacing.y).max(27.0);
                    // `TableBuilder` places `item_spacing.x` after every
                    // column, the last included, and reserves the scrollbar width separately from the
                    // declared column widths. Budget for both or the last columns
                    // still land outside the panel even when the widths themselves
                    // add up to `table_view_width`.
                    let inter_column_spacing =
                        ui.spacing().item_spacing.x * column_order.len() as f32;
                    let scrollbar_width = ui.spacing().scroll.allocated_width();
                    let content_width =
                        (table_view_width - inter_column_spacing - scrollbar_width).max(0.0);
                    // Keep the entire roster inside the inner panel. Saved widths
                    // remain the user's preferences, but the on-screen widths are
                    // proportionally compressed to the current viewport. Cells and
                    // headings use ellipses, with full cell values available on
                    // hover.
                    let fitted_widths =
                        fitted_column_widths(&column_order, &column_widths, content_width);
                    let mut table = TableBuilder::new(ui)
                        .striped(true)
                        .min_scrolled_height(table_view_height)
                        .max_scroll_height(table_view_height)
                        .auto_shrink([false, false]);
                    if let Some(row) = tutorial_scroll_row {
                        table = table.scroll_to_row(row, Some(egui::Align::Center));
                    }
                    for width in &fitted_widths {
                        table = table.column(Column::exact(*width).clip(true));
                    }

                    table
                        .header(HEADING_HEIGHT, |mut header| {
                            for (index, column) in column_order.iter().enumerate() {
                                header.col(|ui| {
                                    let response = Self::column_heading(
                                        ui,
                                        index,
                                        *column,
                                        active_sort,
                                    );
                                    if column.sortable() && response.clicked() {
                                        clicked_sort = Some(*column);
                                    }
                                    response.context_menu(|ui| {
                                        if ui.button("Default order").clicked() {
                                            reset_sort = true;
                                            ui.close();
                                        }
                                        ui.separator();
                                        ui.strong("Columns");
                                        for candidate in ColumnId::ALL {
                                            let mut shown = column_order.contains(&candidate);
                                            if ui.checkbox(&mut shown, candidate.label()).changed()
                                            {
                                                toggle_column = Some(candidate);
                                            }
                                        }
                                    });
                                    let resize_id =
                                        egui::Id::unique("instance_column_resize").with(*column);
                                    let edge = ui.max_rect().right();
                                    let resize_rect = egui::Rect::from_min_max(
                                        egui::pos2(edge - 4.0, ui.max_rect().top()),
                                        egui::pos2(edge + 4.0, ui.max_rect().bottom()),
                                    );
                                    let resize = ui
                                        .interact(resize_rect, resize_id, egui::Sense::drag())
                                        .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
                                    if resize.drag_started() {
                                        ui.ctx().data_mut(|data| {
                                            data.insert_temp(
                                                resize_id,
                                                fitted_widths
                                                    .get(index)
                                                    .copied()
                                                    .unwrap_or_else(|| column.initial_width()),
                                            );
                                        });
                                    }
                                    if resize.dragged() || resize.drag_stopped() {
                                        // Read the pointer before taking the
                                        // data lock: `drag_delta` reads the
                                        // context too, and egui guards both
                                        // with the same lock.
                                        let frame_delta = resize.drag_delta().x;
                                        let fallback = fitted_widths
                                            .get(index)
                                            .copied()
                                            .unwrap_or_else(|| column.initial_width());
                                        let floor = column.fitted_min_width();
                                        // On the frame the drag ends
                                        // `drag_delta` is zero, so this keeps
                                        // the width the pointer last chose.
                                        let desired_fitted = ui.ctx().data_mut(|data| {
                                            let running = data
                                                .get_temp::<f32>(resize_id)
                                                .unwrap_or(fallback);
                                            let next =
                                                advance_column_drag(running, frame_delta, floor);
                                            data.insert_temp(resize_id, next);
                                            next
                                        });
                                        width_update = Some((
                                            *column,
                                            preference_for_fitted_width(
                                                &column_order,
                                                &column_widths,
                                                content_width,
                                                *column,
                                                desired_fitted,
                                            ),
                                            resize.drag_stopped(),
                                        ));
                                    }
                                    // The heading label is only as wide as
                                    // its text, so the cell itself is the
                                    // drop target. Which side of the centre
                                    // the pointer is on decides whether the
                                    // dragged column lands before or after
                                    // this one, so every position including
                                    // the far end is reachable.
                                    let cell = ui.max_rect();
                                    let dragging = egui::DragAndDrop::payload::<usize>(ui.ctx());
                                    if let Some(dragged_from) = dragging {
                                        let drop = ui.interact(
                                            cell,
                                            egui::Id::unique("instance_column_drop").with(index),
                                            egui::Sense::hover(),
                                        );
                                        if let Some(pointer) = ui.ctx().pointer_interact_pos() {
                                            if drop.contains_pointer() {
                                                let after = pointer.x > cell.center().x;
                                                // Inset by a pixel: the
                                                // column clips to its cell,
                                                // so a line drawn exactly on
                                                // the edge disappears.
                                                let edge = if after {
                                                    cell.right() - 1.0
                                                } else {
                                                    cell.left() + 1.0
                                                };
                                                ui.painter().vline(
                                                    edge,
                                                    cell.y_range(),
                                                    egui::Stroke::new(2.0_f32, accent),
                                                );
                                                if ui.input(|i| i.pointer.any_released()) {
                                                    move_column = Some((
                                                        *dragged_from,
                                                        index + usize::from(after),
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                });
                            }
                        })
                        .body(|body| {
                            // Only the rows in view are laid out. Departed
                            // players stay listed for the whole instance, so a
                            // long session in one busy instance can hold
                            // thousands of rows; building every one of them
                            // on every frame made the whole window slower the
                            // longer Celeste stayed in that instance.
                            body.rows(27.0, players.len(), |mut row| {
                                let Some(player) = players.get(row.index()) else {
                                    return;
                                };
                                let departed = player.left.is_some();
                                for column in &column_order {
                                    row.col(|ui| {
                                        // One line per row: anything too long is
                                        // clipped with an ellipsis and readable
                                        // in full on hover, instead of wrapping
                                        // and pushing the row's height out.
                                        ui.style_mut().wrap_mode =
                                            Some(egui::TextWrapMode::Truncate);
                                        // Java repaints the whole row from the
                                        // advisory (`ScarletUI.java:762-813`):
                                        // amber background for flagged pronouns,
                                        // and the advisory's own colour — or
                                        // amber — as the foreground. Both were
                                        // being computed in core and then never
                                        // read, so a watched user looked exactly
                                        // like everyone else.
                                        if let Some(background) = row_background(player) {
                                            let rect = ui.available_rect_before_wrap();
                                            ui.painter().rect_filled(rect, 0.0, background);
                                        }
                                        if let Some(foreground) = row_foreground(player) {
                                            ui.visuals_mut().override_text_color =
                                                Some(foreground);
                                        }
                                        if departed {
                                            // Someone who has left stays listed
                                            // (their history is the point) but
                                            // reads as past tense: sorted below
                                            // everyone present, and faded by the
                                            // amount `ui_left_player_dim_percent`
                                            // asks for.
                                            ui.set_opacity(dim_opacity);
                                        }
                                        self.render_cell(
                                            ui,
                                            player,
                                            *column,
                                            &display_state,
                                            !tutorial_demo,
                                        );
                                    });
                                }
                            });
                        });
                });
        });
        self.tutorial_layout.player_table = Some(player_table.response.rect);

        if let Some((from, insert_before)) = move_column {
            if let Some(order) = reordered_columns(&self.column_order, from, insert_before) {
                self.column_order = order;
                self.save_column_layout();
            }
        }
        if let Some((column, width, finished)) = width_update {
            self.column_widths.insert(column, width);
            if finished {
                self.save_column_layout();
            }
        }
        if let Some(column) = toggle_column {
            if let Some(index) = self
                .column_order
                .iter()
                .position(|visible| *visible == column)
            {
                if self.column_order.len() > 1 {
                    self.column_order.remove(index);
                }
            } else {
                self.column_order.push(column);
            }
            self.save_column_layout();
        }
        if reset_sort {
            self.table_sort = None;
        } else if let Some(column) = clicked_sort {
            self.table_sort = Some(match self.table_sort {
                Some(TableSort {
                    column: active,
                    ascending,
                }) if active == column => TableSort {
                    column,
                    ascending: !ascending,
                },
                _ => TableSort {
                    column,
                    ascending: true,
                },
            });
        }
    }

    /// Above the player table once a raid has been noticed, until you change
    /// instance: how it stands, and a way to list only its accounts.
    fn raid_strip(&mut self, ui: &mut egui::Ui, raid: RaidCounts, with_advice: bool) {
        ui.add_space(crate::theme::GAP_TIGHT);
        ui.horizontal_wrapped(|ui| {
            let button = if self.raiders_only { "Show everyone" } else { "Show only raiders" };
            if ui
                .button(button)
                .on_hover_text(
                    "The raiders are the accounts counted by the raid alert, listed by name.\nSomeone real can be among them, so check a row before acting on it.",
                )
                .clicked()
            {
                self.raiders_only = !self.raiders_only;
            }
            ui.label(egui::RichText::new("Raid").strong().color(crate::theme::WARN));
            let here = if raid.here == 0 { crate::theme::OK } else { crate::theme::WARN };
            ui.label(egui::RichText::new(format!("{} still here", raid.here)).color(here));
            ui.separator();
            ui.label(format!("{} kicked", raid.kicked))
                .on_hover_text("As far as VRChat's log on this computer says.");
            ui.separator();
            ui.label(format!("{} left", raid.left));
        });
        if with_advice {
            ui.label(
                egui::RichText::new(
                    "Can't click on them? VRChat's Safe Mode hides their avatars: Shift+Esc, or both triggers and both menu buttons in VR. Then pick them by name in the menu's Here tab.",
                )
                .small()
                .weak(),
            )
            .on_hover_text("Safe Mode also mutes everyone who isn't your friend, until you change your shield level back.");
        }
    }

    /// What the Instance tab shows before anyone has been logged, including
    /// which of the two reasons applies — no instance open, or an
    /// instance open that nobody has joined yet. Java shows a plain "No
    /// instance loaded" card here.
    fn instance_empty_state(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(62.0);
            match self.state.instance() {
                Some(instance) => {
                    let where_ = instance.world_name.clone().unwrap_or_else(|| instance.location.clone());
                    ui.label(egui::RichText::new("Instance ready").small().color(crate::theme::INFO));
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(where_).strong().size(crate::theme::TEXT_TITLE));
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(egui::RichText::new(&instance.location).small().weak().monospace()).truncate().show_tooltip_when_elided(false))
                        .on_hover_text(&instance.location);
                    ui.add_space(14.0);
                    ui.label(egui::RichText::new("Waiting for players").strong().size(crate::theme::TEXT_HEADING));
                    ui.label(egui::RichText::new("The roster and moderation details will appear automatically as people join.").weak());
                }
                None => {
                    ui.label(egui::RichText::new("Waiting for VRChat").small().color(crate::theme::WARN));
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("No instance detected").strong().size(crate::theme::TEXT_TITLE));
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new("Player data will appear here once connected").weak());
                }
            }
        });
    }

    /// Port of `ScarletUI.infoStats`: what Celeste knows about the avatar a
    /// player is wearing, and — when it knows nothing — the honest reason
    /// why, which is the part that matters for a private avatar.
    fn avatar_stats_window(&mut self, ctx: &egui::Context) {
        let Some(view) = self.avatar_stats_open.clone() else {
            return;
        };
        let mut open = true;
        Self::show_fitted(ctx, egui::Window::new(format!("Avatar - {}", view.player_name))
            .collapsible(false)
            .resizable(false)
            .open(&mut open), |ui| {
                egui::Grid::new("avatar_stats_grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("Player");
                    ui.label(&view.player_name);
                    ui.end_row();

                    ui.label("Avatar");
                    ui.label(view.avatar_name.clone().unwrap_or_else(|| "(unknown)".to_string()));
                    ui.end_row();

                    match &view.info {
                        Some(info) => {
                            ui.label("Performance");
                            ui.label(Self::rating_text(ui, info.performance_rating.as_deref().unwrap_or("Unknown")));
                            ui.end_row();

                            if let Some(file_id) = &info.file_id {
                                ui.label("Asset bundle");
                                ui.add(egui::Label::new(egui::RichText::new(file_id).monospace()).truncate().show_tooltip_when_elided(false))
                                    .on_hover_text(file_id);
                                ui.end_row();
                            }
                            if let Some(name) = &info.file_name {
                                ui.label("File");
                                ui.add(egui::Label::new(name).truncate().show_tooltip_when_elided(false)).on_hover_text(name);
                                ui.end_row();
                            }
                            // The account that published the bundle. For an
                            // avatar you only saw, this is the identifier
                            // that still exists: VRChat does not expose
                            // another player's avtr_ id.
                            if let Some(owner_id) = &info.owner_id {
                                ui.label("Uploaded by");
                                ui.add(egui::Label::new(egui::RichText::new(owner_id).monospace()).truncate().show_tooltip_when_elided(false))
                                    .on_hover_text(owner_id);
                                ui.end_row();
                            }
                            if let Some(avatar_id) = &info.avatar_id {
                                ui.label("Avatar ID");
                                ui.add(egui::Label::new(egui::RichText::new(avatar_id).monospace()).truncate().show_tooltip_when_elided(false))
                                    .on_hover_text(avatar_id);
                                ui.end_row();
                            }
                        }
                        None => {
                            ui.label("Performance");
                            ui.weak("not resolved");
                            ui.end_row();
                        }
                    }
                });

                if let Some(evidence) = &view.evidence {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);
                    if ui
                        .button("Copy report evidence")
                        .on_hover_text(
                            "Copies this player, the instance, and the asset bundle Celeste saw them \
                             wearing - including the account that uploaded it - ready to paste into a \
                             VRChat report.",
                        )
                        .clicked()
                    {
                        ui.ctx().copy_text(evidence.clone());
                        self.state.append_cli_output(format!(
                            "Copied avatar report evidence for {}.",
                            view.player_name
                        ));
                    }
                }

                if let Some(note) = &view.note {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(note).weak());
                }
                if view.info.is_none() && view.note.is_none() {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(
                            "Avatar statuses come from VRChat's own API-request log lines, which the client only \
                             writes when it was launched with debug logging. Without them Celeste falls back to the \
                             avatar databases, which can't see private avatars.",
                        )
                        .small()
                        .weak(),
                    );
                }
            });
        if !open {
            self.avatar_stats_open = None;
        }
    }

    /// Every watched group a player is in, grouped by type.
    ///
    /// The advisory column joins the messages and truncates them, so for
    /// the accounts that matter most — the ones in a dozen watched groups
    /// — almost everything is invisible. This is the whole set, laid out
    /// by type with the worst first, rather than one run-on string.
    fn watched_groups_window(&mut self, ctx: &egui::Context) {
        let Some(view) = self.watched_groups_open.as_ref() else {
            return;
        };
        let sections = celeste_core::watched_membership::group_by_kind(&view.memberships);
        let total = view.memberships.len();
        let player_name = view.player_name.clone();
        let user_id = view.user_id.clone();
        let mut open = true;
        let mut copy: Option<String> = None;

        egui::Window::new(format!("Watched groups - {player_name}"))
            .collapsible(false)
            .resizable(true)
            .default_width(460.0)
            .max_height(560.0)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "{player_name} is in {total} watched group{}",
                        if total == 1 { "" } else { "s" }
                    ))
                    .strong()
                    .size(crate::theme::TEXT_TITLE),
                );
                ui.add(egui::Label::new(egui::RichText::new(&user_id).monospace().weak()).truncate());
                ui.add_space(crate::theme::GAP);

                egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
                    for (kind, entries) in &sections {
                        let accent = match kind.as_str() {
                            "MALICIOUS" => crate::theme::DANGER,
                            "NUISANCE" => crate::theme::WARN,
                            "COMMUNITY" => crate::theme::OK,
                            "AFFILIATED" | "STAFF" => crate::theme::INFO,
                            _ => crate::theme::TEXT_DIM,
                        };
                        ui.add_space(crate::theme::GAP_TIGHT);
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(kind).color(accent).strong());
                            ui.label(
                                egui::RichText::new(format!("({})", entries.len()))
                                    .color(crate::theme::TEXT_MUTED),
                            );
                        });
                        ui.separator();

                        for entry in entries {
                            ui.add_space(2.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(egui::RichText::new(entry.label()).strong());
                                if entry.critical {
                                    ui.label(egui::RichText::new("critical").small().color(crate::theme::DANGER));
                                }
                                if entry.hidden {
                                    ui.label(
                                        egui::RichText::new("hidden on profile")
                                            .small()
                                            .color(crate::theme::WARN),
                                    )
                                    .on_hover_text(
                                        "This membership is hidden on their VRChat profile - checking \
                                         the profile by hand will not show it.",
                                    );
                                }
                                if entry.silent {
                                    ui.label(egui::RichText::new("silent").small().weak());
                                }
                            });
                            if let Some(message) = entry.message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                                ui.label(egui::RichText::new(message).color(crate::theme::TEXT_DIM));
                            }
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&entry.group_id).monospace().small().weak(),
                                )
                                .truncate()
                                .show_tooltip_when_elided(false),
                            )
                            .on_hover_text(&entry.group_id);
                            ui.add_space(crate::theme::GAP_TIGHT);
                        }
                    }
                });

                ui.add_space(crate::theme::GAP);
                ui.separator();
                ui.add_space(crate::theme::GAP_TIGHT);
                if ui.button("Copy all").clicked() {
                    let mut text = format!("{player_name} ({user_id}) - {total} watched groups\n");
                    for (kind, entries) in &sections {
                        text.push_str(&format!("\n{kind} ({})\n", entries.len()));
                        for entry in entries {
                            text.push_str(&format!("  {} [{}]", entry.label(), entry.group_id));
                            if entry.hidden {
                                text.push_str(" (hidden on profile)");
                            }
                            text.push('\n');
                            if let Some(message) = entry.message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                                text.push_str(&format!("    {message}\n"));
                            }
                        }
                    }
                    copy = Some(text);
                }
            });

        if let Some(text) = copy {
            ctx.copy_text(text);
            self.state
                .append_cli_output(format!("Copied {player_name}'s watched groups."));
        }
        if !open {
            self.watched_groups_open = None;
        }
    }

    /// Shown when a VRChat session ended without shutting down cleanly.
    ///
    /// The last avatar to finish loading is the one worth looking at: a
    /// crasher avatar takes the client down as it loads, so it is the last
    /// thing the log records. That is a lead, not a verdict, and the
    /// window says so — the same avatar loading harmlessly a moment before
    /// an unrelated freeze looks identical from here.
    fn crash_report_window(&mut self, ctx: &egui::Context) {
        let Some(report) = self.state.crash_report() else {
            return;
        };
        let mut open = true;
        Self::show_fitted(ctx, egui::Window::new("VRChat stopped unexpectedly")
            .collapsible(false)
            .resizable(false)
            .open(&mut open), |ui| {
                ui.label(
                    egui::RichText::new("VRChat ended without shutting down cleanly.")
                        .strong()
                        .size(crate::theme::TEXT_TITLE),
                );
                ui.add_space(crate::theme::GAP);
                match &report.last_avatar_load {
                    Some(load) => {
                        ui.label("Last avatar to finish loading before it stopped:");
                        ui.add_space(crate::theme::GAP_TIGHT);
                        egui::Grid::new("crash_report_grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                            ui.label("Player");
                            ui.label(egui::RichText::new(&load.display_name).strong());
                            ui.end_row();
                            if let Some(user_id) = &load.user_id {
                                ui.label("User ID");
                                ui.add(egui::Label::new(egui::RichText::new(user_id).monospace()).truncate().show_tooltip_when_elided(false))
                                    .on_hover_text(user_id);
                                ui.end_row();
                            }
                            if let Some(avatar) = &load.avatar_name {
                                ui.label("Avatar");
                                ui.add(egui::Label::new(avatar).truncate().show_tooltip_when_elided(false)).on_hover_text(avatar);
                                ui.end_row();
                            }
                            // The wearer is who you kick; the author is
                            // who you report. They are usually different.
                            if let Some(author) = &load.avatar_author {
                                ui.label("Avatar uploaded by");
                                ui.add(egui::Label::new(egui::RichText::new(author).strong()).truncate().show_tooltip_when_elided(false))
                                    .on_hover_text(author);
                                ui.end_row();
                            }
                            if let Some(file_id) = &load.bundle_file_id {
                                ui.label("Asset bundle");
                                ui.add(egui::Label::new(egui::RichText::new(file_id).monospace()).truncate().show_tooltip_when_elided(false))
                                    .on_hover_text(file_id);
                                ui.end_row();
                            }
                            // The question a moderator asks next. Always
                            // shown, with three distinct answers: the
                            // counts, "none" (evidence against the lead),
                            // and "not checked" (Celeste does not know).
                            // Collapsing the last two would present an
                            // absence of information as an absence of
                            // doubt.
                            ui.label("Watched groups");
                            match &load.watched_groups {
                                Some(profile) => {
                                    let text = egui::RichText::new(profile.describe());
                                    let text =
                                        if profile.total > 0 { text.strong() } else { text.weak() };
                                    ui.add(egui::Label::new(text).truncate().show_tooltip_when_elided(false))
                                        .on_hover_text(profile.describe());
                                }
                                None => {
                                    ui.add(egui::Label::new(
                                        egui::RichText::new("not checked").weak().italics(),
                                    ))
                                    .on_hover_text(
                                        "Celeste could not read this user's groups - no VRChat \
                                         session, or the lookup failed. This is not the same as \
                                         them being in none.",
                                    );
                                }
                            }
                            ui.end_row();
                            ui.label("Loaded at");
                            ui.label(load.at.format("%Y-%m-%d %H:%M:%S").to_string());
                            ui.end_row();
                            if let Some(location) = &report.location {
                                ui.label("Instance");
                                ui.add(egui::Label::new(egui::RichText::new(location).monospace()).truncate().show_tooltip_when_elided(false))
                                    .on_hover_text(location);
                                ui.end_row();
                            }
                        });
                    }
                    None => {
                        ui.label("No avatar finished loading beforehand, so there is nobody to point at.");
                    }
                }
                ui.add_space(crate::theme::GAP);
                if let Some(load) = &report.last_avatar_load {
                    if ui
                        .button("Copy crash details")
                        .on_hover_text("Copy this report, ready to paste into a VRChat report.")
                        .clicked()
                    {
                        let mut text = String::from("VRChat client crash\n");
                        text.push_str(&format!("Last avatar load: {}\n", load.display_name));
                        if let Some(user_id) = &load.user_id {
                            text.push_str(&format!("User ID: {user_id}\n"));
                        }
                        if let Some(avatar) = &load.avatar_name {
                            text.push_str(&format!("Avatar: {avatar}\n"));
                        }
                        if let Some(author) = &load.avatar_author {
                            text.push_str(&format!("Avatar uploaded by: {author}\n"));
                        }
                        if let Some(file_id) = &load.bundle_file_id {
                            text.push_str(&format!("Asset bundle file ID: {file_id}\n"));
                        }
                        text.push_str(&match &load.watched_groups {
                            Some(profile) => format!("Watched groups: {}\n", profile.describe()),
                            None => "Watched groups: not checked (lookup unavailable)\n".to_string(),
                        });
                        if let Some(location) = &report.location {
                            text.push_str(&format!("Instance: {location}\n"));
                        }
                        text.push_str(&format!("Loaded at (local): {}\n", load.at.format("%Y-%m-%d %H:%M:%S")));
                        ui.ctx().copy_text(text);
                        self.state.append_cli_output("Copied the crash report to the clipboard.");
                    }
                    ui.add_space(crate::theme::GAP_TIGHT);
                }
                ui.separator();
                ui.add_space(crate::theme::GAP_TIGHT);
                ui.label(
                    egui::RichText::new(
                        "A crasher avatar takes the client down while it loads, so it tends to be \
                         the last thing in the log. This is a lead, not proof - an ordinary avatar \
                         loading just before an unrelated freeze looks exactly the same from here.",
                    )
                    .weak(),
                );
            });
        if !open {
            self.state.set_crash_report(None);
        }
    }

    /// The table's Ban action. Same call the `/vrchat-user-ban` command
    /// makes, run on the shared VRChat session.
    fn group_action_confirm_window(&mut self, ctx: &egui::Context) {
        let Some((action, user_id, display_name)) = self.group_action_confirm.clone() else {
            return;
        };
        let mut open = true;
        let mut decided = false;
        let verb = match action {
            GroupAction::Ban => "Ban",
            GroupAction::Unban => "Unban",
            GroupAction::Invite => "Invite",
        };
        let preposition = if action == GroupAction::Invite {
            "to"
        } else {
            "from"
        };
        Self::show_fitted(ctx, egui::Window::new(format!("{verb} VRChat group user"))
            .collapsible(false)
            .resizable(false)
            .open(&mut open), |ui| {
                ui.label(format!(
                    "{verb} {display_name} {preposition} the configured VRChat group?"
                ));
                ui.add(egui::Label::new(
                    egui::RichText::new(&user_id).small().monospace().weak(),
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(verb).clicked() {
                        decided = true;
                        self.spawn_group_action(user_id.clone(), display_name.clone(), action);
                    }
                    if ui.button("Cancel").clicked() {
                        decided = true;
                    }
                });
            });
        if decided || !open {
            self.group_action_confirm = None;
        }
    }

    fn spawn_group_action(&mut self, user_id: String, display_name: String, action: GroupAction) {
        let Some(settings) = self.settings.clone() else {
            return;
        };
        let Some(group_id) = settings
            .store
            .get_string("vrchat_group_id")
            .filter(|id| !id.trim().is_empty())
        else {
            self.state.report_failure(format!(
                "{} failed: no VRChat group is configured.",
                match action {
                    GroupAction::Unban => "Unban",
                    GroupAction::Invite => "Invite",
                    GroupAction::Ban => "Ban",
                }
            ));
            return;
        };
        let slot = self.vrchat_slot.clone();
        let state = self.state.clone();
        let verb = match action {
            GroupAction::Unban => "Unbanning",
            GroupAction::Invite => "Inviting",
            GroupAction::Ban => "Banning",
        };
        self.state
            .append_cli_output(format!("{verb} {display_name}..."));
        self.runtime_handle.spawn(async move {
            let client = slot.read().await.clone();
            let Some(client) = client else {
                state.report_failure(format!("{verb} {display_name} failed: not signed in to VRChat."));
                return;
            };
            let result = match action {
                GroupAction::Unban => client
                    .unban_from_group(&group_id, &user_id)
                    .await
                    .map(|_| ()),
                GroupAction::Invite => client.create_group_invite(&group_id, &user_id, true).await,
                GroupAction::Ban => client.ban_from_group(&group_id, &user_id).await.map(|_| ()),
            };
            match result {
                Ok(()) => state.append_cli_output(format!(
                    "{} {display_name}.",
                    match action {
                        GroupAction::Unban => "Unbanned",
                        GroupAction::Invite => "Invited",
                        GroupAction::Ban => "Banned",
                    }
                )),
                Err(err) => state.report_failure(format!(
                    "Failed to {} {display_name}: {err}",
                    match action {
                        GroupAction::Unban => "unban",
                        GroupAction::Invite => "invite",
                        GroupAction::Ban => "ban",
                    }
                )),
            }
        });
    }

    /// Says that something the user asked for didn't happen.
    fn failure_window(&mut self, ctx: &egui::Context) {
        let failures = self.state.failures();
        if failures.is_empty() {
            return;
        }
        let mut seen = false;
        Self::show_fitted(ctx, egui::Window::new("That didn't work")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]), |ui| {
                for failure in &failures {
                    ui.label(failure);
                }
                ui.add_space(8.0);
                seen = ui.button("OK").clicked();
            });
        if seen {
            self.state.clear_failures();
        }
    }

    /// Desktop port of `ScarletUI.uiCreateGroupInstance`: the same picker,
    /// validation, self-permission checks, and `/instances` request.
    fn create_instance_window(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.create_instance_rx {
            match rx.try_recv() {
                Ok(Ok(created)) => {
                    self.create_instance_rx = None;
                    self.create_instance_open = false;
                    self.state.append_cli_output(created.message.clone());
                    self.created_instance = Some(created);
                }
                Ok(Err(error)) => {
                    self.create_instance_rx = None;
                    self.create_instance_error = Some(error.clone());
                    self.state
                        .append_cli_output(format!("Create instance failed: {error}"));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.create_instance_rx = None;
                    self.create_instance_error =
                        Some("The instance creation task stopped unexpectedly.".into());
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }

        if self.create_instance_open {
            let mut open = true;
            let mut submit = false;
            let mut cancel = false;
            let busy = self.create_instance_rx.is_some();
            Self::show_fitted(ctx, egui::Window::new("Create VRChat instance")
                .collapsible(false).resizable(true).default_width(560.0).open(&mut open), |ui| {
                    ui.label("Create an instance owned by the configured group or by the signed-in VRChat account.");
                    ui.add_space(6.0);
                    egui::Grid::new("create_instance_fields").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                        ui.label("World URL or ID");
                        ui.add(egui::TextEdit::singleline(&mut self.create_instance_form.world).desired_width(390.0).hint_text("wrld_… or a VRChat world URL"));
                        ui.end_row();
                        ui.label("Who can join");
                        egui::ComboBox::from_id_salt("create_instance_kind").selected_text(self.create_instance_form.kind.label()).show_ui(ui, |ui| {
                            for kind in InstanceKind::ALL { ui.selectable_value(&mut self.create_instance_form.kind, kind, kind.label()); }
                        });
                        ui.end_row();
                        ui.label("Region");
                        let region_label = match self.create_instance_form.region.as_str() { "use" => "US East", "eu" => "Europe", "jp" => "Japan", _ => "US West" };
                        egui::ComboBox::from_id_salt("create_instance_region").selected_text(region_label).show_ui(ui, |ui| {
                            for (value, label) in [("us", "US West"), ("use", "US East"), ("eu", "Europe"), ("jp", "Japan")] {
                                ui.selectable_value(&mut self.create_instance_form.region, value.into(), label);
                            }
                        });
                        ui.end_row();
                        ui.label("Avatar gate");
                        let gate_label = match self.create_instance_form.avatar_gate.as_str() { "Poor" => "Poor or better", "Medium" => "Medium or better", "Good" => "Good only", _ => "None" };
                        egui::ComboBox::from_id_salt("create_instance_avatar_gate").selected_text(gate_label).show_ui(ui, |ui| {
                            for (value, label) in [("", "None"), ("Poor", "Poor or better"), ("Medium", "Medium or better"), ("Good", "Good only")] {
                                ui.selectable_value(&mut self.create_instance_form.avatar_gate, value.into(), label);
                            }
                        });
                        ui.end_row();
                        ui.label("Instance name");
                        ui.add(egui::TextEdit::singleline(&mut self.create_instance_form.display_name).desired_width(260.0).char_limit(33).hint_text("Optional, up to 32 characters"));
                        ui.end_row();
                    });
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.create_instance_form.queue_enabled, "Enable queue when full");
                        ui.checkbox(&mut self.create_instance_form.age_gate, "Require age-verified 18+ users");
                    });
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Allowed content").strong());
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.create_instance_form.content_drones, "Drones");
                        ui.checkbox(&mut self.create_instance_form.content_emoji, "Emoji");
                        ui.checkbox(&mut self.create_instance_form.content_props, "Items");
                        ui.checkbox(&mut self.create_instance_form.content_pedestals, "Pedestals");
                        ui.checkbox(&mut self.create_instance_form.content_prints, "Prints");
                        ui.checkbox(&mut self.create_instance_form.content_stickers, "Stickers");
                    });
                    if let Some(error) = &self.create_instance_error {
                        ui.add_space(8.0);
                        ui.colored_label(crate::theme::DANGER, error);
                    }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(!busy, egui::Button::new(if busy { "Creating…" } else { "Create instance" })).clicked() { submit = true; }
                        if ui.button("Cancel").clicked() { cancel = true; }
                    });
                });
            if cancel {
                open = false;
            }
            self.create_instance_open = open;
            if submit {
                self.start_create_instance();
            }
        }

        if let Some(created) = self.created_instance.clone() {
            let mut open = true;
            Self::show_fitted(ctx, egui::Window::new("VRChat instance created")
                .collapsible(false)
                .resizable(false)
                .open(&mut open), |ui| {
                    ui.label(&created.message);
                    ui.hyperlink_to("Open instance on VRChat", &created.link);
                    ui.horizontal(|ui| {
                        if ui.button("Open in browser").clicked() {
                            if let Err(error) = open::that(&created.link) {
                                self.state.append_cli_output(format!(
                                    "Could not open instance link: {error}"
                                ));
                            }
                        }
                        if ui.button("Copy link").clicked() {
                            ui.ctx().copy_text(created.link.clone());
                        }
                    });
                });
            if !open {
                self.created_instance = None;
            }
        }
    }

    fn start_create_instance(&mut self) {
        self.create_instance_error = None;
        let Some(world_id) = resolve_world_id(&self.create_instance_form.world) else {
            self.create_instance_error = Some("Paste a valid VRChat world URL or wrld_ ID.".into());
            return;
        };
        if let Err(error) = validate_instance_display_name(&self.create_instance_form.display_name)
        {
            self.create_instance_error = Some(error);
            return;
        }
        let group_id = if self.create_instance_form.kind.group() {
            let Some(id) = self
                .settings
                .as_ref()
                .and_then(|s| s.store.get_string("vrchat_group_id"))
                .filter(|id| !id.trim().is_empty())
            else {
                self.create_instance_error =
                    Some("No VRChat group ID is configured in Settings.".into());
                return;
            };
            Some(id)
        } else {
            None
        };

        let form = self.create_instance_form.clone();
        let slot = self.vrchat_slot.clone();
        let data_dir = self.data_dir.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.create_instance_rx = Some(rx);
        self.runtime_handle.spawn(async move {
            let result = async {
                let client = slot.read().await.clone().ok_or_else(|| "Celeste is not signed in to VRChat.".to_string())?;
                let current = client.get_current_user().await.map_err(|e| format!("Could not identify the signed-in VRChat account: {e}"))?;
                if let Some(group_id) = group_id.as_deref() {
                    let permission = match form.kind {
                        InstanceKind::GroupPlus => celeste_vrchat::client::PERMISSION_GROUP_INSTANCE_PLUS_CREATE,
                        InstanceKind::GroupMembers => celeste_vrchat::client::PERMISSION_GROUP_INSTANCE_OPEN_CREATE,
                        _ => celeste_vrchat::client::PERMISSION_GROUP_INSTANCE_PUBLIC_CREATE,
                    };
                    for permission in std::iter::once(permission).chain(form.age_gate.then_some(celeste_vrchat::client::PERMISSION_GROUP_INSTANCE_AGE_GATED_CREATE)) {
                        match client.self_has_group_permission(group_id, &current.id, permission).await {
                            Ok(true) => {}
                            Ok(false) => return Err(format!("The signed-in VRChat account needs the `{permission}` group permission.")),
                            Err(e) => return Err(format!("Could not check VRChat group permissions: {e}")),
                        }
                    }
                }
                let world = client.get_world(&world_id).await.map_err(|e| format!("Could not find world {world_id}: {e}"))?;
                let request = create_instance_request(&form, &world_id, group_id.as_deref().unwrap_or(&current.id))?;
                let instance = client.create_instance(&request).await.map_err(|e| format!("VRChat rejected the instance: {e}"))?;
                let returned_world = instance.world_id.as_deref().unwrap_or(&world_id);
                let raw_id = instance.instance_id.as_deref().or(instance.id.as_deref()).ok_or_else(|| "VRChat created the instance but did not return its ID.".to_string())?;
                let instance_id = raw_id.strip_prefix(&format!("{returned_world}:")).unwrap_or(raw_id);
                // Java records the creator before the matching group audit
                // event arrives so the event can be attributed correctly.
                if let Err(error) = celeste_discord::pending_moderation::PendingModeration::open(&data_dir)
                    .add_pending("group.instance.create", raw_id, &current.id)
                {
                    tracing::warn!(%error, target = raw_id, "Could not save instance-creation attribution");
                }
                Ok(CreatedInstance {
                    message: format!("Created a new instance of {}.", world.name),
                    link: format!("https://vrchat.com/home/launch?worldId={returned_world}&instanceId={instance_id}"),
                })
            }.await;
            let _ = tx.send(result);
        });
    }

    /// Port of `ScarletUI.importWG(true)`: pick a `.csv` or `.json` file
    /// and import it over the current watched groups.
    fn import_groups_from_file(&mut self) {
        if self.import_groups_file_rx.is_some() {
            self.state
                .append_cli_output("Import groups: a file picker is already open.");
            return;
        }

        self.state
            .append_cli_output("Import groups: opening file picker...");
        let (tx, rx) = std::sync::mpsc::channel();
        self.runtime_handle.spawn(async move {
            // The synchronous rfd API drives the XDG portal from egui's UI
            // thread. A portal panic there closes the entire application.
            // Keep the dialog and file I/O on the async runtime instead.
            let picked = rfd::AsyncFileDialog::new()
                .set_title("Import watched groups")
                .add_filter("CSV or JSON", &["csv", "json"])
                .pick_file()
                .await;
            let result = match picked {
                None => Ok(None),
                Some(file) => {
                    let path = file.path().to_path_buf();
                    match tokio::fs::read(&path).await {
                        Ok(contents) => {
                            let extension = path
                                .extension()
                                .and_then(|extension| extension.to_str())
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            Ok(Some((extension, contents, path.display().to_string())))
                        }
                        Err(err) => Err(format!("could not read {}: {err}", path.display())),
                    }
                }
            };
            let _ = tx.send(result);
        });
        self.import_groups_file_rx = Some(rx);
    }

    /// Port of `ScarletUI.importWG(false)`: fetch the CSV/JSON from a URL
    /// and import it. The fetch goes through the same public-only guard as
    /// every other user-supplied URL (Java's `HttpURLInputStream.PUBLIC_ONLY`),
    /// so it can't be pointed at something on the local network.
    fn import_groups_from_url(&mut self, url: String) {
        // Java's own branch picks the format from the URL text.
        let lower = url.to_ascii_lowercase();
        let extension = if lower.contains(".csv") {
            "csv"
        } else if lower.contains(".json") {
            "json"
        } else {
            self.state.append_cli_output(
                "Import groups: unrecognized file type (expected .csv or .json in the URL).",
            );
            return;
        };

        self.state
            .append_cli_output(format!("Import groups: fetching {url}..."));
        let (tx, rx) = std::sync::mpsc::channel();
        self.runtime_handle.spawn(async move {
            // 8 MiB is far beyond any real watched-group list and keeps a
            // hostile response from exhausting memory.
            let result =
                celeste_discord::url_guard::download_public_text(&url, 8 * 1024 * 1024).await;
            let _ = tx.send(result);
        });
        self.import_groups_rx = Some((extension.to_string(), rx));
    }

    /// Applies a fetched or read import, whichever format it is.
    fn apply_group_import(&mut self, extension: &str, contents: &[u8], source: &str) {
        let result = match extension {
            "csv" => self.watched_groups.import_legacy_csv(contents),
            "json" => self.watched_groups.import_json(contents),
            other => {
                self.state.append_cli_output(format!(
                    "Import groups: unrecognized file type \"{other}\"."
                ));
                return;
            }
        };
        match result {
            Ok(count) => self
                .state
                .append_cli_output(format!("Imported watched groups from {source}: {count}.")),
            Err(err) => self
                .state
                .append_cli_output(format!("Import groups failed ({source}): {err}")),
        }
    }

    /// The URL question, and the result of a fetch started by it.
    fn import_groups_windows(&mut self, ctx: &egui::Context) {
        if self.import_groups_url_open {
            let mut open = true;
            let mut submit = false;
            Self::show_fitted(ctx, egui::Window::new("Import from a URL")
                .collapsible(false)
                .resizable(false)
                .open(&mut open), |ui| {
                    ui.label("URL of a CSV or JSON watched-group list:");
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.import_groups_url)
                            .desired_width(420.0)
                            .hint_text("https://..."),
                    );
                    ui.horizontal(|ui| {
                        submit = ui.button("Import").clicked()
                            || (response.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                        if ui.button("Cancel").clicked() {
                            self.import_groups_url.clear();
                            self.import_groups_url_open = false;
                        }
                    });
                });
            if !open {
                self.import_groups_url_open = false;
            }
            if submit {
                let url = self.import_groups_url.trim().to_string();
                self.import_groups_url_open = false;
                self.import_groups_url.clear();
                if url.is_empty() {
                    self.state.append_cli_output("Import groups: canceled.");
                } else {
                    self.import_groups_from_url(url);
                }
            }
        }

        if let Some(rx) = &self.import_groups_file_rx {
            match rx.try_recv() {
                Ok(result) => {
                    self.import_groups_file_rx = None;
                    match result {
                        Ok(Some((extension, contents, source))) => {
                            self.apply_group_import(&extension, &contents, &source);
                        }
                        Ok(None) => self.state.append_cli_output("Import groups: canceled."),
                        Err(err) => self
                            .state
                            .append_cli_output(format!("Import groups failed: {err}")),
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.import_groups_file_rx = None;
                    self.state.append_cli_output(
                        "Import groups failed: the system file picker stopped unexpectedly.",
                    );
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some((extension, rx)) = &self.import_groups_rx {
            match rx.try_recv() {
                Ok(result) => {
                    let extension = extension.clone();
                    self.import_groups_rx = None;
                    match result {
                        Ok(text) => self.apply_group_import(&extension, text.as_bytes(), "the URL"),
                        Err(err) => self
                            .state
                            .append_cli_output(format!("Import groups failed: {err}")),
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.import_groups_rx = None;
                    self.state.append_cli_output(
                        "Import groups failed: the URL download stopped unexpectedly.",
                    );
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    /// Intentional sections based on Java's `SETTINGS_SECTIONS`, while the
    /// six-category sidebar remains the more compact Rust navigation.
    fn setting_group(id: &str) -> &'static str {
        if matches!(
            id,
            "graphics_renderer"
                | "ui_left_player_dim_percent"
                | "ui_accent_headers"
        ) {
            "Appearance"
        } else if id.starts_with("ui_")
            || matches!(
                id,
                "vibecoded_notice_acknowledged"
                    | "setup_profile_prompted"
                    | "discord_setup_prompted"
                    | "vrchat_setup_prompted"
            )
        {
            "Interface"
        } else if id.starts_with("enforce_instances")
            || matches!(
                id,
                "vrchat_client_launch_on_instance_create" | "instance_follow_fast_poll_seconds"
            )
        {
            "Instance enforcement"
        } else if id.starts_with("advisory_") {
            "Advisories"
        } else if id.starts_with("tts_") {
            "Text to speech"
        } else if id.starts_with("toast_") || id.starts_with("notify_") {
            "Desktop notifications"
        } else if id.starts_with("discord_ping_outstanding_") {
            "Outstanding moderation"
        } else if matches!(
            id,
            "verified_role_snowflake"
                | "members_role_snowflake"
                | "auto_invite_group_on_verify"
                | "link_vrchat_manual_verify_message"
                | "auto_invite_group_id"
                | "announce_verify_complete"
        ) {
            "Verification"
        } else if id.starts_with("discord_") || id.starts_with("moderation_summary_") {
            "Discord"
        } else if id.starts_with("custom_avatar_") {
            "Avatar search"
        } else if id.starts_with("cache_") {
            "Cache cleanup"
        } else if id.starts_with("audit_")
            || id.starts_with("moderation_")
            || id.starts_with("heuristic")
            || id.starts_with("outstanding")
            || matches!(id, "timed_bans_enabled" | "auto_close_bot_instance_minutes")
        {
            "Moderation"
        } else {
            "General"
        }
    }

    fn notification_matrix_id(id: &str) -> bool {
        const IDS: [&str; 16] = [
            "tts_announce_watched_users",
            "toast_notify_watched_users",
            "tts_announce_watched_groups",
            "toast_notify_watched_groups",
            "tts_announce_watched_avatars",
            "toast_notify_watched_avatars",
            "tts_announce_new_players",
            "toast_notify_new_players",
            "tts_announce_mixed_character_names",
            "toast_notify_mixed_character_names",
            "tts_announce_votes_to_kick",
            "toast_notify_votes_to_kick",
            "tts_announce_suspicious_pronouns",
            "toast_notify_suspicious_pronouns",
            "toast_notify_moderation",
            "toast_notify_staff",
        ];
        IDS.contains(&id)
    }

    /// A sidebar click is navigation, even if the user previously searched
    /// for a setting. Leaving the global query active made the heading and
    /// selected button change while the same cross-category search results
    /// stayed on screen, which made every category button appear broken.
    fn activate_settings_category(
        current: &mut SettingCategory,
        search: &mut String,
        selected: SettingCategory,
    ) {
        *current = selected;
        search.clear();
    }

    /// The action cards contain buttons rather than registry-backed values,
    /// so they need their own search metadata. Without this, searching for an
    /// action such as "import" hid the very button the user was looking for.
    fn settings_action_matches(category: SettingCategory, query: &str) -> bool {
        let searchable = match category {
            SettingCategory::General => {
                "appearance ui scale accent colour color pronoun validation good bad list reload"
            }
            SettingCategory::System => {
                "system data folder open move import scarlet legacy migration cache cleanup restart celeste reset vrchat credentials session linux desktop application launcher shortcut menu install"
            }
            SettingCategory::Notifications => {
                "audio sound output device speaker headphones mixer control panel windows settings pavucontrol pipewire pulse tts"
            }
            SettingCategory::Discord => {
                "discord reset connection token guild server setup"
            }
            SettingCategory::Integrations => {
                "integrations avatar search database provider manage"
            }
            _ => return false,
        };
        searchable.contains(query)
    }

    fn has_settings_actions(category: SettingCategory) -> bool {
        matches!(
            category,
            SettingCategory::General
                | SettingCategory::System
                | SettingCategory::Notifications
                | SettingCategory::Discord
                | SettingCategory::Integrations
        )
    }

    fn render_notification_matrix(
        &self,
        ui: &mut egui::Ui,
        descriptors: &[std::sync::Arc<dyn SettingDescriptor>],
    ) {
        const ROWS: [(&str, Option<&str>, Option<&str>); 9] = [
            (
                "Watched user",
                Some("tts_announce_watched_users"),
                Some("toast_notify_watched_users"),
            ),
            (
                "Watched group",
                Some("tts_announce_watched_groups"),
                Some("toast_notify_watched_groups"),
            ),
            (
                "Watched avatar",
                Some("tts_announce_watched_avatars"),
                Some("toast_notify_watched_avatars"),
            ),
            (
                "New player",
                Some("tts_announce_new_players"),
                Some("toast_notify_new_players"),
            ),
            (
                "Mixed-character name",
                Some("tts_announce_mixed_character_names"),
                Some("toast_notify_mixed_character_names"),
            ),
            (
                "Vote to kick",
                Some("tts_announce_votes_to_kick"),
                Some("toast_notify_votes_to_kick"),
            ),
            (
                "Suspicious pronouns",
                Some("tts_announce_suspicious_pronouns"),
                Some("toast_notify_suspicious_pronouns"),
            ),
            ("Moderation action", None, Some("toast_notify_moderation")),
            ("Staff activity", None, Some("toast_notify_staff")),
        ];
        let find = |id: &str| descriptors.iter().find(|descriptor| descriptor.id() == id);
        Self::card_frame().show(ui, |ui| {
            ui.label(self.section_title("Event notifications").size(crate::theme::TEXT_HEADING));
            ui.label(
                egui::RichText::new("Choose how each event should get your attention.")
                    .small()
                    .weak(),
            );
            ui.add_space(8.0);
            egui::Grid::new("notification_matrix")
                .num_columns(3)
                .spacing([24.0, 7.0])
                .striped(true)
                .show(ui, |ui| {
                    ui.strong("Event");
                    ui.strong("Voice");
                    ui.strong("Desktop");
                    ui.end_row();
                    for (label, voice_id, desktop_id) in ROWS {
                        ui.label(label);
                        for id in [voice_id, desktop_id] {
                            if let Some(descriptor) = id.and_then(find) {
                                let mut enabled = descriptor.get_as_string() == "true";
                                if ui.checkbox(&mut enabled, "").changed() {
                                    descriptor.set_from_string(&enabled.to_string(), "ui");
                                }
                            } else {
                                ui.weak("--");
                            }
                        }
                        ui.end_row();
                    }
                });
        });
    }

    fn managed_clients_tab(&mut self, ui: &mut egui::Ui) {
        // The form for a slot is taller than most windows.
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.managed_clients_content(ui));
    }

    fn managed_clients_content(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_max_width((ui.available_width() - 180.0).max(120.0));
                ui.heading(self.section_title("Managed VRChat clients"));
                ui.label(
                    egui::RichText::new(
                        "Keep VRChat processes in exact group instances without signing those accounts into Celeste.",
                    )
                    .weak(),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(self.primary_button("+ Add coverage slot"))
                    .clicked()
                {
                    let used = self
                        .managed_clients
                        .list()
                        .into_iter()
                        .map(|slot| slot.profile)
                        .collect::<std::collections::HashSet<_>>();
                    // Start at 1: profile 0 belongs to a manually launched
                    // client and to the legacy instance follow, and the slot
                    // validator rejects it.
                    let profile = (1..).find(|profile| !used.contains(profile)).unwrap_or(1);
                    self.managed_client_edit_location.clear();
                    self.managed_client_edit = Some(
                        celeste_vrchat::managed_clients::ManagedClientSlot {
                            profile,
                            ..Default::default()
                        },
                    );
                    self.managed_client_error = None;
                }
            });
        });
        ui.add_space(8.0);
        Self::inset_frame().show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(crate::theme::INFO, "Normal Steam/EAC launch only");
                ui.separator();
                ui.label("Celeste identifies each client by its numeric VRChat --profile value.");
                ui.separator();
                ui.label(
                    "A VRChat-wide API outage pauses recovery instead of restarting every client.",
                );
                ui.separator();
                ui.label("Automatic instance replacement is opt-in per slot.");
            });
        });
        ui.add_space(10.0);

        if self.managed_client_edit.is_some() {
            let mut save_requested = false;
            let mut cancel_requested = false;
            Self::card_frame().show(ui, |ui| {
                let slot = self.managed_client_edit.as_mut().expect("checked above");
                ui.label(egui::RichText::new(if self.managed_clients.list().iter().any(|saved| saved.id == slot.id) {
                    "Edit coverage slot"
                } else {
                    "New coverage slot"
                }).strong().size(crate::theme::TEXT_HEADING));
                ui.add_space(7.0);
                egui::Grid::new("managed_client_fields")
                    .num_columns(2)
                    .spacing([16.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("Slot name");
                        ui.add(egui::TextEdit::singleline(&mut slot.label).desired_width(420.0));
                        ui.end_row();
                        ui.label("Local profile");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut slot.profile).range(1..=999).speed(1));
                            ui.weak("VRChat --profile number; each slot must be unique (0 is reserved)");
                        });
                        ui.end_row();
                        ui.label("Expected account ID (optional)");
                        ui.add(
                            egui::TextEdit::singleline(&mut slot.expected_user_id)
                                .desired_width(420.0)
                                .hint_text("usr_…; no password or account sign-in required"),
                        );
                        ui.end_row();
                        ui.label("Account label");
                        ui.add(
                            egui::TextEdit::singleline(&mut slot.expected_display_name)
                                .desired_width(420.0)
                                .hint_text("Optional display name for operators"),
                        );
                        ui.end_row();
                        ui.label("Assigned instance");
                        ui.add(
                            egui::TextEdit::singleline(&mut slot.desired_location)
                                .desired_width(420.0)
                                .hint_text("wrld_…:instance… or VRChat launch URL"),
                        );
                        ui.end_row();
                    });
                ui.label(
                    egui::RichText::new(
                        "Without an account ID, Celeste can restart a stopped profile into its assigned instance, but it will not move a running process because it cannot safely confirm who or where it is.",
                    )
                    .small()
                    .weak(),
                );
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut slot.enabled, "Manage this slot");
                    ui.checkbox(&mut slot.auto_restart, "Restart after crash/disconnect");
                    ui.checkbox(
                        &mut slot.auto_recreate_instance,
                        "Create a replacement when its instance expires",
                    );
                });

                if slot.auto_recreate_instance {
                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(7.0);
                    ui.label(egui::RichText::new("Replacement instance template").strong());
                    ui.weak("Celeste uses this only after the exact assigned group instance disappears.");
                    ui.add_space(5.0);
                    egui::Grid::new("managed_client_template")
                        .num_columns(2)
                        .spacing([16.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("World URL or ID");
                            ui.add(egui::TextEdit::singleline(&mut slot.template.world_id).desired_width(420.0));
                            ui.end_row();
                            ui.label("Who can join");
                            egui::ComboBox::from_id_salt("managed_access")
                                .selected_text(match slot.template.group_access_type.as_str() {
                                    "plus" => "Group Plus",
                                    "members" => "Group Members",
                                    _ => "Group Public",
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut slot.template.group_access_type, "public".into(), "Group Public");
                                    ui.selectable_value(&mut slot.template.group_access_type, "plus".into(), "Group Plus");
                                    ui.selectable_value(&mut slot.template.group_access_type, "members".into(), "Group Members");
                                });
                            ui.end_row();
                            ui.label("Region");
                            egui::ComboBox::from_id_salt("managed_region")
                                .selected_text(match slot.template.region.as_str() {
                                    "use" => "US East",
                                    "eu" => "Europe",
                                    "jp" => "Japan",
                                    _ => "US West",
                                })
                                .show_ui(ui, |ui| {
                                    for (value, label) in [("us", "US West"), ("use", "US East"), ("eu", "Europe"), ("jp", "Japan")] {
                                        ui.selectable_value(&mut slot.template.region, value.into(), label);
                                    }
                                });
                            ui.end_row();
                            ui.label("Instance name");
                            ui.add(egui::TextEdit::singleline(&mut slot.template.display_name).char_limit(32).desired_width(300.0));
                            ui.end_row();
                        });
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut slot.template.queue_enabled, "Enable queue when full");
                        ui.checkbox(&mut slot.template.age_gate, "Require age-verified 18+");
                    });
                }

                if let Some(error) = &self.managed_client_error {
                    ui.add_space(7.0);
                    ui.colored_label(crate::theme::DANGER, error);
                }
                ui.add_space(9.0);
                ui.horizontal(|ui| {
                    if ui.button("Save slot").clicked() {
                        save_requested = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel_requested = true;
                    }
                });
            });
            ui.add_space(10.0);

            if save_requested {
                let mut slot = self.managed_client_edit.clone().expect("edit exists");
                // Celeste may have replaced the instance while this was
                // open. Unless it was edited here, keep the newer one.
                if slot.desired_location == self.managed_client_edit_location {
                    if let Some(saved) = self.managed_clients.list().into_iter().find(|saved| saved.id == slot.id) {
                        slot.desired_location = saved.desired_location;
                    }
                }
                if !slot.desired_location.trim().is_empty() {
                    match resolve_instance_location(&slot.desired_location) {
                        Some(location) => slot.desired_location = location,
                        None => {
                            self.managed_client_error = Some(
                                "Paste a full wrld_…:instance… location or VRChat launch URL."
                                    .into(),
                            );
                            return;
                        }
                    }
                }
                if !slot.template.world_id.trim().is_empty() {
                    match resolve_world_id(&slot.template.world_id) {
                        Some(world) => slot.template.world_id = world,
                        None => {
                            self.managed_client_error = Some(
                                "The replacement template needs a valid wrld_ ID or world URL."
                                    .into(),
                            );
                            return;
                        }
                    }
                }
                match self.managed_clients.upsert(slot) {
                    Ok(()) => {
                        self.managed_client_edit = None;
                        self.managed_client_error = None;
                    }
                    Err(error) => self.managed_client_error = Some(error.to_string()),
                }
            } else if cancel_requested {
                self.managed_client_edit = None;
                self.managed_client_error = None;
            }
        }

        let slots = self.managed_clients.list();
        if slots.is_empty() {
            self.managed_profile_pids.clear();
            self.managed_profile_scan_at = None;
            Self::card_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(120.0);
                ui.vertical_centered(|ui| {
                    ui.add_space(24.0);
                    ui.label(egui::RichText::new("No managed clients yet").strong().size(crate::theme::TEXT_HEADING));
                    ui.label("Add one slot for each numeric VRChat profile and instance Celeste should keep covered.");
                });
            });
            return;
        }

        let enabled_profiles = slots
            .iter()
            .filter(|slot| slot.enabled)
            .map(|slot| slot.profile)
            .collect::<Vec<_>>();
        if enabled_profiles.is_empty() {
            self.managed_profile_pids.clear();
            self.managed_profile_scan_at = None;
        } else {
            let scan_due = self
                .managed_profile_scan_at
                .is_none_or(|last| last.elapsed() >= std::time::Duration::from_secs(3));
            if scan_due {
                self.managed_profile_pids =
                    celeste_vrchat::launch::profile_pids_for(&enabled_profiles);
                self.managed_profile_scan_at = Some(std::time::Instant::now());
            }
        }

        let mut edit = None;
        let mut toggle = None;
        let mut stop = None;
        let mut remove = None;
        for slot in slots {
            Self::card_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new(&slot.label)
                                .strong()
                                .size(crate::theme::TEXT_HEADING),
                        );
                        let account = if slot.expected_display_name.trim().is_empty() {
                            slot.expected_user_id.as_str()
                        } else {
                            slot.expected_display_name.as_str()
                        };
                        ui.label(
                            egui::RichText::new(format!(
                                "Profile {}  |  {}",
                                slot.profile,
                                if account.is_empty() {
                                    "identity check disabled"
                                } else {
                                    account
                                }
                            ))
                            .small()
                            .weak(),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.colored_label(
                            if slot.enabled {
                                crate::theme::OK
                            } else {
                                crate::theme::TEXT_MUTED
                            },
                            if slot.enabled { "Managed" } else { "Disabled" },
                        );
                    });
                });
                ui.add_space(7.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(&slot.last_status).strong());
                    ui.separator();
                    if slot.enabled {
                        let pids = self
                            .managed_profile_pids
                            .get(&slot.profile)
                            .map(Vec::as_slice)
                            .unwrap_or_default();
                        ui.label(if pids.is_empty() {
                            "Process stopped".into()
                        } else {
                            format!(
                                "PID {}",
                                pids.iter()
                                    .map(u32::to_string)
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        });
                    } else {
                        ui.weak("Process monitoring off");
                    }
                });
                if !slot.desired_location.is_empty() {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&slot.desired_location)
                                .monospace()
                                .small(),
                        )
                        .truncate()
                        .show_tooltip_when_elided(false),
                    )
                    .on_hover_text(&slot.desired_location);
                }
                if !slot.last_error.is_empty() {
                    ui.colored_label(crate::theme::WARN, &slot.last_error);
                }
                ui.add_space(7.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Edit").clicked() {
                        edit = Some(slot.clone());
                    }
                    if ui
                        .button(if slot.enabled { "Disable" } else { "Enable" })
                        .clicked()
                    {
                        toggle = Some(slot.clone());
                    }
                    if ui
                        .button("Stop & disable")
                        .on_hover_text("Stops only this numeric VRChat profile")
                        .clicked()
                    {
                        stop = Some(slot.clone());
                    }
                    if ui
                        .button("Forget slot")
                        .on_hover_text("Stops managing it; does not close VRChat")
                        .clicked()
                    {
                        remove = Some(slot.id.clone());
                    }
                });
            });
            ui.add_space(8.0);
        }
        if let Some(slot) = edit {
            self.managed_client_edit_location = slot.desired_location.clone();
            self.managed_client_edit = Some(slot);
            self.managed_client_error = None;
        }
        if let Some(mut slot) = toggle {
            slot.enabled = !slot.enabled;
            if let Err(error) = self.managed_clients.upsert(slot) {
                self.managed_client_error = Some(error.to_string());
            } else {
                self.managed_profile_scan_at = None;
            }
        }
        if let Some(mut slot) = stop {
            slot.enabled = false;
            if let Err(error) = self.managed_clients.upsert(slot.clone()) {
                self.managed_client_error = Some(error.to_string());
            } else if let Err(error) = celeste_vrchat::launch::stop_profile(slot.profile) {
                self.managed_client_error = Some(error.to_string());
            }
        }
        if let Some(id) = remove {
            if let Err(error) = self.managed_clients.remove(&id) {
                self.managed_client_error = Some(error.to_string());
            }
        }
    }

    /// How long group audit polling has been stuck, when it is stuck.
    ///
    /// `None` while polling is working *and* while it is not expected to
    /// run at all — no VRChat sign-in, or no group configured. A log-only
    /// install is a supported way to run Celeste, and warning one that its
    /// moderation posts have stalled would teach everybody to ignore this
    /// indicator within a day.
    ///
    /// How long moderation has not been reaching Discord, if that is
    /// happening at all.
    ///
    /// Measured as time since the last **successful poll**, not since the
    /// audit cursor last moved. The cursor only advances when VRChat
    /// returns new entries, so keying off it meant any group that went a
    /// few minutes without a kick, warn or ban -- which is most groups,
    /// most of the time -- was told its moderation had stalled. An
    /// indicator that cries wolf on a quiet evening is worse than none at
    /// all, because it teaches people to ignore the real one.
    fn audit_polling_stalled_for(&mut self) -> Option<std::time::Duration> {
        let settings = self.settings.as_ref()?;
        let group = settings
            .store
            .get_string(celeste_vrchat::client::GROUP_ID_KEY)
            .unwrap_or_default();
        if group.trim().is_empty() {
            return None;
        }
        if !self.state.connection_status().contains("signed in as") {
            self.audit_watch_started = None;
            return None;
        }
        let interval = settings.audit_polling_interval.get().clamp(10, 300) as u64;
        let waited = match self.celeste_data.since_audit_poll_succeeded() {
            Some(since_last) => since_last,
            // Nothing has polled yet in this run. Measure from when
            // polling was first expected, so a poller that never starts at
            // all is still reported rather than excused forever.
            None => self
                .audit_watch_started
                .get_or_insert_with(std::time::Instant::now)
                .elapsed(),
        };
        (waited >= audit_stall_threshold(interval)).then_some(waited)
    }

    fn settings_tab(&mut self, ui: &mut egui::Ui) {
        let Some(settings) = &self.settings else {
            ui.label("Settings unavailable (no settings store attached).");
            return;
        };
        let all = settings.registry.all();
        let query = self.settings_search.trim().to_lowercase();

        // Everything the current filter shows, so the sidebar counts and the
        // "nothing here" message agree with the list.
        let visible: Vec<_> = all
            .iter()
            .filter(|descriptor| {
                query.is_empty()
                    || descriptor.name().to_lowercase().contains(&query)
                    || descriptor.id().to_lowercase().contains(&query)
            })
            .collect();

        let settings_sidebar = egui::Panel::left("settings_categories")
            .resizable(false)
            .exact_size(176.0)
            .frame(
                egui::Frame::NONE
                    .fill(crate::theme::PANEL)
                    .inner_margin(egui::Margin::same(crate::theme::PANEL_PAD)),
            )
            .show(ui, |ui| {
                ui.label(egui::RichText::new("SETTINGS").strong().small().weak());
                ui.add_space(5.0);
                for category in SettingCategory::ALL {
                    let mut count = visible.iter().filter(|d| d.category() == category).count();
                    // Count the category's action card as an available result.
                    // This avoids labels such as "System (0)" while that page
                    // contains important controls including legacy import.
                    if (query.is_empty() && Self::has_settings_actions(category))
                        || (!query.is_empty() && Self::settings_action_matches(category, &query))
                    {
                        count += 1;
                    }
                    let label = if count == 0 {
                        egui::RichText::new(format!("{}  ({count})", category.label())).weak()
                    } else {
                        egui::RichText::new(format!("{}  ({count})", category.label()))
                    };
                    let selected = self.settings_category == category;
                    let response = ui.add_sized(
                        [ui.available_width(), 32.0],
                        egui::Button::new(label)
                            .selected(selected)
                            .stroke(egui::Stroke::NONE),
                    );
                    if response.clicked() {
                        // Leaving the category destroys every text field in
                        // it, and egui delivers no focus-loss event for a
                        // widget that simply stops being drawn — so anything
                        // typed and not yet committed would vanish. Write it
                        // before navigating away.
                        self.flush_pending_setting_edits();
                        Self::activate_settings_category(
                            &mut self.settings_category,
                            &mut self.settings_search,
                            category,
                        );
                    }
                }
            });
        self.tutorial_layout.settings_sidebar = Some(settings_sidebar.response.rect);

        let settings_content = egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(crate::theme::INK)
                    .inner_margin(egui::Margin::same(crate::theme::PANEL_PAD)),
            )
            .show(ui, |ui| {
                let category = self.settings_category;

                ui.horizontal(|ui| {
                    ui.heading(self.section_title(category.label()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // The field needs a stable id of its own. egui derives
                        // one from the widget's position in the layout
                        // otherwise, and the "Clear" button below is
                        // conditional: typing the first character makes it
                        // appear, which shifts the field, which changes its
                        // derived id — so egui saw a different widget and took
                        // the keyboard focus away after exactly one keystroke.
                        //
                        // Drawn before the button as well, so that in this
                        // right-to-left layout the field keeps the same
                        // position whether or not the button is there, and
                        // doesn't jump sideways as you type.
                        ui.add(
                            egui::TextEdit::singleline(&mut self.settings_search)
                                .id(settings_search_id())
                                .desired_width(220.0)
                                .hint_text("Search all settings"),
                        );
                        if !self.settings_search.is_empty()
                            && ui.button("Clear").on_hover_text("Clear search").clicked()
                        {
                            self.settings_search.clear();
                            // Hand focus back rather than leaving the caret
                            // nowhere after the button disappears.
                            ui.memory_mut(|memory| memory.request_focus(settings_search_id()));
                        }
                    });
                });
                ui.separator();

                // A search looks across every category; otherwise this is the
                // selected one.
                let mut rows: Vec<_> = if query.is_empty() {
                    visible
                        .iter()
                        .filter(|d| d.category() == category)
                        .copied()
                        .collect()
                } else {
                    visible.clone()
                };
                let show_notification_matrix =
                    query.is_empty() && category == SettingCategory::Notifications;
                let matching_action_categories: Vec<_> = if query.is_empty() {
                    Vec::new()
                } else {
                    SettingCategory::ALL
                        .into_iter()
                        .filter(|category| Self::settings_action_matches(*category, &query))
                        .collect()
                };
                if show_notification_matrix {
                    rows.retain(|descriptor| !Self::notification_matrix_id(descriptor.id()));
                }

                const SECTION_ORDER: [&str; 15] = [
                    "Appearance",
                    "Interface",
                    "Instance enforcement",
                    "Moderation",
                    "Advisories",
                    "Text to speech",
                    "Desktop notifications",
                    "Discord",
                    "Verification",
                    "Outstanding moderation",
                    "Avatar search",
                    "Cache cleanup",
                    "VRChat credentials",
                    "CLI",
                    "General",
                ];
                rows.sort_by_key(|descriptor| {
                    SECTION_ORDER
                        .iter()
                        .position(|section| *section == Self::setting_group(descriptor.id()))
                        .unwrap_or(SECTION_ORDER.len())
                });

                if rows.is_empty()
                    && !show_notification_matrix
                    && matching_action_categories.is_empty()
                {
                    ui.add_space(12.0);
                    ui.weak(if query.is_empty() {
                        "No settings in this category.".to_string()
                    } else {
                        format!("Nothing matches \"{}\".", self.settings_search.trim())
                    });
                    return;
                }

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if show_notification_matrix {
                            ui.add_space(10.0);
                            self.render_notification_matrix(ui, &all);
                            ui.add_space(12.0);
                        }

                        let mut start = 0;
                        while start < rows.len() {
                            let group = Self::setting_group(rows[start].id());
                            let mut end = start + 1;
                            while end < rows.len() && Self::setting_group(rows[end].id()) == group {
                                end += 1;
                            }
                            Self::card_frame().show(ui, |ui| {
                                ui.label(self.section_title(group).size(crate::theme::TEXT_HEADING));
                                ui.add_space(5.0);
                                for (offset, descriptor) in rows[start..end].iter().enumerate() {
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.set_width(
                                                (ui.available_width() - CONTROL_WIDTH).max(120.0),
                                            );
                                            ui.label(descriptor.name());
                                            // The raw id used to be printed here.
                                            // That tells you how the setting is
                                            // stored — the one thing someone
                                            // deciding whether to change it does
                                            // not need — while leaving "what
                                            // happens if I turn this on?"
                                            // unanswered. The description answers
                                            // it; the id stays on hover, where it
                                            // is still useful for `/settings edit`.
                                            let hover = format!(
                                                "{}\nUse this id with /settings edit in Discord",
                                                descriptor.id()
                                            );
                                            if let Some(description) =
                                                celeste_core::settings::help::describe(
                                                    descriptor.id(),
                                                )
                                            {
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(description)
                                                            .size(crate::theme::TEXT_SM)
                                                            .color(crate::theme::TEXT_MUTED),
                                                    )
                                                    .wrap(),
                                                )
                                                .on_hover_text(hover);
                                            }
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                self.render_setting_control(ui, descriptor);
                                            },
                                        );
                                    });
                                    if offset + 1 < end - start {
                                        ui.add_space(3.0);
                                        ui.separator();
                                        ui.add_space(3.0);
                                    }
                                }
                            });
                            ui.add_space(10.0);
                            start = end;
                        }
                        if query.is_empty() {
                            self.render_settings_actions(ui, category);
                        } else {
                            for action_category in matching_action_categories {
                                self.render_settings_actions(ui, action_category);
                            }
                        }
                        ui.add_space(4.0);
                    });
            });
        self.tutorial_layout.settings_content = Some(settings_content.response.rect);
    }

    /// Java registers these as `FileValuedVoid` rows. They are UI actions,
    /// not stored values, so keep them beside the registry-backed controls.
    fn render_settings_actions(&mut self, ui: &mut egui::Ui, category: SettingCategory) {
        if !matches!(
            category,
            SettingCategory::General
                | SettingCategory::System
                | SettingCategory::Notifications
                | SettingCategory::Discord
                | SettingCategory::Integrations
        ) {
            return;
        }
        ui.add_space(2.0);
        Self::card_frame().show(ui, |ui| {
            ui.label(self.section_title("Actions").size(crate::theme::TEXT_HEADING));
            ui.add_space(5.0);
            match category {
                SettingCategory::General => {
                    ui.label("Appearance");
                    ui.horizontal(|ui| {
                        if ui.button("Set UI scale").clicked() {
                            self.ui_scale_percent = self.ui_scale * 100.0;
                            self.ui_scale_open = true;
                        }
                        if ui.button("Choose accent colour").clicked() {
                            self.accent_edit = [self.accent.r(), self.accent.g(), self.accent.b()];
                            self.accent_open = true;
                        }
                    });
                    ui.add_space(8.0);
                    ui.label("Pronoun validation lists");
                    ui.horizontal(|ui| {
                        if ui.button("Edit good list").clicked() {
                            if let Err(error) = open::that(&self.pronoun_lists.good_file) { self.state.append_cli_output(format!("Could not open good_pronoun.json: {error}")); }
                        }
                        if ui.button("Edit bad list").clicked() {
                            if let Err(error) = open::that(&self.pronoun_lists.bad_file) { self.state.append_cli_output(format!("Could not open bad_pronoun.json: {error}")); }
                        }
                        if ui.button("Reload lists").clicked() {
                            self.pronoun_lists.load();
                            let (good, bad) = self.pronoun_lists.counts();
                            let message = format!("Pronoun lists reloaded: {good} good, {bad} bad entries.");
                            self.state.append_cli_output(&message);
                            self.settings_notice = Some(message);
                        }
                    });
                    ui.label(egui::RichText::new("Edit either file, then reload it here. New player checks use the updated lists immediately.").small().weak());
                }
                SettingCategory::System => {
                    // Where the data lives is the one setting you cannot
                    // find from inside the app without being told, because
                    // it is resolved before any settings file is read.
                    ui.label("Data folder");
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(self.data_dir.display().to_string())
                                .size(crate::theme::TEXT_SM)
                                .color(crate::theme::TEXT_DIM),
                        )
                        .truncate()
                        .show_tooltip_when_elided(false),
                    )
                    .on_hover_text(self.data_dir.display().to_string());
                    ui.horizontal(|ui| {
                        if ui.button("Open folder").clicked() {
                            if let Err(error) = open::that(&self.data_dir) {
                                self.state.append_cli_output(format!(
                                    "Could not open the data folder: {error}"
                                ));
                            }
                        }
                        if ui.button("Move data folder...").clicked() {
                            self.begin_move_data_dir();
                        }
                        if ui.button("Import Scarlet data...").clicked() {
                            self.begin_legacy_import();
                        }
                    });
                    ui.label(
                        egui::RichText::new(
                            "Settings, logins, staff lists and watched entities live here. \
                             Moving restarts Celeste, copies them to the new folder and uses it from \
                             launch; the old folder is left in place so you can check the \
                             move worked before deleting it. Importing Scarlet is additive: \
                             existing Celeste records win, while settings and credentials are skipped.",
                        )
                        .small()
                        .weak(),
                    );
                    ui.add_space(8.0);
                    let cleanup_running = self.cache_cleanup_rx.is_some();
                    if ui
                        .add_enabled(!cleanup_running, egui::Button::new(if cleanup_running {
                            "Cache cleanup running..."
                        } else {
                            "Run cache cleanup now"
                        }))
                        .clicked()
                    {
                        self.prepare_cache_cleanup();
                    }
                    if ui.button("Restart Celeste").clicked() {
                        self.state.append_cli_output(if self.process_controller.restart() { "Restarting Celeste..." } else { "Restart is already queued" });
                    }
                    if ui.button("Open data folder").clicked() {
                        if let Err(error) = open::that(&self.data_dir) { self.state.append_cli_output(format!("Could not open data folder: {error}")); }
                    }
                    #[cfg(target_os = "linux")]
                    {
                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(8.0);
                        ui.label("Linux application launcher");
                        ui.label(
                            egui::RichText::new(
                                "Installs a private copy for this user and adds Celeste to KDE, GNOME and other Freedesktop application menus. Run this again after replacing Celeste with a newer build.",
                            )
                            .small()
                            .weak(),
                        );
                        if ui.button("Install or refresh application launcher").clicked() {
                            let message = match crate::platform::install_desktop_launcher() {
                                Ok(message) => message,
                                Err(error) => error,
                            };
                            self.state.append_cli_output(&message);
                            self.settings_notice = Some(message);
                        }
                    }
                }
                SettingCategory::Notifications => {
                    ui.label("Audio output troubleshooting");
                    ui.label(
                        egui::RichText::new(
                            "Celeste uses the operating system's current default output device. If callouts play through the wrong speakers or headset, choose the intended default device here, then test TTS again.",
                        )
                        .small()
                        .weak(),
                    );
                    ui.add_space(5.0);
                    if ui.button("Test TTS output").clicked() {
                        self.tts_route.submit_routed(
                            "settings-test",
                            "Celeste text to speech is using this audio output.",
                        );
                        self.state.append_cli_output("Submitted an audio-output test.");
                    }
                    ui.horizontal_wrapped(|ui| {
                        #[cfg(target_os = "windows")]
                        {
                            if ui.button("Open Windows Sound Settings").clicked() {
                                self.report_audio_settings_result(crate::platform::open_audio_settings(
                                    crate::platform::AudioSettingsPanel::System,
                                ));
                            }
                            if ui.button("Open classic Sound panel").clicked() {
                                self.report_audio_settings_result(crate::platform::open_audio_settings(
                                    crate::platform::AudioSettingsPanel::Classic,
                                ));
                            }
                        }
                        #[cfg(target_os = "linux")]
                        if ui.button("Open system sound controls").clicked() {
                            self.report_audio_settings_result(crate::platform::open_audio_settings(
                                crate::platform::AudioSettingsPanel::System,
                            ));
                        }
                    });
                    #[cfg(target_os = "linux")]
                    ui.label(
                        egui::RichText::new(
                            "Celeste tries your desktop's sound settings first, then pavucontrol and pwvucontrol. It will tell you if none are installed.",
                        )
                        .small()
                        .weak(),
                    );
                }
                SettingCategory::Discord => {
                    if ui.button("Reset Discord connection settings").on_hover_text("Clears the stored bot token and guild ID; setup will ask again next launch.").clicked() {
                        self.reset_confirm = Some(ResetKind::Discord);
                    }
                }
                SettingCategory::Integrations => {
                    ui.label("Avatar search databases");
                    if ui.button("Manage avatar search providers").clicked() {
                        self.open_avatar_provider_manager();
                    }
                    ui.label(egui::RichText::new("Provider changes apply to new lookups immediately. World Balancer is always excluded.").small().weak());
                }
                _ => {}
            }
            if category == SettingCategory::System {
                ui.separator();
                // Changing your mind about an integration was previously
                // only possible from inside the guided tour, which is not
                // where anyone looks for it a month later.
                if ui.button("Set up Discord and VRChat").clicked() {
                    self.open_full_setup = true;
                }
                if ui.button("Read the setup and permissions guide").clicked() {
                    self.setup_guide_open = true;
                }
                ui.label(
                    egui::RichText::new(
                        "Adds an integration you skipped at first run. Existing credentials are left alone.",
                    )
                    .small()
                    .weak(),
                );
                if ui.button("Set up VRChat on next launch").clicked() {
                    if let Some(settings) = &self.settings {
                        settings.vrchat_setup_prompted.set(Some(false), "ui");
                        self.state.append_cli_output(
                            "VRChat setup will open the next time Celeste starts. Existing credentials were left unchanged.",
                        );
                    }
                }
                if ui.button("Reset VRChat credentials and session").clicked() {
                    self.reset_confirm = Some(ResetKind::VrChat);
                }
            }
        });
        ui.add_space(10.0);
    }

    fn reset_discord_login(&self) {
        if let Some(settings) = &self.settings {
            use celeste_core::settings::registry::registry_string_encrypted;
            registry_string_encrypted(settings.encrypted.clone(), "discord.token").clear();
            registry_string_encrypted(settings.encrypted.clone(), "discord.guild_id").clear();
            if let Err(error) = self.discord_config.set_string("guildSf", None) {
                tracing::error!(%error, "Failed to clear the stored Discord server setting");
            }
            settings.discord_setup_prompted.set(Some(false), "ui");
            self.state.append_cli_output("Cleared Discord token and guild ID. Restart Celeste to configure them again.");
        }
    }

    fn reset_vrchat_login(&self) {
        if let Some(settings) = &self.settings {
            use celeste_core::settings::registry::registry_string_encrypted;
            registry_string_encrypted(settings.encrypted.clone(), celeste_vrchat::client::USERNAME_KEY).clear();
            registry_string_encrypted(settings.encrypted.clone(), celeste_vrchat::client::PASSWORD_KEY).clear();
            registry_string_encrypted(settings.encrypted.clone(), celeste_vrchat::client::TOTP_SECRET_KEY).clear();
            celeste_vrchat::client::clear_session(settings);
            celeste_vrchat::client::set_signed_out(true);
            settings.vrchat_setup_prompted.set(Some(false), "ui");
            let slot = self.vrchat_slot.clone();
            self.runtime_handle.spawn(async move { *slot.write().await = None; });
            self.state.refresh_vrchat_api_status("VRChat: credentials reset");
            self.state.append_cli_output("Cleared VRChat credentials, cached 2FA secret, and session. Restart Celeste to sign in again.");
        }
    }

    /// Asks before a saved login is erased, since nothing can bring it back.
    fn reset_confirm_window(&mut self, ctx: &egui::Context) {
        let Some(kind) = self.reset_confirm else { return };
        let (title, text) = match kind {
            ResetKind::Discord => ("Reset the Discord connection?", "This erases the saved bot token and server ID. You will need to enter both again."),
            ResetKind::VrChat => (
                "Reset the VRChat login?",
                "This erases the saved username, password, session and authenticator key. Without the key, Celeste will ask for a code each time it has to sign in again.",
            ),
        };
        let (mut confirm, mut cancel) = (false, false);
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(text);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    confirm = ui.button("Erase it").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if confirm {
            match kind {
                ResetKind::Discord => self.reset_discord_login(),
                ResetKind::VrChat => self.reset_vrchat_login(),
            }
        }
        if confirm || cancel {
            self.reset_confirm = None;
        }
    }

    fn report_audio_settings_result(&mut self, result: Result<&'static str, String>) {
        let message = match result {
            Ok(panel) => {
                format!("Opened {panel}. Choose the output device you want Celeste to use.")
            }
            Err(error) => error,
        };
        self.state.append_cli_output(&message);
        self.settings_notice = Some(message);
    }

    fn open_avatar_provider_manager(&mut self) {
        let Some(settings) = self.settings.as_ref() else {
            return;
        };
        let builtins: Vec<String> = celeste_discord::avatar_search::BUILTIN_PROVIDERS
            .iter()
            .map(|url| (*url).to_string())
            .collect();
        let selected: std::collections::HashSet<String> =
            if settings.avatar_search_providers_enabled.get() {
                settings.avatar_search_providers.get().into_iter().collect()
            } else {
                builtins.iter().cloned().collect()
            };
        let mut known = builtins;
        for url in settings.avatar_search_providers.get() {
            if !known.contains(&url) && !url.to_ascii_lowercase().contains("worldbalancer") {
                known.push(url);
            }
        }
        self.avatar_provider_choices = known
            .into_iter()
            .filter(|url| !url.to_ascii_lowercase().contains("worldbalancer"))
            .map(|url| AvatarProviderChoice {
                enabled: selected.contains(&url),
                url,
            })
            .collect();
        self.avatar_provider_input.clear();
        self.avatar_provider_error = None;
        self.avatar_providers_open = true;
    }

    fn save_avatar_provider_choices(&mut self) {
        let Some(settings) = self.settings.as_ref() else {
            return;
        };
        let selected: Vec<String> = self
            .avatar_provider_choices
            .iter()
            .filter(|choice| choice.enabled)
            .map(|choice| choice.url.clone())
            .collect();
        let defaults: std::collections::HashSet<&str> =
            celeste_discord::avatar_search::BUILTIN_PROVIDERS
                .iter()
                .copied()
                .collect();
        let selected_set: std::collections::HashSet<&str> =
            selected.iter().map(String::as_str).collect();
        let uses_defaults = selected_set == defaults;
        settings
            .avatar_search_providers
            .set(if uses_defaults { None } else { Some(selected) }, "ui");
        settings
            .avatar_search_providers_enabled
            .set(Some(!uses_defaults), "ui");
        let search = self.avatar_search.clone();
        self.runtime_handle
            .spawn(async move { search.clear_provider_state().await });
        self.settings_notice = Some(if uses_defaults {
            "Avatar search providers restored to the built-in defaults.".to_string()
        } else {
            "Avatar search providers saved. New avatar lookups use this selection immediately."
                .to_string()
        });
    }

    fn persist_ui_scale(&self) {
        if let Some(settings) = &self.settings {
            settings.store.set_object("ui_scale", &self.ui_scale);
        }
    }

    /// Reconciles Celeste's stored UI scale with egui's zoom factor.
    ///
    /// egui applies Ctrl+Plus / Ctrl+Minus / Ctrl+0 in `end_pass`, which
    /// runs *after* this. Calling `set_zoom_factor` unconditionally every
    /// frame — as this used to — queued the stored value back over the one
    /// the user had just chosen, so the window resized for a single frame
    /// and then snapped back. The keyboard is the only way out of a scale
    /// too large to read the UI with, so it has to win.
    ///
    /// Instead the stored scale is pushed into egui once, and after that
    /// the context owns it: whatever the keyboard leaves there is adopted
    /// and saved.
    fn sync_ui_scale(&mut self, ctx: &egui::Context) {
        let applied = ctx.zoom_factor();

        if !self.ui_scale_applied {
            self.ui_scale_applied = true;
            if (applied - self.ui_scale).abs() > UI_SCALE_EPSILON {
                ctx.set_zoom_factor(self.ui_scale);
            }
            return;
        }

        if (applied - self.ui_scale).abs() > UI_SCALE_EPSILON {
            // egui's own keyboard zoom allows 0.2..=5.0, which is wider
            // than Celeste stays legible across, so pull it back into
            // range. The correction lands a frame later because
            // `set_zoom_factor` only takes effect at the next pass.
            let clamped = applied.clamp(UI_SCALE_MIN, UI_SCALE_MAX);
            if (clamped - applied).abs() > UI_SCALE_EPSILON {
                ctx.set_zoom_factor(clamped);
            }
            if (clamped - self.ui_scale).abs() > UI_SCALE_EPSILON {
                self.ui_scale = clamped;
                self.ui_scale_percent = clamped * 100.0;
                // Key repeat fires many times a second and every settings
                // write rewrites settings.json, so collect the burst.
                self.ui_scale_save_due =
                    Some(std::time::Instant::now() + UI_SCALE_SAVE_DELAY);
            }
        }

        if let Some(due) = self.ui_scale_save_due {
            let now = std::time::Instant::now();
            if now >= due {
                self.ui_scale_save_due = None;
                self.persist_ui_scale();
            } else {
                // Nothing else is necessarily animating, so make sure a
                // frame happens when the write is due.
                ctx.request_repaint_after(due - now);
            }
        }
    }

    fn settings_action_windows(&mut self, ctx: &egui::Context) {
        if self.ui_scale_open {
            let mut open = true;
            let mut apply = false;
            Self::show_fitted(ctx, egui::Window::new("UI scale")
                .collapsible(false)
                .resizable(false)
                .open(&mut open), |ui| {
                    ui.label(format!("Scale: {:.0}%", self.ui_scale_percent));
                    ui.add(
                        egui::Slider::new(
                            &mut self.ui_scale_percent,
                            UI_SCALE_MIN * 100.0..=UI_SCALE_MAX * 100.0,
                        )
                        .suffix("%"),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Ctrl+Plus and Ctrl+Minus also change the scale, and Ctrl+0 resets it to 100%. Those work even when the scale is too large to read this window.",
                        )
                        .small()
                        .weak(),
                    );
                    ui.horizontal(|ui| {
                        apply = ui.button("Apply").clicked();
                        if ui.button("Cancel").clicked() {
                            self.ui_scale_open = false;
                        }
                    });
                });
            if !open {
                self.ui_scale_open = false;
            }
            if apply {
                self.ui_scale = (self.ui_scale_percent / 100.0).clamp(UI_SCALE_MIN, UI_SCALE_MAX);
                self.ui_scale_save_due = None;
                self.persist_ui_scale();
                ctx.set_zoom_factor(self.ui_scale);
                self.ui_scale_open = false;
                self.settings_notice =
                    Some(format!("UI scale set to {:.0}%.", self.ui_scale * 100.0));
            }
        }

        if self.accent_open {
            let mut open = true;
            let mut save = false;
            Self::show_fitted(ctx, egui::Window::new("Accent colour")
                .collapsible(false)
                .resizable(false)
                .open(&mut open), |ui| {
                    ui.label("Choose a preset or a custom colour.");
                    for (name, value) in [
                        ("Celeste blue", [38, 104, 170]),
                        ("Crimson", [200, 55, 65]),
                        ("Cobalt", [59, 125, 216]),
                        ("Forest", [46, 158, 91]),
                        ("Amber", [212, 130, 26]),
                        ("Violet", [124, 77, 184]),
                        ("Rose", [212, 68, 128]),
                    ] {
                        if ui
                            .selectable_label(self.accent_edit == value, name)
                            .clicked()
                        {
                            self.accent_edit = value;
                        }
                    }
                    ui.add_space(6.0);
                    ui.color_edit_button_srgb(&mut self.accent_edit);
                    ui.horizontal(|ui| {
                        save = ui.button("Apply").clicked();
                        if ui.button("Cancel").clicked() {
                            self.accent_open = false;
                        }
                    });
                });
            if !open {
                self.accent_open = false;
            }
            if save {
                self.accent = egui::Color32::from_rgb(
                    self.accent_edit[0],
                    self.accent_edit[1],
                    self.accent_edit[2],
                );
                if let Some(settings) = &self.settings {
                    settings
                        .store
                        .set_object("ui_accent_color", &self.accent_edit.to_vec());
                }
                self.visual_style_installed = false;
                self.accent_open = false;
                self.settings_notice = Some("Accent colour updated.".to_string());
            }
        }

        if self.avatar_providers_open {
            let mut open = true;
            let mut save = false;
            let mut restore = false;
            let mut add = false;
            Self::show_fitted(ctx, egui::Window::new("Avatar search providers")
                .collapsible(false)
                .resizable(true)
                .default_width(620.0)
                .open(&mut open), |ui| {
                    ui.label("Choose the VRCX-compatible databases Celeste may query.");
                    ui.label(
                        egui::RichText::new("World Balancer entries are intentionally ignored.")
                            .small()
                            .weak(),
                    );
                    ui.add_space(6.0);
                    // A database is a thing you recognise by name, not a URL
                    // you proof-read. Named services show their name with the
                    // host underneath; an endpoint the user added themselves has
                    // no name we can honestly give it, so it shows its URL.
                    for choice in &mut self.avatar_provider_choices {
                        let name = celeste_discord::avatar_search::provider_name(&choice.url);
                        ui.horizontal(|ui| {
                            let label = name.unwrap_or("Custom endpoint");
                            ui.checkbox(&mut choice.enabled, label);
                            let detail = match name {
                                Some(_) => {
                                    celeste_discord::avatar_search::provider_host(&choice.url)
                                }
                                None => choice.url.as_str(),
                            };
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(detail)
                                        .size(crate::theme::TEXT_SM)
                                        .color(crate::theme::TEXT_MUTED),
                                )
                                .truncate()
                                .show_tooltip_when_elided(false),
                            )
                            .on_hover_text(&choice.url);
                        });
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.avatar_provider_input)
                                .desired_width(430.0)
                                .hint_text("https://..."),
                        );
                        add = ui.button("Add").clicked();
                    });
                    if let Some(error) = &self.avatar_provider_error {
                        ui.colored_label(crate::theme::DANGER, error);
                    }
                    ui.horizontal(|ui| {
                        restore = ui.button("Restore defaults").clicked();
                        save = ui.button("Save").clicked();
                        if ui.button("Cancel").clicked() {
                            self.avatar_providers_open = false;
                        }
                    });
                });
            if add {
                let url = self.avatar_provider_input.trim().to_string();
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    self.avatar_provider_error = Some("Enter a full https:// URL.".to_string());
                } else if !celeste_core::misc_utils::is_encrypted_or_local_url(&url) {
                    self.avatar_provider_error = Some(
                        "Use an https:// address. A plain http answer can be altered on the way; only a provider on this computer may use http."
                            .to_string(),
                    );
                } else if url.to_ascii_lowercase().contains("worldbalancer") {
                    self.avatar_provider_error =
                        Some("World Balancer is excluded from avatar searches.".to_string());
                } else {
                    if let Some(choice) = self
                        .avatar_provider_choices
                        .iter_mut()
                        .find(|choice| choice.url == url)
                    {
                        choice.enabled = true;
                    } else {
                        self.avatar_provider_choices
                            .push(AvatarProviderChoice { url, enabled: true });
                    }
                    self.avatar_provider_input.clear();
                    self.avatar_provider_error = None;
                }
            }
            if restore {
                let defaults: std::collections::HashSet<&str> =
                    celeste_discord::avatar_search::BUILTIN_PROVIDERS
                        .iter()
                        .copied()
                        .collect();
                for choice in &mut self.avatar_provider_choices {
                    choice.enabled = defaults.contains(choice.url.as_str());
                }
            }
            if !open {
                self.avatar_providers_open = false;
            }
            if save {
                self.save_avatar_provider_choices();
                self.avatar_providers_open = false;
            }
        }

        if self.settings_notice.is_some() {
            let message = self.settings_notice.clone().unwrap();
            let mut close = false;
            egui::Window::new("Celeste")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(message);
                    ui.add_space(8.0);
                    close = ui.button("Close").clicked();
                });
            if close {
                self.settings_notice = None;
            }
        }
    }

    fn legacy_import_result_page(&mut self, root: &mut egui::Ui) {
        if let Some((success, message)) = self.legacy_import_result.clone() {
            let title = if success {
                "Scarlet import completed"
            } else {
                "Scarlet import failed"
            };
            let mut close = false;
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::NONE
                        .fill(crate::theme::INK)
                        .inner_margin(egui::Margin::same(32)),
                )
                .show(root, |ui| {
                    ui.add_space(36.0);
                    let width = ui.available_width().min(720.0);
                    let side = ((ui.available_width() - width) / 2.0).max(0.0);
                    ui.horizontal(|ui| {
                        ui.add_space(side);
                        ui.vertical(|ui| {
                            ui.set_width(width);
                            ui.label(
                                egui::RichText::new(if success {
                                    "MIGRATION COMPLETE"
                                } else {
                                    "MIGRATION NEEDS ATTENTION"
                                })
                                .small()
                                .strong()
                                .color(if success {
                                    crate::theme::OK
                                } else {
                                    crate::theme::WARN
                                }),
                            );
                            ui.heading(title);
                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(16.0);
                            ui.label(message);
                            if success {
                                ui.add_space(18.0);
                                ui.colored_label(
                                    crate::theme::WARN,
                                    "Credentials were intentionally not transferred. Re-enter VRChat or Discord credentials if prompted, then double-check the imported lists and history before relying on them.",
                                );
                            }
                            ui.add_space(24.0);
                            close = ui
                                .add(self.primary_button(if success {
                                    "I’ve checked the result"
                                } else {
                                    "Continue"
                                }))
                                .clicked();
                        });
                    });
                });
            if close {
                self.legacy_import_result = None;
            }
        }
    }

    /// Check what is working and what is not, in terms the operator can
    /// act on.
    ///
    /// Deliberately separate from `diagnostics_report`, which lists state.
    /// State tells you what Celeste is configured with and leaves you to
    /// work out which part is wrong; this names the problem and the fix.
    fn readiness_report(&self) -> celeste_core::readiness::Report {
        use celeste_core::readiness::{Finding, Report};
        let mut report = Report::default();

        match self.tts.engine_name() {
            Some(engine) => {
                report.push(Finding::ok("Text to speech", format!("Using {engine}.")))
            }
            None => report.push(Finding::blocked(
                "Text to speech",
                "No speech engine is installed, so announcements cannot be spoken.",
                if cfg!(target_os = "linux") {
                    "Install eSpeak NG (`espeak-ng`), Flite, or speech-dispatcher."
                } else if cfg!(target_os = "windows") {
                    "Windows SAPI voices are missing; add one under Settings, Time & language, Speech."
                } else {
                    "macOS provides `say` as standard; check it is on PATH."
                },
            )),
        }

        // Speech can fall back to letting the engine play for itself, so a
        // missing player is not fatal - but it silently costs the chimes.
        match self.tts.alert_player_name() {
            Some(player) => report.push(Finding::ok(
                "Alert chimes",
                format!("Playing through {player}."),
            )),
            None => report.push(Finding::degraded(
                "Alert chimes",
                "No program was found to play a sound file, so alert chimes are silent. Spoken announcements still work.",
                if cfg!(target_os = "linux") {
                    "Install pipewire for `pw-play`, or libpulse for `paplay`. `CELESTE_TTS_PLAYER` overrides the choice."
                } else {
                    "PowerShell is required to play the bundled chimes."
                },
            )),
        }

        // Whether a missing integration is a fault depends on what the
        // operator asked for at setup. Someone who chose the local logger
        // has not lost anything by having no Discord bot; someone who
        // chose full setup and has no bot has a broken install. Without a
        // stored choice there is nothing to hold them to, so an absent
        // integration is reported as a choice rather than a fault.
        let profile = self
            .settings
            .as_ref()
            .and_then(|settings| settings.store.get_object::<String>("setup_profile"));
        let wanted = |integration: &str| -> bool {
            match profile.as_deref() {
                Some("full") => true,
                Some("vrchat_only") => integration == "vrchat",
                Some("discord_only") => integration == "discord",
                Some("local_logger") => false,
                // No recorded choice: do not invent an expectation.
                _ => false,
            }
        };
        const SWITCH: &str =
            "Help, \"Setup and permissions\" explains what each integration adds and can set one up.";

        match self.vrchat_slot.try_read() {
            Ok(slot) if slot.is_some() => {
                report.push(Finding::ok("VRChat", "Signed in."))
            }
            Ok(_) if wanted("vrchat") => report.push(Finding::blocked(
                "VRChat",
                "Not signed in, so group bans, audit polling, and profile checks are unavailable.",
                "Sign in from Settings, or re-run VRChat setup if the stored session expired.",
            )),
            Ok(_) => report.push(Finding::ok(
                "VRChat",
                format!("Not signed in; reading local logs only. {SWITCH}"),
            )),
            // A locked slot means a sign-in is in flight; calling that a
            // failure would make the check flap during startup.
            Err(_) => report.push(Finding::ok("VRChat", "Signing in.")),
        }

        let token_configured = self.integration_setup_status().0;
        match (self.discord_http.try_read().map(|http| http.is_some()), token_configured) {
            (Ok(true), _) => report.push(Finding::ok("Discord", "Connected.")),
            (Ok(false), true) => report.push(Finding::blocked(
                "Discord",
                "A bot token is stored but Celeste is not connected, so no commands or event posts will work.",
                "Check the token is still valid and that the bot has not been removed from the server.",
            )),
            (Ok(false), false) if wanted("discord") => report.push(Finding::blocked(
                "Discord",
                "This install was set up to use Discord, but no bot token is stored, so commands and event posts will not work.",
                SWITCH,
            )),
            (Ok(false), false) => report.push(Finding::ok(
                "Discord",
                format!("Not configured; running as a local logger. {SWITCH}"),
            )),
            (Err(_), _) => report.push(Finding::ok("Discord", "Connecting.")),
        }

        if let Some(settings) = &self.settings {
            let group = settings
                .store
                .get_string(celeste_vrchat::client::GROUP_ID_KEY)
                .unwrap_or_default();
            if group.trim().is_empty() {
                report.push(Finding::degraded(
                    "VRChat group",
                    "No group is configured, so group moderation and audit events are unavailable.",
                    "Set the group in Settings, or re-run setup.",
                ));
            } else {
                report.push(Finding::ok("VRChat group", format!("Watching {group}.")));
            }
        }

        report.push(Finding::ok(
            "Logs",
            format!("Writing to {}.", self.data_dir.join("logs").display()),
        ));

        report
    }

    /// The renderer in use and how the window is keeping up, for the end of
    /// the Diagnostics report. The figures that grow with time are listed
    /// so that a report taken from a window that has gone slow can be put
    /// beside one from a fresh window and the difference read off directly.
    fn graphics_and_performance_report(&mut self, ctx: &egui::Context) -> String {
        let mut report = String::from("\nGraphics\n");
        report.push_str(
            self.graphics_info
                .as_deref()
                .unwrap_or("  Not reported (the window was created without renderer details)\n"),
        );

        let uptime = self.frame_stats.started.elapsed().as_secs();
        let (present, left, total) = self.state.status_counts();
        let console_lines = self.state.with_cli_log(|lines| lines.len());
        let atlas_fill = ctx.fonts(|fonts| fonts.font_atlas_fill_ratio());
        let cached_layouts = ctx.fonts(|fonts| fonts.num_galleys_in_cache());
        let (textures, font_texture) = {
            let manager = ctx.tex_manager();
            let manager = manager.read();
            let font_texture = manager
                .meta(egui::TextureId::default())
                .map(|meta| format!("{} x {}", meta.resolution[0], meta.resolution[1]))
                .unwrap_or_else(|| "unknown".to_string());
            (manager.num_allocated(), font_texture)
        };
        let layers = ctx.memory(|memory| memory.layer_ids().len());

        let refresh = self
            .process_memory
            .is_none_or(|(read_at, _)| read_at.elapsed() >= std::time::Duration::from_secs(1));
        if refresh {
            self.process_memory = Some((std::time::Instant::now(), current_process_memory()));
        }
        let memory = self
            .process_memory
            .and_then(|(_, bytes)| bytes)
            .map(|bytes| format!("{:.0} MiB", bytes as f64 / (1024.0 * 1024.0)))
            .unwrap_or_else(|| "unknown".to_string());

        report.push_str(&format!(
            "\nPerformance\n  Running for: {}d {:02}h {:02}m\n  Frame work (Celeste): {}\n  Time between frames while the mouse moves: {}\n  Instance table rows: {total} ({present} present, {left} left)\n  Console lines: {console_lines} of {}\n  Font texture: {font_texture}, {:.0}% full\n  Cached text layouts: {cached_layouts}\n  Textures: {textures}\n  Window layers held: {layers}\n  Memory (this process): {memory}\n",
            uptime / 86_400,
            (uptime % 86_400) / 3_600,
            (uptime % 3_600) / 60,
            FrameStats::summary(&self.frame_stats.cpu),
            FrameStats::summary(&self.frame_stats.moving_gaps),
            crate::state::CLI_LOG_LIMIT,
            atlas_fill * 100.0,
        ));
        report
    }

    fn diagnostics_report(&self) -> String {
        let vrchat = self
            .vrchat_slot
            .try_read()
            .map(|slot| {
                if slot.is_some() {
                    "connected"
                } else {
                    "not connected"
                }
            })
            .unwrap_or("busy");
        let discord = self
            .discord_http
            .try_read()
            .map(|http| {
                if http.is_some() {
                    "connected"
                } else {
                    "not connected / staff mode"
                }
            })
            .unwrap_or("busy");
        let mut report = self.readiness_report().to_text();
        report.push('\n');
        report.push_str(&format!(
            "Celeste {}\nData folder: {}\n\nVRChat\n  Session: {}\n  Status: {}\n\nDiscord\n  Gateway/HTTP: {}\n\nText to speech\n  Local engine: {}\n",
            celeste_core::identity::VERSION,
            self.data_dir.display(),
            vrchat,
            self.state.connection_status(),
            discord,
            self.tts.engine_name().unwrap_or("not installed"),
        ));
        if let Some(settings) = &self.settings {
            let last_audit = settings
                .last_audit_query
                .get_or_null()
                .map(|time| {
                    time.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string()
                })
                .unwrap_or_else(|| "never".to_string());
            report.push_str(&format!(
                "\nAudit log\n  Polling interval: {}s\n  Last query cursor: {}\n",
                settings.audit_polling_interval.get(),
                last_audit
            ));
            let providers: Vec<String> = if settings.avatar_search_providers_enabled.get() {
                settings.avatar_search_providers.get()
            } else {
                celeste_discord::avatar_search::BUILTIN_PROVIDERS
                    .iter()
                    .map(|url| (*url).to_string())
                    .collect()
            };
            let backoffs = self.avatar_search.provider_backoffs();
            report.push_str("\nAvatar search providers\n");
            for provider in providers
                .into_iter()
                .filter(|url| !url.to_ascii_lowercase().contains("worldbalancer"))
            {
                let status = backoffs
                    .as_ref()
                    .and_then(|states| states.get(&provider))
                    .filter(|seconds| **seconds > 0)
                    .map(|seconds| format!("backoff {seconds}s"))
                    .unwrap_or_else(|| "ready".to_string());
                report.push_str(&format!("  [{status}] {provider}\n"));
            }
            if backoffs.is_none() {
                report.push_str("  (provider status is busy; no request was delayed)\n");
            }
        }
        report
    }

    fn start_tutorial(&mut self, ctx: &egui::Context, step: usize) {
        // Give the tour the whole screen. The spotlight points at real UI,
        // and in a small window the areas it describes are cramped or
        // scrolled out of view before the tour can highlight them.
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        let step = step.min(TUTORIAL_STEPS.len().saturating_sub(1));
        self.tutorial_step = Some(step);
        self.tutorial_narrated_step = None;
        self.tutorial_revealed_example_guide = None;
        self.tutorial_tts_notice = None;
        self.record_tutorial_progress(step);
        if self.tutorial_demo.is_none() {
            self.tutorial_demo = TutorialDemo::create();
            if self.tutorial_demo.is_none() {
                tracing::warn!("Could not create isolated guided-tour demonstration data");
            }
        }
    }

    fn tutorial_voice_label(voice: &str) -> String {
        if voice.trim().is_empty() {
            return "System default".to_string();
        }
        let parsed = celeste_core::tts_voices::VoiceId::parse(voice);
        if parsed.engine.is_empty() {
            parsed.voice
        } else {
            format!("{} ({})", parsed.voice, parsed.engine)
        }
    }

    fn tutorial_spoken_text(step: TutorialStep) -> String {
        let mut text = format!("{}. {}", step.title, step.body);
        if step.demo_data {
            text.push_str(
                " The information shown is temporary demonstration data, not your Celeste records.",
            );
        }
        if !step.try_it.trim().is_empty() {
            text.push_str(" Try or notice this. ");
            text.push_str(step.try_it);
        }
        text
    }

    fn tutorial_scenario_introduction(step: TutorialStep, mode: TutorialRosterMode) -> String {
        let opening = match mode {
            TutorialRosterMode::Lightweight => {
                "Here is how a normal, moderated, but light instance looks and sounds."
            }
            TutorialRosterMode::Busy => {
                "Now here is how a busy instance looks as its risk level changes."
            }
            TutorialRosterMode::Raid => {
                "Last, here is an ordinary evening that turns into a raid."
            }
        };
        format!(
            "{opening} {} I will pause while the example plays. Watch each row appear and listen for Celeste's normal local callouts and alert sounds.",
            step.body
        )
    }

    fn tutorial_scenario_wrap_up(step: TutorialStep, mode: TutorialRosterMode) -> String {
        format!(
            "That completes the {} example. {} The information you just saw was temporary demonstration data, not your Celeste records.",
            match mode {
                TutorialRosterMode::Lightweight => "lightly populated instance",
                TutorialRosterMode::Busy => "busy and higher-risk instance",
                TutorialRosterMode::Raid => "raid",
            },
            step.try_it
        )
    }

    fn speak_tutorial_step(&mut self, index: usize) {
        let Some(step) = TUTORIAL_STEPS.get(index).copied() else {
            return;
        };
        self.tts.stop();
        self.tutorial_revealed_example_guide = None;
        let spoken = if let Some(mode) = Self::tutorial_roster_mode(index) {
            self.tutorial_scenario_phase =
                Some((index, TutorialScenarioPhase::WaitingForIntroduction));
            if let Some(demo) = self.tutorial_demo.as_mut() {
                // Force the live example to restart only after its spoken
                // introduction has actually completed.
                demo.roster_scene = None;
                demo.roster_mode = None;
            }
            Self::tutorial_scenario_introduction(step, mode)
        } else {
            self.tutorial_scenario_phase = None;
            Self::tutorial_spoken_text(step)
        };
        self.tutorial_tts_notice = self
            .tts
            .submit_accessibility(spoken, self.tutorial_voice.clone())
            .err();
        self.tutorial_narrated_step = Some(index);
    }

    fn stop_tutorial_narration(&mut self) {
        self.tts.stop();
        self.tutorial_narrated_step = None;
        self.tutorial_scenario_phase = None;
        self.tutorial_revealed_example_guide = None;
    }

    /// Remember the furthest step reached, so leaving the tour does not
    /// throw the progress away. Deliberately a high-water mark: stepping
    /// back to re-read something and then quitting should not rewind what
    /// Help offers to resume.
    fn record_tutorial_progress(&self, step: usize) {
        let Some(settings) = &self.settings else {
            return;
        };
        let step = step as i32;
        if settings.tutorial_progress_step.get() < step {
            settings
                .tutorial_progress_step
                .set(Some(step), "guided-tour");
        }
    }

    /// The step Help should resume at, if the tour was left part-way and
    /// is not already finished.
    fn tutorial_resume_step(&self) -> Option<usize> {
        let settings = self.settings.as_ref()?;
        let reached = settings.tutorial_progress_step.get();
        if reached < 0 {
            return None;
        }
        let reached = reached as usize;
        (reached + 1 < TUTORIAL_STEPS.len()).then_some(reached)
    }

    /// Whether this step is shown, honouring the "Show anyway" override.
    fn tutorial_step_applies(&self, index: usize) -> bool {
        self.tutorial_show_all
            || TUTORIAL_STEPS
                .get(index)
                .is_some_and(|step| self.tutorial_chapter_applies(step.chapter))
    }

    /// Next shown step after `from`, skipping chapters that do not apply.
    fn tutorial_next_step(&self, from: usize) -> Option<usize> {
        ((from + 1)..TUTORIAL_STEPS.len()).find(|index| self.tutorial_step_applies(*index))
    }

    /// Previous shown step before `from`.
    fn tutorial_prev_step(&self, from: usize) -> Option<usize> {
        (0..from)
            .rev()
            .find(|index| self.tutorial_step_applies(*index))
    }

    /// True when `from` is the last step of the essential path, so the tour
    /// has somewhere natural to stop rather than running an operator-only
    /// chapter at a first-time user.
    fn tutorial_ends_essentials(&self, from: usize) -> bool {
        let Some(step) = TUTORIAL_STEPS.get(from) else {
            return false;
        };
        if !step.chapter.essential() {
            return false;
        }
        self.tutorial_next_step(from)
            .and_then(|next| TUTORIAL_STEPS.get(next))
            .is_none_or(|next| !next.chapter.essential())
    }

    /// Whether a chapter describes something this install has configured.
    ///
    /// Blake's rule: go by what the operator actually chose at setup, and
    /// if they never chose, show everything. So a chapter is only held back
    /// when a setup profile was explicitly stored and excludes it - a
    /// detected-but-unchosen state is not treated as a decision, and the
    /// tour never silently hides a feature from someone who never said
    /// they did not want it.
    fn tutorial_chapter_applies(&self, chapter: TutorialChapter) -> bool {
        let needs = chapter.needs();
        if needs == TutorialNeeds::Nothing {
            return true;
        }
        let Some(settings) = &self.settings else {
            return true;
        };
        let Some(profile) = settings.store.get_object::<String>("setup_profile") else {
            // No profile was ever chosen: show everything.
            return true;
        };
        !matches!(
            (profile.as_str(), needs),
            ("local_logger", _)
                | ("vrchat_only", TutorialNeeds::Discord)
                | ("discord_only", TutorialNeeds::VrChat)
        )
    }

    fn tutorial_uses_demo_data(&self) -> bool {
        self.tutorial_step
            .and_then(|index| TUTORIAL_STEPS.get(index))
            .is_some_and(|step| step.demo_data)
            && self.tutorial_demo.is_some()
    }

    fn tutorial_roster_mode(index: usize) -> Option<TutorialRosterMode> {
        let step = TUTORIAL_STEPS.get(index)?;
        if step.chapter != TutorialChapter::InstanceAndRoster || !step.demo_data {
            return None;
        }
        let within_chapter = step
            .chapter
            .steps()
            .iter()
            .position(|step| *step == index)?;
        match within_chapter {
            // The instance-detection lesson uses the stable fixture. The three
            // roster lessons are the narrated, live examples.
            1 => Some(TutorialRosterMode::Lightweight),
            2 => Some(TutorialRosterMode::Busy),
            3 => Some(TutorialRosterMode::Raid),
            _ => None,
        }
    }

    fn tutorial_example_is_playing(&self, index: usize) -> bool {
        let Some(mode) = Self::tutorial_roster_mode(index) else {
            return false;
        };
        if self.tutorial_narration {
            return matches!(
                self.tutorial_scenario_phase,
                Some((step, TutorialScenarioPhase::PlayingExample)) if step == index
            );
        }
        self.tutorial_demo
            .as_ref()
            .is_some_and(|demo| !demo.roster_complete(mode))
    }

    fn tutorial_state(&self) -> UiState {
        if self.tutorial_uses_demo_data() {
            self.tutorial_demo
                .as_ref()
                .map(|demo| demo.state.clone())
                .unwrap_or_else(|| self.state.clone())
        } else {
            self.state.clone()
        }
    }

    fn integration_setup_status(&self) -> (bool, bool, &'static str) {
        let Some(settings) = &self.settings else {
            return (false, false, "Local moderation logger");
        };
        let secret = |key| {
            celeste_core::settings::registry::registry_string_encrypted(
                settings.encrypted.clone(),
                key,
            )
            .get_or_null()
            .is_some_and(|value| !value.trim().is_empty())
        };
        let discord = secret("discord.token");
        let vrchat = secret("global:username") && secret("global:password");
        let stored = settings.store.get_object::<String>("setup_profile");
        let label = match stored.as_deref() {
            Some("full") => "Full setup",
            Some("vrchat_only") => "VRChat only",
            Some("discord_only") => "Discord only",
            Some("local_logger") => "Local moderation logger",
            _ if discord && vrchat => "Full setup (detected)",
            _ if vrchat => "VRChat only (detected)",
            _ if discord => "Discord only (detected)",
            _ => "Local moderation logger (detected)",
        };
        (discord, vrchat, label)
    }

    /// Where to put the tour window so it does not cover what it is
    /// pointing at.
    ///
    /// The window was anchored to the top right regardless of the
    /// spotlight, so any step describing something on the right - the
    /// toolbar, the rightmost columns, Help - was explaining a thing it
    /// was sitting on top of. This picks the opposite side of the screen
    /// from the target instead. A target spanning most of the width (the
    /// player table) cannot be dodged sideways, so those are dodged
    /// vertically.
    fn tutorial_window_anchor(
        ctx: &egui::Context,
        target_kind: TutorialTarget,
        target: Option<egui::Rect>,
    ) -> (egui::Align2, [f32; 2]) {
        const SIDE: f32 = 24.0;
        // Clears the header and tab bar when the window sits at the top.
        const TOP: f32 = 118.0;
        const BOTTOM: f32 = -24.0;

        // These areas are deliberately broad. Geometry alone cannot find a
        // non-overlapping side, but their useful controls and sample rows
        // are concentrated toward the top/left. The quiet bottom-right
        // corner keeps the explanation visible without covering the exact
        // buttons, table values or action card the text asks the user to
        // inspect.
        if let Some(anchor) = Self::tutorial_forced_anchor(target_kind) {
            return (anchor, [-SIDE, BOTTOM]);
        }

        let _ = TOP;
        Self::tutorial_anchor_for(ctx.content_rect(), target)
    }

    fn tutorial_forced_anchor(target: TutorialTarget) -> Option<egui::Align2> {
        matches!(
            target,
            TutorialTarget::PlayerTable
                | TutorialTarget::ToolbarControls
                | TutorialTarget::SettingsContent
        )
        .then_some(egui::Align2::RIGHT_BOTTOM)
    }

    /// Geometry half of [`Self::tutorial_window_anchor`], split out so the
    /// placement rules can be tested without an egui context.
    fn tutorial_anchor_for(
        screen: egui::Rect,
        target: Option<egui::Rect>,
    ) -> (egui::Align2, [f32; 2]) {
        const SIDE: f32 = 24.0;
        const TOP: f32 = 118.0;
        const BOTTOM: f32 = -24.0;

        let Some(target) = target else {
            return (egui::Align2::RIGHT_TOP, [-SIDE, TOP]);
        };

        if target.width() > screen.width() * 0.6 {
            // Too wide to sit beside: go above or below it instead.
            if target.center().y < screen.center().y {
                (egui::Align2::RIGHT_BOTTOM, [-SIDE, BOTTOM])
            } else {
                (egui::Align2::RIGHT_TOP, [-SIDE, TOP])
            }
        } else if target.center().x > screen.center().x {
            (egui::Align2::LEFT_TOP, [SIDE, TOP])
        } else {
            (egui::Align2::RIGHT_TOP, [-SIDE, TOP])
        }
    }

    /// Draw a sample of what Celeste posts to a Discord channel.
    ///
    /// Shape and colour come from the emitter itself - the accent is the
    /// real `USER_JOIN` colour, the body is the heading-and-field layout
    /// a join actually produces, and the two buttons are the ones
    /// attached to every user-targeted event. Drawn in Celeste's styling
    /// and labelled, so nobody mistakes it for a screenshot or for a
    /// live post.
    fn render_discord_preview(ui: &mut egui::Ui) {
        ui.label(
            egui::RichText::new("SAMPLE - not a live post, and nothing is sent")
                .small()
                .strong()
                .color(crate::theme::WARN),
        );
        ui.add_space(crate::theme::GAP_TIGHT);
        crate::theme::panel_frame(crate::theme::RAISED).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let accent = celeste_discord::events::audit_emitter::audit_type::USER_JOIN.1;
            ui.horizontal_top(|ui| {
                // The coloured edge an embed carries; every event type
                // has its own, which is how a channel stays scannable.
                let (rect, _) = ui.allocate_exact_size(
                    egui::vec2(3.0, 64.0),
                    egui::Sense::hover(),
                );
                ui.painter().rect_filled(
                    rect,
                    0.0,
                    egui::Color32::from_rgb(
                        ((accent >> 16) & 0xFF) as u8,
                        ((accent >> 8) & 0xFF) as u8,
                        (accent & 0xFF) as u8,
                    ),
                );
                ui.add_space(crate::theme::GAP);
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new("ExampleModerator joined a group instance").strong(),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("User ID")
                            .small()
                            .strong()
                            .color(crate::theme::TEXT_DIM),
                    );
                    ui.monospace("usr_00000000-0000-0000-0000-000000000000");
                    ui.add_space(crate::theme::GAP_TIGHT);
                    ui.horizontal(|ui| {
                        ui.add_enabled(false, egui::Button::new("Ban user"));
                        ui.add_enabled(false, egui::Button::new("Unban user"));
                    });
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("Celeste - Extended event")
                            .small()
                            .color(crate::theme::TEXT_MUTED),
                    );
                });
            });
        });
        ui.add_space(crate::theme::GAP_TIGHT);
        ui.label(
            egui::RichText::new(
                "Your staff press those buttons to ban or unban without leaving Discord. Which \
                 events post, and to which channel, is yours to choose.",
            )
            .small()
            .color(crate::theme::TEXT_DIM),
        );
    }

    /// What the slash commands do, for someone deciding whether Discord
    /// is worth setting up.
    ///
    /// These cannot be demonstrated: a slash command only exists inside
    /// Discord, and no amount of local drawing shows what running one
    /// feels like. Explaining what they are for is the honest
    /// alternative, and is what the person is actually weighing.
    fn render_discord_commands(ui: &mut egui::Ui) {
        ui.label(
            egui::RichText::new("Commands run inside Discord, not here")
                .small()
                .strong()
                .color(crate::theme::WARN),
        );
        ui.add_space(crate::theme::GAP_TIGHT);
        for (heading, blurb, commands) in TOUR_COMMAND_GROUPS {
            crate::theme::panel_frame(crate::theme::RAISED).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(egui::RichText::new(heading).strong());
                ui.label(
                    egui::RichText::new(blurb)
                        .small()
                        .color(crate::theme::TEXT_DIM),
                );
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(
                        commands
                            .iter()
                            .map(|name| format!("/{name}"))
                            .collect::<Vec<_>>()
                            .join("   "),
                    )
                    .monospace()
                    .small()
                    .color(crate::theme::TEXT_MUTED),
                );
            });
            ui.add_space(4.0);
        }
    }

    /// The chapter chooser: shown after the essential path, and reachable
    /// from Help so a single chapter can be revisited without replaying
    /// the whole tour.
    fn tutorial_menu_window(&mut self, ctx: &egui::Context) {
        if !self.tutorial_menu {
            return;
        }
        let mut start: Option<usize> = None;
        let mut close = false;
        let mut set_up = false;
        let mut show_all = self.tutorial_show_all;
        let any_hidden = TutorialChapter::ORDER
            .iter()
            .any(|chapter| !self.tutorial_chapter_applies(*chapter));

        Self::show_fitted(ctx, egui::Window::new("Guided tour — chapters")
            .id(egui::Id::unique("celeste-guided-tour-menu"))
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .default_width(440.0)
            .anchor(egui::Align2::RIGHT_TOP, [-24.0, 24.0]), |ui| {
                ui.label("Pick a chapter to run on its own. Essentials cover everything needed to moderate; the advanced chapters are for operators.");
                if any_hidden {
                    ui.add_space(6.0);
                    Self::inset_frame().show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "There is more Celeste can do than you set up.",
                            )
                            .strong(),
                        );
                        ui.label(
                            "The chapters below marked \"not set up yet\" still run, so you can \
                             see what they do before deciding. Nothing is configured by watching.",
                        );
                    });
                }
                ui.add_space(10.0);
                for chapter in TutorialChapter::ORDER {
                    let applies = self.tutorial_chapter_applies(chapter);
                    let steps = chapter.steps();
                    if steps.is_empty() {
                        continue;
                    }
                    Self::inset_frame().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(chapter.title()).strong());
                            if !chapter.essential() {
                                ui.colored_label(crate::theme::INFO, "advanced");
                            }
                            if !applies {
                                ui.colored_label(crate::theme::INFO, "not set up yet");
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.weak(format!("{} step{}", steps.len(), if steps.len() == 1 { "" } else { "s" }));
                            // A chapter outside the chosen setup is still
                            // offered, not withheld. Hiding it means the
                            // person who most needs to learn the feature
                            // exists is the one who never hears about it.
                            // Only promise a demonstration where there
                            // is one. Most chapters explain; the Discord
                            // chapter also renders a sample of what it
                            // posts, because its subject happens
                            // somewhere Celeste cannot point at.
                            let shows_something = steps
                                .iter()
                                .filter_map(|index| TUTORIAL_STEPS.get(*index))
                                .any(|step| step.preview != TutorialPreview::None);
                            let label = if applies {
                                "Run chapter"
                            } else if shows_something {
                                "See what it does"
                            } else {
                                "Read about it"
                            };
                            if ui.button(label).clicked() {
                                start = steps.first().copied();
                                // Explicitly choosing a skipped chapter
                                // must also stop Next from skipping its
                                // steps, or it would walk straight back
                                // out after the first one.
                                if !applies {
                                    show_all = true;
                                }
                            }
                            if !applies && ui.button("Set it up").clicked() {
                                set_up = true;
                            }
                        });
                    });
                    ui.add_space(6.0);
                }
                ui.add_space(12.0);
                if ui.button("Close").clicked() {
                    close = true;
                }
            });

        self.tutorial_show_all = show_all;
        if set_up {
            self.tutorial_menu = false;
            self.tutorial_demo = None;
            self.open_full_setup = true;
            ctx.request_repaint();
            return;
        }
        if let Some(step) = start {
            self.tutorial_menu = false;
            self.start_tutorial(ctx, step);
            ctx.request_repaint();
        } else if close {
            self.tutorial_menu = false;
            self.tutorial_demo = None;
            self.tutorial_narration = false;
            self.stop_tutorial_narration();
            ctx.request_repaint();
        }
    }

    fn tutorial_window(&mut self, ctx: &egui::Context) {
        self.tutorial_menu_window(ctx);
        let Some(index) = self.tutorial_step else {
            return;
        };
        let Some(step) = TUTORIAL_STEPS.get(index).copied() else {
            self.tutorial_step = None;
            return;
        };
        if self.tutorial_narration && self.tutorial_narrated_step != Some(index) {
            self.speak_tutorial_step(index);
        }

        // Open the area being described rather than asking a new user to
        // find it from prose alone.
        self.tab = step.tab;
        let target = match step.target {
            TutorialTarget::Header => self.tutorial_layout.header,
            TutorialTarget::TabBar => self.tutorial_layout.tab_bar,
            TutorialTarget::MainContent => self.tutorial_layout.main_content,
            TutorialTarget::InstanceCard => self.tutorial_layout.instance_card,
            TutorialTarget::PlayerTable => self.tutorial_layout.player_table,
            TutorialTarget::ToolbarControls => self.tutorial_layout.toolbar_controls,
            TutorialTarget::SettingsSidebar => self.tutorial_layout.settings_sidebar,
            TutorialTarget::SettingsContent => self.tutorial_layout.settings_content,
            TutorialTarget::StatusBar => self.tutorial_layout.status_bar,
            TutorialTarget::Help => self.tutorial_layout.help,
        };

        if let Some(target) = target {
            let screen = ctx.content_rect();
            let target = target.expand(6.0).intersect(screen.shrink(2.0));
            let shade = egui::Color32::from_black_alpha(205);
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Middle,
                egui::Id::unique("celeste-guided-tour-spotlight"),
            ));
            for rect in [
                egui::Rect::from_min_max(screen.min, egui::pos2(screen.max.x, target.min.y)),
                egui::Rect::from_min_max(egui::pos2(screen.min.x, target.max.y), screen.max),
                egui::Rect::from_min_max(
                    egui::pos2(screen.min.x, target.min.y),
                    egui::pos2(target.min.x, target.max.y),
                ),
                egui::Rect::from_min_max(
                    egui::pos2(target.max.x, target.min.y),
                    egui::pos2(screen.max.x, target.max.y),
                ),
            ] {
                if rect.is_positive() {
                    painter.rect_filled(rect, 0.0, shade);
                }
            }
            painter.rect_stroke(
                target.expand(2.0),
                crate::theme::RADIUS_PANEL + 2,
                egui::Stroke::new(5.0_f32, self.accent.gamma_multiply(0.28)),
                egui::StrokeKind::Middle,
            );
            painter.rect_stroke(
                target,
                crate::theme::RADIUS_PANEL,
                egui::Stroke::new(2.0_f32, self.accent),
                egui::StrokeKind::Middle,
            );
            painter.text(
                target.left_top() + egui::vec2(2.0, -8.0),
                egui::Align2::LEFT_BOTTOM,
                "LOOK HERE",
                egui::FontId::proportional(12.0),
                self.accent,
            );
        }

        let example_playing = self.tutorial_example_is_playing(index);
        if example_playing && self.tutorial_revealed_example_guide != Some(index) {
            let mut reveal = false;
            let mut exit = false;
            let panel = crate::theme::PANEL;
            egui::Window::new("Tutorial example playing")
                .id(egui::Id::unique("celeste-guided-tour-example-strip"))
                .order(egui::Order::Foreground)
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_TOP, [0.0, 164.0])
                .frame(
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgba_unmultiplied(
                            panel.r(),
                            panel.g(),
                            panel.b(),
                            218,
                        ))
                        .stroke(egui::Stroke::new(1.0_f32, self.accent.gamma_multiply(0.7)))
                        .inner_margin(egui::Margin::symmetric(12, 8)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Live example playing — follow the roster");
                        reveal = ui.small_button("Show guide").clicked();
                        exit = ui.small_button("Exit tour").clicked();
                    });
                });
            if reveal {
                self.tutorial_revealed_example_guide = Some(index);
            }
            if exit {
                self.tutorial_narration = false;
                self.stop_tutorial_narration();
                self.tutorial_step = None;
                self.tutorial_menu = false;
                self.tutorial_demo = None;
            }
            return;
        }

        let mut previous = false;
        let mut next = false;
        let mut close = false;
        let mut complete_full_setup = false;
        let mut narration_enabled = self.tutorial_narration;
        let mut selected_voice = self.tutorial_voice.clone();
        let mut test_voice = false;
        let mut replay_step = false;
        let mut hide_example_guide = false;
        let tts_available = self.tts.engine_name().is_some();
        let voices = celeste_core::tts_voices::installed();
        let hidden_tts_voices = self
            .settings
            .as_ref()
            .map(|settings| settings.tts_hidden_voices.get())
            .unwrap_or_default();
        let (discord_configured, vrchat_configured, setup_label) = self.integration_setup_status();
        let chapter = step.chapter;
        let ends_essentials = self.tutorial_ends_essentials(index);
        let last_step = self.tutorial_next_step(index).is_none();
        let has_previous = self.tutorial_prev_step(index).is_some();
        let chapter_steps = chapter.steps();
        let within = chapter_steps
            .iter()
            .position(|i| *i == index)
            .map(|i| i + 1)
            .unwrap_or(1);
        let (anchor_align, anchor_offset) = Self::tutorial_window_anchor(ctx, step.target, target);
        let step_height = {
            // Title bar, margins and the row of buttons.
            const AROUND: f32 = 128.0;
            let screen = ctx.content_rect();
            let mut room = screen.height() - anchor_offset[1].abs() - 24.0;
            // Below something near the top, stop short of covering it.
            if let Some(target) = target.filter(|_| anchor_align == egui::Align2::RIGHT_BOTTOM) {
                let below = screen.max.y - target.max.y - 40.0;
                if below > 300.0 {
                    room = room.min(below);
                }
            }
            (room - AROUND).max(80.0)
        };
        egui::Window::new(format!(
            "Guided tour — {} ({} of {})",
            chapter.title(),
            within,
            chapter_steps.len(),
        ))
            .id(egui::Id::unique("celeste-guided-tour"))
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .default_width(440.0)
            .anchor(anchor_align, anchor_offset)
            .show(ctx, |ui| {
                // The step scrolls when it is too tall; Next and Exit stay.
                egui::ScrollArea::vertical().max_height(step_height).show(ui, |ui| {
                    ui.heading(step.title);
                    if !chapter.essential() {
                        ui.colored_label(crate::theme::INFO, "Advanced chapter");
                    }
                    ui.add_space(8.0);
                    ui.label(step.body);
                    if index == 0 {
                        ui.add_space(10.0);
                        Self::inset_frame().show(ui, |ui| {
                            ui.label(egui::RichText::new(setup_label).strong());
                            ui.label(format!(
                                "Discord bot: {}",
                                if discord_configured { "configured" } else { "not configured" }
                            ));
                            ui.label(format!(
                                "VRChat API: {}",
                                if vrchat_configured { "configured" } else { "not configured" }
                            ));
                            ui.label("Local VRChat log monitoring: available without either sign-in");
                        });
                        if (!discord_configured || !vrchat_configured)
                            && ui.button("Complete full setup…").clicked()
                        {
                            complete_full_setup = true;
                        }
                    }
                    match step.preview {
                        TutorialPreview::DiscordPost => {
                            ui.add_space(10.0);
                            Self::render_discord_preview(ui);
                        }
                        TutorialPreview::DiscordCommands => {
                            ui.add_space(10.0);
                            Self::render_discord_commands(ui);
                        }
                        TutorialPreview::None => {}
                    }
                    if step.demo_data {
                        ui.add_space(8.0);
                        ui.colored_label(
                            crate::theme::WARN,
                            "DEMO DATA — temporary tutorial JSON, not your Celeste records",
                        );
                        if let Some(mode) = Self::tutorial_roster_mode(index) {
                            ui.add_space(6.0);
                            Self::inset_frame().show(ui, |ui| {
                                ui.label(egui::RichText::new(mode.title()).strong());
                                ui.label(mode.description());
                                ui.label(
                                    egui::RichText::new(
                                        "With narration enabled, Celeste introduces the scene, pauses for the live example, plays the same local callout order plus the nuisance and mixed-character alert clips used during monitoring, then resumes the tour.",
                                    )
                                    .small()
                                    .color(crate::theme::TEXT_MUTED),
                                );
                                if let Some((phase_step, phase)) = self.tutorial_scenario_phase {
                                    if phase_step == index && self.tutorial_narration {
                                        ui.colored_label(
                                            crate::theme::INFO,
                                            match phase {
                                                TutorialScenarioPhase::WaitingForIntroduction => {
                                                    "Narrator is introducing this example…"
                                                }
                                                TutorialScenarioPhase::PlayingExample => {
                                                    "Example is playing — watch the roster and listen…"
                                                }
                                                TutorialScenarioPhase::WaitingForWrapUp => {
                                                    "Example finished — narrator is continuing…"
                                                }
                                                TutorialScenarioPhase::Complete => {
                                                    "Narrated example complete"
                                                }
                                            },
                                        );
                                    }
                                }
                            });
                        }
                    }
                    ui.add_space(12.0);
                    Self::inset_frame().show(ui, |ui| {
                        ui.label(egui::RichText::new("Try or notice this").strong());
                        ui.label(step.try_it);
                    });
                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Tour narration").strong());
                    ui.add_enabled_ui(tts_available, |ui| {
                        ui.checkbox(&mut narration_enabled, "Read each tour step aloud");
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Voice:");
                            Self::render_tts_voice_picker(
                                ui,
                                egui::Id::unique("guided-tour-voice"),
                                &mut selected_voice,
                                VoiceChoices { voices: &voices, hidden: &hidden_tts_voices },
                                &mut self.tutorial_voice_search,
                                190.0,
                                Self::tutorial_voice_label,
                            );
                            test_voice = ui.button("Test voice").clicked();
                            replay_step = ui
                                .add_enabled(narration_enabled, egui::Button::new("Replay step"))
                                .clicked();
                        });
                    });
                    if !tts_available {
                        ui.colored_label(
                            crate::theme::WARN,
                            "No supported local TTS engine was detected. The written tour remains available.",
                        );
                    } else {
                        ui.label(
                            egui::RichText::new(
                                "Narration uses this computer's audio output and is never sent to Discord.",
                            )
                            .small()
                            .color(crate::theme::TEXT_MUTED),
                        );
                    }
                    if let Some(notice) = &self.tutorial_tts_notice {
                        ui.colored_label(crate::theme::WARN, notice);
                    }
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    previous = ui
                        .add_enabled(has_previous, egui::Button::new("Back"))
                        .clicked();
                    next = ui
                        .button(if ends_essentials {
                            "Finish essentials"
                        } else if last_step {
                            "Finish tour"
                        } else {
                            "Next"
                        })
                        .clicked();
                    if ui.button("Exit tour").clicked() {
                        close = true;
                    }
                    if example_playing && ui.button("Hide guide").clicked() {
                        hide_example_guide = true;
                    }
                });
            });

        if hide_example_guide {
            self.tutorial_revealed_example_guide = None;
            ctx.request_repaint();
            return;
        }

        let narration_changed = narration_enabled != self.tutorial_narration;
        let voice_changed = selected_voice != self.tutorial_voice;
        self.tutorial_narration = narration_enabled;
        if voice_changed {
            self.tutorial_voice = selected_voice;
            if let Some(settings) = &self.settings {
                settings
                    .store
                    .set_object("tutorial_tts_voice", &self.tutorial_voice);
            }
        }
        if !self.tutorial_narration {
            if narration_changed {
                self.stop_tutorial_narration();
            }
        } else if test_voice {
            self.tts.stop();
            self.tutorial_tts_notice = self
                .tts
                .submit_accessibility(
                    "Hello. This is how I will sound while reading Celeste's guided tour.",
                    self.tutorial_voice.clone(),
                )
                .err();
        } else if replay_step || narration_changed || voice_changed {
            self.speak_tutorial_step(index);
        }

        if complete_full_setup {
            if let Some(settings) = self.settings.clone() {
                let mut wizard = crate::setup::SetupWizard::for_full_setup(
                    &settings,
                    self.runtime_handle.clone(),
                );
                if !wizard.is_done() {
                    wizard.resize_for_current_stage_next_frame();
                    self.resume_tutorial_step = Some(index);
                    self.tutorial_setup_had_discord = discord_configured;
                    self.stop_tutorial_narration();
                    self.tutorial_step = None;
                    self.tutorial_demo = None;
                    self.wizard = Some(wizard);
                    ctx.request_repaint();
                    return;
                }
            }
        }

        if close {
            self.tutorial_narration = false;
            self.stop_tutorial_narration();
            self.tutorial_step = None;
            self.tutorial_menu = false;
            self.tutorial_demo = None;
        } else if next {
            self.stop_tutorial_narration();
            // Finishing the essential path opens the chapter chooser rather
            // than dropping a first-time user straight into operator-only
            // material - or ending the tour before they know it exists.
            match self.tutorial_next_step(index) {
                Some(following) if !self.tutorial_ends_essentials(index) => {
                    self.tutorial_step = Some(following);
                    self.record_tutorial_progress(following);
                }
                _ => {
                    self.tutorial_step = None;
                    self.tutorial_menu = true;
                    self.record_tutorial_progress(TUTORIAL_STEPS.len().saturating_sub(1));
                }
            }
            ctx.request_repaint();
        } else if previous {
            self.stop_tutorial_narration();
            if let Some(earlier) = self.tutorial_prev_step(index) {
                self.tutorial_step = Some(earlier);
            }
            ctx.request_repaint();
        }
    }

    /// Honour a Settings request to run the full setup wizard.
    ///
    /// Settings only raises a flag: the wizard needs the runtime handle
    /// and replaces the whole view, which is not something to do from
    /// inside the settings list's closure.
    fn open_full_setup_if_requested(&mut self, ctx: &egui::Context) {
        if !std::mem::take(&mut self.open_full_setup) {
            return;
        }
        let Some(settings) = self.settings.clone() else { return };
        let mut wizard =
            crate::setup::SetupWizard::for_full_setup(&settings, self.runtime_handle.clone());
        if wizard.is_done() {
            self.state
                .append_cli_output("Discord and VRChat are already set up; nothing to add.");
            return;
        }
        wizard.resize_for_current_stage_next_frame();
        self.wizard = Some(wizard);
        ctx.request_repaint();
    }

    fn start_name_resolution(&mut self, target: NameResolutionTarget, ctx: egui::Context) -> bool {
        let ids: Vec<String> = match target {
            NameResolutionTarget::WatchedUsers => self
                .watched_users
                .get_all()
                .into_iter()
                .filter(|entry| entry.last_seen_name.is_none())
                .map(|entry| entry.id)
                .collect(),
            NameResolutionTarget::WatchedGroups => self
                .watched_groups
                .get_all()
                .into_iter()
                .filter(|entry| entry.last_seen_name.is_none())
                .map(|entry| entry.id)
                .collect(),
            NameResolutionTarget::WatchedAvatars => self
                .watched_avatars
                .get_all()
                .into_iter()
                .filter(|entry| entry.last_seen_name.is_none())
                .map(|entry| entry.id)
                .collect(),
            NameResolutionTarget::AutoBanGroups => self
                .auto_ban_groups
                .get_all()
                .into_iter()
                .filter(|entry| entry.last_seen_name.is_none())
                .map(|entry| entry.id)
                .collect(),
        };
        if ids.is_empty() {
            return false;
        }

        let total = ids.len();
        let slot = self.vrchat_slot.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.name_resolution_rx = Some(rx);
        self.name_resolution_progress = Some((target, 0, total, 0));
        self.set_name_resolution_notice(target, format!("Resolving 0 of {total} names…"));
        // Groups VRChat said don't exist are asked about again, a few each
        // start and different ones each day: it can be wrong, and a group
        // can come back.
        let recheck: std::collections::HashSet<String> = {
            use std::hash::{Hash, Hasher};
            let day = chrono::Utc::now().date_naive();
            let mut removed: Vec<(u64, String)> = self
                .watched_groups
                .get_all()
                .into_iter()
                .filter(|group| target == NameResolutionTarget::WatchedGroups && group.is_removed())
                .map(|group| {
                    let mut hasher = std::hash::DefaultHasher::new();
                    (day, &group.id).hash(&mut hasher);
                    (hasher.finish(), group.id)
                })
                .collect();
            removed.sort();
            removed.into_iter().take(20).map(|(_, id)| id).collect()
        };
        self.runtime_handle.spawn(async move {
            let Some(client) = slot.read().await.clone() else {
                let _ = tx.send(NameResolution {
                    target,
                    id: String::new(),
                    result: Err("Sign in to VRChat so Celeste can resolve saved names.".into()),
                    not_found: false,
                });
                ctx.request_repaint();
                return;
            };

            for id in ids {
                let mut not_found = false;
                let result: Result<String, String> = match target {
                    NameResolutionTarget::WatchedUsers => match client
                        .get_user_cached(
                            &id,
                            celeste_vrchat::entity_cache::ALWAYS_PREFER_CACHED,
                        )
                        .await
                    {
                        Ok(user) => user
                            .display_name
                            .ok_or_else(|| "VRChat returned no display name".to_string()),
                        Err(error) => {
                            not_found = celeste_vrchat::entity_cache::is_not_found(&error);
                            Err(error.to_string())
                        }
                    },
                    NameResolutionTarget::WatchedGroups
                    | NameResolutionTarget::AutoBanGroups => match client
                        .get_group_cached(
                            &id,
                            false,
                            if recheck.contains(&id) {
                                celeste_vrchat::entity_cache::ALWAYS_FETCH
                            } else {
                                celeste_vrchat::entity_cache::within_1_day()
                            },
                        )
                        .await
                    {
                        Ok(group) => Ok(group.name),
                        Err(error) => {
                            not_found = celeste_vrchat::entity_cache::is_not_found(&error);
                            Err(error.to_string())
                        }
                    },
                    NameResolutionTarget::WatchedAvatars => match client
                        .get_avatar_cached(
                            &id,
                            celeste_vrchat::entity_cache::ALWAYS_PREFER_CACHED,
                        )
                        .await
                    {
                        Ok(avatar) => Ok(avatar.name),
                        Err(error) => {
                            not_found = celeste_vrchat::entity_cache::is_not_found(&error);
                            Err(error.to_string())
                        }
                    },
                };
                if tx.send(NameResolution { target, id, result, not_found }).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        true
    }

    fn ensure_background_name_resolution(&mut self, ctx: &egui::Context) {
        if self.background_name_resolution_started {
            return;
        }
        let signed_in = self
            .vrchat_slot
            .try_read()
            .map(|slot| slot.is_some())
            .unwrap_or(false);
        if !signed_in {
            return;
        }

        self.background_name_resolution_started = true;
        self.name_resolution_queue.extend([
            NameResolutionTarget::WatchedGroups,
            NameResolutionTarget::WatchedUsers,
            NameResolutionTarget::WatchedAvatars,
            NameResolutionTarget::AutoBanGroups,
        ]);
        self.start_next_name_resolution(ctx.clone());
    }

    fn start_next_name_resolution(&mut self, ctx: egui::Context) {
        while self.name_resolution_rx.is_none() {
            let Some(target) = self.name_resolution_queue.pop_front() else {
                break;
            };
            if self.start_name_resolution(target, ctx.clone()) {
                break;
            }
        }
    }

    fn set_name_resolution_notice(&mut self, target: NameResolutionTarget, message: String) {
        match target {
            NameResolutionTarget::AutoBanGroups => self.auto_ban_group_notice = Some(message),
            NameResolutionTarget::WatchedUsers
            | NameResolutionTarget::WatchedGroups
            | NameResolutionTarget::WatchedAvatars => self.watch_list_notice = Some(message),
        }
    }

    /// What a pass over the watched groups did, in one line, written for
    /// somebody reading their own log rather than for a developer.
    ///
    /// Says how many groups VRChat no longer has, because that is the
    /// number that explains a watch list quietly shrinking in usefulness,
    /// and names the tag so the entries can be found in the file.
    fn report_watched_group_resolution(
        &self,
        resolved: usize,
        total: usize,
        outcome: celeste_core::watched_groups::RemovedMarkOutcome,
    ) {
        let missing = total.saturating_sub(resolved);
        if missing == 0 {
            tracing::info!("Checked {total} watched group names against VRChat; all of them still exist");
            return;
        }
        let newly = if outcome.newly_marked > 0 {
            format!(", {} of them for the first time", outcome.newly_marked)
        } else {
            String::new()
        };
        tracing::info!(
            "Checked {total} watched group names against VRChat: {missing} no longer exist{newly}. \
             They are tagged REMOVED in watched_groups.json, and Celeste asks VRChat about \
             a few of them again each time it starts"
        );
        // Said separately because it is a different kind of claim: the
        // line above is what this pass did, and this one is what the file
        // on disk says afterwards. They disagreeing is the bug worth
        // hearing about, and only a read-back can catch it.
        match outcome.persisted {
            Some(persisted) if persisted == missing => {
                tracing::debug!("watched_groups.json now carries {persisted} REMOVED tags, as expected");
            }
            Some(persisted) => {
                tracing::warn!(
                    "watched_groups.json carries {persisted} REMOVED tags but {missing} groups are \
                     missing from VRChat. Something else is writing that file; the rest will be \
                     marked on the next launch"
                );
            }
            None => tracing::warn!("Could not read watched_groups.json back to check the REMOVED tags"),
        }
    }

    fn poll_name_resolution(&mut self, ctx: &egui::Context) {
        let mut results = Vec::new();
        let mut disconnected = false;
        let mut gone_from_vrchat: Vec<String> = Vec::new();
        if let Some(rx) = &self.name_resolution_rx {
            loop {
                match rx.try_recv() {
                    Ok(result) => results.push(result),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        for resolved in results {
            if resolved.id.is_empty() {
                let message = match resolved.result {
                    Ok(name) => name,
                    Err(error) => error,
                };
                self.set_name_resolution_notice(
                    resolved.target,
                    message,
                );
                self.name_resolution_progress = None;
                continue;
            }
            let succeeded = match resolved.result {
                Ok(name) => {
                    match resolved.target {
                        NameResolutionTarget::WatchedUsers => {
                            self.watched_users.record_seen_name(&resolved.id, &name)
                        }
                        NameResolutionTarget::WatchedGroups => {
                            // A group that answers again is live again, with
                            // its type, message and notes exactly as they
                            // were -- the mark is the only thing that goes.
                            if self.watched_groups.clear_removed(&resolved.id) {
                                tracing::info!(
                                    "The watched group \"{name}\" exists on VRChat again, so it is being watched as normal once more"
                                );
                            }
                            self.watched_groups.record_seen_name(&resolved.id, &name);
                        }
                        NameResolutionTarget::WatchedAvatars => {
                            self.watched_avatars.record_seen_name(&resolved.id, &name)
                        }
                        NameResolutionTarget::AutoBanGroups => {
                            self.auto_ban_groups.record_seen_name(&resolved.id, &name)
                        }
                    }
                    true
                }
                Err(error) => {
                    // One line per id put 132 near-identical entries in the
                    // log on every launch of an install with a long watch
                    // list, which is how a log stops being read at all. The
                    // per-id detail stays at trace; the pass reports itself
                    // in one line below.
                    tracing::trace!(id = %resolved.id, %error, "Could not resolve saved entity name");
                    if resolved.target == NameResolutionTarget::WatchedGroups && resolved.not_found {
                        // Collected, not written: the file is saved once
                        // when the pass finishes. Writing per group meant
                        // rewriting every entry a hundred-odd times in one
                        // frame.
                        gone_from_vrchat.push(resolved.id.clone());
                    }
                    false
                }
            };
            if let Some((target, completed, total, failed)) = self.name_resolution_progress.as_mut()
            {
                if *target == resolved.target {
                    *completed += 1;
                    if !succeeded {
                        *failed += 1;
                    }
                    let message = if *completed == *total {
                        format!(
                            "Resolved {} of {} names; {} unavailable.",
                            *total - *failed,
                            total,
                            failed
                        )
                    } else {
                        format!("Resolving {completed} of {total} names…")
                    };
                    let finished = *completed == *total;
                    let resolved_count = *total - *failed;
                    let total_count = *total;
                    let target = *target;
                    self.set_name_resolution_notice(target, message);
                    if finished && target == NameResolutionTarget::WatchedGroups {
                        let outcome =
                            self.watched_groups.mark_removed_all(&gone_from_vrchat);
                        gone_from_vrchat.clear();
                        self.report_watched_group_resolution(
                            resolved_count,
                            total_count,
                            outcome,
                        );
                    }
                }
            }
        }
        if disconnected {
            self.name_resolution_rx = None;
            self.name_resolution_progress = None;
            self.start_next_name_resolution(ctx.clone());
        }
    }

    fn utility_windows(&mut self, ctx: &egui::Context) {
        self.open_full_setup_if_requested(ctx);
        if let Some(kind) = self.watch_list_open {
            let mut open = true;
            let mut remove_id = None;
            egui::Window::new(kind.label())
                .default_width(620.0)
                .default_height(440.0)
                .open(&mut open)
                // The list scrolls by itself unless there is no room for
                // it below everything else.
                .vscroll(ctx.content_rect().height() < 560.0)
                .max_height((ctx.content_rect().height() - 80.0).max(120.0))
                .show(ctx, |ui| {
                    ui.label(format!(
                        "Manage the IDs stored in {}. New entries use the default type and can be given messages, notes, tags, priorities, and other options through Celeste's Discord watched-list commands.",
                        kind.file_name()
                    ));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let response = ui.add(
                            egui::TextEdit::singleline(&mut self.watch_list_input)
                                .hint_text(kind.hint())
                                .desired_width(390.0),
                        );
                        let submit = ui.button("Add").clicked()
                            || (response.lost_focus()
                                && ui.input(|input| input.key_pressed(egui::Key::Enter)));
                        if submit {
                            let id = self.watch_list_input.trim().to_string();
                            let result = match kind {
                                WatchListKind::Users => {
                                    if !self.watched_users.is_valid_id(&id) {
                                        Err("Enter a valid VRChat user ID beginning with usr_.".to_string())
                                    } else if self.watched_users.get_watched_entity(&id).is_some() {
                                        Err("That user is already watched.".to_string())
                                    } else {
                                        self.watched_users.add_watched_entity(
                                            celeste_core::watched_entities::WatchedEntity::new(&id),
                                        );
                                        Ok(())
                                    }
                                }
                                WatchListKind::Groups => {
                                    if !id.starts_with("grp_") || id.len() <= 4 || id.chars().any(char::is_whitespace) {
                                        Err("Enter a valid VRChat group ID beginning with grp_.".to_string())
                                    } else if self.watched_groups.get_watched_group(&id).is_some() {
                                        Err("That group is already watched.".to_string())
                                    } else {
                                        self.watched_groups.add_watched_group(
                                            celeste_core::watched_groups::WatchedGroup::new(&id),
                                        );
                                        Ok(())
                                    }
                                }
                                WatchListKind::Avatars => {
                                    if !self.watched_avatars.is_valid_id(&id) {
                                        Err("Enter a valid VRChat avatar ID beginning with avtr_.".to_string())
                                    } else if self.watched_avatars.get_watched_entity(&id).is_some() {
                                        Err("That avatar is already watched.".to_string())
                                    } else {
                                        self.watched_avatars.add_watched_entity(
                                            celeste_core::watched_entities::WatchedEntity::new(&id),
                                        );
                                        Ok(())
                                    }
                                }
                            };
                            match result {
                                Ok(()) => {
                                    self.watch_list_notice = Some(format!("Added {id}."));
                                    self.watch_list_input.clear();
                                }
                                Err(message) => self.watch_list_notice = Some(message),
                            }
                        }
                    });
                    if let Some(notice) = &self.watch_list_notice {
                        ui.label(egui::RichText::new(notice).small());
                    }
                    ui.separator();
                    ui.add(
                        egui::TextEdit::singleline(&mut self.watch_list_search)
                            .hint_text("Search names, IDs, types, or messages...")
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(4.0);

                    let mut entries: Vec<(String, Option<String>, String, Option<String>)> = match kind {
                        WatchListKind::Users => self
                            .watched_users
                            .get_all()
                            .into_iter()
                            .map(|entry| (entry.id, entry.last_seen_name, entry.r#type.as_str().to_string(), entry.message))
                            .collect(),
                        WatchListKind::Groups => self
                            .watched_groups
                            .get_all()
                            .into_iter()
                            .map(|entry| (entry.id, entry.last_seen_name, entry.r#type.as_str().to_string(), entry.message))
                            .collect(),
                        WatchListKind::Avatars => self
                            .watched_avatars
                            .get_all()
                            .into_iter()
                            .map(|entry| (entry.id, entry.last_seen_name, entry.r#type.as_str().to_string(), entry.message))
                            .collect(),
                    };
                    let query = self.watch_list_search.trim().to_lowercase();
                    if !query.is_empty() {
                        entries.retain(|(id, name, entry_type, message)| {
                            id.to_lowercase().contains(&query)
                                || name.as_deref().is_some_and(|value| value.to_lowercase().contains(&query))
                                || entry_type.to_lowercase().contains(&query)
                                || message.as_deref().is_some_and(|value| value.to_lowercase().contains(&query))
                        });
                    }
                    entries.sort_by(|left, right| {
                        let left_label = left.1.as_deref().or_else(|| {
                            (kind == WatchListKind::Groups)
                                .then_some(left.3.as_deref())
                                .flatten()
                        });
                        let right_label = right.1.as_deref().or_else(|| {
                            (kind == WatchListKind::Groups)
                                .then_some(right.3.as_deref())
                                .flatten()
                        });
                        left_label
                            .unwrap_or(&left.0)
                            .to_lowercase()
                            .cmp(&right_label.unwrap_or(&right.0).to_lowercase())
                    });
                    if entries.is_empty() {
                        ui.label(egui::RichText::new(if query.is_empty() { "This list is empty." } else { "No entries match this search." }).weak());
                    } else {
                        ui.label(format!("{} result{}", entries.len(), if entries.len() == 1 { "" } else { "s" }));
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            for (id, name, entry_type, message) in entries {
                                let saved_label = (kind == WatchListKind::Groups)
                                    .then(|| message.as_deref().map(str::trim))
                                    .flatten()
                                    .filter(|value| !value.is_empty());
                                let headline = name
                                    .as_deref()
                                    .or(saved_label)
                                    .unwrap_or("Resolving name…");
                                let message_is_headline = name.is_none() && saved_label.is_some();
                                egui::Frame::NONE
                                    .fill(crate::theme::WELL)
                                    .corner_radius(egui::CornerRadius::same(crate::theme::RADIUS_PANEL))
                                    .inner_margin(egui::Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.vertical(|ui| {
                                                // Room for Remove.
                                                ui.set_max_width((ui.available_width() - 96.0).max(80.0));
                                                ui.label(
                                                    egui::RichText::new(
                                                        headline,
                                                    )
                                                    .strong()
                                                    .size(16.0),
                                                );
                                                ui.label(egui::RichText::new(&id).monospace().small().weak());
                                                ui.horizontal_wrapped(|ui| {
                                                    ui.label(egui::RichText::new(entry_type).small().weak());
                                                    if !message_is_headline {
                                                        if let Some(message) = message
                                                            .as_deref()
                                                            .map(str::trim)
                                                            .filter(|value| !value.is_empty())
                                                        {
                                                            ui.label(
                                                                egui::RichText::new(message).small(),
                                                            );
                                                        }
                                                    }
                                                });
                                            });
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                if ui.button("Remove").clicked() {
                                                    remove_id = Some(id.clone());
                                                }
                                            });
                                        });
                                    });
                                ui.add_space(4.0);
                            }
                        });
                    }
                });
            if let Some(id) = remove_id {
                let removed = match kind {
                    WatchListKind::Users => self.watched_users.remove_watched_entity(&id),
                    WatchListKind::Groups => self.watched_groups.remove_watched_group(&id),
                    WatchListKind::Avatars => self.watched_avatars.remove_watched_entity(&id),
                };
                if removed {
                    self.watch_list_notice = Some(format!("Removed {id}."));
                }
            }
            if !open {
                self.watch_list_open = None;
            }
        }
        if self.auto_ban_groups_open {
            let mut open = true;
            let mut remove_id = None;
            // Same condition the listener gates on: one staff source is
            // enough, and without one nothing on this list is ever acted on.
            let configured = !self.staff_list.get_ids().is_empty()
                || self.watched_groups.has_staff_group();
            egui::Window::new("Automatic ban groups")
                .default_width(620.0)
                .default_height(440.0)
                .open(&mut open)
                // The list scrolls by itself unless there is no room for
                // it below everything else.
                .vscroll(ctx.content_rect().height() < 560.0)
                .max_height((ctx.content_rect().height() - 80.0).max(120.0))
                .show(ctx, |ui| {
                    ui.label("When a player joins your configured group's live instance, Celeste can check their visible group memberships and automatically ban them from your group if one matches this list.");
                    ui.add_space(4.0);
                    ui.colored_label(
                        crate::theme::WARN,
                        "This performs a real moderation action using the VRChat account signed into Celeste.",
                    );
                    ui.label(
                        egui::RichText::new("That account must have permission to manage group bans. Hidden memberships cannot be detected. VRChat's public API can prevent re-entry with a group ban, but it cannot press the in-client Kick User action; Celeste reports when that manual kick may still be needed.")
                            .small()
                            .weak(),
                    );
                    if !configured {
                        ui.add_space(4.0);
                        ui.colored_label(
                            crate::theme::WARN,
                            "Automatic ban is disabled: Celeste does not know who your staff are.",
                        );
                        ui.label(
                            egui::RichText::new("Nothing on this list is acted on until you add your moderators with /staff-list add, or set your moderation group's type to STAFF under Watched groups. This is required so that a half-configured install cannot ban your own staff.")
                                .small()
                                .weak(),
                        );
                    }
                    ui.separator();
                    ui.label("VRChat group ID to match");
                    ui.horizontal(|ui| {
                        let response = ui.add(
                            egui::TextEdit::singleline(&mut self.auto_ban_group_input)
                                .hint_text("grp_...")
                                .desired_width(390.0),
                        );
                        let submit = ui.button("Add to automatic bans").clicked()
                            || (response.lost_focus()
                                && ui.input(|input| input.key_pressed(egui::Key::Enter)));
                        if submit && !configured {
                            self.auto_ban_group_notice = Some(
                                "Add your staff first: `/staff-list add`, or set your moderation group's type to STAFF under Watched groups. Automatic ban stays disabled until one of those exists.".to_string(),
                            );
                        } else if submit {
                            match self.auto_ban_groups.add(&self.auto_ban_group_input) {
                                Ok(true) => {
                                    let id = self.auto_ban_group_input.trim().to_string();
                                    self.auto_ban_group_input.clear();
                                    self.auto_ban_group_notice = Some(format!("Added {id}. Celeste will learn its current name from the first visible match."));
                                }
                                Ok(false) => {
                                    self.auto_ban_group_notice = Some("That group is already on the automatic-ban list.".to_string());
                                }
                                Err(error) => {
                                    self.auto_ban_group_notice = Some(error.to_string());
                                }
                            }
                        }
                    });
                    if let Some(notice) = &self.auto_ban_group_notice {
                        ui.label(egui::RichText::new(notice).small());
                    }
                    ui.separator();
                    ui.add(
                        egui::TextEdit::singleline(&mut self.auto_ban_group_search)
                            .hint_text("Search group names or IDs...")
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(4.0);

                    let query = self.auto_ban_group_search.trim().to_lowercase();
                    let groups: Vec<_> = self
                        .auto_ban_groups
                        .get_all()
                        .into_iter()
                        .filter(|group| {
                            query.is_empty()
                                || group.id.to_lowercase().contains(&query)
                                || group.last_seen_name.as_deref().is_some_and(|name| name.to_lowercase().contains(&query))
                        })
                        .collect();
                    if groups.is_empty() {
                        ui.label(
                            egui::RichText::new(if query.is_empty() {
                                "No automatic-ban groups configured."
                            } else {
                                "No groups match this search."
                            })
                            .weak(),
                        );
                    } else {
                        ui.label(format!(
                            "{} configured automatic-ban group{}",
                            groups.len(),
                            if groups.len() == 1 { "" } else { "s" }
                        ));
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            for group in groups {
                                egui::Frame::NONE
                                    .fill(crate::theme::WELL)
                                    .corner_radius(egui::CornerRadius::same(crate::theme::RADIUS_PANEL))
                                    .inner_margin(egui::Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.vertical(|ui| {
                                                // Room for Remove.
                                                ui.set_max_width((ui.available_width() - 96.0).max(80.0));
                                                ui.label(
                                                    egui::RichText::new(
                                                        group
                                                            .last_seen_name
                                                            .as_deref()
                                                            .unwrap_or(
                                                                "Name learned on first visible match",
                                                            ),
                                                    )
                                                    .strong()
                                                    .size(16.0),
                                                );
                                                ui.label(egui::RichText::new(&group.id).monospace().small().weak());
                                            });
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui.button("Remove").clicked() {
                                                        remove_id = Some(group.id.clone());
                                                    }
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(4.0);
                            }
                        });
                    }
                });
            if let Some(group_id) = remove_id {
                if self.auto_ban_groups.remove(&group_id) {
                    self.auto_ban_group_notice = Some(format!("Removed {group_id}."));
                }
            }
            if !open {
                self.auto_ban_groups_open = false;
            }
        }
        if self.clear_instance_confirm {
            let mut confirm = false;
            let mut cancel = false;
            egui::Window::new("Clear current instance?")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label("Clear every player row from the current Instance view?");
                    ui.label(
                        egui::RichText::new(
                            "New VRChat log events will continue to populate the table.",
                        )
                        .small()
                        .weak(),
                    );
                    ui.horizontal(|ui| {
                        confirm = ui.button("Clear instance").clicked();
                        cancel = ui.button("Cancel").clicked();
                    });
                });
            if confirm {
                self.state.clear_instance();
                self.state.append_cli_output("Instance cleared.");
                self.clear_instance_confirm = false;
            } else if cancel {
                self.clear_instance_confirm = false;
            }
        }

        if self.setup_guide_open {
            let mut open = true;
            let mut action = crate::guide::GuideAction::None;
            egui::Window::new("Setup and permissions")
                .default_width(640.0)
                .default_height(520.0)
                .open(&mut open)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        action = crate::guide::render(ui, true);
                    });
                });
            match action {
                crate::guide::GuideAction::CopyInvite => {
                    let link = celeste_discord::setup_guide::invite_url(0)
                        .replace("client_id=0", "client_id=CLIENT_ID");
                    ctx.copy_text(link);
                    self.state.append_cli_output(
                        "Invite link copied. Replace CLIENT_ID with your application id from the Discord Developer Portal.",
                    );
                }
                crate::guide::GuideAction::OpenFullSetup => {
                    self.setup_guide_open = false;
                    self.open_full_setup = true;
                }
                crate::guide::GuideAction::None => {}
            }
            if !open {
                self.setup_guide_open = false;
            }
        }

        if self.diagnostics_open {
            let mut report = self.diagnostics_report();
            report.push_str(&self.graphics_and_performance_report(ctx));
            let mut open = true;
            egui::Window::new("Diagnostics")
                .default_width(680.0)
                .default_height(440.0)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Copy report").clicked() {
                            ui.ctx().copy_text(report.clone());
                        }
                        if ui.button("Open data folder").clicked() {
                            if let Err(error) = open::that(&self.data_dir) {
                                self.state.append_cli_output(format!(
                                    "Could not open data folder: {error}"
                                ));
                            }
                        }
                    });
                    ui.separator();
                    egui::ScrollArea::both().show(ui, |ui| {
                        ui.monospace(&report);
                    });
                });
            if !open {
                self.diagnostics_open = false;
            }
        }

        if self.credits_open {
            let credits: Vec<serde_json::Value> =
                serde_json::from_str(include_str!("../resources/credits.json")).unwrap_or_default();
            let mut open = true;
            egui::Window::new("Credits / About Celeste")
                .default_width(650.0)
                .default_height(420.0)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.heading(format!("Celeste {}", celeste_core::identity::VERSION));
                    ui.label(celeste_core::identity::FORK_NOTE);
                    ui.label("A VRChat group moderation logger.");
                    ui.separator();
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        for credit in &credits {
                            let name = credit
                                .get("name")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("Unknown");
                            let role = credit
                                .get("role")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("");
                            let url = credit
                                .get("url")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("");
                            ui.horizontal_wrapped(|ui| {
                                if url.is_empty() {
                                    ui.strong(name);
                                } else if ui.link(name).clicked() {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                                }
                                ui.label(format!("— {role}"));
                            });
                        }
                        ui.separator();
                        ui.collapsing("Scarlet's licence (MIT)", |ui| {
                            ui.label(
                                "Celeste is a rewrite of Scarlet by Vinyarion of the \
                                 Sybyline Network. The parts of Celeste that come from \
                                 Scarlet are used under its MIT License:",
                            );
                            ui.monospace(celeste_core::license::SCARLET_MIT_TEXT);
                        });
                    });
                });
            if !open {
                self.credits_open = false;
            }
        }
    }

    /// Asks for a new data directory, copies the current one into it and
    /// remembers the choice.
    ///
    /// Copy rather than move, and no deletion: the files being relocated
    /// include the only copy of the user's VRChat session and Discord
    /// token, some of the stores hold them open, and a half-finished move
    /// of a live data directory is unrecoverable. Leaving the old folder
    /// alone costs disk and nothing else — the user deletes it once the
    /// new location has started cleanly.
    fn begin_move_data_dir(&mut self) {
        let target = match crate::dialogs::pick_folder(
            "Choose a folder for Celeste's data",
            Some(&self.data_dir),
        ) {
            Ok(Some(target)) => target,
            Ok(None) => return,
            Err(error) => {
                let message = format!("Could not open the folder picker: {error}");
                self.state.append_cli_output(&message);
                self.settings_notice = Some(message);
                return;
            }
        };
        if let Some(problem) = celeste_core::paths::move_target_problem(&self.data_dir, &target) {
            self.state.append_cli_output(&problem);
            self.settings_notice = Some(problem);
            return;
        }
        if ["CELESTE_HOME", "SCARLET_HOME"].iter().any(|key| std::env::var_os(key).is_some()) {
            self.settings_notice = Some(
                "Celeste was started with CELESTE_HOME, which decides the data folder. Change it there instead; nothing was moved."
                    .to_string(),
            );
            return;
        }
        self.move_confirm = Some(target);
    }

    /// Asks in Celeste's own window: a native question needs `zenity` on
    /// Linux, and without it the button would seem to do nothing.
    fn move_confirm_window(&mut self, ctx: &egui::Context) {
        let Some(target) = self.move_confirm.clone() else { return };
        let (mut confirm, mut cancel) = (false, false);
        Self::show_fitted(ctx, egui::Window::new("Move the data folder?")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]), |ui| {
                ui.label(format!(
                    "Celeste will close, copy its data to\n{}\nand open again.\n\nThe old folder is left as it is at\n{}\nYour saved logins are still in it, so delete it once you have seen the new one work.",
                    target.display(),
                    self.data_dir.display()
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    confirm = ui.button("Move and restart").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if confirm {
            celeste_core::paths::queue_move(&self.data_dir, &target);
            self.state.append_cli_output("Restarting Celeste to move the data folder...");
            self.process_controller.restart();
        }
        if confirm || cancel {
            self.move_confirm = None;
        }
    }

    fn begin_legacy_import(&mut self) {
        if self.legacy_archive_job.is_some() {
            return;
        }
        let detected = celeste_core::paths::find_legacy_data_dirs(&self.data_dir)
            .into_iter()
            .next();
        let selection = if let Some(detected) = detected {
            let result = crate::dialogs::message(
                "Celeste - Scarlet data found",
                format!(
                    "Celeste found a legacy Scarlet folder:\n\n{}\n\nUse this folder?\n\nYes: use it\nNo: choose a folder or archive\nCancel: do nothing",
                    detected.display(),
                ),
                rfd::MessageButtons::YesNoCancel,
                rfd::MessageLevel::Info,
            );
            match result {
                Err(error) => {
                    let message = format!("Could not open the Scarlet import question: {error}");
                    self.state.append_cli_output(&message);
                    self.settings_notice = Some(message);
                    return;
                }
                Ok(rfd::MessageDialogResult::Yes) => Some(LegacySource::Folder(detected)),
                Ok(rfd::MessageDialogResult::No) => match pick_legacy_import_source(&self.data_dir)
                {
                    Ok(selection) => selection,
                    Err(error) => {
                        let message = format!("Could not choose Scarlet data: {error}");
                        self.state.append_cli_output(&message);
                        self.settings_notice = Some(message);
                        return;
                    }
                },
                Ok(_) => None,
            }
        } else {
            match pick_legacy_import_source(&self.data_dir) {
                Ok(selection) => selection,
                Err(error) => {
                    let message = format!("Could not choose Scarlet data: {error}");
                    self.state.append_cli_output(&message);
                    self.settings_notice = Some(message);
                    return;
                }
            }
        };
        match selection {
            Some(LegacySource::Folder(folder)) => self.review_legacy_import(folder, None),
            Some(LegacySource::Archive(archive)) => {
                self.legacy_archive_job = Some(crate::archive_job::ArchiveJob::start(archive, &self.data_dir));
            }
            None => {}
        }
    }

    fn legacy_archive_window(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.legacy_archive_job else { return };
        let Some(result) = job.poll() else {
            Self::show_fitted(ctx, egui::Window::new("Import Scarlet data")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]), |ui| job.show(ui));
            return;
        };
        self.legacy_archive_job = None;
        match result {
            Ok((unpacked, archive)) => self.review_legacy_import(unpacked, Some(archive)),
            Err(message) => {
                self.state.report_failure(message.clone());
                self.settings_notice = Some(message);
            }
        }
    }

    /// Checks what an import from `source` would do, asks, and queues it.
    /// `archive` is where `source` was unpacked from.
    fn review_legacy_import(&mut self, source: std::path::PathBuf, archive: Option<std::path::PathBuf>) {
        if !celeste_core::paths::settings_file_usable(&source) {
            let message = format!(
                "{} does not contain a readable, non-empty settings.json, so it was not imported.",
                source.display()
            );
            let _ = crate::dialogs::message(
                "Celeste - not a Scarlet data folder",
                &message,
                rfd::MessageButtons::Ok,
                rfd::MessageLevel::Error,
            );
            self.settings_notice = Some(message);
            if archive.is_some() {
                celeste_core::legacy_archive::cleanup_staging(&source, &self.data_dir);
            }
            return;
        }
        let plan = match celeste_core::legacy_import::inspect(&source, &self.data_dir) {
            Ok(plan) => plan,
            Err(error) => {
                let message = format!("Could not inspect Scarlet data: {error}");
                self.state.append_cli_output(&message);
                self.settings_notice = Some(message);
                if archive.is_some() {
                    celeste_core::legacy_archive::cleanup_staging(&source, &self.data_dir);
                }
                return;
            }
        };
        let security_warning = "SECURITY REMINDER: VRChat and Discord credentials are never transferred. Make sure you have them available to enter again, and double-check that the imported data is correct after Celeste restarts.";
        let mode = if plan.overlapping_files.is_empty() {
            let confirmed = crate::dialogs::message(
                "Celeste - import Scarlet data",
                format!(
                    "Add reusable data from:\n{}\n\ninto Celeste:\n{}\n\n{security_warning}\n\nA backup is created first. Settings and credentials are skipped, the Scarlet folder is never changed, and Celeste must restart to import safely.",
                    archive.as_deref().unwrap_or(&source).display(),
                    self.data_dir.display(),
                ),
                rfd::MessageButtons::OkCancel,
                rfd::MessageLevel::Warning,
            );
            match confirmed {
                Ok(rfd::MessageDialogResult::Ok) => celeste_core::legacy_import::ImportMode::Merge,
                Ok(_) => {
                    if archive.is_some() {
                        celeste_core::legacy_archive::cleanup_staging(&source, &self.data_dir);
                    }
                    return;
                }
                Err(error) => {
                    let message =
                        format!("Could not open the Scarlet import confirmation: {error}");
                    self.state.append_cli_output(&message);
                    self.settings_notice = Some(message);
                    if archive.is_some() {
                        celeste_core::legacy_archive::cleanup_staging(&source, &self.data_dir);
                    }
                    return;
                }
            }
        } else {
            let overlaps = plan
                .overlapping_files
                .iter()
                .map(|file| format!("• {file}"))
                .collect::<Vec<_>>()
                .join("\n");
            let choice = crate::dialogs::message(
                "Celeste - overlapping Scarlet data",
                format!(
                    "Celeste found {} overlapping recognized data location(s):\n\n{overlaps}\n\nChoose Merge to add records Scarlet has while preserving existing Celeste values. Choose Replace to copy Scarlet's recognized data over those overlaps. A full backup is created first.\n\n{security_warning}\n\nSettings and credentials are excluded in both modes.",
                    plan.overlapping_files.len(),
                ),
                rfd::MessageButtons::YesNoCancelCustom(
                    "Merge (recommended)".to_string(),
                    "Replace overlaps".to_string(),
                    "Cancel".to_string(),
                ),
                rfd::MessageLevel::Warning,
            );
            match choice {
                Ok(rfd::MessageDialogResult::Custom(label)) if label.starts_with("Merge") => {
                    celeste_core::legacy_import::ImportMode::Merge
                }
                Ok(rfd::MessageDialogResult::Custom(label)) if label.starts_with("Replace") => {
                    celeste_core::legacy_import::ImportMode::Replace
                }
                // Some native backends return semantic results for custom
                // buttons rather than their labels.
                Ok(rfd::MessageDialogResult::Yes) => celeste_core::legacy_import::ImportMode::Merge,
                Ok(rfd::MessageDialogResult::No) => {
                    celeste_core::legacy_import::ImportMode::Replace
                }
                Ok(_) => {
                    if archive.is_some() {
                        celeste_core::legacy_archive::cleanup_staging(&source, &self.data_dir);
                    }
                    return;
                }
                Err(error) => {
                    let message = format!("Could not open the Scarlet import choice: {error}");
                    self.state.append_cli_output(&message);
                    self.settings_notice = Some(message);
                    if archive.is_some() {
                        celeste_core::legacy_archive::cleanup_staging(&source, &self.data_dir);
                    }
                    return;
                }
            }
        };
        let queued = if let Some(archive) = archive.as_deref() {
            celeste_core::legacy_import::queue_prepared_archive(
                &self.data_dir,
                &source,
                archive,
                mode,
            )
        } else {
            celeste_core::legacy_import::queue(&self.data_dir, &source, mode)
        };
        match queued {
            Ok(()) => {
                let message = "Scarlet import queued. Restarting Celeste to apply it safely...";
                self.state.append_cli_output(message);
                self.settings_notice = Some(message.to_string());
                if !self.process_controller.restart() {
                    self.settings_notice = Some(
                        "Scarlet import is queued, but a restart is already pending. It will run on the next launch."
                            .to_string(),
                    );
                }
            }
            Err(error) => {
                let message = format!("Could not queue the Scarlet import: {error}");
                self.state.append_cli_output(&message);
                self.settings_notice = Some(message);
                if archive.is_some() {
                    celeste_core::legacy_archive::cleanup_staging(&source, &self.data_dir);
                }
            }
        }
    }

    fn prepare_cache_cleanup(&mut self) {
        let Some(settings) = self.settings.as_ref() else {
            return;
        };
        let days = settings.cache_cleanup_days.get().clamp(1, 30);
        let cutoff = std::time::SystemTime::now()
            - std::time::Duration::from_secs(days as u64 * 24 * 60 * 60);
        let files = celeste_core::cache_cleanup::collect_eligible(
            &self.data_dir,
            &celeste_vrchat::log_tail::resolve_vrc_app_data_dir(),
            cutoff,
        );
        if files.is_empty() {
            self.cache_cleanup_notice = Some(format!(
                "Nothing to clean. No disposable files older than {days} day(s) were found."
            ));
            return;
        }
        let bytes = files
            .iter()
            .filter_map(|path| std::fs::metadata(path).ok())
            .map(|metadata| metadata.len())
            .sum();
        self.cache_cleanup_confirm = Some(PendingCacheCleanup {
            files,
            bytes,
            retention_days: days,
        });
    }

    fn cache_cleanup_windows(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.cache_cleanup_rx {
            match rx.try_recv() {
                Ok(report) => {
                    self.cache_cleanup_rx = None;
                    let message = format!(
                        "Cache cleanup complete: {} file(s) deleted, {} failed, {:.1} MiB freed.",
                        report.deleted,
                        report.failed,
                        report.bytes_freed as f64 / (1024.0 * 1024.0),
                    );
                    self.state.append_cli_output(&message);
                    self.cache_cleanup_notice = Some(message);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.cache_cleanup_rx = None;
                    self.cache_cleanup_notice = Some("Cache cleanup stopped unexpectedly.".into());
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some(pending) = self.cache_cleanup_confirm.as_ref() {
            let count = pending.files.len();
            let bytes = pending.bytes;
            let days = pending.retention_days;
            let mut confirm = false;
            let mut cancel = false;
            Self::show_fitted(ctx, egui::Window::new("Confirm cache cleanup")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]), |ui| {
                    ui.label(format!(
                        "{count} disposable file(s) older than {days} day(s) will be permanently deleted."
                    ));
                    ui.label(format!("Estimated space: {:.1} MiB", bytes as f64 / (1024.0 * 1024.0)));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        confirm = ui.button("Delete old files").clicked();
                        cancel = ui.button("Cancel").clicked();
                    });
                });
            if cancel {
                self.cache_cleanup_confirm = None;
            } else if confirm {
                let pending = self.cache_cleanup_confirm.take().unwrap();
                let (tx, rx) = std::sync::mpsc::channel();
                self.cache_cleanup_rx = Some(rx);
                if let Some(settings) = self.settings.clone() {
                    self.runtime_handle.spawn_blocking(move || {
                        let report = celeste_core::cache_cleanup::delete_files(&pending.files);
                        settings.last_cache_cleanup.set(Some(chrono::Utc::now()));
                        let _ = tx.send(report);
                    });
                }
            }
        }

        if self.cache_cleanup_notice.is_some() {
            let message = self.cache_cleanup_notice.clone().unwrap();
            let mut close = false;
            egui::Window::new("Cache cleanup")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(message);
                    ui.add_space(8.0);
                    close = ui.button("Close").clicked();
                });
            if close {
                self.cache_cleanup_notice = None;
            }
        }
    }

    /// Commits any text setting whose buffer differs from what is stored.
    ///
    /// Called before anything that stops the settings list being drawn.
    /// Without it, typing a value and then clicking a different category
    /// (or leaving the tab, or closing the window) throws the value away
    /// with no indication that it was not saved.
    fn flush_pending_setting_edits(&mut self) {
        let Some(settings) = self.settings.clone() else {
            return;
        };
        let mut rejected = Vec::new();
        for descriptor in settings.registry.all() {
            let Some(buffer) = self.settings_edit_buffers.get(descriptor.id()) else {
                continue;
            };
            let stored = descriptor.get_as_string();
            if *buffer == stored {
                continue;
            }
            if !descriptor.set_from_string(buffer, "ui") {
                rejected.push(descriptor.id().to_string());
            }
        }
        for id in rejected {
            if let Some(descriptor) = settings.registry.all().into_iter().find(|d| d.id() == id) {
                self.settings_edit_buffers
                    .insert(id.clone(), descriptor.get_as_string());
            }
            self.state
                .append_cli_output(format!("Setting {id}: value rejected (didn't validate)."));
        }
    }

    /// The control for one setting, sized so the column lines up.
    fn render_setting_control(
        &mut self,
        ui: &mut egui::Ui,
        descriptor: &std::sync::Arc<dyn SettingDescriptor>,
    ) {
        ui.set_width(CONTROL_WIDTH);
        match descriptor.kind() {
            SettingKind::Boolean { default } => {
                let mut value = descriptor.get_as_string() == "true";
                let label = if value { "On" } else { "Off" };
                if ui.checkbox(&mut value, label).changed() {
                    descriptor.set_from_string(&value.to_string(), "ui");
                }
                if value != *default {
                    ui.scope(|ui| {
                        if ui
                            .small_button("Reset")
                            .on_hover_text("Reset to default")
                            .clicked()
                        {
                            descriptor.set_from_string(&default.to_string(), "ui");
                        }
                    });
                }
            }
            SettingKind::IntegerRange { default, min, max } => {
                let stored: i32 = descriptor.get_as_string().parse().unwrap_or(*default);
                // Every save makes a backup, so a drag is saved once, where
                // it ends, and a typed number once it is whole.
                let dragged_to = egui::Id::unique(descriptor.id()).with("dragged-to");
                let mut value = ui.data(|data| data.get_temp(dragged_to)).unwrap_or(stored);
                let number = ui.add(
                    egui::DragValue::new(&mut value)
                        .range(*min..=*max)
                        .speed(1.0)
                        .update_while_editing(false),
                );
                if number.dragged() {
                    ui.data_mut(|data| data.insert_temp(dragged_to, value));
                } else {
                    ui.data_mut(|data| data.remove_temp::<i32>(dragged_to));
                    if value != stored {
                        descriptor.set_from_string(&value.to_string(), "ui");
                    }
                }
                if value != *default {
                    ui.scope(|ui| {
                        if ui
                            .small_button("Reset")
                            .on_hover_text("Reset to default")
                            .clicked()
                        {
                            descriptor.set_from_string(&default.to_string(), "ui");
                        }
                    });
                }
            }
            SettingKind::Enum { variants, .. } => {
                let mut current = descriptor.get_as_string();
                egui::ComboBox::from_id_salt(descriptor.id())
                    .selected_text(current.clone())
                    .width(CONTROL_WIDTH - 24.0)
                    .show_ui(ui, |ui| {
                        for variant in variants {
                            if ui
                                .selectable_value(&mut current, variant.clone(), variant)
                                .changed()
                            {
                                descriptor.set_from_string(variant, "ui");
                            }
                        }
                    });
            }
            SettingKind::StringChoice { valid_values } => {
                let mut current = descriptor.get_as_string();
                let values = valid_values();
                if descriptor.id() == "tts_voice_name" {
                    let hidden = self
                        .settings
                        .as_ref()
                        .map(|settings| settings.tts_hidden_voices.get())
                        .unwrap_or_default();
                    if Self::render_tts_voice_picker(
                        ui,
                        egui::Id::unique(descriptor.id()),
                        &mut current,
                        VoiceChoices { voices: &values, hidden: &hidden },
                        &mut self.tts_voice_search,
                        CONTROL_WIDTH - 24.0,
                        |voice| voice.to_string(),
                    ) {
                        descriptor.set_from_string(&current, "ui");
                    }
                    return;
                }
                let selected = if current.is_empty() {
                    "System default".to_string()
                } else {
                    string_choice_label(descriptor.id(), &current).to_string()
                };
                egui::ComboBox::from_id_salt(descriptor.id())
                    .selected_text(selected)
                    .width(CONTROL_WIDTH - 24.0)
                    .show_ui(ui, |ui| {
                    // Short-circuits, so the row is not drawn at all for
                    // the renderer setting, which has no "system default".
                    if descriptor.id() != "graphics_renderer"
                        && ui
                            .selectable_value(&mut current, String::new(), "System default")
                            .changed()
                    {
                        descriptor.set_from_string("", "ui");
                    }
                    if values.is_empty() {
                        ui.weak("(nothing installed)");
                    }
                    for value in values {
                        if ui
                            .selectable_value(
                                &mut current,
                                value.clone(),
                                string_choice_label(descriptor.id(), &value),
                            )
                            .changed()
                        {
                            descriptor.set_from_string(&value, "ui");
                        }
                    }
                });
            }
            SettingKind::Void { task } => {
                if ui.button("Run").clicked() {
                    task();
                }
            }
            // A list setting is not a line of text. It used to fall through
            // to the single-line box below, which cannot contain a newline
            // at all -- so the avatar databases showed as one URL in a
            // field too narrow to read, and a multi-entry list could not be
            // edited in the window.
            SettingKind::StringArrayPattern { .. } => {
                if descriptor.id() == "tts_hidden_voices" {
                    self.render_tts_hidden_voices_control(ui, descriptor);
                    return;
                }
                let current: Vec<String> = descriptor
                    .get_as_string()
                    .lines()
                    .map(|line| line.trim().to_string())
                    .filter(|line| !line.is_empty())
                    .collect();
                match known_choices_for(descriptor.id()) {
                    // Settings whose values come from a known catalogue are
                    // a choice between named things, not free text.
                    Some(catalogue) => {
                        let mut selected = current.clone();
                        let total = catalogue.len();
                        let summary = match selected.len() {
                            0 => "None selected".to_string(),
                            n => format!("{n} of {total} selected"),
                        };
                        egui::ComboBox::from_id_salt(descriptor.id())
                            .selected_text(summary)
                            .width(CONTROL_WIDTH - 24.0)
                            .show_ui(ui, |ui| {
                                for (label, value) in &catalogue {
                                    let mut on = selected.iter().any(|item| item == value);
                                    if ui.checkbox(&mut on, label).changed() {
                                        if on {
                                            selected.push(value.clone());
                                        } else {
                                            selected.retain(|item| item != value);
                                        }
                                        descriptor.set_from_string(&selected.join("\n"), "ui");
                                    }
                                }
                            });
                    }
                    // Everything else is a genuinely free list, so give it
                    // a box that can hold more than one line.
                    None => {
                        let id = descriptor.id().to_string();
                        let widget_id = egui::Id::unique(("setting-list", &id));
                        let stored = descriptor.get_as_string();
                        let focused = ui.memory(|memory| memory.has_focus(widget_id));
                        let buf = self
                            .settings_edit_buffers
                            .entry(id.clone())
                            .or_insert_with(|| stored.clone());
                        if !focused && *buf != stored {
                            *buf = stored.clone();
                        }
                        let response = ui.add(
                            egui::TextEdit::multiline(buf)
                                .id(widget_id)
                                .desired_width(CONTROL_WIDTH - 12.0)
                                .desired_rows(3)
                                .hint_text("One per line"),
                        );
                        if response.lost_focus() && !descriptor.set_from_string(buf, "ui") {
                            *buf = descriptor.get_as_string();
                            self.state.append_cli_output(format!(
                                "Setting {id}: value rejected (didn't validate)."
                            ));
                        }
                    }
                }
            }
            _ => {
                // Text-ish settings are edited in a buffer and committed,
                // rather than writing on every keystroke, so a half-typed
                // value is never stored. Two things that has to get right,
                // both of which it previously got wrong:
                //
                // 1. The buffer was created once with `or_insert_with` and
                //    never resynced, so a value changed anywhere else --
                //    `/settings edit` in Discord, a reset, a reload -- left
                //    a stale string in the box that the next focus loss
                //    would write straight back over the newer value.
                // 2. It only committed on `lost_focus`. Clicking a
                //    different settings category destroys the widget
                //    without that ever being delivered, so anything typed
                //    and not followed by a click *inside* the settings list
                //    was silently discarded. That is the "settings don't
                //    save sometimes" case.
                let id = descriptor.id().to_string();
                let widget_id = egui::Id::unique(("setting-edit", &id));
                let stored = descriptor.get_as_string();
                let focused = ui.memory(|memory| memory.has_focus(widget_id));
                let buf = self
                    .settings_edit_buffers
                    .entry(id.clone())
                    .or_insert_with(|| stored.clone());
                // While the field is idle it mirrors the store, so it can
                // neither show nor write back something stale.
                if !focused && *buf != stored {
                    *buf = stored.clone();
                }
                let response = ui.add(
                    egui::TextEdit::singleline(buf)
                        .id(widget_id)
                        .desired_width(CONTROL_WIDTH - 12.0),
                );
                let entered =
                    response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if commit_text_setting(response.lost_focus(), entered) {
                    let accepted = descriptor.set_from_string(buf, "ui");
                    if !accepted {
                        // Put the stored value back rather than leaving a
                        // rejected string sitting in the box looking saved.
                        *buf = descriptor.get_as_string();
                        self.state.append_cli_output(format!(
                            "Setting {id}: value rejected (didn't validate)."
                        ));
                    }
                }
            }
        }
    }

    /// A searchable picker shared by Settings and guided-tour narration.
    ///
    /// Voice discovery can return hundreds of eSpeak entries. A normal
    /// ComboBox only reveals a few tall rows at a time, which makes a voice
    /// from a later engine look as if it was never detected. The search and
    /// visibility filter live here so both entry points behave identically.
    fn render_tts_voice_picker(
        ui: &mut egui::Ui,
        id: egui::Id,
        current: &mut String,
        choices: VoiceChoices<'_>,
        search: &mut String,
        width: f32,
        label: impl Fn(&str) -> String,
    ) -> bool {
        let VoiceChoices { voices, hidden } = choices;
        let current_value = current.clone();
        let current_is_hidden = celeste_core::tts_voices::voice_is_hidden(&current_value, hidden);
        let selected_text = if current_value.is_empty() {
            "System default".to_string()
        } else {
            let label = label(&current_value);
            if current_is_hidden {
                format!("{label} (hidden from picker)")
            } else {
                label
            }
        };
        let search_id = id.with("search");
        let mut chosen: Option<String> = None;

        egui::ComboBox::from_id_salt(id)
            .selected_text(selected_text)
            .width(width)
            // The popup contains a text field and, in Settings, can be
            // opened immediately before the visibility manager. The default
            // CloseOnClick would close it before either control could work.
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .height(420.0)
            .show_ui(ui, |ui| {
                ui.set_min_width(width);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(search)
                            .id(search_id)
                            .desired_width((width - 58.0).max(140.0))
                            .hint_text("Search voices…"),
                    );
                    if !search.is_empty() && ui.small_button("Clear").clicked() {
                        search.clear();
                        ui.memory_mut(|memory| memory.request_focus(search_id));
                    }
                });
                ui.add_space(3.0);
                ui.separator();

                if ui
                    .selectable_label(current_value.is_empty(), "System default")
                    .clicked()
                {
                    chosen = Some(String::new());
                }

                if current_is_hidden {
                    ui.label(
                        egui::RichText::new(
                            "The selected voice is hidden from this picker; manage visible voices below.",
                        )
                        .small()
                        .weak(),
                    );
                }

                let query = search.trim().to_string();
                let mut matches = 0usize;
                for voice in voices {
                    if celeste_core::tts_voices::voice_is_hidden(voice, hidden)
                        || !voice_matches_query(voice, &query)
                    {
                        continue;
                    }
                    matches += 1;
                    if ui
                        .selectable_label(current_value == *voice, label(voice))
                        .clicked()
                    {
                        chosen = Some(voice.clone());
                    }
                }
                if voices.is_empty() {
                    ui.weak("(nothing installed)");
                } else if matches == 0 {
                    ui.weak("No visible voices match this search.");
                }
            });

        let Some(chosen) = chosen else {
            return false;
        };
        let changed = *current != chosen;
        *current = chosen;
        // A search is a one-pick action. Clearing it makes the next opening
        // start from the full, curated list instead of a stale narrow slice.
        search.clear();
        egui::Popup::close_all(ui.ctx());
        changed
    }

    /// Edits `tts_hidden_voices` as a friendly visibility manager rather
    /// than making someone type implementation-shaped `engine/*` rules.
    fn render_tts_hidden_voices_control(
        &mut self,
        ui: &mut egui::Ui,
        descriptor: &std::sync::Arc<dyn SettingDescriptor>,
    ) {
        let voices = celeste_core::tts_voices::installed();
        let mut rules = normalized_voice_visibility_rules(&descriptor.get_as_string());
        let hidden_count = voices
            .iter()
            .filter(|voice| celeste_core::tts_voices::voice_is_hidden(voice, &rules))
            .count();
        let summary = if voices.is_empty() {
            "No voices installed".to_string()
        } else {
            format!(
                "{} shown · {hidden_count} hidden",
                voices.len().saturating_sub(hidden_count)
            )
        };
        let groups = grouped_tts_voices(&voices);
        let mut rules_changed = false;

        egui::ComboBox::from_id_salt(descriptor.id())
            .selected_text(summary)
            .width(CONTROL_WIDTH - 24.0)
            .height(460.0)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show_ui(ui, |ui| {
                ui.set_min_width(390.0);
                ui.label("Hide entries from Celeste's voice pickers. This does not uninstall or disable speech.");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.tts_hidden_voice_search)
                            .id(egui::Id::unique("tts-hidden-voice-search"))
                            .desired_width(260.0)
                            .hint_text("Find an engine or voice…"),
                    );
                    if !self.tts_hidden_voice_search.is_empty()
                        && ui.small_button("Clear").clicked()
                    {
                        self.tts_hidden_voice_search.clear();
                    }
                });
                ui.horizontal(|ui| {
                    if !rules.is_empty() && ui.small_button("Show every voice").clicked() {
                        rules.clear();
                        rules_changed = true;
                    }
                    ui.weak("Whole-engine choices keep the long eSpeak lists out of both pickers.");
                });
                ui.add_space(3.0);
                ui.separator();

                let query = self.tts_hidden_voice_search.trim().to_string();
                let mut any_group = false;
                for (engine, engine_voices) in &groups {
                    let engine_matches = voice_matches_query(engine, &query);
                    let matching_voices: Vec<&String> = engine_voices
                        .iter()
                        .filter(|voice| voice_matches_query(voice, &query))
                        .collect();
                    if !query.is_empty() && !engine_matches && matching_voices.is_empty() {
                        continue;
                    }
                    any_group = true;
                    let shown_voices: Vec<&String> = if engine_matches {
                        engine_voices.iter().collect()
                    } else {
                        matching_voices
                    };
                    let engine_rule = format!("{engine}/*");
                    let group_label = format!(
                        "{} ({} voice{})",
                        tts_engine_label(engine),
                        engine_voices.len(),
                        if engine_voices.len() == 1 { "" } else { "s" }
                    );
                    egui::CollapsingHeader::new(group_label)
                        .id_salt(("tts-hidden-voice-engine", engine))
                        .open((!query.is_empty()).then_some(true))
                        .show(ui, |ui| {
                            let mut hide_engine = has_voice_visibility_rule(&rules, &engine_rule);
                            if ui
                                .checkbox(
                                    &mut hide_engine,
                                    format!("Hide all {} voices", tts_engine_label(engine)),
                                )
                                .changed()
                            {
                                if hide_engine {
                                    if !has_voice_visibility_rule(&rules, &engine_rule) {
                                        rules.push(engine_rule.clone());
                                    }
                                } else {
                                    rules.retain(|rule| rule.trim() != engine_rule);
                                }
                                rules_changed = true;
                            }
                            if hide_engine {
                                ui.weak(
                                    "All voices from this engine are hidden. Show the engine to manage individual voices.",
                                );
                            } else {
                                for voice in shown_voices {
                                    let mut hide_voice = has_voice_visibility_rule(&rules, voice);
                                    if ui.checkbox(&mut hide_voice, voice).changed() {
                                        if hide_voice {
                                            if !has_voice_visibility_rule(&rules, voice) {
                                                rules.push(voice.clone());
                                            }
                                        } else {
                                            rules.retain(|rule| rule.trim() != voice);
                                        }
                                        rules_changed = true;
                                    }
                                }
                            }
                        });
                }
                if !any_group {
                    ui.weak("No installed voices match this search.");
                }
            });

        if rules_changed {
            normalize_voice_visibility_rules(&mut rules);
            descriptor.set_from_string(&rules.join("\n"), "ui");
        }
    }

    fn cli_tab(&mut self, ui: &mut egui::Ui) {
        // In a very low window the line to type in matters more.
        if ui.available_height() >= 200.0 {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.heading(self.section_title("Command console"));
                    ui.label(
                        egui::RichText::new(
                            "Run local Celeste maintenance commands and inspect their output.",
                        )
                        .small()
                        .weak(),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Clear output").clicked() {
                        self.state.clear_cli_log();
                    }
                });
            });
            ui.add_space(8.0);
        }

        let available_height = (ui.available_height() - 50.0).max(0.0);
        Self::inset_frame().show(ui, |ui| {
            // The frame's own margins and border come out of the space.
            let height = (available_height - 26.0).max(24.0);
            ui.set_min_width(ui.available_width());
            ui.set_min_height(height);
            egui::ScrollArea::vertical()
                .max_height(height)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    self.state.with_cli_log(|lines| {
                        for line in lines {
                            ui.label(
                                egui::RichText::new(&line.0)
                                    .monospace()
                                    .color(crate::theme::TEXT_DIM),
                            );
                        }
                    });
                });
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(">").monospace().strong());
            let width = (ui.available_width() - 78.0).max(120.0);
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.cli_input)
                    .desired_width(width)
                    .hint_text("Type help for available commands"),
            );
            let run = ui.add(self.primary_button("Run")).clicked()
                || (response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            if run && !self.cli_input.trim().is_empty() {
                self.run_cli_command(ui.ctx(), self.cli_input.trim().to_string());
                self.cli_input.clear();
            }
        });
    }

    /// Port of Java's `Scarlet.rawCommand`. Commands whose backing subsystem
    /// is deliberately out of scope are recognized and say so explicitly.
    fn run_cli_command(&mut self, ctx: &egui::Context, command: String) {
        self.state.append_cli_output(format!("> {command}"));
        let (raw_op, rest) = command
            .split_once(char::is_whitespace)
            .map_or((command.as_str(), ""), |(op, rest)| (op, rest.trim()));
        let op = canonicalize_cli_command(raw_op);
        match op.as_str() {
            "check" => {
                let report = self.readiness_report();
                self.state.append_cli_output(report.to_text());
            }
            "help" | "info" => self.state.append_cli_output(
                "Celeste CLI commands:\n  help/info                 show this list\n  check                    check what is working and what is not\n  logout                   log out of VRChat\n  exit/halt/quit/stop       stop Celeste\n  reboot/restart            restart Celeste\n  explore                  open the data folder\n  tts <text>               speak text\n  link <usr_id> <snowflake> link VRChat and Discord users\n  importgroups <file|URL>   import watched groups CSV\n  importgroupsjson <file|URL> import watched groups JSON\n  clear                    clear this output",
            ),
            "clear" => self.state.clear_cli_log(),
            "explore" => {
                match open::that(&self.data_dir) {
                    Ok(()) => self.state.append_cli_output(format!("Opening data folder: {}", self.data_dir.display())),
                    Err(error) => self.state.append_cli_output(format!("[error] Could not open data folder: {error}")),
                }
            }
            "tts" => {
                if rest.is_empty() { return; }
                self.tts_route.submit_routed("cli", rest);
                let route = if self.settings.as_ref().is_some_and(|settings| settings.tts_use_default_audio_device.get()) {
                    "local audio"
                } else {
                    "Discord voice"
                };
                self.state.append_cli_output(format!("Submitting TTS to {route}: `{rest}`"));
            }
            "reboot" | "restart" => {
                self.state.append_cli_output(if self.process_controller.restart() { "Restarting Celeste..." } else { "Restart is already queued" });
            }
            "exit" | "halt" | "quit" | "stop" => {
                self.state.append_cli_output("Stopping Celeste...");
                self.exit_confirmed = true;
                self.shutdown();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            "logout" => {
                celeste_vrchat::client::set_signed_out(true);
                if let Some(settings) = &self.settings {
                    celeste_vrchat::client::clear_session(settings);
                }
                // Waited for, briefly: Celeste closes next, and a request
                // left running would be dropped before it was sent.
                let slot = self.vrchat_slot.clone();
                let result = self.runtime_handle.block_on(async move {
                    let client = slot.write().await.take();
                    match client {
                        Some(client) => tokio::time::timeout(std::time::Duration::from_secs(5), client.logout())
                            .await
                            .map_or_else(|_| Err("VRChat did not answer in time".to_string()), |result| result.map_err(|error| error.to_string())),
                        None => Ok(()),
                    }
                });
                match result {
                    Ok(()) => tracing::info!("Signed out of VRChat; the saved session was cleared"),
                    Err(error) => tracing::warn!("The saved VRChat session was cleared, but VRChat could not be told: {error}"),
                }
                // Java deliberately falls through from `logout` into
                // `exit`, ensuring the next launch starts a fresh session.
                self.exit_confirmed = true;
                self.shutdown();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            "link" => {
                let mut args = rest.split_whitespace();
                let (Some(user_id), Some(snowflake), None) = (args.next(), args.next(), args.next()) else {
                    self.state.append_cli_output("Usage: link <usr_id> <discord snowflake>");
                    return;
                };
                let user_id = user_id.to_string();
                let Some(snowflake) = celeste_discord::data::snowflake(snowflake).map(|id| id.to_string()) else {
                    self.state.append_cli_output(format!("[warn] Not a Discord user id: {snowflake}. It is a number of about 18 digits."));
                    return;
                };
                let slot = self.vrchat_slot.clone();
                let data = self.celeste_data.clone();
                let state = self.state.clone();
                self.runtime_handle.spawn(async move {
                    let Some(client) = slot.read().await.clone() else { state.append_cli_output("[warn] Celeste is not signed in to VRChat."); return; };
                    match client.get_user(&user_id).await {
                        Ok(user) => {
                            data.link_id_to_snowflake(&user_id, &snowflake);
                            state.append_cli_output(format!("Linking VRChat user {} ({user_id}) to Discord user <@{snowflake}>", user.display_name.unwrap_or_else(|| user_id.clone())));
                        }
                        Err(_) => state.append_cli_output(format!("[warn] Unknown VRChat user: {user_id}")),
                    }
                });
            }
            "importgroups" => self.cli_import_groups(rest, "csv"),
            "importgroupsjson" => self.cli_import_groups(rest, "json"),
            "repair-secure-store" | "vrchatapi-test" | "popup" | "popups" | "popup-test" => self.state.append_cli_output(format!("The `{op}` diagnostic command is not available in this build.")),
            other => self.state.append_cli_output(format!("Unknown command: {other} (type 'help')")),
        }
    }

    fn cli_import_groups(&mut self, source: &str, extension: &str) {
        if source.is_empty() {
            self.state.append_cli_output(format!(
                "Usage: importgroups{} <file|URL>",
                if extension == "json" { "json" } else { "" }
            ));
            return;
        }
        if source.starts_with("http://") || source.starts_with("https://") {
            self.state.append_cli_output(format!(
                "Importing watched groups {extension} from URL: {source}"
            ));
            let url = source.to_string();
            let (tx, rx) = std::sync::mpsc::channel();
            self.runtime_handle.spawn(async move {
                let _ = tx.send(
                    celeste_discord::url_guard::download_public_text(&url, 8 * 1024 * 1024).await,
                );
            });
            self.import_groups_rx = Some((extension.to_string(), rx));
        } else {
            match std::fs::read(source) {
                Ok(contents) => self.apply_group_import(extension, &contents, source),
                Err(error) => self.state.append_cli_output(format!(
                    "[error] Exception importing watched groups from file {source}: {error}"
                )),
            }
        }
    }
}

impl eframe::App for CelesteApp {
    /// Everything that has to keep happening while the window is hidden.
    ///
    /// eframe calls this before every `ui`, and on its own while the window
    /// is minimised, when it does not run `ui` at all. A restart asked for
    /// from Discord, a two-factor prompt or a new release must not wait for
    /// someone to restore the window, so they are handled here rather than
    /// while drawing. Nothing in here may draw.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.intercept_close_request(ctx);
        self.ensure_background_name_resolution(ctx);
        self.poll_name_resolution(ctx);
        // `send_viewport_cmd` requests a repaint of the viewport before it
        // even looks at the command, so sending the title unconditionally
        // here asked for a new frame on every frame. Celeste never reached
        // the idle heartbeat below and rendered flat out - around 150
        // frames a second doing nothing, which is what filled the log and
        // kept the GPU busy on a tool that is meant to sit open for weeks.
        let title = self.window_title();
        if self.window_title_sent.as_deref() != Some(title.as_str()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title_sent = Some(title);
        }

        // Restarts requested by setup, Settings, CLI, or Discord close the
        // renderer first. The binary is relaunched by main only after
        // `run_native` has returned, preventing EGL/WGL shutdown races.
        if self.process_controller.restart_queued() {
            if !self.exit_confirmed {
                self.exit_confirmed = true;
                self.shutdown();
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        // A background login that stopped at the two-factor step opens the
        // code prompt, even though setup itself finished long ago.
        if self.wizard.is_none() {
            if let Ok((client, methods)) = self.two_factor_rx.try_recv() {
                if let Some(settings) = self.settings.clone() {
                    self.wizard = crate::setup::SetupWizard::for_two_factor_only(
                        &settings,
                        self.runtime_handle.clone(),
                        client,
                        &methods,
                    );
                    // Nothing else signals this: the sign-in simply never
                    // finishes while the prompt sits unseen behind other
                    // windows.
                    self.request_attention(
                        ctx,
                        "Celeste needs your two-factor code to finish signing in.",
                    );
                    if self.wizard.is_none() {
                        tracing::warn!(
                            "VRChat asked for an unsupported two-factor method: {methods:?}"
                        );
                    }
                }
            }
        }

        if let Some(rx) = &self.update_check_rx {
            match rx.try_recv() {
                Ok(release) => {
                    self.update_available = Some(release);
                    self.update_check_rx = None;
                }
                // The task ended without finding anything newer.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.update_check_rx = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }

        // The heartbeat: another pass soon, so live updates from background
        // tasks (mutating `UiState` from other threads) show up promptly
        // instead of waiting for the next input event. While the window is
        // hidden this wakes only `logic`, which draws nothing.
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }

    fn ui(&mut self, root: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        self.frame_stats.record(ctx, frame.info().cpu_usage);
        self.clear_attention(ctx);
        self.sync_ui_scale(ctx);
        self.ensure_font_fallbacks(ctx);
        self.install_visual_style(ctx);
        self.rescue_window(ctx, frame);
        self.persist_window_bounds(ctx);

        // `logic` has already started the shutdown for a queued restart;
        // nothing should be drawn on the frame the window is closing on.
        if self.process_controller.restart_queued() {
            return;
        }

        // A migration result is a blocking handoff: show it before either
        // the remaining first-run wizard or the normal application. That
        // guarantees the user sees the credential reminder and verifies the
        // result instead of having it buried behind another setup page.
        if self.legacy_import_result.is_some() {
            self.legacy_import_result_page(root);
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            return;
        }

        if self.setup_settings_review {
            let mut back = false;
            egui::Panel::top("setup_settings_header")
                .frame(
                    egui::Frame::NONE
                        .fill(crate::theme::PANEL)
                        .inner_margin(egui::Margin::symmetric(14, 10)),
                )
                .show(root, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Back to setup").clicked() {
                            back = true;
                        }
                        ui.separator();
                        ui.heading("Review settings");
                    });
                    ui.label(
                        egui::RichText::new(
                            "Changes save immediately. Celeste will not start its integrations until you return and choose Start Celeste.",
                        )
                        .small()
                        .weak(),
                    );
                });
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(crate::theme::INK))
                .show(root, |ui| self.settings_tab(ui));
            if back {
                self.flush_pending_setting_edits();
                self.setup_settings_review = false;
                if let Some(wizard) = self.wizard.as_mut() {
                    wizard.resize_for_current_stage_next_frame();
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            return;
        }

        // The setup wizard, while running, replaces the entire window
        // (toolbar/tabs/table included) the same way a blocking Swing
        // dialog sequence would have — nothing else is shown until it's
        // done. `.map()` here (rather than an `if let` held across the
        // match) keeps the borrow of `self.wizard` scoped to just this
        // call, so the match arms below are free to touch other `self`
        // fields (staff_mode, runtime_handle, wizard itself).

        let (outcome, wizard_vrchat_client) = match &mut self.wizard {
            Some(wizard) => {
                let outcome = wizard.render(root);
                let vrchat_client =
                    if matches!(outcome, crate::setup::SetupOutcome::JustFinished { .. }) {
                        wizard.vrchat_client()
                    } else {
                        None
                    };
                (Some(outcome), vrchat_client)
            }
            None => (None, None),
        };
        // A code-only prompt finishing means a login happened and nothing
        // else: publish the client, but don't re-run setup's finishing work
        // (which would connect a second Discord client).
        let two_factor_only = self
            .wizard
            .as_ref()
            .map(crate::setup::SetupWizard::is_two_factor_only)
            .unwrap_or(false);
        let outcome = if two_factor_only {
            match outcome {
                Some(crate::setup::SetupOutcome::JustFinished { .. }) => {
                    if let Some(client) = wizard_vrchat_client.clone() {
                        celeste_vrchat::client::set_signed_out(false);
                        let slot = self.vrchat_slot.clone();
                        self.runtime_handle.spawn(async move {
                            *slot.write().await = Some(client);
                        });
                    }
                    self.wizard = None;
                    // Treated as "nothing more to do" below, so the normal
                    // window renders on this same frame.
                    Some(crate::setup::SetupOutcome::AlreadyDone)
                }
                other => other,
            }
        } else {
            outcome
        };

        match outcome {
            Some(crate::setup::SetupOutcome::JustFinished {
                discord_token,
                start_tutorial,
            }) => {
                let resuming_tutorial = self.resume_tutorial_step.is_some();
                self.staff_mode = discord_token
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty();

                match wizard_vrchat_client {
                    // The wizard already logged in this session -- reuse
                    // that client rather than logging in again from
                    // scratch (which could needlessly re-trigger 2FA).
                    Some(client) => {
                        celeste_vrchat::client::set_signed_out(false);
                        let slot = self.vrchat_slot.clone();
                        self.runtime_handle.spawn(async move {
                            *slot.write().await = Some(client);
                        });
                    }
                    // VRChat was skipped in the wizard (or setup was
                    // already done and there was no wizard step to reuse
                    // from) -- fall back to an unattended login attempt.
                    None if !resuming_tutorial => {
                        if let Some(settings) = self.settings.clone() {
                            spawn_unattended_vrchat_login(
                                &self.runtime_handle,
                                self.vrchat_slot.clone(),
                                settings,
                                self.two_factor_tx.clone(),
                            );
                        }
                    }
                    None => {}
                }

                // `if cond && let Some(x) = ...` is a let chain, which needs
                // edition 2024; this workspace is on 2021. `Option::filter`
                // expresses the same guard without re-indenting the block.
                let tutorial_allows_discord =
                    !resuming_tutorial || !self.tutorial_setup_had_discord;
                if let Some(settings) = self.settings.clone().filter(|_| tutorial_allows_discord) {
                    self.runtime_handle
                        .spawn(celeste_discord::client::connect_and_serve(
                            discord_token,
                            celeste_discord::data::SharedState {
                                vrchat_client: self.vrchat_slot.clone(),
                                avatar_search: self.avatar_search.clone(),
                                http: self.discord_http.clone(),
                                discord_config: self.discord_config.clone(),
                                health_reporter: self.health_reporter.clone(),
                                voice_manager: self.voice_manager.clone(),
                                process_controller: self.process_controller.clone(),
                                celeste_data: self.celeste_data.clone(),
                                settings,
                                staff_list: self.staff_list.clone(),
                                secret_staff_list: self.secret_staff_list.clone(),
                                moderation_tags: self.moderation_tags.clone(),
                                watched_groups: self.watched_groups.clone(),
                                auto_ban_groups: self.auto_ban_groups.clone(),
                                watched_users: self.watched_users.clone(),
                                watched_avatars: self.watched_avatars.clone(),
                            },
                        ));
                }
                self.wizard = None;
                if let Some(step) = self.resume_tutorial_step.take() {
                    self.start_tutorial(ctx, step);
                    self.tutorial_setup_had_discord = false;
                } else if start_tutorial {
                    self.start_tutorial(ctx, 0);
                }
                // Fall through to render the normal UI below on this same frame.
            }
            Some(crate::setup::SetupOutcome::ReviewSettings) => {
                self.setup_settings_review = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize([960.0, 700.0].into()));
                ctx.request_repaint();
                return;
            }
            Some(crate::setup::SetupOutcome::TestTts) => {
                self.tts_route
                    .submit_routed("setup-test", "Celeste text to speech is working.");
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
                return;
            }
            Some(crate::setup::SetupOutcome::AlreadyDone) => {
                self.wizard = None;
            }
            Some(crate::setup::SetupOutcome::RestartForImport) => {
                if self.process_controller.restart() {
                    self.state.append_cli_output(
                        "Scarlet import queued. Restarting Celeste before setup continues...",
                    );
                }
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
                return;
            }
            Some(crate::setup::SetupOutcome::InProgress) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
                return;
            }
            None => {}
        }

        if let Some(step) = self
            .tutorial_step
            .and_then(|index| TUTORIAL_STEPS.get(index))
            .copied()
        {
            self.tab = step.tab;
            if let Some(category) = step.settings_category {
                if self.settings_category != category || !self.settings_search.is_empty() {
                    self.flush_pending_setting_edits();
                    self.settings_category = category;
                    self.settings_search.clear();
                }
            }
        }
        if let Some((scene, mode)) = self
            .tutorial_step
            .and_then(|index| Self::tutorial_roster_mode(index).map(|mode| (index, mode)))
        {
            if let Some(demo) = self.tutorial_demo.as_mut() {
                demo.tick_ambient_activity(mode, scene);
            }
            if !self.tutorial_narration {
                if let Some(demo) = self.tutorial_demo.as_mut() {
                    let _ = demo.tick_roster(mode, scene);
                }
            } else {
                match self.tutorial_scenario_phase {
                    Some((step, TutorialScenarioPhase::WaitingForIntroduction))
                        if step == scene && self.tts.is_idle() =>
                    {
                        self.tutorial_scenario_phase =
                            Some((scene, TutorialScenarioPhase::PlayingExample));
                    }
                    Some((step, TutorialScenarioPhase::PlayingExample))
                        if step == scene && self.tts.is_idle() =>
                    {
                        let (cue, complete) = self
                            .tutorial_demo
                            .as_mut()
                            .map(|demo| {
                                let cue = demo.tick_roster(mode, scene);
                                let complete = demo.roster_complete(mode);
                                (cue, complete)
                            })
                            .unwrap_or((None, true));
                        if let Some(cue) = cue {
                            let result = match cue {
                                TutorialRosterCue::Speech(text) => self
                                    .tts
                                    .submit_accessibility(text, self.tutorial_voice.clone()),
                                TutorialRosterCue::NuisanceAlert(text) => {
                                    self.tts.submit_accessibility_nuisance_alert(
                                        text,
                                        self.tutorial_voice.clone(),
                                    )
                                }
                                TutorialRosterCue::MixedCharacterAlert(text) => {
                                    self.tts.submit_accessibility_mixed_character_alert(
                                        text,
                                        self.tutorial_voice.clone(),
                                    )
                                }
                            };
                            if let Err(error) = result {
                                self.tutorial_tts_notice = Some(error);
                            }
                        }
                        if complete {
                            if let Some(step) = TUTORIAL_STEPS.get(scene).copied() {
                                self.tutorial_scenario_phase =
                                    Some((scene, TutorialScenarioPhase::WaitingForWrapUp));
                                self.tutorial_tts_notice = self
                                    .tts
                                    .submit_accessibility(
                                        Self::tutorial_scenario_wrap_up(step, mode),
                                        self.tutorial_voice.clone(),
                                    )
                                    .err();
                            }
                        }
                    }
                    Some((step, TutorialScenarioPhase::WaitingForWrapUp))
                        if step == scene && self.tts.is_idle() =>
                    {
                        self.tutorial_scenario_phase =
                            Some((scene, TutorialScenarioPhase::Complete));
                    }
                    _ => {}
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        self.tutorial_layout = TutorialLayout::default();

        egui::Panel::top("toolbar")
            .frame(
                egui::Frame::NONE
                    .fill(crate::theme::PANEL)
                    .inner_margin(egui::Margin::symmetric(14, 10)),
            )
            .show(root, |ui| {
                self.toolbar(ui);
            });

        let status_state = self.tutorial_state();
        // Computed out here: the panel's closure cannot borrow `self`.
        let audit_stall = self.audit_polling_stalled_for();
        let update_available = self.update_available.clone();
        let status_bar = egui::Panel::bottom("status_bar")
            .frame(
                egui::Frame::NONE
                    .fill(crate::theme::PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 6)),
            )
            .show(root, |ui| {
                let (present, left, total) = status_state.status_counts();
                // Java's `updateStatusBar`, through the same message catalogue
                // so the wording (and its translations) stay in one place.
                let text = if total == 0 {
                    "No instance loaded".to_string()
                } else {
                    format!(" ● {present} present   ○ {left} left   • {total} total this session")
                };
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(text).small());
                    // Which instance those players are in. Java never showed
                    // this; without it there is no way to tell "no instance
                    // open" from "instance open, nobody joined yet".
                    match status_state.instance() {
                        Some(instance) => {
                            ui.separator();
                            let label = instance
                                .world_name
                                .clone()
                                .unwrap_or_else(|| instance.location.clone());
                            let label = if instance.is_group_instance {
                                format!("{label}  (group)")
                            } else {
                                label
                            };
                            // Leaves room for the warnings on the right.
                            ui.scope(|ui| {
                                ui.set_max_width((ui.available_width() - 190.0).max(60.0));
                                ui.add(egui::Label::new(egui::RichText::new(&label).small().strong()).truncate().show_tooltip_when_elided(false))
                                    .on_hover_text(format!("{label}\n{}", instance.location));
                            });
                        }
                        None => {
                            ui.separator();
                            ui.label(
                                egui::RichText::new("No instance loaded")
                                .small()
                                .weak(),
                            );
                        }
                    }
                    // A dropped TTS announcement is otherwise silent in every
                    // sense: nothing plays and nothing is shown.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Celeste going quiet looks exactly like a quiet
                        // night, so the one thing that distinguishes them
                        // belongs on screen rather than in a log file.
                        if let Some(stuck) = audit_stall {
                            ui.colored_label(crate::theme::WARN, "Moderation posts stalled")
                                .on_hover_text(format!(
                                    "Celeste has not completed a group audit poll for {}, so moderation events are not reaching Discord.\n\nCommon causes: the VRChat session expired, the bot lost the group-audit-view permission, or VRChat changed its API.\n\nNothing is lost — the audit cursor has not advanced, so Celeste catches up from where it stopped once this clears.",
                                    format_stall(stuck)
                                ));
                        }
                        if let Some(release) = &update_available {
                            // Informational, not a warning: nothing is
                            // wrong, there is simply a newer build.
                            let response = ui
                                .add(
                                    egui::Label::new(
                                        egui::RichText::new(format!("Update {} available", release.tag))
                                            .color(crate::theme::INFO),
                                    )
                                    .sense(egui::Sense::click()),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(
                                    "A newer Celeste has been released. Click to open its release page.\n\nCeleste does not download or install anything by itself.",
                                );
                            if response.clicked() {
                                ui.ctx().open_url(egui::OpenUrl::same_tab(release.url.clone()));
                            }
                        }
                        if let Some(problem) = status_state.tts_status() {
                            ui.colored_label(crate::theme::WARN, "Voice warning")
                                .on_hover_text(&problem);
                        }
                    });
                });
            });
        self.tutorial_layout.status_bar = Some(status_bar.response.rect);

        self.watched_groups_window(ctx);
        self.crash_report_window(ctx);
        self.exit_confirm_window(ctx);
        self.create_instance_window(ctx);
        self.import_groups_windows(ctx);
        self.avatar_stats_window(ctx);
        self.group_action_confirm_window(ctx);
        self.failure_window(ctx);
        self.legacy_archive_window(ctx);
        self.cache_cleanup_windows(ctx);
        self.settings_action_windows(ctx);
        self.reset_confirm_window(ctx);
        self.move_confirm_window(ctx);
        self.utility_windows(ctx);

        // Ctrl+F is where a moderator's hands already go to find someone.
        // Consumed rather than merely read so it cannot also reach a field
        // that happens to hold focus, and ignored while the guided tour is
        // running, because the tour chooses the tab itself.
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::F))
            && self.tutorial_step.is_none()
        {
            self.tab = Tab::Instance;
            ctx.memory_mut(|memory| memory.request_focus(player_search_id()));
        }

        let main_content = egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(crate::theme::INK)
                    .inner_margin(egui::Margin::same(crate::theme::PANEL_PAD)),
            )
            .show(root, |ui| match self.tab {
                Tab::Instance => self.instance_tab(ui),
                Tab::Clients => self.managed_clients_tab(ui),
                Tab::Settings => self.settings_tab(ui),
                Tab::Cli => self.cli_tab(ui),
            });
        self.tutorial_layout.main_content = Some(main_content.response.rect);

        // Render this last so the explanation remains above the area it is
        // describing. Changing steps selects the corresponding tab for the
        // next frame without performing any action in that tab.
        self.tutorial_window(ctx);
    }
}

/// Port of `showMainWindow`/the graphical half of `IScarletUI.create`.
/// Blocks the calling thread for the lifetime of the window — call it from
/// wherever the app decides to run graphically (e.g. the last step of
/// `main`, with Discord/VRChat running on background tasks that share
/// `state`), not concurrently with other blocking work on the same thread.
/// `runtime_handle` is used both by the setup wizard (to run the VRChat
/// login/TOTP calls without blocking the UI thread) and, once setup
/// resolves a Discord token, to spawn the Discord client itself.
fn format_account_age((years, months, days): (i32, i32, i32)) -> String {
    let mut parts = Vec::new();
    if years != 0 {
        parts.push(format!("{years}y"));
    }
    if months != 0 {
        parts.push(format!("{months}m"));
    }
    if days != 0 {
        parts.push(format!("{days}d"));
    }
    if parts.is_empty() {
        "0D".to_string()
    } else {
        parts.join(" ")
    }
}

/// How the accounts of a raid stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RaidCounts {
    here: usize,
    kicked: usize,
    left: usize,
}

impl RaidCounts {
    /// `None` when nobody listed was part of one.
    fn of(players: &[celeste_core::ui::ConnectedPlayer]) -> Option<Self> {
        let mut counts = RaidCounts { here: 0, kicked: 0, left: 0 };
        for player in players.iter().filter(|player| player.raider) {
            *match (player.left, player.kicked) {
                (None, _) => &mut counts.here,
                (Some(_), true) => &mut counts.kicked,
                (Some(_), false) => &mut counts.left,
            } += 1;
        }
        (counts != RaidCounts { here: 0, kicked: 0, left: 0 }).then_some(counts)
    }
}

/// Lists only a raid's accounts, those still here first. By name, so a row
/// keeps its place while they leave and come back, and can be looked up in
/// VRChat's own list.
fn only_raiders(players: &mut Vec<celeste_core::ui::ConnectedPlayer>) {
    players.retain(|player| player.raider);
    players.sort_by_cached_key(|player| (player.left.is_some(), player.name.to_lowercase()));
}

fn sort_players(players: &mut [celeste_core::ui::ConnectedPlayer], sort: Option<TableSort>) {
    let Some(sort) = sort else {
        return;
    };
    fn text(left: Option<&str>, right: Option<&str>) -> std::cmp::Ordering {
        left.map(str::to_lowercase)
            .cmp(&right.map(str::to_lowercase))
    }
    players.sort_by(|left, right| {
        let ordering = match sort.column {
            ColumnId::Name => text(Some(&left.name), Some(&right.name)),
            ColumnId::Id => text(Some(&left.id), Some(&right.id)),
            ColumnId::Pronouns => text(left.pronouns.as_deref(), right.pronouns.as_deref()),
            ColumnId::Avatar => text(left.avatar_name.as_deref(), right.avatar_name.as_deref()),
            ColumnId::Performance => text(
                left.avatar_info
                    .as_ref()
                    .and_then(|info| info.performance_rating.as_deref()),
                right
                    .avatar_info
                    .as_ref()
                    .and_then(|info| info.performance_rating.as_deref()),
            ),
            ColumnId::AccAge => left.account_age.cmp(&right.account_age),
            ColumnId::Joined => left.joined.cmp(&right.joined),
            ColumnId::Left => left.left.cmp(&right.left),
            ColumnId::Advisory => text(left.advisory.as_deref(), right.advisory.as_deref()),
            // Sorting by count puts the accounts worth looking at
            // together, which is the point of the column.
            ColumnId::WatchedGroups => left
                .watched_memberships
                .len()
                .cmp(&right.watched_memberships.len()),
            ColumnId::Age18 => text(
                left.age_verification_status.as_deref(),
                right.age_verification_status.as_deref(),
            ),
            ColumnId::Rank => left.trust_rank.cmp(&right.trust_rank),
            // Java marks Action-valued columns non-sortable.
            ColumnId::AvatarStats
            | ColumnId::Profile
            | ColumnId::CopyId
            | ColumnId::Ban
            | ColumnId::Unban
            | ColumnId::Invite => std::cmp::Ordering::Equal,
        };
        if sort.ascending {
            ordering
        } else {
            ordering.reverse()
        }
    });
}

/// The named values a list setting can hold, when they come from a known
/// catalogue rather than being free text. `(label, stored value)`.
///
/// Returning `None` means "this really is a free list" and the setting gets
/// a multi-line editor instead.
fn known_choices_for(id: &str) -> Option<Vec<(String, String)>> {
    match id {
        "custom_avatar_search_providers" => Some(
            celeste_discord::avatar_search::BUILTIN_PROVIDERS
                .iter()
                .map(|url| {
                    let label = celeste_discord::avatar_search::provider_name(url)
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            celeste_discord::avatar_search::provider_host(url).to_string()
                        });
                    (label, (*url).to_string())
                })
                .collect(),
        ),
        _ => None,
    }
}

fn string_choice_label<'a>(id: &str, value: &'a str) -> &'a str {
    if id != "graphics_renderer" {
        return value;
    }
    match value {
        "auto" => "Automatic (recommended)",
        "directx12" => "DirectX 12 (wgpu)",
        "vulkan" => "Vulkan (wgpu)",
        "opengl" => "OpenGL (Glow)",
        "software" => "Software rendering (no GPU needed)",
        _ => value,
    }
}

/// A query can use either punctuation in an engine id (`espeak-ng`) or
/// ordinary words (`eSpeak NG English`). Every word has to match, which is
/// narrow enough for large catalogues without making people type the exact
/// stored `engine/voice` spelling.
fn voice_matches_query(voice: &str, query: &str) -> bool {
    let voice = voice.to_lowercase();
    query
        .split(|character: char| !character.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .all(|part| voice.contains(&part))
}

fn normalized_voice_visibility_rules(value: &str) -> Vec<String> {
    let mut rules: Vec<String> = value
        .lines()
        .map(str::trim)
        .filter(|rule| !rule.is_empty())
        .map(str::to_string)
        .collect();
    normalize_voice_visibility_rules(&mut rules);
    rules
}

fn normalize_voice_visibility_rules(rules: &mut Vec<String>) {
    for rule in rules.iter_mut() {
        *rule = rule.trim().to_string();
    }
    rules.retain(|rule| !rule.is_empty());
    rules.sort_unstable();
    rules.dedup();
}

fn has_voice_visibility_rule(rules: &[String], wanted: &str) -> bool {
    rules.iter().any(|rule| rule.trim() == wanted)
}

/// The voices a voice picker offers, and the hide rules that keep some of
/// them out of its list.
#[derive(Clone, Copy)]
struct VoiceChoices<'a> {
    voices: &'a [String],
    hidden: &'a [String],
}

/// Groups voices in discovery order so the engine-level switches appear in
/// the same useful order as the main picker (compact engines before eSpeak).
fn grouped_tts_voices(voices: &[String]) -> Vec<(String, Vec<String>)> {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for voice in voices {
        let engine = voice
            .split_once('/')
            .map(|(engine, _)| engine)
            .filter(|engine| !engine.is_empty())
            .unwrap_or("other");
        if let Some((_, entries)) = groups.iter_mut().find(|(known, _)| known == engine) {
            entries.push(voice.clone());
        } else {
            groups.push((engine.to_string(), vec![voice.clone()]));
        }
    }
    groups
}

fn tts_engine_label(engine: &str) -> &str {
    match engine {
        "espeak-ng" => "eSpeak NG",
        "espeak" => "eSpeak",
        "pico2wave" => "Pico",
        "rhvoice" => "RHVoice",
        "flite" => "Flite",
        "festival" => "Festival",
        "say" => "macOS Speech",
        "sapi" => "Windows Speech",
        "other" => "Other",
        _ => engine,
    }
}

const BUNDLED_WINDOW_ICON: &[u8] = include_bytes!("../../../assets/icons/celeste-256.png");

fn base_system_font_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    let candidates = [
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansSymbols2-Regular.ttf",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect::<Vec<_>>();

    #[cfg(target_os = "windows")]
    let candidates = {
        let fonts = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("Fonts");
        ["segoeui.ttf", "seguisym.ttf", "arial.ttf"]
            .into_iter()
            .map(|name| fonts.join(name))
            .collect::<Vec<_>>()
    };

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let candidates = Vec::<PathBuf>::new();

    let mut found = Vec::new();
    for path in candidates {
        if path.is_file() && !found.contains(&path) {
            found.push(path);
        }
    }
    found
}

fn system_font_paths_for(characters: &std::collections::BTreeSet<char>) -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let mut found = Vec::new();
        // One question for each block of the alphabet that is missing, since
        // a font has all of a block or none of it. Asking about the first
        // sixteen characters instead left everything after those as boxes.
        let mut asked = std::collections::BTreeSet::new();
        for character in characters {
            let block = match *character as u32 {
                0x3400..=0x9FFF => 0x34,
                0xAC00..=0xD7AF => 0xAC,
                0x20000..=0x3FFFF => 0x200,
                other => other >> 8,
            };
            if asked.len() == 40 || !asked.insert(block) {
                continue;
            }
            let pattern = format!("sans-serif:charset={:x}", *character as u32);
            let Ok(output) = std::process::Command::new("fc-match")
                .args(["-f", "%{file}", &pattern])
                .output()
            else {
                break;
            };
            if !output.status.success() {
                continue;
            }
            let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            // ab_glyph supports TrueType/OpenType faces (including a face
            // selected from TTC), but not bitmap-only colour emoji fonts.
            if path.is_file()
                && ["ttf", "otf", "ttc"].contains(&extension.to_ascii_lowercase().as_str())
                && !path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .is_some_and(|name| name.contains("ColorEmoji"))
                && !found.contains(&path)
            {
                found.push(path);
            }
        }
        found
    }

    #[cfg(target_os = "windows")]
    {
        let fonts = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("Fonts");
        // One face per script that is actually missing: the first of each
        // group of alternatives that this copy of Windows has.
        let mut found = Vec::new();
        for alternatives in windows_cjk_fonts_for(characters) {
            let installed = alternatives
                .iter()
                .map(|name| fonts.join(name))
                .find(|path| path.is_file());
            if let Some(path) = installed {
                if !found.contains(&path) {
                    found.push(path);
                }
            }
        }
        found
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = characters;
        Vec::new()
    }
}

/// Which of Windows' East Asian faces the missing characters call for, as
/// groups of alternatives in order of preference.
///
/// Windows has no cheap way to ask which font covers a glyph, so this used
/// to answer every missing character -- one Korean name, say -- by loading
/// all five faces, tens of megabytes that then stayed loaded for the rest
/// of the run. Each is held whole in memory, and beside them everything
/// else Celeste itself allocates is small. The script of a character says
/// which face is needed, so only that one is loaded.
#[cfg(any(target_os = "windows", test))]
fn windows_cjk_fonts_for(
    characters: &std::collections::BTreeSet<char>,
) -> Vec<&'static [&'static str]> {
    const JAPANESE: &[&str] = &["YuGothR.ttc", "meiryo.ttc"];
    const KOREAN: &[&str] = &["malgun.ttf"];
    const TRADITIONAL: &[&str] = &["msjh.ttc", "msyh.ttc"];
    const HAN: &[&str] = &["msyh.ttc", "msjh.ttc", "YuGothR.ttc", "meiryo.ttc"];
    // Anything else the base fonts lack: a symbol, a full-width form. One
    // broad face, where every such character used to bring in all five.
    const GENERAL: &[&str] = &["YuGothR.ttc", "msyh.ttc", "meiryo.ttc", "malgun.ttf"];

    let (mut kana, mut hangul, mut bopomofo, mut han, mut other) = (false, false, false, false, false);
    for character in characters {
        match u32::from(*character) {
            0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => kana = true,
            0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7FF => hangul = true,
            0x3100..=0x312F | 0x31A0..=0x31BF => bopomofo = true,
            0x2E80..=0x2FDF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F => han = true,
            _ => other = true,
        }
    }
    let mut wanted = Vec::new();
    if kana {
        wanted.push(JAPANESE);
    }
    if hangul {
        wanted.push(KOREAN);
    }
    if bopomofo {
        wanted.push(TRADITIONAL);
    }
    // A Japanese face carries the Han characters too, so kanji beside kana
    // need nothing more. Han on its own cannot be told apart by language;
    // the Simplified Chinese face has the widest coverage.
    if han && !kana {
        wanted.push(HAN);
    }
    if other && wanted.is_empty() {
        wanted.push(GENERAL);
    }
    wanted
}

fn apply_font_fallbacks(ctx: &egui::Context, paths: &[PathBuf]) {
    let mut definitions = egui::FontDefinitions::default();
    for (index, path) in paths.iter().enumerate() {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let name = format!("celeste-system-fallback-{index}");
        definitions
            .font_data
            .insert(name.clone(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            if let Some(fonts) = definitions.families.get_mut(&family) {
                fonts.push(name.clone());
            }
        }
    }
    ctx.set_fonts(definitions);
}

fn decode_window_icon(bytes: &[u8]) -> Result<egui::IconData, image::ImageError> {
    let image = image::load_from_memory(bytes)?.to_rgba8();
    let (width, height) = image.dimensions();
    Ok(egui::IconData {
        rgba: image.into_raw(),
        width,
        height,
    })
}

/// The window and taskbar icon. A user-supplied `icon.png` in the data folder
/// or beside the executable remains the first choice; Celeste's own artwork
/// is embedded as the dependable fallback so a standalone binary never falls
/// back to the platform's generic application icon.
fn load_window_icon(data_dir: &std::path::Path) -> Option<egui::IconData> {
    let beside_binary = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("icon.png")));
    let candidates = [Some(data_dir.join("icon.png")), beside_binary];
    for path in candidates.into_iter().flatten() {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        match decode_window_icon(&bytes) {
            Ok(icon) => {
                tracing::info!("Using window icon {}", path.display());
                return Some(icon);
            }
            Err(error) => {
                tracing::warn!(
                    "Ignoring unreadable window icon {}: {error}",
                    path.display()
                );
            }
        }
    }

    match decode_window_icon(BUNDLED_WINDOW_ICON) {
        Ok(icon) => {
            tracing::info!("Using bundled Celeste window icon");
            Some(icon)
        }
        Err(error) => {
            tracing::error!("Bundled Celeste window icon is unreadable: {error}");
            None
        }
    }
}

/// How long a motionless audit cursor is tolerated before it counts as a
/// stall: three polling intervals, and never less than three minutes, so a
/// short interval cannot make the indicator jumpy.
fn audit_stall_threshold(interval_seconds: u64) -> std::time::Duration {
    std::time::Duration::from_secs((interval_seconds.saturating_mul(3)).max(180))
}

/// A stall duration in the roundest words that are still true.
fn format_stall(stuck: std::time::Duration) -> String {
    let seconds = stuck.as_secs();
    if seconds < 120 {
        format!("{seconds} seconds")
    } else if seconds < 7_200 {
        format!("{} minutes", seconds / 60)
    } else {
        format!("{} hours", seconds / 3_600)
    }
}

/// A stable id for the settings search field.
///
/// Without one, egui derives the id from where the widget lands in the
/// layout, and anything that changes the layout around it — here, a
/// conditional button appearing as soon as the query is non-empty — silently
/// becomes a *different widget* as far as focus is concerned.
fn settings_search_id() -> egui::Id {
    egui::Id::unique("settings-search")
}

/// A stable id for the roster search field, and the target Ctrl+F focuses.
fn player_search_id() -> egui::Id {
    egui::Id::unique("player-search")
}

/// Narrows `players` to the rows matching the roster search box, and
/// reports whether a search was in force at all.
///
/// Separated from the table so the filtering can be tested without a
/// window, and kept as a filter over a fresh snapshot each frame rather
/// than state on the roster itself: the live join and leave events go on
/// landing in `UiState` untouched, and are matched against the query as
/// they arrive, so a search over a moving instance cannot fall behind it.
fn filter_roster(players: &mut Vec<celeste_core::ui::ConnectedPlayer>, query: &str) -> bool {
    match celeste_core::player_search::PlayerQuery::new(query) {
        Some(query) => {
            players.retain(|player| query.matches(player));
            true
        }
        None => false,
    }
}

/// Whether a text setting's buffer should be written to the store.
///
/// Split out so the rule is testable and so the dead expression it
/// replaces cannot come back: it read
/// `lost_focus() && enter_pressed() || lost_focus()`, which — since `&&`
/// binds tighter than `||` — is just `lost_focus()`. The Enter branch had
/// no effect at all.
fn commit_text_setting(lost_focus: bool, enter_pressed: bool) -> bool {
    lost_focus || enter_pressed
}

fn row_background(player: &celeste_core::ui::ConnectedPlayer) -> Option<egui::Color32> {
    (player.pronouns_flagged && player.left.is_none() && player.text_color.is_none())
        .then_some(crate::theme::PRONOUNS_FLAGGED_FILL)
}

/// Port of `getOverrideForegroundColor` in `ScarletUI.java:787-813`. The
/// "player has left" dimming Java does here is applied in the table body
/// instead, via `ui.set_opacity`, because egui composites the whole cell.
fn row_foreground(player: &celeste_core::ui::ConnectedPlayer) -> Option<egui::Color32> {
    if let Some((r, g, b)) = player.text_color {
        return Some(egui::Color32::from_rgb(r, g, b));
    }
    player
        .pronouns_flagged
        .then_some(crate::theme::PRONOUNS_FLAGGED_TEXT)
}

/// Everything the main window needs, all of it built before the window
/// exists. One value rather than ten positional arguments threaded through
/// `run` into `CelesteApp::new`: most of them are `Arc<_>` handles that a
/// call site could silently reorder.
pub struct CelesteAppContext {
    pub state: UiState,
    pub shared: celeste_discord::data::SharedState,
    pub data_dir: PathBuf,
    pub runtime_handle: tokio::runtime::Handle,
    pub tts: Arc<crate::tts::TtsService>,
    pub tts_route: Arc<crate::tts::TtsSinkAdapter>,
    pub pronoun_lists: Arc<celeste_core::pronoun_lists::PronounLists>,
    pub two_factor_tx: std::sync::mpsc::Sender<(
        Arc<celeste_vrchat::client::VrChatClient>,
        Vec<String>,
    )>,
    pub two_factor_rx: std::sync::mpsc::Receiver<(
        Arc<celeste_vrchat::client::VrChatClient>,
        Vec<String>,
    )>,
    pub managed_clients: Arc<celeste_vrchat::managed_clients::ManagedClientStore>,
}

pub fn run(
    context: CelesteAppContext,
    renderer_preference: &str,
) -> eframe::Result<()> {
    let bounds = context
        .shared
        .settings
        .ui_bounds
        .get_or_null()
        .filter(|bounds| bounds.width > 0 && bounds.height > 0);
    // A data-folder or beside-the-binary `icon.png` can still override the
    // bundled Celeste mark without a rebuild.
    let mut viewport =
        egui::ViewportBuilder::default().with_app_id(celeste_core::identity::DESKTOP_APP_ID);
    if let Some(icon) = load_window_icon(&context.data_dir) {
        viewport = viewport.with_icon(icon);
    }
    if let Some(bounds) = bounds {
        viewport = viewport
            .with_position([bounds.x as f32, bounds.y as f32])
            .with_inner_size([bounds.width as f32, bounds.height as f32]);
    } else {
        viewport = viewport
            .with_position([100.0, 100.0])
            .with_inner_size([600.0, 400.0]);
    }
    viewport = viewport.with_min_inner_size([560.0, 360.0]);
    tracing::info!(
        preference = %renderer_preference,
        renderer = crate::platform::native_renderer_label(renderer_preference),
        "Celeste graphics renderer selected"
    );
    let options = eframe::NativeOptions {
        viewport,
        renderer: crate::platform::native_renderer(renderer_preference),
        wgpu_options: crate::platform::native_wgpu_options(renderer_preference),
        ..Default::default()
    };
    let renderer_preference = renderer_preference.to_string();
    eframe::run_native(
        celeste_core::identity::APP_NAME,
        options,
        Box::new(move |cc| {
            if let Some(render_state) = &cc.wgpu_render_state {
                let adapter = render_state.adapter.get_info();
                tracing::info!(
                    name = %adapter.name,
                    backend = ?adapter.backend,
                    device_type = ?adapter.device_type,
                    driver = %adapter.driver,
                    driver_info = %adapter.driver_info,
                    "Celeste graphics adapter selected"
                );
            }
            let mut app = CelesteApp::new(context);
            app.graphics_info = Some(describe_graphics(cc, &renderer_preference));
            Ok(Box::new(app))
        }),
    )
}

/// Spawns a background, unattended VRChat login using whatever credentials
/// are already stored, filling `slot` on success. Used whenever there's no
/// freshly-authenticated client from the setup wizard to reuse (setup
/// already completed in an earlier session, or the VRChat step was
/// skipped) — see `celeste_vrchat::client::login_until_answered`
/// for what this can't do (no stored-TOTP-secret support, so an account
/// requiring 2FA needs the interactive wizard instead).
fn spawn_unattended_vrchat_login(
    runtime_handle: &tokio::runtime::Handle,
    slot: celeste_discord::data::SharedVrChatClient,
    settings: Arc<Settings>,
    two_factor_tx: std::sync::mpsc::Sender<(
        Arc<celeste_vrchat::client::VrChatClient>,
        Vec<String>,
    )>,
) {
    runtime_handle.spawn(async move {
        match celeste_vrchat::client::login_until_answered(&settings, &slot).await {
            celeste_vrchat::client::StoredLogin::LoggedIn(client) => {
                *slot.write().await = Some(Arc::new(client));
            }
            // The account has 2FA: hand the half-authenticated client to the
            // UI thread so it can ask for the code, the way Java prompts at
            // startup. Dropping it here (which is what used to happen) left
            // the app permanently signed out after first-run setup.
            celeste_vrchat::client::StoredLogin::RequiresTwoFactor { client, methods } => {
                let _ = two_factor_tx.send((Arc::new(client), methods));
            }
            celeste_vrchat::client::StoredLogin::Unavailable
            | celeste_vrchat::client::StoredLogin::TryLater => {}
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_window_left_on_a_missing_monitor_is_noticed() {
        use super::title_bar_is_reachable as reachable;
        let one = [(0, 0, 1920, 1080)];
        let two = [(0, 0, 1920, 1080), (-1920, 0, 1920, 1080)];
        assert!(reachable((100, 100, 600, 400), &one));
        assert!(reachable((-1500, 100, 600, 400), &two));
        assert!(!reachable((-1500, 100, 600, 400), &one));
        assert!(!reachable((1900, 100, 600, 400), &one), "only a sliver");
        assert!(!reachable((100, 1070, 600, 400), &one), "title bar below the edge");
        assert!(reachable((0, -8, 1920, 1080), &one), "maximised on Windows");
    }

    fn fonts_for(text: &str) -> Vec<&'static str> {
        windows_cjk_fonts_for(&text.chars().collect())
            .into_iter()
            .map(|alternatives| alternatives[0])
            .collect()
    }

    #[test]
    fn a_missing_character_loads_the_one_windows_font_its_script_needs() {
        assert_eq!(fonts_for("한국어"), vec!["malgun.ttf"]);
        assert_eq!(fonts_for("ひらがなカタカナ"), vec!["YuGothR.ttc"]);
        // Kanji beside kana are Japanese, and the Japanese face has them.
        assert_eq!(fonts_for("日本語のなまえ"), vec!["YuGothR.ttc"]);
        assert_eq!(fonts_for("中文名字"), vec!["msyh.ttc"]);
        assert_eq!(fonts_for("ㄅㄆㄇ"), vec!["msjh.ttc"]);
        // Two scripts in the instance at once: one face each, not all five.
        assert_eq!(fonts_for("한국어かな"), vec!["YuGothR.ttc", "malgun.ttf"]);
        // Something else the base fonts lack still gets one broad face.
        assert_eq!(fonts_for("★"), vec!["YuGothR.ttc"]);
        assert!(fonts_for("").is_empty());
    }

    #[test]
    fn bundled_window_icon_is_valid_and_square() {
        let icon = decode_window_icon(BUNDLED_WINDOW_ICON).expect("bundled icon must decode");
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);
    }

    /// The avatar databases are a choice between named services, so the
    /// setting row offers them as such. Everything else is a genuinely
    /// free list and gets a multi-line editor instead of a single-line box
    /// that cannot hold a list at all.
    #[test]
    fn list_settings_with_a_catalogue_offer_named_choices() {
        let catalogue = known_choices_for("custom_avatar_search_providers")
            .expect("the avatar providers have a catalogue");
        assert_eq!(
            catalogue.len(),
            celeste_discord::avatar_search::BUILTIN_PROVIDERS.len()
        );
        for (label, value) in &catalogue {
            assert!(!label.is_empty(), "every choice needs a name to pick it by");
            assert!(!label.starts_with("http"), "a URL is not a name: {label}");
            assert!(
                value.starts_with("http"),
                "the stored value is still the URL"
            );
        }
        // A free list has no catalogue, so it must not be rendered as one.
        assert!(known_choices_for("enforce_instances_world_list").is_none());
    }

    /// The expression this replaced was
    /// `lost_focus() && enter_pressed() || lost_focus()`. Rust binds `&&`
    /// tighter than `||`, so it collapsed to `lost_focus()` and the Enter
    /// branch never ran.
    #[test]
    fn a_text_setting_commits_on_focus_loss_or_enter() {
        assert!(commit_text_setting(true, false), "clicking away commits");
        assert!(commit_text_setting(false, true), "pressing Enter commits");
        assert!(commit_text_setting(true, true));
        assert!(!commit_text_setting(false, false), "typing alone does not");
    }

    /// Moving the data folder must carry the things that cannot be
    /// regenerated — the login, the settings, the lists — and must not
    /// drag tens of megabytes of old logs and caches along with them.
    #[test]
    fn moving_the_data_folder_copies_config_and_skips_regenerable_bulk() {
        let root = std::env::temp_dir().join(format!(
            "celeste-move-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let from = root.join("old");
        let to = root.join("new");
        std::fs::create_dir_all(from.join("logs")).unwrap();
        std::fs::create_dir_all(from.join("caches")).unwrap();
        std::fs::create_dir_all(from.join("usr")).unwrap();
        std::fs::write(from.join("settings.json"), "{}").unwrap();
        std::fs::write(from.join("secure-prefs.json"), "{}").unwrap();
        std::fs::write(from.join("usr").join("usr_1.json"), "{}").unwrap();
        std::fs::write(from.join("logs").join("celeste_log.txt"), "noise").unwrap();
        std::fs::write(from.join("caches").join("junk.json"), "noise").unwrap();

        let copied = celeste_core::paths::copy_data_dir(&from, &to).unwrap();

        assert!(
            to.join("settings.json").is_file(),
            "settings must come across"
        );
        assert!(
            to.join("secure-prefs.json").is_file(),
            "the login must come across"
        );
        assert!(
            to.join("usr").join("usr_1.json").is_file(),
            "per-user data must come across"
        );
        assert!(
            !to.join("logs").exists(),
            "logs regenerate; don't carry them"
        );
        assert!(
            !to.join("caches").exists(),
            "caches regenerate; don't carry them"
        );
        assert_eq!(copied, 3);
        // The original is left intact: a half-finished move of a live data
        // directory is unrecoverable.
        assert!(from.join("settings.json").is_file());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// These two were computed in core and never read by the renderer, so
    /// watched users, groups and avatars didn't stand out at all — the
    /// advisory pipeline's whole visible output was missing.
    #[test]
    fn a_watched_players_advisory_colour_reaches_the_renderer() {
        let mut player = celeste_core::ui::ConnectedPlayer::new(
            "usr_1",
            "Someone",
            chrono::Utc::now().naive_utc(),
        );
        assert_eq!(row_foreground(&player), None);
        assert_eq!(row_background(&player), None);

        player.text_color = Some((200, 30, 30));
        assert_eq!(
            row_foreground(&player),
            Some(egui::Color32::from_rgb(200, 30, 30))
        );
    }

    fn roster_player(id: &str, name: &str) -> celeste_core::ui::ConnectedPlayer {
        celeste_core::ui::ConnectedPlayer::new(id, name, chrono::Utc::now().naive_utc())
    }

    fn roster() -> Vec<celeste_core::ui::ConnectedPlayer> {
        let mut wearing = roster_player("usr_3", "Third");
        wearing.avatar_name = Some("Crimson Protogen".to_string());
        let mut departed = roster_player("usr_4", "Blake Elsewhere");
        departed.left = Some(chrono::Utc::now().naive_utc());
        vec![
            roster_player("usr_1", "Blake Belladonna"),
            roster_player("usr_2", "ＳＡＫＵＲＡ"),
            wearing,
            departed,
        ]
    }

    #[test]
    fn an_empty_search_box_leaves_the_roster_alone() {
        let mut players = roster();
        assert!(!filter_roster(&mut players, ""));
        assert_eq!(players.len(), 4);
        assert!(!filter_roster(&mut players, "   "));
        assert_eq!(players.len(), 4, "whitespace is not a search");
    }

    #[test]
    fn a_search_narrows_the_roster_to_the_rows_that_match() {
        let mut players = roster();
        assert!(filter_roster(&mut players, "belladonna"));
        assert_eq!(
            players.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["usr_1"]
        );
    }

    /// Someone who has just left is exactly who a moderator is looking
    /// for, so a departed row is searchable like any other.
    #[test]
    fn a_search_still_finds_someone_who_has_left() {
        let mut players = roster();
        assert!(filter_roster(&mut players, "blake"));
        assert_eq!(
            players.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["usr_1", "usr_4"]
        );
    }

    /// The decorative-name case reaches the table through the same helper
    /// the search box uses, not only through the core matcher.
    #[test]
    fn a_search_finds_a_decorative_name_by_its_plain_letters() {
        let mut players = roster();
        assert!(filter_roster(&mut players, "sakura"));
        assert_eq!(
            players.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["usr_2"]
        );
    }

    #[test]
    fn a_search_matches_the_avatar_someone_is_wearing() {
        let mut players = roster();
        assert!(filter_roster(&mut players, "protogen"));
        assert_eq!(
            players.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["usr_3"]
        );
    }

    /// A search matching nobody empties the table, which is why the
    /// Instance tab has a distinct "no match" panel: the same empty list
    /// from an empty instance means something completely different.
    #[test]
    fn a_search_matching_nobody_is_a_search_not_an_empty_instance() {
        let mut players = roster();
        assert!(filter_roster(&mut players, "nobody-by-that-name"));
        assert!(players.is_empty());
    }

    /// A short polling interval must not make the indicator jumpy: the
    /// floor is three minutes however often Celeste polls.
    #[test]
    fn the_stall_threshold_is_three_intervals_with_a_floor() {
        use std::time::Duration;
        assert_eq!(audit_stall_threshold(10), Duration::from_secs(180));
        assert_eq!(audit_stall_threshold(60), Duration::from_secs(180));
        assert_eq!(audit_stall_threshold(120), Duration::from_secs(360));
        assert_eq!(audit_stall_threshold(300), Duration::from_secs(900));
    }

    #[test]
    fn a_stall_is_described_in_round_units() {
        use std::time::Duration;
        assert_eq!(format_stall(Duration::from_secs(45)), "45 seconds");
        assert_eq!(format_stall(Duration::from_secs(600)), "10 minutes");
        assert_eq!(format_stall(Duration::from_secs(10_800)), "3 hours");
    }

    /// The search field and the settings field must not share an id, or
    /// focusing one would move the caret into the other.
    #[test]
    fn the_two_search_fields_have_ids_of_their_own() {
        assert_ne!(player_search_id(), settings_search_id());
    }

    #[test]
    fn tts_voice_search_matches_engine_and_voice_words() {
        assert!(voice_matches_query("rhvoice/alan", "rhvoice"));
        assert!(voice_matches_query("rhvoice/alan", "RHVoice Alan"));
        assert!(voice_matches_query("espeak-ng/en-us", "espeak ng"));
        assert!(!voice_matches_query("rhvoice/alan", "espeak"));
        assert!(voice_matches_query("rhvoice/alan", "---"));
    }

    #[test]
    fn tts_voice_groups_keep_discovery_order() {
        let voices = vec![
            "flite/slt".to_string(),
            "rhvoice/alan".to_string(),
            "rhvoice/bdl".to_string(),
            "espeak-ng/en-us".to_string(),
        ];
        let groups = grouped_tts_voices(&voices);
        assert_eq!(
            groups,
            vec![
                ("flite".to_string(), vec!["flite/slt".to_string()]),
                (
                    "rhvoice".to_string(),
                    vec!["rhvoice/alan".to_string(), "rhvoice/bdl".to_string()],
                ),
                (
                    "espeak-ng".to_string(),
                    vec!["espeak-ng/en-us".to_string()],
                ),
            ]
        );
    }

    #[test]
    fn flagged_pronouns_get_javas_amber_pair() {
        let mut player = celeste_core::ui::ConnectedPlayer::new(
            "usr_1",
            "Someone",
            chrono::Utc::now().naive_utc(),
        );
        player.pronouns_flagged = true;
        assert_eq!(
            row_foreground(&player),
            Some(egui::Color32::from_rgb(235, 190, 80))
        );
        assert_eq!(
            row_background(&player),
            Some(egui::Color32::from_rgb(80, 55, 10))
        );
    }

    /// Java's background condition is narrow on purpose: an advisory colour
    /// wins, and a departed player never gets the amber highlight.
    #[test]
    fn an_advisory_colour_or_a_departure_suppresses_the_amber_background() {
        let mut player = celeste_core::ui::ConnectedPlayer::new(
            "usr_1",
            "Someone",
            chrono::Utc::now().naive_utc(),
        );
        player.pronouns_flagged = true;
        player.text_color = Some((200, 30, 30));
        assert_eq!(row_background(&player), None);
        assert_eq!(
            row_foreground(&player),
            Some(egui::Color32::from_rgb(200, 30, 30))
        );

        let mut departed =
            celeste_core::ui::ConnectedPlayer::new("usr_2", "Gone", chrono::Utc::now().naive_utc());
        departed.pronouns_flagged = true;
        departed.left = Some(chrono::Utc::now().naive_utc());
        assert_eq!(row_background(&departed), None);
    }

    use super::*;

    #[test]
    fn column_order_starts_as_all_columns_with_no_duplicates() {
        // Guards the drag-to-reorder column list against accidental
        // duplication/omission: each column exactly once.
        //
        // Java's `propstable` had 17. Celeste has 18: `Groups`, which
        // opens the full watched-group panel, has no Java counterpart
        // because Java only ever showed the truncated advisory string.
        let mut seen = std::collections::HashSet::new();
        for column in ColumnId::ALL {
            assert!(
                seen.insert(column),
                "duplicate column in ColumnId::ALL: {:?}",
                column
            );
        }
        assert_eq!(ColumnId::ALL.len(), 18);
        assert_eq!(ColumnId::DEFAULT_VISIBLE.len(), 16);
        assert!(ColumnId::DEFAULT_VISIBLE.contains(&ColumnId::WatchedGroups));
        assert!(!ColumnId::DEFAULT_VISIBLE.contains(&ColumnId::Unban));
        assert!(!ColumnId::DEFAULT_VISIBLE.contains(&ColumnId::Invite));
    }

    #[test]
    fn every_column_has_a_non_empty_label_and_positive_width() {
        for column in ColumnId::ALL {
            assert!(!column.label().is_empty());
            assert!(column.min_width() > 0.0);
        }
    }

    #[test]
    fn fitted_columns_always_use_exactly_the_available_width() {
        let preferred = ColumnId::ALL
            .into_iter()
            .map(|column| (column, column.initial_width()))
            .collect::<std::collections::HashMap<_, _>>();

        for available in [420.0, 900.0, 1800.0] {
            let widths = fitted_column_widths(&ColumnId::DEFAULT_VISIBLE, &preferred, available);
            assert_eq!(widths.len(), ColumnId::DEFAULT_VISIBLE.len());
            assert!((widths.iter().sum::<f32>() - available).abs() < 0.01);
            assert!(widths.iter().all(|width| *width > 0.0));
        }
    }

    #[test]
    fn fitted_columns_preserve_more_room_for_long_identifiers() {
        let preferred = ColumnId::ALL
            .into_iter()
            .map(|column| (column, column.initial_width()))
            .collect::<std::collections::HashMap<_, _>>();
        let columns = [ColumnId::Name, ColumnId::Id, ColumnId::Age18, ColumnId::Ban];
        let widths = fitted_column_widths(&columns, &preferred, 600.0);

        assert!(widths[1] > widths[0]);
        assert!(widths[0] > widths[2]);
        assert!(widths[2] > 0.0);
        assert!(widths[3] > 0.0);
    }

    #[test]
    fn a_dragged_fitted_column_keeps_the_width_the_user_chose() {
        let columns = [
            ColumnId::Name,
            ColumnId::Id,
            ColumnId::WatchedGroups,
            ColumnId::Advisory,
            ColumnId::Ban,
        ];
        let mut preferred = ColumnId::ALL
            .into_iter()
            .map(|column| (column, column.initial_width()))
            .collect::<std::collections::HashMap<_, _>>();
        let available = 620.0;
        let before = fitted_column_widths(&columns, &preferred, available);
        let groups_index = columns
            .iter()
            .position(|column| *column == ColumnId::WatchedGroups)
            .unwrap();
        let desired = before[groups_index] + 70.0;

        let stored = preference_for_fitted_width(
            &columns,
            &preferred,
            available,
            ColumnId::WatchedGroups,
            desired,
        );
        preferred.insert(ColumnId::WatchedGroups, stored);
        let after = fitted_column_widths(&columns, &preferred, available);

        assert!(
            (after[groups_index] - desired).abs() < 0.01,
            "requested {desired}, got {}",
            after[groups_index]
        );
        assert!((after.iter().sum::<f32>() - available).abs() < 0.01);
    }

    #[test]
    fn a_column_drag_accumulates_every_frame_of_pointer_travel() {
        // The regression this guards: using one frame's `drag_delta` as the
        // whole drag left the column parked a few pixels from where it
        // started, however far the pointer actually went.
        let floor = ColumnId::Name.fitted_min_width();
        let start = 120.0;

        let mut running = start;
        for _ in 0..10 {
            running = advance_column_drag(running, 7.0, floor);
        }
        assert!(
            (running - (start + 70.0)).abs() < 0.01,
            "ten 7px frames should move the divider 70px, got {}",
            running - start
        );

        // The frame the drag ends reports no movement, and must not undo it.
        let settled = advance_column_drag(running, 0.0, floor);
        assert!((settled - running).abs() < f32::EPSILON);
    }

    #[test]
    fn a_column_drag_stops_at_the_floor_rather_than_going_negative() {
        let floor = ColumnId::Name.fitted_min_width();
        let mut running = floor + 5.0;
        for _ in 0..20 {
            running = advance_column_drag(running, -40.0, floor);
        }
        assert!((running - floor).abs() < f32::EPSILON);
    }

    #[test]
    fn resizing_a_column_in_a_table_squeezed_to_its_floors_does_not_panic() {
        // `f32::clamp` panics when its bounds cross. A table within a
        // pixel of the sum of its floors used to do that mid-drag, taking
        // Celeste down with it.
        let columns = [
            ColumnId::Name,
            ColumnId::Id,
            ColumnId::WatchedGroups,
            ColumnId::Advisory,
            ColumnId::Ban,
        ];
        let preferred = ColumnId::ALL
            .into_iter()
            .map(|column| (column, column.initial_width()))
            .collect::<std::collections::HashMap<_, _>>();
        let floor_total = columns
            .iter()
            .map(|column| column.fitted_min_width())
            .sum::<f32>();

        for offset in [-1.0, 0.0, 0.001, 0.25, 0.4999, 0.5, 0.75, 1.0, 4.0] {
            let width = preference_for_fitted_width(
                &columns,
                &preferred,
                floor_total + offset,
                ColumnId::WatchedGroups,
                500.0,
            );
            assert!(
                width.is_finite() && width > 0.0,
                "offset {offset} produced {width}"
            );
        }
    }

    #[test]
    fn dragging_a_column_moves_it_and_leaves_the_others_in_order() {
        use ColumnId::{Advisory, Ban, Id, Name, WatchedGroups};
        let columns = [Name, Id, WatchedGroups, Advisory, Ban];

        // Drag the last column to the front.
        assert_eq!(
            reordered_columns(&columns, 4, 0).unwrap(),
            vec![Ban, Name, Id, WatchedGroups, Advisory]
        );

        // Drag the first column to the very end. `insert_before` is one
        // past the last index, which is how "after the last column" is
        // expressed.
        assert_eq!(
            reordered_columns(&columns, 0, 5).unwrap(),
            vec![Id, WatchedGroups, Advisory, Ban, Name]
        );

        // Rightwards within the table: removing the dragged column first
        // shifts the destination down one.
        assert_eq!(
            reordered_columns(&columns, 0, 3).unwrap(),
            vec![Id, WatchedGroups, Name, Advisory, Ban]
        );

        // Leftwards needs no adjustment.
        assert_eq!(
            reordered_columns(&columns, 3, 1).unwrap(),
            vec![Name, Advisory, Id, WatchedGroups, Ban]
        );
    }

    #[test]
    fn dragging_a_column_does_not_displace_the_one_it_lands_on() {
        // The regression this guards: this was a `swap`, so dropping a
        // column onto another flung that one back across the table.
        use ColumnId::{Advisory, Ban, Id, Name, WatchedGroups};
        let columns = [Name, Id, WatchedGroups, Advisory, Ban];
        let moved = reordered_columns(&columns, 0, 4).unwrap();

        let without_dragged = moved
            .iter()
            .copied()
            .filter(|column| *column != Name)
            .collect::<Vec<_>>();
        assert_eq!(
            without_dragged,
            vec![Id, WatchedGroups, Advisory, Ban],
            "the columns that were not dragged kept their relative order"
        );
    }

    #[test]
    fn a_drag_that_changes_nothing_is_not_a_reorder() {
        use ColumnId::{Advisory, Id, Name};
        let columns = [Name, Id, Advisory];

        // Dropped on its own left edge, and on its own right edge.
        assert!(reordered_columns(&columns, 1, 1).is_none());
        assert!(reordered_columns(&columns, 1, 2).is_none());
        // Out of range rather than panicking.
        assert!(reordered_columns(&columns, 9, 0).is_none());
        assert!(reordered_columns(&columns, 0, 9).is_none());
    }

    #[test]
    fn dragging_a_header_swaps_the_two_columns() {
        // Exercises the same swap logic `instance_tab` applies on a
        // successful header drop, without needing a full egui context.
        let mut order = ColumnId::ALL.to_vec();
        let (from, to) = (0usize, 3usize);
        order.swap(from, to);
        assert_eq!(order[to], ColumnId::Name);
        assert_eq!(order[from], ColumnId::Avatar);
    }

    #[test]
    fn sortable_headers_order_rows_and_can_reverse() {
        let at = chrono::Utc::now().naive_utc();
        let mut players = vec![
            celeste_core::ui::ConnectedPlayer::new("usr_2", "Zulu", at),
            celeste_core::ui::ConnectedPlayer::new("usr_1", "alpha", at),
        ];
        sort_players(
            &mut players,
            Some(TableSort {
                column: ColumnId::Name,
                ascending: true,
            }),
        );
        assert_eq!(players[0].name, "alpha");
        sort_players(
            &mut players,
            Some(TableSort {
                column: ColumnId::Name,
                ascending: false,
            }),
        );
        assert_eq!(players[0].name, "Zulu");
    }

    #[test]
    fn action_headers_are_not_sortable_like_java() {
        assert!(!ColumnId::AvatarStats.sortable());
        assert!(!ColumnId::Profile.sortable());
        assert!(!ColumnId::CopyId.sortable());
        assert!(!ColumnId::Ban.sortable());
        assert!(!ColumnId::Unban.sortable());
        assert!(!ColumnId::Invite.sortable());
        assert!(ColumnId::AccAge.sortable());
    }

    #[test]
    fn column_layout_reads_javas_index_width_and_hidden_shape() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::open(dir.path());
        let saved = std::collections::HashMap::from([
            (
                "Name".to_string(),
                UiPropsInfo {
                    index: 1,
                    width: 222,
                },
            ),
            (
                "Id".to_string(),
                UiPropsInfo {
                    index: 0,
                    width: 333,
                },
            ),
            (
                "Ban".to_string(),
                UiPropsInfo {
                    index: -1,
                    width: 70,
                },
            ),
        ]);
        settings.store.set_object("ui_instance_columns", &saved);

        let (order, widths) = load_column_layout(Some(&settings));
        assert_eq!(&order[..2], &[ColumnId::Id, ColumnId::Name]);
        assert!(!order.contains(&ColumnId::Ban));
        assert!(!order.contains(&ColumnId::Unban));
        assert_eq!(widths[&ColumnId::Name], 222.0);
        assert_eq!(widths[&ColumnId::Id], 333.0);
    }

    #[test]
    fn settings_use_intentional_sections_instead_of_prefix_guessing() {
        assert_eq!(CelesteApp::setting_group("graphics_renderer"), "Appearance");
        assert_eq!(
            CelesteApp::setting_group("ui_confirm_group_invite"),
            "Interface"
        );
        assert_eq!(
            CelesteApp::setting_group("verified_role_snowflake"),
            "Verification"
        );
        assert_eq!(
            CelesteApp::setting_group("discord_ping_outstanding_user_ban"),
            "Outstanding moderation"
        );
        assert_eq!(
            CelesteApp::setting_group("custom_avatar_search_providers"),
            "Avatar search"
        );
    }

    #[test]
    fn category_navigation_exits_global_search_mode() {
        let mut current = SettingCategory::General;
        let mut search = "voice channel".to_string();

        CelesteApp::activate_settings_category(&mut current, &mut search, SettingCategory::Discord);

        assert_eq!(current, SettingCategory::Discord);
        assert!(search.is_empty());
    }

    #[test]
    fn settings_search_finds_non_registry_actions() {
        assert!(CelesteApp::settings_action_matches(
            SettingCategory::System,
            "import"
        ));
        assert!(CelesteApp::settings_action_matches(
            SettingCategory::System,
            "scarlet"
        ));
        assert!(!CelesteApp::settings_action_matches(
            SettingCategory::General,
            "import"
        ));
        assert!(CelesteApp::has_settings_actions(SettingCategory::System));
        assert!(!CelesteApp::has_settings_actions(
            SettingCategory::Moderation
        ));
    }

    #[test]
    fn notification_matrix_owns_shared_event_toggles() {
        assert!(CelesteApp::notification_matrix_id(
            "tts_announce_watched_users"
        ));
        assert!(CelesteApp::notification_matrix_id("toast_notify_staff"));
        assert!(!CelesteApp::notification_matrix_id("tts_voice_name"));
        assert!(!CelesteApp::notification_matrix_id(
            "notify_desktop_enabled"
        ));
    }

    #[test]
    fn world_id_resolver_accepts_an_id_or_vrchat_url() {
        let id = "wrld_01234567-89ab-cdef-0123-456789abcdef";
        assert_eq!(resolve_world_id(id).as_deref(), Some(id));
        assert_eq!(
            resolve_world_id(&format!("https://vrchat.com/home/world/{id}/info")).as_deref(),
            Some(id)
        );
        assert_eq!(resolve_world_id("wrld_not-a-uuid"), None);
    }

    #[test]
    fn instance_location_resolver_accepts_raw_and_launch_urls() {
        let world = "wrld_01234567-89ab-cdef-0123-456789abcdef";
        let location = format!("{world}:12345~group(grp_1)~region(us)");
        assert_eq!(
            resolve_instance_location(&location).as_deref(),
            Some(location.as_str())
        );
        let url = format!(
            "https://vrchat.com/home/launch?worldId={world}&instanceId=12345%7Egroup%28grp_1%29%7Eregion%28us%29"
        );
        assert_eq!(
            resolve_instance_location(&url).as_deref(),
            Some(location.as_str())
        );
    }

    #[test]
    fn instance_name_validation_matches_java() {
        assert_eq!(validate_instance_display_name("  ").unwrap(), None);
        assert_eq!(
            validate_instance_display_name(" Movie night ")
                .unwrap()
                .as_deref(),
            Some("Movie night")
        );
        assert!(validate_instance_display_name("has/slash").is_err());
        assert!(validate_instance_display_name(&"x".repeat(33)).is_err());
    }

    #[test]
    fn group_instance_request_matches_java_wire_shape() {
        let form = CreateInstanceForm {
            kind: InstanceKind::GroupPlus,
            age_gate: true,
            avatar_gate: "Good".into(),
            display_name: "Movie night".into(),
            ..Default::default()
        };
        let request = create_instance_request(
            &form,
            "wrld_01234567-89ab-cdef-0123-456789abcdef",
            "grp_owner",
        )
        .unwrap();
        assert_eq!(request["type"], "group");
        assert_eq!(request["groupAccessType"], "plus");
        assert_eq!(request["minimumAvatarPerformance"], "Good");
        assert_eq!(request["displayName"], "Movie night");
        assert_eq!(request["hardClose"], false);
    }

    #[test]
    fn invite_plus_request_is_personal_and_requestable() {
        let form = CreateInstanceForm {
            kind: InstanceKind::InvitePlus,
            ..Default::default()
        };
        let request = create_instance_request(
            &form,
            "wrld_01234567-89ab-cdef-0123-456789abcdef",
            "usr_owner",
        )
        .unwrap();
        assert_eq!(request["type"], "private");
        assert_eq!(request["canRequestInvite"], true);
        assert!(request.get("groupAccessType").is_none());
    }

    #[test]
    fn cli_canonical_commands_and_exit_synonyms_match_java() {
        assert_eq!(canonicalize_cli_command("HELP"), "help");
        assert_eq!(canonicalize_cli_command("halt"), "halt");
        assert_eq!(canonicalize_cli_command("restart"), "restart");
        assert_eq!(canonicalize_cli_command("not-a-command"), "not-a-command");
    }

    /// Drives one Instance-table heading with real pointer input: press,
    /// optionally move, release. Returns what the heading's response
    /// reported on each frame, and the drag payload seen during the drag.
    fn drive_column_heading(
        button: egui::PointerButton,
        drag: bool,
    ) -> (bool, bool, Option<usize>) {
        #[derive(Default)]
        struct Seen {
            clicked: bool,
            secondary: bool,
            payload: Option<usize>,
            rect: Option<egui::Rect>,
        }
        fn frame(ctx: &egui::Context, seen: &mut Seen, events: Vec<egui::Event>) {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 200.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(raw, |ui| {
                ui.allocate_ui(egui::vec2(120.0, 28.0), |ui| {
                    let response = CelesteApp::column_heading(ui, 3, ColumnId::AccAge, None);
                    seen.clicked |= response.clicked();
                    seen.secondary |= response.secondary_clicked();
                    seen.rect = Some(response.rect);
                });
                if let Some(payload) = egui::DragAndDrop::payload::<usize>(ui.ctx()) {
                    seen.payload = Some(*payload);
                }
            });
            output.textures_delta.clear();
        }

        let ctx = egui::Context::default();
        let mut seen = Seen::default();
        frame(&ctx, &mut seen, Vec::new());
        let at = seen.rect.expect("the heading was laid out").center();
        let press = |pressed, pos| egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&ctx, &mut seen, vec![egui::Event::PointerMoved(at)]);
        frame(&ctx, &mut seen, vec![press(true, at)]);
        let mut end = at;
        if drag {
            for step in 1..=5 {
                end = at + egui::vec2(12.0 * step as f32, 0.0);
                frame(&ctx, &mut seen, vec![egui::Event::PointerMoved(end)]);
            }
        }
        frame(&ctx, &mut seen, vec![press(false, end)]);
        frame(&ctx, &mut seen, Vec::new());
        (seen.clicked, seen.secondary, seen.payload)
    }

    /// The headings used to sit inside egui's drag source, whose drag-only
    /// handle covered them, so no click ever reached them: sorting and the
    /// column menu did nothing at all.
    #[test]
    fn a_column_heading_sorts_on_click_and_opens_its_menu_on_right_click() {
        let (clicked, secondary, payload) =
            drive_column_heading(egui::PointerButton::Primary, false);
        assert!(clicked, "a left-click on a heading must sort");
        assert!(!secondary);
        assert_eq!(payload, None, "a click is not a drag");

        let (clicked, secondary, _) = drive_column_heading(egui::PointerButton::Secondary, false);
        assert!(secondary, "a right-click on a heading must open the column menu");
        assert!(!clicked);
    }

    #[test]
    fn dragging_a_column_heading_carries_its_index_and_does_not_sort() {
        let (clicked, _, payload) = drive_column_heading(egui::PointerButton::Primary, true);
        assert_eq!(payload, Some(3), "the drop side reads the dragged column's index");
        assert!(!clicked, "letting go after a drag must not also sort");
    }

    #[test]
    fn account_age_omits_zero_components_like_javas_period_renderer() {
        assert_eq!(format_account_age((4, 0, 3)), "4y 3d");
        assert_eq!(format_account_age((0, 7, 0)), "7m");
        assert_eq!(format_account_age((0, 0, 0)), "0D");
    }

    /// Every command the tour names must really be registered.
    ///
    /// The grouping is written by hand so it reads as "what can my team
    /// do" rather than an alphabetical dump, and hand-written lists rot.
    /// Teaching someone a command that no longer exists is worse than
    /// not mentioning it, so the registry decides.
    #[test]
    fn the_tour_only_names_commands_that_exist() {
        let registered = celeste_discord::commands::slash_command_paths();
        let known: std::collections::HashSet<&str> = registered
            .iter()
            .map(|path| path.split_whitespace().next().unwrap_or(path))
            .collect();
        assert!(!known.is_empty(), "no commands were registered to check against");
        for (heading, _, commands) in TOUR_COMMAND_GROUPS {
            for command in commands {
                assert!(
                    known.contains(command),
                    "the tour's \"{heading}\" group names /{command}, which is not registered"
                );
            }
        }
    }

    /// The Discord chapter is the one a local-only user is most likely
    /// to look at without having set it up, and its subject happens in a
    /// channel rather than anywhere Celeste can point at. It must
    /// therefore show something rather than only assert that Discord
    /// exists, or the chooser's offer to "see what it does" is a lie.
    #[test]
    fn the_discord_chapter_shows_a_sample_rather_than_only_describing() {
        let steps = TutorialChapter::DiscordModeration.steps();
        assert!(!steps.is_empty(), "the Discord chapter has no steps");
        assert!(
            steps
                .iter()
                .filter_map(|index| TUTORIAL_STEPS.get(*index))
                .any(|step| step.preview != TutorialPreview::None),
            "nothing in the Discord chapter renders a sample"
        );
    }

    /// A preview belongs to a chapter that cannot be spotlighted. If one
    /// appears on an essential chapter, the step should be highlighting
    /// real UI instead - the sample is a fallback, not a shortcut.
    #[test]
    fn previews_are_only_used_where_there_is_nothing_to_point_at() {
        for step in TUTORIAL_STEPS.iter().filter(|step| step.preview != TutorialPreview::None) {
            assert!(
                !step.chapter.essential(),
                "{:?} previews output but is essential; point at the real thing",
                step.chapter
            );
        }
    }

    /// Each step must belong to a chapter that actually runs, or it would
    /// be unreachable from both the linear path and the chooser.
    #[test]
    fn every_step_belongs_to_a_listed_chapter() {
        for step in TUTORIAL_STEPS.iter() {
            assert!(
                TutorialChapter::ORDER.contains(&step.chapter),
                "{:?} is not in TutorialChapter::ORDER",
                step.chapter
            );
        }
        for chapter in TutorialChapter::ORDER {
            assert!(!chapter.steps().is_empty(), "{:?} has no steps", chapter);
        }
    }

    #[test]
    fn tutorial_voice_labels_are_human_readable() {
        assert_eq!(CelesteApp::tutorial_voice_label(""), "System default");
        assert_eq!(
            CelesteApp::tutorial_voice_label("espeak-ng/en-us"),
            "en-us (espeak-ng)"
        );
        assert_eq!(
            CelesteApp::tutorial_voice_label("Legacy Voice"),
            "Legacy Voice"
        );
    }

    #[test]
    fn narrated_tour_steps_include_the_visible_guidance() {
        let step = TUTORIAL_STEPS
            .iter()
            .copied()
            .find(|step| step.demo_data)
            .expect("the tour has a demonstration-data step");
        let spoken = CelesteApp::tutorial_spoken_text(step);
        assert!(spoken.contains(step.title));
        assert!(spoken.contains(step.body));
        assert!(spoken.contains(step.try_it));
        assert!(spoken.contains("temporary demonstration data"));
    }

    #[test]
    fn only_the_three_roster_lessons_run_live_scenarios() {
        let chapter = TutorialChapter::InstanceAndRoster.steps();
        assert_eq!(CelesteApp::tutorial_roster_mode(chapter[0]), None);
        assert_eq!(
            CelesteApp::tutorial_roster_mode(chapter[1]),
            Some(TutorialRosterMode::Lightweight)
        );
        assert_eq!(
            CelesteApp::tutorial_roster_mode(chapter[2]),
            Some(TutorialRosterMode::Busy)
        );
        assert_eq!(
            CelesteApp::tutorial_roster_mode(chapter[3]),
            Some(TutorialRosterMode::Raid)
        );
        assert_eq!(CelesteApp::tutorial_roster_mode(chapter[4]), None);
    }

    #[test]
    fn roster_narration_brackets_the_example_instead_of_describing_it_afterward() {
        let step = TUTORIAL_STEPS[TutorialChapter::InstanceAndRoster.steps()[1]];
        let intro =
            CelesteApp::tutorial_scenario_introduction(step, TutorialRosterMode::Lightweight);
        let wrap = CelesteApp::tutorial_scenario_wrap_up(step, TutorialRosterMode::Lightweight);
        assert!(intro.starts_with("Here is how a normal, moderated, but light instance"));
        assert!(intro.contains("pause while the example plays"));
        assert!(!intro.contains(step.try_it));
        assert!(wrap.contains(step.try_it));
        assert!(wrap.contains("temporary demonstration data"));
    }

    /// Fills the instance, then plays every beat, collecting what is said.
    fn play_tour_example(demo: &mut TutorialDemo, mode: TutorialRosterMode, scene: usize) -> Vec<TutorialRosterCue> {
        let long_ago = || std::time::Instant::now() - std::time::Duration::from_secs(20);
        demo.tick_ambient_activity(mode, scene);
        assert_eq!(demo.state.status_counts(), (1, 0, 1));
        for _ in 1..TutorialDemo::ambient_target(mode) {
            demo.ambient_last_event = long_ago();
            demo.tick_ambient_activity(mode, scene);
        }
        let filled = TutorialDemo::ambient_target(mode);
        assert_eq!(demo.state.status_counts(), (filled, 0, filled));
        let mut said = Vec::new();
        for _ in TutorialDemo::delays(mode) {
            assert!(!demo.roster_complete(mode));
            demo.roster_started = long_ago();
            said.extend(demo.tick_roster(mode, scene));
        }
        said
    }

    fn cue_text(cue: &TutorialRosterCue) -> &str {
        match cue {
            TutorialRosterCue::Speech(text)
            | TutorialRosterCue::NuisanceAlert(text)
            | TutorialRosterCue::MixedCharacterAlert(text) => text,
        }
    }

    /// The order a real instance has: whoever left at the bottom, and
    /// everyone with an advisory above everyone without.
    fn assert_in_real_order(players: &[celeste_core::ui::ConnectedPlayer]) {
        let place = |player: &celeste_core::ui::ConnectedPlayer| (player.left.is_some(), player.advisory.is_none());
        assert!(players.windows(2).all(|pair| place(&pair[0]) <= place(&pair[1])));
    }

    #[test]
    fn the_quiet_tour_example_shows_harmless_advisories_and_a_return() {
        let mode = TutorialRosterMode::Lightweight;
        let mut demo = TutorialDemo::create().expect("tutorial fixture");
        let said = play_tour_example(&mut demo, mode, 1);
        assert!(demo.roster_complete(mode));
        assert_eq!(said.len(), 5);
        assert!(said.contains(&TutorialRosterCue::MixedCharacterAlert(
            "Example Regular joined the lobby. Cyrillic letters in name.".to_string()
        )));

        let players = demo.state.ordered_players();
        assert_in_real_order(&players);
        // One came back, so only the last departure is left.
        assert_eq!(demo.state.status_counts(), (14, 1, 15));
        let find = |id: &str| players.iter().find(|player| player.id == id).unwrap();
        assert!(find("usr_tutorial_ambient_1").left.is_none(), "back again");
        assert_eq!(find(TutorialDemo::UNREAD.0).advisory, None, "checked at last");
        assert!(players.iter().any(|player| player.avatar_name.as_deref() == Some("Paper Crane")));
        let different = |values: Vec<Option<String>>| values.into_iter().flatten().collect::<std::collections::HashSet<_>>().len();
        assert!(different(players.iter().map(|player| player.pronouns.clone()).collect()) > 3);
        assert!(different(players.iter().map(|player| player.avatar_name.clone()).collect()) > 3);
    }

    #[test]
    fn the_busy_tour_example_shows_what_the_step_describes() {
        let mode = TutorialRosterMode::Busy;
        let mut demo = TutorialDemo::create().expect("tutorial fixture");
        let said = play_tour_example(&mut demo, mode, 2);
        assert!(demo.roster_complete(mode));
        assert!(matches!(said[0], TutorialRosterCue::NuisanceAlert(_)));
        for part in ["may be wearing a watched avatar", "hexed.cc in bio", "left within a second", "joined and left 3 times"] {
            assert!(said.iter().any(|cue| cue_text(cue).contains(part)), "{part}");
        }

        let players = demo.state.ordered_players();
        assert_in_real_order(&players);
        let find = |id: &str| players.iter().find(|player| player.id == id).unwrap();
        assert_eq!(
            find("usr_tutorial_nuisance_rank").trust_rank,
            celeste_core::trust_rank::TrustRank::Nuisance
        );
        for (id, _) in [TutorialDemo::BRIEF, TutorialDemo::HOPPER] {
            assert!(find(id).left.is_some());
        }
        // The names really are what the advisories say about them.
        use celeste_core::names::{has_hidden_characters, name_skeleton};
        assert_ne!(TutorialDemo::LOOKALIKE_NAME, TutorialDemo::STAFF_NAME);
        assert_eq!(name_skeleton(TutorialDemo::LOOKALIKE_NAME), name_skeleton(TutorialDemo::STAFF_NAME));
        assert!(has_hidden_characters(TutorialDemo::HIDDEN_NAME));
    }

    #[test]
    fn the_raid_tour_example_floods_the_list_and_is_cleared() {
        let mode = TutorialRosterMode::Raid;
        let mut demo = TutorialDemo::create().expect("tutorial fixture");
        let said = play_tour_example(&mut demo, mode, 3);
        assert_eq!(said.len(), 2);
        assert!(cue_text(&said[1]).contains("10 new accounts joined"));
        assert!(!demo.roster_complete(mode), "some raiders are still there");
        let raiders = |demo: &TutorialDemo| -> Vec<_> {
            demo.state.ordered_players().into_iter().filter(|player| player.id.contains("raider")).collect()
        };
        assert_eq!(raiders(&demo).len(), TutorialRaid::SIZE);
        assert_eq!(raiders(&demo).iter().filter(|player| player.left.is_some()).count(), TutorialRaid::WAVE);
        let counts = |demo: &TutorialDemo| RaidCounts::of(&demo.state.ordered_players()).unwrap();
        assert_eq!(counts(&demo), RaidCounts { here: 18, kicked: 0, left: 36 }, "all but the six nothing flags");

        demo.wave_joins();
        assert_in_real_order(&demo.state.ordered_players());
        assert!(raiders(&demo).iter().all(|player| player.left.is_none()));
        assert!(raiders(&demo).iter().any(|player| player.advisory.is_none()), "not every raider is flagged");
        demo.wave_leaves();

        demo.raid.as_mut().unwrap().removing = Some(std::time::Instant::now() - std::time::Duration::from_secs(20));
        demo.tick_raid();
        assert!(demo.roster_complete(mode));
        assert_in_real_order(&demo.state.ordered_players());
        assert!(raiders(&demo).iter().all(|player| player.left.is_some()));
        assert_eq!(counts(&demo), RaidCounts { here: 0, kicked: 18, left: 36 });
    }

    #[test]
    fn a_raid_is_listed_by_name_with_those_still_here_first() {
        let row = |name: &str, raider, left: bool| {
            let mut player = roster_player(name, name);
            player.raider = raider;
            player.left = left.then_some(player.joined);
            player
        };
        let mut players = vec![
            row("bot2", true, false),
            row("Regular", false, false),
            row("bot0", true, true),
            row("Bot1", true, false),
        ];
        assert_eq!(RaidCounts::of(&players), Some(RaidCounts { here: 2, kicked: 0, left: 1 }));
        only_raiders(&mut players);
        assert_eq!(players.iter().map(|player| player.name.as_str()).collect::<Vec<_>>(), ["Bot1", "bot2", "bot0"]);
        assert_eq!(RaidCounts::of(&[row("Regular", false, false)]), None);
    }

    #[test]
    fn what_is_said_about_raiders_matches_their_rows() {
        let demo = TutorialDemo::create().expect("tutorial fixture");
        let now = chrono::Local::now().naive_local();
        (1..=TutorialRaid::SIZE).for_each(|number| demo.raider_joins(number, now));
        let players = demo.state.ordered_players();
        let find = |number| players.iter().find(|player| player.id == TutorialDemo::raider(number).0).unwrap();
        assert_eq!(find(1).account_age, Some((0, 0, 2)));
        assert_eq!(find(1).trust_rank, celeste_core::trust_rank::TrustRank::Nuisance);
        assert!(find(TutorialRaid::SIZE).joined - find(1).joined < chrono::Duration::milliseconds(500));
    }

    #[test]
    fn raiders_appear_as_fast_as_vrchat_allows_them_to_be_checked() {
        let after = |seconds| TutorialRaid::checked(std::time::Duration::from_secs(seconds));
        assert_eq!(after(0), 10);
        assert!(after(5) < TutorialRaid::SIZE);
        assert_eq!(after(9), TutorialRaid::SIZE);
    }

    /// A chapter's steps must be contiguous. The window numbers steps as
    /// "3 of 4" within a chapter and Back/Next walk the flat array, so a
    /// split chapter would count wrongly and appear to jump elsewhere
    /// mid-chapter.
    #[test]
    fn chapters_are_contiguous_runs() {
        for chapter in TutorialChapter::ORDER {
            let steps = chapter.steps();
            let first = steps[0];
            for (offset, index) in steps.iter().enumerate() {
                assert_eq!(
                    *index,
                    first + offset,
                    "{:?} is split across the step array",
                    chapter
                );
            }
        }
    }

    /// Essentials must come first, or "Finish essentials" would strand
    /// essential material behind an advanced chapter.
    #[test]
    fn the_essential_path_runs_before_the_advanced_one() {
        let mut seen_advanced = false;
        for step in TUTORIAL_STEPS.iter() {
            if step.chapter.essential() {
                assert!(
                    !seen_advanced,
                    "essential chapter {:?} follows an advanced one",
                    step.chapter
                );
            } else {
                seen_advanced = true;
            }
        }
        assert!(
            seen_advanced,
            "there should be at least one advanced chapter"
        );
    }

    /// Chapters that need an integration are the advanced ones; an
    /// essential chapter must never be skippable, or a local-only user
    /// would lose part of the basic path.
    #[test]
    fn essential_chapters_never_depend_on_an_integration() {
        for chapter in TutorialChapter::ORDER {
            if chapter.essential() {
                assert_eq!(
                    chapter.needs(),
                    TutorialNeeds::Nothing,
                    "{:?} is essential but gated on an integration",
                    chapter
                );
            }
        }
    }

    /// The window must never sit on top of the thing it is explaining.
    /// This was the reported bug: a fixed top-right anchor covered the
    /// toolbar, the rightmost columns, and Help.
    #[test]
    fn the_tour_window_dodges_its_own_spotlight() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
        let rect = |x, y, w, h| {
            Some(egui::Rect::from_min_size(
                egui::pos2(x, y),
                egui::vec2(w, h),
            ))
        };

        // Something on the right (toolbar, Help): window goes left.
        let (align, offset) =
            CelesteApp::tutorial_anchor_for(screen, rect(1200.0, 60.0, 300.0, 40.0));
        assert_eq!(align, egui::Align2::LEFT_TOP);
        assert!(offset[0] > 0.0, "a left anchor offsets inward");

        // Something on the left (settings sidebar): window stays right.
        let (align, offset) =
            CelesteApp::tutorial_anchor_for(screen, rect(20.0, 200.0, 240.0, 400.0));
        assert_eq!(align, egui::Align2::RIGHT_TOP);
        assert!(offset[0] < 0.0, "a right anchor offsets inward");

        // Full-width target in the upper half (the player table) cannot be
        // dodged sideways, so the window drops below it.
        let (align, _) = CelesteApp::tutorial_anchor_for(screen, rect(0.0, 100.0, 1600.0, 300.0));
        assert_eq!(align, egui::Align2::RIGHT_BOTTOM);

        // Full-width target low down (the status bar): window goes up.
        let (align, _) = CelesteApp::tutorial_anchor_for(screen, rect(0.0, 820.0, 1600.0, 40.0));
        assert_eq!(align, egui::Align2::RIGHT_TOP);

        // No measured target yet: fall back to the original corner.
        let (align, _) = CelesteApp::tutorial_anchor_for(screen, None);
        assert_eq!(align, egui::Align2::RIGHT_TOP);
    }

    #[test]
    fn broad_tour_targets_use_the_quiet_bottom_right_corner() {
        for target in [
            TutorialTarget::PlayerTable,
            TutorialTarget::ToolbarControls,
            TutorialTarget::SettingsContent,
        ] {
            assert_eq!(
                CelesteApp::tutorial_forced_anchor(target),
                Some(egui::Align2::RIGHT_BOTTOM),
                "{target:?} should not cover the controls it explains"
            );
        }
        assert_eq!(
            CelesteApp::tutorial_forced_anchor(TutorialTarget::SettingsSidebar),
            None
        );
    }

    #[test]
    fn public_credits_contain_only_the_requested_people_and_communities() {
        let credits: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../resources/credits.json")).unwrap();
        let names = credits
            .iter()
            .filter_map(|credit| credit.get("name").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "VRChat",
                "VRChat API",
                "KozyBlake",
                "Claude",
                "OpenAI Codex",
                "The Synapse",
                "VRC Kmart",
                "Fran560",
                "NekoWhisperer",
                "The Witch Of Envy",
                "CeleryDinoSauR",
            ]
        );
        let artist = credits
            .iter()
            .find(|credit| {
                credit.get("name").and_then(serde_json::Value::as_str)
                    == Some("CeleryDinoSauR")
            })
            .expect("the logo artist is credited");
        assert_eq!(
            artist.get("url").and_then(serde_json::Value::as_str),
            Some("https://vrchat.com/home/user/usr_12af8628-8dbe-4396-89de-0c92cea53782")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn system_font_fallbacks_cover_ui_arrows_and_cjk_names_when_available() {
        let mut paths = base_system_font_paths();
        assert!(
            !paths.is_empty(),
            "at least one normal Linux font is available"
        );
        let cjk = ['界']
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        for path in system_font_paths_for(&cjk) {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }

        let ctx = egui::Context::default();
        apply_font_fallbacks(&ctx, &paths);
        ctx.begin_pass(egui::RawInput::default());
        ctx.fonts_mut(|fonts| {
            let font = egui::FontId::proportional(crate::theme::TEXT_BODY);
            assert!(fonts.has_glyph(&font, '→'));
            if paths.iter().any(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.contains("CJK"))
            }) {
                assert!(fonts.has_glyph(&font, '界'));
            }
        });
        // No renderer here to upload the font atlas to.
        ctx.end_pass().textures_delta.clear();
    }
}
