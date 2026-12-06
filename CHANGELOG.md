# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Connection to Steam CM servers over WebSocket, with server discovery and heartbeats
- Login with password and Steam Guard (email code, mobile code or mobile approval), or by QR code
- Saved login in the OS keyring
- Desktop app with sign-in screens and a searchable game library (games and
  demos; tools, apps and DLC behind a checkbox)
- Library cache on disk: the library from last time shows at once on start, even
  offline, and only packages and apps that changed since are fetched again.
  Signing out deletes it.
- Installing games from the library, with progress and download speed. Installs
  can be paused and resumed (also after a restart, a sign-out or a lost
  connection) without downloading finished parts again.
- Updates: an installed game shows "Update" when Steam has a newer build, and
  updating downloads only the parts that changed.
- Uninstalling games.
- Games go into rusty-vapor's own library folder, laid out like the official
  client's. `RUSTY_VAPOR_LIBRARY` overrides the location.
- On Linux and macOS, games with no native build install their Windows build,
  marked "Windows version".
- Playing installed games: "Play" starts a game (with "More…" for its other
  launch options) and "Stop" closes it. Steam shows the account as in-game and
  counts playtime. Starting works offline too.
- On Linux, Windows versions run through a Proton build found on this machine
  (from the official client or `~/.local/share/rusty-vapor/compat`), picked per
  game. Each game gets its own Wine prefix.
- Native Linux games that ask for a Steam Linux Runtime (such as "sniper") run
  inside it, when the official client has it installed.
- Each game's output goes to a log file in `~/.local/share/rusty-vapor/logs`.
  A game that closes right after starting says so, with the log's path.
- Games that use the Steamworks API are marked "May need Steam", as they
  usually only start while a Steam client is running.

### Changed

- The saved login is stored in the OS keyring under `rusty-vapor` instead of
  `amazing-steam`. An existing login is moved over automatically on first start.

[Unreleased]: https://github.com/janzezno/rusty-vapor/commits/main
