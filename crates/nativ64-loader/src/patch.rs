//! `NATIV64_CODE_PATCH`: byte replacements in a mapped image, each checked against the bytes
//! expected there first.
//!
//! The value is a comma-separated list of `[module!]rva:old=new`, `rva` in hex, `old` and `new`
//! hex byte strings of the same length (spaces allowed inside). Without `module!` the entry is for
//! the main image; with it, for the package DLL of that (case-insensitive) file name. An entry
//! whose `old` bytes are not the image's is left out and said so: another build of the title, or
//! a mistyped entry, is never written over. Unset (the default) changes nothing.
//!
//! The loader knows nothing of any title: what to replace comes from the run's environment only.
//! A use is making a title take a code path the host serves well, when the title's choice depends
//! on the console model alone (docs/loader.md, "Code patches").

/// One replacement.
#[derive(Debug, PartialEq, Eq)]
pub struct Patch {
    /// Lowercase DLL file name; `None` = the main image.
    pub module: Option<String>,
    pub rva: u32,
    pub old: Vec<u8>,
    pub new: Vec<u8>,
}

fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if s.is_empty() || !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn parse_one(entry: &str) -> Option<Patch> {
    let (module, rest) = match entry.split_once('!') {
        Some((m, r)) => (Some(m.trim().to_ascii_lowercase()), r),
        None => (None, entry),
    };
    let (rva, bytes) = rest.split_once(':')?;
    let rva = rva.trim();
    let rva = rva.strip_prefix("0x").unwrap_or(rva);
    let rva = u32::from_str_radix(rva, 16).ok()?;
    let (old, new) = bytes.split_once('=')?;
    let (old, new) = (hex_bytes(old)?, hex_bytes(new)?);
    (old.len() == new.len()).then_some(Patch {
        module,
        rva,
        old,
        new,
    })
}

/// Parses a `NATIV64_CODE_PATCH` value; malformed entries are reported and dropped.
pub fn parse(value: &str) -> Vec<Patch> {
    value
        .split(',')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .filter_map(|e| {
            let p = parse_one(e);
            if p.is_none() {
                eprintln!(
                    "nativ64: NATIV64_CODE_PATCH entry '{e}' left out: expected [module!]rva:old=new (hex, same length)"
                );
            }
            p
        })
        .collect()
}

/// The patches of `NATIV64_CODE_PATCH`, read once.
pub fn from_env() -> &'static [Patch] {
    static PATCHES: std::sync::OnceLock<Vec<Patch>> = std::sync::OnceLock::new();
    PATCHES.get_or_init(|| {
        std::env::var("NATIV64_CODE_PATCH")
            .map(|v| parse(&v))
            .unwrap_or_default()
    })
}

/// Applies the patches meant for `module` (`None` = main image) to `mem`, the image mapped from
/// RVA 0. Returns how many were written.
pub fn apply(mem: &mut [u8], module: Option<&str>, patches: &[Patch]) -> usize {
    let module = module.map(str::to_ascii_lowercase);
    let mut done = 0;
    for p in patches.iter().filter(|p| p.module == module) {
        let at = p.rva as usize;
        let what = module.as_deref().unwrap_or("main image");
        match mem.get_mut(at..at + p.old.len()) {
            Some(b) if *b == p.old[..] => {
                b.copy_from_slice(&p.new);
                done += 1;
                eprintln!("nativ64: code patch {what}+{:#x}: {} bytes replaced", p.rva, p.new.len());
            }
            Some(_) => eprintln!(
                "nativ64: code patch {what}+{:#x} left out: the bytes there are not the expected ones",
                p.rva
            ),
            None => eprintln!("nativ64: code patch {what}+{:#x} left out: outside the image", p.rva),
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_main_and_module_entries() {
        let v = parse("1230:4883ec28 80=b8060000 00, Foo.DLL!0x10:aa=bb");
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].module, None);
        assert_eq!(v[0].rva, 0x1230);
        assert_eq!(v[0].old, [0x48, 0x83, 0xec, 0x28, 0x80]);
        assert_eq!(v[0].new, [0xb8, 6, 0, 0, 0]);
        assert_eq!(v[1].module.as_deref(), Some("foo.dll"));
        assert_eq!(v[1].rva, 0x10);
    }

    #[test]
    fn drops_malformed_entries() {
        assert!(parse("10:aa=bbcc").is_empty()); // lengths differ
        assert!(parse("10:a=b").is_empty()); // odd digits
        assert!(parse("zz:aa=bb").is_empty());
        assert!(parse("10aa=bb").is_empty());
        assert!(parse("").is_empty());
    }

    #[test]
    fn writes_only_when_old_bytes_match() {
        let mut mem = vec![0u8; 16];
        mem[4..6].copy_from_slice(&[1, 2]);
        let p = parse("4:0102=0304, 8:0909=0505, 15:0000=1111");
        assert_eq!(apply(&mut mem, None, &p), 1);
        assert_eq!(&mem[4..6], &[3, 4]);
        assert_eq!(&mem[8..10], &[0, 0]);
    }

    #[test]
    fn keeps_to_its_module() {
        let mut mem = vec![0u8; 8];
        let p = parse("a.dll!0:00=01, 1:00=02");
        assert_eq!(apply(&mut mem, Some("A.dll"), &p), 1);
        assert_eq!(mem[..2], [1, 0]);
        assert_eq!(apply(&mut mem, None, &p), 1);
        assert_eq!(mem[..2], [1, 2]);
    }
}
