//! 代理 dwmapi.dll, 只在 steam.exe 下加载宿主.

#![cfg(windows)]

use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const PROXY_NAME: &str = "dwmapi";
const DATA_DIR: &str = "steamtools";
const HOST_DLL: &str = "stbase.dll";
const HOST_OLD: &str = "stbase.dll.old";
const HOST_NEW: &str = "stbase.dll.new";
const LOADER_LOG: &str = "loader.log";
const LOADER_LOG_MAX: u64 = 256 * 1024;

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleFileNameW(h: *mut c_void, buf: *mut u16, size: u32) -> u32;
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetLastError() -> u32;
    fn DisableThreadLibraryCalls(h: *mut c_void) -> i32;
}

unsafe fn module_path_w(module: *mut c_void) -> Option<Vec<u16>> {
    let mut buf = [0u16; 520];
    let len = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    Some(buf[..len].to_vec())
}

fn split_path(path: &[u16]) -> Option<(PathBuf, String)> {
    let text = String::from_utf16_lossy(path);
    let (dir, name) = text.rsplit_once(['\\', '/'])?;
    Some((PathBuf::from(dir), name.to_owned()))
}

fn wide_z(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 上次换宿主中断时缺 stbase.dll, 先拿 .old 顶回去, 没有再试 .new.
fn restore_host_if_missing(steam_root: &Path) -> &'static str {
    let host = steam_root.join(HOST_DLL);
    if host.is_file() {
        return "none";
    }
    let old = steam_root.join(HOST_OLD);
    if old.is_file() && fs::rename(&old, &host).is_ok() {
        return "old";
    }
    let new = steam_root.join(HOST_NEW);
    if new.is_file() && fs::rename(&new, &host).is_ok() {
        return "new";
    }
    "none"
}

fn append_loader_log(steam_root: &Path, fields: &str) {
    let dir = steam_root.join(DATA_DIR);
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(LOADER_LOG);
    if fs::metadata(&path).is_ok_and(|meta| meta.len() > LOADER_LOG_MAX) {
        let backup = dir.join(format!("{LOADER_LOG}.1"));
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(&path, &backup);
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |delta| delta.as_millis());
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(
            file,
            "ts_unix_ms={ts} pid={} proxy={PROXY_NAME} {fields}",
            std::process::id()
        );
    }
}

// 只在 steam.exe 里加载宿主; 宿主失败也放行, 绝不让代理加载失败拖垮 Steam.
unsafe fn load_host_if_steam() {
    let Some(exe) = module_path_w(core::ptr::null_mut()) else {
        return;
    };
    let Some((root, exe_name)) = split_path(&exe) else {
        return;
    };
    if !exe_name.eq_ignore_ascii_case("steam.exe") {
        return;
    }

    let restored = restore_host_if_missing(&root);
    let host = root.join(HOST_DLL);
    let wide = wide_z(&host);
    let loaded = !LoadLibraryW(wide.as_ptr()).is_null();
    let win_err = if loaded { 0 } else { GetLastError() };
    append_loader_log(
        &root,
        &format!(
            "event=host_load ok={} restored={restored} win_err={win_err} host_present={} old_present={} new_present={}",
            u8::from(loaded),
            u8::from(host.is_file()),
            u8::from(root.join(HOST_OLD).is_file()),
            u8::from(root.join(HOST_NEW).is_file()),
        ),
    );
}

const DLL_PROCESS_ATTACH: u32 = 1;

// 由系统加载器调用, 不是 Rust 侧直接调.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "system" fn DllMain(hinst: *mut c_void, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        unsafe {
            let _ = DisableThreadLibraryCalls(hinst);
            load_host_if_steam();
        }
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_path_handles_windows_separators() {
        let wide: Vec<u16> = "E:\\Steam\\steam.exe".encode_utf16().collect();
        let (dir, name) = split_path(&wide).unwrap();
        assert_eq!(dir, PathBuf::from("E:\\Steam"));
        assert_eq!(name, "steam.exe");
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("stt-loader-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn restore_prefers_old_backup() {
        let root = temp_dir("old");
        fs::write(root.join(HOST_OLD), b"old").unwrap();
        fs::write(root.join(HOST_NEW), b"new").unwrap();
        assert_eq!(restore_host_if_missing(&root), "old");
        assert_eq!(fs::read(root.join(HOST_DLL)).unwrap(), b"old");
        assert!(root.join(HOST_NEW).is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_keeps_existing_host() {
        let root = temp_dir("keep");
        fs::write(root.join(HOST_DLL), b"cur").unwrap();
        fs::write(root.join(HOST_OLD), b"old").unwrap();
        assert_eq!(restore_host_if_missing(&root), "none");
        assert_eq!(fs::read(root.join(HOST_DLL)).unwrap(), b"cur");
        let _ = fs::remove_dir_all(&root);
    }
}
