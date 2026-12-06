//! Finding mods in a directory and loading them.
//!
//! A mod is a directory with a `mod.toml` and a shared object:
//!
//! ```toml
//! name = "example"
//! version = "0.1.0"
//! entry = "libexample_mod.so"
//! api_min = 1
//! ```
//!
//! The shared object exports `n64_mod_init`, which returns an [`N64ModInfo`]. The host calls
//! its `init` with the table from [`crate::api::table`], keeps the library mapped for as long
//! as the process runs, and calls `shutdown` when the loader unloads.

use crate::api::{N64ModApi, N64ModInfo};
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};

/// One mod's manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub entry: String,
    pub api_min: u32,
}

impl Manifest {
    /// Reads `mod.toml`, keeping the keys it knows and ignoring the rest.
    pub fn parse(text: &str) -> Result<Manifest, String> {
        let mut name = None;
        let mut version = None;
        let mut entry = None;
        let mut api_min = 1u32;
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(format!("line {}: not `key = value`", n + 1));
            };
            let key = key.trim();
            let value = value.trim();
            let unquote = |v: &str| -> Result<String, String> {
                let v = v.trim();
                let inner = v
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .ok_or_else(|| format!("line {}: `{key}` is not quoted", n + 1))?;
                Ok(inner.to_string())
            };
            match key {
                "name" => name = Some(unquote(value)?),
                "version" => version = Some(unquote(value)?),
                "entry" => entry = Some(unquote(value)?),
                "api_min" => {
                    api_min = value
                        .parse()
                        .map_err(|e| format!("line {}: `api_min`: {e}", n + 1))?
                }
                _ => {}
            }
        }
        Ok(Manifest {
            name: name.ok_or("`name` is missing")?,
            version: version.ok_or("`version` is missing")?,
            entry: entry.ok_or("`entry` is missing")?,
            api_min,
        })
    }
}

/// One mod the host has mapped.
pub struct LoadedMod {
    pub manifest: Manifest,
    /// The mapped library, kept so its code outlives the mod's hooks.
    handle: *mut c_void,
    info: *mut N64ModInfo,
}

// The handle is a mapping owned by the host for its whole life; nothing else touches it
// concurrently, and the loader calls the mod's entry points on the thread that loads it.
unsafe impl Send for LoadedMod {}

impl LoadedMod {
    /// Calls the mod's `shutdown`, if it returned one from `init`.
    ///
    /// # Safety
    ///
    /// No other thread may be running the mod's code, and no hook it installed may still be
    /// reachable.
    pub unsafe fn shutdown(&mut self) {
        if let Some(f) = (*self.info).shutdown {
            f();
        }
    }

    pub fn file(&self) -> String {
        self.manifest.entry.clone()
    }
}

/// Lists the mods under `dir`: every subdirectory with a readable `mod.toml`, in name order.
pub fn scan(dir: &Path) -> Vec<(PathBuf, Manifest)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path.join("mod.toml")) else {
            continue;
        };
        match Manifest::parse(&text) {
            Ok(m) => out.push((path, m)),
            Err(e) => crate::log(
                crate::api::LOG_WARN,
                &format!("{}: mod.toml: {e}", path.display()),
            ),
        }
    }
    out.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    out
}

/// Maps `dir/<entry>` and calls its `n64_mod_init` with `api`.
pub fn load(dir: &Path, manifest: Manifest, api: &N64ModApi) -> Result<LoadedMod, String> {
    if manifest.api_min > api.abi {
        return Err(format!(
            "{} needs table {} and this runtime is {}",
            manifest.name, manifest.api_min, api.abi
        ));
    }
    let file = dir.join(&manifest.entry);
    let name = CString::new(file.to_string_lossy().as_bytes())
        .map_err(|_| "the path has a NUL".to_string())?;
    // SAFETY: a path this host built, mapped for the process's life; every failure is checked.
    unsafe {
        let handle = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if handle.is_null() {
            return Err(format!("dlopen {}: {}", file.display(), dlerror()));
        }
        let symbol = CString::new("n64_mod_init").expect("no NUL");
        let init = libc::dlsym(handle, symbol.as_ptr()) as *mut N64ModInfo;
        if init.is_null() {
            return Err(format!("{}: no n64_mod_init", file.display()));
        }
        let info = init
            .as_ref()
            .ok_or_else(|| format!("{}: n64_mod_init returned null", file.display()))?;
        if info.api_min > api.abi {
            return Err(format!(
                "{}: the table is {} and the mod needs {}",
                manifest.name, api.abi, info.api_min
            ));
        }
        let name = if info.name.is_null() {
            manifest.name.clone()
        } else {
            CStr::from_ptr(info.name as *const c_char)
                .to_string_lossy()
                .into_owned()
        };
        let rc = (info.init)(api as *const N64ModApi);
        if rc != 0 {
            return Err(format!("{}: init returned {rc}", name));
        }
        crate::log(
            crate::api::LOG_INFO,
            &format!("loaded {} {}", name, manifest.version),
        );
        Ok(LoadedMod {
            manifest,
            handle,
            info: init,
        })
    }
}

impl Drop for LoadedMod {
    fn drop(&mut self) {
        // the library stays mapped: a hook it installed may still be installed, and the
        // loader's shutdown path unloads mods only after the guest has stopped
        let _ = self.handle;
    }
}

unsafe fn dlerror() -> String {
    let e = libc::dlerror();
    if e.is_null() {
        "unknown error".to_string()
    } else {
        CStr::from_ptr(e).to_string_lossy().into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_reads_its_keys_and_ignores_the_rest() {
        let m = Manifest::parse(
            r#"
            # a comment
            name = "example"
            version = "1.2.3"
            entry = "libexample.so"
            api_min = 1
            author = "someone"
            "#,
        )
        .expect("parses");
        assert_eq!(m.name, "example");
        assert_eq!(m.version, "1.2.3");
        assert_eq!(m.entry, "libexample.so");
        assert_eq!(m.api_min, 1);
    }

    #[test]
    fn a_manifest_without_an_entry_is_an_error() {
        let e = Manifest::parse("name = \"x\"\nversion = \"1\"").unwrap_err();
        assert!(e.contains("entry"), "{e}");
    }

    #[test]
    fn scanning_keeps_only_directories_with_a_manifest() {
        let root = std::env::temp_dir().join(format!("n64mod-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        std::fs::write(
            root.join("a/mod.toml"),
            "name = \"a\"\nversion = \"1\"\nentry = \"a.so\"\n",
        )
        .unwrap();
        let found = scan(&root);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.name, "a");
        let _ = std::fs::remove_dir_all(&root);
    }
}
