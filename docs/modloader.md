# A runtime mod loader

A loader for modifications to the title this repository runs, in the shape Fabric and
tModLoader give their games: mods are separate binaries that are handed an API, hooks are
installed while the process runs, and nothing on disk changes. This document states the design
and the order the pieces are built in. It is the reference for the `loader` branch.

## Where the work lives

Two branches, one rule. `work` carries the renderer: the shader translator, the Vulkan backend and
the D3D12 front end. `loader` carries this device and sits on top of the `work` head, so a renderer
fix is authored on `work` and reaches `loader` by rebuilding `loader` on the new head rather than
by committing it here; loader changes never travel the other way. The split is checked with the
same commands that accept the work: `cargo test -p nativ64-gpu --lib` accepts `work`,
`cargo test -p nativ64-mod -p nativ64-mod-proto -p nativ64-mod-net -p nativ64-mod-server` accepts
`loader`, and `cargo build --workspace` accepts the pair.

## What it is not

- Not a patcher. `NATIV64_PATCH` in `nativ64-loader/src/patches.rs` rewrites image bytes from
  an environment variable for experiments; it stays a development tool and is not extended.
  Hooks here are installed in mapped code at run time, recorded, and reverted.
- Not a kernel module, not a debugger, not a self-ptrace. Every hook is an in-process write to
  memory this process already owns.
- Not a symbol guesser. A hook names a symbol from `game_symbols.toml`; every entry in that
  file records the module, the RVA, and how it was verified (the IDA database or a
  disassembly of the function). A name without an entry is refused at load with the reason.

## Decisions

**D1 - Runtime only.** Guest images are mapped by `nativ64-loader`. A hook writes a jump into
the mapped text under `PROT_READ|PROT_WRITE|PROT_EXEC`, the way `patches.rs` does, and
restores the original bytes and protection on unload. No file the title ships is opened for
writing, and the on-disk image stays byte-identical.

**D2 - One runtime, several hosts.** `crates/nativ64-mod` holds the hook engine, the mod host
and the C ABI. It does not depend on the GPU or on the guest's D3D12 layer, so the same runtime
runs under `nativ64-loader` (Linux, the normal path), under a proxy DLL in a Windows or Wine
host, and inside the headless server.

**D3 - Hooks are our own engine.** The prologue decoder and trampoline follow MinHook's
algorithm, reimplemented over this repository's own tables: a length-only x86-64 decoder, a
relocator for `rel32` branches and RIP-relative operands, and an arena allocated within 2 GB of
the target so a 5-byte `jmp rel32` reaches. MinHook is not vendored.

**D4 - One C ABI, versioned by shape.** The runtime hands each mod a `N64ModApi` pointer: a
table with `abi` and `size` first, so a mod built against an older table still runs. The Rust
wrapper `nativ64-mod-api` re-exports the same table as safe traits. Mods are shared objects
loaded from `mods/<name>/` next to a manifest; they link nothing at build time.

**D5 - Lifecycle events, Fabric style.** A mod subscribes to `on_prelaunch`, `on_init`,
`on_frame`, `on_tick`, `on_net`, `on_shutdown`. A mod that panics or returns an error from a
handler is disabled and reported; the game keeps running.

**D6 - Mixin-shaped code hooks.** Besides events, a mod may wrap a named function in three
shapes: `before` (observe arguments), `after` (observe the result), `replace` (the mod calls the
original through the thunk when it wants to). One hook per target; several mods may attach and
they run in load order, each seeing the result of the one before.

**D7 - Verified symbols only.** `game_symbols.toml` maps `name = { module, rva, verified }`.
The loader checks the first bytes at that RVA against the recorded prologue hash before
installing anything; a mismatch disables the hook with a message instead of writing into the
wrong function. The IDA session the maintainer keeps open is the source of new entries.

**D8 - Networking is host-authoritative, with a lockstep mode.** Transport is ENet over UDP
(one host, up to 32 peers). The default session is authoritative: peers send input frames, the
host simulates at a fixed 60 Hz and broadcasts snapshots with a baseline-and-delta encoding.
The second mode is frame sync in the strict sense: every peer simulates every tick, input is
delayed by two ticks, and a per-tick state hash from the host ends the tick, which is the mode
a deterministic mod wants.

**D9 - Protobuf wire format, no allocation in the hot path.** `crates/nativ64-mod-proto`
reads a message from `&[u8]` with a cursor and writes into a reusable buffer: no `String`, no
`Vec`, no map in the decode path, `&str`/`&[u8]` borrowed from the packet. It is wire
compatible with proto3 for the subset the schema uses, checked by a round-trip test against
`prost` in the test build only.

**D10 - A headless server that runs the same code.** `crates/nativ64-server` loads the title
through `nativ64-loader` with `--headless`: no window, no swapchain, no present, the tick loop
driven by a timer instead of by present, ENet listening. It hosts mods from the same directory
with the same API, so a mod does not know which side it runs on.

**D11 - A proxy DLL for hosts that are not nativ64.** `crates/nativ64-mod-proxy` builds a
`d3d12.dll` that forwards the exports the title imports and loads the runtime on `DllMain`. It
exists for Wine and Windows; the nativ64 path loads the runtime directly and needs no proxy.

**D12 - Blast radius.** A hook records target, original bytes, owner and symbol. On unload the
bytes go back. A mod that faults twice is unloaded. The runtime never writes outside the guest
image it was told about, its own arena, and the mod's own mappings.

## Layout

    crates/nativ64-mod/          hook engine, mod host, C ABI, event bus, symbols
    crates/nativ64-mod-api/      Rust wrapper over the C table (no runtime dependency)
    crates/nativ64-mod-net/      ENet session, frames, synchronization, snapshots
    crates/nativ64-mod-proto/    zero-copy protobuf reader/writer, message types
    crates/nativ64-server/       headless binary
    crates/nativ64-mod-proxy/    Windows proxy DLL (cdylib, built on demand)
    mods/example/                a sample mod: logs frames, replicates one value
    docs/modloader.md            this file

## Hook engine

The prologue is decoded instruction by instruction until it covers 5 bytes (a `jmp rel32`) or
14 bytes (a `jmp [rip+0]` + eight-byte address, the fallback when a `rel32` does not reach).
Each decoded instruction is copied into the trampoline; `rel8`/`rel32` branches and RIP-relative
operands are rewritten to their new addresses, and any instruction the decoder cannot relocate
(relative jumps out of the relocated window, `loop`, `call` into the middle of the prologue)
makes the hook fail rather than half-work. The trampoline ends with a jump back to
`prologue_end`, and the `original` thunk points at its entry.

Threads are quiesced around the two-byte-or-longer write: the loader keeps the guest's thread
list (`nativ64-loader/src/threads.rs`), the engine stops the others with a signal-free protocol
(a flag each thread checks in its safepoint, plus `tgkill` only when a thread is known to be in
guest code), writes, and releases them. A thread that is already inside the patched prologue
cannot be stopped safely, so the engine refuses to hook a function while any thread's
instruction pointer lies inside the bytes it is about to replace.

## Networking

    channel 0  control   handshake, tick rate, mod list hashes
    channel 1  input     tick-stamped input frames, reliable-sequenced
    channel 2  snapshot  baseline and deltas, unreliable-sequenced
    channel 3  event     reliable, ordered

A frame is `u32 tick, u16 flags, payload`. The authoritative host applies a peer's input for
tick `T` when `T` arrives before the host simulates `T`; otherwise the peer's input for `T` is
dropped and it is told to raise its delay. The lockstep mode instead waits for every peer's
frame, hashes the state after each tick, and disconnects a peer whose hash disagrees.

The transport abstraction is `trait Link { fn send(&mut self, peer, channel, &[u8]) -> Result;
fn recv(&mut self) -> Option<Packet> }` with a loopback implementation for tests, so session
logic is tested without sockets, and `EnetLink` behind the `enet` feature for real peers. ENet
initializes once per process, so the crate keeps the one instance and every endpoint creates its
host from it; a snapshot is sent unreliably and sequenced, everything else reliably. Building
the feature needs bindgen to find a C header the toolchain keeps outside its default path:

    BINDGEN_EXTRA_CLANG_ARGS="-I/usr/lib/gcc/x86_64-linux-gnu/15/include" \
        cargo test -p nativ64-mod-net --features enet

## Protobuf

    message Frame { uint32 tick = 1; uint32 peer = 2; bytes payload = 3; }

Reader: `Decoder::new(&[u8])`, `next() -> Option<(u32, Wire)>`, where `Wire::Bytes` borrows from
the packet. Writer: `Encoder::new(&mut Vec<u8>)`, `clear()` reuses the capacity, and a zero field
is omitted the way proto3 omits a default. The tests pin the exact bytes of a three-field frame
(`08 2a 10 03 1a 04 61 62 63 64`), that a payload points into the packet rather than into a
copy, that a hundred frames encoded into one buffer do not reallocate, that an unknown field a
newer peer sent is skipped, and that a truncated varint, an overlong length, wire type 3 and a
frame without a tick are errors.

## Staging

S1 hook engine and API. Decoder table, trampoline, install/remove, arena, C table, manifest
loading. Acceptance: unit tests for the decoder and the relocator against hand-built bytes, and
`cargo test -p nativ64-mod`. The engine rewrites live code, so the test that installs a hook
over a function runs in a child process (`src/bin/hookprobe`, driven by `tests/hook_child.rs`):
a fault in the engine then kills the probe, not the harness. The two in-process variants stay
`#[ignore]`d as a reminder of what they cost.

S2 symbols and events. `game_symbols.toml` with prologue hashes, the event bus, the frame and
tick sources (hooked present and the title's tick), `before/after/replace`.

S3 networking. Proto crate, `Link` abstraction with loopback, ENet backend, authoritative
session and lockstep session, a two-process test over loopback.

S4 headless server and proxy DLL.

S5 the sample mod that replicates state, and the documentation of the API.

## Verification

- `cargo test -p nativ64-mod` (decoder, trampoline, install/unload, manifest, API table).
- `cargo test -p nativ64-mod-net` (session determinism on loopback, timeout handling).
- `cargo test -p nativ64-mod-proto` (wire compatibility with `prost`).
- The sample mod loaded by `nativ64-loader` against the title, logging frames, proving the
  engine works on real code and not only on test functions.
