# nativ64: the host API library

`crates/nativ64` reimplements, natively on Linux x86_64, the Windows host APIs the title's
binaries import (kernel32, `api-ms-win-core-*`, `api-ms-win-crt-*`, ...). It does not depend on
the compatibility layer ("base") that loads the game: one today, possibly others later.

## Layout

- One Rust module per Windows module, named like `tools/import_map.py` normalizes it
  (lowercase, no `.dll`, API-set version suffix dropped, `-` becomes `_`):
  `api-ms-win-core-synch` -> `src/api_ms_win_core_synch.rs`.
- `src/handles.rs` (not a Windows module): the process-wide handle table and the kernel objects
  in it (events, mutexes, semaphores), the wait engine and the named-object namespace; the
  exports that use it are declared in `api_ms_win_core_synch.rs` and `api_ms_win_core_handle.rs`.
- `src/registry.rs`: `Export { module, name, addr, status }`, `Status::{Native, Stub}`,
  `lookup(module, name)`, `normalize_module`, and the C function `nativ64_lookup`.
- `src/lib.rs`: `TABLES` lists each module's `EXPORTS`; `exports()` iterates them all.
- `crates/nativ64-status`: prints the status file for the import map (the host API library
  and the graphics modules together)
  (see "Library view" in `import-map.md`).

## Adding a function

Declare it in the module file with the `win32!` macro; the declaration is also the
registration. The macro registers each function under the API-set name and under its
`kernel32` forwarder.

```rust
win32! {
    module "api-ms-win-core-synch" => "kernel32";
    Native fn Sleep(milliseconds: u32) { /* ... */ }
}
```

Use `Stub` for a function that exists but does nothing useful yet. For a new module, create
the file and add its `EXPORTS` to `TABLES`. Write a unit test that calls through the win64
function. Then check the new tab of the map.

## COM objects (`src/com.rs`)

Host objects the title calls through vtables (GameInput, the game runtime, D3D12) share one
toolkit. `Guid` is the Windows layout; `ComObject<V, T>` is `#[repr(C)]`: vtable pointer first,
then an atomic reference count, the IIDs it answers to and the payload `T`
(`ComObject::create(&VTBL, &IIDS, data)` returns a raw pointer with count 1). `IUnknownVtbl<V, T>`
provides `QueryInterface` (IUnknown and the listed IIDs; `E_NOINTERFACE`, `E_POINTER` for NULL
`out` or IID, `out` always cleared), `AddRef`, and `Release` (frees the object at zero).
To declare an interface: a `#[repr(C)]` vtable struct whose first field is `IUnknownVtbl<V, T>`
(initialised with `IUnknownVtbl::new()`), then one `unsafe extern "win64" fn(*mut ComObject<V, T>, ..)`
per method in published order; fill a `static`. Tests call through the vtable
(`gameinput.rs` is the model). Interfaces that inherit another's methods repeat them first in
their own vtable struct.

The game runtime (`xgameruntime.rs`) serves its APIs from `QueryApiImpl(api, iid)`: the system
API, the user provider (`xuser.rs`: one offline local user "Player", signed in, every privilege)
and the task queue / async provider (`xasync.rs`: queues with manual, thread-pool, serialized and
immediate ports, async blocks completed through the block's queue; the minimum the user path
needs). The user and task queue objects are `Table<N>`s of untyped slots built with `table!`; a
slot with no method is `slot_trap::<AREA, SLOT>` which logs the area and slot once and answers
`E_NOTIMPL`. The system API answers the console id (38 characters plus the terminator, the size
a title allocates) and the sandbox id (`RETAIL`); its other slots are traps that name the slot
and stop the run, so every run reports the next one to implement. The display API (`XDisplay`)
answers the same GUID as api and interface (as the shipped client library asks for it): slot 3
`XLaunchUri(user, uri)` is refused with `E_NOTIMPL` (there is no shell to hand a URI to), slot 4
`XDisplayAcquireTimeoutDeferral(out)` hands out one dummy deferral handle and `S_OK`, and slot 5
`XDisplayCloseTimeoutDeferralHandle(handle)` closes it silently: a long load cannot be kept from
dimming the host's screen, but a title that defers it stops retrying.

Three more APIs the shipped client library asks for are answered:
`XGame` gives `XGameGetXboxTitleId` from `<TitleId>` of `MicrosoftGame.Config` beside the
executable (0 when the file is absent, which is what the console runtime answers for a title
without one) and ignores the launch requests; `XPersistentLocalStorage` gives the title the
folder `write_dir()/pls` and a space info whose quota comes from
`<PersistentLocalStorage><SizeMB>` (4 GiB when absent) with the host's free space bounded by what
the quota still allows (the space prompt has no UI to show, so it is refused); the HDR display
interface (`XDisplayTryEnableHdrMode`, a second `XDisplay` api/interface pair) answers
`XDisplayHdrModeResult_Disabled` with `S_OK` for every mode, since the host presents SDR.
`XAccessibility` (`xaccessibility.rs`: api 3e241977-…, interface d722b373-… on the console slot
layout) answers the closed caption properties (the console defaults: opaque black background,
opaque white text, transparent window, default edge and style, scale 1) with the enabled flag the
title set through slot 4, `XHighContrastGetMode` as `Off` (a PC has no Xbox high contrast theme),
and the speech-to-text / speech-synthesizer calls of slots 6-21 as `E_NOTIMPL` once each (there
is no speech service to drive). `XGameSave` (`xgamesave.rs`: api 704c3f58-…, interface
1bfff3af-…) keeps a provider per configuration id under `write_dir()/gamesave/`, a container per
save slot and a file per blob, so a title's profile survives runs: slots 3-9 are the provider and
its 256 MiB quota, 10-19 container/blob enumeration, 20-22 blob reads (the caller's buffer holds
the GDK `XGameSaveBlob` layout), 23-29 updates (writes and deletes applied only at submit), and
the save-files folder helpers of slots 30-32 are refused because the host has no picker UI. The
async variants complete through `xasync` at once and their `...Result` slots take the result
from the block, as the GDK documents for a local save. `XPackage` (`xpackage.rs`: api
af406016-…, interface 0b9d556e-…) reports this host's single unpacked package: the identifier is
built from `<Identity Name="…" Version="…">` of `MicrosoftGame.Config` with the literal
`_x64__nativ64` publisher suffix (the console identifier's publisher hash is not in the file),
the user locale is the first `<Resource Language="…">`, the installation monitor is a fixed
fully installed package, every chunk selector is `Ready`, a download estimate is zero, the mount
path is the package root next to the executable, the package kind is Game, and mounting happens
without a picker; slots the table names but the host does not need answer `E_NOTIMPL` once each.
`XNetworking` (`xnetworking.rs`: api 37e56907-…, interface bf2346b2-…, the console table) gives
the GDK's Xbox Live multiplayer port (3074) synchronously and asynchronously, the per-URL HTTP
security information of a host without certificate pins (TLS 1.2 and 1.3 enabled, no
thumbprints), and a connectivity hint that reports local access without internet: the runtime's
HTTP layer has no TLS, so a title's requests would all fail; `InternetAccess` made the shipped
client library's crash-reporter upload path fault inside itself, and `None` left the title
waiting at boot for a network state it never saw, while local access is the true state and lets
it boot offline. Verifying a server certificate needs the WinHTTP request handle
TLS would create, and WinHTTP here has no TLS, so that slot answers `E_NOTIMPL` once; the
configuration-setting and statistics slots are refused the same way. Every other API is refused
and logged.

XGameSave implements slots 3-29 (initialization, quota, container metadata/deletion,
blob metadata/reads and transactional updates, including async results). The GUIDs and
slot order were inspected as ABI facts in the reference loader's `xgamesave.rs`;
[Microsoft's reference](https://learn.microsoft.com/gaming/gdk/docs/reference/system/xgamesave/xgamesave_members)
defines the public signatures, structures and errors. Trailing unknown slots log once
and return `E_NOTIMPL`. `--trace-imports` also prints one method name per save provider
call, without any save names, paths or payloads.

Local saves live at `$XDG_DATA_HOME/nativ64/saves/<key>` (default base
`$HOME/.local/share`). This revision has no manifest identity reader: `<key>` is a
stable hash of the registered package executable path and the API's SCID. Moving the
package changes that key. Each `c-<container key>` directory holds the original `name`,
`display`, `names/<blob key>` and `blobs/<blob key>` files. Original names are checked
on lookup to refuse hash collisions and never become path components. Unsubmitted
writes stay in leased `.update-*` directories, with a 16 MiB payload limit per update.
Commit builds and syncs a `.pending-*` directory, then publishes it with atomic rename
(or Linux `renameat2(RENAME_EXCHANGE)` for replacement). Reopening removes interrupted
pending versions and abandoned updates while retaining live leases and committed saves.
The file system must support atomic directory exchange. A process-shared file lock
serializes commits; callbacks run after it is released. Quota is the minimum of
256 MiB minus committed blob usage and available disk space. Reads hold file snapshots
and copy directly into the caller's buffer; the provider keeps no payload cache.

Diagnostics on stderr are off unless `NATIV64_LOG` lists channels (comma separated, read once):
`debug` echoes the strings passed to `OutputDebugString*` and the `LoadLibrary*` calls that fail, `seh` prints each exception as its
dispatch starts (software ones too) with its callers (return addresses as `module+offset`; in
`gameassembly.dll` also the nearest IL2CPP method, named through the runtime's own C API), `crt` prints each
invalid parameter the C runtime rejects with the nativ64 function that raised it, `file` prints each
`CreateDirectoryW` call and each failed `CreateFileW` with its path and error, `life` prints `PostQuitMessage`, `DestroyWindow`, host activation changes and the process end code, `all` turns on every channel.
`NATIV64_KEY_SCRIPT` also takes `focus:0|1@s` (the window loses / gains the focus) and `size:min|restore@s`.

`ntdll` (`src/ntdll.rs`) has `NtQueryDirectoryFile`, which a .NET runtime's directory enumeration P/Invokes: it
lists the directory a `CreateFileW` handle opened (host entries of that directory, `.` and `..` first, the rest sorted),
for information classes 1-3, synchronously (event and APC ignored), with the optional wildcard pattern of the first call.

`steam_api64` (`src/steam_api64.rs`) is an offline Steamworks client: `SteamAPI_Init` succeeds, the title is
reported as started by Steam, interface getters return a zeroed object, `GetSteamID` returns one fixed local account,
name/language/country getters return text, and any other `Steam*` function `GetProcAddress` asks for is a no-op
returning 0 (no result, false, empty). Callbacks never fire. A shipped `steam_api64.dll` is not mapped unless
`NATIV64_PRELOAD_DLLS` names it.

`NATIV64_OUTPUT=WxH` selects the virtual output size (default `1920x1080`), read once on
the first display query. Both dimensions must be decimal integers in `1..=16384`, separated
by a lowercase `x`, with no spaces; missing means the default, invalid (including empty or
non-UTF-8) warns once and uses the default. For example, `NATIV64_OUTPUT=1280x720` advertises
720p. The virtual output exposes one progressive 60 Hz SDR mode at that size, independently
of the host monitor. See [the display query audit](gpu.md#virtual-console-and-output).

`NATIV64_CONSOLE=x|s` selects the console profile the title is told it runs on, read once on
the first query. The default is `s`; any other value warns once and uses `s`. A larger output
override does not change it, and the profile does not change the output. Every report follows
the one profile (`nativ64::output::console`):

| Report | `s` (Series S, Lockhart) | `x` (Series X, Anaconda) |
|---|---|---|
| Registry `ConsoleMode` (below) | `0x60` | `0x64` |
| `xgameruntime!XSystemGetDeviceType` | `6` | `7` |
| `GlobalMemoryStatusEx` cap | 7776 MiB | 13824 MiB |
| `XMemGetWorkingSetStatistics` title / GPU-optimal limit | 7776 / 0 MiB | 13824 / 10240 MiB |
| `XMemTransferMemory` ceiling (standard pool) | 7776 MiB | 3584 MiB |
| DXGI adapter dedicated video / shared memory | 0 / 7776 MiB | 10240 / 3584 MiB |
| Texture XOR addressing (pipes / packers) | 8 / 4 | 32 / 8 |

The linked GDK device-type thunk reads HKLM's
`Software\Microsoft\Windows NT\CurrentVersion\OEM`, DWORD `ConsoleMode`.
The registry is in memory (create, open, set, query, enumerate and delete keys and values, `W` and `A`
forms); HKLM's OEM key is the only seeded content. Changes under HKCU are written to
`$XDG_DATA_HOME/nativ64/registry-hkcu.txt` so a title's preferences survive a restart. Direct `xgameruntime!XSystemGetDeviceType` imports answer
the same model; no guessed COM slot is installed in the system provider.
`GlobalMemoryStatusEx` caps physical RAM and available RAM to the profile's title allowance
(and to the host's capacity). These are reported capacities, not allocation or residency
enforcement: Series X reports more memory than the 10 GB the project allows itself. The title
chooses its internal rendering resolution and which packages it loads.

`GameInput.dll` is imported by ordinal: `src/gameinput.rs` has an `ORDINALS` table like
`ws2_32`, wired in `lookup_ordinal`. It exposes an `IGameInput` with one virtual gamepad (always
connected; device callbacks enumerate it, readings answer `GetGamepadState`). Buttons come from
`NATIV64_INPUT_SCRIPT` (`<mask hex>@<seconds>[+<duration>]`, comma separated, seconds from the
first reading query, default hold 0.3 s: `4@25,4@35` presses A twice; sticks and triggers are
`<axis>=<value>@<seconds>[+<duration>]` with the axis `lx`, `ly`, `rx`, `ry` (-1..1) or `lt`,
`rt` (0..1), e.g. `ry=-1@40+2` scrolls a focused panel down) and from
`gameinput::set_keyboard_buttons`, which the Wayland window backend calls from its keyboard
events (OR-ed with the script and physical gamepad).
Keyboard and mouse (`src/keyboard.rs`): the Wayland backend turns `wl_keyboard` and `wl_pointer` events into
`WM_KEYDOWN`/`WM_KEYUP` (repeats included), `WM_MOUSEMOVE`, the button and wheel messages, with the key table
behind `GetKeyState`/`GetAsyncKeyState`, `GetCursorPos`, `MapVirtualKey*` and `ToUnicode` (US layout, evdev codes;
the window sits at the screen origin). `TranslateMessage` posts `WM_CHAR`. A raw input registration
(`RegisterRawInputDevices`, mouse and keyboard classes) also gets `WM_INPUT`, answered by `GetRawInputData`
(`RIDEV_NOLEGACY` drops the legacy message); `GetRawInputDeviceList` reports one mouse and one keyboard.
`NATIV64_KEY_SCRIPT` drives the same path unattended: comma-separated `<vk hex>@<seconds>[+<duration>]`,
`click:<x>:<y>@<seconds>` and `move:<x>:<y>@<seconds>` entries, seconds from the first poll after the window
exists (`0d@40`: Enter at 40 s).
`NATIV64_INPUT_FIFO=<path>` injects presses live for unattended runs: the named pipe is created at
startup if missing and read by a background thread. Each line is `<mask hex>[+<seconds>]` (the
script syntax without `@time`, default hold 0.3 s); several events per line, space or comma
separated, are pressed in sequence with 0.3 s gaps, after any press still queued. Bad lines are
logged once and ignored. Presses are OR-ed like the others and logged with a `(fifo)` suffix.
Usage: `echo 8 > $NATIV64_INPUT_FIFO` (B), `echo "4 4" > $FIFO`, `echo 20+1 > $FIFO`.
Masks: Menu 0x1, View 0x2, A 0x4, B 0x8, X 0x10, Y 0x20, dpad up 0x40 / down 0x80 / left 0x100 /
right 0x200, left / right shoulder 0x400 / 0x800. Keys are raw evdev codes, i.e. physical
positions of a QWERTY layout (the keymap is ignored); key repeat is ignored and focus loss
releases keyboard buttons.
Enter / Space = A; Escape / Backspace = B; X = X; Y = Y; arrows = dpad; Tab = View; M = Menu;
Q / E = left / right shoulder (0x400 / 0x800). There are no triggers or sticks in the reading,
so those have no keys. A real controller can drive it too: when the loader is started with
`NATIV64_GAMEPAD` set (`1` or empty for `/dev/input/js0`, else a device path), a background
thread reads the Linux joystick's `js_event`s (an Xbox 360 pad: buttons, D-pad hat, sticks and
triggers) into the gamepad the readings report. Pads that report **keyboard codes instead of
gamepad events** (no `BTN_*` codes in their evdev capabilities) carry no buttons in their js node;
`NATIV64_GAMEPAD_EVDEV=/dev/input/eventNN` reads that node and maps its keys (Enter/Space = A,
Escape = B, X/Y, arrows, Tab/M, Q/E) into the pad's buttons. `NATIV64_GAMEPAD_LOG=1` prints every
joystick event and key a pad sends. Both readers retry while their device is missing, so a
controller switched on after the title starts still works. Reading callbacks are stored and never fire.
`NATIV64_GAMEPAD_CONTROL=<file>` makes the virtual gamepad follow that file instead of a pad:
it holds `buttons=0x4 lx=0.5 ly=-1 lt=0.2` tokens, is re-read when its modification time changes
(5 ms poll), and its axes replace the physical ones while it exists; deleting the file releases
the pad. That is what an operator or the `tools/mcp-game` server drives a title with.

Set `NATIV64_GAMEPAD=0` before the first GameInput use to leave the physical pad
unread (the keyboard and the scripted pad still work); with the variable unset the loader starts
no reader either.

## Windowing (`src/windowing.rs`)

`ext-ms-win-rtcore-ntuser-{window,window-ansi,message,message-ansi}` (also exported under
`user32`) share `windowing.rs`: class registry (atoms from `0xC000`, case-insensitive names,
`ERROR_CLASS_ALREADY_EXISTS` / `ERROR_INVALID_PARAMETER`), window table (HWNDs from `0x10000`,
distinct from kernel handles) and one message queue per thread. `CreateWindowExA` calls the
class procedure synchronously: `WM_NCCREATE` (FALSE aborts, NULL), `WM_CREATE` (-1 aborts), then
`WM_SIZE`, `WM_MOVE`, and `ShowWindow` for `WS_VISIBLE`. `ShowWindow` sends `WM_SHOWWINDOW`,
`WM_SIZE`, `WM_ACTIVATE`. `PeekMessageA` never blocks (hwnd / range filters, `PM_REMOVE`).
`DefWindowProcA`: `WM_NCCREATE` -> TRUE, `WM_CLOSE` -> destroy (`WM_DESTROY`, `WM_NCDESTROY`).
Skipped: `WM_GETMINMAXINFO`, `WM_NCCALCSIZE`, `WM_WINDOWPOSCHANGING/CHANGED`, non-client area,
focus chains, paint/timer, sent messages, `W` variants, `WM_CHAR` from `TranslateMessage`.
The host seam is the `WindowBackend` trait (`on_create`, `on_show`, `on_destroy`,
`poll_events`); only `HeadlessBackend` exists, the Wayland/X11 Vulkan surface comes later.

## File paths (rule for the file APIs)

A Win32 namespace prefix before a drive (`\\?\C:\`, `\??\C:\`, `\\.\C:\`) is dropped first (devices and UNC
paths keep theirs). `\` maps to `/`; a drive prefix (`G:`) is dropped. Reads search a list of directories: the package
root (the exe's directory) first, then the extra directories set with
`nativ64::paths::set_extra_package_dirs` (`nativ64-run --data DIR`, repeatable), then those of the
environment variable `NATIV64_PACKAGE_DIRS` (colon-separated, empty entries ignored). The first
directory where the path exists wins (each component is matched ignoring case when the exact name
is missing); when none has it, the package-root mapping is returned. A path starting with `/` as
written is a host path. The package directories are never written: writes go to
`$XDG_DATA_HOME/nativ64/<exe stem>` (default `~/.local/share`), and the parent directories of a
written file are created. `nativ64::paths` implements the read side (`map_read_path`,
`package_dirs`), plus `package_root`, `write_dir` and `map_write_path`/`map_write_path_in`. The
CRT's `fopen` / `_wfopen` take the same mapping: `w` and `a` write under the write directory
(the console's `t:` scratch drive included), `r` prefers an earlier write and otherwise searches
the package directories.

Guest DLLs the base mapped are registered with `nativ64::process::register_module` (name, base,
export lookup): `GetModuleHandle*` returns their real base and `GetProcAddress` resolves their
exports.

## ABI rules

- Every export is `unsafe extern "win64"`: the Windows x64 convention, whatever the host's.
- Use Windows sizes: `DWORD` = `u32`, `BOOL` = `i32`, `LONG` = `i32` (never `i64`; Linux
  `long` is 64-bit), `LONGLONG` = `i64`, `HANDLE` = pointer-sized.
- Strings are UTF-16 (`u16`) for `W` functions; `A` functions take the ANSI code page.
- Failures return the documented value and set the error with `set_last_error` (read back by
  `GetLastError`, thread-local), e.g. `ERROR_NOACCESS` (998) for a bad pointer.
- Never unwind across the boundary: no panics in exports.

## Base adapters

A base plugs in through a thin adapter. It must:

1. For each import `module!function` (or ordinal) of the loaded binaries, call
   `nativ64_lookup(module, name)` (C) or `nativ64::lookup` (Rust). Module names may be given
   as in the import table; the library normalizes them.
2. Patch the returned address into the import thunk. NULL means "not implemented here":
   the base falls back to its own implementation or traps.
3. Call the functions with the win64 convention (on Linux, the base's thunk or JIT must
   handle the switch from System V).
4. Own what the library does not: loading PE images, TLS setup, and anything outside the
   Windows host APIs (Direct3D, GPU).

### Main module

A base that loads the main image tells the library where it is, once, after mapping and before
running the entry point: Rust `nativ64::process::set_main_module(base, path)` (`path` is UTF-8,
the file's path as the base knows it). `GetModuleHandle(NULL)`, `GetModuleFileName(NULL, ...)`
and `GetModuleHandle(<exe name>)` read it. Without it they fail with `ERROR_MOD_NOT_FOUND`.
The library gives host modules (kernel32, `api-ms-win-*`, ...) synthetic handles for
`LoadLibraryEx`/`GetProcAddress`; other DLLs are not found.
