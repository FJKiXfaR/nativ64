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

## Next: shaders (DXBC SM5)

Design, not started: a DXBC front end (container parser, `SHEX`/`SHDR` token decoder, signatures from
`ISGN`/`OSGN`/`PCSG`) that emits SPIR-V through the same emitter as the console translator (`shader/`),
with the D3D11 binding model (b/t/s/u slots mapped onto fixed descriptor sets, constant buffers as
uniform buffers, resource views bound at draw time). No vkd3d, no dxil-spirv, no Wine. Draws then
need real buffers, textures and a pipeline cache keyed by (shaders, input layout, states, render
targets), reusing `backend/vk`.
