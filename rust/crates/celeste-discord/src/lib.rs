//! Rust port of `net.sybyline.scarlet.server.discord` (JDA -> serenity).
//!
//! [`client::build_client`] makes the serenity client and keeps it
//! connected. [`handler::Handler`] receives what Discord sends and hands
//! slash commands to [`commands`] and buttons, menus and forms to
//! [`interactions`]. [`events`] is the other direction: what Celeste posts by
//! itself, from the VRChat log, the group's audit log and the clock.
//! [`commands::version`] is the smallest command, for the shape of one.

pub mod setup_guide;
pub mod avatar_search;
pub mod client;
pub mod commands;
pub mod data;
pub mod events;
pub mod health;
pub mod handler;
pub mod interactions;
pub mod permissions;
pub mod pending_moderation;
pub mod token;
pub mod url_guard;
pub mod voice_tts;
