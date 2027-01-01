//! Windows 平台辅助.

#![cfg(windows)]

mod child_pipe;
mod credential_store;
mod dynamic_library;
mod elevate;
mod encoding;
mod file_ops;
mod hash;
mod http;
mod module;
mod process;
mod tun;

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HMODULE, MAX_PATH};
use windows::Win32::System::LibraryLoader::{DisableThreadLibraryCalls, GetModuleFileNameW};
use windows::Win32::System::Memory::{
    VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_GUARD, PAGE_NOACCESS,
};
use windows::Win32::System::Threading::CreateThread;

pub use child_pipe::{
    crt_fd_block, prepare_devtools_pipe, ChildPipeLaunch, DevToolsPipe, CHILD_READ_FD,
    CHILD_WRITE_FD, EXTENDED_STARTUPINFO_PRESENT, STARTUPINFOW_SIZE,
};
pub use credential_store::{
    decode_ticket_hex, enumerate_app_tickets, read_app_ticket, read_eticket, read_steam_id,
    write_app_ticket, write_app_ticket_hex, write_eticket, write_eticket_hex, write_steam_id,
    CredentialError, CredentialStatus,
};
pub use dynamic_library::{DynamicLibrary, DynamicLibraryError};
pub use elevate::{is_elevated, spawn_elevated, ElevateError, ElevatedProcess};
pub use encoding::base64_encode;
pub use file_ops::{file_identity, replace_file_atomic, GuardedFile};
pub use hash::{sha256_bytes, sha256_file};
pub use http::{
    winhttp_get, winhttp_post, winhttp_request, HttpError, HttpMethod, HttpResponse,
    WinHttpGetOptions, WinHttpRequestOptions, WinHttpTimeouts,
};
pub use module::{
    enumerate_modules, main_module_base, module_handle, module_info, module_info_by_handle,
    module_path, module_path_by_name, proc_address, read_module_bytes, ModuleInfo,
};
pub use process::{
    inject_library, process_arch, process_creation_time, process_env_var, process_image_path,
    process_modules, InjectError, ProcessArch, ProcessModuleInfo,
};
pub use tun::{
    set_wintun_library_path, TunDevice, TunError, DEFAULT_ADAPTER_NAME, WINTUN_FILE_NAME,
};

pub const DATA_DIR_NAME: &str = "steamtools";
pub const LEGACY_DATA_DIR_NAME: &str = "opensteamtool";
pub const HOST_DLL_NAME: &str = "stbase.dll";

/// 取当前用户的首选 Windows 显示语言. 仅在列表不可用时使用区域格式.
pub fn user_interface_language() -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Globalization::{
        GetUserDefaultLocaleName, GetUserPreferredUILanguages, MUI_LANGUAGE_NAME,
    };

    let (mut count, mut len) = (0, 0);
    // # Safety
    // 首次只查询 UTF-16 缓冲区长度, 第二次传入对应容量, 调用后不保留指针.
    unsafe {
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, PWSTR::null(), &mut len)
            .is_ok()
            && len > 1
        {
            let mut buf = vec![0; len as usize];
            if GetUserPreferredUILanguages(
                MUI_LANGUAGE_NAME,
                &mut count,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok()
            {
                if let Some(name) = buf.split(|c| *c == 0).next().filter(|s| !s.is_empty()) {
                    return String::from_utf16(name).ok();
                }
            }
        }
        let mut buf = [0; 85];
        let n = GetUserDefaultLocaleName(&mut buf);
        if n > 1 {
            return String::from_utf16(&buf[..n as usize - 1]).ok();
        }
    }
    None
}

/// 账号写入由本机窗口确认, 网页不能代为同意. 调用方应在工作线程等待.
pub fn confirm_achievement_changes(title: &str, message: &str) -> bool {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDOK, MB_DEFBUTTON2, MB_ICONWARNING, MB_OKCANCEL, MB_SETFOREGROUND,
    };
    let caption = HSTRING::from(format!("SteamTools · {title}"));
    let text = HSTRING::from(message);
    // # Safety
    // 文本在同步调用返回前有效, 取消或窗口创建失败都拒绝写入.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND,
        ) == IDOK
    }
}

pub fn pattern_cache_dir(steam_root: &Path, component: &str) -> PathBuf {
    data_dir(steam_root).join("pattern").join(component)
}

pub fn pattern_cache_file(steam_root: &Path, component: &str, sha256_hex: &str) -> PathBuf {
    pattern_cache_dir(steam_root, component).join(format!("{sha256_hex}.toml"))
}

pub fn legacy_pattern_cache_file(steam_root: &Path, component: &str, sha256_hex: &str) -> PathBuf {
    legacy_data_dir(steam_root)
        .join("pattern")
        .join(component)
        .join(format!("{sha256_hex}.toml"))
}

/// 检查 `[ptr, ptr + len)` 是否落在已提交且可读的内存区域.
pub fn is_readable_range(ptr: *const u8, len: usize) -> bool {
    if ptr.is_null() {
        return false;
    }
    if len == 0 {
        return true;
    }
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // # Safety
    // VirtualQuery 只查询地址属性, 不解引用指针.
    let written = unsafe {
        VirtualQuery(
            Some(ptr.cast::<c_void>()),
            &mut info,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if written == 0 || info.State != MEM_COMMIT || info.RegionSize == 0 {
        return false;
    }
    if info.Protect.0 & (PAGE_GUARD.0 | PAGE_NOACCESS.0) != 0 {
        return false;
    }
    let base = info.BaseAddress as usize;
    let address = ptr as usize;
    let Some(offset) = address.checked_sub(base) else {
        return false;
    };
    if offset >= info.RegionSize {
        return false;
    }
    len <= info.RegionSize - offset
}

pub fn module_directory(module: HMODULE) -> Option<PathBuf> {
    let mut buf = vec![0u16; MAX_PATH as usize];
    let len = unsafe { GetModuleFileNameW(module, &mut buf) };
    if len == 0 || (len as usize) >= buf.len() {
        return None;
    }
    buf.truncate(len as usize);
    let path = PathBuf::from(String::from_utf16_lossy(&buf));
    path.parent().map(Path::to_path_buf)
}

pub fn steam_root_from_module(module: HMODULE) -> Option<PathBuf> {
    module_directory(module)
}

pub fn data_dir(steam_root: &Path) -> PathBuf {
    steam_root.join(DATA_DIR_NAME)
}

pub fn legacy_data_dir(steam_root: &Path) -> PathBuf {
    steam_root.join(LEGACY_DATA_DIR_NAME)
}

pub fn legacy_data_dir_exists(steam_root: &Path) -> bool {
    legacy_data_dir(steam_root).is_dir()
}

pub fn ensure_data_dir(steam_root: &Path) -> std::io::Result<PathBuf> {
    let dir = data_dir(steam_root);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn host_log_path(steam_root: &Path) -> PathBuf {
    data_dir(steam_root).join("host.log")
}

/// 入库意图收件箱: 每行一个 app_id (十进制).
pub fn inbox_dir(steam_root: &Path) -> PathBuf {
    data_dir(steam_root).join("inbox")
}

pub fn ensure_inbox_dir(steam_root: &Path) -> std::io::Result<PathBuf> {
    let dir = inbox_dir(steam_root);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn store_inject_js_path(steam_root: &Path) -> PathBuf {
    data_dir(steam_root).join("store_inject.js")
}

pub fn write_store_inject_js(steam_root: &Path, source: &str) -> std::io::Result<PathBuf> {
    let _ = ensure_data_dir(steam_root)?;
    let path = store_inject_js_path(steam_root);
    std::fs::write(&path, source)?;
    Ok(path)
}

/// 只返回路径, 不创建该文件.
pub fn cef_remote_debugging_flag_path(steam_root: &Path) -> PathBuf {
    steam_root.join(".cef-enable-remote-debugging")
}

/// 存在表示 pipe 不可用, 下次回退端口.
pub fn cef_pipe_fallback_marker(steam_root: &Path) -> PathBuf {
    data_dir(steam_root).join("cef_pipe_unsupported")
}

/// # Safety
/// hinst 为 DllMain 传入的模块句柄.
pub unsafe fn disable_thread_library_calls_raw(hinst: *mut core::ffi::c_void) {
    let _ = DisableThreadLibraryCalls(HMODULE(hinst));
}

pub type ThreadStart = unsafe extern "system" fn(*mut core::ffi::c_void) -> u32;

/// # Safety
/// 与 Win32 CreateThread 相同约束.
pub unsafe fn spawn_thread_raw(
    start: ThreadStart,
    parameter: *mut core::ffi::c_void,
) -> windows::core::Result<()> {
    CreateThread(
        None,
        0,
        Some(start),
        Some(parameter),
        Default::default(),
        None,
    )?;
    Ok(())
}

pub fn steam_root_from_raw(hinst: *mut core::ffi::c_void) -> Option<PathBuf> {
    steam_root_from_module(HMODULE(hinst))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn data_dir_joins_steamtools() {
        let root = Path::new(r"C:\Steam");
        assert_eq!(data_dir(root), PathBuf::from(r"C:\Steam\steamtools"));
        assert_eq!(
            host_log_path(root),
            PathBuf::from(r"C:\Steam\steamtools\host.log")
        );
    }

    #[test]
    fn host_dll_name() {
        assert_eq!(HOST_DLL_NAME, "stbase.dll");
    }

    #[test]
    fn readable_range_rejects_null_and_accepts_local_buffer() {
        let buffer = [0u8; 4];
        assert!(is_readable_range(buffer.as_ptr(), buffer.len()));
        assert!(!is_readable_range(std::ptr::null(), 4));
        assert!(!is_readable_range(0x10 as *const u8, 4));
    }
}
