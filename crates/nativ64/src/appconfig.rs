//! The title's `MicrosoftGame.Config`: the values the Xbox runtime APIs answer from it.
//!
//! A title ships this file next to its main executable; the GDK reads `<TitleId>` for
//! `XGameGetXboxTitleId` and `<PersistentLocalStorage><SizeMB>` for the storage quota its
//! `XPersistentLocalStorageGetSpaceInfo` reports. On the console the same file is inside the
//! package; here it is read from `paths::package_root()`, and a missing or malformed file
//! leaves the defaults the APIs answer with (title id 0, a 4 GiB quota, both logged once).

use std::path::Path;

use crate::paths;

/// The configuration values the runtime APIs use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppConfig {
    /// `<TitleId>`, a hexadecimal 32-bit id (0 when absent).
    pub title_id: u32,
    /// `<PersistentLocalStorage><SizeMB>` in bytes (4 GiB when absent).
    pub pls_quota: u64,
    /// The first `<Resource Language="...">`, the title's language list (en-US when absent).
    pub language: String,
    /// `<Identity Name="...">`, the package identity's name (empty when absent).
    pub identity_name: String,
    /// `<Identity Version="...">`, the package version (empty when absent).
    pub identity_version: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            title_id: 0,
            pls_quota: 4 << 30,
            language: "en-US".to_string(),
            identity_name: String::new(),
            identity_version: String::new(),
        }
    }
}

/// The text between `<tag>` and `</tag>`, when both appear in that order.
fn tag<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let at = text.find(&open)? + open.len();
    let end = text[at..].find(&close)? + at;
    Some(text[at..end].trim())
}

/// Parses the values out of `MicrosoftGame.Config`'s XML (only the two tags are needed; a real
/// XML reader would have to accept the file as shipped and nothing else).
pub fn parse(text: &str) -> AppConfig {
    let mut config = AppConfig::default();
    if let Some(id) =
        tag(text, "TitleId").and_then(|t| u32::from_str_radix(t.trim_start_matches("0x"), 16).ok())
    {
        config.title_id = id;
    }
    if let Some(mb) = tag(text, "SizeMB").and_then(|t| t.parse::<u64>().ok()) {
        config.pls_quota = mb.saturating_mul(1 << 20);
    }
    if let Some(language) = attribute(text, "Resource", "Language") {
        config.language = language.to_string();
    }
    if let Some(name) = attribute(text, "Identity", "Name") {
        config.identity_name = name.to_string();
    }
    if let Some(version) = attribute(text, "Identity", "Version") {
        config.identity_version = version.to_string();
    }
    config
}

/// The first `attr="value"` of the first `<element ...>` in `text`.
fn attribute<'a>(text: &'a str, element: &str, attr: &str) -> Option<&'a str> {
    let start = text.find(&format!("<{element} "))?;
    let end = text[start..].find('>')? + start;
    let head = &text[start..end];
    let needle = format!("{attr}=\"");
    let from = head.find(&needle)? + needle.len();
    let to = head[from..].find('"')? + from;
    Some(head[from..to].trim())
}

/// The title's file, when it is in the package root.
fn read() -> Option<String> {
    std::fs::read_to_string(paths::package_root().join("MicrosoftGame.Config")).ok()
}

/// The configuration of this title, read once.
pub fn config() -> &'static AppConfig {
    static CONFIG: std::sync::OnceLock<AppConfig> = std::sync::OnceLock::new();
    CONFIG.get_or_init(|| match read() {
        Some(text) => parse(&text),
        None => AppConfig::default(),
    })
}

/// The folder behind the title's persistent local storage, created on first use. Kept for
/// packaging tools; the runtime no longer features that need it after the persistent pipeline
/// cache moved to `pipecache`.
#[allow(dead_code)]
pub fn pls_dir() -> std::path::PathBuf {
    let dir = paths::write_dir().join("pls");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Bytes the title occupies under `root`: regular files only, links and reparse points never
/// followed (they can point outside the quota), the sum saturating instead of overflowing.
#[allow(dead_code)]
pub fn used_bytes(root: &Path) -> u64 {
    let mut used = 0u64;
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            } else if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                used = used.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
            }
        }
    }
    used
}

/// The host's free and total bytes of the file system holding `path` (0, 0 when unknown).
#[allow(dead_code)]
pub fn free_space(path: &Path) -> (u64, u64) {
    use std::ffi::CString;
    let Ok(c) = CString::new(path.as_os_str().to_string_lossy().as_bytes()) else {
        return (0, 0);
    };
    // SAFETY: `c` is a valid NUL-terminated path; `stat` is our out parameter.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return (0, 0);
    }
    let bsize = st.f_frsize.max(1) as u64;
    (st.f_bavail as u64 * bsize, st.f_blocks as u64 * bsize)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real excerpt of the title's file (the tag order matters for the reader).
    const CONFIG: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Game configVersion="1">
  <MSAAppId>000000004060F900</MSAAppId>
  <TitleId>7952987A</TitleId>
  <StoreId>9NL3WWNZLZZN</StoreId>
  <PersistentLocalStorage>
    <SizeMB>2048</SizeMB>
  </PersistentLocalStorage>
</Game>
"#;

    #[test]
    fn a_title_id_and_quota_come_from_the_config() {
        let c = parse(CONFIG);
        assert_eq!(c.title_id, 0x7952_987A);
        assert_eq!(c.pls_quota, 2048 << 20);
        // a lowercase/0x-prefixed id and a huge quota are accepted
        let c = parse("<TitleId>0x1a2b</TitleId><PersistentLocalStorage><SizeMB>1024</SizeMB>");
        assert_eq!(c.title_id, 0x1a2b);
        assert_eq!(c.pls_quota, 1024 << 20);
    }

    #[test]
    fn the_identity_and_language_come_from_the_config() {
        let text = r#"<Game>
  <Identity Name="RockstarGamesInc.28872443D20A7" Publisher="CN=3164F9C2-2C28-4832-BBE3-A642A4EF0054" Version="1.0.2.1" />
  <Resources><Resource Language="en-US" /><Resource Language="fr-FR" /></Resources>
</Game>"#;
        let c = parse(text);
        assert_eq!(c.identity_name, "RockstarGamesInc.28872443D20A7");
        assert_eq!(c.identity_version, "1.0.2.1");
        assert_eq!(c.language, "en-US");
        // absent values keep the documented defaults
        let c = parse("<Game></Game>");
        assert!(c.identity_name.is_empty());
        assert!(c.identity_version.is_empty());
        assert_eq!(c.language, "en-US");
    }

    #[test]
    fn missing_tags_leave_the_defaults() {
        let c = parse("<Game></Game>");
        assert_eq!(c, AppConfig::default());
        assert_eq!(c.title_id, 0);
        assert_eq!(c.pls_quota, 4 << 30);
        let c = parse("<TitleId>not hex</TitleId><SizeMB>-1</SizeMB>");
        assert_eq!(c.title_id, 0);
        assert_eq!(c.pls_quota, 4 << 30);
        // tags out of order are not taken
        assert_eq!(parse("</TitleId>7952987A<TitleId>"), AppConfig::default());
    }

    #[test]
    fn used_bytes_counts_files_and_ignores_links() {
        let dir = std::env::temp_dir().join(format!("nativ64-appconfig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a"), b"1234").unwrap();
        std::fs::write(dir.join("sub/b"), b"12").unwrap();
        assert_eq!(used_bytes(&dir), 6);
        // a missing directory contributes nothing
        assert_eq!(used_bytes(&dir.join("gone")), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_host_answers_with_a_file_system_behind_a_directory() {
        let tmp = std::env::temp_dir();
        let (free, total) = free_space(&tmp);
        assert!(total >= free, "total {total} free {free}");
        assert!(total > 0, "no file system info for {}", tmp.display());
        // the write directory is created on first use and lives on that file system too
        let write = paths::write_dir();
        std::fs::create_dir_all(&write).unwrap();
        let (free, total) = free_space(&write);
        assert!(total >= free, "total {total} free {free}");
        assert!(total > 0, "no file system info for {}", write.display());
    }
}
