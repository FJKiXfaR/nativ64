# A mask as a word, and who decides

A wave64 program's lane mask lives in a scalar register pair whose two words are the halves'
bits; a wave32 program's mask is one word. The translator does not keep masks that way. A mask
value is represented per lane, as the invocation's own bit (`0` or `-1`), because that is what
control flow and every lane-predicate instruction need, and because a wave can be narrowed so
that only some lanes hold a word.

Some programs take a mask apart as data: `s_not_b32` of one half of the pair, `s_and_b32` of two
words, and then an `v_add_nc_u32`, a `v_and_b32` or an `image_sample_l` that reads the word the
console's compiler put in a scalar register. Reading such a value as data needs the word
itself, which the per-lane representation does not have: the bits have to be collected from
the invocations, which is a ballot.

## What is implemented

`LaneUse::MaskWordOp` types a 32-bit scalar operation whose operands are the words of a mask
pair (`s_not_b32`, `s_and_b32`, `s_or_b32`, `s_xor_b32`, `s_andn2_b32`) and answers it with the
half's word: the operand words, combined by the same bitwise operation. A scalar operation on a
wave64 pair's halves is how the console's compiler splits the pair, so this is exactly what the
console computes. When both operands prove one half the answer is exact; in the last resort the
word is the subgroup's own ballot, which is the console half's word because a subgroup is a
console half. `21` builds on the device with it and the tests' lock-step interpreter agrees
lane by lane.

## What an experiment showed

Extending the same typing to every mask that a word operation defines, in wave32 as well as
wave64, translated four more programs on the device (`51046`, `50819`, `50821`, `51609`) and
broke three tests that encode invariants, which is why that extension is not in the tree:

- a value read both as a lane mask and as a word cannot be one or the other: the tests' case is
  `s_and_b32 s3, s2, 0xffff` read by a `v_cndmask_b32` (a lane predicate) and by a
  `v_mov_b32` (a word), and the correct answer is to refuse;
- the pixel paths that feed `v_interp_p1_f32` / `v_interp_p2_f32` / `exp` with barycentric
  weights keep the mask representation, and their tests check those weights lane by lane;
- a mask the structurer builds out of EXEC (including `s_andn2_b32 exec_lo, s10, exec_lo`) is
  control flow, not data: typing it as a word broke the barrier analysis.

## What the remaining programs need

A value's representation has to be decided per value from its readers, not from its definition:

1. type the value as a word only when every reader reads it as data (not as a lane predicate of
   a `v_cndmask`/`v_addc`/`v_subb`, not as control flow, not as an interpolation weight);
2. where one consumer needs the word and another the bit, keep the bit and materialize the word
   at the use site (a ballot of the bit), because a ballot costs nothing extra there and the
   bit is what the predicate reads;
3. keep EXEC and everything the structurer derives from it out of this entirely: those stay a
   mask pair.

The six refusals left in this family (`51046`, `50819`, `50821`, `51609`, `51129`, `50565`) are
consumers that read a mask as data without the definition having been materialized as a word.
The rule above is what closes them; the experiment above is what says the naive version of it is
wrong.
