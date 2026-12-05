//! The PC graphics stack a Direct3D 11 title talks to: `dxgi.dll` (factory, adapter, output,
//! swapchain) and `d3d11.dll` (device and immediate context), as plain COM objects over the
//! Vulkan backend. See docs/dxgi-d3d11.md.
//!
//! Objects are described in `com`; method names of every interface, used when a method nobody
//! implemented yet is called, are in `names`.

#![allow(clippy::missing_safety_doc)]

pub mod com;
pub mod d3d11;
pub mod dxgi;
pub mod names;
pub mod render;
pub mod show;
