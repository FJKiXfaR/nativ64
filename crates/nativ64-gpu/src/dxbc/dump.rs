//! `NATIV64_DXBC_DUMP=<dir>`: every shader a title creates is written there, named by a hash of
//! its bytes (`<hash>.dxbc`), once.

use std::path::PathBuf;

/// FNV-1a over the bytecode, 64 bits.
pub fn hash(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn dir() -> Option<&'static PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let d = PathBuf::from(std::env::var_os("NATIV64_DXBC_DUMP")?);
        std::fs::create_dir_all(&d).ok()?;
        Some(d)
    })
    .as_ref()
}

/// Writes `bytes` to the dump directory when `NATIV64_DXBC_DUMP` is set.
pub fn dump(bytes: &[u8]) {
    let Some(d) = dir() else { return };
    let p = d.join(format!("{:016x}.dxbc", hash(bytes)));
    if !p.exists() {
        let _ = std::fs::write(p, bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_differs_and_is_stable() {
        assert_eq!(hash(b""), 0xcbf2_9ce4_8422_2325);
        assert_ne!(hash(b"a"), hash(b"b"));
    }
}
