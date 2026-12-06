# What the corpus still refuses, and why

Measured with `nativ64-precompile pipelines` over the whole dump (46 pipelines): 37 build on a
Vulkan device, 6 are refused by the translator, 3 are written off before translation (no
replayable shader in the dump). The six, by kind:

## Not the translator's to close

- `51026`: 2097173 words of SPIR-V against the 2097152 cap. `backend/vk/pipeline.rs` records the
  measurement behind the cap: modules between two and three million words made the driver hold
  about ten gigabytes of host memory each and killed replays for lack of memory. The program
  needs the opt-in allowance, not a fix.
- `51120`, `51122`: read a loaded descriptor's words as numbers (`BASE_ADDRESS_HI`, bits
  `0x3fffffff`). Answering needs the console descriptor reconstructed from the host image
  descriptor, the reverse direction of every other descriptor path here.

## A capability the host does not model

- `34`: an `s_load_dwordx8` whose address is a device address built in VGPRs (a pointer loaded
  from memory, plus an offset), read first through `v_readfirstlane`. That is a read of GPU
  memory by a raw address; the translator resolves addresses through root constants and
  descriptor tables, and a virtual address has no buffer binding to be read through.

## A sampler built at runtime

- `50565`: `image_sample_l` with a sampler whose four descriptor words are in registers, neither
  a constant nor a table load. A `VkSampler` is a pipeline-time object; a sampler assembled at
  runtime would need a sampler array plus a way to map arbitrary words to a `VkSampler`, which
  the pipeline cache has no place for.

## A branch the analysis cannot widen

- `50679`: `s_barrier` under a branch at `+0x12c` that would have to be made group-wide, and the
  region contains `s_ff1_i32_b64` of EXEC (`ExecFirst`) at `+0xf54`. Widening a per-quad branch
  to the whole wave changes what that instruction elects, so `wide_blocker` refuses; closing it
  means proving the widened region computes the same value, which is its own piece of analysis.
