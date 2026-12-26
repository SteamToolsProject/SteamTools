//! package 层 hook, 符号不齐就只跑纯逻辑.

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use stt_config::{ToolId, ToolRegistry};
use stt_core::AppId;
use stt_hook::InlineHook;
use stt_metadata::PatternStore;
use stt_platform::module_info;

use crate::install::{
    plan_package_install, PackageInstallReport, PackageInstallStatus, PACKAGE_P0_SYMBOLS,
};
use crate::layout::{
    app_ownership, package_info, utl_vector, APP_RELEASE_STATE_RELEASED,
    INJECTED_PACKAGE_ACCESS_TOKEN, INJECTED_PACKAGE_ID, PACKAGE_STATUS_AVAILABLE,
};
use crate::license::{LicenseNotifyPlan, LicenseQueue, UiLicenseAction};
use crate::ownership::{decide_ownership_rewrite, ForgedOwnershipFields, OwnershipRewrite};
use crate::verified::resolve_verified_in_info;

// 不走 trampoline 调原函数, 会多压栈把调用方栈写坏.
// 改为卸补丁后直接调原入口, 栈布局才对.

static FN_CHECK: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static FN_GET_PACKAGE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static FN_GROW: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static FN_MARK: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static FN_PROCESS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

static C_USER: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static C_PACKAGE_INFO: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static INJECTED_PKG: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

struct PackageHooks {
    check: InlineHook,
    get_package: InlineHook,
}

// 只存本进程地址, attach 和 detach 都靠 HOOKS 锁串行.
unsafe impl Send for PackageHooks {}

static HOOKS: Mutex<Option<PackageHooks>> = Mutex::new(None);
static ATTACHED: AtomicBool = AtomicBool::new(false);
static CHECK_HITS: AtomicU64 = AtomicU64::new(0);
static FORGE_HITS: AtomicU64 = AtomicU64::new(0);
static PACKAGE0_HITS: AtomicU64 = AtomicU64::new(0);
static PACKAGE0_STATUS: AtomicU32 = AtomicU32::new(u32::MAX);
/// grow 校验失败次数, 供诊断看.
pub(crate) static APPEND_FAILURES: AtomicU64 = AtomicU64::new(0);

static RUNTIME: OnceLock<PackageRuntime> = OnceLock::new();

type UiActionHandler = Box<dyn Fn(UiLicenseAction) + Send>;

struct PackageRuntime {
    queue: Arc<LicenseQueue>,
    /// 配置里的 app, 命中才拦截.
    configured: Arc<RwLock<HashSet<AppId>>>,
    on_ui: Mutex<Option<UiActionHandler>>,
}

// x64 上 thiscall 和 C 调用寄存器布局一样, 这里统一用 extern "C".
type CheckAppOwnershipFn = unsafe extern "C" fn(*mut c_void, u32, *mut u8) -> u8;
type GetPackageInfoFn = unsafe extern "C" fn(*mut c_void, u32, u64) -> *mut c_void;
type CUtlMemoryGrowFn = unsafe extern "C" fn(*mut c_void, i32) -> *mut c_void;
type MarkLicenseFn = unsafe extern "C" fn(*mut c_void, u32, u8) -> i64;
type ProcessPendingFn = unsafe extern "C" fn(*mut c_void) -> u8;

fn package_hooks_enabled_by_env() -> bool {
    match std::env::var("STEAMTOOLS_PACKAGE") {
        Ok(v) => {
            let v = v.trim().to_ascii_lowercase();
            !matches!(v.as_str(), "0" | "off" | "false" | "no" | "logic")
        }
        Err(_) => true,
    }
}

/// 注册一次运行时. host 可能已直写 configured, 必须先刷非空闸门.
pub fn register_runtime(queue: Arc<LicenseQueue>, configured: Arc<RwLock<HashSet<AppId>>>) {
    let _ = RUNTIME.set(PackageRuntime {
        queue,
        configured,
        on_ui: Mutex::new(None),
    });
    refresh_configured_nonempty();
}

pub fn set_ui_action_handler(handler: impl Fn(UiLicenseAction) + Send + 'static) {
    if let Some(rt) = RUNTIME.get() {
        let mut g = rt
            .on_ui
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *g = Some(Box::new(handler));
    }
}

pub fn runtime_queue() -> Option<Arc<LicenseQueue>> {
    RUNTIME.get().map(|r| Arc::clone(&r.queue))
}

/// 热路径先看这个, 空了就直接跳过.
static CONFIGURED_NONEMPTY: AtomicBool = AtomicBool::new(false);

/// 配置里 `forcedenuvo(appid)` 的 app 集合; host 同步配置时刷新.
static FORCED_DENUVO: OnceLock<RwLock<HashSet<AppId>>> = OnceLock::new();

fn forced_denuvo_set() -> &'static RwLock<HashSet<AppId>> {
    FORCED_DENUVO.get_or_init(|| RwLock::new(HashSet::new()))
}

pub fn set_forced_denuvo_apps(apps: impl IntoIterator<Item = AppId>) {
    let mut guard = forced_denuvo_set()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.clear();
    guard.extend(apps);
}

pub(crate) fn is_forced_denuvo(app_id: AppId) -> bool {
    forced_denuvo_set()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(&app_id)
}

fn refresh_configured_nonempty() {
    let nonempty = RUNTIME
        .get()
        .map(|rt| {
            !rt.configured
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
        })
        .unwrap_or(false);
    CONFIGURED_NONEMPTY.store(nonempty, Ordering::Relaxed);
}

pub fn set_configured_apps(apps: impl IntoIterator<Item = AppId>) {
    if let Some(rt) = RUNTIME.get() {
        let mut g = rt
            .configured
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.clear();
        g.extend(apps);
        drop(g);
        refresh_configured_nonempty();
    }
}

pub fn add_configured_app(app_id: AppId) {
    if let Some(rt) = RUNTIME.get() {
        rt.configured
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(app_id);
        refresh_configured_nonempty();
    }
}

pub fn remove_configured_app(app_id: AppId) {
    if let Some(rt) = RUNTIME.get() {
        rt.configured
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&app_id);
        refresh_configured_nonempty();
    }
}

/// 直写 configured 后要调这个刷闸门.
pub fn refresh_configured_gate() {
    refresh_configured_nonempty();
}

pub fn is_attached() -> bool {
    ATTACHED.load(Ordering::SeqCst)
}

pub fn hook_stats() -> (u64, u64) {
    (
        CHECK_HITS.load(Ordering::Relaxed),
        FORGE_HITS.load(Ordering::Relaxed),
    )
}

pub fn package_info_stats() -> (u64, Option<u32>) {
    let status = PACKAGE0_STATUS.load(Ordering::Relaxed);
    (
        PACKAGE0_HITS.load(Ordering::Relaxed),
        (status != u32::MAX).then_some(status),
    )
}

pub(crate) fn is_configured(app_id: AppId) -> bool {
    // 空集合时不取读锁, 热路径快一点.
    if !CONFIGURED_NONEMPTY.load(Ordering::Relaxed) {
        return false;
    }
    RUNTIME
        .get()
        .map(|rt| {
            rt.configured
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(&app_id)
        })
        .unwrap_or(false)
}

/// 原生许可 app 集合: CheckAppOwnership 原始结果 owned 且包数 > 1.
static NATIVE_OWNED: OnceLock<RwLock<HashSet<AppId>>> = OnceLock::new();

fn native_owned_set() -> &'static RwLock<HashSet<AppId>> {
    NATIVE_OWNED.get_or_init(|| RwLock::new(HashSet::new()))
}

/// 记一个原生许可 app; IPC forge 对它透传 Steam 原生签票.
pub fn mark_native_owned(app_id: AppId) {
    native_owned_set()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(app_id);
}

/// 该 app 是否有原生许可.
pub fn is_native_owned(app_id: AppId) -> bool {
    NATIVE_OWNED.get().is_some_and(|set| {
        set.read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&app_id)
    })
}

/// 家庭共享/借用的许可集合: CheckAppOwnership 原始结果里见过借用标记的 app.
static SHARED_LICENSES: OnceLock<RwLock<HashSet<AppId>>> = OnceLock::new();

fn shared_license_set() -> &'static RwLock<HashSet<AppId>> {
    SHARED_LICENSES.get_or_init(|| RwLock::new(HashSet::new()))
}

/// 记一个家庭共享许可 app; 移除 lua 时不能把它从库里摘掉.
pub fn mark_shared_license(app_id: AppId) {
    shared_license_set()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(app_id);
}

pub fn is_shared_license(app_id: AppId) -> bool {
    SHARED_LICENSES.get().is_some_and(|set| {
        set.read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&app_id)
    })
}

/// 账号本身持有 (购买或家庭共享) 的许可, 与 lua 假入库无关.
pub fn has_valid_license(app_id: AppId) -> bool {
    is_native_owned(app_id) || is_shared_license(app_id)
}

fn emit_ui(action: UiLicenseAction) {
    if let Some(rt) = RUNTIME.get() {
        let g = rt
            .on_ui
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cb) = g.as_ref() {
            cb(action);
        }
    }
}

pub fn apply_ui_actions(plan: &LicenseNotifyPlan) {
    for a in &plan.ui_actions {
        emit_ui(*a);
    }
}

/// 能挂就挂, 挂不上就返回降级报告.
pub fn try_install_package_hooks(
    tools: &ToolRegistry,
    patterns: &PatternStore,
) -> PackageInstallReport {
    let mut report = plan_package_install(tools, patterns, "steamclient");
    if report.status != PackageInstallStatus::LogicOnly {
        return report;
    }
    if !package_hooks_enabled_by_env() {
        return report.with_detail("env STEAMTOOLS_PACKAGE disables attach");
    }
    if !tools.is_enabled(ToolId::CatalogAdd) {
        return report;
    }

    let Some(info) = module_info("steamclient64.dll") else {
        // 模块还没加载, 先保持 LogicOnly 等 host 重试.
        return report.with_detail("steamclient64.dll not loaded yet");
    };

    // 每个符号都先过入口签名; 对不上的老 pattern 宁可降级也不乱写补丁.
    let mut addrs = Vec::with_capacity(PACKAGE_P0_SYMBOLS.len());
    for &name in PACKAGE_P0_SYMBOLS {
        match resolve_verified_in_info(patterns, "steamclient", name, info) {
            Ok(addr) => addrs.push((name, addr as usize)),
            Err(e) => {
                report.status = PackageInstallStatus::SymbolsMissing;
                report.missing = vec![name.to_string()];
                return report.with_detail(format!("resolve failed: {name}: {e}"));
            }
        }
    }

    let addr_of = |n: &str| -> Option<*mut c_void> {
        addrs
            .iter()
            .find(|(name, _)| *name == n)
            .map(|(_, a)| *a as *mut c_void)
    };

    let Some(check_addr) = addr_of("CheckAppOwnership") else {
        report.status = PackageInstallStatus::SymbolsMissing;
        return report.with_detail("CheckAppOwnership addr missing after resolve");
    };
    let Some(gpi_addr) = addr_of("GetPackageInfo") else {
        report.status = PackageInstallStatus::SymbolsMissing;
        return report.with_detail("GetPackageInfo addr missing after resolve");
    };
    let Some(grow_addr) = addr_of("CUtlMemoryGrow") else {
        report.status = PackageInstallStatus::SymbolsMissing;
        return report.with_detail("CUtlMemoryGrow addr missing after resolve");
    };
    let Some(mark_addr) = addr_of("MarkLicenseAsChanged") else {
        report.status = PackageInstallStatus::SymbolsMissing;
        return report.with_detail("MarkLicenseAsChanged addr missing after resolve");
    };
    let Some(proc_addr) = addr_of("ProcessPendingLicenseUpdates") else {
        report.status = PackageInstallStatus::SymbolsMissing;
        return report.with_detail("ProcessPendingLicenseUpdates addr missing after resolve");
    };

    FN_CHECK.store(check_addr, Ordering::SeqCst);
    FN_GET_PACKAGE.store(gpi_addr, Ordering::SeqCst);
    FN_GROW.store(grow_addr, Ordering::SeqCst);
    FN_MARK.store(mark_addr, Ordering::SeqCst);
    FN_PROCESS.store(proc_addr, Ordering::SeqCst);

    let mut slot = HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_some() {
        report.status = PackageInstallStatus::HooksAttached;
        return report.with_detail("already attached");
    }

    // # Safety
    // 地址来自已验证的 RVA, 只改入口 12 字节.
    let mut get_package =
        match unsafe { InlineHook::new(gpi_addr, hk_get_package_info as *const c_void) } {
            Ok(h) => h,
            Err(e) => return report.with_detail(format!("GetPackageInfo hook new: {e}")),
        };
    if let Err(e) = unsafe { get_package.attach() } {
        return report.with_detail(format!("GetPackageInfo attach failed: {e}"));
    }

    let mut check =
        match unsafe { InlineHook::new(check_addr, hk_check_app_ownership as *const c_void) } {
            Ok(h) => h,
            Err(e) => {
                let _ = unsafe { get_package.detach() };
                return report.with_detail(format!("CheckAppOwnership hook new: {e}"));
            }
        };
    if let Err(e) = unsafe { check.attach() } {
        let _ = unsafe { get_package.detach() };
        return report.with_detail(format!("CheckAppOwnership attach failed: {e}"));
    }

    *slot = Some(PackageHooks { check, get_package });
    ATTACHED.store(true, Ordering::SeqCst);
    report.status = PackageInstallStatus::HooksAttached;
    report.with_detail(
        "attached CheckAppOwnership+GetPackageInfo (inline + unhook-call-rehook original)",
    )
}

/// 持锁卸补丁调原函数再挂回去.
///
/// # Safety
/// f 只能调已确认的原入口.
unsafe fn call_while_unhooked<R>(f: impl FnOnce() -> R) -> R {
    let mut slot = HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(hooks) = slot.as_mut() {
        let _ = hooks.check.detach();
        let _ = hooks.get_package.detach();
        let out = f();
        let _ = hooks.check.attach();
        let _ = hooks.get_package.attach();
        out
    } else {
        f()
    }
}

/// # Safety
/// 捕获 this 后卸补丁调原函数.
unsafe extern "C" fn hk_get_package_info(
    this: *mut c_void,
    package_id: u32,
    access_token: u64,
) -> *mut c_void {
    if !this.is_null() {
        // 只是捕获指针, Relaxed 就够.
        C_PACKAGE_INFO.store(this, Ordering::Relaxed);
    }
    let target = FN_GET_PACKAGE.load(Ordering::SeqCst);
    if target.is_null() {
        return std::ptr::null_mut();
    }
    // # Safety
    // 卸补丁后 target 就是原入口.
    let p = unsafe {
        call_while_unhooked(|| {
            let f: GetPackageInfoFn = std::mem::transmute(target);
            f(this, package_id, access_token)
        })
    };
    if package_id == INJECTED_PACKAGE_ID && !p.is_null() {
        INJECTED_PKG.store(p, Ordering::SeqCst);
        PACKAGE0_HITS.fetch_add(1, Ordering::Relaxed);
        // # Safety
        // p 是原函数返回的 package0, 布局已确认.
        PACKAGE0_STATUS.store(
            unsafe { read_u32(p as *mut u8, package_info::STATUS) },
            Ordering::Relaxed,
        );
    }
    p
}

/// # Safety
/// p_own 须指向至少 APP_OWNERSHIP_SIZE 的可写缓冲.
unsafe extern "C" fn hk_check_app_ownership(this: *mut c_void, app_id: u32, p_own: *mut u8) -> u8 {
    CHECK_HITS.fetch_add(1, Ordering::Relaxed);
    if !this.is_null() {
        // 只是捕获指针, Relaxed 就够.
        C_USER.store(this, Ordering::Relaxed);
    }

    let target = FN_CHECK.load(Ordering::SeqCst);
    let result = if target.is_null() {
        0
    } else {
        // # Safety
        // 卸补丁后调原入口, 栈布局不变.
        unsafe {
            call_while_unhooked(|| {
                let f: CheckAppOwnershipFn = std::mem::transmute(target);
                f(this, app_id, p_own)
            })
        }
    };

    // 热路径里不初始化假 license, 怕重入.

    if p_own.is_null() {
        return result;
    }

    // 借用标记清掉后就认不出共享游戏了, 必须在改写前记录.
    let mut borrowed = false;
    if result != 0 {
        // # Safety
        // p_own 非空, 偏移已确认.
        borrowed = unsafe {
            read_u8(p_own, app_ownership::B_FAMILY_SHARED) != 0
                || read_u8(p_own, app_ownership::B_BORROWED) != 0
        };
        if borrowed {
            mark_shared_license(app_id);
        }
    }

    if !is_configured(app_id) {
        // 未配置的真实拥有游戏也记一份, 供导出清单包优先走本机真实数据.
        if result != 0 && !borrowed {
            mark_native_owned(app_id);
        }
        return result;
    }

    // # Safety
    // p_own 非空, 偏移已确认.
    let exist = unsafe { read_u32(p_own, app_ownership::EXIST_IN_PACKAGE_NUMS) };
    match decide_ownership_rewrite(true, result != 0, exist) {
        OwnershipRewrite::LeaveOriginal => result,
        OwnershipRewrite::MarkSteamOwned => {
            mark_native_owned(app_id);
            unsafe {
                write_u32(
                    p_own,
                    app_ownership::RELEASE_STATE,
                    APP_RELEASE_STATE_RELEASED,
                );
            }
            result
        }
        OwnershipRewrite::ForgeInjected => {
            FORGE_HITS.fetch_add(1, Ordering::Relaxed);
            let forged = ForgedOwnershipFields::injected();
            unsafe {
                write_u32(p_own, app_ownership::PACKAGE_ID, forged.package_id);
                write_u32(p_own, app_ownership::RELEASE_STATE, forged.release_state);
                write_u8(
                    p_own,
                    app_ownership::B_OWNS_LICENSE,
                    u8::from(forged.owns_license),
                );
                write_u8(p_own, app_ownership::B_LICENSE_EXPIRED, 0);
                write_u8(
                    p_own,
                    app_ownership::B_FREE_LICENSE,
                    u8::from(forged.free_license),
                );
                write_u8(p_own, app_ownership::B_LICENSE_LOCKED, 0);
                write_u8(p_own, app_ownership::B_LICENSE_PENDING, 0);
                write_u8(p_own, app_ownership::B_LICENSE_PERMANENT, 1);
                write_u8(p_own, app_ownership::B_GUEST_PASS, 0);
                write_u8(p_own, app_ownership::B_BORROWED, 0);
                write_u8(p_own, app_ownership::B_FAMILY_SHARED, 0);
            }
            1
        }
    }
}

fn try_init_fake_license_once() {
    let Some(rt) = RUNTIME.get() else {
        return;
    };
    if rt.queue.is_fake_license_ready() {
        return;
    }
    let pkg = ensure_injected_package();
    if pkg.is_null() {
        return;
    }
    // # Safety
    // pkg 是原函数返回的 PackageInfo.
    let status = unsafe { read_u32(pkg as *mut u8, package_info::STATUS) };
    if status != PACKAGE_STATUS_AVAILABLE {
        return;
    }
    let apps: Vec<AppId> = rt
        .configured
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .copied()
        .collect();
    if apps.is_empty() {
        let _ = rt.queue.mark_fake_license_ready(status);
        return;
    }
    // # Safety
    // 状态已确认可用, apps 是配置快照.
    if unsafe { append_app_ids(pkg, &apps) } {
        let _ = rt.queue.mark_fake_license_ready(status);
        rt.queue.seed_injected_from_owned(apps.iter().copied());
        mark_license_and_process();
    }
}

fn ensure_injected_package() -> *mut c_void {
    let existing = INJECTED_PKG.load(Ordering::SeqCst);
    if !existing.is_null() {
        return existing;
    }
    let mgr = C_PACKAGE_INFO.load(Ordering::SeqCst);
    let gpi = FN_GET_PACKAGE.load(Ordering::SeqCst);
    if mgr.is_null() || gpi.is_null() {
        return std::ptr::null_mut();
    }
    // # Safety
    // 卸补丁后调原函数, mgr 是捕获的 this.
    unsafe {
        let p = call_while_unhooked(|| {
            let f: GetPackageInfoFn = std::mem::transmute(gpi);
            f(mgr, INJECTED_PACKAGE_ID, INJECTED_PACKAGE_ACCESS_TOKEN)
        });
        if !p.is_null() {
            INJECTED_PKG.store(p, Ordering::SeqCst);
        }
        p
    }
}

/// 读当前 AppIdVec, 长度有上限防异常值.
///
/// # Safety
/// pkg 须是有效的 PackageInfo.
unsafe fn read_app_id_vec(pkg: *mut c_void) -> Vec<AppId> {
    const MAX_IDS: usize = 65_536;
    if pkg.is_null() {
        return Vec::new();
    }
    let size = read_u32(pkg as *mut u8, package_info::APP_ID_VEC_SIZE) as usize;
    let mem = read_usize(pkg as *mut u8, package_info::APP_ID_VEC_MEMORY) as *const u32;
    if mem.is_null() || size == 0 {
        return Vec::new();
    }
    let n = size.min(MAX_IDS);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let id = *mem.add(i);
        if id != 0 {
            out.push(id);
        }
    }
    out
}

/// # Safety
/// pkg 须是有效的 PackageInfo, Grow 已确认.
unsafe fn append_app_ids(pkg: *mut c_void, apps: &[AppId]) -> bool {
    let grow = FN_GROW.load(Ordering::SeqCst);
    if grow.is_null() || pkg.is_null() || apps.is_empty() {
        return false;
    }
    // 跳过重复 id 并保序, 重复条目会让 license 处理出问题.
    let mut seen: HashSet<AppId> = read_app_id_vec(pkg).into_iter().collect();
    let mut to_add = Vec::with_capacity(apps.len());
    for &id in apps {
        if id == 0 || !seen.insert(id) {
            continue;
        }
        to_add.push(id);
    }
    if to_add.is_empty() {
        return true;
    }
    let vec_ptr = (pkg as *mut u8).add(package_info::APP_ID_VEC_MEMORY) as *mut c_void;
    let old_size = read_u32(pkg as *mut u8, package_info::APP_ID_VEC_SIZE) as usize;
    let f: CUtlMemoryGrowFn = std::mem::transmute(grow);
    let grown = f(vec_ptr, to_add.len() as i32);
    // grow 后重读指针和容量, 不够就放弃写入.
    let new_size = read_u32(pkg as *mut u8, package_info::APP_ID_VEC_SIZE) as usize;
    let capacity = read_u32(
        pkg as *mut u8,
        package_info::APP_ID_VEC_MEMORY + utl_vector::ALLOCATION_COUNT,
    ) as usize;
    let mem = read_usize(pkg as *mut u8, package_info::APP_ID_VEC_MEMORY) as *mut u32;
    let need = old_size + to_add.len();
    if grown.is_null() || mem.is_null() || new_size < need || capacity < need {
        APPEND_FAILURES.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    for (i, &id) in to_add.iter().enumerate() {
        *mem.add(old_size + i) = id;
    }
    // grow 已把 size 加好, 这里只写元素.
    true
}

/// 找不到也算成功, 向量可能已被清空.
///
/// # Safety
/// pkg 须是有效的 PackageInfo.
unsafe fn remove_app_id(pkg: *mut c_void, app_id: AppId) -> bool {
    if pkg.is_null() {
        return false;
    }
    let size = read_u32(pkg as *mut u8, package_info::APP_ID_VEC_SIZE) as usize;
    let mem = read_usize(pkg as *mut u8, package_info::APP_ID_VEC_MEMORY) as *mut u32;
    if mem.is_null() || size == 0 {
        // 空向量就是已删掉, 算成功.
        return true;
    }
    for i in 0..size {
        if *mem.add(i) == app_id {
            if i + 1 < size {
                *mem.add(i) = *mem.add(size - 1);
            }
            write_u32(
                pkg as *mut u8,
                package_info::APP_ID_VEC_SIZE,
                (size - 1) as u32,
            );
            return true;
        }
    }
    // 没找到也算成功, 不挡后面的插入.
    true
}

fn mark_license_and_process() -> bool {
    let user = C_USER.load(Ordering::SeqCst);
    let mark = FN_MARK.load(Ordering::SeqCst);
    let proc = FN_PROCESS.load(Ordering::SeqCst);
    if user.is_null() || mark.is_null() || proc.is_null() {
        return false;
    }
    // # Safety
    // 符号已确认, user 是捕获到的 CUser.
    unsafe {
        let m: MarkLicenseFn = std::mem::transmute(mark);
        let p: ProcessPendingFn = std::mem::transmute(proc);
        let _ = m(user, INJECTED_PACKAGE_ID, 1);
        let _ = p(user);
    }
    true
}

/// 先把逻辑状态和向量真值对齐, 再按配置补回被清掉的 id.
pub fn notify_license_changed(queue: &LicenseQueue) -> LicenseNotifyPlan {
    if !is_attached() {
        let plan = queue.plan_notify_logic_only();
        apply_ui_actions(&plan);
        return plan;
    }

    // 在热路径外再试一次初始化假 license.
    if !queue.is_fake_license_ready() {
        try_init_fake_license_once();
    }

    let pkg = ensure_injected_package();
    if pkg.is_null() {
        let plan = queue.plan_notify_logic_only();
        apply_ui_actions(&plan);
        return plan;
    }

    // # Safety
    // pkg 非空, 来自 GetPackageInfo.
    let status = unsafe { read_u32(pkg as *mut u8, package_info::STATUS) };
    if status != PACKAGE_STATUS_AVAILABLE {
        // 状态不对就走纯逻辑, 别卡住 UI.
        let plan = queue.plan_notify_logic_only();
        apply_ui_actions(&plan);
        return plan;
    }

    // 先用内存里的真值更新逻辑状态.
    // # Safety
    // 状态已确认可用, pkg 有效.
    let present = unsafe { read_app_id_vec(pkg) };
    queue.resync_injected(present.iter().copied());

    // 只补配置里要但向量里没有的 id. 不能做全量差集删除, 会误删原生条目.
    if let Some(rt) = RUNTIME.get() {
        let desired: Vec<AppId> = rt
            .configured
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .copied()
            .collect();
        for id in desired {
            queue.queue_addition(id);
        }
    }

    let mut plan = queue.plan_notify(status, true);
    if plan.should_mark_license_changed {
        // # Safety
        // 状态已确认可用. remove 找不到也算成功, 不挡后面的插入.
        let memory_applied = unsafe {
            let removed = plan.remove_ids.iter().all(|id| remove_app_id(pkg, *id));
            let inserted = plan.insert_ids.is_empty() || append_app_ids(pkg, &plan.insert_ids);
            removed && inserted
        };
        if memory_applied {
            plan.client_applied = mark_license_and_process();
        }
    } else if plan.skip_reason == Some("no_changes") {
        plan.client_applied = true;
    }
    apply_ui_actions(&plan);
    plan
}

/// # Safety
/// base 非空且 off 落在可读对象内.
unsafe fn read_u32(base: *mut u8, off: usize) -> u32 {
    if base.is_null() {
        return 0;
    }
    std::ptr::read_unaligned(base.add(off) as *const u32)
}

/// # Safety
/// base 非空且 off 落在可写对象内.
unsafe fn write_u32(base: *mut u8, off: usize, v: u32) {
    if base.is_null() {
        return;
    }
    std::ptr::write_unaligned(base.add(off) as *mut u32, v);
}

/// # Safety
/// 同 write_u8.
unsafe fn read_u8(base: *mut u8, off: usize) -> u8 {
    if base.is_null() {
        return 0;
    }
    *base.add(off)
}

/// # Safety
/// 同 write_u32.
unsafe fn write_u8(base: *mut u8, off: usize, v: u8) {
    if base.is_null() {
        return;
    }
    *base.add(off) = v;
}

/// # Safety
/// 同 read_u32.
unsafe fn read_usize(base: *mut u8, off: usize) -> usize {
    if base.is_null() {
        return 0;
    }
    std::ptr::read_unaligned(base.add(off) as *const usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::utl_vector;

    #[test]
    fn env_default_allows_attach() {
        // 只保证能调用, 不断言具体结果.
        let _ = package_hooks_enabled_by_env();
    }

    /// 直写后不刷闸门, 拦截就一直不生效.
    #[test]
    fn direct_configured_write_needs_refresh_gate() {
        let queue = Arc::new(LicenseQueue::new());
        let configured = Arc::new(RwLock::new(HashSet::new()));
        register_runtime(Arc::clone(&queue), Arc::clone(&configured));
        // 其他测试可能已占用 RUNTIME, 只能测能控制的路径.
        if let Some(rt) = RUNTIME.get() {
            {
                let mut g = rt
                    .configured
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                g.clear();
            }
            refresh_configured_gate();
            assert!(
                !CONFIGURED_NONEMPTY.load(Ordering::Relaxed),
                "empty set must close forge gate"
            );
            {
                let mut g = rt
                    .configured
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                g.insert(42);
            }
            // 直写后没刷闸门, 还是关着.
            assert!(
                !CONFIGURED_NONEMPTY.load(Ordering::Relaxed),
                "direct write alone must not open gate"
            );
            refresh_configured_gate();
            assert!(
                CONFIGURED_NONEMPTY.load(Ordering::Relaxed),
                "refresh after seed must open forge gate"
            );
            assert!(is_configured(42));
            assert!(!is_configured(99));
        }
    }

    #[test]
    fn native_owned_marker_roundtrip() {
        assert!(!is_native_owned(0x5EED_0001));
        mark_native_owned(0x5EED_0001);
        assert!(is_native_owned(0x5EED_0001));
        assert!(!is_native_owned(0x5EED_0002));
    }

    #[test]
    fn shared_license_counts_as_valid_license() {
        assert!(!is_shared_license(0x5EED_0101));
        assert!(!has_valid_license(0x5EED_0101));
        mark_shared_license(0x5EED_0101);
        assert!(is_shared_license(0x5EED_0101));
        assert!(has_valid_license(0x5EED_0101));
        assert!(!has_valid_license(0x5EED_0102));
    }

    /// 模拟 grow 失败, 返回空指针.
    unsafe extern "C" fn mock_grow_null(_vec: *mut c_void, _add: i32) -> *mut c_void {
        std::ptr::null_mut()
    }

    /// 模拟 grow 成功, 把容量和长度都加上.
    unsafe extern "C" fn mock_grow_ok(vec: *mut c_void, add: i32) -> *mut c_void {
        let base = vec as *mut u8;
        let cap = std::ptr::read_unaligned(base.add(utl_vector::ALLOCATION_COUNT) as *const u32);
        let size = std::ptr::read_unaligned(base.add(utl_vector::SIZE) as *const u32);
        std::ptr::write_unaligned(
            base.add(utl_vector::ALLOCATION_COUNT) as *mut u32,
            cap + add as u32,
        );
        std::ptr::write_unaligned(base.add(utl_vector::SIZE) as *mut u32, size + add as u32);
        std::ptr::read(base as *const *mut c_void)
    }

    #[test]
    fn append_app_ids_skips_write_when_grow_fails() {
        let mut buf = [0u8; 0x58];
        let pkg = buf.as_mut_ptr() as *mut c_void;
        FN_GROW.store(
            mock_grow_null as *const c_void as *mut c_void,
            Ordering::SeqCst,
        );
        let before = APPEND_FAILURES.load(Ordering::Relaxed);
        let ok = unsafe { append_app_ids(pkg, &[1001]) };
        assert!(!ok);
        assert!(APPEND_FAILURES.load(Ordering::Relaxed) > before);
        // 失败时不写任何元素.
        assert_eq!(
            unsafe { read_u32(buf.as_mut_ptr(), package_info::APP_ID_VEC_SIZE) },
            0
        );
        FN_GROW.store(std::ptr::null_mut(), Ordering::SeqCst);
    }

    #[test]
    fn append_app_ids_writes_when_grow_succeeds() {
        let mut store = [0u32; 8];
        let mut buf = [0u8; 0x58];
        unsafe {
            std::ptr::write_unaligned(
                buf.as_mut_ptr().add(package_info::APP_ID_VEC_MEMORY) as *mut *mut u32,
                store.as_mut_ptr(),
            );
            std::ptr::write_unaligned(buf.as_mut_ptr().add(0x48) as *mut u32, store.len() as u32);
        }
        let pkg = buf.as_mut_ptr() as *mut c_void;
        FN_GROW.store(
            mock_grow_ok as *const c_void as *mut c_void,
            Ordering::SeqCst,
        );
        let ok = unsafe { append_app_ids(pkg, &[1001, 1002]) };
        assert!(ok);
        assert_eq!(store[0], 1001);
        assert_eq!(store[1], 1002);
        FN_GROW.store(std::ptr::null_mut(), Ordering::SeqCst);
    }

    #[test]
    fn remove_app_id_is_idempotent_on_empty_or_missing() {
        let mut buf = [0u8; 0x58];
        let pkg = buf.as_mut_ptr() as *mut c_void;
        // 空向量或找不到都算成功.
        assert!(unsafe { remove_app_id(pkg, 42) });
        assert!(!unsafe { remove_app_id(std::ptr::null_mut(), 42) });
    }

    #[test]
    fn append_app_ids_skips_already_present() {
        let mut store = [0u32; 8];
        store[0] = 1001;
        let mut buf = [0u8; 0x58];
        unsafe {
            std::ptr::write_unaligned(
                buf.as_mut_ptr().add(package_info::APP_ID_VEC_MEMORY) as *mut *mut u32,
                store.as_mut_ptr(),
            );
            // size=1, capacity=8
            std::ptr::write_unaligned(
                buf.as_mut_ptr().add(package_info::APP_ID_VEC_SIZE) as *mut u32,
                1,
            );
            std::ptr::write_unaligned(buf.as_mut_ptr().add(0x48) as *mut u32, store.len() as u32);
        }
        let pkg = buf.as_mut_ptr() as *mut c_void;
        FN_GROW.store(
            mock_grow_ok as *const c_void as *mut c_void,
            Ordering::SeqCst,
        );
        // 1001 已在, 只应追加 1002.
        assert!(unsafe { append_app_ids(pkg, &[1001, 1002, 1001]) });
        assert_eq!(store[0], 1001);
        assert_eq!(store[1], 1002);
        FN_GROW.store(std::ptr::null_mut(), Ordering::SeqCst);
    }
}
