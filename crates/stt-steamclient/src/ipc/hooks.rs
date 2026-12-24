//! IPCProcessMessage detour: 拦截游戏 IPC, forge 所有权票 + spoof SteamID.
//!
//! 三级模式 (配置 `[ticket] ipc_forge_mode`):
//!   off    — 不装 hook (配置默认 forge, 手动可切 off).
//!   record — 装 hook, 命中 funcHash 表只记日志不改写, 用于取证响应布局.
//!   forge  — 装 hook, 命中表后 forge 票写响应 + spoof SteamID.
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

static FN_IPC_PROCESS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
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

fn current_account() -> Option<u32> {
    ACCOUNT.get().copied()
}

fn emit_log(line: &str) {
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
    let base = info.base as usize;

    // 解析 IPCProcessMessage 地址 (RVA 优先, 缺了扫映像).
    let addr = match patterns.find_by_rva_only("steamclient", "IPCProcessMessage", base, info.size)
    {
        Some(a) => Some(a),
        None => {
            // # Safety: info 来自已映射模块.
            let image = unsafe { stt_platform::read_module_bytes(info) };
            patterns.find_in_image("steamclient", "IPCProcessMessage", &image, base)
        }
    };
    let Some(addr) = addr else {
        return IpcInstallReport {
            status: IpcInstallStatus::SymbolsMissing,
            detail: Some("IPCProcessMessage resolve failed".into()),
        };
    };
    FN_IPC_PROCESS.store(addr as *mut c_void, Ordering::SeqCst);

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
    let mut hook = match unsafe {
        InlineHook::new(addr as *mut c_void, hk_ipc_process_message as *const c_void)
    } {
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
        unsafe { forge_response(p_read, p_write) };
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
unsafe fn forge_response(p_read: *mut u8, p_write: *mut u8) {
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
        forge_ticket_response(&mut read, p_write);
    } else if method.func_hash == ipc_table::M_GET_STEAM_ID.func_hash {
        forge_steamid_response(p_write);
    }
}

/// 改写所有权票响应: 从票池 forge 一张票写进 p_write.
///
/// # Safety
/// 见 forge_response.
unsafe fn forge_ticket_response(read: &mut ReadView<'_>, p_write: *mut u8) {
    let req = match ipc_message::parse_ownership_ticket_request(read) {
        Some(r) => r,
        None => return,
    };
    emit_log(&format!("ipc_forge_try app={}", req.app_id));
    // 原生许可透传: Steam 自己会签真票, 不覆盖.
    if crate::hooks::is_native_owned(req.app_id) {
        emit_log(&format!(
            "ipc_forge_skip app={} reason=native_owned",
            req.app_id
        ));
        return;
    }
    // 只服务配置内 app, 避免碰无关游戏的票.
    if !crate::hooks::is_configured(req.app_id) {
        emit_log(&format!(
            "ipc_forge_skip app={} reason=unconfigured",
            req.app_id
        ));
        return;
    }
    // OST 语义: cbMaxTicket < 0 不处理; 0 没有写入空间.
    let Ok(cb_max) = usize::try_from(req.cb_max_ticket) else {
        emit_log(&format!(
            "ipc_forge_skip app={} reason=cbmax_neg",
            req.app_id
        ));
        return;
    };
    if cb_max == 0 {
        emit_log(&format!(
            "ipc_forge_skip app={} reason=cbmax_zero",
            req.app_id
        ));
        return;
    }
    // 从票池 forge; 账号过滤.
    let forged = match ticket_forge::forge_from_pool(req.app_id, donor_pool(), current_account()) {
        Some(f) => f,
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
                "ipc_forge_skip app={} reason=no_donor pool={} usable={} same={} has_account={}",
                req.app_id,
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
        emit_log(&format!(
            "ipc_forge_skip app={} reason=too_large",
            req.app_id
        ));
        return;
    }

    let write_end = match unsafe { buffer_capacity(p_write) } {
        Some(n) => n,
        None => {
            emit_log(&format!(
                "ipc_forge_skip app={} reason=no_write_capacity",
                req.app_id
            ));
            return;
        }
    };
    let mut write = match unsafe { WriteView::from_buffer(p_write, write_end) } {
        Some(v) => v,
        None => {
            emit_log(&format!(
                "ipc_forge_skip app={} reason=no_write_view",
                req.app_id
            ));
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
                "ipc_forge app={} ticket_len={}",
                req.app_id, ticket_len
            ));
        }
        ipc_message::ResponseRewrite::Passthrough => {
            emit_log(&format!(
                "ipc_forge_skip app={} reason=write_passthrough",
                req.app_id
            ));
        }
    }
}

/// spoof GetSteamID 响应: 用 donor 票里的 SteamID 覆盖 returnValue.
///
/// GetSteamID 响应布局: result(1) + SteamID u64. 直接 patch 偏移 1 的 u64.
///
/// # Safety
/// 见 forge_response.
unsafe fn forge_steamid_response(p_write: *mut u8) {
    // donor 票里的 SteamID 即当前账号应显示的 SteamID; 必须同账号.
    let account = current_account();
    let (_, bytes) = match donor_pool().iter().find(|(_, b)| {
        ticket_forge::is_usable_donor(b)
            && match account {
                Some(acc) => ticket_forge::account_id(b) == Some(acc),
                None => true,
            }
    }) {
        Some(pair) => pair,
        None => return,
    };
    let steam_id = match ticket_forge::read_steam_id(bytes) {
        Some(id) => id,
        None => return,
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
}
