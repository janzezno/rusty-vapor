# How games find a Steam client (notes for the steamclient shim)

Findings from reading the binaries installed on a Linux machine (December 2026):
the Steamworks API library shipped with games, the official client's
`steamclient.so`, and Proton 8 and 10. Nothing from them is copied into this
repository. These notes record what our shim has to match.

## `libsteam_api.so` (Linux, 64-bit)

`SteamAPI_Init` does this:

1. **Is a client running?** It reads `$HOME/.steam/steam.pid` (path built as
   `"%s/.steam/%s"` with `HOME` and `"steam.pid"`, then `realpath`), parses the
   number with `strtol`, and calls `kill(pid, 0)`. Any live process passes; the
   name isn't checked.
2. **Which client library?** `realpath("$HOME/.steam/sdk64")` + `"/steamclient.so"`.
   (`sdk32` for 32-bit builds. With `SteamSteamCmdMode` set, `steamcmd/linux64`.)
   In some cases it first tries a plain `dlopen("steamclient.so")` (the "Loaded
   local" message), which only finds one through `LD_LIBRARY_PATH`.
3. `dlsym(CreateInterface)`, then `CreateInterface("SteamClient017"/"020"/"021")`,
   then pipes, the global user and the `GetISteam*` getters by version string.
4. The app id comes from `SteamAppId`, else `steam_appid.txt`. `SteamGameId` is
   also read. `SteamAPI_RestartAppIfNecessary` opens `steam://run/<id>` unless
   `SteamAppId` is set (rusty-vapor sets it).

Newer SDKs (`SteamInternal_SteamAPI_Init`, `SteamAPI_InitFlat`) check every
interface version they use against the client before they report success.

Exports that games' `libsteam_api` resolves from the client: `CreateInterface`,
`Steam_BGetCallback`, `Steam_FreeLastCallback`, `Steam_GetAPICallResult`,
`Steam_ReleaseThreadLocalMemory`, `Steam_IsKnownInterface`,
`Steam_NotifyMissingInterface`, `Breakpad_SteamMiniDumpInit`,
`Breakpad_SteamSendMiniDump`, `Breakpad_SteamSetAppID`, `Breakpad_SteamSetSteamID`,
`Breakpad_SteamWriteMiniDumpSetComment`,
`Breakpad_SteamWriteMiniDumpUsingExceptionInfoWithBuildId`.
(The official `steamclient.so` also exports older `Steam_*` calls such as
`Steam_CreateSteamPipe`, `Steam_LogOn` and the `Steam_GS*` game-server set.)

## Proton

- Proton 10 `lsteamclient.so` (the Linux side of `lsteamclient.dll`) loads
  `$HOME/.steam/sdk64/steamclient.so` and calls our vtables with the Linux ABI.
  It has `wow64_*` thunks, so 32-bit Windows games can use the same 64-bit
  library, but only in Wine's new WoW64 mode (`PROTON_USE_WOW64=1`).
- By default (Proton 8 to 11, checked with 911 Operator under Proton 11) a
  32-bit Windows game uses the i386 `lsteamclient.so`, which loads
  `$HOME/.steam/sdk32/steamclient.so`. Proton turns WoW64 on by itself for a
  short list of games only.
- At startup Proton's `steam.exe` calls `steamclient_init_registry`, which
  calls `setup_steam_registry` through `SteamClient017`:
  `GetISteamUtils(pipe, "SteamUtils009")`, then `GetAppID` and
  `GetSteamUILanguage`, then `GetISteamApps(user, pipe, "STEAMAPPS_INTERFACE_VERSION008")`,
  then `GetCurrentGameLanguage` and `GetAvailableGameLanguages`.

## ABI

- x86-64 System V. `this` is the first argument, so a vtable entry is an
  `extern "C" fn(this, ...)`.
- `CSteamID ISteamUser::GetSteamID()` returns the 64-bit id in `rax`
  (Proton's thunk stores `rax` straight into its result).

## Vtable layouts

Proton's `lsteamclient.so` has one function per interface method,
`I<Interface>_<Version>_<Method>`, and each calls one vtable slot
(`call *0xNN(%rax)`, slot = `0xNN / 8`). That gives the method order of every
version Proton supports (211 in Proton 10), with no gaps for the versions we
need. To list them again:

```sh
objdump -d --no-show-raw-insn -C \
  "$HOME/.local/share/Steam/steamapps/common/Proton 10.0/files/lib/wine/x86_64-unix/lsteamclient.so" \
  | python3 -c '
import re, sys, json, collections
fn, out = None, collections.defaultdict(dict)
head = re.compile(r"^[0-9a-f]+ <(I[A-Za-z]+_([A-Za-z_]+?\d{3})_(\w+))>:$")
call = re.compile(r"(?:call|jmp)\s+\*(?:0x([0-9a-f]+))?\(%r")
for line in sys.stdin:
    m = head.match(line.strip())
    if m:
        fn = (m.group(2), m.group(3)); continue
    c = call.search(line) if fn else None
    if c:
        out[fn[0]].setdefault(fn[1], int(c.group(1) or "0", 16) // 8); fn = None
json.dump({k: dict(sorted(v.items(), key=lambda x: x[1])) for k, v in out.items()}, sys.stdout, indent=1)
'
```

Versions used by games found installed:
`SteamClient017/020/021`, `SteamUser018/022/023`,
`STEAMAPPS_INTERFACE_VERSION007/008`, `SteamUtils007/009/010`,
`SteamFriends015/017`, `STEAMUSERSTATS_INTERFACE_VERSION011/012/013`,
`STEAMREMOTESTORAGE_INTERFACE_VERSION013/016`.

The shim (`crates/steamclient`) has tables for every version Proton 10 knows
from about SDK 1.1x on: `SteamClient012`–`023`, `SteamUser012`–`023`,
`STEAMAPPS_INTERFACE_VERSION004`–`009`, `SteamUtils004`–`011` and
`SteamFriends009`–`018`. Older games still use older ones (911 Operator's
`steam_api.dll` creates its pipe through `SteamClient014`). Every other version gets an object whose
methods all return 0 (`ISteamUGC021` has the longest table, 99 methods), and
the game log names it. `Steam_IsKnownInterface` says yes to every version:
newer SDKs check each version they use and refuse to start on the first "no".

## Checked against real `libsteam_api.so` builds

With `HOME` pointing at a folder whose `.steam` holds `steam.pid` and the shim,
and a stand-in for rusty-vapor's socket, both the older SDK in Golf With Your
Friends (`SteamAPI_Init`) and the newer one in steamworks.js
(`SteamAPI_InitFlat`, which checks interface versions) start, return the
session's steam id, language, persona name and app id, run callbacks, and shut
down. At start-up they ask for `SteamController008` and `SteamInput006`, which
get the do-nothing object. `SteamAPI_Shutdown` may `dlclose` the client, so the
shim is linked with `-z nodelete`: its reader thread keeps running code from it.

## Ownership tickets (Steam's DRM)

Games wrapped in SteamStub (a `.bind` section in the `.exe`) load the client
themselves before the game's code runs, ask `GetISteamGenericInterface` for
`STEAMAPPTICKET_INTERFACE_VERSION001`, and call its only method,
`GetAppOwnershipTicketData(appid, buffer, size, &appid_at, &steamid_at,
&signature_at, &signature_size)`. Without a ticket signed by Steam they stop
with "Application load error 6:0000065432". The ticket comes from the CM
(`ClientGetAppOwnershipTicket`, EMsg 857, answered by 858), and the offsets
returned are where its fields sit: SteamID at 8, app id at 16, and the
signature right after the part whose length is the ticket's first `u32`.
rusty-vapor fetches the ticket at each start while signed in, keeps the last
one (`crates/steam-core/src/tickets.rs`), and passes it in the session.

## Auth session tickets

`ISteamUser`'s `GetAuthSessionTicket`, `GetAuthTicketForWebApi`,
`CancelAuthTicket`, `BeginAuthSession` and `EndAuthSession` are in the shim's
`auth.rs`. The tickets are made and reported to Steam by rusty-vapor
(`crates/steam-core/src/auth_tickets.rs`), never by the shim.

- After logon Steam sends game connect tokens (`ClientGameConnectTokens`,
  EMsg 779), and more as they run out. Each token is 20 bytes: a token, the
  SteamID and a time. A new connection drops the old tokens.
- A ticket (all little-endian) is the token with its `u32` length (20), a
  24-byte session header with its `u32` length (`1`, ticket type `2` for a
  session ticket or `5` for a web API one, external IP from the ownership
  ticket, internal IP `0`, ms since connecting, tickets made on this
  connection), then the ownership ticket with its `u32` length.
  `game_ipc::session_ticket` reads that layout on both sides.
- Steam hears of every ticket in use in one `ClientAuthList` (5432), sent
  whole on each change and again after reconnecting. It lists our own
  tickets and the ones other players gave a game to check (`estate` 1, with
  their SteamID). Each is named by the CRC-32 of its first 52 bytes
  (token and session header). `app_ids` names every app that had a ticket
  since rusty-vapor started, so that an app with none left gets its
  tickets dropped. Steam answers only if the list carries a job id
  (`Connection::send_job`).
- `ClientAuthListAck` (5575) names the CRCs Steam took. That posts
  `GetAuthSessionTicketResponse_t` (163: handle, `EResult`) or
  `GetTicketForWebApiResponse_t` (168: handle, `EResult`, size, 2560 bytes
  of ticket). Steam doesn't always acknowledge a ticket it took (SteamKit
  issue 1567), so after 10 s the callback says OK anyway.
- A web API ticket is reported with the service's name as `server_secret`,
  spelled `str:<name>` with a trailing NUL. The live test shows Steam takes
  it. It hasn't been checked against a web service's `AuthenticateUserTicket`.
- `GetAuthSessionTicket` must return the ticket at once, so the shim waits up
  to 6 s for rusty-vapor. rusty-vapor answers from the tokens it holds, and
  fetches a new ownership ticket first if the one from the game's start is
  missing or expires within a minute.
- `BeginAuthSession` checks the ticket's form, SteamID, app id and expiry in
  the shim, then lists it. `ClientTicketAuthComplete` (5429) brings Steam's
  `EAuthSessionResponse`, posted as `ValidateAuthTicketResponse_t` (143:
  SteamID, response, owner's SteamID, 20 bytes packed to 4). A ticket that
  isn't good is taken off the list. With no connection the shim answers
  `k_EBeginAuthSessionResultInvalidTicket`.
- `ISteamGameServer` isn't implemented, so a game that hosts through it gets
  the do-nothing object, and its `BeginAuthSession` returns 0 (OK) with no
  callback after it.

`crates/steam-core/tests/live_auth_tickets.rs` (`#[ignore]`) makes a session
ticket and a web API ticket on the live network, waits for Steam to
acknowledge both, and has the same session check the session ticket.

## Stats and achievements

The shim implements `STEAMUSERSTATS_INTERFACE_VERSION010` to `013` (older
versions get the do-nothing object). When the game connects while signed in,
the shim asks rusty-vapor for the stats right away: `013` dropped
`RequestCurrentStats`, so games wait for `UserStatsReceived_t` (1101) without
asking. rusty-vapor sends `ClientGetUserStats` (EMsg 818, answered by 819)
with `schema_local_version` -1, so the schema always comes, and decodes it
(`crates/steam-core/src/stats.rs`) into stats and achievements for the shim.
In all 187 schemas checked (from an official client's cache), `type` is a
name (`INT`, `FLOAT`, `AVGRATE`, `ACHIEVEMENTS`) rather than a number, and an
achievement is a bit of its block's value. Reads and changes stay in the
shim until `StoreStats`. That sends the changed values (whole blocks for
achievements) as `ClientStoreUserStats2` (5466, answered by 821) with the
`crc_stats` of the last answer, then posts `UserStatsStored_t` (1102), and
`UserAchievementStored_t` (1103) for each achievement unlocked. The structs
are packed to 4 bytes: 1101 is 20 bytes, 1102 is 12, and 1103 is 148, with the
name at offset 9 and the progress at 140.

The official client shows unlocks in its in-game overlay. rusty-vapor has
none: it keeps each game's last stats, works out from a successful store which
achievements went from locked to unlocked (`stats::apply`), and shows each as
a desktop notification (`org.freedesktop.Notifications` on the session bus).

## Remote storage (Steam Cloud's API)

The shim implements every `STEAMREMOTESTORAGE_INTERFACE_VERSION` Proton 10
knows (`001` to `014` and `016`; Proton has no thunk for slot 24 of `005`).
Files go to `<userdata>/<account id>/<appid>/remote/`, the official client's
layout. The shim never talks to Steam Cloud: rusty-vapor syncs that folder
(`steam-core`'s `cloud` and `syncs` modules) before a game starts and after
it exits, while signed in, never while the game runs. A write lands in `remote-partial/` beside
it and is renamed into place. Names may use `\` or `/` between folders; `..`
is refused, as is a name that goes through a symlink inside `remote/`. Files
are only kept for a known account (the steam id isn't 0).

- `GetQuota` takes `int32` pointers up to `013` and `uint64` ones from `014`
  (Proton's copies of the SDK 1.35 and 1.41 headers). The quota reported is
  1 GiB: the app's real one is in app info, which the shim doesn't have.
- `FileWriteAsync` and `FileReadAsync` do their work at once and post
  `SteamAPICallCompleted_t` (703: the call, the result's callback id and
  size, 16 bytes). The game then fetches the result with
  `Steam_GetAPICallResult` or `ISteamUtils::GetAPICallResult`, once.
  `RemoteStorageFileWriteAsyncComplete_t` (1331) is an `EResult`;
  `RemoteStorageFileReadAsyncComplete_t` (1332) is the call, an `EResult`,
  the offset and the bytes read (20 bytes).
- Finished async-call results wait for the game to fetch them, up to 1024.
  Read data waits for `FileReadAsyncComplete`, up to 256 reads and 100 MiB
  in all. Past either limit the oldest goes, so a game that never fetches
  doesn't grow. No read returns more than 100 MiB, Steam's largest file.
- `FileForget` and `SetSyncPlatforms` only check that the file exists until
  there is a sync to honour them. Workshop (UGC) methods return 0.

## How rusty-vapor uses this

See `crates/steam-core/src/steam_home.rs`: each game gets a private
`~/.steam` (a bind mount in a user + mount namespace) whose `steam.pid` holds
rusty-vapor's pid and whose `sdk64/steamclient.so` is our shim. The shim
reaches rusty-vapor through the socket in `RUSTY_VAPOR_IPC`
(`crates/steam-core/src/ipc.rs`, messages in `crates/game-ipc`).
