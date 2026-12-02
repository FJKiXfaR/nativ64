# DXGI and Direct3D 11 (PC titles)

`crates/nativ64-gpu/src/dx/` answers `dxgi.dll` and `d3d11.dll` for a PC title, as plain COM objects
(`com.rs`: one header with a runtime-built vtable, interface ids and a reference count).

| File | Role |
|------|------|
| `com.rs` | Objects, `QueryInterface`, vtables whose unwritten slots log `unimplemented <interface>::<method>` once and return `E_NOTIMPL` |
| `names.rs` | Method names of each interface, in published order (used for the log and for building tables) |
| `dxgi.rs` | Factory (1..7), one adapter (the Vulkan device, VRAM capped at 4 GiB), one 1920x1080@60 output, `IDXGIDevice`, swapchain (1..4) |
| `d3d11.rs` | `D3D11CreateDevice(AndSwapChain)`, device (1..5), immediate context |
| `show.rs` | The process's Vulkan device and one Vulkan swapchain per window; frames are shown with `Swapchain::present_rgba` |

One vtable serves every revision of an interface; the object answers all their ids.

## What is real

Render-target textures (host memory), render-target views, `OMSetRenderTargets`,
`ClearRenderTargetView`, `Present`/`Present1`, `ResizeBuffers`. A presented back buffer is converted to
RGBA8 and shown in the window's surface; `NATIV64_DUMP_FRAMES` dumps it as PNG as for the console path.
Everything else (buffers, other textures, views, states, shaders, queries) is a placeholder that
answers every interface, and the other methods log once.

Pipeline state (`*Set*`, `Draw*`, `Dispatch*`, `Clear*` other than the render-target clear, `Begin`/`End`) is
accepted and dropped, and `GetData` finishes every query at once (event TRUE, timestamp in ns, disjoint at 1 GHz),
so a title's frame loop runs and presents. `CheckFormatSupport` and `FORMAT_SUPPORT2` claim typed UAV load/store
for every format (engines refuse random-write targets otherwise).

## Shaders (DXBC SM4/SM5)

`crates/nativ64-gpu/src/dxbc/` is the native front end; the shaders reach SPIR-V through the module builder
of `shader/spirv` (no vkd3d, no dxil-spirv, no Wine).

| File | Role |
|------|------|
| `container.rs` | Chunks, signatures (`ISGN`/`OSGN`/`PCSG`/`ISG1`/`OSG1`/`OSG5`), `RDEF` bindings and constant buffers, `STAT`; the checksum is ignored |
| `decode.rs` | Version and length tokens, opcodes, extended opcode tokens, operands (type, mask/swizzle/scalar selection, modifiers, 1 to 3 index dimensions with relative indices, immediates) and declaration payloads; `customdata` |
| `disasm.rs` | Text listing |
| `translate.rs` | Vertex and pixel programs, SM4.x and 5.0, to SPIR-V |
| `dump.rs` | `NATIV64_DXBC_DUMP=<dir>`: `Create{Vertex,Pixel,Geometry,Hull,Domain,Compute}Shader` write their bytecode to `<dir>/<hash>.dxbc` |

`nativ64-dxbc --disasm <blob|dir>...` lists blobs, `--stats` counts what parses and decodes (stages, models,
opcode histogram, unknown opcodes), `--spirv --stats` translates every vertex/pixel blob, validates it with
`spirv-val` and lists the refusals by reason, `--spirv <blob> -o out.spv` writes one module.

Binding model of the translation: constant buffers `b#` are uniform buffers in set 0, textures `t#` sampled
images in set 1, samplers `s#` samplers in set 2, binding = register. Registers are `vec4` of float bits in
Private variables (integer instructions bitcast), inputs and outputs follow the declarations and signatures
(location = register, system values as built-ins), outputs go through shadow registers copied out before
each return. Control flow is structured (`if`/`else`, `loop`, `break[c]`, `continue[c]`, `ret[c]`, `discard`).
Refused with a reason: other stages, SM5.1, `switch`, subroutines, UAVs and raw/structured buffers,
multisampled textures, clip/cull distances, indexed inputs/outputs, doubles, `resinfo`, bit-manipulation and
atomics opcodes.

Next: draws need real buffers, textures and a pipeline cache keyed by (shaders, input layout, states, render
targets), reusing `backend/vk`.
