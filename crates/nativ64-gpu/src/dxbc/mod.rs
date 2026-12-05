//! A native DXBC front end for Direct3D 11 shaders (docs/dxgi-d3d11.md): the container, the
//! SM4/SM5 token decoder with its disassembler, and a translation of the common vertex/pixel
//! subset to SPIR-V through `shader::spirv::builder`.
//!
//! * `container`: chunks, signatures (`ISGN`/`OSGN`/`PCSG`/`OSG5`...), `RDEF`, `STAT`.
//! * `decode`: opcodes, operands, index dimensions, modifiers and declarations.
//! * `disasm`: text listing of a decoded program.
//! * `translate`: the SPIR-V emission.
//! * `dump`: `NATIV64_DXBC_DUMP`, the corpus collector used by the D3D11 device.

pub mod container;
pub mod decode;
pub mod disasm;
pub mod dump;
pub mod translate;

#[cfg(test)]
mod exec_tests;
#[cfg(test)]
mod harness;
