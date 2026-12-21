# rusty-vapor

[![CI](https://github.com/janzezno/rusty-vapor/actions/workflows/ci.yml/badge.svg)](https://github.com/janzezno/rusty-vapor/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![MSRV 1.90](https://img.shields.io/badge/rustc-1.90+-orange.svg)](Cargo.toml)

A lightweight desktop client for the Steam network, written in Rust.

The goal is the same features as the official client with far less CPU and memory:
a native GPU-drawn UI (iced) and no embedded web browser.

![The rusty-vapor library: recently played games above a cover grid, with the friends panel on the right](docs/screenshot.png)

> Not affiliated with or endorsed by Valve Corporation. "Steam" is a trademark of Valve.

## Status

Early. Working today:

- Connecting to Steam's CM servers over WebSocket, with heartbeats
- Login with password + Steam Guard (email or mobile code, mobile approval) or QR code
- Remembering the login in the OS keyring
- Desktop app (`cargo run -p app --release`): sign-in screens and a searchable game library
- Library cache: the library shows at once on start (offline too), and only
  what changed since last time is fetched from Steam
- Installing, updating and uninstalling games, with progress, pause and resume.
  On Linux and macOS, games without a native build get their Windows build
  (marked "Windows version"). The Downloads page shows the current download
  with a graph of its network and disk speeds.
- A page for each game with its latest announcements and store screenshots.
- A Properties dialog for each game: launch options, how Play starts it, its
  compatibility tool, and its installed files (size, browse the folder, verify
  files, uninstall). Verifying downloads again only what is damaged or missing.
- A saved download bandwidth limit in Settings, applied to content server downloads.
- Playing installed games, and stopping them. Windows versions run through a
  Proton build that is already installed (see below), chosen per game. While a
  game runs, Steam shows you as in-game and counts playtime.
- A friends panel: who is in game (and what), online or offline, with avatars
  and your nicknames for them, and your own status (Online, Away, Invisible,
  Offline). Friend requests: accept, ignore, or add by friend code or profile
  link. One-to-one chat with recent history and unread counts, and (on Linux)
  a desktop notification for messages while the window isn't focused.

Most games use the Steamworks API, which expects a running Steam client. On
Linux (x86-64), rusty-vapor gives these games a stand-in of its own,
`libsteamclient.so`, so they start without the official client and see your
account, the DLC you own and where games are installed. Games wrapped in
Steam's DRM get their ownership ticket, fetched when you start them while
signed in and kept for offline starts. Achievements and stats work while
signed in: games read them, and what they unlock or change is kept on Steam;
an unlocked achievement shows as a desktop notification. While you're
signed in, games also get auth session tickets, which most online
multiplayer games use to prove who you are to their servers, and
leaderboards: games can find them, post your score, and show the top
scores, those around yours and your friends', with the players' names.
The game page shows the signed-in player's achievement progress and can refresh it.
Games that save through Steam Cloud's API have their saves synced with Steam
Cloud before they start and after they exit, and you're asked which copy to
keep when both changed. Auto-Cloud saves, which games keep in their own
folders (under Proton, in the game's Wine prefix), sync the same way, with or
without the stand-in. Not there yet: stats while offline, other players'
avatars, Workshop files attached to leaderboard scores, and checking
players' tickets in games that host through Steam's game server API. Each
game gets the stand-in through a private view of `~/.steam`, which needs unprivileged user namespaces (allowed on Arch and Fedora, restricted
by default on Ubuntu 24.04). Where it can't be used, Steamworks games are marked
"May need Steam" and need the official client running.

### Proton

rusty-vapor doesn't download Proton. It uses the builds the official client
installed (Valve's Proton, and tools like GE-Proton in `compatibilitytools.d`),
together with the Steam Linux Runtime each one needs. You can also put a Proton
build in `~/.local/share/rusty-vapor/compat/`. It only reads those folders.
Each game gets its own Wine prefix in `~/.local/share/rusty-vapor/compatdata/`.

Native Linux games that ask for a Steam Linux Runtime (most newer ones) run
inside it too, as in the official client, so they find the libraries they were
built against. If that runtime isn't installed, the game runs directly.

A game's output goes to `~/.local/share/rusty-vapor/logs/<app id>.log`; look
there when a game won't start. `cargo run -p steam-core --example compat_tools`
lists the Proton builds found.

### Where games go

Games are installed into rusty-vapor's own library folder, in the same layout
the official client uses (`steamapps/common/<game>`, `appmanifest_<id>.acf`):

| OS | Folder |
|---|---|
| Linux | `~/.local/share/rusty-vapor/library` (or `$XDG_DATA_HOME/rusty-vapor/library`) |
| macOS | `~/Library/Application Support/rusty-vapor/library` |
| Windows | `%LOCALAPPDATA%\rusty-vapor\library` |

Set `RUSTY_VAPOR_LIBRARY` to use another folder. rusty-vapor never writes to
the official client's folders.

## Layout

| Crate | What it does |
|---|---|
| `steam-proto` | Message types generated from the vendored `.proto` files |
| `steam-net` | Server discovery, packet framing, connection, request/response matching |
| `steam-auth` | Login flow and token storage |
| `steam-content` | Depot keys, manifests, CDN chunk downloads (decrypt, decompress, verify), writing installs |
| `steam-core` | Background client task (sign-in, reconnects), library loading and cache, install queue and library folder, launching games and Proton, VDF |
| `game-ipc` | Messages between rusty-vapor and the stand-in `steamclient` games load |
| `steamclient` | The stand-in `libsteamclient.so`: Steamworks interfaces answered from rusty-vapor |
| `app` | The iced desktop app (binary `rusty-vapor`) |

## Downloading

Each [release](https://github.com/janzezno/rusty-vapor/releases) has a build
for Linux on x86-64 (glibc 2.35 or newer), `rusty-vapor-<version>-x86_64-linux.tar.gz`,
with a `.sha256` checksum beside it. Unpack it and run `./rusty-vapor`. Keep
`libsteamclient.so` in the same folder: games are given it from there. For
Windows on x86-64 there is `rusty-vapor-<version>-x86_64-windows.zip`, also
with a `.sha256`: unpack it and run `rusty-vapor.exe`. For macOS, build from
source. The licences of the third-party crates built into each are in
`THIRD-PARTY-LICENSES.txt`.

## Building and running

Needs Rust 1.90 or newer. No system `protoc` or other native libraries are required.
Linux, Windows and macOS are built and tested in CI.

```sh
git clone https://github.com/janzezno/rusty-vapor
cd rusty-vapor
cargo build --release
cargo run -p app --release
```

The binary ends up at `target/release/rusty-vapor`, next to `libsteamclient.so`,
where it looks for it (or set `RUSTY_VAPOR_STEAMCLIENT` to its path).
`cargo run -p app` alone doesn't build `libsteamclient.so`. Set `RUST_LOG=debug` for verbose logs.

## Testing

```sh
cargo test --workspace                 # offline tests
cargo test --workspace -- --ignored    # also the live tests against Steam (no account needed)
cargo run -p steam-auth --example login          # interactive login
cargo run -p steam-auth --example login -- --qr  # login by QR code
```

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md); for security
problems, see [SECURITY.md](SECURITY.md).

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.

The vendored protobuf definitions in `crates/steam-proto/proto` come from
[SteamDatabase/Protobufs](https://github.com/SteamDatabase/Protobufs) and are public domain.
