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

## How rusty-vapor uses this

See `crates/steam-core/src/steam_home.rs`: each game gets a private
`~/.steam` (a bind mount in a user + mount namespace) whose `steam.pid` holds
rusty-vapor's pid and whose `sdk64/steamclient.so` is our shim. The shim
reaches rusty-vapor through the socket in `RUSTY_VAPOR_IPC`
(`crates/steam-core/src/ipc.rs`, messages in `crates/game-ipc`).
