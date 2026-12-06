//! Session logic shared by the UI: login state machine, library loading and caching.
//!
//! The UI talks to a background [`client`] task: it sends [`Command`]s and
//! receives [`Update`]s. Nothing here depends on the UI toolkit.

pub mod cache;
pub mod client;
pub mod compat;
pub mod depots;
pub mod dirs;
pub mod games;
pub mod installer;
pub mod installs;
#[cfg(target_os = "linux")]
pub mod ipc;
pub mod launch;
pub mod library;
#[cfg(target_os = "linux")]
mod notify;
pub mod runner;
pub mod stats;
pub mod steam_home;
pub mod tickets;
pub mod vdf;

pub use client::{Command, CommandSender, Update, spawn};
pub use library::{AppKind, OwnedApp};
