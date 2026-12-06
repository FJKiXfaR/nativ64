//! Hooks by name, with the bytes of the function checked before anything is written.
//!
//! A hook names a symbol from `game_symbols.toml`, not an address:
//!
//! ```toml
//! [EndScene]
//! module = "game_scarlett_master.exe"
//! rva = 0x1a2b3c
//! prologue = "48 89 5c 24 08 55"
//! verified = "IDA: sub_1401A2B3C, called from the present path"
//! ```
//!
//! The base of the image comes from the host, so the same file serves every run; the prologue
//! is compared before the jump is written, so a title build whose layout moved disables the
//! hook instead of patching whatever now sits at that address.

use crate::hook::{self, Hook, HookError};
use std::collections::HashMap;

/// One entry of the symbol file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub module: String,
    pub rva: u64,
    /// The first bytes of the function, as the entry records them.
    pub prologue: Vec<u8>,
    /// How the address was established. Kept so a reader can tell a checked entry from a guess.
    pub verified: String,
}

/// Why a named hook could not be installed.
#[derive(Debug)]
pub enum SymbolError {
    /// No entry with that name.
    Unknown(String),
    /// The entry has no prologue to compare against, so the address cannot be trusted.
    Unchecked(String),
    /// The bytes at the address are not the ones the entry records.
    Moved { at: usize, found: Vec<u8> },
    /// The host does not know the module.
    NoModule(String),
    Hook(HookError),
}

impl std::fmt::Display for SymbolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown(n) => write!(f, "no symbol named {n}"),
            Self::Unchecked(n) => write!(f, "{n} has no recorded prologue"),
            Self::Moved { at, found } => write!(
                f,
                "the function at {at:#x} does not start with the recorded bytes (found {found:02x?})"
            ),
            Self::NoModule(m) => write!(f, "no loaded image named {m}"),
            Self::Hook(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SymbolError {}

/// The entries of a symbol file.
#[derive(Default)]
pub struct SymbolMap {
    entries: HashMap<String, Symbol>,
}

impl SymbolMap {
    /// Reads the file's text. Lines it does not know are ignored; a malformed line is an error.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut entries = HashMap::new();
        let mut current: Option<(String, Symbol)> = None;
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                if let Some((k, v)) = current.take() {
                    entries.insert(k, v);
                }
                let name = name.trim().trim_matches('"').to_string();
                current = Some((
                    name.clone(),
                    Symbol {
                        module: String::new(),
                        rva: 0,
                        prologue: Vec::new(),
                        verified: String::new(),
                    },
                ));
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(format!("line {}: not `key = value`", n + 1));
            };
            let Some((_, sym)) = current.as_mut() else {
                return Err(format!("line {}: a key outside a table", n + 1));
            };
            let value = value.trim();
            let unquote = |v: &str| {
                v.strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .map(str::to_string)
                    .ok_or_else(|| format!("line {}: `{key}` is not quoted", n + 1))
            };
            match key.trim() {
                "module" => sym.module = unquote(value)?,
                "rva" => {
                    let v = value.trim_start_matches("0x").trim_start_matches("0X");
                    sym.rva = u64::from_str_radix(v, 16)
                        .map_err(|e| format!("line {}: `rva`: {e}", n + 1))?
                }
                "prologue" => {
                    let text = unquote(value)?;
                    sym.prologue = text
                        .split_whitespace()
                        .map(|b| u8::from_str_radix(b, 16))
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| format!("line {}: `prologue`: {e}", n + 1))?
                }
                "verified" => sym.verified = unquote(value)?,
                _ => {}
            }
        }
        if let Some((k, v)) = current {
            entries.insert(k, v);
        }
        Ok(SymbolMap { entries })
    }

    /// The entry with that name.
    pub fn get(&self, name: &str) -> Option<&Symbol> {
        self.entries.get(name)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The address of `name`, checked against its recorded prologue.
    ///
    /// # Safety
    ///
    /// `base_of` must return the base of the named image, and the memory at `base + rva` must
    /// be readable for the length of the recorded prologue.
    pub unsafe fn address(
        &self,
        name: &str,
        base_of: impl Fn(&str) -> Option<usize>,
    ) -> Result<usize, SymbolError> {
        let sym = self
            .entries
            .get(name)
            .ok_or_else(|| SymbolError::Unknown(name.to_string()))?;
        if sym.prologue.is_empty() {
            return Err(SymbolError::Unchecked(name.to_string()));
        }
        let base = base_of(&sym.module).ok_or_else(|| SymbolError::NoModule(sym.module.clone()))?;
        let at = base + sym.rva as usize;
        let found =
            std::slice::from_raw_parts(at as *const u8, sym.prologue.len().min(32)).to_vec();
        if found.len() < sym.prologue.len() || found[..sym.prologue.len()] != sym.prologue[..] {
            return Err(SymbolError::Moved { at, found });
        }
        Ok(at)
    }

    /// Installs a hook at `name`, refusing an unchecked or moved entry.
    ///
    /// # Safety
    ///
    /// As [`Self::address`] and [`hook::install`].
    pub unsafe fn hook(
        &self,
        name: &str,
        base_of: impl Fn(&str) -> Option<usize>,
        detour: usize,
    ) -> Result<Hook, SymbolError> {
        let at = self.address(name, base_of)?;
        hook::install(at, detour).map_err(SymbolError::Hook)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"
# the present path
[EndScene]
module = "game_scarlett_master.exe"
rva = 0x1a2b3c
prologue = "48 89 5c 24 08 55"
verified = "IDA: sub_1401A2B3C"

[Untouched]
module = "game_scarlett_master.exe"
rva = 0x40
"#;

    #[test]
    fn entries_read_their_fields() {
        let m = SymbolMap::parse(FILE).expect("parses");
        assert_eq!(m.len(), 2);
        let e = m.get("EndScene").expect("end scene");
        assert_eq!(e.module, "game_scarlett_master.exe");
        assert_eq!(e.rva, 0x1a2b3c);
        assert_eq!(e.prologue, [0x48, 0x89, 0x5c, 0x24, 0x08, 0x55]);
        assert!(e.verified.starts_with("IDA"));
        assert!(m.get("Untouched").expect("entry").prologue.is_empty());
    }

    #[test]
    fn an_entry_without_a_prologue_is_refused_before_the_address_is_used() {
        let m = SymbolMap::parse(FILE).expect("parses");
        let e = unsafe { m.address("Untouched", |_| Some(0x1000)) };
        assert!(matches!(e, Err(SymbolError::Unchecked(_))));
        let e = unsafe { m.address("Missing", |_| Some(0x1000)) };
        assert!(matches!(e, Err(SymbolError::Unknown(_))));
    }

    #[test]
    fn a_moved_function_is_refused_rather_than_patched() {
        // the bytes at the address are not the recorded ones
        let m = SymbolMap::parse(FILE).expect("parses");
        let page = Box::new([0u8; 64]);
        let base = page.as_ptr() as usize;
        // write through the address the check will read
        unsafe { (base as *mut u8).write(0xc3) };
        // the image base is below the address the entry names
        let e = unsafe { m.address("EndScene", |_| Some(base - 0x1a2b3c)) };
        match e {
            Err(SymbolError::Moved { found, .. }) => assert_eq!(found[0], 0xc3),
            other => panic!("{other:?}"),
        }
    }
}
