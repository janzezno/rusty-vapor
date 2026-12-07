# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- The app uses the Catppuccin Mocha palette with Mauve as the accent. Buttons
  filled with the accent have dark text, Play is a plain accent button without
  a gradient, and letter tiles take the palette's colours. "Friends & chat" is
  neutral while the list is open, so only its unread count is in the accent.
- The page and the friends list are rounded panels set off from the window, in
  separate tones. Purple is kept for the main buttons and the current page:
  selected filters and hovered covers are now neutral, and the friends list's
  group headings no longer repeat the status colours.
- Every cover in the library grid has the game's title under it (up to two
  lines), not only on hover.
- The "Installed" shelf has smaller covers of one size and a line under it, and
  only shows with four or more installed games; a "See all" link opens the
  Installed filter when they don't all fit.
- A game without a cover gets one made from its hero art, with its name on it,
  before falling back to a plain colour.
- A demo of a game you own is listed right after that game, and its badge names
  the game. Older demos that only give `demoofappid` are recognised too.
- "Tools & DLC" is a checkbox beside the filter chips instead of a fourth chip.
- Covers in the library grid have more room between them (20 px) and aim for
  190 px wide.
- The "All games" heading stays at the top of the grid while you scroll
  through it, and the bottom of the grid and the list fades into the page
  until the end is reached.

### Fixed

- Installing or updating a game refuses existing linked directories that would
  lead writes or deletes outside its library folder, and refuses linked partial
  download files.
- Library and update checks run without holding up game, download and social
  commands while Steam responds.
- Signing in with a QR code shows the code, not a prompt for a mobile app code,
  and draws it black on white; the dark theme had drawn it inverted.
- The sign-in screens are centred in their card.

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
  counts playtime. Starting works offline too. File names in Steam's launch
  options are matched ignoring case, as on Windows.
- On Linux, Windows versions run through a Proton build found on this machine
  (from the official client or `~/.local/share/rusty-vapor/compat`), picked per
  game. Each game gets its own Wine prefix.
- Native Linux games that ask for a Steam Linux Runtime (such as "sniper") run
  inside it, when the official client has it installed.
- Each game's output goes to a log file in `~/.local/share/rusty-vapor/logs`.
  A game that closes right after starting says so, with the log's path.
- On Linux (x86-64), games that use the Steamworks API start without the
  official client: rusty-vapor gives them its own `libsteamclient.so`, which
  tells them about the account, owned DLC, installed games and the language,
  and when rusty-vapor signs in or out. Each game sees it through a private
  `~/.steam`, so the official client's folder is never touched. 32-bit
  Windows games run in Proton's WoW64 mode so that they get it too. Where that
  isn't possible, such games are marked "May need Steam".
- Games wrapped in Steam's DRM start through rusty-vapor: when a game starts,
  rusty-vapor asks Steam for its ownership ticket and hands it to the game.
  The ticket is kept in `~/.local/share/rusty-vapor/tickets`, so such games
  also start offline later, until the ticket expires.
- Achievements and stats in games, while signed in: a game gets the player's
  stats and achievements when it starts, and those it changes or unlocks are
  kept on Steam. An unlocked achievement shows as a desktop notification, in
  place of the official client's in-game overlay. Leaderboards, global stats and stats while offline are not
  done yet.
- Friends: a panel beside the library lists friends who are in game (and
  what they play), online and offline, with their avatars and the nicknames
  you gave them. Signing in shows you as Online. You can pick Away, Invisible
  or Offline instead, and the choice is kept for next time. Picking Offline
  signs in to Steam again without a status, as Steam keeps an online session
  online. Avatars are cached in `~/.cache/rusty-vapor/avatars`.
- Friend requests: requests you got show at the top of the friends panel with
  Accept and Ignore, and those you sent with Cancel. "Add friend" takes a
  friend code, a SteamID or a steamcommunity.com profile link.
- Chat with friends: clicking a friend opens the chat in the panel, with the
  recent messages Steam keeps. Messages show as plain text (links keep their
  address, emoticons and stickers show as `:name:`). Unread messages are
  counted on each friend and on the Friends button, and reading a chat here
  marks it read on Steam's other clients too. A friend's typing shows for a
  few seconds. On Linux, a message that arrives while the window isn't focused
  shows as a desktop notification, one per friend.
- Game artwork from Steam's image CDN. The library list shows each game's
  icon. Covers, hero banners and logos are fetched the same way for the views
  that will use them. Pictures are fetched only for what is on screen, shrunk
  to the size they are shown at, and kept in `~/.cache/rusty-vapor/art`;
  pictures Steam doesn't have are remembered, so they aren't asked for again.
  The library cache is fetched again in full once, to learn where each game's
  pictures are.
- Library as a grid of covers (the default; the list is one click away), with a
  shelf of installed games on top. Games without a cover get a coloured tile with
  their name. Hovering a cover shows its Play, Install, Pause or Stop button; badges
  mark updates, Windows builds and running games. Filter chips (All, Installed,
  Not installed, Tools & DLC) and a sort (A–Z, Installed first) work in both views.
- A page for each game (click a cover or a row): hero banner with the logo, a big
  Play / Install / Update / Resume button with progress, launch options, the
  compatibility tool and uninstall under "Manage", and the friends who are
  playing it right now. News, screenshots, playtime and achievements are
  placeholders for now.
- "Recently played" at the top of the library grid: the game started last gets
  a wide card with its hero art, logo, Play button and when it was played,
  followed by covers of up to six games played before it. It shows with "All"
  and no search, and only once a game has been started. A game in this row is
  not repeated on the "Installed" shelf.
- A game's page shows when it was last played ("Yesterday", "3 days ago").
  Steam's app info has no playtime, so this counts only starts from rusty-vapor
  on this machine. The times are kept in `~/.local/share/rusty-vapor/played.vdf`.

### Changed

- The saved login is stored in the OS keyring under `rusty-vapor` instead of
  `amazing-steam`. An existing login is moved over automatically on first start.
- New look: a dark theme with a purple accent, the Inter typeface and Lucide
  icons (both bundled under `crates/app/assets/fonts`, with their licences). A
  nav rail on the left switches between Library, Store, Downloads and Settings
  (the last three are placeholders for now), and a status bar at the bottom
  shows the current download and opens the friends panel. Library rows show a
  game's actions in place of plain buttons, with Install appearing on hover.
  The friends panel shows status dots on avatars, and incoming friend requests
  fold into one row. The sign-in screens were redone to match.
- Your online status is now set from the account chip at the bottom of the nav
  rail; the friends panel no longer repeats your name and avatar. Covers in the
  library grid no longer say "Windows" (the list view and game page still do),
  and each colour now means one thing: purple to act, green for playing, blue
  for online.

[Unreleased]: https://github.com/janzezno/rusty-vapor/commits/main
