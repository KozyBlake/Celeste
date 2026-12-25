//! Port of Java's `DPerms` and `discord_perms.json` storage.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serenity::model::guild::Member;
use serenity::model::id::{RoleId, UserId};
use serenity::model::permissions::Permissions;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PermissionType {
    SlashCommand,
    MessageCommand,
    UserCommand,
    ButtonPress,
    StringSelect,
    EntitySelect,
    ModalSubmit,
    Other,
}

impl PermissionType {
    pub const ALL: [Self; 8] = [
        Self::SlashCommand,
        Self::MessageCommand,
        Self::UserCommand,
        Self::ButtonPress,
        Self::StringSelect,
        Self::EntitySelect,
        Self::ModalSubmit,
        Self::Other,
    ];

    pub const fn value(self) -> &'static str {
        match self {
            Self::SlashCommand => "slash-command",
            Self::MessageCommand => "message-command",
            Self::UserCommand => "user-command",
            Self::ButtonPress => "button-press",
            Self::StringSelect => "string-select",
            Self::EntitySelect => "entity-select",
            Self::ModalSubmit => "modal-submit",
            Self::Other => "other",
        }
    }

    pub const fn display(self) -> &'static str {
        match self {
            Self::SlashCommand => "Slash Command",
            Self::MessageCommand => "Message Command",
            Self::UserCommand => "User Command",
            Self::ButtonPress => "Button Press",
            Self::StringSelect => "String Select",
            Self::EntitySelect => "Entity Select",
            Self::ModalSubmit => "Modal Submit",
            Self::Other => "Other",
        }
    }

    pub fn of(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.value() == value)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionSet {
    #[serde(default)]
    by_user: HashMap<String, HashMap<String, bool>>,
    #[serde(default)]
    by_role: HashMap<String, HashMap<String, bool>>,
}

#[derive(Debug)]
pub struct DiscordPermissions {
    file: PathBuf,
    sets: Mutex<HashMap<PermissionType, PermissionSet>>,
}

#[derive(Debug, Clone, Copy)]
pub enum PermissionTarget {
    User(UserId),
    Role(RoleId),
}

impl DiscordPermissions {
    pub fn open(data_dir: &Path) -> Self {
        let file = data_dir.join("discord_perms.json");
        let sets = celeste_core::file_backups::read_or_recover(&file, |text| serde_json::from_str(text).ok())
            .unwrap_or_default();
        Self {
            file,
            sets: Mutex::new(sets),
        }
    }

    pub fn set(
        &self,
        kind: PermissionType,
        target: PermissionTarget,
        permission: &str,
        value: Option<bool>,
    ) -> anyhow::Result<Option<bool>> {
        let previous = {
            let mut sets = self.sets.lock().unwrap_or_else(|e| e.into_inner());
            let set = sets.entry(kind).or_default();
            let (map, id) = match target {
                PermissionTarget::User(id) => (&mut set.by_user, id.to_string()),
                PermissionTarget::Role(id) => (&mut set.by_role, id.to_string()),
            };
            match value {
                Some(value) => map
                    .entry(id)
                    .or_default()
                    .insert(permission.to_string(), value),
                None => {
                    let previous = map
                        .get_mut(&id)
                        .and_then(|permissions| permissions.remove(permission));
                    if map.get(&id).is_some_and(HashMap::is_empty) {
                        map.remove(&id);
                    }
                    previous
                }
            }
        };
        self.save()?;
        Ok(previous)
    }

    pub fn list(
        &self,
        kind: PermissionType,
        target: PermissionTarget,
        member_roles: &[RoleId],
        everyone: Option<RoleId>,
    ) -> BTreeMap<String, bool> {
        let sets = self.sets.lock().unwrap_or_else(|e| e.into_inner());
        let Some(set) = sets.get(&kind) else {
            return BTreeMap::new();
        };
        let mut output = BTreeMap::new();
        match target {
            PermissionTarget::User(id) => {
                // The same order as `resolve`: a denial wins between roles,
                // then what is theirs alone, and `@everyone` last.
                for values in member_roles.iter().filter_map(|role| set.by_role.get(&role.to_string())) {
                    for (key, value) in values {
                        let answer = output.entry(key.clone()).or_insert(true);
                        *answer &= *value;
                    }
                }
                let own = set.by_user.get(&id.to_string());
                output.extend(own.into_iter().flatten().map(|(key, value)| (key.clone(), *value)));
                let everyone = everyone.and_then(|role| set.by_role.get(&role.to_string()));
                for (key, value) in everyone.into_iter().flatten() {
                    output.entry(key.clone()).or_insert(*value);
                }
            }
            PermissionTarget::Role(id) => {
                if let Some(values) = set.by_role.get(&id.to_string()) {
                    output.extend(values.iter().map(|(key, value)| (key.clone(), *value)));
                }
            }
        }
        output
    }

    /// The name a permission used to be stored under, for entries written
    /// before the fork dropped the Scarlet name. A grant an admin made
    /// against the old command name must keep working after the rename —
    /// silently losing it would hand someone a denial they have no way to
    /// explain.
    fn legacy_permission_name(permission: &str) -> Option<String> {
        permission
            .strip_prefix("celeste-")
            .map(|rest| format!("scarlet-{rest}"))
    }

    /// What the rules say about the first of `names` that has one, for this
    /// member; most specific name first. `None` when no rule does.
    ///
    /// A rule by name counts before one for `*`, whoever has it, so "all but
    /// this" works. A person's own rules count before their roles', and a
    /// person denied everything needs their own rule to be let back in.
    /// Between roles a denial wins, or the answer would depend on the order
    /// Discord happens to list them in. `@everyone` counts last, as it does in
    /// Discord: it says what goes for whoever no other rule is about.
    pub fn resolve(&self, kind: PermissionType, member: &Member, names: &[&str]) -> Option<bool> {
        if member
            .permissions
            .is_some_and(|permissions| permissions.contains(Permissions::ADMINISTRATOR))
        {
            return Some(true);
        }
        let sets = self.sets.lock().unwrap_or_else(|e| e.into_inner());
        let set = sets.get(&kind)?;
        let named = |values: &HashMap<String, bool>, name: &str| {
            let legacy = Self::legacy_permission_name(name);
            values.get(name).or_else(|| values.get(&legacy?)).copied()
        };
        let own = set.by_user.get(&member.user.id.to_string());
        let own = |name: &str| own.and_then(|values| named(values, name));
        let from_roles = |name: &str| {
            let answers = member.roles.iter().filter_map(|role| named(set.by_role.get(&role.to_string())?, name));
            answers.reduce(|all, one| all && one)
        };
        if let Some(value) = names.iter().find_map(|name| own(name)) {
            return Some(value);
        }
        if own("*") == Some(false) {
            return Some(false);
        }
        if let Some(value) = names.iter().find_map(|name| from_roles(name)) {
            return Some(value);
        }
        // Whoever may change permissions can give themselves any of them, so
        // that takes a rule of its own, and never one for everybody.
        let may_not_allow = |allowed: &bool| !allowed || !names.contains(&MANAGES_PERMISSIONS);
        if let Some(value) = own("*").or_else(|| from_roles("*")).filter(may_not_allow) {
            return Some(value);
        }
        // This role has the server's own id, and Discord doesn't list it among
        // anybody's roles.
        let everyone = set.by_role.get(&member.guild_id.to_string())?;
        names.iter().chain([&"*"]).find_map(|name| named(everyone, name)).filter(may_not_allow)
    }

    pub fn check(
        &self,
        kind: PermissionType,
        member: &Member,
        permission: &str,
        fallback: bool,
    ) -> bool {
        self.resolve(kind, member, &[permission])
            .unwrap_or_else(|| fallback || default_allowed(kind, permission))
    }

    pub fn check_slash(
        &self,
        member: &Member,
        name: &str,
        group: Option<&str>,
        subcommand: Option<&str>,
    ) -> bool {
        let mut names = Vec::new();
        if let Some(subcommand) = subcommand {
            match group {
                Some(group) => {
                    names.push(format!("{name} {group} {subcommand}"));
                    names.push(format!("{name} {group}"));
                }
                None => names.push(format!("{name} {subcommand}")),
            }
        }
        names.push(name.to_string());
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        self.resolve(PermissionType::SlashCommand, member, &names)
            .unwrap_or_else(|| default_allowed(PermissionType::SlashCommand, name))
    }

    fn save(&self) -> anyhow::Result<()> {
        let sets = self.sets.lock().unwrap_or_else(|e| e.into_inner());
        let text = serde_json::to_string_pretty(&*sets)?;
        celeste_core::file_backups::write(&self.file, &text)?;
        Ok(())
    }
}

/// The command that hands out permissions.
const MANAGES_PERMISSIONS: &str = crate::commands::discord_permissions::NAME;

pub fn operation(custom_id: &str) -> &str {
    custom_id
        .split_once(':')
        .map_or(custom_id, |(operation, _)| operation)
}

/// The command and subcommand that put a form or menu on screen, when it
/// does its work without asking anybody else's permission.
///
/// These stay usable for as long as they are open, and Discord doesn't ask
/// again. Somebody whose role was taken away could still save the one in
/// front of them, so using one takes the right to run its command.
pub(crate) fn owning_command(custom_id: &str) -> Option<(&'static str, Option<&'static str>)> {
    use crate::commands::{settings, ticket_config, watched_avatar, watched_group, watched_user};
    // Java gives the ticket editor a `settings:` id too.
    if custom_id == ticket_config::MESSAGE_MODAL_ID {
        return Some((ticket_config::MESSAGE_NAME, None));
    }
    let mut parts = custom_id.split(':');
    let operation = parts.next()?;
    let list = match parts.next() {
        Some("group") => watched_group::NAME,
        Some("user") => watched_user::NAME,
        _ => watched_avatar::NAME,
    };
    match operation {
        "settings" => Some((settings::NAME, Some("edit"))),
        "watched-remove" => Some((list, Some("remove-menu"))),
        "watched-group-set-notes" => Some((watched_group::NAME, Some("set-notes"))),
        "watched-entity-set-notes" => Some((list, Some("set-notes"))),
        _ => None,
    }
}

fn default_allowed(kind: PermissionType, permission: &str) -> bool {
    match kind {
        PermissionType::SlashCommand => matches!(
            permission,
            "link-vrchat-account" | "unlink-vrchat-account" | "tag"
        ),
        PermissionType::ButtonPress => matches!(
            permission,
            "settings"
                | "pagination"
                | "pagination-first"
                | "pagination-last"
                | "pagination-select"
                | "pagination-cancel"
                | "edit-tags"
                | "browse-tags"
                | "vrchat-user-edit-manager-notes"
                | "vrchat-user-ban"
                | "timed-ban"
                | "timed-ban-custom"
                | "group-request-accept"
                | "group-request-reject"
                | "group-request-block"
                | "immediate-ban-edit-desc"
                | "immediate-ban-cancel"
                | "immediate-ban-confirm"
                | "vrchat-user-unban"
                | "event-redact"
                | "event-unredact"
                | "new-instance-create"
                | "new-instance-cancel"
                | "new-instance-modal"
                | "edit-desc"
                | "view-potential-avatar-matches"
                | "view-snapshot-user"
                | "view-snapshot-user-groups"
                | "view-snapshot-user-represented-group"
                | "import-watched-groups"
                | "discord-member-confirm"
                | "discord-member-cancel"
                | "discord-kick-confirm"
                | "discord-kick-cancel"
                | "discord-ban-confirm"
                | "discord-ban-cancel"
                | "linkvrc-verify"
        ),
        PermissionType::StringSelect => matches!(
            permission,
            "settings"
                | "select-tags"
                | "select-tags-0"
                | "select-tags-1"
                | "select-tags-2"
                | "select-tags-3"
                | "select-tags-4"
                | "select-tags-search"
                | "watched-remove"
                | "immediate-ban-select-tags"
                | "new-instance-region"
                | "new-instance-access-type"
                | "new-instance-roles"
                | "new-instance-flags"
                | "set-audit-aux-webhooks"
        ),
        PermissionType::ModalSubmit => matches!(
            permission,
            "settings"
                | "pagination-select"
                | "watched-group-set-notes"
                | "watched-entity-set-notes"
                | "vrchat-user-edit-manager-notes"
                | "tag-search"
                | "timed-ban-custom"
                | "immediate-ban-edit-desc"
                | "vrchat-user-ban-multi"
                | "vrchat-user-unban-multi"
                | "new-instance-modal"
                | "edit-desc"
        ),
        PermissionType::EntitySelect => false,
        PermissionType::MessageCommand | PermissionType::UserCommand | PermissionType::Other => {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything here changes something on the strength of the generic gate,
    /// which lets any member through.
    #[test]
    fn forms_and_menus_answer_to_the_command_that_opened_them() {
        for (custom_id, expected) in [
            ("settings:ticketToolAgeVerificationMessage", ("set-ticket-age-verify-message", None)),
            ("settings:vrchat_group_id", ("settings", Some("edit"))),
            ("settings:tts_volume:select", ("settings", Some("edit"))),
            ("settings:tts_voice_name:page:2", ("settings", Some("edit"))),
            ("watched-remove:group", ("watched-group", Some("remove-menu"))),
            ("watched-remove:user", ("watched-user", Some("remove-menu"))),
            ("watched-remove:avatar", ("watched-avatar", Some("remove-menu"))),
            ("watched-group-set-notes:grp_1", ("watched-group", Some("set-notes"))),
            ("watched-entity-set-notes:user:usr_1", ("watched-user", Some("set-notes"))),
            ("watched-entity-set-notes:avatar:avtr_1", ("watched-avatar", Some("set-notes"))),
        ] {
            assert_eq!(owning_command(custom_id), Some(expected), "{custom_id}");
        }
        // These check for themselves, or belong to whoever started them.
        for custom_id in ["vrchat-user-ban:usr_1", "vrchat-user-ban-multi", "discord-member-confirm:1", "linkvrc-verify:usr_1"] {
            assert_eq!(owning_command(custom_id), None, "{custom_id}");
        }
    }

    #[test]
    fn losing_the_role_closes_an_open_form() {
        let dir = tempfile::tempdir().unwrap();
        let permissions = DiscordPermissions::open(dir.path());
        let role = RoleId::new(2);
        permissions
            .set(PermissionType::SlashCommand, PermissionTarget::Role(role), "settings", Some(true))
            .unwrap();
        let (name, subcommand) = owning_command("settings:vrchat_group_id").unwrap();
        let mut member = Member::default();
        member.permissions = Some(Permissions::empty());
        member.roles.push(role);
        assert!(permissions.check_slash(&member, name, None, subcommand));
        member.roles.clear();
        assert!(!permissions.check_slash(&member, name, None, subcommand));
    }

    #[test]
    fn explicit_role_rule_can_delegate_permission_management() {
        let dir = tempfile::tempdir().unwrap();
        let permissions = DiscordPermissions::open(dir.path());
        let role = RoleId::new(2);
        permissions
            .set(
                PermissionType::SlashCommand,
                PermissionTarget::Role(role),
                "celeste-discord-permissions",
                Some(true),
            )
            .unwrap();

        let mut member = Member::default();
        member.roles.push(role);
        member.permissions = Some(Permissions::empty());

        assert!(permissions.check_slash(
            &member,
            "celeste-discord-permissions",
            None,
            Some("set")
        ));
    }

    /// `*` allowed and one command denied used to allow its subcommands, and
    /// two roles that disagree were settled by the order Discord sent them.
    #[test]
    fn everything_but_this_works_and_denials_win_between_roles() {
        let dir = tempfile::tempdir().unwrap();
        let permissions = DiscordPermissions::open(dir.path());
        let (all, less, more) = (RoleId::new(1), RoleId::new(2), RoleId::new(3));
        let rule = |target, name: &str, value| {
            permissions.set(PermissionType::SlashCommand, target, name, Some(value)).unwrap();
        };
        rule(PermissionTarget::Role(all), "*", true);
        rule(PermissionTarget::Role(all), "watched-group", false);
        rule(PermissionTarget::Role(less), "tag", false);
        rule(PermissionTarget::Role(more), "tag", true);
        rule(PermissionTarget::User(UserId::new(9)), "*", false);
        rule(PermissionTarget::User(UserId::new(9)), "tag", true);
        let member = |roles: &[RoleId]| {
            let mut member = Member::default();
            member.permissions = Some(Permissions::empty());
            member.roles.extend(roles);
            member
        };

        let everything = member(&[all]);
        assert!(!permissions.check_slash(&everything, "watched-group", None, Some("import")));
        assert!(permissions.check_slash(&everything, "watched-user", None, Some("import")));
        assert!(permissions.check_slash(&everything, "server-restart", None, None));
        for roles in [[less, more], [more, less]] {
            assert!(!permissions.check_slash(&member(&roles), "tag", None, None));
        }
        assert!(permissions.check_slash(&member(&[more]), "tag", None, None));
        // Handing out permissions takes a rule that names it.
        assert!(!permissions.check_slash(&everything, "celeste-discord-permissions", None, Some("set")));
        rule(PermissionTarget::Role(all), "celeste-discord-permissions", true);
        assert!(permissions.check_slash(&everything, "celeste-discord-permissions", None, Some("set")));

        let mut shut_out = member(&[all, more]);
        shut_out.user.id = UserId::new(9);
        assert!(!permissions.check_slash(&shut_out, "watched-user", None, Some("import")));
        assert!(permissions.check_slash(&shut_out, "tag", None, None));
    }

    /// A rule for `@everyone` was saved, answered with, and never looked at.
    #[test]
    fn a_rule_for_everyone_counts_after_every_other() {
        let dir = tempfile::tempdir().unwrap();
        let permissions = DiscordPermissions::open(dir.path());
        let (everyone, moderators, helpers) = (RoleId::new(555), RoleId::new(1), RoleId::new(2));
        let rule = |target, name: &str, value| {
            permissions.set(PermissionType::SlashCommand, target, name, Some(value)).unwrap();
        };
        let member = |roles: &[RoleId]| {
            let mut member = Member::default();
            member.guild_id = serenity::model::id::GuildId::new(555);
            member.user.id = UserId::new(9);
            member.permissions = Some(Permissions::empty());
            member.roles.extend(roles);
            member
        };
        let may = |member: &Member, name: &str| permissions.check_slash(member, name, None, None);
        assert!(may(&member(&[]), "tag"), "allowed unless somebody says otherwise");
        rule(PermissionTarget::Role(everyone), "tag", false);
        rule(PermissionTarget::Role(everyone), "moderation-log", true);
        rule(PermissionTarget::Role(everyone), "celeste-discord-permissions", true);
        rule(PermissionTarget::Role(moderators), "*", true);
        rule(PermissionTarget::Role(helpers), "tag", true);
        assert!(!may(&member(&[]), "tag") && may(&member(&[]), "moderation-log"));
        assert!(may(&member(&[moderators]), "tag") && may(&member(&[helpers]), "tag"));
        assert!(!may(&member(&[]), "celeste-discord-permissions"));
        assert!(!may(&member(&[moderators]), "celeste-discord-permissions"));
        // Another server's rule is nobody's here.
        let mut elsewhere = member(&[]);
        elsewhere.guild_id = serenity::model::id::GuildId::new(556);
        assert!(may(&elsewhere, "tag"));
        rule(PermissionTarget::Role(everyone), "*", true);
        assert!(may(&member(&[]), "server-restart") && !may(&member(&[]), "celeste-discord-permissions"));

        let listed = |roles: &[RoleId]| permissions.list(PermissionType::SlashCommand, PermissionTarget::User(UserId::new(9)), roles, Some(everyone));
        assert!(!listed(&[])["tag"] && listed(&[helpers])["tag"]);
        rule(PermissionTarget::Role(moderators), "tag", false);
        for roles in [[moderators, helpers], [helpers, moderators]] {
            assert!(!listed(&roles)["tag"] && !may(&member(&roles), "tag"));
        }
    }

    #[test]
    fn java_file_shape_round_trips_user_and_role_rules() {
        let dir = tempfile::tempdir().unwrap();
        let permissions = DiscordPermissions::open(dir.path());
        permissions
            .set(
                PermissionType::Other,
                PermissionTarget::User(UserId::new(1)),
                "groupex-bans-manage",
                Some(true),
            )
            .unwrap();
        permissions
            .set(
                PermissionType::SlashCommand,
                PermissionTarget::Role(RoleId::new(2)),
                "vrchat-user-ban",
                Some(false),
            )
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("discord_perms.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(value["OTHER"]["byUser"]["1"]["groupex-bans-manage"], true);
        assert_eq!(
            value["SLASH_COMMAND"]["byRole"]["2"]["vrchat-user-ban"],
            false
        );
    }

    #[test]
    fn custom_ids_use_only_the_operation_prefix() {
        assert_eq!(operation("vrchat-user-ban:usr_123"), "vrchat-user-ban");
        assert_eq!(operation("plain"), "plain");
    }

    #[test]
    fn authorized_settings_flows_can_submit_their_editor() {
        assert!(default_allowed(PermissionType::ButtonPress, "settings"));
        assert!(default_allowed(PermissionType::StringSelect, "settings"));
        assert!(default_allowed(PermissionType::ModalSubmit, "settings"));
    }

    #[test]
    fn current_discord_member_confirmation_buttons_are_enabled_by_default() {
        assert!(default_allowed(
            PermissionType::ButtonPress,
            "discord-member-confirm"
        ));
        assert!(default_allowed(
            PermissionType::ButtonPress,
            "discord-member-cancel"
        ));
    }

    #[test]
    fn every_generated_audit_tag_page_is_enabled_by_default() {
        for page in 0..5 {
            assert!(default_allowed(
                PermissionType::StringSelect,
                &format!("select-tags-{page}")
            ));
        }
    }
}
