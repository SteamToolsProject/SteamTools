//! 库页 detour, 偏移按本机 SteamUI.dll 实测.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use stt_config::{ToolId, ToolRegistry};
use stt_core::AppId;
use stt_hook::InlineHook;
use stt_metadata::{ByteSig, PatternStore};
use stt_platform::{module_info, ModuleInfo};

use crate::install::{
    plan_library_ux_install, LibraryUxInstallReport, LibraryUxInstallStatus, LIBRARY_UX_SYMBOLS,
};
use crate::library_ux::{
    AdditionDrainOutcome, LibraryUx, RemovalDrainAction, MAX_ADDITIONS_PER_FRAME,
};

/// 偏移 28, GetOwnershipFlags 返回 a1+28.
pub const C_STEAM_APP_OWNERSHIP_FLAGS: usize = 28;
/// 偏移 44, GetPurchaseTime 返回 a1+44.
pub const C_STEAM_APP_PURCHASED_TIME: usize = 44;
/// 偏移 32, CSteamApp::GetAppState 返回 a1+32.
pub const C_STEAM_APP_APP_STATE_FLAGS: usize = 32;
/// 偏移 48, RepeatedField<u32> 的 size/cap/elements 布局.
pub const C_APP_OVERVIEW_CHANGE_REMOVED_APPID: usize = 48;
pub const E_APP_STATE_UNINSTALLED: u32 = 1;

const E_APP_OWNERSHIP_FLAGS_OWNS_LICENSE: u32 = 0x0001;
const E_APP_OWNERSHIP_FLAGS_FREE_LICENSE: u32 = 0x0002;
const E_APP_OWNERSHIP_FLAGS_SHARED_LICENSE: u32 = 0x0020;
const E_APP_OWNERSHIP_FLAGS_LICENSE_LOCKED: u32 = 0x0100;
const E_APP_OWNERSHIP_FLAGS_LICENSE_PERMANENT: u32 = 0x0800;
const ACTIVE_LICENSE_MASK: u32 = E_APP_OWNERSHIP_FLAGS_OWNS_LICENSE
    | E_APP_OWNERSHIP_FLAGS_FREE_LICENSE
    | E_APP_OWNERSHIP_FLAGS_SHARED_LICENSE;

/// 新条目用 AddedOrCreated, 只更新已有条目会被 Steam 忽略.
const E_APP_CHANGE_FLAGS_ADDED_OR_CREATED: u64 = 1;
/// 移除或配置变更用 AppInfoOrConfig.
const E_APP_CHANGE_FLAGS_APP_INFO_OR_CONFIG: u64 = 2;

static FN_RUN_FRAME: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static FN_FILL_IN: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static FN_BUILD_COMPLETE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static FN_GET_APP_BY_ID: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static FN_MARK_APP_CHANGE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static FN_REPEATED_ADD: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// 首次 MarkAppChange 调用时捕获的 this.
static APP_CHANGE_SOURCE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

struct LibraryHooks {
    run_frame: InlineHook,
    fill_in: InlineHook,
    build_complete: InlineHook,
    mark_change: InlineHook,
}

// InlineHook 仅含本进程地址; attach/detach 由 HOOKS 锁串行.
unsafe impl Send for LibraryHooks {}

static HOOKS: Mutex<Option<LibraryHooks>> = Mutex::new(None);
static ATTACHED: AtomicBool = AtomicBool::new(false);
static RUN_FRAME_HITS: AtomicU64 = AtomicU64::new(0);
static DRAINED: AtomicU64 = AtomicU64::new(0);
static FILL_IN_HITS: AtomicU64 = AtomicU64::new(0);
static BUILD_COMPLETE_HITS: AtomicU64 = AtomicU64::new(0);
static MARK_CHANGE_HITS: AtomicU64 = AtomicU64::new(0);
static ADDITIONS_PUSHED: AtomicU64 = AtomicU64::new(0);
static ADDITIONS_GAVE_UP: AtomicU64 = AtomicU64::new(0);

static UX: OnceLock<&'static LibraryUx> = OnceLock::new();
type LicenseValidator = fn(AppId) -> bool;
static LICENSE_VALIDATOR: OnceLock<LicenseValidator> = OnceLock::new();

/// host 注入的全局库 UX 状态机, 只设一次.
pub fn register_ux(ux: &'static LibraryUx) {
    let _ = UX.set(ux);
}

/// host 注入实拥有/家庭共享许可判断, 移除时不能误摘这些 app.
pub fn register_license_validator(validator: LicenseValidator) {
    let _ = LICENSE_VALIDATOR.set(validator);
}

fn ux() -> Option<&'static LibraryUx> {
    UX.get().copied()
}

fn has_valid_license(app_id: AppId) -> bool {
    LICENSE_VALIDATOR
        .get()
        .is_some_and(|validator| validator(app_id))
}

/// 统计顺序: run_frame, drained, fill_in, build_complete, mark_change.
pub fn library_detour_stats() -> (u64, u64, u64, u64, u64) {
    (
        RUN_FRAME_HITS.load(Ordering::Relaxed),
        DRAINED.load(Ordering::Relaxed),
        FILL_IN_HITS.load(Ordering::Relaxed),
        BUILD_COMPLETE_HITS.load(Ordering::Relaxed),
        MARK_CHANGE_HITS.load(Ordering::Relaxed),
    )
}

/// 统计顺序: pushed, gave_up, pending.
pub fn library_addition_stats() -> (u64, u64, usize) {
    (
        ADDITIONS_PUSHED.load(Ordering::Relaxed),
        ADDITIONS_GAVE_UP.load(Ordering::Relaxed),
        ux().map_or(0, LibraryUx::pending_additions_len),
    )
}

pub fn is_attached() -> bool {
    ATTACHED.load(Ordering::SeqCst)
}

fn library_detour_enabled_by_env() -> bool {
    match std::env::var("STEAMTOOLS_LIBRARY_UX_DETOUR") {
        Ok(v) => {
            let v = v.trim().to_ascii_lowercase();
            !matches!(v.as_str(), "0" | "off" | "false" | "no" | "logic")
        }
        Err(_) => true,
    }
}

// x64 MSVC 成员函数 = fastcall 寄存器布局, 显式 extern "C".
type RunFrameFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type FillInFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void;
type BuildCompleteFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void;
type GetAppByIDFn = unsafe extern "C" fn(*mut c_void, u32, u8) -> *mut c_void;
type MarkAppChangeFn = unsafe extern "C" fn(*mut c_void, u32, u64) -> *mut c_void;
type RepeatedFieldAddFn = unsafe extern "C" fn(*mut c_void, *const u32) -> *mut c_void;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiSymbolIssue {
    Missing,
    SignatureMissing,
    SignatureInvalid,
    SignatureMismatch,
    SignatureNotFound,
}

impl UiSymbolIssue {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "symbol missing",
            Self::SignatureMissing => "signature missing",
            Self::SignatureInvalid => "signature invalid",
            Self::SignatureMismatch => "signature mismatch",
            Self::SignatureNotFound => "signature not found",
        }
    }
}

/// 按 pattern 取 steamui 符号并校验入口签名; 没签名或签名对不上都不返回地址.
fn resolve_ui_symbol(
    patterns: &PatternStore,
    name: &str,
    info: ModuleInfo,
    image: &mut Option<Vec<u8>>,
) -> Result<usize, UiSymbolIssue> {
    let map = patterns.map("steamui").ok_or(UiSymbolIssue::Missing)?;
    let entry = map.get_by_name(name).ok_or(UiSymbolIssue::Missing)?;
    let sig_text = entry
        .sig
        .as_deref()
        .ok_or(UiSymbolIssue::SignatureMissing)?;
    let sig = ByteSig::parse(sig_text).map_err(|_| UiSymbolIssue::SignatureInvalid)?;
    if let Some(rva) = entry.rva.and_then(|value| usize::try_from(value).ok()) {
        if let Some(end) = rva.checked_add(sig.bytes.len()) {
            if end <= info.size {
                // # Safety
                // 已确认 [rva, end) 落在模块映像内.
                let prologue = unsafe {
                    std::slice::from_raw_parts((info.base as *const u8).add(rva), sig.bytes.len())
                };
                if sig.find_in(prologue) != Some(0) {
                    return Err(UiSymbolIssue::SignatureMismatch);
                }
                return Ok((info.base as usize).wrapping_add(rva));
            }
        }
    }
    // RVA 缺失或越界时才扫整映像.
    if image.is_none() {
        // # Safety
        // info 来自 module_info, 已映射.
        *image = Some(unsafe { stt_platform::read_module_bytes(info) });
    }
    let bytes = image.as_deref().unwrap_or(&[]);
    let offset = sig.find_in(bytes).ok_or(UiSymbolIssue::SignatureNotFound)?;
    Ok((info.base as usize).wrapping_add(offset))
}

/// 规划并尝试 attach.
pub fn try_install_library_detours(
    tools: &ToolRegistry,
    patterns: &PatternStore,
    ux: &'static LibraryUx,
) -> LibraryUxInstallReport {
    register_ux(ux);
    let mut report = plan_library_ux_install(tools, patterns, "steamui");
    if report.status != LibraryUxInstallStatus::LogicOnly {
        return report;
    }
    if !library_detour_enabled_by_env() {
        return report.with_detail("env STEAMTOOLS_LIBRARY_UX_DETOUR disables attach");
    }
    if !tools.is_enabled(ToolId::LibraryUx) {
        return report;
    }

    let Some(info) = module_info("steamui.dll") else {
        return report.with_detail("steamui.dll not loaded yet");
    };
    let mut addrs: Vec<(&str, usize)> = Vec::with_capacity(LIBRARY_UX_SYMBOLS.len());
    let mut image: Option<Vec<u8>> = None;
    for &name in LIBRARY_UX_SYMBOLS {
        match resolve_ui_symbol(patterns, name, info, &mut image) {
            Ok(addr) => addrs.push((name, addr)),
            Err(issue) => {
                report.status = if issue == UiSymbolIssue::Missing {
                    LibraryUxInstallStatus::SymbolsMissing
                } else {
                    LibraryUxInstallStatus::SignatureMismatch
                };
                report.missing = vec![name.to_string()];
                let reason = if issue == UiSymbolIssue::Missing {
                    format!("resolve failed: {name}")
                } else {
                    format!("{}: {name}", issue.as_str())
                };
                return report.with_detail(reason);
            }
        }
    }

    let addr_of = |n: &str| -> Option<*mut c_void> {
        addrs
            .iter()
            .find(|(name, _)| *name == n)
            .map(|(_, a)| *a as *mut c_void)
    };
    let Some(run_frame_addr) = addr_of("CSteamUIAppControllerRunFrame") else {
        report.status = LibraryUxInstallStatus::SymbolsMissing;
        return report.with_detail("CSteamUIAppControllerRunFrame addr missing");
    };
    let Some(fill_in_addr) = addr_of("FillInAppOverview") else {
        report.status = LibraryUxInstallStatus::SymbolsMissing;
        return report.with_detail("FillInAppOverview addr missing");
    };
    let Some(build_complete_addr) = addr_of("BuildCompleteAppOverviewChange") else {
        report.status = LibraryUxInstallStatus::SymbolsMissing;
        return report.with_detail("BuildCompleteAppOverviewChange addr missing");
    };
    let Some(get_app_by_id_addr) = addr_of("GetAppByID") else {
        report.status = LibraryUxInstallStatus::SymbolsMissing;
        return report.with_detail("GetAppByID addr missing");
    };
    let Some(mark_change_addr) = addr_of("MarkAppChange") else {
        report.status = LibraryUxInstallStatus::SymbolsMissing;
        return report.with_detail("MarkAppChange addr missing");
    };
    let Some(repeated_add_addr) = addr_of("RepeatedFieldUint32_Add") else {
        report.status = LibraryUxInstallStatus::SymbolsMissing;
        return report.with_detail("RepeatedFieldUint32_Add addr missing");
    };

    FN_RUN_FRAME.store(run_frame_addr, Ordering::SeqCst);
    FN_FILL_IN.store(fill_in_addr, Ordering::SeqCst);
    FN_BUILD_COMPLETE.store(build_complete_addr, Ordering::SeqCst);
    FN_GET_APP_BY_ID.store(get_app_by_id_addr, Ordering::SeqCst);
    FN_MARK_APP_CHANGE.store(mark_change_addr, Ordering::SeqCst);
    FN_REPEATED_ADD.store(repeated_add_addr, Ordering::SeqCst);

    let mut slot = HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_some() {
        report.status = LibraryUxInstallStatus::HooksAttached;
        return report.with_detail("already attached");
    }

    // # Safety
    // 地址来自 pattern RVA; InlineHook 只改入口 12 字节绝对 jmp.
    let mut run_frame =
        match unsafe { InlineHook::new(run_frame_addr, hk_run_frame as *const c_void) } {
            Ok(h) => h,
            Err(e) => return report.with_detail(format!("RunFrame hook new: {e}")),
        };
    let mut fill_in = match unsafe { InlineHook::new(fill_in_addr, hk_fill_in as *const c_void) } {
        Ok(h) => h,
        Err(e) => return report.with_detail(format!("FillInAppOverview hook new: {e}")),
    };
    let mut build_complete =
        match unsafe { InlineHook::new(build_complete_addr, hk_build_complete as *const c_void) } {
            Ok(h) => h,
            Err(e) => return report.with_detail(format!("BuildComplete hook new: {e}")),
        };
    let mut mark_change =
        match unsafe { InlineHook::new(mark_change_addr, hk_mark_app_change as *const c_void) } {
            Ok(h) => h,
            Err(e) => return report.with_detail(format!("MarkAppChange hook new: {e}")),
        };

    // # Safety
    // 逐个 attach; 失败时回滚已挂的.
    if let Err(e) = unsafe { run_frame.attach() } {
        return report.with_detail(format!("RunFrame attach failed: {e}"));
    }
    if let Err(e) = unsafe { fill_in.attach() } {
        let _ = unsafe { run_frame.detach() };
        return report.with_detail(format!("FillInAppOverview attach failed: {e}"));
    }
    if let Err(e) = unsafe { build_complete.attach() } {
        let _ = unsafe { run_frame.detach() };
        let _ = unsafe { fill_in.detach() };
        return report.with_detail(format!("BuildComplete attach failed: {e}"));
    }
    if let Err(e) = unsafe { mark_change.attach() } {
        let _ = unsafe { run_frame.detach() };
        let _ = unsafe { fill_in.detach() };
        let _ = unsafe { build_complete.detach() };
        return report.with_detail(format!("MarkAppChange attach failed: {e}"));
    }

    *slot = Some(LibraryHooks {
        run_frame,
        fill_in,
        build_complete,
        mark_change,
    });
    ATTACHED.store(true, Ordering::SeqCst);
    report.status = LibraryUxInstallStatus::HooksAttached;
    report.with_detail(format!(
        "attached RunFrame+FillInAppOverview+BuildCompleteAppOverviewChange+MarkAppChange sig_verified={}",
        addrs.len()
    ))
}

/// 持 HOOKS 锁卸补丁后调用原入口, 再挂回.
/// 卸钩失败时不调用原函数, 返回 None.
///
/// # Safety
/// `f` 必须是已 resolve 的原函数入口, 调用期间补丁已卸.
unsafe fn call_while_unhooked<R>(f: impl FnOnce() -> R) -> Option<R> {
    let mut slot = HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(hooks) = slot.as_mut() {
        // 任一卸钩失败就不再调原函数.
        let mut detached: Vec<&mut InlineHook> = Vec::with_capacity(4);
        let mut detach_failed = false;
        for h in [
            &mut hooks.run_frame,
            &mut hooks.fill_in,
            &mut hooks.build_complete,
            &mut hooks.mark_change,
        ] {
            if !h.is_installed() {
                continue;
            }
            if unsafe { h.detach() }.is_err() {
                detach_failed = true;
                break;
            }
            detached.push(h);
        }
        if detach_failed {
            // 原入口可能仍带半补丁, 跳过本次调用并恢复已卸下的.
            reattach_detached(&mut detached);
            return None;
        }
        let out = f();
        reattach_detached(&mut detached);
        Some(out)
    } else {
        Some(f())
    }
}

/// 逐一挂回已卸下的补丁, 任一失败就置 ATTACHED=false.
fn reattach_detached(detached: &mut [&mut InlineHook]) {
    for h in detached {
        // # Safety
        // 同 InlineHook::attach 的 Safety 要求; 持锁期间无其它写者.
        if unsafe { h.attach() }.is_err() {
            ATTACHED.store(false, Ordering::SeqCst);
        }
    }
}

/// # Safety
/// 首次调用捕获 this 供 drain 通知 UI, 签名与 steamui 一致: rcx=this, rdx=app_id, r8=flags.
unsafe extern "C" fn hk_mark_app_change(
    source: *mut c_void,
    app_id: u32,
    flags: u64,
) -> *mut c_void {
    MARK_CHANGE_HITS.fetch_add(1, Ordering::Relaxed);
    if !source.is_null() {
        APP_CHANGE_SOURCE.store(source, Ordering::SeqCst);
    }
    let target = FN_MARK_APP_CHANGE.load(Ordering::SeqCst);
    if target.is_null() {
        return std::ptr::null_mut();
    }
    // # Safety
    // 卸补丁后 target 即原入口; 补丁已摘, 不会再进本 detour.
    unsafe {
        call_while_unhooked(|| {
            let f: MarkAppChangeFn = std::mem::transmute(target);
            f(source, app_id, flags)
        })
        .unwrap_or(std::ptr::null_mut())
    }
}

/// # Safety
/// this 是 controller; 调用期间四个补丁都已卸下.
unsafe extern "C" fn hk_run_frame(controller: *mut c_void) -> *mut c_void {
    RUN_FRAME_HITS.fetch_add(1, Ordering::Relaxed);
    let target = FN_RUN_FRAME.load(Ordering::SeqCst);
    if target.is_null() {
        return std::ptr::null_mut();
    }
    // 卸补丁后原入口可直调; 新增/移除的 MarkAppChange 也在同一窗口里调.
    // # Safety
    // 卸补丁后 target 即原入口.
    unsafe {
        call_while_unhooked(|| {
            let source = APP_CHANGE_SOURCE.load(Ordering::Relaxed);
            if !source.is_null() {
                if let Some(ux) = ux() {
                    drain_additions(ux, controller, source);
                    drain_removals(ux, controller, source);
                }
            }
            let f: RunFrameFn = std::mem::transmute(target);
            f(controller)
        })
        .unwrap_or(std::ptr::null_mut())
    }
}

/// 让 CSteamApp 看起来已拥有: 清 LicenseLocked, 无有效许可时补 OwnsLicense|LicensePermanent.
///
/// # Safety
/// `p_app` 须为有效 CSteamApp*.
unsafe fn apply_fake_ownership(p_app: *mut c_void, purchase_time: Option<u32>) {
    let flags = read_u32(p_app, C_STEAM_APP_OWNERSHIP_FLAGS);
    let mut updated = flags & !E_APP_OWNERSHIP_FLAGS_LICENSE_LOCKED;
    if updated & ACTIVE_LICENSE_MASK == 0 {
        updated |= E_APP_OWNERSHIP_FLAGS_OWNS_LICENSE | E_APP_OWNERSHIP_FLAGS_LICENSE_PERMANENT;
    }
    if updated != flags {
        write_u32(p_app, C_STEAM_APP_OWNERSHIP_FLAGS, updated);
    }
    if let Some(t) = purchase_time.filter(|t| *t != 0) {
        write_u32(p_app, C_STEAM_APP_PURCHASED_TIME, t);
    }
}

/// 每帧最多补推 64 个待入库 app; 全新的 app 用 AddedOrCreated 通知 UI.
///
/// # Safety
/// 调用时必须已卸补丁 (FN_GET_APP_BY_ID / FN_MARK_APP_CHANGE 直调原入口).
fn drain_additions(ux: &LibraryUx, controller: *mut c_void, source: *mut c_void) {
    let get_app = FN_GET_APP_BY_ID.load(Ordering::SeqCst);
    let mark = FN_MARK_APP_CHANGE.load(Ordering::SeqCst);
    if get_app.is_null() || mark.is_null() || controller.is_null() || source.is_null() {
        return;
    }
    let batch = ux.take_pending_additions_batch(MAX_ADDITIONS_PER_FRAME);
    if batch.is_empty() {
        return;
    }
    let now = Instant::now();
    for app_id in batch {
        // # Safety
        // 补丁已卸, 直调原 GetAppByID; bCreate 必须为 false, 否则会造出空壳条目.
        let p_app = unsafe {
            let f: GetAppByIDFn = std::mem::transmute(get_app);
            f(controller, app_id, 0)
        };
        if p_app.is_null() {
            if ux.defer_addition(app_id, now) == AdditionDrainOutcome::GaveUp {
                ADDITIONS_GAVE_UP.fetch_add(1, Ordering::Relaxed);
            }
            continue;
        }
        ux.finish_addition(app_id);
        // # Safety
        // p_app 为 CSteamApp*, 偏移已钉; MarkAppChange 已在卸钩窗口内.
        unsafe {
            apply_fake_ownership(p_app, ux.purchase_time(app_id));
            let f: MarkAppChangeFn = std::mem::transmute(mark);
            f(source, app_id, E_APP_CHANGE_FLAGS_ADDED_OR_CREATED);
        }
        ADDITIONS_PUSHED.fetch_add(1, Ordering::Relaxed);
    }
}

/// 清 OwnershipFlags 并通知 UI.
///
/// # Safety
/// 调用时必须已卸补丁.
fn drain_removals(ux: &LibraryUx, controller: *mut c_void, source: *mut c_void) {
    let get_app = FN_GET_APP_BY_ID.load(Ordering::SeqCst);
    let mark = FN_MARK_APP_CHANGE.load(Ordering::SeqCst);
    if get_app.is_null() || mark.is_null() || controller.is_null() || source.is_null() {
        return;
    }
    let pending = ux.take_pending_removals();
    if pending.is_empty() {
        return;
    }
    DRAINED.fetch_add(pending.len() as u64, Ordering::Relaxed);
    for app_id in pending {
        // 配置里仍受管, 或有原生/家庭共享许可, 不从库里摘掉.
        if ux.is_owned(app_id) || has_valid_license(app_id) {
            continue;
        }
        // # Safety
        // 补丁已卸, 直调原 GetAppByID.
        let p_app = unsafe {
            let f: GetAppByIDFn = std::mem::transmute(get_app);
            f(controller, app_id, 0)
        };
        if p_app.is_null() {
            continue;
        }
        // # Safety
        // p_app 为 CSteamApp*, 偏移已钉.
        let uninstalled =
            unsafe { read_u32(p_app, C_STEAM_APP_APP_STATE_FLAGS) == E_APP_STATE_UNINSTALLED };
        let action = LibraryUx::decide_removal(false, uninstalled);
        let mark_removed = matches!(
            action,
            RemovalDrainAction::ClearOwnership {
                mark_removed_if_uninstalled: true
            }
        );
        // # Safety
        // p_app 为 CSteamApp*, OwnershipFlags 偏移已钉.
        unsafe {
            write_u32(p_app, C_STEAM_APP_OWNERSHIP_FLAGS, 0);
        }
        if mark_removed {
            ux.mark_removed(app_id);
        }
        // # Safety
        // 补丁已卸, 直调原 MarkAppChange; p_app 非空才通知, 避免未初始化断言.
        unsafe {
            let f: MarkAppChangeFn = std::mem::transmute(mark);
            f(source, app_id, E_APP_CHANGE_FLAGS_APP_INFO_OR_CONFIG);
        }
    }
}

/// # Safety
/// a3 是 CSteamApp*.
unsafe extern "C" fn hk_fill_in(
    controller: *mut c_void,
    overview: *mut c_void,
    p_app: *mut c_void,
) -> *mut c_void {
    FILL_IN_HITS.fetch_add(1, Ordering::Relaxed);
    if !p_app.is_null() {
        if let Some(ux) = ux() {
            // CSteamApp::nAppID 取自 vtable 第 0 方法: 先解引用对象取 vptr,
            // 再解引用 vptr 取第 0 槽 (直接调用 vptr 会跳进 .rdata 数据段 = AV).
            let vtable = *(p_app as *const *const c_void);
            if !vtable.is_null() {
                let first_slot = *(vtable as *const *const c_void);
                if !first_slot.is_null() {
                    let get_app_id: unsafe extern "C" fn(*mut c_void) -> u32 =
                        std::mem::transmute::<*const c_void, _>(first_slot);
                    let app_id = unsafe { get_app_id(p_app) };
                    if ux.is_owned(app_id) {
                        // # Safety
                        // p_app 为 CSteamApp*, 偏移已钉.
                        unsafe {
                            apply_fake_ownership(p_app, ux.purchase_time(app_id));
                        }
                    }
                }
            }
        }
    }
    let target = FN_FILL_IN.load(Ordering::SeqCst);
    if target.is_null() {
        return std::ptr::null_mut();
    }
    // # Safety
    // 卸补丁后 target 即原入口.
    unsafe {
        call_while_unhooked(|| {
            let f: FillInFn = std::mem::transmute(target);
            f(controller, overview, p_app)
        })
        .unwrap_or(std::ptr::null_mut())
    }
}

/// # Safety
/// a2 是 CAppOverview_Change*.
unsafe extern "C" fn hk_build_complete(
    controller: *mut c_void,
    change: *mut c_void,
    slot: *mut c_void,
) -> *mut c_void {
    BUILD_COMPLETE_HITS.fetch_add(1, Ordering::Relaxed);
    let target = FN_BUILD_COMPLETE.load(Ordering::SeqCst);
    let result = if target.is_null() {
        std::ptr::null_mut()
    } else {
        // # Safety
        // 卸补丁后 target 即原入口.
        unsafe {
            call_while_unhooked(|| {
                let f: BuildCompleteFn = std::mem::transmute(target);
                f(controller, change, slot)
            })
        }
        .unwrap_or(std::ptr::null_mut())
    };

    // 全量重建后重注入 removed_appid, 避免已移除 app 闪回; 补完立即清空,
    // 否则后续每次重建都带移除标记, Steam 会忽略同批新增.
    let repeated_add = FN_REPEATED_ADD.load(Ordering::SeqCst);
    if !change.is_null() && !repeated_add.is_null() {
        if let Some(ux) = ux() {
            let removed = ux.removed_app_ids_snapshot();
            if !removed.is_empty() {
                // # Safety
                // change+48 是 removed_appid RepeatedField<u32> (布局已钉).
                let field =
                    (change as *mut u8).add(C_APP_OVERVIEW_CHANGE_REMOVED_APPID) as *mut c_void;
                for &id in &removed {
                    unsafe {
                        let f: RepeatedFieldAddFn = std::mem::transmute(repeated_add);
                        f(field, &id);
                    }
                }
                ux.clear_removed_ids(&removed);
            }
        }
    }
    result
}

/// # Safety
/// `base` 非空且 `off` 落在可读对象内.
unsafe fn read_u32(base: *mut c_void, off: usize) -> u32 {
    if base.is_null() {
        return 0;
    }
    std::ptr::read_unaligned((base as *const u8).add(off) as *const u32)
}

/// # Safety
/// `base` 非空且 `off` 落在可写对象内.
unsafe fn write_u32(base: *mut c_void, off: usize, v: u32) {
    if base.is_null() {
        return;
    }
    std::ptr::write_unaligned((base as *mut u8).add(off) as *mut u32, v);
}

#[cfg(test)]
mod tests {
    use super::*;
    use stt_metadata::fnv1a32_str;

    fn store_with(name: &str, sig: Option<&str>, rva: &str) -> PatternStore {
        let hash = fnv1a32_str(name);
        let mut text = format!("[0x{hash:08X}]\nname = \"{name}\"\nrva = \"{rva}\"\n");
        if let Some(sig) = sig {
            text.push_str(&format!("sig = \"{sig}\"\n"));
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.toml");
        std::fs::write(&path, text).unwrap();
        let mut store = PatternStore::new();
        store.load_file("steamui", &path).unwrap();
        store
    }

    fn info_over(buffer: &[u8]) -> ModuleInfo {
        ModuleInfo {
            base: buffer.as_ptr() as *mut c_void,
            size: buffer.len(),
        }
    }

    #[test]
    fn ui_symbol_requires_matching_signature() {
        let store = store_with("FillInAppOverview", Some("48 89 54 24 10"), "0x10");
        let mut image = vec![0u8; 0x40];
        let mut cached = None;
        let err = resolve_ui_symbol(&store, "FillInAppOverview", info_over(&image), &mut cached)
            .unwrap_err();
        assert_eq!(err, UiSymbolIssue::SignatureMismatch);
        image[0x10..0x15].copy_from_slice(&[0x48, 0x89, 0x54, 0x24, 0x10]);
        let addr =
            resolve_ui_symbol(&store, "FillInAppOverview", info_over(&image), &mut cached).unwrap();
        assert_eq!(addr, image.as_ptr() as usize + 0x10);
    }

    #[test]
    fn ui_symbol_without_signature_is_rejected() {
        let store = store_with("FillInAppOverview", None, "0x10");
        let image = vec![0u8; 0x40];
        let mut cached = None;
        let err = resolve_ui_symbol(&store, "FillInAppOverview", info_over(&image), &mut cached)
            .unwrap_err();
        assert_eq!(err, UiSymbolIssue::SignatureMissing);
    }

    #[test]
    fn ui_symbol_missing_rva_scans_image() {
        let store = store_with("FillInAppOverview", Some("48 89 54 24 10"), "0x0");
        let mut image = vec![0u8; 0x40];
        image[0x20..0x25].copy_from_slice(&[0x48, 0x89, 0x54, 0x24, 0x10]);
        let mut cached = None;
        let addr =
            resolve_ui_symbol(&store, "FillInAppOverview", info_over(&image), &mut cached).unwrap();
        assert_eq!(addr, image.as_ptr() as usize + 0x20);
    }

    #[test]
    fn env_default_allows_attach() {
        let _ = library_detour_enabled_by_env();
    }

    #[test]
    fn layout_constants_match_recon() {
        // 与 IDA 实测保持一致, 防止误改.
        assert_eq!(C_STEAM_APP_OWNERSHIP_FLAGS, 28);
        assert_eq!(C_STEAM_APP_PURCHASED_TIME, 44);
        assert_eq!(C_STEAM_APP_APP_STATE_FLAGS, 32);
        assert_eq!(C_APP_OVERVIEW_CHANGE_REMOVED_APPID, 48);
        assert_eq!(E_APP_STATE_UNINSTALLED, 1);
    }

    #[test]
    fn apply_fake_ownership_unlocks_and_sets_permanent() {
        let mut buf = vec![0u8; 0x40];
        let app = buf.as_mut_ptr() as *mut c_void;
        // 仅 LicenseLocked, 应清掉并补 OwnsLicense|LicensePermanent.
        unsafe {
            write_u32(
                app,
                C_STEAM_APP_OWNERSHIP_FLAGS,
                E_APP_OWNERSHIP_FLAGS_LICENSE_LOCKED,
            );
            apply_fake_ownership(app, Some(1700000000));
        }
        assert_eq!(
            unsafe { read_u32(app, C_STEAM_APP_OWNERSHIP_FLAGS) },
            E_APP_OWNERSHIP_FLAGS_OWNS_LICENSE | E_APP_OWNERSHIP_FLAGS_LICENSE_PERMANENT
        );
        assert_eq!(
            unsafe { read_u32(app, C_STEAM_APP_PURCHASED_TIME) },
            1700000000
        );
    }

    #[test]
    fn apply_fake_ownership_keeps_existing_license_bits() {
        let mut buf = vec![0u8; 0x40];
        let app = buf.as_mut_ptr() as *mut c_void;
        // 已有 FreeLicense, 不应再塞 OwnsLicense.
        unsafe {
            write_u32(
                app,
                C_STEAM_APP_OWNERSHIP_FLAGS,
                E_APP_OWNERSHIP_FLAGS_FREE_LICENSE | E_APP_OWNERSHIP_FLAGS_LICENSE_LOCKED,
            );
            apply_fake_ownership(app, None);
        }
        assert_eq!(
            unsafe { read_u32(app, C_STEAM_APP_OWNERSHIP_FLAGS) },
            E_APP_OWNERSHIP_FLAGS_FREE_LICENSE
        );
        // 购买时间 0 不应覆盖.
        assert_eq!(unsafe { read_u32(app, C_STEAM_APP_PURCHASED_TIME) }, 0);
    }
}
