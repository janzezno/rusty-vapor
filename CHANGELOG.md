# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Games started from rusty-vapor get auth session tickets while you're signed
  in, so online multiplayer games that use them can prove who you are to a
  server, another player or their web service. Games that host a match can
  also have Steam check other players' tickets.
- Games started from rusty-vapor can use their Steam leaderboards while
  you're signed in: find or create one, post your score with its details,
  and show the top scores, the ones around yours, your friends' or chosen
  players'. Offline, a game hears at once that the leaderboard can't be
  reached instead of waiting.
- Games started from rusty-vapor can show other players' names while
  you're signed in, such as everyone on a leaderboard, not only yours.

## [0.2.1] - 2026-12-13

### Added

- Each release also has a build for Windows on x86-64 to download, as a zip
  with `rusty-vapor.exe` and `THIRD-PARTY-LICENSES.txt`. It opens no console
  window.
- Right-click opens a menu of what you can do with the thing under the
  pointer. On a game's cover, list row or page banner: play (with every
  launch option), stop, install, pause or resume, open its page, mark it as a
  favourite, Properties, browse its files, verify them, view it in the store,
  copy its app ID, and uninstall (asking first). On a screenshot: view it
  larger, open the full-size picture in the browser, or copy its link. On
  news, a friend, a friend request, a chat message or a download: the matching
  actions, including copying a friend code or a message's text.

### Changed

- Wording on the game page and Downloads is clearer: the platform reads
  "Linux" instead of "linux", a "—" for last played or playtime says why on
  hover, a game with no launch options set reads "Starts with its default
  settings", and the empty Downloads page and empty chat no longer repeat
  the status line or leave you with nothing to do.
- On a window narrower than 1200 pixels, the friends panel shrinks to a
  column of faces, so the page keeps its room. A face opens that chat, and
  the button above them opens the full list; both open over the page.
- On a narrow page, a game's Play button and its heart and gear share one
  line, and the facts (platform, size, last played) sit on a line under
  them instead of wrapping into a column.
- The library's filters are two groups that look like what they do:
  All / Installed / Not installed / Favourites is one joined control, since
  only one applies, and the kinds (Games, DLC and so on) are separate chips
  with a check while shown. On a narrow page the kinds move to a second line
  together.
- On a wide window, a short shelf of covers sits beside the one above it,
  such as Favourites beside Recently played, instead of taking a line of its
  own.
- On a wide window, the list view says when each game was last played, in a
  column after its name.

## [0.2.0] - 2026-12-13

### Added

- The heart on a game's page marks it as a favourite, and pressing it again
  unmarks it. Once a game is a favourite, the library gets a **Favourites**
  chip and a Favourites shelf of covers above the Installed one; the games
  stay in the full grid too. Favourites are kept on this computer, in
  `favourites.vdf` next to the play times, and survive signing out.
- **Properties** on a game's page, and a gear on its row in the List view,
  open a dialog with the game's launch options, which way Play starts it, its
  compatibility tool, and its installed files (size, folder, browse, verify
  files and uninstall). Esc or a click outside closes it. The game page's
  Size now shows how much room the game takes.
- **Browse local files** on a game's page opens its install folder in the
  file manager.
- **Verify files** on a game's page checks every installed file against
  Steam's file list and downloads again only the parts that are damaged or
  missing. The game stays playable while a check is paused or has failed,
  and checking again carries on where it stopped.
- The game that is downloading shows as a banner on the Downloads page: its
  picture and logo with a graph of the last three minutes along the foot
  (network speed as bars, disk write speed as a line, the bandwidth limit
  dashed), and beside it the network, peak and disk speeds, the progress
  and a pause button. A paused download stays on the banner, with a resume
  button, until another game starts downloading. Hovering a bar of the graph
  shows the download and disk write speeds for those seconds.
- Saves made through Steam Cloud's API are synced with Steam Cloud while
  you're signed in: before a game starts, so it gets saves made on other
  computers, and after it exits. When the saves changed both here and in the
  cloud, a dialog shows both copies and asks which to keep. When a sync
  fails, it offers to try again or play anyway. Games started offline sync
  next time.
- Auto-Cloud saves, which games keep in their own folders, sync the same
  way, also for games that don't use the Steamworks API. Under Proton they
  are kept in the game's Wine prefix, which is made for them if the game
  never ran here. On Windows they use the system's user folders, including
  redirected ones. A save missing here before a game starts is downloaded
  again rather than deleted from the cloud.
- A game's page shows the developer's latest announcements and the store
  page's screenshots in place of the "Coming later" cards. An announcement
  opens in the browser. A screenshot opens large over the page; the arrow
  keys step through them and Esc closes it. Both are fetched when the page
  opens and kept on this computer for six hours.

### Changed

- The library's "Tools & DLC" checkbox is now a row of toggles for Games, DLC,
  Demos, Software and Tools. Games, DLC and demos are listed by default and
  tools and software are left out. DLC is listed right after its game, like
  demos.
- The speed shown for a download, in the status bar and on the library and
  game pages, is now the download speed from the servers. It was the speed
  files were written to disk, which runs higher because downloads are
  compressed.
- The Linux download now includes `THIRD-PARTY-LICENSES.txt`, with the
  licence of every crate built into the app and `libsteamclient.so`.

### Fixed

- Covers no longer pop in late when you scroll back to them, and the
  pictures already downloaded show together at startup instead of a few at
  a time. Up to 64 MB of decoded pictures stay in memory for this.
- Games whose depot leaves the executable flag off a program that a launch
  script runs, such as Satisfactory Modeler, no longer fail with exit status
  126. Installed files are now all executable, as in the official client.
- A game that connected to `libsteamclient.so` just as its stats arrived
  could get `UserStatsReceived_t` twice.
- A chat message with tags nested thousands deep crashed rusty-vapor. Tags
  past 32 levels now show as text.
- An update that moves a file from one of a game's depots to another no
  longer deletes that file after writing it.
- A file that Steam's file list gives a size but no data is written at that
  size, so **Verify files** no longer reports it as damaged.
- Games that save through Steam Cloud's API (`ISteamRemoteStorage`) can save
  and load again under `libsteamclient.so`. Their files are kept in
  `userdata/<account>/<app>/remote/` in rusty-vapor's data folder, as the
  official client keeps them.

## [0.1.0] - 2026-12-07

The first release.

### Added

- Connection to Steam CM servers over WebSocket, with server discovery and
  heartbeats.
- Login with password and Steam Guard (email code, mobile code or mobile
  approval), or by scanning a QR code with the Steam mobile app. The login is
  saved in the OS keyring.
- Desktop app with sign-in screens and a nav rail for Library, Downloads and
  Settings. Your account and online status sit in a chip at the foot of the
  rail, and a status bar at the bottom shows the current download and opens
  the friends panel.
- Catppuccin Mocha look with a Mauve accent, the Inter typeface and Lucide
  icons (both bundled under `crates/app/assets/fonts`, with their licences).
  The page and the friends list are rounded panels set off from the window.
  Each colour means one thing: the accent to act and for the current page,
  green for playing, blue for online. Narrow windows and long names wrap or
  are clipped instead of running off the edge.
- Library as a grid of covers (the default) or a list, searchable, with filter
  chips (All, Installed, Not installed), a "Tools & DLC" checkbox and a sort
  (A–Z, Installed first). Every cover has the game's title under it, and
  hovering shows its Play, Install, Pause or Stop button. Badges mark updates,
  running games and games that didn't start. A game without a cover gets one
  made from its hero art, or a coloured tile with its name. A demo of a game
  you own is listed right after that game. The "All games" heading stays at
  the top while you scroll. An empty library explains why it is empty.
- "Recently played" at the top of the grid: the game started last gets a wide
  card with its hero art, logo, Play button and when it was played, followed by
  up to six games played before it. Steam's app info has no playtime, so this
  counts only starts from rusty-vapor on this machine, kept in
  `~/.local/share/rusty-vapor/played.vdf`.
- An "Installed" shelf of smaller covers above the grid, shown with four or more
  installed games, with "See all" when they don't all fit.
- Library cache on disk: the library from last time shows at once on start, even
  offline, and only packages and apps that changed since are fetched again.
  Signing out deletes it.
- Game artwork from Steam's image CDN, fetched only for what is on screen, shrunk
  to the size it is shown at, and kept in `~/.cache/rusty-vapor/art`.
- A page for each game: hero banner with the logo, a big Play / Install /
  Update / Resume button with progress, when it was last played, launch
  options, the compatibility tool and uninstall, the friends playing it right
  now, and your achievement progress with each achievement (hidden ones stay
  hidden until unlocked). News and screenshots are placeholders for now.
- Installing games, with progress and download speed. Installs can be paused and
  resumed (also after a restart, a sign-out or a lost connection) without
  downloading finished parts again. Installing refuses linked directories and
  files that would lead writes or deletes outside the library folder.
- Updates: an installed game shows "Update" when Steam has a newer build, and
  updating downloads only the parts that changed.
- Uninstalling games.
- A Downloads page with the current download, its speed, and what is queued,
  paused, failed or finished this session.
- A Settings page with the library folder, the Proton builds found, which
  installed games use the Steamworks shim, the signed-in account and a download
  bandwidth limit, which is saved and applies at once.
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
  place of the official client's in-game overlay. Leaderboards, global stats
  and stats while offline are not done yet.
- Friends: a panel beside the library lists friends who are in game (and
  what they play), online and offline, with their avatars and the nicknames
  you gave them. Signing in shows you as Online. You can pick Away, Invisible
  or Offline instead, and the choice is kept for next time. Avatars are cached
  in `~/.cache/rusty-vapor/avatars`.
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

[Unreleased]: https://github.com/janzezno/rusty-vapor/compare/v0.2.1...HEAD
[0.2.1]: https://github.com/janzezno/rusty-vapor/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/janzezno/rusty-vapor/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/janzezno/rusty-vapor/releases/tag/v0.1.0
