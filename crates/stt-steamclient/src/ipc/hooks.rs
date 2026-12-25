//! IPCProcessMessage detour: 拦截游戏 IPC, forge 所有权票 + spoof SteamID.
//!
//! 三级模式 (配置 `[ticket] ipc_forge_mode`):
//!   off    — 不装 hook (配置默认 forge, 手动可切 off).
//!   record — 装 hook, 命中 funcHash 表只记日志不改写, 用于取证响应布局.
//!   forge  — 装 hook, 命中表后 forge 票写响应 + spoof SteamID + 抄加密票.
//!
//! 握手消息先喂给 pipe 层识别进程/AppID, 再按授权窗口决定票据与身份来源.
//!
//! 调原函数用 call_while_unhooked (卸补丁直接调原入口), 对齐现有 package hook;
//! 不用 trampoline, 避免多压栈写坏调用方栈.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use stt_hook::InlineHook;
use stt_metadata::PatternStore;
use stt_platform::module_info;

use crate::ipc::ipc_buffer::{ReadView, WriteView};
use crate::ipc::ipc_message::{self, COMMAND_INTERFACE_CALL, RESULT_OK};
use crate::ipc::ipc_table::{self, methods_for_sha};
use crate::ipc::ticket_forge;

/// IPCProcessMessage(void* pServer, HSteamPipe, CUtlBuffer* pRead, CUtlBuffer* pWrite) -> bool
type IpcProcessMessageFn = unsafe extern "C" fn(*mut c_void, u32, *mut u8, *mut u8) -> u8;
/// CUtlBufferEnsureCapacity(CUtlBuffer* this, uint32 newCapacity)
type EnsureCapacityFn = unsafe extern "C" fn(*mut u8, u32) -> *mut c_void;

static FN_IPC_PROCESS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static FN_ENSURE_CAPACITY: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ATTACHED: AtomicBool = AtomicBool::new(false);
static HOOK_HITS: AtomicU64 = AtomicU64::new(0);
static TICKET_REWRITES: AtomicU64 = AtomicU64::new(0);

/// 运行模式.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcForgeMode {
    Off,
    Record,
    Forge,
}

impl IpcForgeMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "record" => Self::Record,
            "forge" => Self::Forge,
            _ => Self::Off,
        }
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Record => "record",
            Self::Forge => "forge",
        }
    }
}

/// 全局模式 (host 启动时设置).
static MODE: OnceLock<IpcForgeMode> = OnceLock::new();

/// 设置运行模式; 重复设置忽略 (OnceLock).
pub fn set_ipc_forge_mode(mode: IpcForgeMode) {
    let _ = MODE.set(mode);
}

fn mode() -> IpcForgeMode {
    MODE.get().copied().unwrap_or(IpcForgeMode::Off)
}

/// record/forge 日志行接收器: host 注册闭包把文本写进 host.log.
type LogSink = Box<dyn Fn(&str) + Send + Sync>;
static LOG_SINK: OnceLock<LogSink> = OnceLock::new();

/// 注册日志接收器; 重复注册忽略.
pub fn set_log_sink(sink: LogSink) {
    let _ = LOG_SINK.set(sink);
}

/// donor 票池: (app_id, 票字节). host 启动时喂一次.
type DonorPool = Vec<(stt_core::AppId, Vec<u8>)>;
static DONORS: OnceLock<DonorPool> = OnceLock::new();
/// 当前账号 ID (票池账号过滤用).
static ACCOUNT: OnceLock<u32> = OnceLock::new();

/// 喂 donor 票池 + 当前账号; 重复喂忽略 (OnceLock).
pub fn set_donor_pool(pool: DonorPool, account: Option<u32>) {
    let _ = DONORS.set(pool);
    if let Some(acc) = account {
        let _ = ACCOUNT.set(acc);
    }
}

fn donor_pool() -> &'static [(stt_core::AppId, Vec<u8>)] {
    DONORS.get().map_or(&[], |p| p.as_slice())
}

/// 内存 donor 候选: 7 (本地 appticket 源) 与 228980 (Steamworks 公共运行库).
const MEMORY_DONOR_APPS: [stt_core::AppId; 2] = [7, 228_980];

#[cfg(feature = "download-key")]
fn memory_local_ticket(app_id: stt_core::AppId) -> Option<Vec<u8>> {
    crate::key::read_local_app_ticket(app_id)
}

#[cfg(not(feature = "download-key"))]
fn memory_local_ticket(_app_id: stt_core::AppId) -> Option<Vec<u8>> {
    None
}

/// 先用内存 donor (7 -> 228980), 再回退静态票池.
fn forge_with_donors(
    target_app: stt_core::AppId,
) -> Option<(ticket_forge::ForgedTicket, &'static str)> {
    let account = current_account();
    if let Some(forged) = forge_with_memory_donors(target_app, account, memory_local_ticket) {
        return Some((forged, "memory"));
    }
    ticket_forge::forge_from_pool(target_app, donor_pool(), account).map(|f| (f, "pool"))
}

/// ConfigStore 的 `apptickets\<appid>` 缺票路径: 回传可写入缓存的整票字节.
#[cfg(feature = "download-key")]
pub(crate) fn forge_config_store_ticket(target_app: stt_core::AppId) -> Option<Vec<u8>> {
    let (forged, _) = forge_with_donors(target_app)?;
    Some(ticket_forge::patch_config_store_app_id(
        target_app,
        forged.bytes,
    ))
}

fn forge_with_memory_donors(
    target_app: stt_core::AppId,
    account: Option<u32>,
    mut fetch: impl FnMut(stt_core::AppId) -> Option<Vec<u8>>,
) -> Option<ticket_forge::ForgedTicket> {
    for app_id in MEMORY_DONOR_APPS {
        if app_id == target_app {
            continue;
        }
        let Some(bytes) = fetch(app_id) else { continue };
        let donors = [(app_id, bytes)];
        if let Some(forged) = ticket_forge::forge_from_pool(target_app, &donors, account) {
            return Some(forged);
        }
    }
    None
}

fn usable_donor_bytes() -> Option<Vec<u8>> {
    let account = current_account();
    let matches = |bytes: &[u8]| {
        ticket_forge::is_usable_donor(bytes)
            && account.is_none_or(|acc| ticket_forge::account_id(bytes) == Some(acc))
    };
    for app_id in MEMORY_DONOR_APPS {
        if let Some(bytes) = memory_local_ticket(app_id) {
            if matches(&bytes) {
                return Some(bytes);
            }
        }
    }
    donor_pool()
        .iter()
        .find(|(_, bytes)| matches(bytes))
        .map(|(_, bytes)| bytes.clone())
}

fn current_account() -> Option<u32> {
    ACCOUNT.get().copied()
}

pub(crate) fn emit_log(line: &str) {
    if let Some(sink) = LOG_SINK.get() {
        sink(line);
    }
}

struct IpcHooks {
    process: InlineHook,
}
unsafe impl Send for IpcHooks {}

static HOOKS: Mutex<Option<IpcHooks>> = Mutex::new(None);

/// 安装 IPCProcessMessage detour. 符号不齐 / 模式 off / 已装 → 降级.
///
/// `sha256` 是 steamclient64.dll 的 SHA, 用于查方法表; 不在表内不激活 forge.
pub fn try_install_ipc_hooks(patterns: &PatternStore, sha256: &str) -> IpcInstallReport {
    let mode = mode();
    if mode == IpcForgeMode::Off {
        return IpcInstallReport {
            status: IpcInstallStatus::Disabled,
            detail: Some("ipc_forge_mode=off".into()),
        };
    }
    // 方法表门禁: SHA 不在表内, forge 不激活 (record 仍可, 用于诊断).
    let methods = methods_for_sha(sha256);
    if methods.is_none() && mode == IpcForgeMode::Forge {
        return IpcInstallReport {
            status: IpcInstallStatus::SymbolsMissing,
            detail: Some(format!("sha not in method table: {sha256}")),
        };
    }
    // 激活方法表供 detour 用 (record 模式也设, 便于诊断; forge 才真正改写).
    if let Some(m) = methods {
        ipc_table::set_active_methods(m);
    }

    let Some(info) = module_info("steamclient64.dll") else {
        return IpcInstallReport {
            status: IpcInstallStatus::ModuleNotLoaded,
            detail: Some("steamclient64.dll not loaded yet".into()),
        };
    };

    // 符号必须过入口签名, 新版本 pattern 没覆盖时宁可降级.
    let addr = match crate::verified::resolve_verified_in_info(
        patterns,
        "steamclient",
        "IPCProcessMessage",
        info,
    ) {
        Ok(addr) => addr,
        Err(e) => {
            return IpcInstallReport {
                status: IpcInstallStatus::SymbolsMissing,
                detail: Some(format!("IPCProcessMessage resolve failed: {e}")),
            };
        }
    };
    FN_IPC_PROCESS.store(addr, Ordering::SeqCst);
    // 可选: ETicket 回放需要扩容 CUtlBuffer; 缺 pattern 时退化为只写现有容量.
    if let Ok(capacity_addr) =
        crate::verified::resolve_verified_symbol(patterns, "CUtlBufferEnsureCapacity")
    {
        FN_ENSURE_CAPACITY.store(capacity_addr, Ordering::SeqCst);
    }

    let mut slot = HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_some() {
        return IpcInstallReport {
            status: IpcInstallStatus::Attached,
            detail: Some("already attached".into()),
        };
    }

    // # Safety: 地址来自已验证 RVA, 只改入口 12 字节.
    let mut hook = match unsafe { InlineHook::new(addr, hk_ipc_process_message as *const c_void) } {
        Ok(h) => h,
        Err(e) => {
            return IpcInstallReport {
                status: IpcInstallStatus::Failed,
                detail: Some(format!("hook new: {e}")),
            }
        }
    };
    if let Err(e) = unsafe { hook.attach() } {
        return IpcInstallReport {
            status: IpcInstallStatus::Failed,
            detail: Some(format!("attach failed: {e}")),
        };
    }

    *slot = Some(IpcHooks { process: hook });
    ATTACHED.store(true, Ordering::SeqCst);
    IpcInstallReport {
        status: IpcInstallStatus::Attached,
        detail: Some(format!("mode={} ", mode.as_str())),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcInstallStatus {
    Disabled,
    ModuleNotLoaded,
    SymbolsMissing,
    Failed,
    Attached,
}

#[derive(Debug, Clone)]
pub struct IpcInstallReport {
    pub status: IpcInstallStatus,
    pub detail: Option<String>,
}

impl IpcInstallReport {
    pub fn summary_line(&self) -> String {
        format!(
            "ipc=status={:?} detail={}",
            self.status,
            self.detail.as_deref().unwrap_or("none")
        )
    }
}

pub fn is_ipc_hook_attached() -> bool {
    ATTACHED.load(Ordering::SeqCst)
}

pub fn ipc_hook_stats() -> (u64, u64) {
    (
        HOOK_HITS.load(Ordering::Relaxed),
        TICKET_REWRITES.load(Ordering::Relaxed),
    )
}

/// # Safety
/// 卸补丁后调原入口, 栈布局不变.
unsafe fn call_original(p_server: *mut c_void, pipe: u32, p_read: *mut u8, p_write: *mut u8) -> u8 {
    let target = FN_IPC_PROCESS.load(Ordering::SeqCst);
    if target.is_null() {
        return 0;
    }
    let mut slot = HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(hooks) = slot.as_mut() {
        let _ = hooks.process.detach();
        let out = unsafe {
            let f: IpcProcessMessageFn = std::mem::transmute(target);
            f(p_server, pipe, p_read, p_write)
        };
        let _ = hooks.process.attach();
        out
    } else {
        unsafe {
            let f: IpcProcessMessageFn = std::mem::transmute(target);
            f(p_server, pipe, p_read, p_write)
        }
    }
}

/// detour 主体.
///
/// # Safety
/// p_read/p_write 须指向有效 CUtlBuffer; 调用约定对齐原函数.
unsafe extern "C" fn hk_ipc_process_message(
    p_server: *mut c_void,
    pipe: u32,
    p_read: *mut u8,
    p_write: *mut u8,
) -> u8 {
    HOOK_HITS.fetch_add(1, Ordering::Relaxed);
    let mode = mode();

    // 握手消息先喂 pipe 层, 识别进程/AppID 并驱动 Denuvo 授权状态机.
    unsafe { crate::pipe::handle_ipc_message(pipe, p_read) };
    // onlinefix 需要在原函数处理前观察 SteamNetworkingSockets 接口调用,
    // 这样紧随其后的 GetAppID 才会保留 480.
    unsafe { detect_onlinefix_networking_sockets(p_read) };

    // 先调原函数让 steamclient 正常处理 (含写响应).
    // record/forge 都在原函数返回后检查响应, 不改请求.
    let result = unsafe { call_original(p_server, pipe, p_read, p_write) };

    if mode == IpcForgeMode::Off {
        return result;
    }

    // record: 只记长度/头部/尾部偏移候选, 票字节一律不落盘.
    if mode == IpcForgeMode::Record {
        const RECORD_MAX: usize = 4096;
        let read_bytes = unsafe { crate::ipc::ipc_buffer::read_buffer_written(p_read, RECORD_MAX) };
        let write_bytes =
            unsafe { crate::ipc::ipc_buffer::read_buffer_written(p_write, RECORD_MAX) };
        if !read_bytes.is_empty() {
            emit_log(&ipc_message::summarize_record_request(&read_bytes));
        }
        if !write_bytes.is_empty() {
            emit_log(&ipc_message::summarize_record_response(&write_bytes));
        }
        return result;
    }

    // forge 模式: 命中表后改写响应.
    if mode == IpcForgeMode::Forge {
        unsafe { forge_response(p_read, p_write, pipe) };
    }
    result
}

/// forge 模式主体: 重读 p_read 解析请求, 命中表后改写 p_write 响应.
///
/// 原函数已处理消息, p_read 游标在末尾, p_write 已含原生响应. 这里从头部
/// 重读请求 (不消费), 命中 GetAppOwnershipTicketExtendedData / GetSteamID 才改.
/// 注意 `IPCProcessMessage` 返回值是 bool, IPC 结果码在 p_write 首字节.
///
/// # Safety
/// p_read/p_write 须指向有效 CUtlBuffer; 只改已分配字节, 不增长.
unsafe fn forge_response(p_read: *mut u8, p_write: *mut u8, pipe: u32) {
    let methods = match ipc_table::active_methods() {
        Some(m) => m,
        None => return,
    };
    let write_end = match unsafe { buffer_capacity(p_write) } {
        Some(n) => n,
        None => return,
    };
    let mut resp_head = match unsafe { ReadView::from_buffer_head(p_write, write_end) } {
        Some(v) => v,
        None => return,
    };
    if resp_head.read_u8() != Some(RESULT_OK) {
        return; // 原生 IPC 结果失败, 不救.
    }

    // p_read 数据区总长 = 请求字节数; 从头部重读.
    let read_end = match unsafe { buffer_capacity(p_read) } {
        Some(n) => n,
        None => return,
    };
    let mut read = match unsafe { ReadView::from_buffer_head(p_read, read_end) } {
        Some(v) => v,
        None => return,
    };
    let header = match ipc_message::parse_request_header(&mut read) {
        Some(h) if h.command == COMMAND_INTERFACE_CALL => h,
        _ => return,
    };
    let method = match ipc_table::find_method(methods, header.interface, header.func_hash) {
        Some(m) => m,
        None => return,
    };

    if method.func_hash == ipc_table::M_GET_APP_OWNERSHIP_TICKET.func_hash {
        forge_ticket_response(&mut read, p_write, pipe);
    } else if method.func_hash == ipc_table::M_GET_STEAM_ID.func_hash {
        forge_steamid_response(p_write, pipe);
    } else if method.func_hash == ipc_table::M_REQUEST_ENCRYPTED_APP_TICKET.func_hash {
        record_pending_request_encrypted_ticket(p_write, pipe);
    } else if method.func_hash == ipc_table::M_GET_ENCRYPTED_APP_TICKET.func_hash {
        handle_encrypted_ticket_response(p_write, pipe);
    } else if method.func_hash == ipc_table::M_GET_API_CALL_RESULT.func_hash {
        handle_get_api_call_result(&mut read, p_write);
    } else if method.func_hash == ipc_table::M_GET_APP_ID.func_hash {
        unsafe { handle_get_app_id_response(p_write) };
    }
}

/// 观察请求里的接口调用: IClientNetworkingSocketsSerialized 表示 P2P 已启动.
///
/// # Safety
/// p_read 须指向有效 CUtlBuffer.
unsafe fn detect_onlinefix_networking_sockets(p_read: *const u8) {
    if !crate::onlinefix::is_active() || crate::onlinefix::should_report_onlinefix_app_id() {
        return;
    }
    let Some(len) = (unsafe { crate::ipc::ipc_buffer::written_len(p_read) }) else {
        return;
    };
    let Some(mut view) =
        (unsafe { crate::ipc::ipc_buffer::ReadView::from_buffer_head(p_read, len) })
    else {
        return;
    };
    let Some(header) = ipc_message::parse_request_header(&mut view) else {
        return;
    };
    if header.command == COMMAND_INTERFACE_CALL
        && header.interface == ipc_table::INTERFACE_CLIENT_NETWORKING_SOCKETS_SERIALIZED
        && crate::onlinefix::notify_networking_sockets_used()
    {
        emit_log(&format!(
            "onlinefix_networking_sockets active app={} realappid={}",
            crate::onlinefix::real_app_id().unwrap_or(0),
            crate::onlinefix::suppress_app_id_flip()
        ));
    }
}

/// GetAppID: 启动期把原生 480 改回真实 AppID; 联机阶段保留 480.
///
/// # Safety
/// p_write 须指向有效 CUtlBuffer.
unsafe fn handle_get_app_id_response(p_write: *mut u8) {
    if !crate::onlinefix::is_active() || crate::onlinefix::should_report_onlinefix_app_id() {
        return;
    }
    let Some(real_app_id) = crate::onlinefix::real_app_id() else {
        return;
    };
    let mut response = unsafe { crate::ipc::ipc_buffer::read_buffer_written(p_write, 5) };
    if response.len() < 5 {
        return;
    }
    let Some(current) = ipc_message::parse_get_app_id_response(&response) else {
        return;
    };
    if current == real_app_id || !ipc_message::apply_get_app_id_response(&mut response, real_app_id)
    {
        return;
    }
    let Some(capacity) = (unsafe { buffer_capacity(p_write) }) else {
        return;
    };
    let Some(view) = (unsafe { WriteView::from_buffer(p_write, capacity) }) else {
        return;
    };
    if view.patch_bytes(1, &response[1..5]) {
        emit_log(&format!("onlinefix_get_appid {current} -> {real_app_id}"));
    }
}

/// 改写所有权票响应: 从票池 forge 一张票写进 p_write.
///
/// # Safety
/// 见 forge_response.
unsafe fn forge_ticket_response(read: &mut ReadView<'_>, p_write: *mut u8, pipe: u32) {
    let req = match ipc_message::parse_ownership_ticket_request(read) {
        Some(r) => r,
        None => return,
    };
    // onlinefix: 游戏按 480 启动, 请求 480 的票时映射回真实 AppID.
    let onlinefix_app_id = crate::onlinefix::onlinefix_ticket_app_id(req.app_id);
    let app_id = onlinefix_app_id.unwrap_or(req.app_id);
    if let Some(real_app_id) = onlinefix_app_id {
        emit_log(&format!("ipc_onlinefix_remap app=480 -> {real_app_id}"));
    } else {
        emit_log(&format!("ipc_forge_try app={app_id}"));
        // 原生许可透传: Steam 自己会签真票, 不覆盖.
        if crate::hooks::is_native_owned(app_id) {
            emit_log(&format!("ipc_forge_skip app={app_id} reason=native_owned"));
            return;
        }
        // 只服务配置内 app, 避免碰无关游戏的票.
        if !crate::hooks::is_configured(app_id) {
            emit_log(&format!("ipc_forge_skip app={app_id} reason=unconfigured"));
            return;
        }
    }
    // OST 语义: cbMaxTicket < 0 不处理; 0 没有写入空间.
    let Ok(cb_max) = usize::try_from(req.cb_max_ticket) else {
        emit_log(&format!("ipc_forge_skip app={app_id} reason=cbmax_neg"));
        return;
    };
    if cb_max == 0 {
        emit_log(&format!("ipc_forge_skip app={app_id} reason=cbmax_zero"));
        return;
    }
    // 已绑定管道的进程按 Denuvo 授权窗口分流: 窗口内只给凭据库原生票,
    // 窗口外真游戏才 forge, 外部工具保持原生票.
    if crate::pipe::is_pipe_known(pipe) {
        if crate::pipe::is_authorized_pipe(pipe) {
            unsafe { write_credential_ticket_response(p_write, app_id, cb_max) };
            return;
        }
        if !crate::pipe::is_game_pipe(pipe) {
            emit_log(&format!("ipc_forge_skip app={app_id} reason=external_pipe"));
            return;
        }
    }
    // 内存 donor 优先, 再回退静态票池; 账号过滤.
    let (forged, donor_source) = match forge_with_donors(app_id) {
        Some(pair) => pair,
        None => {
            let account = current_account();
            let pool = donor_pool();
            let usable = pool
                .iter()
                .filter(|(_, b)| ticket_forge::is_usable_donor(b))
                .count();
            let same = pool
                .iter()
                .filter(|(_, b)| account.is_none_or(|acc| ticket_forge::account_id(b) == Some(acc)))
                .count();
            emit_log(&format!(
                "ipc_forge_skip app={app_id} reason=no_donor pool={} usable={} same={} has_account={}",
                pool.len(),
                usable,
                same,
                account.is_some()
            ));
            return;
        }
    };
    // 票全长 (含 4B AppID) 须放得进 pTicket 定长区.
    if forged.bytes.len() > cb_max {
        emit_log(&format!("ipc_forge_skip app={app_id} reason=too_large"));
        return;
    }

    let write_end = match unsafe { buffer_capacity(p_write) } {
        Some(n) => n,
        None => {
            emit_log(&format!(
                "ipc_forge_skip app={app_id} reason=no_write_capacity"
            ));
            return;
        }
    };
    let mut write = match unsafe { WriteView::from_buffer(p_write, write_end) } {
        Some(v) => v,
        None => {
            emit_log(&format!("ipc_forge_skip app={app_id} reason=no_write_view"));
            return;
        }
    };
    // 响应体从 result 字节 (偏移 0) 之后起; result 已是 0x0B, body_offset=1.
    let body_offset = 1;
    let rewrite = ipc_message::write_ownership_ticket_response(
        &mut write,
        body_offset,
        cb_max,
        forged.total_size,
        &forged.bytes,
        forged.app_id_offset,
        forged.steam_id_offset,
        forged.signature_offset,
        forged.signature_size,
    );
    match rewrite {
        ipc_message::ResponseRewrite::RewrittenTicket { ticket_len, .. } => {
            TICKET_REWRITES.fetch_add(1, Ordering::Relaxed);
            emit_log(&format!(
                "ipc_forge app={app_id} ticket_len={ticket_len} donor={donor_source}"
            ));
        }
        ipc_message::ResponseRewrite::Passthrough => {
            emit_log(&format!(
                "ipc_forge_skip app={app_id} reason=write_passthrough"
            ));
        }
    }
}

/// 授权窗口内用凭据库里的原生 AppTicket 回写响应 (不再伪造).
///
/// 票布局按 fork 语义: totalSize = 票长, appIdOffset = 16, steamIdOffset = 8,
/// signatureOffset 取票头 u32, signatureSize = 128.
///
/// # Safety
/// p_write 须指向有效 CUtlBuffer; 只改已分配字节, 不增长.
unsafe fn write_credential_ticket_response(p_write: *mut u8, app_id: u32, cb_max: usize) {
    let Ok(ticket) = stt_platform::read_app_ticket(app_id) else {
        emit_log(&format!(
            "ipc_cred_ticket_skip app={} reason=no_credential_ticket",
            app_id
        ));
        return;
    };
    if ticket.len() < 4 || ticket.len() > cb_max {
        emit_log(&format!(
            "ipc_cred_ticket_skip app={} reason=size len={} cbmax={}",
            app_id,
            ticket.len(),
            cb_max
        ));
        return;
    }
    let Some(signature_offset) = ticket
        .get(..4)
        .and_then(|slice| slice.try_into().ok())
        .map(u32::from_le_bytes)
    else {
        return;
    };
    let Ok(total_size) = u32::try_from(ticket.len()) else {
        return;
    };
    let Some(write_end) = (unsafe { buffer_capacity(p_write) }) else {
        return;
    };
    let Some(mut write) = (unsafe { WriteView::from_buffer(p_write, write_end) }) else {
        return;
    };
    let rewrite = ipc_message::write_ownership_ticket_response(
        &mut write,
        1,
        cb_max,
        total_size,
        &ticket,
        16,
        8,
        signature_offset,
        128,
    );
    match rewrite {
        ipc_message::ResponseRewrite::RewrittenTicket { ticket_len, .. } => {
            TICKET_REWRITES.fetch_add(1, Ordering::Relaxed);
            emit_log(&format!(
                "ipc_forge app={app_id} ticket_len={ticket_len} source=credential_store"
            ));
        }
        ipc_message::ResponseRewrite::Passthrough => {
            emit_log(&format!(
                "ipc_cred_ticket_skip app={app_id} reason=write_passthrough"
            ));
        }
    }
}

/// IPC 当前 AppID: onlinefix 启动时优先真实 AppID, 否则取管道映射.
fn resolve_ipc_app_id(pipe: u32) -> Option<u32> {
    crate::onlinefix::real_app_id()
        .filter(|&id| id != 0 && id != crate::onlinefix::ONLINE_FIX_APP_ID)
        .or_else(|| crate::pipe::pipe_app_id(pipe))
}

/// 授权窗口内的身份伪装: 凭据库 SteamID 优先, 其次凭据库票里的 SteamID.
fn spoof_steam_id(app_id: u32) -> Option<u64> {
    if !crate::hooks::is_configured(app_id) || crate::hooks::is_native_owned(app_id) {
        return None;
    }
    if let Some(steam_id) = stt_platform::read_steam_id(app_id) {
        if steam_id != 0 {
            return Some(steam_id);
        }
    }
    let ticket = stt_platform::read_app_ticket(app_id).ok()?;
    ticket_steam_id(&ticket)
}

fn ticket_steam_id(ticket: &[u8]) -> Option<u64> {
    const OFFSET: usize = 8;
    let slice = ticket.get(OFFSET..OFFSET + 8)?;
    let steam_id = u64::from_le_bytes(slice.try_into().ok()?);
    (steam_id != 0).then_some(steam_id)
}

/// 记下 RequestEncryptedAppTicket 响应的 hAsyncCall, 供回调时替换成缓存票.
///
/// # Safety
/// p_write 须指向有效 CUtlBuffer.
unsafe fn record_pending_request_encrypted_ticket(p_write: *mut u8, pipe: u32) {
    let Some(app_id) = resolve_ipc_app_id(pipe).filter(|&id| crate::hooks::is_configured(id))
    else {
        return;
    };
    // 没有缓存 ETicket 时不用记, 免得回调被误改成 OK 却拿不到票.
    let Ok(ticket) = stt_platform::read_eticket(app_id) else {
        return;
    };
    if ticket.is_empty() {
        return;
    }
    let bytes = unsafe { crate::ipc::ipc_buffer::read_buffer_written(p_write, 16) };
    let Some(call) = ipc_message::parse_request_encrypted_ticket_response(&bytes) else {
        return;
    };
    crate::pending_tickets::record_pending_encrypted_ticket(call, app_id);
    emit_log(&format!(
        "ipc_eticket_request_recorded app={app_id} call=0x{call:x}"
    ));
}

/// GetAPICallResult: 命中 EncryptedAppTicketResponse_t 时把缓存票回调置为 OK.
///
/// # Safety
/// p_write 须指向有效 CUtlBuffer; 只覆盖已写入的响应字节.
unsafe fn handle_get_api_call_result(read: &mut ReadView<'_>, p_write: *mut u8) {
    let Some(req) = ipc_message::parse_api_call_result_request(read) else {
        return;
    };
    if req.callback_id != ipc_message::ENCRYPTED_APP_TICKET_RESPONSE_CALLBACK {
        return;
    }
    let Some(app_id) = crate::pending_tickets::take_pending_encrypted_ticket(req.api_call) else {
        return;
    };
    let requeue = |reason: &str| {
        crate::pending_tickets::record_pending_encrypted_ticket(req.api_call, app_id);
        emit_log(&format!(
            "ipc_apicall_skip app={app_id} call=0x{:x} reason={reason}",
            req.api_call
        ));
    };
    let Some(cub) = usize::try_from(req.callback_capacity)
        .ok()
        .filter(|&value| (4..=ipc_message::MAX_ETICKET_BYTES).contains(&value))
    else {
        requeue("callback_size");
        return;
    };
    let need = 3 + cub;
    let written = unsafe { crate::ipc::ipc_buffer::written_len(p_write) }.unwrap_or(0);
    let Some(capacity) = (unsafe { buffer_capacity(p_write) }) else {
        requeue("no_capacity");
        return;
    };
    if written < need || capacity < need {
        requeue("short_response");
        return;
    }
    let Some(view) = (unsafe { WriteView::from_buffer(p_write, capacity) }) else {
        requeue("no_write_view");
        return;
    };
    let mut response = vec![0u8; need];
    response[0] = RESULT_OK;
    if !ipc_message::apply_api_call_result_ok(&mut response, cub) || !view.patch_bytes(0, &response)
    {
        requeue("write_failed");
        return;
    }
    emit_log(&format!(
        "ipc_apicall_ok app={app_id} call=0x{:x} cub={cub}",
        req.api_call
    ));
}

/// 需要时用 CUtlBufferEnsureCapacity 扩容; 返回扩容后的容量.
///
/// # Safety
/// p_write 须指向有效 CUtlBuffer.
unsafe fn ensure_encrypted_ticket_capacity(p_write: *mut u8, needed: usize) -> Option<usize> {
    let current = unsafe { buffer_capacity(p_write) }?;
    if current >= needed {
        return Some(current);
    }
    let target = FN_ENSURE_CAPACITY.load(Ordering::SeqCst);
    if target.is_null() {
        return None;
    }
    let new_capacity = u32::try_from(needed).ok()?;
    // # Safety: 地址来自已验签 pattern; 签名对齐 CUtlBufferEnsureCapacity(this, uint32).
    unsafe {
        let func: EnsureCapacityFn = std::mem::transmute(target);
        func(p_write, new_capacity);
    }
    let grown = unsafe { buffer_capacity(p_write) }?;
    (grown >= needed).then_some(grown)
}

/// GetEncryptedAppTicket: 原生票抄进凭据库; 原生为空时回放缓存 ETicket.
///
/// 响应布局: result u8 + returnValue u8 + pcbTicket u32 + pTicket[pcbTicket].
///
/// # Safety
/// p_write 须指向有效 CUtlBuffer.
unsafe fn handle_encrypted_ticket_response(p_write: *mut u8, pipe: u32) {
    let Some(app_id) = resolve_ipc_app_id(pipe) else {
        return;
    };
    let bytes = unsafe { crate::ipc::ipc_buffer::read_buffer_written(p_write, 8192) };
    if let Some(native) = ipc_message::parse_encrypted_ticket_response(&bytes) {
        if crate::hooks::is_configured(app_id) {
            match stt_platform::write_eticket(app_id, native) {
                Ok(()) => emit_log(&format!(
                    "eticket_captured app={app_id} size={}",
                    native.len()
                )),
                Err(error) => emit_log(&format!(
                    "eticket_capture_failed app={app_id} error={error}"
                )),
            }
        }
        return;
    }
    if !crate::hooks::is_configured(app_id) {
        return;
    }
    let Ok(ticket) = stt_platform::read_eticket(app_id) else {
        return;
    };
    if ticket.is_empty() || ticket.len() > ipc_message::MAX_ETICKET_BYTES {
        return;
    }
    let need = ipc_message::ETICKET_RESPONSE_HEADER_LEN + ticket.len();
    let old_capacity = unsafe { buffer_capacity(p_write) }.unwrap_or(0);
    let Some(capacity) = (unsafe { ensure_encrypted_ticket_capacity(p_write, need) }) else {
        emit_log(&format!(
            "eticket_replay_skip app={app_id} reason=no_capacity need={need} cap={old_capacity}"
        ));
        return;
    };
    let Some(view) = (unsafe { WriteView::from_buffer(p_write, capacity) }) else {
        return;
    };
    let mut response = vec![0u8; need];
    response[0] = RESULT_OK;
    if !ipc_message::apply_encrypted_ticket_replay(&mut response, &ticket)
        || !view.patch_bytes(0, &response)
    {
        return;
    }
    if !unsafe { crate::ipc::ipc_buffer::set_written_len(p_write, need) } {
        return;
    }
    emit_log(&format!(
        "eticket_replayed app={app_id} size={} grown={}",
        ticket.len(),
        capacity > old_capacity
    ));
}

/// spoof GetSteamID 响应: 用目标账号 SteamID 覆盖 returnValue.
///
/// 已跟踪管道仅在授权窗口内 spoof (身份取凭据库); 未跟踪管道退回 donor 票兜底.
///
/// # Safety
/// 见 forge_response.
unsafe fn forge_steamid_response(p_write: *mut u8, pipe: u32) {
    let steam_id = if crate::pipe::is_pipe_known(pipe) {
        if !crate::pipe::is_authorized_pipe(pipe) {
            return;
        }
        let Some(app_id) = resolve_ipc_app_id(pipe) else {
            return;
        };
        match spoof_steam_id(app_id) {
            Some(id) => id,
            None => {
                emit_log(&format!(
                    "ipc_steamid_skip app={} reason=no_identity",
                    app_id
                ));
                return;
            }
        }
    } else {
        // 未跟踪管道: 用 donor 票里的 SteamID 兜底; 必须同账号.
        let Some(bytes) = usable_donor_bytes() else {
            return;
        };
        match ticket_forge::read_steam_id(&bytes) {
            Some(id) => id,
            None => return,
        }
    };
    let write_end = match unsafe { buffer_capacity(p_write) } {
        Some(n) => n,
        None => return,
    };
    // 响应须至少 result(1) + u64(8) = 9 字节.
    if write_end < 9 {
        return;
    }
    let Some(view) = (unsafe { WriteView::from_buffer(p_write, write_end) }) else {
        return;
    };
    // 原生响应已是同一 SteamID 就透传, 不重复写.
    let mut cur = [0u8; 8];
    // # Safety
    // write_end >= 9, data 指针非空, 读 [1, 9) 合法.
    unsafe {
        std::ptr::copy_nonoverlapping(view.data_ptr().add(1), cur.as_mut_ptr(), 8);
    }
    let original = u64::from_le_bytes(cur);
    // 原生响应已是同一 SteamID, 或当前 pipe 未登录 (0) 就透传, 不重复写.
    if original == 0 || original == steam_id {
        return;
    }
    if !view.patch_bytes(1, &steam_id.to_le_bytes()) {
        return;
    }
    TICKET_REWRITES.fetch_add(1, Ordering::Relaxed);
}

/// 取 CUtlBuffer 数据区分配长度 (m_nAllocationCount, 偏移 8).
///
/// # Safety
/// `buffer` 须指向有效 CUtlBuffer.
unsafe fn buffer_capacity(buffer: *mut u8) -> Option<usize> {
    if buffer.is_null() {
        return None;
    }
    let data: *mut u8 = unsafe { *(buffer as *const *mut u8) };
    if data.is_null() {
        return None;
    }
    // m_nAllocationCount 在偏移 8 (ptr 8B 之后).
    let count = unsafe { *((buffer as *const u8).add(8) as *const u32) } as usize;
    if count == 0 {
        None
    } else {
        Some(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_parse_roundtrip() {
        assert_eq!(IpcForgeMode::parse("off"), IpcForgeMode::Off);
        assert_eq!(IpcForgeMode::parse("record"), IpcForgeMode::Record);
        assert_eq!(IpcForgeMode::parse("forge"), IpcForgeMode::Forge);
        assert_eq!(IpcForgeMode::parse("garbage"), IpcForgeMode::Off);
        assert_eq!(IpcForgeMode::Off.as_str(), "off");
        assert_eq!(IpcForgeMode::Record.as_str(), "record");
    }

    #[test]
    fn off_mode_report_is_disabled() {
        // 不装 hook, 只验证报告结构.
        let r = IpcInstallReport {
            status: IpcInstallStatus::Disabled,
            detail: Some("ipc_forge_mode=off".into()),
        };
        assert!(r.summary_line().contains("Disabled"));
    }

    /// 造一张合法 donor 票: [Size][Version][SteamID][填充 64B][签名 128B].
    fn donor_ticket(account: u32, fill: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&4u32.to_le_bytes());
        bytes.extend_from_slice(&u64::from(account).to_le_bytes());
        bytes.extend_from_slice(&[fill; 64]);
        bytes.extend_from_slice(&[0xBB; 128]);
        bytes
    }

    #[test]
    fn ticket_steam_id_reads_offset_8() {
        let mut ticket = vec![0u8; 24];
        ticket[8..16].copy_from_slice(&76561198000000000u64.to_le_bytes());
        assert_eq!(ticket_steam_id(&ticket), Some(76_561_198_000_000_000));
        assert_eq!(ticket_steam_id(&ticket[..15]), None);
        assert_eq!(ticket_steam_id(&[0u8; 24]), None);
    }

    #[test]
    fn memory_donor_prefers_appid_7() {
        let fetch = |app_id: stt_core::AppId| match app_id {
            7 => Some(donor_ticket(123, 0x11)),
            228_980 => Some(donor_ticket(123, 0x22)),
            _ => None,
        };
        let forged = forge_with_memory_donors(1_903_340, Some(123), fetch).unwrap();
        assert_eq!(forged.bytes[16], 0x11, "应优先用 appid 7 的票");
    }

    #[test]
    fn memory_donor_falls_through_to_sysverify() {
        let fetch = |app_id: stt_core::AppId| match app_id {
            7 => Some(vec![0xAA; 64]),
            228_980 => Some(donor_ticket(123, 0x22)),
            _ => None,
        };
        let forged = forge_with_memory_donors(1_903_340, Some(123), fetch).unwrap();
        assert_eq!(forged.bytes[16], 0x22, "7 不可用时回退 228980");
    }

    #[test]
    fn memory_donor_filters_by_account() {
        let fetch = |app_id: stt_core::AppId| match app_id {
            7 => Some(donor_ticket(999, 0x11)),
            _ => None,
        };
        assert!(forge_with_memory_donors(1_903_340, Some(123), fetch).is_none());
        assert!(forge_with_memory_donors(1_903_340, Some(999), fetch).is_some());
    }

    #[test]
    fn memory_donor_skips_target_app() {
        let fetch = |app_id: stt_core::AppId| match app_id {
            7 => Some(donor_ticket(123, 0x11)),
            228_980 => Some(donor_ticket(123, 0x22)),
            _ => None,
        };
        let forged = forge_with_memory_donors(7, Some(123), fetch).unwrap();
        assert_eq!(forged.bytes[16], 0x22, "目标 app 自己的票不能当 donor");
    }
}
