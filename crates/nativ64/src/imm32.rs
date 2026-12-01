//! `imm32`: the input method manager of a machine with no IME installed.
//!
//! No window has an input context (`ImmGetContext` returns NULL), so there is no composition
//! to read or change. Associating a context reports no previous one and succeeds.

const IMM_ERROR_NODATA: i32 = -1;

win32! {
    module "imm32";
    Native fn ImmGetContext(_hwnd: usize) -> usize { 0 }
    Native fn ImmReleaseContext(_hwnd: usize, _himc: usize) -> i32 { 1 }
    Native fn ImmAssociateContext(_hwnd: usize, _himc: usize) -> usize { 0 }
    Native fn ImmAssociateContextEx(_hwnd: usize, _himc: usize, _flags: u32) -> i32 { 1 }
    Native fn ImmGetCompositionStringW(_himc: usize, _index: u32, _buf: *mut u8, _len: u32) -> i32 {
        IMM_ERROR_NODATA
    }
    Native fn ImmSetCompositionStringW(
        _himc: usize, _index: u32, _comp: *const u8, _comp_len: u32, _read: *const u8, _read_len: u32
    ) -> i32 {
        0
    }
    Native fn ImmGetConversionStatus(_himc: usize, conversion: *mut u32, sentence: *mut u32) -> i32 {
        if !conversion.is_null() {
            conversion.write_unaligned(0);
        }
        if !sentence.is_null() {
            sentence.write_unaligned(0);
        }
        0
    }
    Native fn ImmNotifyIME(_himc: usize, _action: u32, _index: u32, _value: u32) -> i32 { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_input_context() {
        unsafe {
            assert_eq!(ImmGetContext(0x1234), 0);
            assert_eq!(ImmAssociateContext(0x1234, 0), 0);
            assert_eq!(
                ImmGetCompositionStringW(0, 8, std::ptr::null_mut(), 0),
                IMM_ERROR_NODATA
            );
            let (mut c, mut s) = (5u32, 5u32);
            assert_eq!(ImmGetConversionStatus(0, &mut c, &mut s), 0);
            assert_eq!((c, s), (0, 0));
        }
        assert!(crate::lookup("IMM32.dll", "ImmNotifyIME").is_some());
    }
}
