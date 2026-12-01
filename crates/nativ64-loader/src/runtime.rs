//! Package DLLs mapped at run time: the guest's `LoadLibrary` of a name nothing mapped at start.
//!
//! The loader reads its facts from the package's own binaries: the FidelityFX plug-in loader
//! (`amd_fidelityfx_loader_xbox.dll`) resolves its backend by calling `GetModuleHandleA` and,
//! when that answers NULL, `LoadLibraryA("amd_fidelityfx_upscaler_xbox.dll")`
//! (binary at image+0x10b3..0x10e6); a NULL handle is accepted and the loader carries on with
//! every entry point NULL, so a failed load is a degraded run, not a fatal error. This module
//! maps a package DLL the search directories hold, binds its imports to the modules already
//! live, registers it, runs its TLS callbacks and `DllMain(DLL_PROCESS_ATTACH)` in dependency
//! order on the loading thread, and rolls the mapping back if `DllMain` returns FALSE. Images
//! with static TLS get a new TLS slot in every live thread (their cross-thread callbacks are
//! refused: it would mean running guest code inside the other threads). A `LoadLibrary` issued
//! from inside a module's own initialisation is refused (it would re-enter the loader's lock and
//! deadlock, which is what the loader lock does on Windows too) instead of hanging the thread.
//!
//! Import binding (including the eager delay-load import directory, see
//! [`Image::bind_imports`]) goes through the same path as at startup. Not handled here (separate
//! issues): `LOAD_LIBRARY_AS_DATAFILE`, and `FreeLibrary` reference counts (a module stays
//! mapped for the process lifetime).

use crate::image::{self, Ctx, Image, LoadOptions};
use crate::threads::{self, Module};
use crate::tls;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// What a runtime load needs to remember between calls: the search directories, the modules
/// already handled, and the next free static TLS index.
struct Runtime {
    opts: LoadOptions,
    files: HashMap<String, PathBuf>,
    /// Lowercase module name to base (0 while it is being loaded).
    state: HashMap<String, usize>,
    next_tls: usize,
    /// The modules live in the process (lowercase file name to base): startup package DLLs and
    /// those this loader maps, so an import of one binds to it rather than mapping a second copy.
    mapped: HashMap<String, u64>,
    /// The mappings this loader made: they stay for the process lifetime (`FreeLibrary` does
    /// not unmap), so the images are kept alive here.
    images: Vec<Image>,
}

static RUNTIME: Mutex<Option<Runtime>> = Mutex::new(None);

// SAFETY: the images are only used behind `RUNTIME`'s mutex; they are mapped guest memory whose
// guest code runs on the thread that loads/uses them, not on the threads that hold the mutex.
unsafe impl Send for Runtime {}
unsafe impl Sync for Runtime {}

/// Installs the runtime loader (called by [`crate::Image::run_main`] before the entry point) and
/// hands it to nativ64's `LoadLibrary`.
pub(crate) fn install(opts: &LoadOptions, next_tls: usize, mapped: &HashMap<String, u64>) {
    let rt = Runtime {
        opts: opts.clone(),
        files: image::scan_dll_files(opts),
        state: HashMap::new(),
        next_tls,
        mapped: mapped.clone(),
        images: Vec::new(),
    };
    *RUNTIME.lock().unwrap_or_else(|e| e.into_inner()) = Some(rt);
    nativ64::process::set_module_loader(request);
}

/// nativ64's loader hook: map, register and initialise `name` now. Called from a guest thread
/// inside `LoadLibrary`; `None` makes the caller answer a load failure (it never unwinds).
fn request(name: &str) -> Option<usize> {
    let mut g = RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    g.as_mut().and_then(|rt| rt.load(name))
}

impl Runtime {
    fn load(&mut self, name: &str) -> Option<usize> {
        let key = image::module_key(name);
        if let Some(&base) = self.state.get(&key) {
            // A module the base mapped earlier: its handle is its base (no reference counting
            // yet, see the module docs).
            return (base != 0).then_some(base);
        }
        if self
            .opts
            .native_modules
            .iter()
            .any(|n| image::module_key(n) == key)
        {
            // nativ64 provides this module itself; the caller's module lookup handles it.
            return None;
        }
        let Some(path) = self.files.get(&key).cloned() else {
            eprintln!("nativ64-loader: LoadLibrary of {name}: not a package DLL of the search directories");
            return None;
        };
        self.state.insert(key.clone(), 0);
        let r = self.map(&key, path);
        if r.is_none() {
            // a failed load is not remembered as loaded: a later call tries again
            self.state.remove(&key);
        }
        r
    }

    fn map(&mut self, key: &str, path: PathBuf) -> Option<usize> {
        let data = match std::fs::read(&path) {
            Ok(d) => d,
            Err(e) => {
                eprintln!(
                    "nativ64-loader: LoadLibrary of {key}: cannot read {}: {e}",
                    path.display()
                );
                return None;
            }
        };
        let mut ctx = Ctx::for_runtime(
            &self.opts,
            self.files.clone(),
            self.next_tls,
            self.mapped.clone(),
        );
        let requested = match Image::load_one(&data, &mut ctx, None, Some((key.to_string(), path)))
        {
            Ok(i) => i,
            Err(e) => {
                eprintln!("nativ64-loader: LoadLibrary of {key}: {e}");
                return None;
            }
        };
        // Dependencies first, the requested DLL last.
        let mut new: Vec<Image> = std::mem::take(&mut ctx.dlls);
        new.push(requested);
        for d in &new {
            if let Some((_, info)) = d.tls_info() {
                if !info.callbacks.is_empty() {
                    eprintln!(
                        "nativ64-loader: LoadLibrary of {key}: {} has TLS callbacks, which a \
                         DLL loaded at run time cannot have here",
                        d.name()
                    );
                    return None;
                }
            }
        }
        // Static TLS: the image gets a slot in every live thread (data only, see above).
        for d in &new {
            if let Some((index, info)) = d.tls_info() {
                // SAFETY: `info` comes from the mapped image's validated TLS directory.
                if !unsafe { tls::add_image_to_live_threads(*index, info) } {
                    eprintln!("nativ64-loader: LoadLibrary of {key}: out of static TLS slots");
                    return None;
                }
            }
        }
        for d in &new {
            d.register_self();
        }
        // Initialise in dependency order on the loading thread: TLS callbacks, then DllMain.
        // A failure rolls back what ran (Windows: a DllMain answering FALSE fails the load).
        let mut tls_ran: Vec<&Image> = Vec::new();
        let mut dlls_ok: Vec<&Image> = Vec::new();
        for d in &new {
            if let Some((_, info)) = d.tls_info() {
                // SAFETY: the loading thread has a TEB; the callbacks are guest code.
                unsafe {
                    tls::run_callbacks_reason(info, d.base(), 1 /* DLL_PROCESS_ATTACH */)
                };
                tls_ran.push(d);
            }
            if d.entry_rva != 0 {
                // SAFETY: the entry point of a mapped DLL is a DllMain.
                let f: extern "win64" fn(u64, u32, usize) -> i32 =
                    unsafe { std::mem::transmute(d.entry_point() as usize) };
                if f(d.base(), 1, 0) == 0 {
                    eprintln!(
                        "nativ64-loader: LoadLibrary of {key}: {} DllMain returned FALSE, \
                         rolling the load back",
                        d.name()
                    );
                    rollback(&tls_ran, &dlls_ok, &new);
                    return None;
                }
                dlls_ok.push(d);
            }
        }
        for d in &new {
            threads::add_runtime_dll(
                Module {
                    base: d.base(),
                    dll_main: (d.entry_rva != 0).then(|| d.entry_point()),
                    tls: d.tls_info().map(|t| t.1.clone()),
                },
                d.tls_info().cloned(),
            );
        }
        self.next_tls = ctx.next_tls;
        for d in &new {
            if !d.name().is_empty() {
                self.state.insert(d.name().to_string(), d.base() as usize);
                self.mapped.insert(d.name().to_string(), d.base());
            }
        }
        let base = new.last().expect("the requested DLL").base() as usize;
        eprintln!(
            "nativ64-loader: mapped {key} on demand at {base:#x} ({} DLLs)",
            new.len()
        );
        // Keep the mappings alive: the registry and the guest's handles point into them.
        self.images.extend(new);
        Some(base)
    }
}

/// Runs the rollback of a failed runtime load: every image whose TLS attach callbacks ran gets
/// `DLL_PROCESS_DETACH`, every `DllMain` that answered TRUE gets its detach (the one that
/// answered FALSE is not called again), and all registrations are forgotten; the images unmap
/// when dropped.
fn rollback(tls_ran: &[&Image], dlls_ok: &[&Image], all: &[Image]) {
    for d in tls_ran.iter().rev() {
        if let Some((_, info)) = d.tls_info() {
            // SAFETY: the loading thread has a TEB; the callbacks are guest code.
            unsafe {
                tls::run_callbacks_reason(info, d.base(), 0 /* DLL_PROCESS_DETACH */)
            };
        }
    }
    for d in dlls_ok.iter().rev() {
        if d.entry_rva != 0 {
            // SAFETY: the entry point of a mapped DLL is a DllMain.
            let f: extern "win64" fn(u64, u32, usize) -> i32 =
                unsafe { std::mem::transmute(d.entry_point() as usize) };
            f(d.base(), 0, 0);
        }
    }
    for d in all {
        d.unregister_self();
    }
}
