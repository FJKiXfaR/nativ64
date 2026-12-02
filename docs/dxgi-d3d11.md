# DXGI and Direct3D 11 (PC titles)

`crates/nativ64-gpu/src/dx/` answers `dxgi.dll` and `d3d11.dll` for a PC title, as plain COM objects
(`com.rs`: one header with a runtime-built vtable, interface ids and a reference count).

| File | Role |
|------|------|
| `com.rs` | Objects, `QueryInterface`, vtables whose unwritten slots log `unimplemented <interface>::<method>` once and return `E_NOTIMPL` |
| `names.rs` | Method names of each interface, in published order (used for the log and for building tables) |
| `dxgi.rs` | Factory (1..7), one adapter (the Vulkan device, VRAM capped at 4 GiB), one 1920x1080@60 output, `IDXGIDevice`, swapchain (1..4) |
| `d3d11.rs` | `D3D11CreateDevice(AndSwapChain)`, device (1..5), immediate context |
| `show.rs` | The process's Vulkan device (with the run's pipeline cache file) and one Vulkan swapchain per window; frames are blitted from the back buffer's image (`Swapchain::present_image`) or, for dumped frames and sRGB back buffers, shown from host memory (`present_rgba`) |

One vtable serves every revision of an interface; the object answers all their ids.

## What is real

Textures (1D, 2D and 3D, arrays and cubes; host memory, mirrored on the GPU), buffers, shader-resource, render-target, depth-stencil and
unordered-access views, input layouts, blend, depth-stencil, rasterizer and sampler states, vertex, pixel and
compute, hull and domain shaders (translated from DXBC and cached by a hash of the bytecode), the `IASet*`/`VSSet*`/`PSSet*`/
`CSSet*`/`OMSet*`/`RSSet*` state, `Draw`, `DrawIndexed` (and their instanced forms), `Dispatch`,
`ClearRenderTargetView`, `ClearDepthStencilView`, `Copy*`, `ResolveSubresource` (a plain copy),
`GenerateMips` (a chain of linear blits on the GPU), `UpdateSubresource(1)`, `Map`/`Unmap`,
`Present`/`Present1`, `ResizeBuffers`. A presented back buffer is blitted from its device image into the
window's swapchain image (scaled to the window); a frame `NATIV64_DUMP_FRAMES` keeps, an sRGB back buffer,
or `NATIV64_D3D11_HOST_PRESENT=1` go through host memory instead (read back, converted to RGBA8). Dumps are
PNGs as for the console path, plus `target_<frame>_<k>.png`, the last six distinct targets drawn into (k = 0 is the most recent).

Rendering is `backend/vk/dxrender.rs` (the Vulkan side) driven by `dx/render.rs` (the D3D11 state): dynamic
rendering, every image in `GENERAL`, a host-visible arena per batch that holds the buffers and the texture
uploads (cached by resource and version), graphics and compute pipelines cached by their state (and kept in the
pipeline cache file across runs), descriptor pool reset per batch. A batch is submitted at 2048 draws, when the
arena is full, before a host read-back and at present, without waiting: two batch slots (command buffer,
arena, descriptor pool, temporaries) alternate, and a slot is reused once its fence signalled, so the CPU
records a batch while the GPU runs the previous one. Host reads (`Map`, read-backs) and host writes into
memory a batch may still read wait for the last batch first (`finish`, `wait_spare`).
Stable buffers (`DEFAULT` or `IMMUTABLE` usage, not constant, stream-output or UAV buffers, 4 KiB or more)
live in video memory (`dxstatic.rs`: 64 MiB blocks handed out first-fit) and are copied there again only when
their version changes, staged through the arena and copied by the GPU in command order; the others are copied
into each batch's arena. `CopyResource` and `CopySubresourceRegion` copy on the GPU when the source has a
device image (textures) or was written by shaders (buffers; the destination becomes resident). A `Map` for
reading with `D3D11_MAP_FLAG_DO_NOT_WAIT` of a buffer the GPU is still writing answers
`DXGI_ERROR_WAS_STILL_DRAWING` (the batch is submitted), so polling titles do not stall the pipeline.
The host copy of a resource is brought up to date from the GPU lazily (`Map`,
copies, present).
A buffer bound as an unordered access view becomes resident: it gets its own host-visible Vulkan buffer that
every later binding uses (vertex, index, constant, shader resource), so what a shader wrote reaches the next
passes and frames; the host copy is refreshed from it when the title maps or copies the buffer, and a host
change is copied in before the next GPU use (after finishing the batch when that batch already uses it).
A 3D texture's host layout keeps each mip's depth slices one after the other; a render target view of it
draws into one slice (a 2D view of the 3D image). Typed buffer views (`Buffer<T>`, `RWBuffer<T>`) are Vulkan
texel buffers whose format is the view's. Buffer views bind their `FirstElement`/`NumElements` range (elements
are texels of the view's format, else structures of the buffer's stride, else 4 bytes for raw views); a start
the device cannot bind at (not a multiple of its minimum storage or texel buffer offset alignment) binds the
whole buffer instead, logged once.
The stages share the descriptor sets: the pixel stage's constant buffers start at binding 14, its textures at
128, its samplers at 16 (`PS_*_BASE` in `translate.rs`); the hull stage adds 28 / 256 / 32 and the domain stage
42 / 384 / 48 (`HS_*_BASE`, `DS_*_BASE`); UAVs of a pixel shader are the storage images of set 3.

Tessellation: with a patch-list topology (`n`-control-point, 33..=64) and a hull and a domain shader bound the
pipeline gets the two tessellation stages and `patchControlPoints = n - 32` (`tessellationShader` is enabled
when the device has it); a patch topology without both shaders drops the draw.

UAV counters (append, consume and counter views): each view has a 4-byte counter, a resident buffer bound
at set 3 binding 64 + `u#`, set by the initial counts of `CSSetUnorderedAccessViews` and
`OMSetRenderTargetsAndUnorderedAccessViews` (`u32::MAX` keeps it); `CopyStructureCount` reads it back to the
host and writes it into the destination buffer (a wait for the GPU).

Not done: geometry stages, multisampling, streamed output, and layered rendering into several slices of a 3D
or array target. `GetData` finishes every query at once
(event TRUE, timestamp in ns, disjoint at 1 GHz). `CheckFormatSupport` and `FORMAT_SUPPORT2` claim typed UAV
load/store for every format (engines refuse random-write targets otherwise).

`NATIV64_PROFILE=1` prints a `nativ64-profile: d3d11` line every 300 presents: frame rate, average and
worst frame time, and per frame the batches, the time spent waiting for the GPU, draws, dispatches, bytes
copied into batches (of which texture uploads), read-backs and static buffer uploads, the pipelines built and
their time, then the process's resident and peak resident memory. With it, each kind of texture or buffer
read back is logged once.

Back buffer: the title's last pass draws into the swap chain buffer through an sRGB view, so the present shows
what the GPU drew (the host copy is brought up to date by `render::sync_texture`). A8 views sample as
(0, 0, 0, a) through a component swizzle on an R8 image: SDF font atlases depend on it.

Stage binding offsets (the shared graphics sets, for the DXBC owner): `PS_CBUFFER_BASE` 14 (set 0),
`PS_TEXTURE_BASE` 128 (set 1) and `PS_SAMPLER_BASE` 16 (set 2) are added to the `b#`, `t#` and `s#` registers of
a pixel shader (`HS_*` 28 / 256 / 32 and `DS_*` 42 / 384 / 48 for the hull and domain stages); vertex shaders use
the registers as they are. `render.rs` splits a Vulkan binding back into a stage and slot (each stage has 14
constant buffers, 128 resources and 16 samplers).

Descriptor set layouts follow each pipeline's declared resources (uniform buffers, sampled and storage
images, storage buffers, uniform and storage texel buffers, samplers); a binding the title left empty gets a
zero resource of the declared kind and dimension (1D, 2D, 3D, cube; sampled and storage zero images are
distinct, so shader writes never reach the reads).

Debugging: `NATIV64_D3D11_LOG=1` logs each distinct draw (shaders, target, bindings), dropped draws and the
first calls of the frame loop; `=all` logs every draw and render-target change; `=probe` reads targets back
after each batch; `=names` logs the debug names the title gives its objects. `NATIV64_D3D11_TRACE=1` makes the
dropped calls log once as unimplemented. `NATIV64_D3D11_CALLS=1` logs every implemented context and swap chain
method call (very large).

## Shaders (DXBC SM4/SM5)

`crates/nativ64-gpu/src/dxbc/` is the native front end; the shaders reach SPIR-V through the module builder
of `shader/spirv` (no vkd3d, no dxil-spirv, no Wine).

| File | Role |
|------|------|
| `container.rs` | Chunks, signatures (`ISGN`/`OSGN`/`PCSG`/`ISG1`/`OSG1`/`OSG5`), `RDEF` bindings and constant buffers, `STAT`; the checksum is ignored |
| `decode.rs` | Version and length tokens, opcodes, extended opcode tokens, operands (type, mask/swizzle/scalar selection, modifiers, 1 to 3 index dimensions with relative indices, immediates) and declaration payloads; `customdata` |
| `disasm.rs` | Text listing |
| `translate.rs` | Vertex, pixel, compute, hull and domain programs, SM4.x and 5.0, to SPIR-V |
| `dump.rs` | `NATIV64_DXBC_DUMP=<dir>`: `Create{Vertex,Pixel,Geometry,Hull,Domain,Compute}Shader` write their bytecode to `<dir>/<hash>.dxbc` |

`nativ64-dxbc --disasm <blob|dir>...` lists blobs, `--stats` counts what parses and decodes (stages, models,
opcode histogram, unknown opcodes), `--spirv --stats` translates every vertex/pixel blob, validates it with
`spirv-val` and lists the refusals by reason, `--spirv <blob> -o out.spv` writes one module.

Binding model of the translation (binding = register, plus the pixel-stage bases described above):

| Set | Contents |
|-----|----------|
| 0 | constant buffers `b#`: uniform buffers of `vec4[]` |
| 1 | `t#`: sampled images (typed textures, MS textures, texel buffers) and raw/structured SRVs (read-only storage buffers, a runtime `uint[]`) |
| 2 | samplers `s#` |
| 3 | UAVs `u#`: typed ones are storage images (format unknown, `StorageImageRead/WriteWithoutFormat`; a typed UAV an atomic touches gets `R32ui`/`R32i` instead), raw/structured ones are storage buffers (runtime `uint[]`); the hidden counter of `u#` (`imm_atomic_alloc/consume`) is a one-`uint` storage buffer at binding `64 + #` |

Thread-group shared memory `g#` is a Workgroup `uint[]` (structured: `stride/4 * count` words); the thread
group size comes from `dcl_thread_group` (`LocalSize`), `vThreadID`, `vThreadGroupID`, `vThreadIDInGroup` and
`vThreadIDInGroupFlattened` are `GlobalInvocationId`, `WorkgroupId`, `LocalInvocationId` and
`LocalInvocationIndex`. `sync` becomes `OpControlBarrier` (threads in group) or `OpMemoryBarrier` with the
workgroup/uniform/image semantics of its flags; atomics use Device scope on UAVs, Workgroup on `g#`.
Registers are `vec4` of float bits in Private variables (integer instructions bitcast), inputs and outputs
follow the declarations and signatures (location = register, system values as built-ins), outputs go through
shadow registers copied out before each return. Control flow is structured (`if`/`else`, `loop`, `switch`
with fall-through, `break[c]`, `continue[c]`, `ret[c]`, `discard`). Bit operations (`bfi`, `ubfe`, `ibfe`,
`bfrev`, `countbits`, `firstbit_*`), `f16tof32`/`f32tof16`, `udiv`, `imul`/`umul` high halves, `swapc`,
`resinfo` (a level past the chain gives zero sizes; `rcpfloat` leaves the level count alone), `bufinfo`,
`ld_ms`, `samplepos` (standard positions table), `uaddc`/`usubb` (carry and borrow are 0 or 1), `lod`
(pixel shaders; `(clamped, unclamped)` picked by the texture swizzle), `sampleinfo` (a multisampled
texture's count, 0 for another texture, the rasterizer's count is specialization constant 0, default 1) and
the `gather4`, `gather4_c`, `gather4_po`, `gather4_po_c` family are translated. `f32tof16` rounds to nearest
even (`PackHalf2x16` may truncate and clamp), and out-of-range raw/structured buffer words read as zero and
drop their writes and atomics (checked against `OpArrayLength`, so no device robustness is needed).
Float arithmetic follows the device for denormals; `translate_with(.., true)` asks for `DenormFlushToZero`
(the RTX 2070 reports no support for it).
Hull programs become a tessellation control shader: each phase (control point, fork, join) is a SPIR-V
function; the entry point calls the control point phase (or, without one, copies the input control points to the
outputs), a barrier, then invocation 0 runs every fork and join instance (`vForkInstanceID`/`vJoinInstanceID` is a
Private counter) and copies the patch constants out. Patch constant outputs live in a Private `vec4[]` indexed by
register (the phases index `o#` dynamically) and leave as `TessLevelOuter`/`TessLevelInner` (quad edges 11..14,
inside 15, 16; triangle edges 17..19, inside 20; isolines: detail 21 -> outer[1], density 22 -> outer[0]) or as
`Patch` locations. The domain, partitioning (integer and power of two are `SpacingEqual`) and output primitive
(`VertexOrderCw/Ccw`, `PointMode`) become execution modes; `vicp`, `vocp`, `vpc` and `vDomain` are control-point
arrays, patch variables and `TessCoord`. Domain programs are tessellation evaluation shaders.
Refused with a reason: geometry programs, SM5.1 (register ranges and spaces need descriptor
arrays), subroutines, MS sampling other than `ld_ms`, clip/cull distances, indexed inputs/outputs, doubles.

Execution tests (`dxbc/exec_tests.rs`, `NATIV64_SPIRV_RUN=1 NATIV64_SPIRV_DEVICE=<name>`): hand-assembled
programs run on a Vulkan device through `dxbc/harness.rs` (compute dispatch, or a full-screen triangle into an
RGBA32F target for pixel shaders) and are compared bit for bit with the D3D11 rules computed on the host:
ALU edge cases, conversions, bit fields, raw/structured/typed UAV access with bounds, atomics, group-shared
memory, control flow, constant buffers, textures (`ld`, `sample_*`, gathers, offsets, `resinfo`, `lod`) and
pixel derivatives.

Corpus check (625 carved blobs of one title, 619 compute): parsed 625, translated 625, `spirv-val` clean 625
(cs 619/619, vs 3/3, ps 3/3). A second title's 274 blobs (no geometry shader): cs 46, vs 116, ps 104, hs 4, ds 4,
all translated and valid.

Next: draws need real buffers, textures and a pipeline cache keyed by (shaders, input layout, states, render
targets), reusing `backend/vk`.
