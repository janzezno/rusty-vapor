# rusty-vapor

[![CI](https://github.com/janzezno/rusty-vapor/actions/workflows/ci.yml/badge.svg)](https://github.com/janzezno/rusty-vapor/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![MSRV 1.90](https://img.shields.io/badge/rustc-1.90+-orange.svg)](Cargo.toml)

A lightweight desktop client for the Steam network, written in Rust.

The goal is the same features as the official client with far less CPU and memory:
a native GPU-drawn UI (iced) and no embedded web browser.

> Not affiliated with or endorsed by Valve Corporation. "Steam" is a trademark of Valve.
> Third-party clients go against the letter of the Steam Subscriber Agreement:
> test with an account you can afford to lose.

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
  (marked "Windows version"), ready for running through Proton later.

Next: launching games.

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
| `steam-core` | Background client task (sign-in, reconnects), library loading and cache, install queue and library folder, VDF |
| `app` | The iced desktop app (binary `rusty-vapor`) |

## Building and running

Needs Rust 1.90 or newer. No system `protoc` or other native libraries are required.
Linux, Windows and macOS are built and tested in CI.

```sh
git clone https://github.com/janzezno/rusty-vapor
cd rusty-vapor
cargo run -p app --release
```

The binary ends up at `target/release/rusty-vapor`. Set `RUST_LOG=debug` for verbose logs.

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
