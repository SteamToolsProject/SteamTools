//! 运行时动态加载 DLL.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DynamicLibraryError {
    #[error("LoadLibraryW failed")]
    LoadFailed,
    #[error("invalid symbol name")]
    InvalidSymbol,
}

/// 已加载的 DLL 句柄; Drop 时 FreeLibrary.
pub struct DynamicLibrary {
    handle: HMODULE,
}

// SAFETY: 模块句柄进程内有效, 调用方负责串行化符号调用.
unsafe impl Send for DynamicLibrary {}
unsafe impl Sync for DynamicLibrary {}

impl DynamicLibrary {
    pub fn load(path: &Path) -> Result<Self, DynamicLibraryError> {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // # Safety
        // wide 以 NUL 结尾且在本调用期间有效.
        let handle = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }
            .map_err(|_| DynamicLibraryError::LoadFailed)?;
        if handle.0.is_null() {
            return Err(DynamicLibraryError::LoadFailed);
        }
        Ok(Self { handle })
    }

    pub fn symbol(&self, name: &str) -> Option<*const c_void> {
        let cname = std::ffi::CString::new(name).ok()?;
        // # Safety
        // handle 有效, cname 以 NUL 结尾.
        let proc = unsafe { GetProcAddress(self.handle, PCSTR(cname.as_ptr().cast())) }?;
        Some(proc as *const c_void)
    }
}

impl Drop for DynamicLibrary {
    fn drop(&mut self) {
        // # Safety
        // handle 由本结构独占.
        let _ = unsafe { FreeLibrary(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_system_dll_and_resolves_symbol() {
        let lib = DynamicLibrary::load(Path::new("kernel32.dll")).unwrap();
        assert!(lib.symbol("GetCurrentProcessId").is_some());
        assert!(lib.symbol("DefinitelyNotAnExport").is_none());
    }

    #[test]
    fn missing_dll_fails() {
        assert_eq!(
            DynamicLibrary::load(Path::new("definitely_missing_steamtools_test.dll")).err(),
            Some(DynamicLibraryError::LoadFailed)
        );
    }
}
