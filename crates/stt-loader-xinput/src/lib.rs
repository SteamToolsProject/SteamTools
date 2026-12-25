//! 代理 xinput1_4.dll, 只在 steam.exe 下加载宿主.

#![cfg(windows)]
// 导出给系统调用, 参数安全由调用方负责.
#![allow(clippy::missing_safety_doc)]

use std::ffi::{c_void, CStr};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;
const PROXY_NAME: &str = "xinput1_4";
const DATA_DIR: &str = "steamtools";
const HOST_DLL: &str = "stbase.dll";
const HOST_OLD: &str = "stbase.dll.old";
const HOST_NEW: &str = "stbase.dll.new";
const LOADER_LOG: &str = "loader.log";
const LOADER_LOG_MAX: u64 = 256 * 1024;

type FnGetState = unsafe extern "system" fn(u32, *mut core::ffi::c_void) -> u32;
type FnSetState = unsafe extern "system" fn(u32, *mut core::ffi::c_void) -> u32;
type FnGetCaps = unsafe extern "system" fn(u32, u32, *mut core::ffi::c_void) -> u32;
type FnEnable = unsafe extern "system" fn(i32);
type FnGetAudio = unsafe extern "system" fn(u32, *mut u16, *mut u32, *mut u16, *mut u32) -> u32;
type FnGetBattery = unsafe extern "system" fn(u32, u8, *mut core::ffi::c_void) -> u32;
type FnGetKeystroke = unsafe extern "system" fn(u32, u32, *mut core::ffi::c_void) -> u32;

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleFileNameW(h: *mut c_void, buf: *mut u16, size: u32) -> u32;
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetLastError() -> u32;
    fn LoadLibraryA(name: *const u8) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn GetSystemDirectoryA(buf: *mut u8, size: u32) -> u32;
    fn DisableThreadLibraryCalls(h: *mut c_void) -> i32;
}

struct RealXInput {
    get_state: Option<FnGetState>,
    set_state: Option<FnSetState>,
    get_caps: Option<FnGetCaps>,
    enable: Option<FnEnable>,
    get_audio: Option<FnGetAudio>,
    get_battery: Option<FnGetBattery>,
    get_keystroke: Option<FnGetKeystroke>,
    o100: *mut core::ffi::c_void,
    o101: *mut core::ffi::c_void,
    o102: *mut core::ffi::c_void,
    o103: *mut core::ffi::c_void,
    o104: *mut core::ffi::c_void,
    o108: *mut core::ffi::c_void,
    o109: *mut core::ffi::c_void,
}

// 只初始化一次, 之后只读, 可跨线程共享.
unsafe impl Send for RealXInput {}
unsafe impl Sync for RealXInput {}

fn empty_real() -> RealXInput {
    RealXInput {
        get_state: None,
        set_state: None,
        get_caps: None,
        enable: None,
        get_audio: None,
        get_battery: None,
        get_keystroke: None,
        o100: core::ptr::null_mut(),
        o101: core::ptr::null_mut(),
        o102: core::ptr::null_mut(),
        o103: core::ptr::null_mut(),
        o104: core::ptr::null_mut(),
        o108: core::ptr::null_mut(),
        o109: core::ptr::null_mut(),
    }
}

unsafe fn proc_opt<T>(module: *mut core::ffi::c_void, name: &CStr) -> Option<T> {
    let p = GetProcAddress(module, name.as_ptr().cast());
    if p.is_null() {
        None
    } else {
        Some(core::mem::transmute_copy(&p))
    }
}

fn load_real_xinput() -> RealXInput {
    unsafe {
        let mut sys = [0u8; 260];
        let n = GetSystemDirectoryA(sys.as_mut_ptr(), sys.len() as u32);
        if n == 0 || (n as usize) >= sys.len() {
            return empty_real();
        }
        let dir = CStr::from_ptr(sys.as_ptr().cast())
            .to_string_lossy()
            .into_owned();
        let mut path = dir.into_bytes();
        path.extend_from_slice(b"\\xinput1_4.dll\0");
        let module = LoadLibraryA(path.as_ptr());
        if module.is_null() {
            return empty_real();
        }

        RealXInput {
            get_state: proc_opt(module, c"XInputGetState"),
            set_state: proc_opt(module, c"XInputSetState"),
            get_caps: proc_opt(module, c"XInputGetCapabilities"),
            enable: proc_opt(module, c"XInputEnable"),
            get_audio: proc_opt(module, c"XInputGetAudioDeviceIds"),
            get_battery: proc_opt(module, c"XInputGetBatteryInformation"),
            get_keystroke: proc_opt(module, c"XInputGetKeystroke"),
            o100: GetProcAddress(module, 100 as *const u8),
            o101: GetProcAddress(module, 101 as *const u8),
            o102: GetProcAddress(module, 102 as *const u8),
            o103: GetProcAddress(module, 103 as *const u8),
            o104: GetProcAddress(module, 104 as *const u8),
            o108: GetProcAddress(module, 108 as *const u8),
            o109: GetProcAddress(module, 109 as *const u8),
        }
    }
}

fn real() -> &'static RealXInput {
    static REAL: OnceLock<RealXInput> = OnceLock::new();
    REAL.get_or_init(load_real_xinput)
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

/// 新宿主加载失败时, 用上次保留的 .old 顶回去并重试.
fn restore_old_over_broken_host(steam_root: &Path) -> bool {
    let host = steam_root.join(HOST_DLL);
    let old = steam_root.join(HOST_OLD);
    if !old.is_file() {
        return false;
    }
    if host.exists() {
        let bad = steam_root.join(format!("{HOST_DLL}.bad"));
        let _ = fs::remove_file(&bad);
        if fs::rename(&host, &bad).is_err() {
            return false;
        }
    }
    fs::rename(&old, &host).is_ok()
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
    let mut loaded = !LoadLibraryW(wide.as_ptr()).is_null();
    let mut win_err = if loaded { 0 } else { GetLastError() };
    let mut restored_note = restored;
    if !loaded && restore_old_over_broken_host(&root) {
        loaded = !LoadLibraryW(wide.as_ptr()).is_null();
        win_err = if loaded { 0 } else { GetLastError() };
        restored_note = "old_over_broken";
    }
    append_loader_log(
        &root,
        &format!(
            "event=host_load ok={} restored={restored_note} loader_version={} win_err={win_err} host_present={} old_present={} new_present={}",
            u8::from(loaded),
            env!("CARGO_PKG_VERSION"),
            u8::from(host.is_file()),
            u8::from(root.join(HOST_OLD).is_file()),
            u8::from(root.join(HOST_NEW).is_file()),
        ),
    );
}

#[no_mangle]
pub unsafe extern "system" fn XInputGetState(user: u32, state: *mut core::ffi::c_void) -> u32 {
    match real().get_state {
        Some(f) => f(user, state),
        None => ERROR_DEVICE_NOT_CONNECTED,
    }
}

#[no_mangle]
pub unsafe extern "system" fn XInputSetState(user: u32, vib: *mut core::ffi::c_void) -> u32 {
    match real().set_state {
        Some(f) => f(user, vib),
        None => ERROR_DEVICE_NOT_CONNECTED,
    }
}

#[no_mangle]
pub unsafe extern "system" fn XInputGetCapabilities(
    user: u32,
    flags: u32,
    caps: *mut core::ffi::c_void,
) -> u32 {
    match real().get_caps {
        Some(f) => f(user, flags, caps),
        None => ERROR_DEVICE_NOT_CONNECTED,
    }
}

#[no_mangle]
pub unsafe extern "system" fn XInputEnable(enable: i32) {
    if let Some(f) = real().enable {
        f(enable);
    }
}

#[no_mangle]
pub unsafe extern "system" fn XInputGetAudioDeviceIds(
    user: u32,
    render_id: *mut u16,
    render_count: *mut u32,
    capture_id: *mut u16,
    capture_count: *mut u32,
) -> u32 {
    match real().get_audio {
        Some(f) => f(user, render_id, render_count, capture_id, capture_count),
        None => ERROR_DEVICE_NOT_CONNECTED,
    }
}

#[no_mangle]
pub unsafe extern "system" fn XInputGetBatteryInformation(
    user: u32,
    dev_type: u8,
    info: *mut core::ffi::c_void,
) -> u32 {
    match real().get_battery {
        Some(f) => f(user, dev_type, info),
        None => ERROR_DEVICE_NOT_CONNECTED,
    }
}

#[no_mangle]
pub unsafe extern "system" fn XInputGetKeystroke(
    user: u32,
    reserved: u32,
    keystroke: *mut core::ffi::c_void,
) -> u32 {
    match real().get_keystroke {
        Some(f) => f(user, reserved, keystroke),
        None => ERROR_DEVICE_NOT_CONNECTED,
    }
}

#[no_mangle]
pub unsafe extern "system" fn XInputOrdinal100(a1: u32, a2: *mut core::ffi::c_void) -> u32 {
    let p = real().o100;
    if p.is_null() {
        return ERROR_DEVICE_NOT_CONNECTED;
    }
    let f: unsafe extern "system" fn(u32, *mut core::ffi::c_void) -> u32 = core::mem::transmute(p);
    f(a1, a2)
}

#[no_mangle]
pub unsafe extern "system" fn XInputOrdinal101(
    a1: u32,
    a2: u32,
    a3: *mut core::ffi::c_void,
) -> u32 {
    let p = real().o101;
    if p.is_null() {
        return ERROR_DEVICE_NOT_CONNECTED;
    }
    let f: unsafe extern "system" fn(u32, u32, *mut core::ffi::c_void) -> u32 =
        core::mem::transmute(p);
    f(a1, a2, a3)
}

#[no_mangle]
pub unsafe extern "system" fn XInputOrdinal102(a1: u32) -> u32 {
    let p = real().o102;
    if p.is_null() {
        return ERROR_DEVICE_NOT_CONNECTED;
    }
    let f: unsafe extern "system" fn(u32) -> u32 = core::mem::transmute(p);
    f(a1)
}

#[no_mangle]
pub unsafe extern "system" fn XInputOrdinal103(a1: u32) -> u32 {
    let p = real().o103;
    if p.is_null() {
        return ERROR_DEVICE_NOT_CONNECTED;
    }
    let f: unsafe extern "system" fn(u32) -> u32 = core::mem::transmute(p);
    f(a1)
}

#[no_mangle]
pub unsafe extern "system" fn XInputOrdinal104(a1: u32, a2: *mut core::ffi::c_void) -> u32 {
    let p = real().o104;
    if p.is_null() {
        return ERROR_DEVICE_NOT_CONNECTED;
    }
    let f: unsafe extern "system" fn(u32, *mut core::ffi::c_void) -> u32 = core::mem::transmute(p);
    f(a1, a2)
}

#[no_mangle]
pub unsafe extern "system" fn XInputOrdinal108(
    a1: u32,
    a2: *mut core::ffi::c_void,
    a3: *mut core::ffi::c_void,
    a4: *mut core::ffi::c_void,
    a5: *mut core::ffi::c_void,
) -> u32 {
    let p = real().o108;
    if p.is_null() {
        return ERROR_DEVICE_NOT_CONNECTED;
    }
    let f: unsafe extern "system" fn(
        u32,
        *mut core::ffi::c_void,
        *mut core::ffi::c_void,
        *mut core::ffi::c_void,
        *mut core::ffi::c_void,
    ) -> u32 = core::mem::transmute(p);
    f(a1, a2, a3, a4, a5)
}

#[no_mangle]
pub unsafe extern "system" fn XInputOrdinal109(
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> u32 {
    let p = real().o109;
    if p.is_null() {
        return ERROR_DEVICE_NOT_CONNECTED;
    }
    let f: unsafe extern "system" fn(usize, usize, usize, usize, usize) -> u32 =
        core::mem::transmute(p);
    f(a1, a2, a3, a4, a5)
}

const DLL_PROCESS_ATTACH: u32 = 1;

// 由系统加载器调用, 不是 Rust 侧直接调.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "system" fn DllMain(
    hinst: *mut core::ffi::c_void,
    reason: u32,
    _reserved: *mut core::ffi::c_void,
) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        unsafe {
            let _ = DisableThreadLibraryCalls(hinst);
            let _ = real();
            load_host_if_steam();
        }
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("stt-loader-xinput-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn split_path_handles_windows_separators() {
        let wide: Vec<u16> = "E:\\Steam\\steam.exe".encode_utf16().collect();
        let (dir, name) = split_path(&wide).unwrap();
        assert_eq!(dir, PathBuf::from("E:\\Steam"));
        assert_eq!(name, "steam.exe");
    }

    #[test]
    fn restore_falls_back_to_new_copy() {
        let root = temp_dir("new");
        fs::write(root.join(HOST_NEW), b"new").unwrap();
        assert_eq!(restore_host_if_missing(&root), "new");
        assert_eq!(fs::read(root.join(HOST_DLL)).unwrap(), b"new");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_keeps_existing_host() {
        let root = temp_dir("keep");
        fs::write(root.join(HOST_DLL), b"cur").unwrap();
        fs::write(root.join(HOST_OLD), b"old").unwrap();
        assert_eq!(restore_host_if_missing(&root), "none");
        assert_eq!(fs::read(root.join(HOST_DLL)).unwrap(), b"cur");
    }

    #[test]
    fn broken_host_falls_back_to_old_backup() {
        let root = temp_dir("broken");
        fs::write(root.join(HOST_DLL), b"bad").unwrap();
        fs::write(root.join(HOST_OLD), b"old").unwrap();
        assert!(restore_old_over_broken_host(&root));
        assert_eq!(fs::read(root.join(HOST_DLL)).unwrap(), b"old");
        assert_eq!(
            fs::read(root.join(format!("{HOST_DLL}.bad"))).unwrap(),
            b"bad"
        );
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&root);
    }
}
