//! Rust port of Celeste's VRChat API client (`ScarletVRChat*`).
//!
//! Java uses the generated `vrchatapi-java` client, which covers the whole
//! VRChat API. [`client::VrChatClient`] is written by hand and has only what
//! Celeste uses (see its module docs for why). Beside it are VRChat's own
//! way of encoding a sign-in ([`basic_auth`]) and two-factor codes
//! ([`totp`]), the log the game writes ([`log_tail`]), and starting the game
//! ([`launch`], [`managed_clients`]).

pub mod basic_auth;
pub mod client;
pub mod entity_cache;
pub mod log_tail;
pub mod launch;
pub mod managed_clients;
pub mod models;
pub mod rate_limit;
pub mod tolerant;
pub mod totp;
