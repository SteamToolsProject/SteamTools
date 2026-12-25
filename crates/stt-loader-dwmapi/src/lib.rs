//! 代理 dwmapi.dll, 只在 steam.exe 下加载宿主.

#![cfg(windows)]
// 导出给系统调用, 参数安全由调用方负责.
#![allow(clippy::missing_safety_doc)]

use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const PROXY_NAME: &str = "dwmapi";
const E_FAIL: i32 = 0x8000_4005u32 as i32;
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
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn GetSystemDirectoryW(buf: *mut u16, size: u32) -> u32;
    fn GetLastError() -> u32;
    fn DisableThreadLibraryCalls(h: *mut c_void) -> i32;
}

type DwmFn = unsafe extern "system" fn(usize, usize, usize, usize, usize) -> i32;
type DwmRawFn = unsafe extern "system" fn(usize, usize, usize, usize, usize) -> usize;

struct RealDwm {
    dll_can_unload_now: Option<DwmFn>,
    dll_get_class_object: Option<DwmFn>,
    attach_mil: Option<DwmFn>,
    def_window_proc: Option<DwmFn>,
    detach_mil: Option<DwmFn>,
    enable_blur_behind: Option<DwmFn>,
    enable_composition: Option<DwmFn>,
    enable_mmcss: Option<DwmFn>,
    extend_frame: Option<DwmFn>,
    flush: Option<DwmFn>,
    get_colorization_color: Option<DwmFn>,
    get_composition_timing: Option<DwmFn>,
    get_graphics_stream_client: Option<DwmFn>,
    get_graphics_stream_transform: Option<DwmFn>,
    get_transport_attributes: Option<DwmFn>,
    get_unmet_tab_requirements: Option<DwmFn>,
    get_window_attribute: Option<DwmFn>,
    invalidate_iconic_bitmaps: Option<DwmFn>,
    is_composition_enabled: Option<DwmFn>,
    modify_previous_dx_frame: Option<DwmFn>,
    query_thumbnail_source_size: Option<DwmFn>,
    register_thumbnail: Option<DwmFn>,
    render_gesture: Option<DwmFn>,
    set_dx_frame_duration: Option<DwmFn>,
    set_iconic_live_preview: Option<DwmFn>,
    set_iconic_thumbnail: Option<DwmFn>,
    set_present_parameters: Option<DwmFn>,
    set_window_attribute: Option<DwmFn>,
    show_contact: Option<DwmFn>,
    tether_contact: Option<DwmFn>,
    tether_text_contact: Option<DwmFn>,
    transition_owned_window: Option<DwmFn>,
    unregister_thumbnail: Option<DwmFn>,
    update_thumbnail_properties: Option<DwmFn>,
    dwmp_allocate_security_descriptor: Option<DwmRawFn>,
    dwmp_dx_get_window_shared_surface: Option<DwmRawFn>,
    dwmp_dx_update_window_shared_surface: Option<DwmRawFn>,
    dwmp_dxgi_is_thread_desktop_composited: Option<DwmRawFn>,
    dwmp_enable_dda_support: Option<DwmRawFn>,
    dwmp_free_security_descriptor: Option<DwmRawFn>,
    dwmp_get_colorization_parameters: Option<DwmRawFn>,
    dwmp_render_flick: Option<DwmRawFn>,
    dwmp_set_colorization_parameters: Option<DwmRawFn>,
    dwmp_update_proxy_window_for_capture: Option<DwmRawFn>,
}

// 只初始化一次, 之后只读, 可跨线程共享.
unsafe impl Send for RealDwm {}
unsafe impl Sync for RealDwm {}

fn empty_real() -> RealDwm {
    RealDwm {
        dll_can_unload_now: None,
        dll_get_class_object: None,
        attach_mil: None,
        def_window_proc: None,
        detach_mil: None,
        enable_blur_behind: None,
        enable_composition: None,
        enable_mmcss: None,
        extend_frame: None,
        flush: None,
        get_colorization_color: None,
        get_composition_timing: None,
        get_graphics_stream_client: None,
        get_graphics_stream_transform: None,
        get_transport_attributes: None,
        get_unmet_tab_requirements: None,
        get_window_attribute: None,
        invalidate_iconic_bitmaps: None,
        is_composition_enabled: None,
        modify_previous_dx_frame: None,
        query_thumbnail_source_size: None,
        register_thumbnail: None,
        render_gesture: None,
        set_dx_frame_duration: None,
        set_iconic_live_preview: None,
        set_iconic_thumbnail: None,
        set_present_parameters: None,
        set_window_attribute: None,
        show_contact: None,
        tether_contact: None,
        tether_text_contact: None,
        transition_owned_window: None,
        unregister_thumbnail: None,
        update_thumbnail_properties: None,
        dwmp_allocate_security_descriptor: None,
        dwmp_dx_get_window_shared_surface: None,
        dwmp_dx_update_window_shared_surface: None,
        dwmp_dxgi_is_thread_desktop_composited: None,
        dwmp_enable_dda_support: None,
        dwmp_free_security_descriptor: None,
        dwmp_get_colorization_parameters: None,
        dwmp_render_flick: None,
        dwmp_set_colorization_parameters: None,
        dwmp_update_proxy_window_for_capture: None,
    }
}

unsafe fn proc_opt<T: Copy>(module: *mut c_void, name: &std::ffi::CStr) -> Option<T> {
    let p = GetProcAddress(module, name.as_ptr().cast());
    if p.is_null() {
        None
    } else {
        Some(core::mem::transmute_copy(&p))
    }
}

// 按绝对路径加载系统 dwmapi, 避免解析回本代理.
fn load_real_dwm() -> RealDwm {
    unsafe {
        let mut sys = [0u16; 260];
        let n = GetSystemDirectoryW(sys.as_mut_ptr(), sys.len() as u32) as usize;
        if n == 0 || n >= sys.len() {
            return empty_real();
        }
        let mut path: Vec<u16> = sys[..n].to_vec();
        path.extend("\\dwmapi.dll".encode_utf16());
        path.push(0);
        let module = LoadLibraryW(path.as_ptr());
        if module.is_null() {
            return empty_real();
        }

        RealDwm {
            dll_can_unload_now: proc_opt(module, c"DllCanUnloadNow"),
            dll_get_class_object: proc_opt(module, c"DllGetClassObject"),
            attach_mil: proc_opt(module, c"DwmAttachMilContent"),
            def_window_proc: proc_opt(module, c"DwmDefWindowProc"),
            detach_mil: proc_opt(module, c"DwmDetachMilContent"),
            enable_blur_behind: proc_opt(module, c"DwmEnableBlurBehindWindow"),
            enable_composition: proc_opt(module, c"DwmEnableComposition"),
            enable_mmcss: proc_opt(module, c"DwmEnableMMCSS"),
            extend_frame: proc_opt(module, c"DwmExtendFrameIntoClientArea"),
            flush: proc_opt(module, c"DwmFlush"),
            get_colorization_color: proc_opt(module, c"DwmGetColorizationColor"),
            get_composition_timing: proc_opt(module, c"DwmGetCompositionTimingInfo"),
            get_graphics_stream_client: proc_opt(module, c"DwmGetGraphicsStreamClient"),
            get_graphics_stream_transform: proc_opt(module, c"DwmGetGraphicsStreamTransformHint"),
            get_transport_attributes: proc_opt(module, c"DwmGetTransportAttributes"),
            get_unmet_tab_requirements: proc_opt(module, c"DwmGetUnmetTabRequirements"),
            get_window_attribute: proc_opt(module, c"DwmGetWindowAttribute"),
            invalidate_iconic_bitmaps: proc_opt(module, c"DwmInvalidateIconicBitmaps"),
            is_composition_enabled: proc_opt(module, c"DwmIsCompositionEnabled"),
            modify_previous_dx_frame: proc_opt(module, c"DwmModifyPreviousDxFrameDuration"),
            query_thumbnail_source_size: proc_opt(module, c"DwmQueryThumbnailSourceSize"),
            register_thumbnail: proc_opt(module, c"DwmRegisterThumbnail"),
            render_gesture: proc_opt(module, c"DwmRenderGesture"),
            set_dx_frame_duration: proc_opt(module, c"DwmSetDxFrameDuration"),
            set_iconic_live_preview: proc_opt(module, c"DwmSetIconicLivePreviewBitmap"),
            set_iconic_thumbnail: proc_opt(module, c"DwmSetIconicThumbnail"),
            set_present_parameters: proc_opt(module, c"DwmSetPresentParameters"),
            set_window_attribute: proc_opt(module, c"DwmSetWindowAttribute"),
            show_contact: proc_opt(module, c"DwmShowContact"),
            tether_contact: proc_opt(module, c"DwmTetherContact"),
            tether_text_contact: proc_opt(module, c"DwmTetherTextContact"),
            transition_owned_window: proc_opt(module, c"DwmTransitionOwnedWindow"),
            unregister_thumbnail: proc_opt(module, c"DwmUnregisterThumbnail"),
            update_thumbnail_properties: proc_opt(module, c"DwmUpdateThumbnailProperties"),
            dwmp_allocate_security_descriptor: proc_opt(module, c"DwmpAllocateSecurityDescriptor"),
            dwmp_dx_get_window_shared_surface: proc_opt(module, c"DwmpDxGetWindowSharedSurface"),
            dwmp_dx_update_window_shared_surface: proc_opt(
                module,
                c"DwmpDxUpdateWindowSharedSurface",
            ),
            dwmp_dxgi_is_thread_desktop_composited: proc_opt(
                module,
                c"DwmpDxgiIsThreadDesktopComposited",
            ),
            dwmp_enable_dda_support: proc_opt(module, c"DwmpEnableDDASupport"),
            dwmp_free_security_descriptor: proc_opt(module, c"DwmpFreeSecurityDescriptor"),
            dwmp_get_colorization_parameters: proc_opt(module, c"DwmpGetColorizationParameters"),
            dwmp_render_flick: proc_opt(module, c"DwmpRenderFlick"),
            dwmp_set_colorization_parameters: proc_opt(module, c"DwmpSetColorizationParameters"),
            dwmp_update_proxy_window_for_capture: proc_opt(
                module,
                c"DwmpUpdateProxyWindowForCapture",
            ),
        }
    }
}

fn real() -> &'static RealDwm {
    static REAL: OnceLock<RealDwm> = OnceLock::new();
    REAL.get_or_init(load_real_dwm)
}

unsafe fn call(f: Option<DwmFn>, args: [usize; 5]) -> i32 {
    match f {
        Some(f) => f(args[0], args[1], args[2], args[3], args[4]),
        None => E_FAIL,
    }
}

macro_rules! dwm_stub {
    ($name:ident, $field:ident) => {
        #[no_mangle]
        pub unsafe extern "system" fn $name() -> i32 {
            call(real().$field, [0; 5])
        }
    };
    ($name:ident, $field:ident, $a:ident) => {
        #[no_mangle]
        pub unsafe extern "system" fn $name($a: usize) -> i32 {
            call(real().$field, [$a, 0, 0, 0, 0])
        }
    };
    ($name:ident, $field:ident, $a:ident, $b:ident) => {
        #[no_mangle]
        pub unsafe extern "system" fn $name($a: usize, $b: usize) -> i32 {
            call(real().$field, [$a, $b, 0, 0, 0])
        }
    };
    ($name:ident, $field:ident, $a:ident, $b:ident, $c:ident) => {
        #[no_mangle]
        pub unsafe extern "system" fn $name($a: usize, $b: usize, $c: usize) -> i32 {
            call(real().$field, [$a, $b, $c, 0, 0])
        }
    };
    ($name:ident, $field:ident, $a:ident, $b:ident, $c:ident, $d:ident) => {
        #[no_mangle]
        pub unsafe extern "system" fn $name($a: usize, $b: usize, $c: usize, $d: usize) -> i32 {
            call(real().$field, [$a, $b, $c, $d, 0])
        }
    };
}

macro_rules! dwm_stub5 {
    ($name:ident, $field:ident) => {
        #[no_mangle]
        pub unsafe extern "system" fn $name(
            a: usize,
            b: usize,
            c: usize,
            d: usize,
            e: usize,
        ) -> i32 {
            call(real().$field, [a, b, c, d, e])
        }
    };
}

macro_rules! dwm_stub5_raw {
    ($name:ident, $field:ident) => {
        #[no_mangle]
        pub unsafe extern "system" fn $name(
            a: usize,
            b: usize,
            c: usize,
            d: usize,
            e: usize,
        ) -> usize {
            match real().$field {
                Some(f) => f(a, b, c, d, e),
                None => E_FAIL as u32 as usize,
            }
        }
    };
}

dwm_stub!(DllCanUnloadNow, dll_can_unload_now);
dwm_stub!(DllGetClassObject, dll_get_class_object, rclsid, riid, ppv);
dwm_stub!(DwmAttachMilContent, attach_mil, hwnd);
dwm_stub!(DwmDetachMilContent, detach_mil, hwnd);
dwm_stub!(DwmEnableBlurBehindWindow, enable_blur_behind, hwnd, p);
dwm_stub!(DwmEnableComposition, enable_composition, action);
dwm_stub!(DwmEnableMMCSS, enable_mmcss, enable);
dwm_stub!(DwmExtendFrameIntoClientArea, extend_frame, hwnd, margins);
dwm_stub!(DwmFlush, flush);
dwm_stub!(
    DwmGetColorizationColor,
    get_colorization_color,
    color,
    opaque
);
dwm_stub!(
    DwmGetCompositionTimingInfo,
    get_composition_timing,
    hwnd,
    info
);
dwm_stub!(
    DwmGetGraphicsStreamClient,
    get_graphics_stream_client,
    index,
    uuid
);
dwm_stub!(
    DwmGetGraphicsStreamTransformHint,
    get_graphics_stream_transform,
    index,
    hint
);
dwm_stub!(
    DwmGetTransportAttributes,
    get_transport_attributes,
    remoting,
    connected,
    generation
);
dwm_stub!(
    DwmGetUnmetTabRequirements,
    get_unmet_tab_requirements,
    hwnd,
    value
);
dwm_stub!(
    DwmGetWindowAttribute,
    get_window_attribute,
    hwnd,
    attr,
    pv,
    cb
);
dwm_stub!(DwmInvalidateIconicBitmaps, invalidate_iconic_bitmaps, hwnd);
dwm_stub!(DwmIsCompositionEnabled, is_composition_enabled, enabled);
dwm_stub!(
    DwmModifyPreviousDxFrameDuration,
    modify_previous_dx_frame,
    hwnd,
    refreshes,
    relative
);
dwm_stub!(
    DwmQueryThumbnailSourceSize,
    query_thumbnail_source_size,
    thumb,
    size
);
dwm_stub!(DwmRegisterThumbnail, register_thumbnail, dest, src, thumb);
dwm_stub!(
    DwmRenderGesture,
    render_gesture,
    gesture,
    contacts,
    ids,
    points
);
dwm_stub!(
    DwmSetDxFrameDuration,
    set_dx_frame_duration,
    hwnd,
    refreshes
);
dwm_stub!(
    DwmSetIconicLivePreviewBitmap,
    set_iconic_live_preview,
    hwnd,
    bmp,
    pt,
    flags
);
dwm_stub!(
    DwmSetIconicThumbnail,
    set_iconic_thumbnail,
    hwnd,
    bmp,
    flags
);
dwm_stub!(
    DwmSetPresentParameters,
    set_present_parameters,
    hwnd,
    params
);
dwm_stub!(
    DwmSetWindowAttribute,
    set_window_attribute,
    hwnd,
    attr,
    pv,
    cb
);
dwm_stub!(DwmShowContact, show_contact, pointer, show);
dwm_stub!(DwmTetherContact, tether_contact, pointer, enable, pt);
dwm_stub!(
    DwmTransitionOwnedWindow,
    transition_owned_window,
    hwnd,
    target
);
dwm_stub!(DwmUnregisterThumbnail, unregister_thumbnail, thumb);
dwm_stub!(
    DwmUpdateThumbnailProperties,
    update_thumbnail_properties,
    thumb,
    props
);
dwm_stub5!(DwmTetherTextContact, tether_text_contact);
dwm_stub5_raw!(
    DwmpAllocateSecurityDescriptor,
    dwmp_allocate_security_descriptor
);
dwm_stub5_raw!(
    DwmpDxGetWindowSharedSurface,
    dwmp_dx_get_window_shared_surface
);
dwm_stub5_raw!(
    DwmpDxUpdateWindowSharedSurface,
    dwmp_dx_update_window_shared_surface
);
dwm_stub5_raw!(
    DwmpDxgiIsThreadDesktopComposited,
    dwmp_dxgi_is_thread_desktop_composited
);
dwm_stub5_raw!(DwmpEnableDDASupport, dwmp_enable_dda_support);
dwm_stub5_raw!(DwmpFreeSecurityDescriptor, dwmp_free_security_descriptor);
dwm_stub5_raw!(
    DwmpGetColorizationParameters,
    dwmp_get_colorization_parameters
);
dwm_stub5_raw!(DwmpRenderFlick, dwmp_render_flick);
dwm_stub5_raw!(
    DwmpSetColorizationParameters,
    dwmp_set_colorization_parameters
);
dwm_stub5_raw!(
    DwmpUpdateProxyWindowForCapture,
    dwmp_update_proxy_window_for_capture
);

// DwmDefWindowProc 返回 BOOL, 缺实现时返回 0 (未处理).
#[no_mangle]
pub unsafe extern "system" fn DwmDefWindowProc(
    hwnd: usize,
    msg: usize,
    wparam: usize,
    lparam: usize,
    result: usize,
) -> i32 {
    match real().def_window_proc {
        Some(f) => f(hwnd, msg, wparam, lparam, result),
        None => 0,
    }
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

const DLL_PROCESS_ATTACH: u32 = 1;

// 由系统加载器调用, 不是 Rust 侧直接调.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "system" fn DllMain(hinst: *mut c_void, reason: u32, _reserved: *mut c_void) -> i32 {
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

    #[test]
    fn real_dwm_exports_resolve() {
        let r = real();
        assert!(r.set_window_attribute.is_some());
        assert!(r.def_window_proc.is_some());
        assert!(r.flush.is_some());
    }

    #[test]
    fn set_window_attribute_forwards_to_system() {
        // 空窗口句柄会被系统拒绝, 但不是缺实现时的 E_FAIL.
        let hr = unsafe { DwmSetWindowAttribute(0, 0, 0, 0) };
        assert_ne!(hr, E_FAIL);
    }
}
