# Two halves of a console wave on a 32 lane host

A console wave is 64 lanes. A host subgroup is 32. The tree already has two ways of running
such a program and refuses a third; this page is the design of that third way, the one the
remaining eighteen pipelines need.

## What the tree does today

`refuse_stage_wave` (`crates/nativ64-gpu/src/shader/io.rs`) turns a wave64 program into
sections when the host subgroup can hold the whole wave, which for a 32 lane host means the
program has no cross-lane use, or its use is confined to one console half.

When that fails there is the cooperative fallback: every invocation of the workgroup follows
the *same* console wave's scalar control flow, waves take turns, and the 64 lanes of the wave
that is running are the whole workgroup. Every exchange goes through workgroup memory with a
workgroup `OpControlBarrier` (`emit/cooperative.rs`, `exchange_barrier`), which is legal
precisely because all invocations execute the same instruction at the same time.

Taking turns is only sound when nothing about the program can tell the order. The gate in
`io.rs` refuses to take turns when the workgroup has more than one console wave and the
program contains a barrier or an LDS access, since those are the only ways one wave can
observe another. It also refuses when it contains a store or an atomic, for a weaker reason:
a wave could poll a location another wave writes, and taking turns can then hang. That
refusal is what stops the eighteen.

## The shape of the third mode

Do not take turns. Let every console wave run at once, each as two host subgroups, and make
the two halves of one wave meet only at their own exchange sites. Nothing outside that pair
is involved, so stores, atomics, LDS and divergent paths between *different* waves stop
being a problem.

This needs one primitive the current mode does not have: a rendezvous between two subgroups
of the same wave, without a workgroup barrier (illegal when waves diverge) and without
waiting for any other wave.

### The protocol

For a wave `w` and the exchange site that is being executed, in workgroup memory:

- `sources[64 * w + lane]`: the value each lane publishes (already allocated today as a flat
  array indexed by the physical invocation).
- `seqs[2 * w + half]`: a counter per half. The site does
  `mine = OpAtomicIAdd(seqs[2*w+half], 1, Workgroup, Relaxed)`.
- `marks[2 * w + half]`: the last value published by that half
  (`OpAtomicUMax(marks[2*w+half], mine + 1, Workgroup, Release)`).
- The lane spins on `OpAtomicUMax(marks[2*w+other], 0, Workgroup, Acquire)` until it is
  `>= mine + 1`, then reads `sources`.

Both halves of a wave execute the same sites in the same order, because they share the
wave's scalar control flow (a scalar value that differs between them is already refused as
not wave-uniform). So the counters stay in step without any reset: the sequence number
carries across sites and across loop iterations, which is what a per-site slot table would
need a second rendezvous to avoid.

The atomic on the mark is what orders the exchange: `Release` on the mark write, `Acquire` on
the read, both under the workgroup memory scope, so the `sources` write is visible before the
mark and the read after it. A plain store plus a fence would also do; the atomic keeps it to
one instruction on every driver seen so far.

### Status

Implemented: `Structured::halves`, `cooperate_halves`, `exchange_rendezvous` and
`halves_counters` in the emitter, and the third branch of the gate in `io.rs`. Fourteen of the
twenty wave64 programs the title refused now compile through the driver: `50688` to `50701`
except the pair below. What remains:

- `29`, `50566`, `50672`, `51871`: a barrier or an LDS access in a workgroup of several waves.
  The barrier must be reached by every invocation, which waves on different scalar paths
  cannot do, so taking turns stays the only form available to them and their stores keep it
  refused.
- `50702`, `50703`: past this gate and stopped by the next one, a scalar mask consumer whose
  console words are not canonical (`execute_mask_refusal` in `structure.rs`).
- The three tests that asserted the old blanket refusal now assert the halves mode and
  validate the module: `cooperative_wave64_stage_policy_gates_divergent_communication`,
  `crosslane_cooperative_rank_stage_keeps_writes_without_native_wave64` and
  `first_lane_of_a_buffer_flag_the_program_writes_runs_the_halves_at_once`.

## Where it plugs in

- `Structured::halves` next to `Structured::cooperative` (`structure.rs`), set by a
  `cooperate_halves` that keeps `Lane` and `Quad` branches as they are, unlike
  `cooperate_waves`, which turns them into `BranchKind::Wave` because taking turns makes the
  scalar flow shared.
- `exchange_rendezvous` in `emit/cooperative.rs` replaces the three `exchange_barrier` calls
  (`cooperative_sources`, `exchange_group`, `exchange_ordered`) when `halves` is set: it
  publishes the mark and spins instead of barriering the workgroup.
- The `exchange` set in `Structured` keeps its meaning for the workgroup-wide mode only; in
  halves mode the sites are the same set, but the invariant becomes "both halves of the wave
  reach the same dynamic instance", which is what the sections already prove for lane reads.
- The gate in `io.rs` gains a third branch: multi-wave workgroup, no barrier, some store or
  LDS access, and no scalar value that is not wave-uniform, then `cooperate_halves`.

### What stays refused, and why

- A workgroup of several waves with `s_barrier`: the barrier must be reached by every
  invocation, and waves on different scalar paths cannot do that without taking turns. This
  is the reason `29`, `50672` and `50679` stay out, and it is not a limitation of the
  protocol.
- A lane read of a console lane the workgroup never launches (a group size that is not a
  multiple of 64), for the same reason it is refused today: there is no value to reproduce.
- A floating reduction that is not an ordered expression, unchanged.
- Scalar consumers of a mask that do not reconstruct both console words, unchanged.

## Tests

1. A synthetic compute blob, 128 lanes, one lane count over both halves and one
   `buffer_store_dword` outside it: `translate_stage(.., 32)` builds, `validate` passes, and
   the two halves of each wave are the only pair that meets (checked by counting the
   `OpAtomicUMax` marks per wave in the emitted words).
2. The same blob with an `s_barrier`: still refused, with the barrier reason.
3. A loop around the exchange: the sequence numbers advance in both halves, no reset.
4. The existing `cooperative` tests keep passing unchanged, since taking turns stays the
   default for every program that qualifies for it.

## Risks

- Forward progress: the spin waits for the other half of the same workgroup. Vulkan does not
  promise that, in the same way it does not promise it for any workgroup-memory handshake; a
  host that schedules one subgroup of a workgroup without the other would hang. Every driver
  in the tree's evidence so far schedules all invocations of a workgroup together, and a hang
  here is visible (a timeout, not a wrong pixel).
- The spin loop costs a workgroup memory round trip per exchange. The serialized mode costs a
  full workgroup rendezvous per exchange, so this is not obviously slower. The budget this has
  to fit is a frame of 16 ms with the 1 percent low inside it; nothing is added to a vertex or
  pixel path (the form only applies to a compute workgroup of several waves), and no host work
  is added per frame. A frame time comparison against the serialized mode is still owed once
  the title runs again.
- A driver that reorders the mark atomics against the `sources` stores would break the
  protocol; the `Release`/`Acquire` pair is the part to check first if a picture goes wrong.

## The exchange under lane divergence

Every exchange site today assumes the two halves reach it together. That holds while the
program's control flow is workgroup uniform, and it is what the structurer checks before it
lets a cross-lane use through (`the first active lane without workgroup-uniform exchange
control flow`). It does not hold under a lane-dependent branch, which is exactly the case the
four barrier and LDS programs are refused for: lanes 0-31 and 32-63 of one console wave take
different paths, so the pair never meets at the same site.

The console has no such problem: the two halves are one wave, and a wave's lanes stay in step
even when EXEC is narrowed (an instruction simply does nothing for the lanes EXEC excludes).
The host model can reproduce that only by taking the rendezvous out of the divergent region:

  write   each lane stores its value at its console lane index in workgroup memory, always,
          outside any EXEC-narrowed region (a masked store would leave stale words behind)
  converge a workgroup barrier every lane reaches, which requires the store to be in uniform
          control flow, so the divergence has to be flattened around it
  read    each lane reads the console lane it needs, again unconditionally
  clear   the words are cleared before the next write, or the next exchange reads stale data

That is what makes it work under divergence: the exchange becomes a fixed four step sequence
at a convergence point the translator places, not a meeting of two peers that must arrive
together. The price is a barrier per exchange site, which is why it must be emitted only where
the structurer proves the site is reached by all lanes (uniform control flow), and why the
fast peer rendezvous stays for the sites that are already uniform.

Status: not implemented. The four programs (`29`, `50566`, `50672`, `51871`) stay refused until
it is, and the gate experiment that opened them is recorded in `docs/shaders.md` with the four
tests that refused it.

## What the ancestor in this tree already does (`../scarlett`)

`scarlett/crates/victory-shader` is the same translator on D3D12 and has run these programs, and
it names the three pieces the port needs:

  `all_lane_blocks(st) -> Option<Vec<bool>>` (`emit/lower.rs:564`) is the analysis: per IR block,
  whether every lane of the wave that started the program runs it, as the complement of the
  regions of the per-lane branches (blocks reachable from a branch that do not post-dominate
  it). None with an indirect exit. nativ64 already carries the equivalent as
  `dependence::workgroup_uniform(f, s) -> (values, blocks)`.
  `exchange` (`lower.rs:366`) is gated on those blocks: a cross half exchange only exists where
  every lane runs, which is exactly the refusal the four programs meet today.
  `fence_only` (`lower.rs:328`, built at 1785-1810) is what makes a barrier under a per-lane
  branch survivable: it is emitted as a fence only, the barrier without the wait for the group,
  because a lane that never arrives would leave the rest waiting. `group_sync()`
  (`emit/mod.rs:262`, `VICTORY_GROUP_SYNC`) chooses whether the wait is emitted at all; 1 means
  only where every lane arrives.
  `local` / `local_ok` / `local_any` (`lower.rs:368-374`) is the fallback where nothing can be
  exchanged: each host half acts as a wave of its own.

So the shape of the port is: barrier under a block `workgroup_uniform` says every lane reaches
-> real `ControlBarrier`; otherwise the fence only. LDS keeps one array for the workgroup. The
exchange stays gated on the same blocks, which keeps today's refusals for the uneven sites.

Two experiments in this session went as far as that wiring and were withdrawn, both recorded in
`docs/shaders.md`: opening the gate without the proof let four tests through that have to be
refused, and gating the proof on every ordered program refused a converged lane count beside an
LDS write that the single wave path accepts. The remaining work is to give the barrier and LDS
programs the by-block treatment above instead of a whole-program gate.

## What the last resort costs, in the ancestor's own words

`../scarlett/crates/victory-shader/src/emit/mod.rs:786-796` is the last resort for programs
still stopped where not every lane runs: `with_local_waves`, each host half acting as a wave of
its own. The comment states the price plainly: "Other programs are taken the same way last of
all, each half-wave giving its own results (approximate: a tile-wide result becomes two
half-tile ones)", and `VICTORY_WAVE_LOCAL=idiom` exists to refuse those instead. Earlier in the
same file (around line 770) the reason for that switch is recorded: wave reductions whose
values were wrong "showed as colour banding".

So the two programs this session could not close are not closeable exactly in this model:

  `29` stops at `a lane count of a mask (at +0x17c)` inside a per-lane region, where a console
  wave counts both sides of the branch and a pair of host halves cannot.
  `50672` stops at `a reduction over the wave (at +0x73c)`, where the wave-wide result becomes
  two half-wave ones.

`29` and `50672` are therefore correct to stay refused: they need either a per-half mode that
is approximate, or a wave64 host (RDNA2 with RADV), where neither the count nor the reduction
crosses a subgroup boundary. The barrier and LDS machinery is not what stops them; the cross
half wave operations are.

## The last resort, implemented

`io::prepare_stage_wave_local` is the entry `translate_stage` falls back to when the exact forms
refuse: every console wave still runs at once, but nothing is exchanged, so a lane mask, a
count of one and a lane read belong to the subgroup that made them
(`structure::Structured::local`). The README of the form is the structurer's: a wave wide count
or reduction then answers for half of the console wave.

What it stands in for is a class, not everything. `prepare_stage_wave_with` marks the refusals
that the last resort may answer - a cross-lane use the exact halves cannot carry, and the
barrier/LDS ordering of several console waves, which every wave running at once keeps - and
keeps the two no division of the threads can fix: unlaunched console lanes, and a float
reduction whose reassociation is not proved. `Host::wave_local` (default true,
`NATIV64_WAVE_LOCAL=0` turns it off) carries the policy; the tests that assert a refusal use
`translate_stage_on` with it off, and the same programs translate with it on.

Measured on the device: `29` and `50672` build, and their modules pass
`spirv-val --target-env vulkan1.2` (139168 and 125988 bytes). Both had been refused since the
halves form was added. A sample of 30 programs from the title with a clean HOME: 8 built, 19
refused, 3 written off.

What still refuses does so at a layer above this one: `21`, `43`, `50565`, `50567`, `50616`,
`50819`, `50821`, `50828`, `50831`, `51035`, `51046`, `51129` and `51609` stop in the
structurer (`cross-lane use by ... under per-lane control flow is not proved`), `50679` at a
barrier under a per-lane branch, `34` at a user-data load range, `51026` above the host's
module size, `51120`/`51122` at a table address with a high dword. Reaching the structurer's
class the same way - masks held per half, so that nothing has to be reconstructed - is the next
step, and it is the larger one.

### The structurer's class, reached the same way

`structure::structure_local` runs the same structuring with one difference: a cross-lane use
whose complaint is exactness - `mask reconstruction under per-lane control flow is not proved`,
`masks of different console halves in one bitwise operation`, `source lanes under per-lane
control flow are not proved` (a `ds_swizzle`) - is not recorded as a refusal, because a host
half holding its own word is a different answer instead of no answer. The two that say the
shape is not modelled at all (`mask dword provenance is not proved`, a dynamic
`v_writelane_b32`, GDS, modifiers) still refuse, and so does everything `cross_lane_use`
reports for reasons other than a mask.

`translate_stage` now tries the exact pair (structuring and the exact wave forms) first and only
then rebuilds the program with `structure_local` plus `prepare_stage_wave_local`. Measured on
the device: `43` builds (its module, 62285 words, passes `spirv-val`). `50819` gets one layer
further and stops at `mask dword provenance is not proved`, which is the next class.

The sample of 19 programs went from 0 built to 1 with this change; across the session the
device builds 32, 33, 36, 29, 50672 and 43 where it built none of them before.

### The swizzle, and a tail of the form itself

`ds_swizzle_b32` takes its pattern from the instruction's own offset, so it needs no analysis of
the lanes: in the half local form the subgroup that runs it is the console wave's 32-lane group
and the pattern stays inside that group. The structurer had already let the use through,
`structure_local` skipping `source lanes under per-lane control flow are not proved`, and the
emitter then refused it by name (`unsupported: ds_swizzle_b32 (chunk 7)`) because `alu::exec`
wants a `Ctx::wave` the caller only fills from a typed use. The emitter now emits the swizzle
from the offset where the use is untyped - in that form only, so every exact path keeps its
proofs.

The same run found a hole in the form: a program with nothing for the refusal chain to report
fell through `prepare_stage_wave_with` into the exact cooperative shapes, so `Structured::local`
was never set and the emitter kept asking for proofs the structurer had already skipped. The
local entry now always takes the halves form and marks itself, without extending the exchange
set: nothing is exchanged in that form, which is also why per-lane control flow cannot leave a
rendezvous waiting.

Measured on the device, each of these builds: `32`, `33`, `36`, `29`, `50672`, `43`, `50567`,
`50828`, `50831`.

### The DPP forms, and what the last resort reads off the instruction

A DPP8 permutes inside a group of eight, and a group of eight lies inside one 32-lane half, so
a subgroup that is a console half answers exactly what the console wave answers. The exact
derivation only took a DPP8 that stays inside each quad; it now also takes one whose selectors
reach across the two quads of the group (`LaneUse::Dpp8`, emitted as a shuffle of the group's
lanes). A DPP16 form the derivation declines (here a `row_mirror` in a whole-wave section, then
a `v_permlanex16_b32`) is filled in by the last resort from the instruction's own control word,
since the control word already says which lane each output lane reads. `50780` and `51035`
build on the device.

Measured: the DPP8 permutation is checked against the console's own answer lane by lane in the
tests' lock-step interpreter (`dpp_quad_perm_swaps_the_source_then_runs_the_instruction`).

### Two refusals that are not the translator's to close

`51026` (2097173 words of SPIR-V against a 2097152 word cap) is the host's memory, not the
translation: `pipeline.rs` records that modules between two and three million words made the
driver hold about ten gigabytes of host memory each and killed replays for lack of memory, so
the cap is a documented constraint and this program needs an opt-in rather than a fix.

`51120` and `51122` read a loaded descriptor's words as numbers (`BASE_ADDRESS_HI`, bits
`0x3fffffff`). That is the console's descriptor layout being taken apart by the program itself,
and answering it means reconstructing the console descriptor from the host image descriptor -
the reverse of every other descriptor path here. The table address proof no longer stops them
(a high dword that is undefined on one path reads as zero, as the emitter already reads it),
and the next refusal is that one.

### A mask pair split into 32-bit word operations

The console's compiler splits a wave64 mask pair into its two halves and works on them as
scalars: `s_not_b32` of the low word, `s_and_b32` of two words, the result then used as data.
Each such 32-bit operation is now typed as a word of a half (`LaneUse::MaskWordOp`): the
operand words are the halves' words, combined by the same bitwise operation. That is exact when
both operands prove one half, and in the last resort the word is the subgroup's own ballot,
since a subgroup is a console half. A consumer of such a word reads a register value rather
than a lane mask, so the cross-lane refusal no longer applies to it.

`21` builds on the device now. `51046`, `51129` and `50565` still refuse at their consumer - a
`v_add_nc_u32`, a `v_cndmask_b32` and an `image_sample_l` that take the word - which is the
next layer: what those three read is a word whose own definition the typing did not reach.
