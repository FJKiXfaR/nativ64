//! nativ64-gpu: the graphics modules a title imports (Xbox Direct3D 12 and friends),
//! kept apart from the host APIs of `nativ64`. Exports share nativ64's `Export` registry type.

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
compile_error!("nativ64-gpu supports Linux x86_64 only");

pub mod backend;

/// Whether the full diagnostic bundle is wanted: `NATIV64_DEBUG=1` turns every dump and log a
/// fault investigation needs on at once, so one run gives the whole picture instead of one
/// switch per artefact. The individual `NATIV64_*` variables still narrow it down.
pub fn debug() -> bool {
    std::env::var_os("NATIV64_DEBUG").is_some()
}

/// The directory SPIR-V modules are dumped to: `NATIV64_DUMP_SPIRV`, or the debug bundle's
/// `<base>/spv` when `NATIV64_DEBUG` is on. `None` when neither is set.
pub fn dump_spirv_dir() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("NATIV64_DUMP_SPIRV") {
        return Some(std::path::PathBuf::from(dir));
    }
    debug().then(|| std::env::temp_dir().join("nativ64-debug").join("spv"))
}

/// The directory pipeline descriptions are dumped to (`NATIV64_DUMP_PIPELINES`, or the debug
/// bundle's `<base>/pipelines`).
pub fn dump_pipelines_dir() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("NATIV64_DUMP_PIPELINES") {
        return Some(std::path::PathBuf::from(dir));
    }
    debug().then(|| std::env::temp_dir().join("nativ64-debug").join("pipelines"))
}

/// Whether the import table is logged (`NATIV64_LOG_IMPORT_ADDR`, or the debug bundle).
pub fn log_import_addresses() -> bool {
    debug() || std::env::var_os("NATIV64_LOG_IMPORT_ADDR").is_some()
}

/// Builds every pipeline dump in `dir` (the files a `NATIV64_DUMP_PIPELINES` run records) into
/// the driver's pipeline cache, without the title: `nativ64-precompile <dir>`.
pub fn precompile_pipelines(dir: &std::path::Path) -> Result<usize, String> {
    backend::vk::precompile_pipelines(dir)
}

pub mod d3d12;
pub mod d3d12_xs;
pub mod hostmem;
pub mod shader;
pub mod texture;
pub mod wsi;
pub mod xcrdapi;
pub mod xg_xs;
pub mod xmem;
pub mod xobj;

use nativ64::{normalize_module, Export};

/// One table per Windows module file. Add a new module file here.
pub static TABLES: &[&[Export]] = &[
    d3d12_xs::EXPORTS,
    xcrdapi::EXPORTS,
    xg_xs::EXPORTS,
    xmem::EXPORTS,
];

/// Every registered graphics export.
pub fn exports() -> impl Iterator<Item = &'static Export> {
    TABLES.iter().flat_map(|t| t.iter())
}

pub fn lookup(module: &str, name: &str) -> Option<&'static Export> {
    let m = normalize_module(module);
    exports().find(|e| e.module == m && e.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_works() {
        let e = lookup("D3D12_XS.dll", "D3D12ConfigureVirtualMemoryX").unwrap();
        assert_eq!(e.status, nativ64::Status::Native);
        assert!(lookup("d3d12_xs", "Nope").is_none());
        assert!(lookup("kernel32", "D3D12ConfigureVirtualMemoryX").is_none());
    }
}
