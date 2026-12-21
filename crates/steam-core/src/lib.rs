//! Session logic shared by the UI: login state machine, library loading and caching.
//!
//! The UI talks to a background [`client`] task: it sends [`Command`]s and
//! receives [`Update`]s. Nothing here depends on the UI toolkit.

pub mod art;
pub mod auth_tickets;
pub mod auto_cloud;
pub mod avatars;
pub mod cache;
pub mod chat;
pub mod client;
pub mod cloud;
pub mod compat;
pub mod depots;
pub mod dirs;
pub mod favourites;
pub mod friends;
pub mod game_settings;
pub mod games;
pub mod installer;
pub mod installs;
#[cfg(target_os = "linux")]
pub mod ipc;
pub mod launch;
pub mod launch_line;
pub mod leaderboards;
pub mod library;
#[cfg(target_os = "linux")]
mod notify;
#[cfg(target_os = "linux")]
pub mod personas;
pub mod played;
pub mod runner;
pub mod social;
pub mod stats;
pub mod steam_home;
pub mod store;
pub mod syncs;
pub mod tickets;
pub mod vdf;

pub use client::{Command, CommandSender, Update, spawn};
pub use game_ipc::Achievement;
pub use library::{AppKind, OwnedApp};
