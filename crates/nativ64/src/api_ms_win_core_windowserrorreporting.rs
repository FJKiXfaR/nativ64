//! `api-ms-win-core-windowserrorreporting`: `WerRegisterFile`.
//!
//! The title registers a file with Windows Error Reporting so a crash report can carry it. The
//! host never writes a WER report (the fault snapshot in `crates/nativ64-loader` is its own), so
//! the registration is kept for diagnostics and the call succeeds after validating its arguments,
//! as Windows does for a file it can name.

use std::sync::Mutex;

const S_OK: i32 = 0;
const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;

/// The last files the title registered, with their WER file type (`WER_FILE_TYPE`) and flags.
static REGISTERED: Mutex<Vec<(String, u32, u32)>> = Mutex::new(Vec::new());

/// The registered files, for the fault report and tests.
pub fn registered_files() -> Vec<(String, u32, u32)> {
    REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

win32! {
    module "api-ms-win-core-windowserrorreporting";

    // HRESULT WerRegisterFile(PCWSTR pwzFile, WER_FILE_TYPE regFileType, DWORD dwFlags):
    // WER_FILE_ANONYMOUS_DATA (0) .. WER_FILE_DELETE_WHEN_DONE (3) are the documented types.
    Native fn WerRegisterFile(file: *const u16, file_type: u32, flags: u32) -> i32 {
        if file.is_null() || file_type > 3 {
            return E_INVALIDARG;
        }
        let mut n = 0;
        // SAFETY: the caller passes a NUL-terminated string.
        while unsafe { *file.add(n) } != 0 {
            n += 1;
            // the path of a real registration is far shorter; refuse an unterminated buffer
            if n > 32_768 {
                return E_INVALIDARG;
            }
        }
        // SAFETY: n code units were just scanned.
        let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(file, n) });
        let mut list = REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
        list.push((text, file_type, flags));
        if list.len() > 32 {
            list.remove(0);
        }
        S_OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registrations_are_validated_and_kept() {
        let path: Vec<u16> = "t:\\logs\\nativ64-test.log"
            .encode_utf16()
            .chain([0])
            .collect();
        unsafe {
            assert_eq!(WerRegisterFile(path.as_ptr(), 1, 0), S_OK);
            assert_eq!(WerRegisterFile(path.as_ptr(), 4, 0), E_INVALIDARG);
            assert_eq!(WerRegisterFile(std::ptr::null(), 0, 0), E_INVALIDARG);
        }
        let files = registered_files();
        assert!(files
            .iter()
            .any(|(p, t, _)| p.contains("nativ64-test") && *t == 1));
    }
}
