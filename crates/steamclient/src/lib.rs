//! A `steamclient.so` of our own, so that games using the Steamworks API
//! start without the official client.
//!
//! A game's `libsteam_api.so` (or Proton's bridge, for Windows games) loads
//! `~/.steam/sdk64/steamclient.so`. rusty-vapor gives each game a private
//! `~/.steam` where that file is this library (see `steam-core`'s
//! `steam_home`). The library connects to rusty-vapor over the socket named in
//! the game's environment, gets a snapshot of the account and the game
//! ([`game_ipc::Session`]), and answers most calls from it.
//!
//! The Steamworks API is C++: each interface is an object whose first field
//! points to a table of methods. This library builds those tables itself, one
//! per interface version, from the method order in the `interfaces` module.
//! Methods we don't implement return 0, `false` or `""`. Versions we don't
//! implement get an object whose methods all return 0, so that a game calling
//! them doesn't crash.
//!
//! Only Linux on x86-64 has the library; elsewhere this crate is empty.

/// Writes a line to the game's output, which rusty-vapor keeps in the game's log.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!("rusty-vapor steamclient: {}", format_args!($($arg)*))
    };
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod app_ticket;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod apps;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod auth;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod callbacks;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod client;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod exports;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod friends;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod interfaces;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod leaderboards;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod remote_storage;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod session;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod stats;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod user;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod utils;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use exports::*;

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests;
