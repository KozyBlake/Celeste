//! Port target: `ScarletVRChat`'s `ApiClient` setup and `login()`/`refresh()`/
//! `auditQuery*` methods, and the calls the rest of Celeste makes.
//!
//! ## Scope decision: no generated API client
//!
//! Java gets full VRChat API coverage for free from `vrchatapi-java`, an
//! OpenAPI-generated client. There's no equivalent in this Rust workspace
//! (generating one is a separate, large undertaking -- the spec covers
//! hundreds of endpoints), so this hand-writes the handful of endpoints
//! Celeste's ported features actually need, growing incrementally rather
//! than attempting full coverage up front.
//!
//! ## Persistent cookie storage
//!
//! `ScarletVRChatCookieJar` keeps the session in the encrypted settings
//! store under `<domain>.cookieStore` (`global.cookieStore` for the primary
//! account) as one `Set-Cookie` line per cookie, and reloads it at startup.
//! That is what makes two-factor a once-per-expiry event rather than
//! once-per-launch: VRChat's `auth` cookie lasts a year, and the
//! `twoFactorAuth` cookie issued after a verified code is what stops VRChat
//! asking again.
//!
//! This client does the same, through the same key and the same line
//! format, so a session established by either build works in the other:
//! see [`VrChatClient::with_cookies`], [`VrChatClient::export_cookies`] and
//! [`client_from_saved_session`]/[`save_session`]. Alt-account jars
//! (`<domain>.cookieStoreAlt`) are not ported, matching the rest of the
//! alt-account support.

use chrono::{DateTime, Utc};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use std::sync::Arc;

use crate::basic_auth::basic_auth_header;
use crate::models::{CurrentUser, PaginatedGroupAuditLogEntryList};
use crate::rate_limit::SendLimited;

/// Encrypted-registry keys for the primary VRChat account, matching
/// `ScarletVRChat`'s own domain (`new ScarletVRChat(this, "global", ...)`
/// in `Scarlet.java`) so a data directory carried over from a Java install
/// round-trips. Shared here (rather than duplicated as string literals in
/// `celeste-ui`'s setup wizard and this module's unattended-login helper)
/// so the two never drift apart.
pub const USERNAME_KEY: &str = "global:username";
pub const PASSWORD_KEY: &str = "global:password";
/// Encrypted Base32 authenticator seed used by Java for unattended TOTP.
/// This is a reusable setup secret, never a six-digit one-time code.
pub const TOTP_SECRET_KEY: &str = "global:totpsecret";

/// Port of `ScarletVRChat`'s `vrchat_group_id` settings key (the "which
/// group does Celeste moderate" config, asked for via
/// `getStringOrRequireInput("vrchat_group_id", ...)` in its constructor).
/// Stored plain (not encrypted) in `settings.json`, matching Java's use of
/// the plain `getString`/`setString` for this key rather than
/// `RegistryStringEncrypted` -- a group id isn't a secret.
pub const GROUP_ID_KEY: &str = "vrchat_group_id";

/// VRChat `GroupPermissions` string values actually used so far, confirmed
/// against `components/schemas/GroupPermissions.yaml` (kebab-case strings,
/// not the Java enum's snake_case variant names — `group_all`'s real wire
/// value is the wildcard `"*"`, not `"group-all"`, which would have been an
/// easy wrong guess).
pub const PERMISSION_ALL: &str = "*";
pub const PERMISSION_GROUP_BANS_MANAGE: &str = "group-bans-manage";
pub const PERMISSION_GROUP_ROLES_ASSIGN: &str = "group-roles-assign";
pub const PERMISSION_GROUP_AUDIT_VIEW: &str = "group-audit-view";
pub const PERMISSION_GROUP_MEMBERS_VIEWALL: &str = "group-members-viewall";
pub const PERMISSION_GROUP_INVITES_MANAGE: &str = "group-invites-manage";
pub const PERMISSION_GROUP_ANNOUNCEMENT_MANAGE: &str = "group-announcement-manage";
pub const PERMISSION_GROUP_INSTANCE_MANAGE: &str = "group-instance-manage";
pub const PERMISSION_GROUP_INSTANCE_PUBLIC_CREATE: &str = "group-instance-public-create";
pub const PERMISSION_GROUP_INSTANCE_PLUS_CREATE: &str = "group-instance-plus-create";
pub const PERMISSION_GROUP_INSTANCE_OPEN_CREATE: &str = "group-instance-open-create";
pub const PERMISSION_GROUP_INSTANCE_RESTRICTED_CREATE: &str = "group-instance-restricted-create";
pub const PERMISSION_GROUP_INSTANCE_AGE_GATED_CREATE: &str = "group-instance-age-gated-create";
pub const PERMISSION_GROUP_INSTANCE_MODERATE: &str = "group-instance-moderate";

/// An error answer as shown in the log and in Discord. During an outage
/// VRChat sends a whole web page, which filled a message and the log with it
/// at every try.
fn short_answer(body: &str) -> String {
    let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if body.is_empty() {
        return "no further details".to_string();
    }
    if body.starts_with('<') {
        return "a web page instead of an answer".to_string();
    }
    celeste_core::misc_utils::maybe_ellipsis(300, &body)
}

#[derive(Debug, thiserror::Error)]
pub enum VrChatError {
    #[error("HTTP request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("VRChat API returned HTTP {status}: {}", short_answer(body))]
    Api { status: StatusCode, body: String },
    #[error("unexpected response shape: {0}")]
    UnexpectedShape(String),
    /// A request refused before it was sent, because an id in it would
    /// have changed which address it went to.
    #[error("refused an unsafe id: {0}")]
    UnsafeId(String),
}

/// Why `path` can't be sent as it is, or `None` when it is safe. A safe
/// path has no `.` or `..` segment, no empty segment after the first, and
/// none of the characters that could add a query, a fragment, an encoded
/// character or a second kind of slash.
fn unsafe_path_reason(path: &str) -> Option<&'static str> {
    if !path.starts_with('/') {
        return Some("a path that does not start with /");
    }
    if let Some(c) = path.chars().find(|c| matches!(c, '?' | '#' | '%' | '\\') || c.is_whitespace() || c.is_control()) {
        return Some(match c {
            '?' => "a ? (query)",
            '#' => "a # (fragment)",
            '%' => "an encoded character",
            '\\' => "a backslash",
            _ => "a space or control character",
        });
    }
    for segment in path[1..].split('/') {
        if segment.is_empty() {
            return Some("an empty path segment");
        }
        if segment == "." || segment == ".." {
            return Some("a . or .. segment");
        }
    }
    None
}

impl VrChatError {
    /// Session probes only treat an explicit 401 as an authentication
    /// verdict. Rate limits, server errors, malformed responses and network
    /// failures are inconclusive and must not discard a usable cookie jar.
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, VrChatError::Api { status, .. } if *status == StatusCode::UNAUTHORIZED)
    }
}

#[derive(Debug, Clone)]
pub enum LoginOutcome {
    LoggedIn(CurrentUser),
    RequiresTwoFactor(Vec<String>),
}

/// The optional filters VRChat's `getGroupAuditLogs` accepts.
///
/// Gathered into one value rather than passed as five positional arguments:
/// three of them are `Option<&str>`, so the compiler cannot tell them apart,
/// and the call sites read as a row of bare `None`s whose meaning depends on
/// counting commas. `GroupAuditLogFilter::between(..).of_types(..)` says
/// which filter is which.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GroupAuditLogFilter<'a> {
    pub start_date: Option<DateTime<Utc>>,
    pub end_date: Option<DateTime<Utc>>,
    /// Comma-separated ids, passed through unchanged because the API accepts
    /// several values in one parameter.
    pub actor_ids: Option<&'a str>,
    /// Comma-separated audit event types, same convention as `actor_ids`.
    pub event_types: Option<&'a str>,
    /// Comma-separated ids of what was acted upon, same convention.
    pub target_ids: Option<&'a str>,
}

impl<'a> GroupAuditLogFilter<'a> {
    /// Everything inside a time window, which is what every caller starts
    /// from. `Default::default()` is the unfiltered whole log.
    #[must_use]
    pub fn between(start_date: DateTime<Utc>, end_date: DateTime<Utc>) -> Self {
        Self {
            start_date: Some(start_date),
            end_date: Some(end_date),
            ..Self::default()
        }
    }

    /// Narrow to entries performed by `actor_ids` (comma-separated).
    #[must_use]
    pub fn by_actors(mut self, actor_ids: &'a str) -> Self {
        self.actor_ids = Some(actor_ids);
        self
    }

    /// Narrow to entries of `event_types` (comma-separated).
    #[must_use]
    pub fn of_types(mut self, event_types: &'a str) -> Self {
        self.event_types = Some(event_types);
        self
    }

    /// Narrow to entries acting on `target_ids` (comma-separated).
    #[must_use]
    pub fn about_targets(mut self, target_ids: &'a str) -> Self {
        self.target_ids = Some(target_ids);
        self
    }
}

/// The body of `createGroupPost`.
///
/// A struct rather than six positional arguments because `title`, `text` and
/// `visibility` are all `&str`: swapping two of them at a call site compiles
/// cleanly and posts the wrong thing to a group.
#[derive(Debug, Clone, Copy)]
pub struct NewGroupPost<'a> {
    pub title: &'a str,
    pub text: &'a str,
    pub visibility: &'a str,
    pub send_notification: bool,
    pub image_id: Option<&'a str>,
    pub role_id: Option<&'a str>,
}

/// How long one VRChat request may take to connect, and to finish.
const REQUEST_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

pub struct VrChatClient {
    http: Client,
    base_url: String,
    /// The per-entity JSON caches `ScarletVRChat` keeps (`cachedUsers`,
    /// `cachedGroups`, ...). `None` means "no caching at all": every lookup
    /// fetches and nothing is recorded, which is what the wiremock tests
    /// want and what a client built before the data directory is known
    /// gets. See [`crate::entity_cache`] and
    /// [`VrChatClient::with_entity_caches`].
    caches: Option<Arc<crate::entity_cache::EntityCaches>>,
    /// Java puts a single token bucket in the okhttp interceptor chain so
    /// every VRChat call passes through it (`ScarletVRChat.java:273-284`).
    /// reqwest has no interceptor chain, so each request opts in via
    /// `send_limited`; the sweep below routes all of them.
    limiter: Arc<crate::rate_limit::VrcRateLimiter>,
    /// The live cookie jar, kept so the session (VRChat's `auth` cookie and
    /// the `twoFactorAuth` cookie that follows a verified code) can be saved
    /// and restored across restarts — see [`VrChatClient::export_cookies`].
    cookies: Arc<reqwest_cookie_store::CookieStoreMutex>,
}

impl VrChatClient {
    /// Builds a client against VRChat's canonical API host.
    ///
    /// `api.vrchat.com` redirects to `api.vrchat.cloud`. Because that is a
    /// cross-host redirect, reqwest correctly removes the sensitive
    /// `Authorization` header before following it, causing credential logins
    /// to fail with `401 Missing Credentials`. Start on the canonical host so
    /// the Basic Auth header reaches `/auth/user` intact. This also matches the
    /// Java client's use of `Scarlet.API_BASE_2`.
    pub fn new() -> Result<Self, VrChatError> {
        Self::with_base_url(&celeste_core::identity::api_base(
            celeste_core::identity::API_HOST_2,
        ))
    }

    /// [`VrChatClient::new`] with a restored cookie jar.
    pub fn with_cookies(saved_cookies: Option<&str>) -> Result<Self, VrChatError> {
        Self::with_base_url_and_cookies(
            &celeste_core::identity::api_base(celeste_core::identity::API_HOST_2),
            saved_cookies,
        )
    }

    /// Builds a client against an arbitrary base URL — used to point at a
    /// local mock server in tests.
    pub fn with_base_url(base_url: &str) -> Result<Self, VrChatError> {
        Self::with_base_url_and_cookies(base_url, None)
    }

    /// Builds a client whose cookie jar starts from `saved_cookies`, in the
    /// `Set-Cookie`-per-line format [`VrChatClient::export_cookies`]
    /// produces — the same format Java's `ScarletVRChatCookieJar` keeps in
    /// the encrypted store under `global.cookieStore`, so a session
    /// established by either build is usable by the other.
    ///
    /// Restoring the jar is what makes two-factor a once-per-expiry event
    /// rather than a once-per-launch one: VRChat's `auth` cookie is good for
    /// a year, and the `twoFactorAuth` cookie it issues after a verified
    /// code is what tells VRChat not to ask again.
    pub fn with_base_url_and_cookies(
        base_url: &str,
        saved_cookies: Option<&str>,
    ) -> Result<Self, VrChatError> {
        let base_url = base_url.trim_end_matches('/').to_string();
        let mut store = reqwest_cookie_store::CookieStore::new(None);
        if let Some(saved) = saved_cookies {
            if let Ok(url) = reqwest::Url::parse(&base_url) {
                for line in saved.lines().map(str::trim).filter(|line| !line.is_empty()) {
                    if let Err(err) = store.parse(line, &url) {
                        tracing::debug!("Ignoring unparseable saved cookie: {err}");
                    }
                }
            }
        }
        let cookies = Arc::new(reqwest_cookie_store::CookieStoreMutex::new(store));
        let http = Client::builder()
            .cookie_provider(cookies.clone())
            .user_agent(celeste_core::identity::user_agent())
            // reqwest waits for ever by default. The log listener and the
            // audit poller each make their requests one at a time, so a
            // single connection that stopped answering -- a dropped route,
            // a server that accepted and then went quiet -- froze join
            // checks or audit polling for the rest of the run, with no
            // error to log because nothing had failed yet. Every request
            // here is a small JSON exchange; these are generous for that
            // and turn a hang into a failed lookup that gets retried.
            .connect_timeout(REQUEST_CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(VrChatClient {
            http,
            base_url,
            // Java's caches are a static shared by every `ScarletVRChat`,
            // so a client picks them up rather than being handed them.
            caches: crate::entity_cache::shared(),
            limiter: Arc::new(crate::rate_limit::VrcRateLimiter::default()),
            cookies,
        })
    }

    /// Attaches Java's on-disk entity caches, rooted at `caches_root`
    /// (`<data dir>/caches`, matching `new File(Scarlet.dir, "caches")`).
    /// Without this the client always fetches, so the application calls it
    /// once the data directory is resolved.
    pub fn with_entity_caches(mut self, caches_root: &std::path::Path) -> Self {
        self.caches = Some(Arc::new(crate::entity_cache::EntityCaches::new(
            caches_root,
        )));
        self
    }

    /// Whether entity caching is active, for the status line and tests.
    pub fn has_entity_caches(&self) -> bool {
        self.caches.is_some()
    }

    /// The current session as `Set-Cookie` lines, one per cookie, for
    /// persisting. Expired cookies are dropped, matching Java's
    /// `removeStale` on save.
    pub fn export_cookies(&self) -> String {
        let store = self.cookies.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = String::new();
        for cookie in store.iter_unexpired() {
            // `cookie.to_string()` on a `cookie_store` cookie renders the
            // `name=value; Attr=...` Set-Cookie form Java's okhttp
            // `Cookie.toString()` also produces.
            out.push_str(&cookie.to_string());
            out.push('\n');
        }
        out
    }

    /// Whether the jar currently holds VRChat's session cookie at all. A
    /// client with no `auth` cookie can skip straight to a credential login
    /// instead of making a doomed request.
    pub fn has_session_cookie(&self) -> bool {
        let store = self.cookies.lock().unwrap_or_else(|e| e.into_inner());
        let has_auth = store.iter_unexpired().any(|cookie| cookie.name() == "auth");
        has_auth
    }

    /// The full address for an API path, refused when the path could
    /// reach somewhere other than where it says.
    ///
    /// Paths are built by pasting ids into them, and ids come from places
    /// Celeste doesn't control: the VRChat log (which a world can write
    /// to), avatar search providers, and what moderators type or paste.
    /// The HTTP library resolves `..` in an address before sending it, so
    /// an "id" like `usr_x/../..` turned an unban's `DELETE
    /// /groups/{group}/bans/{id}` into a `DELETE` on another endpoint.
    /// Every request goes through here, so this is the one place that can
    /// guarantee no id ever leaves its slot in the path.
    fn url(&self, path: &str) -> Result<String, VrChatError> {
        if let Some(reason) = unsafe_path_reason(path) {
            return Err(VrChatError::UnsafeId(format!("{reason} in `{path}`")));
        }
        Ok(format!("{}{}", self.base_url, path))
    }

    /// Port of the Basic-Auth branch of `ScarletVRChat.login()`: calls
    /// `GET /auth/user` with VRChat's non-standard Basic Auth encoding
    /// (see `basic_auth`), and distinguishes "logged in" from "needs 2FA"
    /// by inspecting the response shape (a `requiresTwoFactorAuth` array vs
    /// a full user object), same as the Java version's `data.has("id")`
    /// check.
    pub async fn login_with_credentials(
        &self,
        username: &str,
        password: &str,
    ) -> Result<LoginOutcome, VrChatError> {
        let response = self
            .http
            .get(self.url("/auth/user")?)
            .header("Authorization", basic_auth_header(username, password))
            .send_limited(&self.limiter)
            .await?;
        self.parse_login_response(response).await
    }

    /// Re-checks the current (cookie-based) session, matching
    /// `AuthenticationApi.getCurrentUser` used after `verifyAuthToken`.
    pub async fn get_current_user(&self) -> Result<CurrentUser, VrChatError> {
        let response = self
            .http
            .get(self.url("/auth/user")?)
            .send_limited(&self.limiter)
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(VrChatError::Api { status, body });
        }
        serde_json::from_str(&body).map_err(|e| VrChatError::UnexpectedShape(e.to_string()))
    }

    /// Port of `AuthenticationApi.logout()` used by Java's CLI `logout`
    /// command. VRChat invalidates the current cookie-backed session.
    pub async fn logout(&self) -> Result<(), VrChatError> {
        let response = self
            .http
            .put(self.url("/logout")?)
            .send_limited(&self.limiter)
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(VrChatError::Api { status, body });
        }
        Ok(())
    }

    /// Returns VRChat's clock, used for TOTP generation so a machine with a
    /// slightly incorrect local clock can still sign in (matching Java's
    /// `MiscellaneousApi.getSystemTime()`).
    pub async fn get_server_time(&self) -> Result<DateTime<Utc>, VrChatError> {
        let response = self
            .http
            .get(self.url("/time")?)
            .send_limited(&self.limiter)
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(VrChatError::Api { status, body });
        }
        let timestamp: String = serde_json::from_str(&body)
            .map_err(|error| VrChatError::UnexpectedShape(error.to_string()))?;
        DateTime::parse_from_rfc3339(&timestamp)
            .map(|time| time.with_timezone(&Utc))
            .map_err(|error| VrChatError::UnexpectedShape(error.to_string()))
    }

    async fn parse_login_response(
        &self,
        response: reqwest::Response,
    ) -> Result<LoginOutcome, VrChatError> {
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(VrChatError::Api { status, body });
        }
        let value: Value =
            serde_json::from_str(&body).map_err(|e| VrChatError::UnexpectedShape(e.to_string()))?;
        if let Some(methods) = value
            .get("requiresTwoFactorAuth")
            .and_then(|v| v.as_array())
        {
            let methods: Vec<String> = methods
                .iter()
                .filter_map(|m| m.as_str().map(str::to_string))
                .collect();
            // A successful CurrentUser response carries this field too,
            // normally as an empty array. Presence alone is therefore not
            // a challenge: only one or more named verification methods mean
            // login has stopped for a code.
            if !methods.is_empty() {
                return Ok(LoginOutcome::RequiresTwoFactor(methods));
            }
        }
        let user: CurrentUser = crate::tolerant::read_value(value)
            .map_err(|e| VrChatError::UnexpectedShape(e.to_string()))?;
        Ok(LoginOutcome::LoggedIn(user))
    }

    /// Port of the TOTP branch of `login()`/`loginAlt()`: `POST
    /// /auth/twofactorauth/totp/verify`, returning whether the code was
    /// accepted (`getVerified()` in Java).
    pub async fn verify_totp(&self, code: &str) -> Result<bool, VrChatError> {
        let response = self
            .http
            .post(self.url("/auth/twofactorauth/totp/verify")?)
            .json(&serde_json::json!({ "code": code }))
            .send_limited(&self.limiter)
            .await?;
        Self::parse_two_factor_response(response).await
    }

    /// Port of the email-OTP branch of `login()`/`loginAlt()`: `POST
    /// /auth/twofactorauth/emailotp/verify`, returning whether the emailed
    /// code was accepted.
    pub async fn verify_email_otp(&self, code: &str) -> Result<bool, VrChatError> {
        let response = self
            .http
            .post(self.url("/auth/twofactorauth/emailotp/verify")?)
            .json(&serde_json::json!({ "code": code }))
            .send_limited(&self.limiter)
            .await?;
        Self::parse_two_factor_response(response).await
    }

    async fn parse_two_factor_response(response: reqwest::Response) -> Result<bool, VrChatError> {
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(VrChatError::Api { status, body });
        }
        let value: Value =
            serde_json::from_str(&body).map_err(|e| VrChatError::UnexpectedShape(e.to_string()))?;
        Ok(value
            .get("verified")
            .and_then(|v| v.as_bool())
            .unwrap_or(false))
    }

    /// Port of `getGroupAuditLogsRaw`/one page of `auditQuery`: `GET
    /// /groups/{groupId}/auditLogs`.
    pub async fn get_group_audit_logs(
        &self,
        group_id: &str,
        n: u32,
        offset: u32,
    ) -> Result<PaginatedGroupAuditLogEntryList, VrChatError> {
        self.get_group_audit_logs_filtered(group_id, n, offset, &GroupAuditLogFilter::default())
            .await
    }

    /// Filtered one-page form of `getGroupAuditLogs`, using the same query
    /// names as VRChat's generated Java client. Comma-separated id/type
    /// filters are passed through unchanged because the API accepts multiple
    /// values in one parameter.
    pub async fn get_group_audit_logs_filtered(
        &self,
        group_id: &str,
        n: u32,
        offset: u32,
        filter: &GroupAuditLogFilter<'_>,
    ) -> Result<PaginatedGroupAuditLogEntryList, VrChatError> {
        let mut query = vec![("n", n.to_string()), ("offset", offset.to_string())];
        if let Some(start_date) = filter.start_date {
            query.push(("startDate", start_date.to_rfc3339()));
        }
        if let Some(end_date) = filter.end_date {
            query.push(("endDate", end_date.to_rfc3339()));
        }
        if let Some(actor_ids) = filter.actor_ids.filter(|value| !value.trim().is_empty()) {
            query.push(("actorIds", actor_ids.to_string()));
        }
        if let Some(event_types) = filter.event_types.filter(|value| !value.trim().is_empty()) {
            query.push(("eventTypes", event_types.to_string()));
        }
        if let Some(target_ids) = filter.target_ids.filter(|value| !value.trim().is_empty()) {
            query.push(("targetIds", target_ids.to_string()));
        }
        let response = self
            .http
            .get(self.url(&format!("/groups/{group_id}/auditLogs"))?)
            .query(&query)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// The time by VRChat's clock, or by this computer's until VRChat has
    /// answered anything. A ban's end has to be measured by the clock its
    /// start is.
    pub fn now(&self) -> chrono::DateTime<chrono::Utc> {
        self.limiter.server_now()
    }

    /// Port of Java's `auditQuery`: fetches every page and returns entries
    /// oldest-to-newest, which is the ordering its history commands expect.
    pub async fn query_group_audit_logs(
        &self,
        group_id: &str,
        filter: &GroupAuditLogFilter<'_>,
    ) -> Result<Vec<crate::models::GroupAuditLogEntry>, VrChatError> {
        const PAGE_SIZE: u32 = 100;
        let mut offset = 0;
        let mut seen = std::collections::HashSet::new();
        let mut entries = Vec::new();
        loop {
            let page = self
                .get_group_audit_logs_filtered(group_id, PAGE_SIZE, offset, filter)
                .await?;
            // A page with nothing new ends the walk whatever `hasNext`
            // claims, or leaves out: asking again could only loop, at the
            // rate limiter's full ten requests a second. Something new in the
            // log moves the rest along, and the next page then starts with
            // what the last one ended with.
            let before = entries.len();
            entries.extend(page.results.into_iter().filter(|entry| seen.insert(entry.id.clone())));
            if page.has_next == Some(false) || entries.len() == before {
                break;
            }
            offset = offset.saturating_add(PAGE_SIZE);
        }
        entries.sort_by_key(|entry| entry.created_at);
        Ok(entries)
    }

    /// Count-only counterpart to Java's `auditQueryCount`.
    pub async fn count_group_audit_logs(
        &self,
        group_id: &str,
        filter: &GroupAuditLogFilter<'_>,
    ) -> Result<i64, VrChatError> {
        let page = self.get_group_audit_logs_filtered(group_id, 0, 0, filter).await?;
        page.total_count.ok_or_else(|| VrChatError::UnexpectedShape("the audit log came without a count".to_string()))
    }

    /// `GET /groups/{groupId}/auditLogTypes`, the list of audit event
    /// identifiers currently present in the group.
    pub async fn get_group_audit_log_entry_types(
        &self,
        group_id: &str,
    ) -> Result<Vec<String>, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/groups/{group_id}/auditLogTypes"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `getUser(String userId)`, i.e. `getUser(userId,
    /// Long.MAX_VALUE)`: no cached entry is ever new enough, so this always
    /// fetches — but it still short-circuits on a known 404 and still
    /// records the result, exactly as Java does.
    pub async fn get_user(&self, user_id: &str) -> Result<crate::models::User, VrChatError> {
        self.get_user_cached(user_id, crate::entity_cache::ALWAYS_FETCH)
            .await
    }

    /// Port of `getUser(String userId, long minEpoch)`. Call sites that
    /// tolerate stale data (autocomplete, list rendering) pass
    /// [`ALWAYS_PREFER_CACHED`](crate::entity_cache::ALWAYS_PREFER_CACHED)
    /// and then cost nothing after the first fetch.
    pub async fn get_user_cached(
        &self,
        user_id: &str,
        min_epoch: i64,
    ) -> Result<crate::models::User, VrChatError> {
        let cache = self.caches.as_ref().map(|caches| &caches.users);
        match crate::entity_cache::decide(cache, user_id, min_epoch) {
            crate::entity_cache::CacheDecision::Hit(user) => return Ok(user),
            crate::entity_cache::CacheDecision::Known404 => {
                return Err(Self::known_404("user", user_id))
            }
            crate::entity_cache::CacheDecision::Miss => {}
        }
        let result = async {
            let response = self
                .http
                .get(self.url(&format!("/users/{user_id}"))?)
                .send_limited(&self.limiter)
                .await?;
            Self::parse_response(response).await
        }
        .await;
        crate::entity_cache::record(cache, user_id, &result);
        result
    }

    /// The error a known-404 short-circuit produces. Java returns `null`
    /// here; the port's getters are `Result`, and every caller already
    /// treats an error as "no such entity", so this keeps the shape without
    /// making every call site handle a third case.
    fn known_404(kind: &str, id: &str) -> VrChatError {
        VrChatError::Api {
            status: StatusCode::NOT_FOUND,
            body: format!("{kind} `{id}` is in the known-404 cache"),
        }
    }

    /// Fetches the public-profile shape that carries `bio` in current API
    /// versions (it is no longer present on the ordinary User response).
    pub async fn get_public_profile(
        &self,
        user_id: &str,
    ) -> Result<crate::models::PublicProfile, VrChatError> {
        self.get_public_profile_cached(user_id, crate::entity_cache::ALWAYS_FETCH)
            .await
    }

    /// Port of `getPublicProfile(String userId, long minEpoch)`
    /// (`cachedPublicProfiles`, kind `pubprof`).
    pub async fn get_public_profile_cached(
        &self,
        user_id: &str,
        min_epoch: i64,
    ) -> Result<crate::models::PublicProfile, VrChatError> {
        let cache = self.caches.as_ref().map(|caches| &caches.public_profiles);
        match crate::entity_cache::decide(cache, user_id, min_epoch) {
            crate::entity_cache::CacheDecision::Hit(profile) => return Ok(profile),
            crate::entity_cache::CacheDecision::Known404 => {
                return Err(Self::known_404("public profile for", user_id))
            }
            crate::entity_cache::CacheDecision::Miss => {}
        }
        let result = async {
            let response = self
                .http
                .get(self.url(&format!("/profile/{user_id}"))?)
                .query(&[("asSelf", "false"), ("withGroupsAndWorlds", "false")])
                .send_limited(&self.limiter)
                .await?;
            Self::parse_response(response).await
        }
        .await;
        crate::entity_cache::record(cache, user_id, &result);
        result
    }

    /// Port of `getUserGroups(String userId)`: `GET /users/{userId}/groups`.
    ///
    /// The watched-group join check runs against this. VRChat only returns
    /// groups whose membership the *requesting* account is allowed to see,
    /// so a hidden membership legitimately comes back absent — the check
    /// treats that as "not in a watched group" rather than retrying, which
    /// is what Java does too.
    pub async fn get_user_groups(
        &self,
        user_id: &str,
    ) -> Result<Vec<crate::models::LimitedUserGroup>, VrChatError> {
        self.get_user_groups_cached(user_id, crate::entity_cache::ALWAYS_FETCH)
            .await
    }

    /// Port of `getUserGroups(String userId, long minEpoch)` (`cachedUserGroups`,
    /// kind `gmem`).
    pub async fn get_user_groups_cached(
        &self,
        user_id: &str,
        min_epoch: i64,
    ) -> Result<Vec<crate::models::LimitedUserGroup>, VrChatError> {
        let cache = self.caches.as_ref().map(|caches| &caches.user_groups);
        match crate::entity_cache::decide(cache, user_id, min_epoch) {
            crate::entity_cache::CacheDecision::Hit(groups) => return Ok(groups),
            crate::entity_cache::CacheDecision::Known404 => {
                return Err(Self::known_404("user groups for", user_id))
            }
            crate::entity_cache::CacheDecision::Miss => {}
        }
        let result = async {
            let response = self
                .http
                .get(self.url(&format!("/users/{user_id}/groups"))?)
                .send_limited(&self.limiter)
                .await?;
            // One that can't be read stays in the list, without an id, so
            // that whoever asks can tell something is missing.
            let groups: Vec<Value> = Self::parse_response(response).await?;
            Ok(groups.into_iter().map(|group| crate::tolerant::read_value(group).unwrap_or_default()).collect())
        }
        .await;
        crate::entity_cache::record(cache, user_id, &result);
        result
    }

    /// Captures the unabridged user JSON used by moderation audit snapshots.
    /// Unlike [`Self::get_user`], this deliberately does not deserialize into
    /// the port's reduced `User` model: snapshots are historical records and
    /// must retain fields that Celeste does not otherwise inspect.
    pub async fn get_user_snapshot(&self, user_id: &str) -> Result<Value, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/users/{user_id}"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Captures the unabridged group-membership array for an audit target.
    pub async fn get_user_groups_snapshot(&self, user_id: &str) -> Result<Value, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/users/{user_id}/groups"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Captures the group represented by an audit target, if any. The API
    /// returns JSON `null` when the user is not representing a group; keeping
    /// that value distinguishes a successful snapshot from a failed request.
    pub async fn get_user_represented_group_snapshot(
        &self,
        user_id: &str,
    ) -> Result<Value, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/users/{user_id}/groups/represented"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `getModelFile(String fileId)`: `GET /file/{fileId}`.
    pub async fn get_file(&self, file_id: &str) -> Result<crate::models::ModelFile, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/file/{file_id}"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `getFileAnalysis(VersionedFile)`: `GET
    /// /analysis/{fileId}/{version}`, with Java's two qualifier variants
    /// (`/security`, `/standard`). Anything else falls through to the plain
    /// endpoint, exactly as Java's `if/else if/else` does.
    ///
    /// This is where an avatar's performance rating comes from — the rating
    /// VRChat itself shows on a nameplate.
    pub async fn get_file_analysis(
        &self,
        file: &celeste_core::versioned_file::VersionedFile,
    ) -> Result<crate::models::FileAnalysis, VrChatError> {
        let path = match file.qualifier.as_str() {
            "security" => format!("/analysis/{}/{}/security", file.id, file.version),
            "standard" => format!("/analysis/{}/{}/standard", file.id, file.version),
            _ => format!("/analysis/{}/{}", file.id, file.version),
        };
        let response = self
            .http
            .get(self.url(&path)?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    // ---- groups (moderation surface) ----
    //
    // Every endpoint below has its exact path, method, and request/response
    // shape confirmed against the community-maintained OpenAPI spec
    // (github.com/vrchatapi/specification) rather than guessed -- VRChat's
    // API has no official documentation, and getting these wrong silently
    // (a mismatched field name deserializing to `None`/default instead of
    // erroring) would be a much worse failure mode than not having the
    // endpoint at all.

    /// Port of `getGroup(String groupId, Boolean includeRoles)`: `GET
    /// /groups/{groupId}[?includeRoles=true]`.
    pub async fn get_group(
        &self,
        group_id: &str,
        include_roles: bool,
    ) -> Result<crate::models::Group, VrChatError> {
        self.get_group_cached(group_id, include_roles, crate::entity_cache::ALWAYS_FETCH)
            .await
    }

    /// Java keeps the configured group's owner in `ScarletVRChat.groupOwnerId`,
    /// filled from `group.getOwnerId()` when the group is resolved at startup
    /// (`ScarletVRChat.java:1284`). Resolving it on demand through the day-old
    /// group cache costs nothing after the first call and avoids a startup
    /// ordering dependency.
    pub async fn group_owner_id(&self, group_id: &str) -> Option<String> {
        self.get_group_cached(group_id, false, crate::entity_cache::within_1_day())
            .await
            .ok()
            .and_then(|group| group.owner_id)
    }

    /// The names of a user, a group and an avatar if already known, without
    /// asking VRChat. For autocomplete, where Discord waits three seconds
    /// and a long list can't be looked up in time. `Some(None)` is one VRChat
    /// has already said doesn't exist.
    pub fn known_user_name(&self, id: &str) -> Option<Option<String>> {
        let cache = self.caches.as_ref().map(|caches| &caches.users);
        match crate::entity_cache::decide(cache, id, crate::entity_cache::ALWAYS_PREFER_CACHED) {
            crate::entity_cache::CacheDecision::Hit(user) => Some(user.display_name),
            crate::entity_cache::CacheDecision::Known404 => Some(None),
            crate::entity_cache::CacheDecision::Miss => None,
        }
    }

    pub fn known_group_name(&self, id: &str) -> Option<Option<String>> {
        let cache = self.caches.as_ref().map(|caches| &caches.groups);
        match crate::entity_cache::decide(cache, id, crate::entity_cache::ALWAYS_PREFER_CACHED) {
            crate::entity_cache::CacheDecision::Hit(group) => Some(Some(group.name)),
            crate::entity_cache::CacheDecision::Known404 => Some(None),
            crate::entity_cache::CacheDecision::Miss => None,
        }
    }

    pub fn known_avatar_name(&self, id: &str) -> Option<Option<String>> {
        let cache = self.caches.as_ref().map(|caches| &caches.avatars);
        match crate::entity_cache::decide(cache, id, crate::entity_cache::ALWAYS_PREFER_CACHED) {
            crate::entity_cache::CacheDecision::Hit(avatar) => Some(Some(avatar.name)),
            crate::entity_cache::CacheDecision::Known404 => Some(None),
            crate::entity_cache::CacheDecision::Miss => None,
        }
    }

    /// Port of `getGroup(String groupId, Boolean includeRoles, long minEpoch)`.
    ///
    /// Note that Java caches by group id alone, ignoring `includeRoles`, so
    /// a cache hit populated without roles satisfies a later call that asked
    /// for them. That is Java's behaviour and callers already tolerate an
    /// absent role list, so it is reproduced rather than "fixed".
    pub async fn get_group_cached(
        &self,
        group_id: &str,
        include_roles: bool,
        min_epoch: i64,
    ) -> Result<crate::models::Group, VrChatError> {
        let cache = self.caches.as_ref().map(|caches| &caches.groups);
        match crate::entity_cache::decide(cache, group_id, min_epoch) {
            crate::entity_cache::CacheDecision::Hit(group) => return Ok(group),
            crate::entity_cache::CacheDecision::Known404 => {
                return Err(Self::known_404("group", group_id))
            }
            crate::entity_cache::CacheDecision::Miss => {}
        }
        let result = async {
            let mut request = self.http.get(self.url(&format!("/groups/{group_id}"))?);
            if include_roles {
                request = request.query(&[("includeRoles", "true")]);
            }
            Self::parse_response(request.send_limited(&self.limiter).await?).await
        }
        .await;
        crate::entity_cache::record(cache, group_id, &result);
        result
    }

    /// Port of `getGroupRoles(String groupId)`: `GET /groups/{groupId}/roles`.
    pub async fn get_group_roles(
        &self,
        group_id: &str,
    ) -> Result<Vec<crate::models::GroupRole>, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/groups/{group_id}/roles"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `getGroupBans(String groupId, int limit)`: `GET
    /// /groups/{groupId}/bans`.
    pub async fn get_group_bans(
        &self,
        group_id: &str,
        n: u32,
        offset: u32,
    ) -> Result<Vec<crate::models::GroupMember>, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/groups/{group_id}/bans"))?)
            .query(&[("n", n.to_string()), ("offset", offset.to_string())])
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `getGroupInvites`: `GET /groups/{groupId}/invites`. Unlike
    /// Java's version, this fetches a single page rather than looping with
    /// a 250ms sleep between pages up to some overall `limit` -- matching
    /// the same one-page-per-call shape already used for
    /// `get_group_bans`/`search_group_members` elsewhere in this client.
    pub async fn get_group_invites(
        &self,
        group_id: &str,
        n: u32,
        offset: u32,
    ) -> Result<Vec<crate::models::GroupMember>, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/groups/{group_id}/invites"))?)
            .query(&[("n", n.to_string()), ("offset", offset.to_string())])
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `createGroupInvite`.
    pub async fn create_group_invite(
        &self,
        group_id: &str,
        user_id: &str,
        confirm_override_block: bool,
    ) -> Result<(), VrChatError> {
        let response = self
            .http
            .post(self.url(&format!("/groups/{group_id}/invites"))?)
            .json(&serde_json::json!({
                "userId": user_id,
                "confirmOverrideBlock": confirm_override_block
            }))
            .send_limited(&self.limiter)
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(VrChatError::Api { status, body })
        }
    }

    /// Port of `getGroupJoinRequests`: `GET /groups/{groupId}/requests`.
    pub async fn get_group_join_requests(
        &self,
        group_id: &str,
        blocked: bool,
        n: u32,
        offset: u32,
    ) -> Result<Vec<crate::models::GroupMember>, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/groups/{group_id}/requests"))?)
            .query(&[
                ("n", n.to_string()),
                ("offset", offset.to_string()),
                ("blocked", blocked.to_string()),
            ])
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// `PUT /groups/{groupId}/requests/{userId}` from the community OpenAPI
    /// `respondGroupJoinRequest` operation.
    pub async fn respond_group_join_request(
        &self,
        group_id: &str,
        user_id: &str,
        action: &str,
        block: Option<bool>,
    ) -> Result<(), VrChatError> {
        let mut body = serde_json::json!({ "action": action });
        if let Some(block) = block {
            body["block"] = serde_json::json!(block);
        }
        let response = self
            .http
            .put(self.url(&format!("/groups/{group_id}/requests/{user_id}"))?)
            .json(&body)
            .send_limited(&self.limiter)
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(VrChatError::Api { status, body })
        }
    }

    /// Port of `banFromGroup(String targetUserId)`: `POST
    /// /groups/{groupId}/bans` with `{"userId": ...}`.
    pub async fn ban_from_group(
        &self,
        group_id: &str,
        user_id: &str,
    ) -> Result<crate::models::GroupMember, VrChatError> {
        let response = self
            .http
            .post(self.url(&format!("/groups/{group_id}/bans"))?)
            .json(&serde_json::json!({ "userId": user_id }))
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `unbanFromGroup(String targetUserId)`: `DELETE
    /// /groups/{groupId}/bans/{userId}`.
    pub async fn unban_from_group(
        &self,
        group_id: &str,
        user_id: &str,
    ) -> Result<crate::models::GroupMember, VrChatError> {
        let response = self
            .http
            .delete(self.url(&format!("/groups/{group_id}/bans/{user_id}"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `getGroupMembership(String groupId, String targetUserId)`:
    /// `GET /groups/{groupId}/members/{userId}`. Returns `Ok(None)` (not an
    /// error) when the response body is JSON `null`, matching the spec's
    /// documented "returns a GroupMember, or null when not a member".
    pub async fn get_group_member(
        &self,
        group_id: &str,
        user_id: &str,
    ) -> Result<Option<crate::models::GroupMember>, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/groups/{group_id}/members/{user_id}"))?)
            .send_limited(&self.limiter)
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(VrChatError::Api { status, body });
        }
        let value: Value =
            serde_json::from_str(&body).map_err(|e| VrChatError::UnexpectedShape(e.to_string()))?;
        if value.is_null() {
            return Ok(None);
        }
        crate::tolerant::read_value(value)
            .map(Some)
            .map_err(|e| VrChatError::UnexpectedShape(e.to_string()))
    }

    /// Port of `updateGroupMembershipNotes`: `PUT
    /// /groups/{groupId}/members/{userId}` with an `UpdateGroupMemberRequest`.
    pub async fn update_group_member_notes(
        &self,
        group_id: &str,
        user_id: &str,
        manager_notes: &str,
    ) -> Result<crate::models::GroupMember, VrChatError> {
        let response = self
            .http
            .put(self.url(&format!("/groups/{group_id}/members/{user_id}"))?)
            .json(&serde_json::json!({ "managerNotes": manager_notes }))
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `searchGroupMembers(String groupId, String query, int limit)`:
    /// `GET /groups/{groupId}/members/search?query=...`. VRChat requires
    /// `query` to be at least 3 characters (a spec-documented constraint,
    /// not enforced client-side here -- a too-short query is a normal `400`
    /// from the API, surfaced as [`VrChatError::Api`] like any other).
    pub async fn search_group_members(
        &self,
        group_id: &str,
        query: &str,
        n: u32,
        offset: u32,
    ) -> Result<crate::models::GroupMemberSearchResult, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/groups/{group_id}/members/search"))?)
            .query(&[
                ("query", query),
                ("n", &n.to_string()),
                ("offset", &offset.to_string()),
            ])
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of the kick half of group member management: `DELETE
    /// /groups/{groupId}/members/{userId}`.
    pub async fn kick_group_member(
        &self,
        group_id: &str,
        user_id: &str,
    ) -> Result<(), VrChatError> {
        let response = self
            .http
            .delete(self.url(&format!("/groups/{group_id}/members/{user_id}"))?)
            .send_limited(&self.limiter)
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(VrChatError::Api { status, body });
        }
        Ok(())
    }

    /// Port of `addGroupRole(String groupId, String targetUserId, String
    /// groupRoleId)`: `PUT /groups/{groupId}/members/{userId}/roles/{roleId}`,
    /// returning the member's full role id list afterward.
    pub async fn add_group_member_role(
        &self,
        group_id: &str,
        user_id: &str,
        role_id: &str,
    ) -> Result<Vec<String>, VrChatError> {
        let response = self
            .http
            .put(self.url(&format!(
                "/groups/{group_id}/members/{user_id}/roles/{role_id}"
            ))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `removeGroupRole(String groupId, String targetUserId, String
    /// groupRoleId)`: `DELETE /groups/{groupId}/members/{userId}/roles/{roleId}`.
    pub async fn remove_group_member_role(
        &self,
        group_id: &str,
        user_id: &str,
        role_id: &str,
    ) -> Result<Vec<String>, VrChatError> {
        let response = self
            .http
            .delete(self.url(&format!(
                "/groups/{group_id}/members/{user_id}/roles/{role_id}"
            ))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `getGroupAnnouncement`: `GET /groups/{groupId}/announcement`.
    /// Returns an "empty" `GroupAnnouncement` (see its `is_empty`) rather
    /// than an error when the group has no current announcement, matching
    /// the API's own documented behavior.
    pub async fn get_group_announcement(
        &self,
        group_id: &str,
    ) -> Result<crate::models::GroupAnnouncement, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/groups/{group_id}/announcement"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `createGroupAnnouncement`: `POST /groups/{groupId}/announcement`.
    /// Per VRChat's own API docs this **replaces** any existing announcement
    /// (there's only ever at most one).
    pub async fn create_group_announcement(
        &self,
        group_id: &str,
        title: &str,
        text: &str,
        send_notification: bool,
        image_id: Option<&str>,
    ) -> Result<crate::models::GroupAnnouncement, VrChatError> {
        let mut body = serde_json::json!({ "title": title, "text": text, "sendNotification": send_notification });
        if let Some(image_id) = image_id {
            body["imageId"] = serde_json::json!(image_id);
        }
        let response = self
            .http
            .post(self.url(&format!("/groups/{group_id}/announcement"))?)
            .json(&body)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `deleteGroupAnnouncement`: `DELETE /groups/{groupId}/announcement`.
    pub async fn delete_group_announcement(&self, group_id: &str) -> Result<(), VrChatError> {
        let response = self
            .http
            .delete(self.url(&format!("/groups/{group_id}/announcement"))?)
            .send_limited(&self.limiter)
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(VrChatError::Api { status, body });
        }
        Ok(())
    }

    /// Port of `getGroupPosts(String groupId, boolean publicOnly, int
    /// limit)`: `GET /groups/{groupId}/posts?n=...&offset=...&publicOnly=...`.
    /// The response wraps results as `{posts, total}` rather than a bare
    /// array (confirmed against
    /// `components/responses/groups/GroupPostsResponse.yaml`) -- unlike
    /// Java, which loops pages internally up to an overall `limit`, this
    /// fetches a single page, matching the one-page-per-call shape already
    /// used for bans/invites/join-requests/member-search in this client.
    pub async fn get_group_posts(
        &self,
        group_id: &str,
        public_only: bool,
        n: u32,
        offset: u32,
    ) -> Result<Vec<crate::models::GroupPost>, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/groups/{group_id}/posts"))?)
            .query(&[
                ("n", n.to_string()),
                ("offset", offset.to_string()),
                ("publicOnly", public_only.to_string()),
            ])
            .send_limited(&self.limiter)
            .await?;
        let wrapper: crate::models::GroupPostsResponse = Self::parse_response(response).await?;
        Ok(wrapper.posts)
    }

    /// Port of `createGroupPost`: `POST /groups/{groupId}/posts`, body shape
    /// confirmed against `components/requests/CreateGroupPostRequest.yaml`.
    pub async fn create_group_post(
        &self,
        group_id: &str,
        post: &NewGroupPost<'_>,
    ) -> Result<crate::models::GroupPost, VrChatError> {
        let mut body = serde_json::json!({
            "title": post.title,
            "text": post.text,
            "visibility": post.visibility,
            "sendNotification": post.send_notification,
        });
        if let Some(role_id) = post.role_id {
            body["roleIds"] = serde_json::json!([role_id]);
        }
        if let Some(image_id) = post.image_id {
            body["imageId"] = serde_json::json!(image_id);
        }
        let response = self
            .http
            .post(self.url(&format!("/groups/{group_id}/posts"))?)
            .json(&body)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `deleteGroupPost`: `DELETE /groups/{groupId}/posts/{postId}`.
    pub async fn delete_group_post(
        &self,
        group_id: &str,
        post_id: &str,
    ) -> Result<(), VrChatError> {
        let response = self
            .http
            .delete(self.url(&format!("/groups/{group_id}/posts/{post_id}"))?)
            .send_limited(&self.limiter)
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(VrChatError::Api { status, body });
        }
        Ok(())
    }

    /// Port of `getGroupTransferability(String groupId, String
    /// targetUserId)`: `GET
    /// /groups/{groupId}/transfer?transferTargetId=...`, confirmed against
    /// `components/schemas/GroupTransferable.yaml`.
    pub async fn get_group_transferability(
        &self,
        group_id: &str,
        target_user_id: &str,
    ) -> Result<crate::models::GroupTransferable, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/groups/{group_id}/transfer"))?)
            .query(&[("transferTargetId", target_user_id)])
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `initiateOrAcceptGroupTransfer`: `POST
    /// /groups/{groupId}/transfer` with `{"transferTargetId": ...}`. "Must be
    /// logged in as current owner to initiate; must be logged in as transfer
    /// target to accept" per the spec -- this client doesn't distinguish the
    /// two cases, matching Java's own `initiateOrAcceptGroupTransfer`.
    pub async fn initiate_or_accept_group_transfer(
        &self,
        group_id: &str,
        target_user_id: &str,
    ) -> Result<(), VrChatError> {
        let response = self
            .http
            .post(self.url(&format!("/groups/{group_id}/transfer"))?)
            .json(&serde_json::json!({ "transferTargetId": target_user_id }))
            .send_limited(&self.limiter)
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(VrChatError::Api { status, body });
        }
        Ok(())
    }

    /// Port of `cancelGroupTransfer`: `DELETE /groups/{groupId}/transfer`.
    pub async fn cancel_group_transfer(&self, group_id: &str) -> Result<(), VrChatError> {
        let response = self
            .http
            .delete(self.url(&format!("/groups/{group_id}/transfer"))?)
            .send_limited(&self.limiter)
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(VrChatError::Api { status, body });
        }
        Ok(())
    }

    // ---- worlds / avatars / instances ----

    /// Whether VRChat, asked about this one instance, says it is still
    /// open. The list of a group's instances can come back short, so an
    /// instance missing from it is asked about before being given up on. An
    /// answer that never came counts as open.
    pub async fn instance_still_open(&self, location: &str) -> bool {
        let Some((world_id, instance_id)) = crate::managed_clients::split_location(location) else { return false };
        match self.get_instance(world_id, instance_id).await {
            Ok(instance) => instance.closed_at.is_none(),
            Err(error) => !crate::entity_cache::is_not_found(&error),
        }
    }

    /// Java `GroupsApi.getGroupInstances`: `GET /groups/{groupId}/instances`.
    /// Kept as JSON because the lifecycle worker only needs the location,
    /// instance id, and nested world identity from VRChat's much larger
    /// `GroupInstance` response.
    pub async fn get_group_instances(
        &self,
        group_id: &str,
    ) -> Result<Vec<serde_json::Value>, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/groups/{group_id}/instances"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// `GET /prints/{printId}`. Kept as JSON because Celeste only needs the
    /// owner and nested file/image fields for Discord audit decoration.
    pub async fn get_print(&self, print_id: &str) -> Result<serde_json::Value, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/prints/{print_id}"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// `GET /props/{propId}`. The endpoint is documented by the community
    /// OpenAPI specification and mirrors Java's generated `PropsApi` call.
    pub async fn get_prop(&self, prop_id: &str) -> Result<serde_json::Value, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/props/{prop_id}"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// `GET /user/{userId}/inventory/{inventoryItemId}`, matching Java's
    /// hand-written call used to identify spawned emoji inventory items.
    pub async fn get_user_inventory_item(
        &self,
        user_id: &str,
        inventory_item_id: &str,
    ) -> Result<serde_json::Value, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/user/{user_id}/inventory/{inventory_item_id}"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `getWorld(String worldId)`: `GET /worlds/{worldId}`.
    pub async fn get_world(&self, world_id: &str) -> Result<crate::models::World, VrChatError> {
        self.get_world_cached(world_id, crate::entity_cache::ALWAYS_FETCH)
            .await
    }

    /// Port of `getWorld(String worldId, long minEpoch)`.
    pub async fn get_world_cached(
        &self,
        world_id: &str,
        min_epoch: i64,
    ) -> Result<crate::models::World, VrChatError> {
        let cache = self.caches.as_ref().map(|caches| &caches.worlds);
        match crate::entity_cache::decide(cache, world_id, min_epoch) {
            crate::entity_cache::CacheDecision::Hit(world) => return Ok(world),
            crate::entity_cache::CacheDecision::Known404 => {
                return Err(Self::known_404("world", world_id))
            }
            crate::entity_cache::CacheDecision::Miss => {}
        }
        let result = async {
            let response = self
                .http
                .get(self.url(&format!("/worlds/{world_id}"))?)
                .send_limited(&self.limiter)
                .await?;
            Self::parse_response(response).await
        }
        .await;
        crate::entity_cache::record(cache, world_id, &result);
        result
    }

    /// Port of `getAvatar(String avatarId)`: `GET /avatars/{avatarId}`.
    pub async fn get_avatar(&self, avatar_id: &str) -> Result<crate::models::Avatar, VrChatError> {
        self.get_avatar_cached(avatar_id, crate::entity_cache::ALWAYS_FETCH)
            .await
    }

    /// Port of `getAvatar(String avatarId, long minEpoch)`.
    pub async fn get_avatar_cached(
        &self,
        avatar_id: &str,
        min_epoch: i64,
    ) -> Result<crate::models::Avatar, VrChatError> {
        let cache = self.caches.as_ref().map(|caches| &caches.avatars);
        match crate::entity_cache::decide(cache, avatar_id, min_epoch) {
            crate::entity_cache::CacheDecision::Hit(avatar) => return Ok(avatar),
            crate::entity_cache::CacheDecision::Known404 => {
                return Err(Self::known_404("avatar", avatar_id))
            }
            crate::entity_cache::CacheDecision::Miss => {}
        }
        let result = async {
            let response = self
                .http
                .get(self.url(&format!("/avatars/{avatar_id}"))?)
                .send_limited(&self.limiter)
                .await?;
            Self::parse_response(response).await
        }
        .await;
        crate::entity_cache::record(cache, avatar_id, &result);
        result
    }

    /// Port of `VrchatSearch.world` / `WorldsApi.searchWorlds`: `GET
    /// /worlds?search=...&n=...&offset=...`. The shared `number` parameter
    /// is named `n` on the wire, as specified by VRChat's API.
    pub async fn search_worlds(
        &self,
        query: &str,
        n: u32,
        offset: u32,
    ) -> Result<Vec<crate::models::World>, VrChatError> {
        let response = self
            .http
            .get(self.url("/worlds")?)
            .query(&[
                ("search", query),
                ("n", &n.to_string()),
                ("offset", &offset.to_string()),
            ])
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `VrchatSearch.user` / `UsersApi.searchUsers`: `GET
    /// /users?search=...&n=...&offset=...`. Returns `LimitedUserSearch`
    /// shapes ([`crate::models::UserSearchResult`]), not the fuller
    /// [`crate::models::User`] `get_user` returns.
    pub async fn search_users(
        &self,
        query: &str,
        n: u32,
        offset: u32,
    ) -> Result<Vec<crate::models::UserSearchResult>, VrChatError> {
        let response = self
            .http
            .get(self.url("/users")?)
            .query(&[
                ("search", query),
                ("n", &n.to_string()),
                ("offset", &offset.to_string()),
            ])
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `VrchatSearch.group` / `GroupsApi.searchGroups`: `GET
    /// /groups?query=...&offset=...&n=...`. Reuses [`crate::models::Group`]
    /// for the response -- the spec's `LimitedGroup` search-result shape is
    /// a subset of the same field names (`roles`/`onlineMemberCount` just
    /// come back `None`/`0`).
    pub async fn search_groups(
        &self,
        query: &str,
        n: u32,
        offset: u32,
    ) -> Result<Vec<crate::models::Group>, VrChatError> {
        let response = self
            .http
            .get(self.url("/groups")?)
            .query(&[
                ("query", query),
                ("n", &n.to_string()),
                ("offset", &offset.to_string()),
            ])
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `getInstance(String worldId, String instanceId)`: `GET
    /// /instances/{worldId}:{instanceId}`.
    pub async fn get_instance(
        &self,
        world_id: &str,
        instance_id: &str,
    ) -> Result<crate::models::Instance, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/instances/{world_id}:{instance_id}"))?)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// VRChat's dedicated secure join-token endpoint. Restricted group,
    /// age-gated, friends and invite instances cannot be deep-linked using
    /// only the general instance response's plain `shortName`.
    pub async fn get_instance_secure_name(
        &self,
        world_id: &str,
        instance_id: &str,
    ) -> Result<Option<String>, VrChatError> {
        let response = self
            .http
            .get(self.url(&format!("/instances/{world_id}:{instance_id}/shortName"))?)
            .send_limited(&self.limiter)
            .await?;
        let value: crate::models::InstanceShortNameResponse =
            Self::parse_response(response).await?;
        Ok(value
            .secure_name
            .filter(|name| !name.trim().is_empty())
            .or_else(|| value.short_name.filter(|name| !name.trim().is_empty())))
    }

    /// Port of Celeste's `createInstanceEx`, including fields omitted by the
    /// older generated Java model such as `minimumAvatarPerformance`.
    pub async fn create_instance(
        &self,
        request: &serde_json::Value,
    ) -> Result<crate::models::Instance, VrChatError> {
        let response = self
            .http
            .post(self.url("/instances")?)
            .json(request)
            .send_limited(&self.limiter)
            .await?;
        Self::parse_response(response).await
    }

    /// Port of `closeInstance(String worldId, String instanceId, Boolean
    /// hardClose, OffsetDateTime closedAt)`: `DELETE
    /// /instances/{worldId}:{instanceId}` with optional `hardClose`/`closedAt`
    /// query params, both confirmed against the spec
    /// (`components/paths/instances.yaml`).
    pub async fn close_instance(
        &self,
        world_id: &str,
        instance_id: &str,
        hard_close: Option<bool>,
        closed_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<crate::models::Instance, VrChatError> {
        let mut request = self
            .http
            .delete(self.url(&format!("/instances/{world_id}:{instance_id}"))?);
        if let Some(hard_close) = hard_close {
            request = request.query(&[("hardClose", hard_close.to_string())]);
        }
        if let Some(closed_at) = closed_at {
            request = request.query(&[("closedAt", closed_at.to_rfc3339())]);
        }
        Self::parse_response(request.send_limited(&self.limiter).await?).await
    }

    /// Port of `checkUserHasVRChatPermission`: does this *member* hold the
    /// permission through one of their group roles?
    ///
    /// Java first looks in `allGroupPermissions`, a cache kept up to date by
    /// VRChat's live events, which Celeste doesn't receive. This always asks,
    /// which is as correct and costs a request.
    ///
    /// **Group ownership is deliberately not a grant here.** Java's owner
    /// fallback lives only in `checkSelfUserHasVRChatPermission` — the check
    /// against Celeste's *own* account — and this port used to apply it to
    /// everyone, which quietly let a group owner past member-level
    /// moderation gates their roles didn't grant. Use
    /// [`VrChatClient::self_has_group_permission`] for the bot's own check.
    pub async fn user_has_group_permission(
        &self,
        group_id: &str,
        user_id: &str,
        permission: &str,
    ) -> Result<bool, VrChatError> {
        self.has_group_permission(group_id, user_id, permission, false)
            .await
    }

    /// Port of `checkSelfUserHasVRChatPermission`: as above, plus Java's
    /// explicit group-owner fallback, which exists so an owner-run bot
    /// isn't blocked by its own role configuration.
    pub async fn self_has_group_permission(
        &self,
        group_id: &str,
        user_id: &str,
        permission: &str,
    ) -> Result<bool, VrChatError> {
        self.has_group_permission(group_id, user_id, permission, true)
            .await
    }

    /// Whether `user_id` holds *any* of `permissions` in `group_id`, with the
    /// group owner counting as a grant.
    ///
    /// Same two requests however many permissions are tested, which is the
    /// point: "is this person a moderator here?" is a question about several
    /// permissions at once, and asking
    /// [`Self::user_has_group_permission`] once per permission would repeat
    /// the group and member fetch every time.
    pub async fn user_has_any_group_permission(
        &self,
        group_id: &str,
        user_id: &str,
        permissions: &[&str],
    ) -> Result<bool, VrChatError> {
        let group = self.get_group(group_id, true).await?;
        if group.owner_id.as_deref() == Some(user_id) {
            return Ok(true);
        }
        let Some(member) = self.get_group_member(group_id, user_id).await? else {
            return Ok(false);
        };
        roles_grant_any(group.roles.as_deref(), member.role_ids.as_deref(), permissions)
            .map_err(VrChatError::UnexpectedShape)
    }

    async fn has_group_permission(
        &self,
        group_id: &str,
        user_id: &str,
        permission: &str,
        owner_is_a_grant: bool,
    ) -> Result<bool, VrChatError> {
        let group = self.get_group(group_id, true).await?;
        if owner_is_a_grant && group.owner_id.as_deref() == Some(user_id) {
            tracing::debug!(
                "VRChat permission `{permission}` granted by group owner fallback for `{user_id}`"
            );
            return Ok(true);
        }
        let Some(member) = self.get_group_member(group_id, user_id).await? else {
            return Ok(false);
        };
        roles_grant_any(group.roles.as_deref(), member.role_ids.as_deref(), &[permission])
            .map_err(VrChatError::UnexpectedShape)
    }

    async fn parse_response<T: serde::de::DeserializeOwned>(
        response: reqwest::Response,
    ) -> Result<T, VrChatError> {
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(VrChatError::Api { status, body });
        }
        crate::tolerant::read(&body).map_err(|e| VrChatError::UnexpectedShape(e.to_string()))
    }
}

/// Port of `ScarletVRChat`'s unattended re-login path: attempts a login
/// using whatever credentials are already stored under [`USERNAME_KEY`]/
/// [`PASSWORD_KEY`], for use at app startup when the interactive setup
/// wizard didn't run this session (it already completed in an earlier one).
///
/// What an unattended login attempt with stored credentials ended up as.
///
/// The two-factor case used to be collapsed into "no client" with a log
/// line telling the user to re-run the setup wizard — which they can't,
/// because the wizard only runs when setup hasn't completed. On an account
/// with 2FA (the normal case for a moderation bot account) that made every
/// launch after the first permanently signed out: the player table still
/// filled from the log, but account age, pronouns, trust rank, 18+ status
/// and every watched-group check silently stayed empty. Java prompts for
/// the code at each launch instead; returning the half-authenticated client
/// here is what lets the UI do the same.
pub enum StoredLogin {
    LoggedIn(VrChatClient),
    RequiresTwoFactor {
        client: VrChatClient,
        methods: Vec<String>,
    },
    /// No credentials stored, or VRChat rejected them (in which case they
    /// have been cleared).
    Unavailable,
    /// VRChat could not be asked: no internet, VRChat down, or too many
    /// requests. Everything saved was kept, and trying again may work.
    TryLater,
}

/// Whether the user signed out, or reset the login, in this run. The
/// watchdog brings back a session that was lost, not one that was ended.
static SIGNED_OUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_signed_out(signed_out: bool) {
    SIGNED_OUT.store(signed_out, std::sync::atomic::Ordering::SeqCst);
}

pub fn signed_out() -> bool {
    SIGNED_OUT.load(std::sync::atomic::Ordering::SeqCst)
}

/// Encrypted-registry key Java's cookie jar uses for the primary account
/// (`ScarletVRChatCookieJar`'s `domain + ".cookieStore"`, with domain
/// `global`).
pub const COOKIE_STORE_KEY: &str = "global.cookieStore";

/// Loads Java's encrypted TOTP seed, migrating the old plaintext
/// `vrc_secret` setting if one is present.
pub fn stored_totp_secret(settings: &celeste_core::settings::Settings) -> Option<String> {
    use celeste_core::settings::registry::registry_string_encrypted;
    let encrypted = registry_string_encrypted(settings.encrypted.clone(), TOTP_SECRET_KEY);
    if let Some(legacy) = settings.store.get_string("vrc_secret") {
        match crate::totp::normalize_secret(&legacy) {
            Ok(secret) => {
                encrypted.set(Some(secret.clone()));
                settings.store.remove("vrc_secret");
                tracing::info!("Migrated the legacy VRChat TOTP secret into encrypted storage");
                return Some(secret);
            }
            Err(error) => tracing::warn!("Ignoring invalid legacy VRChat TOTP secret: {error}"),
        }
    }
    encrypted
        .get_or_null()
        .and_then(|secret| match crate::totp::normalize_secret(&secret) {
            Ok(secret) => Some(secret),
            Err(error) => {
                tracing::warn!("Ignoring invalid stored VRChat TOTP secret: {error}");
                None
            }
        })
}

/// Encrypts an authenticator setup key under the same registry key Java
/// uses. The returned value is normalized and safe to pass to the TOTP
/// generator.
pub fn save_totp_secret(
    settings: &celeste_core::settings::Settings,
    secret: &str,
) -> Result<String, String> {
    use celeste_core::settings::registry::registry_string_encrypted;
    let secret = crate::totp::normalize_secret(secret)?;
    registry_string_encrypted(settings.encrypted.clone(), TOTP_SECRET_KEY)
        .set(Some(secret.clone()));
    Ok(secret)
}

/// Attempts Java-style unattended TOTP verification with VRChat's own
/// clock. `false` means no usable secret was stored or VRChat rejected both
/// generated codes; API failures are returned so callers can log them and
/// fall back to an interactive prompt.
async fn verify_with_stored_totp(
    settings: &celeste_core::settings::Settings,
    client: &VrChatClient,
) -> Result<bool, VrChatError> {
    let Some(secret) = stored_totp_secret(settings) else {
        return Ok(false);
    };
    for attempt in 0..2 {
        let server_time = client.get_server_time().await?;
        let code = crate::totp::generate_code(&secret, server_time.timestamp())
            .map_err(VrChatError::UnexpectedShape)?;
        if client.verify_totp(&code).await? {
            return Ok(true);
        }
        if attempt == 0 {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        }
    }
    Ok(false)
}

/// Builds a client from the saved session, or `None` if nothing is saved.
fn client_from_saved_session(
    settings: &celeste_core::settings::Settings,
    base_url: &str,
) -> Option<VrChatClient> {
    use celeste_core::settings::registry::registry_string_encrypted;
    let saved =
        registry_string_encrypted(settings.encrypted.clone(), COOKIE_STORE_KEY).get_or_null()?;
    if saved.trim().is_empty() {
        return None;
    }
    match VrChatClient::with_base_url_and_cookies(base_url, Some(&saved)) {
        Ok(client) if client.has_session_cookie() => Some(client),
        Ok(_) => None,
        Err(err) => {
            tracing::warn!("Could not restore the saved VRChat session: {err}");
            None
        }
    }
}

/// Persists the client's current cookies (port of the jar's `save()`).
/// Call after any step that can change them: a credential login, a verified
/// two-factor code, a refresh.
pub fn save_session(settings: &celeste_core::settings::Settings, client: &VrChatClient) {
    use celeste_core::settings::registry::registry_string_encrypted;
    let cookies = client.export_cookies();
    let store = registry_string_encrypted(settings.encrypted.clone(), COOKIE_STORE_KEY);
    if cookies.trim().is_empty() {
        store.clear();
    } else {
        store.set(Some(cookies));
    }
}

/// Clears the saved session, for when VRChat rejects it.
pub fn clear_session(settings: &celeste_core::settings::Settings) {
    use celeste_core::settings::registry::registry_string_encrypted;
    registry_string_encrypted(settings.encrypted.clone(), COOKIE_STORE_KEY).clear();
}

/// Unattended login that reports the two-factor case instead of swallowing
/// it. See [`StoredLogin`].
pub async fn login_with_stored_credentials_detailed(
    settings: &celeste_core::settings::Settings,
) -> StoredLogin {
    let base_url = celeste_core::identity::api_base(celeste_core::identity::API_HOST_2);
    login_with_stored_credentials_at(settings, &base_url).await
}

/// How long to wait before each further try at signing in on startup; the
/// last one repeats.
const LOGIN_RETRY_SECONDS: [u64; 5] = [15, 30, 60, 120, 300];

/// Signs in with what is saved, trying again for as long as VRChat can't be
/// reached. A computer that starts Celeste before its network is up used
/// to stay signed out until the next restart. Stops early, with
/// [`StoredLogin::Unavailable`], once `slot` holds a session from elsewhere
/// or the user signs out.
pub async fn login_until_answered(
    settings: &celeste_core::settings::Settings,
    slot: &tokio::sync::RwLock<Option<Arc<VrChatClient>>>,
) -> StoredLogin {
    let mut attempt = 0;
    loop {
        match login_with_stored_credentials_detailed(settings).await {
            StoredLogin::TryLater => {}
            answered => return answered,
        }
        let seconds = LOGIN_RETRY_SECONDS[attempt.min(LOGIN_RETRY_SECONDS.len() - 1)];
        attempt += 1;
        tracing::warn!("Could not reach VRChat to sign in; trying again in {seconds} seconds");
        tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
        if signed_out() || slot.read().await.is_some() {
            return StoredLogin::Unavailable;
        }
    }
}

async fn login_with_stored_credentials_at(
    settings: &celeste_core::settings::Settings,
    base_url: &str,
) -> StoredLogin {
    use celeste_core::settings::registry::registry_string_encrypted;

    let username_reg = registry_string_encrypted(settings.encrypted.clone(), USERNAME_KEY);
    let password_reg = registry_string_encrypted(settings.encrypted.clone(), PASSWORD_KEY);
    // The saved cookie jar first: if the session is still good this needs
    // no credentials and no two-factor code at all, which is how Java
    // behaves and what makes a restart free.
    if let Some(client) = client_from_saved_session(settings, base_url) {
        match client.get_current_user().await {
            Ok(user) => {
                tracing::info!(
                    "VRChat session restored from the saved cookie as {}",
                    user.display_name.as_deref().unwrap_or(&user.id)
                );
                // Refresh whatever VRChat rotated on that request.
                save_session(settings, &client);
                return StoredLogin::LoggedIn(client);
            }
            Err(err) if err.is_unauthorized() => {
                tracing::info!("Saved VRChat session is no longer valid ({err}); signing in again");
                clear_session(settings);
            }
            // Only a 401 says the session is dead. Anything else says
            // nothing about it, and dropping it would cost a two-factor
            // code for having started Celeste while offline.
            Err(err) => {
                tracing::warn!("Could not check the saved VRChat session ({err}); keeping it");
                return StoredLogin::TryLater;
            }
        }
    }

    let (Some(username), Some(password)) = (username_reg.get_or_null(), password_reg.get_or_null())
    else {
        return StoredLogin::Unavailable;
    };

    let client = match VrChatClient::with_base_url_and_cookies(base_url, None) {
        Ok(client) => client,
        Err(err) => {
            tracing::error!(
                "Could not build VRChat client for unattended login: {}",
                err
            );
            return StoredLogin::Unavailable;
        }
    };

    match client.login_with_credentials(&username, &password).await {
        Ok(LoginOutcome::LoggedIn(user)) => {
            tracing::info!(
                "VRChat unattended login succeeded as {}",
                user.display_name.as_deref().unwrap_or(&user.id)
            );
            save_session(settings, &client);
            StoredLogin::LoggedIn(client)
        }
        Ok(LoginOutcome::RequiresTwoFactor(methods)) => {
            if methods.iter().any(|method| method == "totp") {
                match verify_with_stored_totp(settings, &client).await {
                    Ok(true) => {
                        tracing::info!("VRChat unattended TOTP verification succeeded");
                        save_session(settings, &client);
                        return StoredLogin::LoggedIn(client);
                    }
                    Ok(false) => {}
                    Err(error) => tracing::warn!(
                        "Could not use the stored VRChat authenticator secret: {error}"
                    ),
                }
            }
            tracing::info!(
                "VRChat unattended login needs a two-factor code ({:?})",
                methods
            );
            StoredLogin::RequiresTwoFactor { client, methods }
        }
        Err(err) => {
            tracing::error!("VRChat unattended login failed: {}", err);
            // Only VRChat saying the credentials are wrong clears them, so
            // the setup wizard asks again. An outage or a rate limit is an
            // answer too, but not about the password.
            if err.is_unauthorized() {
                username_reg.clear();
                password_reg.clear();
                StoredLogin::Unavailable
            } else {
                StoredLogin::TryLater
            }
        }
    }
}

/// Whether the member's roles grant any of `permissions`.
///
/// "No" needs to know every role the member holds, and what each of them
/// grants. What VRChat leaves out, or says in a way Celeste can't read, could
/// be the moderator role, so then the answer is unknown -- an error -- rather
/// than "no". The automatic ban treats an error as "could not check" and does
/// not ban, which is the safe side: answering "no" here once made it ban
/// someone whose rights simply had not been returned.
fn roles_grant_any(
    group_roles: Option<&[crate::models::GroupRole]>,
    member_role_ids: Option<&[String]>,
    permissions: &[&str],
) -> Result<bool, String> {
    let held = member_role_ids.ok_or("VRChat did not say which roles they have in a way Celeste can read")?;
    let granted_by = |id: &String| {
        let role = group_roles.unwrap_or_default().iter().find(|role| role.id == *id)?;
        role.permissions.as_deref()
    };
    let grants = |granted: &String| granted == PERMISSION_ALL || permissions.contains(&granted.as_str());
    if held.iter().filter_map(granted_by).flatten().any(grants) {
        return Ok(true);
    }
    let unknown: Vec<&str> = held.iter().filter(|id| granted_by(id).is_none()).map(String::as_str).collect();
    if unknown.is_empty() {
        Ok(false)
    } else {
        Err(format!("VRChat did not say what the member's role(s) {} allow", unknown.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_page_is_not_shown_in_full() {
        let shown = |body: &str| {
            VrChatError::Api { status: StatusCode::BAD_GATEWAY, body: body.to_string() }.to_string()
        };
        assert_eq!(
            shown("<!DOCTYPE html>\n<html>lots"),
            "VRChat API returned HTTP 502 Bad Gateway: a web page instead of an answer"
        );
        assert!(shown("{\"error\":\n \"no\"}").ends_with("{\"error\": \"no\"}"));
        assert!(shown(&"x".repeat(5000)).chars().count() < 400);
    }

    #[test]
    fn an_id_can_never_leave_its_place_in_the_path() {
        assert_eq!(unsafe_path_reason("/users/usr_849ac025-7f46-4645-b23a-ac52fd13dfac"), None);
        assert_eq!(unsafe_path_reason("/users/8JoV9XEdpo"), None, "old-style ids are fine");
        assert_eq!(
            unsafe_path_reason("/instances/wrld_aaaa:12345~group(grp_x)~groupAccessType(members)~region(us)"),
            None
        );
        assert_eq!(unsafe_path_reason("/groups/grp_x/members/usr_x/roles/grol_y"), None);
        for bad in [
            "/groups/grp_x/bans/usr_a/../..",
            "/groups/grp_x/bans/..",
            "/groups/grp_x/bans/usr_a/./x",
            "/groups/grp_x/bans/%2e%2e",
            "/groups/grp_x/bans/usr_a?x=1",
            "/groups/grp_x/bans/usr_a#x",
            "/groups/grp_x/bans/usr\\..\\..",
            "/groups/grp_x/bans/usr a",
            "/groups/grp_x/bans/",
            "/groups//bans/usr_a",
            "users/usr_a",
        ] {
            assert!(unsafe_path_reason(bad).is_some(), "{bad}");
        }
    }

    #[tokio::test]
    async fn an_unsafe_id_is_refused_before_anything_is_sent() {
        let client = VrChatClient::with_base_url("http://127.0.0.1:9").unwrap();
        let error = client.unban_from_group("grp_x", "usr_a/../..").await.unwrap_err();
        assert!(matches!(error, VrChatError::UnsafeId(_)), "{error}");
    }
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn java_cookie_store_format_round_trips_the_vrchat_session() {
        let saved = concat!(
            "auth=auth-token; expires=Fri, 01 Jan 2038 00:00:00 GMT; path=/; domain=.vrchat.cloud; secure; httponly\n",
            "twoFactorAuth=2fa-token; expires=Fri, 01 Jan 2038 00:00:00 GMT; path=/; domain=.vrchat.cloud; secure; httponly\n",
        );

        let client = VrChatClient::with_cookies(Some(saved)).unwrap();
        assert!(client.has_session_cookie());

        let exported = client.export_cookies();
        assert!(exported.contains("auth=auth-token"));
        assert!(exported.contains("twoFactorAuth=2fa-token"));

        let restored = VrChatClient::with_cookies(Some(&exported)).unwrap();
        assert!(restored.has_session_cookie());
        assert!(restored
            .export_cookies()
            .contains("twoFactorAuth=2fa-token"));
    }

    /// A temp directory for one test's caches. Tests must not share a
    /// caches root, and must not use the process-wide `entity_cache::install`
    /// (a `OnceLock` — the first test to touch it would decide for all).
    fn temp_cache_root(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "celeste-entity-cache-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// The bug this guards: with no cache wired up, watched-entity
    /// autocomplete re-fetched every watched entity on every keystroke.
    /// Java answers those from `ScarletJsonCache` with
    /// `ALWAYS_PREFER_CACHED`, so the API is touched once per entity, ever.
    #[tokio::test]
    async fn always_prefer_cached_fetches_once_however_often_it_is_asked() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/usr_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "usr_1",
                "displayName": "Someone",
            })))
            .expect(1)
            .mount(&server)
            .await;

        let root = temp_cache_root("prefer-cached");
        let client = VrChatClient::with_base_url(&format!("{}/", server.uri()))
            .unwrap()
            .with_entity_caches(&root);
        assert!(client.has_entity_caches());

        for _ in 0..8 {
            let user = client
                .get_user_cached("usr_1", crate::entity_cache::ALWAYS_PREFER_CACHED)
                .await
                .unwrap();
            assert_eq!(user.display_name.as_deref(), Some("Someone"));
        }
        // wiremock verifies `.expect(1)` when the server drops.
        drop(server);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Java's `getUser(userId)` is `getUser(userId, Long.MAX_VALUE)`: no
    /// cached entry is ever new enough, so it always fetches. Keeping that
    /// means wiring the cache doesn't quietly staleify call sites that
    /// wanted current data.
    #[tokio::test]
    async fn the_default_getter_still_fetches_every_time() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/usr_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "usr_1",
                "displayName": "Someone",
            })))
            .expect(3)
            .mount(&server)
            .await;

        let root = temp_cache_root("always-fetch");
        let client = VrChatClient::with_base_url(&format!("{}/", server.uri()))
            .unwrap()
            .with_entity_caches(&root);
        for _ in 0..3 {
            client.get_user("usr_1").await.unwrap();
        }
        drop(server);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Java's `cachedUsers.add404` / `is404`: a 404 is remembered, which is
    /// what stops a watch list full of deleted users from generating
    /// traffic forever. Only a caller asking for the current answer (see
    /// `one_wrong_404_does_not_stick`) asks VRChat again.
    #[tokio::test]
    async fn a_404_is_remembered_by_lookups_that_accept_a_cached_answer() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/usr_gone"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .expect(1)
            .mount(&server)
            .await;

        let root = temp_cache_root("known-404");
        let client = VrChatClient::with_base_url(&format!("{}/", server.uri()))
            .unwrap()
            .with_entity_caches(&root);
        for _ in 0..5 {
            assert!(client.get_user_cached("usr_gone", crate::entity_cache::within_1_day()).await.is_err());
        }
        drop(server);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Without a caches root the client behaves exactly as it did before
    /// caching existed — which is what the rest of this test module and the
    /// wiremock suite rely on.
    #[tokio::test]
    async fn a_client_without_caches_is_unchanged() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/usr_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "usr_1",
                "displayName": "Someone",
            })))
            .expect(4)
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&format!("{}/", server.uri())).unwrap();
        assert!(!client.has_entity_caches());
        for _ in 0..4 {
            client
                .get_user_cached("usr_1", crate::entity_cache::ALWAYS_PREFER_CACHED)
                .await
                .unwrap();
        }
        drop(server);
    }

    /// Pins the user endpoint's real response shape, including the two
    /// fields the join checks depend on. `date_joined` is snake_case on the
    /// wire while everything else on User is camelCase — getting that wrong
    /// deserializes to `None` and silently disables the new-account
    /// advisory rather than failing, which is exactly the kind of bug a
    /// mock-server test catches and a compile does not.
    #[tokio::test]
    async fn get_user_reads_date_joined_pronouns_and_tags() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/usr_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "usr_1",
                "displayName": "Someone",
                "date_joined": "2026-09-01",
                "pronouns": "she/her",
                "tags": ["system_trust_basic"],
                "ageVerificationStatus": "18+"
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&format!("{}/", server.uri())).unwrap();
        let user = client.get_user("usr_1").await.unwrap();
        assert_eq!(
            user.date_joined,
            Some(chrono::NaiveDate::from_ymd_opt(2026, 9, 1).unwrap())
        );
        assert_eq!(user.pronouns.as_deref(), Some("she/her"));
        assert_eq!(user.age_verification_status.as_deref(), Some("18+"));
        assert_eq!(user.tags, Some(vec!["system_trust_basic".to_string()]));
    }

    /// VRChat answering every page with the first, or never saying which one
    /// is the last, kept Celeste asking for ever.
    #[tokio::test]
    async fn reading_the_audit_log_always_ends() {
        let entry = |id: &str| serde_json::json!({"id": id, "groupId": "grp_1", "createdAt": "2026-01-01T00:00:00Z", "eventType": "x"});
        for (more, pages) in [(serde_json::Value::Null, 2), (serde_json::json!(true), 2), (serde_json::json!(false), 1)] {
            let server = MockServer::start().await;
            let answer = serde_json::json!({"results": [entry("a"), entry("b")], "totalCount": 2, "hasNext": more});
            Mock::given(path("/groups/grp_1/auditLogs"))
                .respond_with(ResponseTemplate::new(200).set_body_json(answer))
                .expect(pages)
                .mount(&server)
                .await;
            let client = VrChatClient::with_base_url(&server.uri()).unwrap();
            let entries = client.query_group_audit_logs("grp_1", &GroupAuditLogFilter::between(client.now(), client.now())).await.unwrap();
            assert_eq!(entries.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(), ["a", "b"], "each once");
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn a_group_that_cannot_be_read_stays_in_the_list() {
        let server = MockServer::start().await;
        let groups = serde_json::json!([{"groupId": "grp_1"}, {"groupId": {"id": "grp_2"}}, "grp_3"]);
        Mock::given(path("/users/usr_1/groups")).respond_with(ResponseTemplate::new(200).set_body_json(groups)).mount(&server).await;
        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let ids: Vec<_> = client.get_user_groups("usr_1").await.unwrap().into_iter().map(|group| group.group_id).collect();
        assert_eq!(ids, [Some("grp_1".to_string()), None, None]);
    }

    #[tokio::test]
    async fn the_time_is_vrchats_once_it_has_answered() {
        let server = MockServer::start().await;
        let ahead = chrono::Utc::now() + chrono::Duration::hours(5);
        let answer = ResponseTemplate::new(200).insert_header("date", ahead.format("%a, %d %b %Y %H:%M:%S GMT").to_string().as_str()).set_body_json(serde_json::json!([]));
        Mock::given(path("/users/usr_1/groups")).respond_with(answer).mount(&server).await;
        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        assert!((client.now() - chrono::Utc::now()).num_seconds().abs() <= 1);
        client.get_user_groups("usr_1").await.unwrap();
        assert!((client.now() - ahead).num_seconds().abs() <= 2, "{}", client.now());
    }

    #[tokio::test]
    async fn get_user_groups_hits_the_documented_path_and_reads_group_ids() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/usr_1/groups"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"id": "gmem_1", "groupId": "grp_watched", "name": "Watched Group", "shortCode": "WATCH"},
                {"id": "gmem_2", "groupId": "grp_other", "name": "Other"}
            ])))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&format!("{}/", server.uri())).unwrap();
        let groups = client.get_user_groups("usr_1").await.unwrap();
        assert_eq!(
            groups
                .iter()
                .filter_map(|g| g.group_id.clone())
                .collect::<Vec<_>>(),
            vec!["grp_watched".to_string(), "grp_other".to_string()]
        );
    }

    #[tokio::test]
    async fn audit_snapshot_endpoints_preserve_unmodeled_json() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/usr_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "usr_1", "displayName": "Someone",
                "futureApiField": {"mustRemain": true}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/usr_1/groups"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"groupId": "grp_1", "bannerUrl": "https://example.invalid/banner.png"}
            ])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/usr_1/groups/represented"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "groupId": "grp_1", "unmodeled": 42
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&format!("{}/", server.uri())).unwrap();
        assert_eq!(
            client.get_user_snapshot("usr_1").await.unwrap()["futureApiField"]["mustRemain"],
            true
        );
        assert_eq!(
            client.get_user_groups_snapshot("usr_1").await.unwrap()[0]["bannerUrl"],
            "https://example.invalid/banner.png"
        );
        assert_eq!(
            client
                .get_user_represented_group_snapshot("usr_1")
                .await
                .unwrap()["unmodeled"],
            42
        );
    }

    #[tokio::test]
    async fn a_known_name_costs_no_request_and_a_missing_one_is_remembered() {
        let server = MockServer::start().await;
        Mock::given(method("GET")).and(path("/groups/grp_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "grp_1", "name": "Mine"})))
            .expect(1).mount(&server).await;
        Mock::given(method("GET")).and(path("/groups/grp_gone"))
            .respond_with(ResponseTemplate::new(404)).expect(1).mount(&server).await;
        let dir = tempfile::tempdir().unwrap();
        let mut client = VrChatClient::with_base_url(&server.uri()).unwrap();
        client.caches = Some(Arc::new(crate::entity_cache::EntityCaches::new(dir.path())));
        assert_eq!(client.known_group_name("grp_1"), None);
        for id in ["grp_1", "grp_gone"] {
            let _ = client.get_group_cached(id, false, crate::entity_cache::ALWAYS_PREFER_CACHED).await;
        }
        assert_eq!(client.known_group_name("grp_1"), Some(Some("Mine".to_string())));
        assert_eq!(client.known_group_name("grp_gone"), Some(None));
    }

    #[tokio::test]
    async fn one_wrong_404_does_not_stick() {
        let server = MockServer::start().await;
        Mock::given(method("GET")).and(path("/groups/grp_1"))
            .respond_with(ResponseTemplate::new(404)).up_to_n_times(1).mount(&server).await;
        Mock::given(method("GET")).and(path("/groups/grp_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "grp_1", "name": "Mine"})))
            .mount(&server).await;
        let dir = tempfile::tempdir().unwrap();
        let mut client = VrChatClient::with_base_url(&server.uri()).unwrap();
        client.caches = Some(Arc::new(crate::entity_cache::EntityCaches::new(dir.path())));
        assert!(client.get_group("grp_1", true).await.is_err());
        assert_eq!(client.known_group_name("grp_1"), Some(None));
        assert_eq!(client.get_group("grp_1", true).await.unwrap().name, "Mine");
        assert_eq!(client.known_group_name("grp_1"), Some(Some("Mine".to_string())));
    }

    #[test]
    fn production_client_uses_canonical_vrchat_api_host() {
        let client = VrChatClient::new().unwrap();
        assert_eq!(client.base_url, "https://api.vrchat.cloud/api/1");
    }

    #[tokio::test]
    async fn nothing_stored_means_no_login_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let settings = celeste_core::settings::Settings::open(dir.path());
        // No network call should happen at all -- if this test hangs or
        // times out, that's a regression (it means a real request is being
        // attempted against the credential-less path).
        assert!(matches!(
            login_with_stored_credentials_detailed(&settings).await,
            StoredLogin::Unavailable
        ));
    }

    /// What is left stored after an unattended login against `base_url`,
    /// as (session, password), and how it ended.
    async fn stored_after_login(base_url: &str, with_session: bool) -> (bool, bool, StoredLogin) {
        use celeste_core::settings::registry::registry_string_encrypted;
        let dir = tempfile::tempdir().unwrap();
        let settings = celeste_core::settings::Settings::open(dir.path());
        let stored = |key: &str| registry_string_encrypted(settings.encrypted.clone(), key);
        stored(USERNAME_KEY).set(Some("someone".to_string()));
        stored(PASSWORD_KEY).set(Some("password".to_string()));
        if with_session {
            stored(COOKIE_STORE_KEY).set(Some("auth=authcookie_x; Path=/; Max-Age=99999".to_string()));
        }
        let outcome = login_with_stored_credentials_at(&settings, base_url).await;
        let left = |key: &str| stored(key).get_or_null().is_some();
        assert_eq!(left(USERNAME_KEY), left(PASSWORD_KEY));
        (left(COOKIE_STORE_KEY), left(PASSWORD_KEY), outcome)
    }

    #[tokio::test]
    async fn only_a_401_costs_the_saved_login() {
        for status in [403, 429, 500, 503] {
            let server = MockServer::start().await;
            Mock::given(method("GET")).and(path("/auth/user"))
                .respond_with(ResponseTemplate::new(status)).mount(&server).await;
            for with_session in [true, false] {
                let (session, password, outcome) = stored_after_login(&server.uri(), with_session).await;
                assert_eq!((session, password), (with_session, true), "HTTP {status}");
                assert!(matches!(outcome, StoredLogin::TryLater), "HTTP {status}");
            }
        }

        let server = MockServer::start().await;
        Mock::given(method("GET")).and(path("/auth/user"))
            .respond_with(ResponseTemplate::new(401)).mount(&server).await;
        let (session, password, outcome) = stored_after_login(&server.uri(), true).await;
        assert_eq!((session, password), (false, false));
        assert!(matches!(outcome, StoredLogin::Unavailable));
    }

    #[tokio::test]
    async fn starting_offline_keeps_the_saved_login() {
        // Port 1 is essentially never open, so this fails before any answer.
        for with_session in [true, false] {
            let (session, password, outcome) = stored_after_login("http://127.0.0.1:1", with_session).await;
            assert_eq!((session, password), (with_session, true));
            assert!(matches!(outcome, StoredLogin::TryLater));
        }
    }

    #[tokio::test]
    async fn login_with_credentials_sends_vrchat_style_basic_auth() {
        let server = MockServer::start().await;
        let expected_auth = basic_auth_header("someone", "p&ss");
        Mock::given(method("GET"))
            .and(path("/auth/user"))
            .and(header("Authorization", expected_auth.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "usr_123",
                "username": "someone",
                "displayName": "Someone"
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let outcome = client
            .login_with_credentials("someone", "p&ss")
            .await
            .unwrap();
        match outcome {
            LoginOutcome::LoggedIn(user) => assert_eq!(user.id, "usr_123"),
            other => panic!("expected LoggedIn, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_empty_two_factor_array_is_a_logged_in_user() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/auth/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "usr_no_2fa",
                "username": "new-account",
                "displayName": "New Account",
                "requiresTwoFactorAuth": []
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        match client
            .login_with_credentials("new-account", "password")
            .await
            .unwrap()
        {
            LoginOutcome::LoggedIn(user) => assert_eq!(user.id, "usr_no_2fa"),
            other => panic!("an empty 2FA list must not prompt for a code: {other:?}"),
        }
    }

    #[tokio::test]
    async fn login_detects_two_factor_requirement() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/auth/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "requiresTwoFactorAuth": ["totp", "otp"]
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let outcome = client
            .login_with_credentials("someone", "pass")
            .await
            .unwrap();
        match outcome {
            LoginOutcome::RequiresTwoFactor(methods) => {
                assert_eq!(methods, vec!["totp".to_string(), "otp".to_string()]);
            }
            other => panic!("expected RequiresTwoFactor, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn verify_totp_reports_acceptance() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/twofactorauth/totp/verify"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "verified": true })),
            )
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        assert!(client.verify_totp("123456").await.unwrap());
    }

    #[tokio::test]
    async fn verify_email_otp_uses_email_endpoint_and_reports_acceptance() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/twofactorauth/emailotp/verify"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "verified": true })),
            )
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        assert!(client.verify_email_otp("123456").await.unwrap());
    }

    #[tokio::test]
    async fn server_time_reads_the_api_json_string() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/time"))
            .respond_with(ResponseTemplate::new(200).set_body_json("1970-01-01T00:00:59Z"))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        assert_eq!(client.get_server_time().await.unwrap().timestamp(), 59);
    }

    #[tokio::test]
    async fn stored_totp_secret_generates_and_verifies_a_fresh_code() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/time"))
            .respond_with(ResponseTemplate::new(200).set_body_json("1970-01-01T00:00:59Z"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/auth/twofactorauth/totp/verify"))
            .and(body_json(serde_json::json!({ "code": "287082" })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "verified": true })),
            )
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let settings = celeste_core::settings::Settings::open(dir.path());
        save_totp_secret(&settings, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").unwrap();
        let client = VrChatClient::with_base_url(&server.uri()).unwrap();

        assert!(verify_with_stored_totp(&settings, &client).await.unwrap());
    }

    #[test]
    fn legacy_plaintext_totp_secret_is_migrated_to_encrypted_storage() {
        use celeste_core::settings::registry::registry_string_encrypted;

        let dir = tempfile::tempdir().unwrap();
        let settings = celeste_core::settings::Settings::open(dir.path());
        settings
            .store
            .set_string("vrc_secret", "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");

        assert_eq!(
            stored_totp_secret(&settings).as_deref(),
            Some("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ")
        );
        assert_eq!(settings.store.get_string("vrc_secret"), None);
        assert_eq!(
            registry_string_encrypted(settings.encrypted.clone(), TOTP_SECRET_KEY)
                .get_or_null()
                .as_deref(),
            Some("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ")
        );
    }

    #[tokio::test]
    async fn get_group_audit_logs_parses_pagination() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/auditLogs"))
            .and(query_param("n", "50"))
            .and(query_param("offset", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{
                    "id": "evt_1",
                    "groupId": "grp_1",
                    "createdAt": "2026-01-01T00:00:00Z",
                    "actorId": "usr_1",
                    "actorDisplayName": "Actor",
                    "targetId": "usr_2",
                    "eventType": "group.instance.kick",
                    "description": "kicked"
                }],
                "totalCount": 1,
                "hasNext": false
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let page = client.get_group_audit_logs("grp_1", 50, 0).await.unwrap();
        assert_eq!(page.total_count, Some(1));
        assert_eq!(page.has_next, Some(false));
        assert_eq!(page.results[0].event_type, "group.instance.kick");
    }

    #[tokio::test]
    async fn get_group_audit_log_entry_types_uses_types_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/auditLogTypes"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!(["group.user.ban", "group.instance.kick"])),
            )
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let types = client
            .get_group_audit_log_entry_types("grp_1")
            .await
            .unwrap();
        assert_eq!(types, ["group.user.ban", "group.instance.kick"]);
    }

    #[tokio::test]
    async fn api_error_status_is_surfaced() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/auth/user"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Invalid credentials"))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let err = client
            .login_with_credentials("someone", "wrong")
            .await
            .unwrap_err();
        match err {
            VrChatError::Api { status, .. } => assert_eq!(status, StatusCode::UNAUTHORIZED),
            other => panic!("expected Api error, got {other:?}"),
        }
    }

    #[test]
    fn only_a_401_is_an_unauthorized_session_verdict() {
        assert!(VrChatError::Api {
            status: StatusCode::UNAUTHORIZED,
            body: String::new(),
        }
        .is_unauthorized());
        assert!(!VrChatError::Api {
            status: StatusCode::TOO_MANY_REQUESTS,
            body: String::new(),
        }
        .is_unauthorized());
        assert!(!VrChatError::UnexpectedShape("temporary bad response".into()).is_unauthorized());
    }

    #[tokio::test]
    async fn get_group_parses_with_and_without_roles() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1"))
            .and(query_param("includeRoles", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "grp_1",
                "name": "Test Group",
                "memberCount": 5,
                "onlineMemberCount": 2,
                "roles": [{"id": "grol_1", "name": "Member", "permissions": []}]
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let group = client.get_group("grp_1", true).await.unwrap();
        assert_eq!(group.name, "Test Group");
        assert_eq!(group.member_count, 5);
        assert_eq!(group.roles.unwrap()[0].name, "Member");
    }

    #[tokio::test]
    async fn ban_and_unban_round_trip_through_the_bans_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/groups/grp_1/bans"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "gmem_1", "groupId": "grp_1", "userId": "usr_2", "roleIds": []
            })))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/groups/grp_1/bans/usr_2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "gmem_1", "groupId": "grp_1", "userId": "usr_2", "roleIds": []
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let banned = client.ban_from_group("grp_1", "usr_2").await.unwrap();
        assert_eq!(banned.user_id.as_deref(), Some("usr_2"));
        let unbanned = client.unban_from_group("grp_1", "usr_2").await.unwrap();
        assert_eq!(unbanned.user_id.as_deref(), Some("usr_2"));
    }

    #[tokio::test]
    async fn get_group_member_returns_none_for_a_json_null_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/members/usr_2"))
            .respond_with(ResponseTemplate::new(200).set_body_string("null"))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        assert!(client
            .get_group_member("grp_1", "usr_2")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn logout_uses_vrchats_put_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/logout"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"success": {"message": "ok"}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        VrChatClient::with_base_url(&server.uri())
            .unwrap()
            .logout()
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn get_group_member_parses_a_real_member() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/members/usr_2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "gmem_1", "groupId": "grp_1", "userId": "usr_2", "roleIds": ["grol_1"]
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let member = client
            .get_group_member("grp_1", "usr_2")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(member.role_ids, Some(vec!["grol_1".to_string()]));
    }

    #[tokio::test]
    async fn update_group_member_notes_uses_the_generated_java_clients_request_shape() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/groups/grp_1/members/usr_2"))
            .and(body_json(serde_json::json!({"managerNotes": "Known alt"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "gmem_1", "groupId": "grp_1", "userId": "usr_2",
                "roleIds": [], "managerNotes": "Known alt"
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let member = client
            .update_group_member_notes("grp_1", "usr_2", "Known alt")
            .await
            .unwrap();
        assert_eq!(member.manager_notes.as_deref(), Some("Known alt"));
    }

    #[tokio::test]
    async fn search_group_members_parses_results_and_total() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/members/search"))
            .and(query_param("query", "ali"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{"id": "gmem_1", "userId": "usr_2", "roleIds": []}],
                "total": 1
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let result = client
            .search_group_members("grp_1", "ali", 10, 0)
            .await
            .unwrap();
        assert_eq!(result.total, 1);
        assert_eq!(result.results[0].user_id.as_deref(), Some("usr_2"));
    }

    #[tokio::test]
    async fn add_and_remove_group_member_role_return_the_role_id_list() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/groups/grp_1/members/usr_2/roles/grol_1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!(["grol_1", "grol_2"])),
            )
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/groups/grp_1/members/usr_2/roles/grol_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(["grol_2"])))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let after_add = client
            .add_group_member_role("grp_1", "usr_2", "grol_1")
            .await
            .unwrap();
        assert_eq!(after_add, vec!["grol_1".to_string(), "grol_2".to_string()]);
        let after_remove = client
            .remove_group_member_role("grp_1", "usr_2", "grol_1")
            .await
            .unwrap();
        assert_eq!(after_remove, vec!["grol_2".to_string()]);
    }

    #[tokio::test]
    async fn kick_group_member_succeeds_on_a_2xx_response() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/groups/grp_1/members/usr_2"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"success": {"message": "ok"}})),
            )
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        client.kick_group_member("grp_1", "usr_2").await.unwrap();
    }

    #[tokio::test]
    async fn get_world_parses_a_real_world() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/worlds/wrld_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "wrld_1", "name": "Test World", "capacity": 16
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let world = client.get_world("wrld_1").await.unwrap();
        assert_eq!(world.name, "Test World");
        assert_eq!(world.capacity, Some(16));
    }

    #[tokio::test]
    async fn print_prop_and_inventory_item_use_the_documented_paths() {
        let server = MockServer::start().await;
        for (request_path, body) in [
            (
                "/prints/prnt_1",
                serde_json::json!({"id": "prnt_1", "ownerId": "usr_1"}),
            ),
            (
                "/props/prop_1",
                serde_json::json!({"id": "prop_1", "authorId": "usr_2"}),
            ),
            (
                "/user/usr_1/inventory/inv_1",
                serde_json::json!({"id": "inv_1", "itemType": "emoji"}),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(request_path))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
        }
        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        assert_eq!(
            client.get_print("prnt_1").await.unwrap()["ownerId"],
            "usr_1"
        );
        assert_eq!(
            client.get_prop("prop_1").await.unwrap()["authorId"],
            "usr_2"
        );
        assert_eq!(
            client
                .get_user_inventory_item("usr_1", "inv_1")
                .await
                .unwrap()["itemType"],
            "emoji"
        );
    }

    #[tokio::test]
    async fn get_group_instances_uses_the_groups_instances_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/instances"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "instanceId": "123~group(grp_1)",
                    "location": "wrld_1:123~group(grp_1)",
                    "world": {"id": "wrld_1", "name": "Test World"}
                }])),
            )
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let instances = client.get_group_instances("grp_1").await.unwrap();
        assert_eq!(instances[0]["location"], "wrld_1:123~group(grp_1)");
    }

    #[tokio::test]
    async fn get_avatar_parses_a_real_avatar() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/avatars/avtr_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "avtr_1", "name": "Test Avatar"
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let avatar = client.get_avatar("avtr_1").await.unwrap();
        assert_eq!(avatar.name, "Test Avatar");
    }

    #[tokio::test]
    async fn an_instance_is_open_until_vrchat_says_otherwise() {
        for (status, body, open) in [
            (200, serde_json::json!({"closedAt": null}), true),
            (200, serde_json::json!({"closedAt": "2026-12-22T02:50:44.461Z"}), false),
            (404, serde_json::json!({"error": {"message": "not found", "status_code": 404}}), false),
            (500, serde_json::json!({}), true),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(status).set_body_json(body))
                .mount(&server)
                .await;
            let client = VrChatClient::with_base_url(&server.uri()).unwrap();
            assert_eq!(client.instance_still_open("wrld_1:12345").await, open, "{status}");
        }
    }

    #[tokio::test]
    async fn get_and_close_instance_hit_the_colon_delimited_path() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/instances/wrld_1:12345"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "worldId": "wrld_1", "instanceId": "12345", "userCount": 3
            })))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/instances/wrld_1:12345"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "worldId": "wrld_1", "instanceId": "12345", "closedAt": "2026-12-22T02:50:44.461Z"
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let instance = client.get_instance("wrld_1", "12345").await.unwrap();
        assert_eq!(instance.user_count, Some(3));
        let closed = client
            .close_instance("wrld_1", "12345", None, None)
            .await
            .unwrap();
        assert_eq!(closed.instance_id.as_deref(), Some("12345"));
    }

    #[tokio::test]
    async fn secure_instance_name_prefers_the_generated_join_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/instances/wrld_1:12345~group(grp_1)/shortName"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "shortName": "plain-name",
                "secureName": "secure-name"
            })))
            .mount(&server)
            .await;
        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        assert_eq!(
            client
                .get_instance_secure_name("wrld_1", "12345~group(grp_1)")
                .await
                .unwrap()
                .as_deref(),
            Some("secure-name")
        );
    }

    #[tokio::test]
    async fn close_instance_passes_hard_close_and_closed_at_query_params() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/instances/wrld_1:12345"))
            .and(query_param("hardClose", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "worldId": "wrld_1", "instanceId": "12345", "closedAt": "2026-12-22T02:50:44.461Z"
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let closed_at = chrono::Utc::now();
        let closed = client
            .close_instance("wrld_1", "12345", Some(true), Some(closed_at))
            .await
            .unwrap();
        assert_eq!(closed.instance_id.as_deref(), Some("12345"));
    }

    async fn mock_group_with_roles(server: &MockServer, owner_id: &str) {
        Mock::given(method("GET"))
            .and(path("/groups/grp_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "grp_1", "name": "Test Group", "memberCount": 1, "onlineMemberCount": 0,
                "ownerId": owner_id,
                "roles": [
                    {"id": "grol_mod", "name": "Moderator", "permissions": ["group-bans-manage"]},
                    {"id": "grol_member", "name": "Member", "permissions": []}
                ]
            })))
            .mount(server)
            .await;
    }

    /// Java's owner fallback is in `checkSelfUserHasVRChatPermission` only,
    /// so it applies to Celeste's own account and to nobody else.
    #[tokio::test]
    async fn group_ownership_grants_permission_only_for_the_bots_own_check() {
        let server = MockServer::start().await;
        mock_group_with_roles(&server, "usr_owner").await;
        // The owner holds no role carrying the permission.
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/members/usr_owner"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "gmem_owner", "groupId": "grp_1", "userId": "usr_owner", "roleIds": ["grol_member"]
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        assert!(
            client
                .self_has_group_permission("grp_1", "usr_owner", PERMISSION_GROUP_BANS_MANAGE)
                .await
                .unwrap(),
            "the bot's own check keeps Java's owner fallback"
        );
        assert!(
            !client
                .user_has_group_permission("grp_1", "usr_owner", PERMISSION_GROUP_BANS_MANAGE)
                .await
                .unwrap(),
            "a member check must not be satisfied by ownership alone"
        );
    }

    #[tokio::test]
    async fn member_with_the_matching_role_has_permission() {
        let server = MockServer::start().await;
        mock_group_with_roles(&server, "usr_owner").await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/members/usr_mod"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "gmem_1", "groupId": "grp_1", "userId": "usr_mod", "roleIds": ["grol_mod"]
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        assert!(client
            .user_has_group_permission("grp_1", "usr_mod", PERMISSION_GROUP_BANS_MANAGE)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn member_without_the_matching_role_lacks_permission() {
        let server = MockServer::start().await;
        mock_group_with_roles(&server, "usr_owner").await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/members/usr_plain"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "gmem_2", "groupId": "grp_1", "userId": "usr_plain", "roleIds": ["grol_member"]
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        assert!(!client
            .user_has_group_permission("grp_1", "usr_plain", PERMISSION_GROUP_BANS_MANAGE)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn non_member_lacks_permission() {
        let server = MockServer::start().await;
        mock_group_with_roles(&server, "usr_owner").await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/members/usr_stranger"))
            .respond_with(ResponseTemplate::new(200).set_body_string("null"))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        assert!(!client
            .user_has_group_permission("grp_1", "usr_stranger", PERMISSION_GROUP_BANS_MANAGE)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn get_group_announcement_returns_empty_object_as_is_empty() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/announcement"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let announcement = client.get_group_announcement("grp_1").await.unwrap();
        assert!(announcement.is_empty());
    }

    #[tokio::test]
    async fn create_and_delete_group_announcement_round_trip() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/groups/grp_1/announcement"))
            .and(body_json(serde_json::json!({
                "title": "Hello", "text": "World", "sendNotification": false,
                "imageId": "file_1"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "gann_1", "title": "Hello", "text": "World"
            })))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/groups/grp_1/announcement"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": {"message": "Group announcement was cleared!", "status_code": 200}
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let created = client
            .create_group_announcement("grp_1", "Hello", "World", false, Some("file_1"))
            .await
            .unwrap();
        assert!(!created.is_empty());
        assert_eq!(created.title.as_deref(), Some("Hello"));
        client.delete_group_announcement("grp_1").await.unwrap();
    }

    #[tokio::test]
    async fn get_group_invites_parses_a_list() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/invites"))
            .and(query_param("n", "10"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"id": "gmem_1", "userId": "usr_1", "roleIds": []}
            ])))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let invites = client.get_group_invites("grp_1", 10, 0).await.unwrap();
        assert_eq!(invites.len(), 1);
        assert_eq!(invites[0].user_id.as_deref(), Some("usr_1"));
    }

    #[tokio::test]
    async fn public_profile_and_group_invite_use_current_shapes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/profile/usr_1"))
            .and(query_param("asSelf", "false"))
            .and(query_param("withGroupsAndWorlds", "false"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "usr_1", "displayName": "Alice", "bio": "VRC-VERIFY-12345678"
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/groups/grp_1/invites"))
            .and(body_json(serde_json::json!({
                "userId": "usr_1", "confirmOverrideBlock": false
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let profile = client.get_public_profile("usr_1").await.unwrap();
        assert_eq!(profile.bio.as_deref(), Some("VRC-VERIFY-12345678"));
        client
            .create_group_invite("grp_1", "usr_1", false)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn get_group_join_requests_passes_the_blocked_flag() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/requests"))
            .and(query_param("blocked", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"id": "gmem_2", "userId": "usr_2", "roleIds": []}
            ])))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let requests = client
            .get_group_join_requests("grp_1", true, 10, 0)
            .await
            .unwrap();
        assert_eq!(requests[0].user_id.as_deref(), Some("usr_2"));
    }

    #[tokio::test]
    async fn respond_group_join_request_sends_action_and_optional_block() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/groups/grp_1/requests/usr_1"))
            .and(body_json(
                serde_json::json!({"action": "reject", "block": true}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        client
            .respond_group_join_request("grp_1", "usr_1", "reject", Some(true))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn get_group_posts_unwraps_the_posts_field() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/posts"))
            .and(query_param("n", "25"))
            .and(query_param("publicOnly", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "posts": [{"id": "not_1", "title": "Hello", "text": "World"}],
                "total": 1
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let posts = client.get_group_posts("grp_1", true, 25, 0).await.unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].title.as_deref(), Some("Hello"));
    }

    #[tokio::test]
    async fn create_group_post_sends_optional_image_and_role_ids() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/groups/grp_1/posts"))
            .and(body_json(serde_json::json!({
                "title": "Hello", "text": "World", "visibility": "group",
                "sendNotification": false, "roleIds": ["grol_1"],
                "imageId": "file_1"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "not_1", "title": "Hello", "text": "World", "visibility": "group"
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let post = client
            .create_group_post(
                "grp_1",
                &NewGroupPost {
                    title: "Hello",
                    text: "World",
                    visibility: "group",
                    send_notification: false,
                    image_id: Some("file_1"),
                    role_id: Some("grol_1"),
                },
            )
            .await
            .unwrap();
        assert_eq!(post.id.as_deref(), Some("not_1"));
    }

    #[tokio::test]
    async fn delete_group_post_succeeds_on_2xx() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/groups/grp_1/posts/not_1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"success": true})),
            )
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        client.delete_group_post("grp_1", "not_1").await.unwrap();
    }

    #[tokio::test]
    async fn get_group_transferability_parses_requirements() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/transfer"))
            .and(query_param("transferTargetId", "usr_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "requirements": {
                    "groupNotMonetized": true,
                    "hasVRCPlus": false,
                    "hasVerifiedEmail": true,
                    "targetCanOwnMoreGroups": true,
                    "targetIsGroupMember": false
                }
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let transferable = client
            .get_group_transferability("grp_1", "usr_1")
            .await
            .unwrap();
        let req = transferable.requirements.unwrap();
        assert_eq!(req.group_not_monetized, Some(true));
        assert_eq!(req.has_vrc_plus, Some(false));
    }

    #[tokio::test]
    async fn group_transferability_preserves_missing_requirement_fields() {
        // The bug this guards: serde defaults made an omitted field look
        // like `false`, while Java reports a nullable Boolean as Unknown.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/transfer"))
            .and(query_param("transferTargetId", "usr_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "requirements": { "groupNotMonetized": true }
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let req = client
            .get_group_transferability("grp_1", "usr_1")
            .await
            .unwrap()
            .requirements
            .unwrap();
        assert_eq!(req.group_not_monetized, Some(true));
        assert_eq!(req.has_vrc_plus, None);
        assert_eq!(req.has_verified_email, None);
    }

    #[tokio::test]
    async fn initiate_and_cancel_group_transfer_succeed_on_2xx() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/groups/grp_1/transfer"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"success": true})),
            )
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/groups/grp_1/transfer"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"success": true})),
            )
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        client
            .initiate_or_accept_group_transfer("grp_1", "usr_1")
            .await
            .unwrap();
        client.cancel_group_transfer("grp_1").await.unwrap();
    }

    #[tokio::test]
    async fn search_worlds_passes_the_search_query_and_n_param() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/worlds"))
            .and(query_param("search", "castle"))
            .and(query_param("n", "10"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"id": "wrld_1", "name": "Castle World"}
            ])))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let results = client.search_worlds("castle", 10, 0).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "Castle World");
    }

    #[tokio::test]
    async fn search_users_parses_limited_user_search_shape() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users"))
            .and(query_param("search", "alice"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"id": "usr_1", "displayName": "Alice", "iconUrl": "https://example.com/a.png"}
            ])))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let results = client.search_users("alice", 25, 0).await.unwrap();
        assert_eq!(results[0].display_name.as_deref(), Some("Alice"));
        assert_eq!(
            results[0].icon_url.as_deref(),
            Some("https://example.com/a.png")
        );
    }

    #[tokio::test]
    async fn search_groups_passes_the_query_param() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups"))
            .and(query_param("query", "moderators"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"id": "grp_1", "name": "Moderators Group", "memberCount": 5}
            ])))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let results = client.search_groups("moderators", 25, 0).await.unwrap();
        assert_eq!(results[0].name, "Moderators Group");
        assert_eq!(results[0].member_count, 5);
    }

    #[tokio::test]
    async fn audit_query_passes_filters_and_sorts_oldest_first() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/auditLogs"))
            .and(query_param("n", "100"))
            .and(query_param("offset", "0"))
            .and(query_param("startDate", "2026-01-01T00:00:00+00:00"))
            .and(query_param("endDate", "2026-01-02T00:00:00+00:00"))
            .and(query_param("actorIds", "usr_actor"))
            .and(query_param("eventTypes", "group.user.ban"))
            .and(query_param("targetIds", "usr_target"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [
                    {
                        "id": "gaud_new",
                        "groupId": "grp_1",
                        "createdAt": "2026-01-01T12:00:00Z",
                        "eventType": "group.user.ban"
                    },
                    {
                        "id": "gaud_old",
                        "groupId": "grp_1",
                        "createdAt": "2026-01-01T10:00:00Z",
                        "eventType": "group.user.ban"
                    }
                ],
                "totalCount": 2,
                "hasNext": false
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let start = "2026-01-01T00:00:00Z".parse().unwrap();
        let end = "2026-01-02T00:00:00Z".parse().unwrap();
        let entries = client
            .query_group_audit_logs(
                "grp_1",
                &GroupAuditLogFilter::between(start, end)
                    .by_actors("usr_actor")
                    .of_types("group.user.ban")
                    .about_targets("usr_target"),
            )
            .await
            .unwrap();
        assert_eq!(entries[0].id, "gaud_old");
        assert_eq!(entries[1].id, "gaud_new");
    }

    #[tokio::test]
    async fn create_instance_posts_the_complete_picker_payload() {
        let server = MockServer::start().await;
        let request = serde_json::json!({
            "worldId": "wrld_1",
            "ownerId": "grp_1",
            "type": "group",
            "region": "us",
            "groupAccessType": "public",
            "minimumAvatarPerformance": "Good"
        });
        Mock::given(method("POST"))
            .and(path("/instances"))
            .and(body_json(&request))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "wrld_1:12345~group(grp_1)",
                "worldId": "wrld_1",
                "instanceId": "12345~group(grp_1)"
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let instance = client.create_instance(&request).await.unwrap();
        assert_eq!(instance.instance_id.as_deref(), Some("12345~group(grp_1)"));
    }

    #[tokio::test]
    async fn audit_rate_limit_pauses_every_following_vrchat_request() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/auditLogs"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("retry-after", "1")
                    .set_body_json(serde_json::json!({})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/auth/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "usr_1"
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let error = client
            .get_group_audit_logs("grp_1", 1, 0)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            VrChatError::Api {
                status: StatusCode::TOO_MANY_REQUESTS,
                ..
            }
        ));
        assert!(client.limiter.is_backing_off());

        let blocked = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            client.get_current_user(),
        )
        .await;
        assert!(
            blocked.is_err(),
            "the next request must share audit's backoff"
        );
    }

    #[tokio::test]
    async fn a_rate_limited_request_is_asked_again_after_the_wait() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/usr_1"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/usr_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "usr_1",
                "displayName": "Someone"
            })))
            .mount(&server)
            .await;

        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let started = std::time::Instant::now();
        let user = client.get_user("usr_1").await.expect("the second answer is the one that counts");
        assert_eq!(user.display_name.as_deref(), Some("Someone"));
        assert!(started.elapsed() >= std::time::Duration::from_millis(900), "it waited as asked first");
    }

    #[tokio::test]
    async fn an_empty_audit_page_ends_the_query_even_if_more_is_promised() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/groups/grp_1/auditLogs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [],
                "totalCount": 0,
                "hasNext": true
            })))
            .expect(1)
            .mount(&server)
            .await;
        let client = VrChatClient::with_base_url(&server.uri()).unwrap();
        let entries = client
            .query_group_audit_logs("grp_1", &GroupAuditLogFilter::default())
            .await
            .unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn every_client_request_uses_the_global_limiter() {
        let raw_send = [".", "send", "()"].concat();
        assert!(
            !include_str!("client.rs").contains(&raw_send),
            "raw HTTP sends must live only inside SendLimited"
        );
    }

    #[test]
    fn an_undescribed_role_is_not_read_as_no_permission() {
        let role = |id: &str, permissions: &[&str]| crate::models::GroupRole {
            id: id.to_string(),
            group_id: None,
            name: id.to_string(),
            description: None,
            permissions: Some(permissions.iter().map(|p| p.to_string()).collect()),
            ..serde_json::from_str::<crate::models::GroupRole>(r#"{"id":"x","name":"x"}"#).unwrap()
        };
        let moderator = ["group-bans-manage"];
        let held = vec!["grol_mod".to_string()];
        // Roles missing from the response entirely, or this role missing.
        let held = Some(held.as_slice());
        assert!(super::roles_grant_any(None, held, &moderator).is_err());
        assert!(super::roles_grant_any(Some(&[role("grol_other", &[])]), held, &moderator).is_err());
        // Which roles they have, or what theirs allows, left out.
        assert!(super::roles_grant_any(Some(&[role("grol_mod", &[])]), None, &moderator).is_err());
        let silent = crate::models::GroupRole { permissions: None, ..role("grol_mod", &[]) };
        assert!(super::roles_grant_any(Some(&[silent]), held, &moderator).is_err());
        // Described and granting, described and not granting, no roles at all.
        assert_eq!(super::roles_grant_any(Some(&[role("grol_mod", &["group-bans-manage"])]), held, &moderator), Ok(true));
        assert_eq!(super::roles_grant_any(Some(&[role("grol_mod", &["group-galleries-manage"])]), held, &moderator), Ok(false));
        assert_eq!(super::roles_grant_any(None, Some(&[]), &moderator), Ok(false));
    }
}
