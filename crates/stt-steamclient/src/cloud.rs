//! 云存档: 内置本地文件夹后端与外部 cloud_redirect.dll 宿主双路径.
//!
//! 内置路径处理 Cloud.* 请求并走回环 HTTP 传文件; 外部路径加载 DLL,
//! 缺外部 DLL/导出/初始化失败时保持 inactive, 原生云路径不受影响.

pub mod native;

mod http;
mod sha1;
mod store;

use std::ffi::{c_char, c_void, CStr, CString};
use std::path::Path;
use std::sync::{Mutex, OnceLock, PoisonError};

use stt_core::AppId;
use stt_platform::DynamicLibrary;

use crate::net_consumers::SendRewrite;
use crate::proto::{
    build_proto_frame, build_service_response_header, find_bytes_field, find_varint_field,
    parse_service_header, unpack_proto_frame, BINARY_OPCODE, EMSG_SERVICE_METHOD_REQUEST,
    EMSG_SERVICE_METHOD_RESPONSE, MAX_BODY_SIZE,
};

const MAX_ACHIEVEMENT_BLOCKS: usize = 64;
const MAX_APPS: usize = 4096;
const MAX_NOTIFY_CHARS: usize = 200;

type CrNotifyFn = unsafe extern "C" fn(i32, *const c_char, *const c_char);
type CrInitCloudSaveFn = unsafe extern "C" fn(*const c_char, Option<CrNotifyFn>) -> u8;
type CrHandleCloudRpcFn = unsafe extern "C" fn(
    *const c_char,
    u32,
    u32,
    *const u8,
    u32,
    *mut u8,
    u32,
    *mut u32,
    *mut i32,
) -> u8;
type CrSetAppsFn = unsafe extern "C" fn(*const u32, u32);
type CrIsAppFn = unsafe extern "C" fn(u32) -> u8;
type CrShutdownFn = unsafe extern "C" fn();
type CrEnableStatsSyncFn = unsafe extern "C" fn(u8, u8);
type CrSetAccountIdFn = unsafe extern "C" fn(u32);
type CrNotifyAppRunningFn = unsafe extern "C" fn(u32, u8);
type CrNotifyStatsStoredFn = unsafe extern "C" fn(u32);
type CrGetAchievementsFn = unsafe extern "C" fn(u32, *mut AchievementBlock, u32) -> u32;
type CrInstallVtableHooksFn = unsafe extern "C" fn() -> u8;

/// 与 CloudRedirect `AchievementBlock` 对齐.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AchievementBlock {
    pub stat_id: u32,
    pub bits: u32,
    pub unlock_times: [u32; 32],
}

#[derive(Clone, Copy, Default)]
struct CloudExports {
    init: Option<CrInitCloudSaveFn>,
    handle_rpc: Option<CrHandleCloudRpcFn>,
    set_apps: Option<CrSetAppsFn>,
    is_app: Option<CrIsAppFn>,
    shutdown: Option<CrShutdownFn>,
    enable_stats_sync: Option<CrEnableStatsSyncFn>,
    set_account_id: Option<CrSetAccountIdFn>,
    notify_app_running: Option<CrNotifyAppRunningFn>,
    notify_stats_stored: Option<CrNotifyStatsStoredFn>,
    get_achievements: Option<CrGetAchievementsFn>,
    install_vtable_hooks: Option<CrInstallVtableHooksFn>,
}

struct CloudState {
    library: Option<DynamicLibrary>,
    exports: CloudExports,
    apps: Vec<AppId>,
    local_steam_id: u64,
}

static CLOUD: OnceLock<Mutex<CloudState>> = OnceLock::new();

fn cloud_state() -> &'static Mutex<CloudState> {
    CLOUD.get_or_init(|| {
        Mutex::new(CloudState {
            library: None,
            exports: CloudExports::default(),
            apps: Vec::new(),
            local_steam_id: 0,
        })
    })
}

pub(crate) fn emit_log(line: &str) {
    crate::ipc::hooks::emit_log(line);
}

fn symbol_fn<T: Copy>(lib: &DynamicLibrary, name: &str) -> Option<T> {
    let ptr = lib.symbol(name)?;
    // # Safety
    // 调用方按导出 ABI 指定 T, 指针来自 GetProcAddress.
    Some(unsafe { std::mem::transmute_copy::<*const c_void, T>(&ptr) })
}

fn cstr_lossy(ptr: *const c_char, fallback: &str) -> String {
    if ptr.is_null() {
        return fallback.to_owned();
    }
    // # Safety
    // DLL 传入的字符串以 NUL 结尾.
    let text = unsafe { CStr::from_ptr(ptr) }.to_string_lossy();
    text.chars().take(MAX_NOTIFY_CHARS).collect()
}

unsafe extern "C" fn cloud_notify(level: i32, title: *const c_char, message: *const c_char) {
    let title = cstr_lossy(title, "CloudRedirect");
    let message = cstr_lossy(message, "");
    let level = match level {
        2 => "error",
        1 => "warn",
        _ => "info",
    };
    emit_log(&format!(
        "cloud_redirect_notify level={level} title={title} message={message}"
    ));
}

fn push_apps(set_apps: CrSetAppsFn, apps: &[AppId]) {
    let ptr = if apps.is_empty() {
        std::ptr::null()
    } else {
        apps.as_ptr()
    };
    // # Safety
    // 导出签名由 cloud_redirect.dll ABI 约定, apps 在调用期间有效.
    unsafe { set_apps(ptr, apps.len() as u32) };
}

/// 按配置加载/卸载 cloud_redirect.dll; 重复调用幂等.
/// 按配置加载/卸载云存档后端; 重复调用幂等.
///
/// `mode = "native"` 时启用内置本地文件夹后端, 否则沿用外部 cloud_redirect.dll.
pub fn configure_cloud(enabled: bool, mode: &str, library: &str, root: &str, steam_root: &Path) {
    let native_mode = mode.trim().eq_ignore_ascii_case("native");
    configure_external(enabled && !native_mode, library, steam_root);
    native::configure(enabled && native_mode, root, steam_root);
}

fn configure_external(enabled: bool, library: &str, steam_root: &Path) {
    let mut state = cloud_state().lock().unwrap_or_else(PoisonError::into_inner);
    if !enabled {
        if let Some(lib) = state.library.take() {
            let exports = std::mem::take(&mut state.exports);
            if let Some(shutdown) = exports.shutdown {
                // # Safety
                // 导出签名由 cloud_redirect.dll ABI 约定.
                unsafe { shutdown() };
            }
            drop(lib);
            emit_log("cloud_redirect=disabled");
        }
        return;
    }
    if state.library.is_some() {
        return;
    }
    let configured = library.trim();
    let path = if configured.is_empty() {
        steam_root.join("cloud_redirect.dll")
    } else {
        let candidate = Path::new(configured);
        if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            steam_root.join(candidate)
        }
    };
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "cloud_redirect.dll".into());
    if !path.is_file() {
        emit_log(&format!("cloud_redirect=missing file={file_name}"));
        return;
    }
    let lib = match DynamicLibrary::load(&path) {
        Ok(lib) => lib,
        Err(_) => {
            emit_log(&format!("cloud_redirect=load_failed file={file_name}"));
            return;
        }
    };
    let exports = CloudExports {
        init: symbol_fn(&lib, "CR_InitCloudSave"),
        handle_rpc: symbol_fn(&lib, "CR_HandleCloudRpc"),
        set_apps: symbol_fn(&lib, "CR_SetApps"),
        is_app: symbol_fn(&lib, "CR_IsApp"),
        shutdown: symbol_fn(&lib, "CR_Shutdown"),
        enable_stats_sync: symbol_fn(&lib, "CR_EnableStatsSync"),
        set_account_id: symbol_fn(&lib, "CR_SetAccountId"),
        notify_app_running: symbol_fn(&lib, "CR_NotifyAppRunning"),
        notify_stats_stored: symbol_fn(&lib, "CR_NotifyStatsStored"),
        get_achievements: symbol_fn(&lib, "CR_GetAchievements"),
        install_vtable_hooks: symbol_fn(&lib, "CR_InstallVtableHooks"),
    };
    let (Some(init), Some(set_apps)) = (exports.init, exports.set_apps) else {
        emit_log(&format!("cloud_redirect=missing_exports file={file_name}"));
        return;
    };
    if exports.handle_rpc.is_none() || exports.is_app.is_none() || exports.shutdown.is_none() {
        emit_log(&format!("cloud_redirect=missing_exports file={file_name}"));
        return;
    }
    let Ok(root_c) = CString::new(steam_root.to_string_lossy().as_bytes()) else {
        emit_log("cloud_redirect=invalid_root");
        return;
    };
    // # Safety
    // 导出签名由 cloud_redirect.dll ABI 约定.
    let ok = unsafe { init(root_c.as_ptr(), Some(cloud_notify)) };
    if ok == 0 {
        emit_log(&format!("cloud_redirect=init_failed file={file_name}"));
        return;
    }
    state.library = Some(lib);
    state.exports = exports;
    emit_log(&format!("cloud_redirect=ready file={file_name}"));
    if let Some(enable) = exports.enable_stats_sync {
        // # Safety
        // 导出签名由 cloud_redirect.dll ABI 约定.
        unsafe { enable(1, 1) };
    }
    let apps = state.apps.clone();
    push_apps(set_apps, &apps);
    if let Some(install) = exports.install_vtable_hooks {
        // # Safety
        // 导出签名由 cloud_redirect.dll ABI 约定.
        let installed = unsafe { install() };
        emit_log(&format!(
            "cloud_redirect_vtable_hooks ok={}",
            installed != 0
        ));
    }
}

/// 同步重定向 app 集合; 返回生效条数.
pub fn sync_cloud_apps(app_ids: impl IntoIterator<Item = AppId>) -> usize {
    let mut apps: Vec<AppId> = app_ids.into_iter().filter(|&id| id != 0).collect();
    apps.sort_unstable();
    apps.dedup();
    apps.truncate(MAX_APPS);
    let set_apps = {
        let mut state = cloud_state().lock().unwrap_or_else(PoisonError::into_inner);
        state.apps = apps.clone();
        if state.library.is_some() {
            state.exports.set_apps
        } else {
            None
        }
    };
    if let Some(set_apps) = set_apps {
        push_apps(set_apps, &apps);
    }
    native::set_apps(&apps);
    apps.len()
}

pub fn is_cloud_active() -> bool {
    let external = cloud_state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .library
        .is_some();
    external || native::is_active()
}

fn external_loaded() -> bool {
    cloud_state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .library
        .is_some()
}

fn cloud_is_app(app_id: AppId) -> bool {
    let is_app = {
        let state = cloud_state().lock().unwrap_or_else(PoisonError::into_inner);
        if state.library.is_none() {
            return native::is_app(app_id);
        }
        state.exports.is_app
    };
    let Some(is_app) = is_app else {
        return false;
    };
    // # Safety
    // 导出签名由 cloud_redirect.dll ABI 约定.
    unsafe { is_app(app_id) != 0 }
}

fn cloud_handle_rpc(
    method: &str,
    app_id: AppId,
    account_id: u32,
    req: &[u8],
    resp: &mut [u8],
    resp_len: &mut u32,
    eresult: &mut i32,
) -> bool {
    let handle = {
        let state = cloud_state().lock().unwrap_or_else(PoisonError::into_inner);
        if state.library.is_none() {
            return false;
        }
        state.exports.handle_rpc
    };
    let Some(handle) = handle else {
        return false;
    };
    let Ok(method_c) = CString::new(method) else {
        return false;
    };
    // # Safety
    // 导出签名由 cloud_redirect.dll ABI 约定, 缓冲区在调用期间有效.
    unsafe {
        handle(
            method_c.as_ptr(),
            app_id,
            account_id,
            req.as_ptr(),
            req.len() as u32,
            resp.as_mut_ptr(),
            resp.len() as u32,
            resp_len,
            eresult,
        ) != 0
    }
}

/// 读取 CloudRedirect 同步的成就块; 未启用或失败返回空表.
pub fn cloud_get_achievements(app_id: AppId) -> Vec<AchievementBlock> {
    let get = {
        let state = cloud_state().lock().unwrap_or_else(PoisonError::into_inner);
        if state.library.is_none() {
            return Vec::new();
        }
        state.exports.get_achievements
    };
    let Some(get) = get else {
        return Vec::new();
    };
    let mut blocks = [AchievementBlock::default(); MAX_ACHIEVEMENT_BLOCKS];
    // # Safety
    // 导出签名由 cloud_redirect.dll ABI 约定, blocks 在调用期间有效.
    let count = unsafe { get(app_id, blocks.as_mut_ptr(), MAX_ACHIEVEMENT_BLOCKS as u32) } as usize;
    blocks[..count.min(MAX_ACHIEVEMENT_BLOCKS)].to_vec()
}

pub fn set_cloud_account_id(account_id: u32) {
    native::set_account_id(account_id);
    let set = {
        let state = cloud_state().lock().unwrap_or_else(PoisonError::into_inner);
        if state.library.is_none() {
            return;
        }
        state.exports.set_account_id
    };
    if let Some(set) = set {
        // # Safety
        // 导出签名由 cloud_redirect.dll ABI 约定.
        unsafe { set(account_id) };
    }
}

pub fn notify_cloud_app_running(app_id: AppId, running: bool) {
    let notify = {
        let state = cloud_state().lock().unwrap_or_else(PoisonError::into_inner);
        if state.library.is_none() {
            return;
        }
        state.exports.notify_app_running
    };
    if let Some(notify) = notify {
        // # Safety
        // 导出签名由 cloud_redirect.dll ABI 约定.
        unsafe { notify(app_id, u8::from(running)) };
    }
}

pub fn notify_cloud_stats_stored(app_id: AppId) {
    let notify = {
        let state = cloud_state().lock().unwrap_or_else(PoisonError::into_inner);
        if state.library.is_none() {
            return;
        }
        state.exports.notify_stats_stored
    };
    if let Some(notify) = notify {
        // # Safety
        // 导出签名由 cloud_redirect.dll ABI 约定.
        unsafe { notify(app_id) };
    }
}

fn extract_cloud_app_id(job_name: &str, body: &[u8]) -> AppId {
    let field = if job_name == "Cloud.ClientCommitFileUpload#1" {
        2
    } else {
        1
    };
    find_varint_field(body, field)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(0)
}

/// 处理出站 151 Cloud.* 服务调用; 命中重定向 app 时本地应答并抑制原发送.
pub(crate) fn handle_send_frame(opcode: u32, packet: &[u8]) -> SendRewrite {
    if opcode != BINARY_OPCODE {
        return SendRewrite::Passthrough;
    }
    let Some(frame) = unpack_proto_frame(packet) else {
        return SendRewrite::Passthrough;
    };
    if frame.emsg != EMSG_SERVICE_METHOD_REQUEST {
        return SendRewrite::Passthrough;
    }
    let Some(job) = find_bytes_field(frame.header, 12) else {
        return SendRewrite::Passthrough;
    };
    let Ok(job_name) = std::str::from_utf8(job) else {
        return SendRewrite::Passthrough;
    };
    if !job_name.starts_with("Cloud.") {
        return SendRewrite::Passthrough;
    }
    if job_name == "Cloud.SignalAppExitSyncDone#1" || job_name == "Cloud.ClientConflictResolution#1"
    {
        return SendRewrite::Passthrough;
    }
    if !is_cloud_active() {
        return SendRewrite::Passthrough;
    }
    let Some(hdr) = parse_service_header(frame.header) else {
        return SendRewrite::Passthrough;
    };
    if let Some(steam_id) = hdr.steam_id {
        if steam_id != 0 {
            let account_id = (steam_id & 0xFFFF_FFFF) as u32;
            {
                let mut state = cloud_state().lock().unwrap_or_else(PoisonError::into_inner);
                state.local_steam_id = steam_id;
            }
            set_cloud_account_id(account_id);
        }
    }
    let app_id = extract_cloud_app_id(job_name, frame.body);
    if app_id == 0 || !cloud_is_app(app_id) {
        return SendRewrite::Passthrough;
    }
    let account_id = {
        let state = cloud_state().lock().unwrap_or_else(PoisonError::into_inner);
        (state.local_steam_id & 0xFFFF_FFFF) as u32
    };
    let (resp_body, eresult) = if external_loaded() {
        let mut resp_buf = vec![0u8; MAX_BODY_SIZE];
        let mut resp_len = 0u32;
        let mut eresult = 2i32;
        if !cloud_handle_rpc(
            job_name,
            app_id,
            account_id,
            frame.body,
            &mut resp_buf,
            &mut resp_len,
            &mut eresult,
        ) {
            return SendRewrite::Passthrough;
        }
        let resp_len = resp_len as usize;
        if resp_len > resp_buf.len() {
            return SendRewrite::Passthrough;
        }
        resp_buf.truncate(resp_len);
        (resp_buf, eresult)
    } else {
        match native::handle_rpc(job_name, app_id, account_id, frame.body) {
            Some(result) => result,
            None => return SendRewrite::Passthrough,
        }
    };
    let resp_hdr = build_service_response_header(hdr.job_id_source, eresult, job_name);
    let Some(response) = build_proto_frame(EMSG_SERVICE_METHOD_RESPONSE, &resp_hdr, &resp_body)
    else {
        emit_log(&format!(
            "cloud_rpc_too_large method={job_name} app={app_id} bytes={}",
            resp_body.len()
        ));
        return SendRewrite::Passthrough;
    };
    if !crate::net_queue::enqueue(response, Some("cloud_rpc_delivered")) {
        return SendRewrite::Passthrough;
    }
    emit_log(&format!(
        "cloud_rpc_handled method={job_name} app={app_id} eresult={eresult}"
    ));
    SendRewrite::Suppress
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{write_bytes_field, write_fixed64_field, write_varint_field};

    fn cloud_request(job_name: &str, app_id: u32, job_source: u64) -> Vec<u8> {
        let mut header = Vec::new();
        write_fixed64_field(1, 76561198028121353, &mut header);
        write_fixed64_field(10, job_source, &mut header);
        write_bytes_field(12, job_name.as_bytes(), &mut header);
        let mut body = Vec::new();
        write_varint_field(1, u64::from(app_id), &mut body);
        build_proto_frame(EMSG_SERVICE_METHOD_REQUEST, &header, &body).unwrap()
    }

    #[test]
    fn extracts_app_id_with_commit_upload_exception() {
        let mut body = Vec::new();
        write_varint_field(1, 11, &mut body);
        write_varint_field(2, 22, &mut body);
        assert_eq!(extract_cloud_app_id("Cloud.GetQuota#1", &body), 11);
        assert_eq!(
            extract_cloud_app_id("Cloud.ClientCommitFileUpload#1", &body),
            22
        );
    }

    #[test]
    fn inactive_cloud_passes_through() {
        crate::net_queue::clear();
        let packet = cloud_request("Cloud.GetQuota#1", 42, 7);
        assert!(matches!(
            handle_send_frame(BINARY_OPCODE, &packet),
            SendRewrite::Passthrough
        ));
        assert!(crate::net_queue::drain().is_empty());
    }

    #[test]
    fn non_cloud_job_passes_through() {
        let packet = cloud_request("Player.GetUserStats#1", 42, 7);
        assert!(matches!(
            handle_send_frame(BINARY_OPCODE, &packet),
            SendRewrite::Passthrough
        ));
    }

    #[test]
    fn passthrough_jobs_are_never_intercepted() {
        for job in [
            "Cloud.SignalAppExitSyncDone#1",
            "Cloud.ClientConflictResolution#1",
        ] {
            let packet = cloud_request(job, 42, 7);
            assert!(matches!(
                handle_send_frame(BINARY_OPCODE, &packet),
                SendRewrite::Passthrough
            ));
        }
    }

    #[test]
    fn configure_disabled_is_noop() {
        configure_cloud(
            false,
            "external",
            "cloud_redirect.dll",
            "",
            Path::new("C:/steam"),
        );
        assert!(!is_cloud_active());
        assert!(cloud_get_achievements(42).is_empty());
        assert_eq!(sync_cloud_apps([42, 42, 0, 7]), 2);
    }

    #[test]
    fn native_mode_answers_changelist_through_dispatcher() {
        let root = tempfile::tempdir().unwrap();
        crate::net_queue::clear();
        configure_cloud(true, "native", "", "", root.path());
        assert!(is_cloud_active());
        assert_eq!(sync_cloud_apps([321]), 1);

        let mut header = Vec::new();
        write_fixed64_field(1, 76561198028121353, &mut header);
        write_fixed64_field(10, 55, &mut header);
        write_bytes_field(12, b"Cloud.GetAppFileChangelist#1", &mut header);
        let mut body = Vec::new();
        write_varint_field(1, 321, &mut body);
        let packet = build_proto_frame(EMSG_SERVICE_METHOD_REQUEST, &header, &body).unwrap();
        assert!(matches!(
            handle_send_frame(BINARY_OPCODE, &packet),
            SendRewrite::Suppress
        ));

        let drained = crate::net_queue::drain();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].log_tag, Some("cloud_rpc_delivered"));
        let frame = unpack_proto_frame(&drained[0].packet).unwrap();
        assert_eq!(frame.emsg, EMSG_SERVICE_METHOD_RESPONSE);
        let hdr = parse_service_header(frame.header).unwrap();
        assert_eq!(hdr.job_id_target, Some(55));
        assert_eq!(hdr.eresult, Some(1));
        assert_eq!(find_varint_field(frame.body, 1), Some(0));
        assert_eq!(find_varint_field(frame.body, 3), Some(0));

        // 未配置的 app 走透传.
        let mut body = Vec::new();
        write_varint_field(1, 999, &mut body);
        let other = build_proto_frame(EMSG_SERVICE_METHOD_REQUEST, &header, &body).unwrap();
        assert!(matches!(
            handle_send_frame(BINARY_OPCODE, &other),
            SendRewrite::Passthrough
        ));

        configure_cloud(false, "native", "", "", root.path());
        assert!(!is_cloud_active());
        crate::net_queue::clear();
    }
}
