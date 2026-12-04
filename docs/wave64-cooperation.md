# Cooperative wave64 on subgroup32

`io::prepare_stage_wave` first keeps the existing translation when its exchanges are
already proved converged. The fallback handles wave64 compute and mesh programs whose
first-lane reads or scalar branch votes occur in divergent regions. A subgroup-local
operation would see only half of the console wave; putting a workgroup barrier directly
in that region could leave another console wave waiting on a different path.

The fallback restores scalar, wave-wide control flow and executes one console wave at a
time. Every workgroup invocation follows the selected wave's scalar path, including its
loops and returns. Its launched lanes supply cross-lane values; dormant waves participate
in the barriers. An additional selected-wave guard limits observable vector effects even
when the program changes EXEC to all ones. `LocalInvocationIndex / 64` and `% 64` identify
console waves and lanes. No physical subgroup lane ordering or independent subgroup
forward-progress assumption is used.

## Why the barriers converge

The stage supplies workgroup-uniform user data and compute group IDs. Mesh wave info uses
the uniform scheduler index. Scalar memory loads elect one invocation's complete result.
Vector-to-scalar lane reads exchange the selected wave's value. Mask SCC is resolved to a
scalar vote before copies or phis can hide its provenance. Thus every scalar branch and
loop iteration has the same decision in every participating invocation. Branch promotion
also recomputes vector guards: a formerly lane-wise branch cannot leave a stale EXEC proof.

For groups larger than 64, the gate excludes device-memory stores, atomics and all LDS
accesses except register swizzles. No wave in such a program can observe a write by another
wave or wait for it through memory, so executing the waves successively is valid. Explicit
console barriers in this restricted read-only program carry no communication and can be
removed. Mesh exports stay in per-invocation private output variables; their existing
workgroup rendezvous and `OpSetMeshOutputsEXT` remain after all console waves finish.
The selected wave's leader writes the allocation word. Groups of at most 64 need no
inter-wave scheduling restriction and retain their console barriers.

## ISA operations

| Operation | Cooperative result |
|---|---|
| `v_readfirstlane_b32` | First set EXEC bit in console order; lane zero's source for empty EXEC. |
| `s_cbranch_execz/execnz`, `s_cbranch_vccz/vccnz` | Selected wave's full-mask vote, followed by the instruction's polarity. |
| `v_cmp(x)_eq` of `s_ff1_i32_b64 exec` and `v_mbcnt_hi(-1, v_mbcnt_lo(-1, 0))` | First set EXEC bit in console order compared with the console lane (HLSL `WaveIsFirstLane`); exchanged through workgroup memory on a 32-lane host. |
| `s_ff1_i32_b64` | First bit in the reconstructed low/high words, or `0xffffffff` for zero. |
| `s_bcnt1_i32_b64` | Sum of the two reconstructed word popcounts. |
| `s_bcnt1_i32_b32` of a proved console word | Popcount of that word's 32 bits, preserving its original half through copies. |
| `v_readlane_b32` | Source at the console address's low six bits, including EXEC-disabled lanes. |
| Proved integer reduction/scan | Selected wave's 64 source values, with the operation's identity and console prefix bounds. |

Full-mask consumers (selectors, scalar operations and branches) must read the low and high
words of the same original mask. Dword copies may relocate the words, but mixing masks,
swapping halves or replacing one half with a constant is refused. Paired phis must preserve
this relationship on every incoming edge. Proved register spill slots retain the exact
scalar source written into each slot. Operations that explicitly reconstruct each
console word for a ballot retain their separate word provenance checks. The scheduler's
selected-wave predicate guards vector instructions; scalar EXEC save/write operations keep
all 32 bits of untyped SGPR results.

Mask consumers must retain canonical console low/high word provenance. Half-word votes,
unproved mask ranks, absent-lane reads, reductions in partial waves and unproved floating point
reassociation remain refused. The existing pixel/vertex partial-wave model and other
subgroup widths are unchanged. The RDNA2 opcode contracts above agree with the execution
model described by an independent implementation [unverified]; no reference code was
copied.

## Storage and validation

The cooperative scratch is one reusable source dword per workgroup invocation and two mask
words: **`4 * workgroup_lanes + 8` bytes**, at most 4104 bytes for 1024 invocations. The
scheduler adds one private dword per invocation. Tests inspect the emitted array sizes
through 1024 invocations; these are static storage measurements, not GPU memory or timing
measurements. Barriers retire readers before arrays are reused, including successive
first-lane reads on the existing exchange path. The fallback repeats scalar work for each
console wave and adds barriers; its performance has not been measured.

Validation uses synthetic LLVM-assembled instructions, the CPU wave evaluator, `spirv-val`
and llvmpipe. Cases include high-only and empty masks, lanes 0/31/32/63, an empty `s_ff1`
feeding `v_readlane`, both EXEC/VCC branch polarities, scalar SCC, loops with different wave
inputs, integer reductions and prefixes (including signed extremes and overflow), quad/row
addressing and conservative stage gates. Workspace tests, stable rustfmt and all-target
clippy with `-D warnings` pass.

The full corpus is checked with `nativ64-shader --spirv --stats --subgroup 32`, in sorted,
sequential batches of at most 600, under `nice -n 19`. Validation uses a distinct temporary
directory per run to avoid scratch-file collisions with other workers. Coverage figures
below compare `af494a4` with the cooperative lowering.

| First dependence of refused programs | Before | After |
|---|---:|---:|
| mesh: first active lane | 363 | 11 |
| mesh: wave-wide branch | 217 | 0 |
| cs: first active lane | 84 | 16 |
| cs: read of another lane | 18 | 3 |
| cs: wave-wide branch | 10 | 0 |
| cs: reduction over the wave | 9 | 5 |
| cs: lane count of a mask | 7 | 3 |
| cs: first lane of a mask | 2 | 0 |
| **Total** | **710** | **38** |

These count the first dependence of a refused program, rather than individual instructions.
The remaining mesh refusals need mask-word/SCC provenance beyond the current proof. Compute
also retains programs requiring inter-wave memory communication or floating point
reassociation. Removing a wave refusal can expose a separate unsupported instruction;
it does not by itself establish a newly validated translation.

| Stage | Validated before | Validated after | Change |
|---|---:|---:|---:|
| cs | 1228 | 1295 | +67 |
| mesh | 5877 | 6360 | +483 |
| ps | 4143 | 4143 | 0 |
| vs | 1117 | 1117 | 0 |
| **Total** | **12365** | **12915** | **+550** |

Measured over all 19101 blobs in 32 batches. Each batch retains the same IR/structured
counts and loses no stage's validated translations. Translated and validated stage counts
are equal throughout; `spirv-val` reports no invalid standalone, synthetic-pair or real-pair
module in either run. The decrease of 672 wave refusals yields 550 additional validated
translations; the others expose unrelated translation gaps. This is compiler/validation
coverage, not a runtime test of corpus shaders. Vulkan execution tests use synthetic inputs.

## Converged counts and integer reductions

A canonical `s_bcnt1_i32_b64` and a proved integer whole-wave reduction or scan
can also use direct workgroup exchanges, without scheduling console waves in
turn. Each exchange must be in proved workgroup-uniform control flow, including
loop iterations. This permits converged compute programs that write buffers or
use LDS; their original control flow and console barriers remain in place.
It does not permit a barrier under a branch that different console waves take
differently.

Counts reconstruct the original low and high console mask words and add their
popcounts. Empty masks return zero, high-only masks count lanes 32 through 63,
and a partial final wave supplies no bits for unlaunched lanes. Mask dword
copies retain their provenance checks. An unproved half-word count does not
become a subgroup-local approximation.

Integer reductions and scans publish one source dword per invocation, then
combine exactly the 64 sources selected by `LocalInvocationIndex / 64`, in
console lane order. Prefix bounds use the console lane, including the boundary
between lanes 31 and 32. The operation's identity represents excluded prefix
lanes; inactive source lanes retain the identity already proved by the section
simulation. Floating point reassociation and reductions in incomplete console
waves remain refused. Every reader retires before another exchange reuses the
array. Storage is bounded by `4 * workgroup_lanes` bytes for source values and
`8 * ceil(workgroup_lanes / 64)` bytes when mask reconstruction is needed; no
CPU cache or upload is added. These are static emitted array sizes, not runtime
GPU memory measurements.

`tools/gen_crosslane_fixtures.py` appends synthetic LLVM-assembled fixtures to
`shader/spirv/fixtures.txt` without replacing existing rows. The cross-lane tests
exercise all eight integer operations, overflow and signed extremes, masks,
multiple waves, shuffled physical invocation order, prefix boundaries and
conservative convergence/partial-wave gates. Device checks request host
subgroups of 32 explicitly.

Validation of the direct and cooperative paths: 580 shader tests pass (one existing test ignored),
including `spirv-val` checks. The cross-lane probe also passes on an NVIDIA GeForce
RTX 3060 with required 32-lane subgroups. The full GPU crate test run terminated
with SIGSEGV; the shader tests were run separately in sequence.


## Current-EXEC ranks in cooperative scalar flow

A current-EXEC MBCNT rank can use the cooperative fallback on subgroup32.
The original proof accepts only the current EXEC word or its plain copy, the
opcode's matching low/high half, and a numeric accumulator. Once every invocation
follows the selected wave's scalar path, the lowering reconstructs that console
word and runs exact MBCNT locally. Low and high instructions retain their own
prefix and accumulator; no high count is dropped. Inactive destinations keep
their previous values. The native full-subgroup rank path stays unchanged.

The cooperative form uses normal console invocation indices rather than the
native rank path's logical subgroup layout. It needs no 64-lane host subgroup,
no subgroup-to-local-index mapping and no local-X multiple of 64. Partial final
waves are safe for this prefix: every bit below a launched lane belongs to a
launched invocation. Absent-lane reads, incomplete-wave reductions, unproved
floating point reassociation and inter-wave communication retain their gates.

This also explains some first-dependence reports of a wave-wide branch or mask
count: the program additionally used a divergent EXEC rank, whose native
full-wave requirement prevented the whole cooperative translation. Synthetic
fixtures exercise scalar loops, copied EXEC words, both halves, different waves,
partial groups and inactive outputs. The mode still refuses serialization of
multi-wave workgroups that write memory or communicate through LDS.

The full subgroup32 corpus check against base `2f901fc` validates **14,044
programs**, up from **14,037** (**+7 compute programs**). The run reports 19,101
programs with IR and 18,730 structured programs; translated and validated totals
are equal. Validated stage totals are CS 1,556, mesh 6,421, PS 4,931 and VS 1,136.
No invalid SPIR-V module is reported. This measures compiler/validator coverage;
corpus shaders were not executed on a GPU.

The first-dependence count for compute wave-wide branches falls from 12 to 5.
The remaining 10 wave reductions and 8 mask-count refusals are unchanged:
unproved floating point reassociation, mask provenance and workgroup convergence
remain conservative boundaries. Removing a first wave dependence can expose a
separate unsupported instruction, so it is not itself a validated-program gain.

## Counts of individual console mask words

A wave64 `s_bcnt1_i32_b32` can count a proved low or high console mask word.
The word may pass through scalar copies; its register number does not select
its half. The existing word-provenance proof identifies the original half,
which is reconstructed in workgroup memory before a numeric 32-bit popcount.
The other word contributes zero. This also applies on a 64-lane host: equal
subgroup width does not establish the console half's invocation order.

The exchange must have proved workgroup convergence, or use the existing
cooperative scheduler with its memory-communication gate. Partial waves are
allowed: an unlaunched invocation contributes no bit. A separately proved
all-zero/all-one scalar word retains all 32 numeric bits, including positions
outside a partial wave. No floating point reduction or half-word branch/SCC
vote is inferred from this count proof. Scratch storage and reader-retirement
barriers are unchanged.

Fallback refusals identify the blocking instruction and distinguish floating
point reassociation, possible inter-wave memory communication, unlaunched
source lanes and missing mask-word provenance. The first-dependence histogram
still describes the first wave operation in the program, which can differ
from the operation that prevents the fallback.

## Ordered scalar floating reductions

A complete console wave may exchange the captured leaf values of a scalar
floating reduction and evaluate its original expression. This proof follows
SSA definitions back to the leaf and retains both operand order and each
constant, DPP permutation, permlane selector and scalar lane read. Constant
EXEC, row/bank masks, inactive-source selection and old destination values
must all be proved. The trace is bounded to 4096 nodes and a depth of 128;
unknown definitions, cycles, unsupported modifiers and oversized graphs refuse.

Only scalar reduction results are accepted. They broadcast one fixed console
lane's expression, preserving the existing uniformity proof. Vector reductions
can have different expression orders in different lanes; their set-of-lanes
proof is insufficient. Partial waves and floating scans also retain their gates.
The original convergence and inter-wave scheduling checks still apply.

Each addition uses `NoContraction`, which forbids reassociation in the
[SPIR-V specification](https://registry.khronos.org/SPIR-V/specs/unified1/SPIRV.html).
Minima and maxima reuse the ordinary scalar ALU's NaN and signed-zero handling.
No floating subgroup reduction or reordered linear fold is emitted for this
path. The source array and retirement barriers are the existing ones; expression
metadata is bounded compiler data, not a persistent CPU cache or GPU allocation.

### Validation

The full subgroup32 corpus check against base `c52a070` validates **14,052
programs**, up from **14,044** (**+8 compute programs**). Validated stage totals
are CS 1,564, mesh 6,421, PS 4,931 and VS 1,136: the other stages are unchanged,
translated and validated totals are equal and no invalid SPIR-V module is
reported. Corpus shaders were not executed on a GPU.

Synthetic probes run on an NVIDIA GeForce RTX 3060 with required 32-lane
subgroups. In the `shader::` tests there, three device comparisons (half
precision sine, format stores and `d16` LDS loads) fail identically on the base.
