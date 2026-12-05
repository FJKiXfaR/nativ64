
## The clamped address, and what it measured

The refusal written up in `docs/shaders.md` (a base proved exactly, an offset nothing bounds)
is gone: such a sum is `CodeKind::Any` now, a number the program computed, and a read that
takes it for an address clamps its index into the program's own retained bytes. Three separate
bugs sat behind one message. The arm returned `Some(Any)` early, so the sweep's memo never held
it and the refusal stood; `code_load` still refused an unbounded scalar offset; and the value
needed a read form that returns `k(o)` rather than the device address, which is one flag on the
emitter set for the instruction whose destination is `Any`.

Numbers, all from this tree: 28 PC-relative serials 13 built -> 24, `51102` builds in 1918 ms,
`cargo test -p nativ64-gpu --lib` 1320 passed. In the title: 178 `is not replayed` -> 59, no
`slow pipeline`, and the account picker draws its text where it used to draw an empty layer.

The run that measured this then died at frame 26880 with a SIGSEGV while four of the newly
buildable compute pipelines were still being compiled and their dispatches were being skipped.
That is the next question, and it is not answered here.
