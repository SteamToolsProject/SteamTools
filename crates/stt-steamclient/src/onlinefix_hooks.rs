//! 在线修复启动 hook: SpawnProcess / BuildSpawnEnvBlock(V2) / OptedInMask.
//!
//! 对照上游 `src/Hook/Hooks_Misc.cpp`. 三个符号都走 pattern 验签, 缺一个就
//! 跳过对应 hook; 不带 `-onlinefix` 的启动不改写 CGameID.

use std::ffi::{c_char, c_void, CStr};
use std::sync::{Mutex, PoisonError};

use stt_hook::InlineHook;
use stt_metadata::PatternStore;

use crate::onlinefix::{
    game_id_app_id, remap_opted_in_app_id, with_game_id_app_id, ONLINE_FIX_APP_ID,
};

type SpawnProcessFn = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_char,
    *const c_char,
    *mut u64,
    *mut c_void,
    u32,
    u32,
    u32,
    u32,
    *mut c_void,
) -> i32;

type BuildSpawnEnvBlockFn = unsafe extern "C" fn(
    *mut c_void,
    *mut u64,
    *mut c_void,
    *mut c_void,
    *mut u64,
    *mut c_void,
    i32,
    *mut c_void,
    *mut c_void,
    u32,
    u8,
) -> i64;

/// 新版 `BuildSpawnEnvBlockV2` 的调用约定: 参数收进调用方结构体.
type BuildSpawnEnvBlockV2Fn = unsafe extern "C" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
) -> i64;

/// `BuildSpawnEnvBlockV2` 入参结构体里 overlay CGameID 的偏移.
const SPAWN_ENV_OVERLAY_GAME_ID_OFFSET: usize = 0x10;

type OptedInMaskFn = unsafe extern "C" fn(*mut c_void, u32) -> i64;

const HOOK_SYMBOLS: [&str; 3] = ["SpawnProcess", "BuildSpawnEnvBlock", "OptedInMask"];

static SPAWN_HOOK: Mutex<Option<InlineHook>> = Mutex::new(None);
static BUILD_ENV_HOOK: Mutex<Option<InlineHook>> = Mutex::new(None);
static OPTED_IN_HOOK: Mutex<Option<InlineHook>> = Mutex::new(None);

/// 安装结果: 已挂 hook 与因缺 pattern/验签失败而跳过的符号.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OnlineFixInstallReport {
    pub attached: Vec<&'static str>,
    pub skipped: Vec<(&'static str, String)>,
}

impl OnlineFixInstallReport {
    pub fn is_complete(&self) -> bool {
        self.skipped.is_empty() && self.attached.len() == HOOK_SYMBOLS.len()
    }

    pub fn summary_line(&self) -> String {
        let mut line = format!("onlinefix=attached={}", self.attached.len());
        for name in &self.attached {
            line.push_str(&format!(" {name}"));
        }
        for (name, reason) in &self.skipped {
            line.push_str(&format!(" skipped={name}({reason})"));
        }
        line
    }
}

fn emit_log(line: &str) {
    crate::ipc::hooks::emit_log(line);
}

fn read_cmd_line(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // # Safety: 调用方保证命令行是 NUL 结尾字符串, 只读到 NUL.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

/// 尝试安装三个启动 hook; 已装过的跳过, 缺符号的记入 skipped.
pub fn try_install_onlinefix_hooks(patterns: &PatternStore) -> OnlineFixInstallReport {
    let mut report = OnlineFixInstallReport::default();
    install_one(
        patterns,
        "SpawnProcess",
        hk_spawn_process as *const c_void,
        &SPAWN_HOOK,
        &mut report,
    );
    install_build_env_hook(patterns, &mut report);
    install_one(
        patterns,
        "OptedInMask",
        hk_opted_in_mask as *const c_void,
        &OPTED_IN_HOOK,
        &mut report,
    );
    report
}

/// 三个启动 hook 是否都已挂上.
pub fn is_onlinefix_hook_ready() -> bool {
    [&SPAWN_HOOK, &BUILD_ENV_HOOK, &OPTED_IN_HOOK]
        .iter()
        .all(|slot| {
            slot.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
        })
}

fn install_one(
    patterns: &PatternStore,
    name: &'static str,
    detour: *const c_void,
    slot: &Mutex<Option<InlineHook>>,
    report: &mut OnlineFixInstallReport,
) {
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if guard.is_some() {
        report.attached.push(name);
        return;
    }
    let addr = match crate::verified::resolve_verified_symbol(patterns, name) {
        Ok(addr) => addr,
        Err(error) => {
            report.skipped.push((name, error.to_string()));
            return;
        }
    };
    // # Safety: addr 来自已验签 RVA; detour 签名与原函数一致.
    let mut hook = match unsafe { InlineHook::new(addr, detour) } {
        Ok(hook) => hook,
        Err(error) => {
            report.skipped.push((name, format!("hook new: {error}")));
            return;
        }
    };
    // # Safety: 地址来自已验证模块映像, 单线程安装期调用.
    if let Err(error) = unsafe { hook.attach() } {
        report.skipped.push((name, format!("attach: {error}")));
        return;
    }
    *guard = Some(hook);
    report.attached.push(name);
}

/// 新版用 `BuildSpawnEnvBlockV2`; 老 pattern 只有 `BuildSpawnEnvBlock` 时退回旧 ABI.
fn install_build_env_hook(patterns: &PatternStore, report: &mut OnlineFixInstallReport) {
    let mut guard = BUILD_ENV_HOOK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if guard.is_some() {
        report.attached.push("BuildSpawnEnvBlock");
        return;
    }
    let (name, addr, detour) =
        match crate::verified::resolve_verified_symbol(patterns, "BuildSpawnEnvBlockV2") {
            Ok(addr) => (
                "BuildSpawnEnvBlockV2",
                addr,
                hk_build_spawn_env_block_v2 as *const c_void,
            ),
            Err(v2_error) => {
                match crate::verified::resolve_verified_symbol(patterns, "BuildSpawnEnvBlock") {
                    Ok(addr) => (
                        "BuildSpawnEnvBlock",
                        addr,
                        hk_build_spawn_env_block as *const c_void,
                    ),
                    Err(_) => {
                        report
                            .skipped
                            .push(("BuildSpawnEnvBlock", format!("v2: {v2_error}")));
                        return;
                    }
                }
            }
        };
    // # Safety: addr 来自已验签 RVA; detour 签名与原函数一致.
    let mut hook = match unsafe { InlineHook::new(addr, detour) } {
        Ok(hook) => hook,
        Err(error) => {
            report.skipped.push((name, format!("hook new: {error}")));
            return;
        }
    };
    // # Safety: 地址来自已验证模块映像, 单线程安装期调用.
    if let Err(error) = unsafe { hook.attach() } {
        report.skipped.push((name, format!("attach: {error}")));
        return;
    }
    *guard = Some(hook);
    report.attached.push(name);
}

/// # Safety
/// 须由对应原函数入口调用; 所有参数原样转发.
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn hk_spawn_process(
    p_user: *mut c_void,
    p_exe_path: *const c_char,
    p_command_line: *const c_char,
    p_working_dir: *const c_char,
    p_game_id: *mut u64,
    a6: *mut c_void,
    a7: u32,
    a8: u32,
    a9: u32,
    a10: u32,
    a11: *mut c_void,
) -> i32 {
    if !p_game_id.is_null() {
        // # Safety: p_game_id 指向 CGameID (u64); 使用 volatile 防止被优化掉.
        let raw = unsafe { std::ptr::read_volatile(p_game_id) };
        let app_id = game_id_app_id(raw);
        let cmd_line = read_cmd_line(p_command_line);
        if crate::onlinefix::on_spawn_process(app_id, &cmd_line) {
            let rewritten = with_game_id_app_id(raw, ONLINE_FIX_APP_ID);
            // # Safety: 同 p_game_id 所有权由 steamclient 持有, 此处只改低 24 位.
            unsafe { std::ptr::write_volatile(p_game_id, rewritten) };
            emit_log(&format!(
                "onlinefix_spawn appid={app_id} -> {ONLINE_FIX_APP_ID} realappid={}",
                crate::onlinefix::suppress_app_id_flip()
            ));
        } else {
            emit_log(&format!("onlinefix_spawn appid={app_id} onlinefix=0"));
        }
    }
    call_spawn_original(
        p_user,
        p_exe_path,
        p_command_line,
        p_working_dir,
        p_game_id,
        a6,
        a7,
        a8,
        a9,
        a10,
        a11,
    )
}

#[allow(clippy::too_many_arguments)]
unsafe fn call_spawn_original(
    p_user: *mut c_void,
    p_exe_path: *const c_char,
    p_command_line: *const c_char,
    p_working_dir: *const c_char,
    p_game_id: *mut u64,
    a6: *mut c_void,
    a7: u32,
    a8: u32,
    a9: u32,
    a10: u32,
    a11: *mut c_void,
) -> i32 {
    let mut guard = SPAWN_HOOK.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(hook) = guard.as_mut() else {
        return 0;
    };
    let target = hook.target() as *const c_void;
    let detached = hook.detach().is_ok();
    // # Safety: target 是已验签原入口, 栈/寄存器参数布局一致.
    let out = unsafe {
        let func: SpawnProcessFn = std::mem::transmute(target);
        func(
            p_user,
            p_exe_path,
            p_command_line,
            p_working_dir,
            p_game_id,
            a6,
            a7,
            a8,
            a9,
            a10,
            a11,
        )
    };
    if detached {
        let _ = unsafe { hook.attach() };
    }
    out
}

/// # Safety
/// 须由对应原函数入口调用; 所有参数原样转发.
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn hk_build_spawn_env_block(
    p_this: *mut c_void,
    p_cgame_id: *mut u64,
    a3: *mut c_void,
    env: *mut c_void,
    p_overlay_cgame_id: *mut u64,
    a6: *mut c_void,
    a7: i32,
    a8: *mut c_void,
    a9: *mut c_void,
    a10: u32,
    a11: u8,
) -> i64 {
    if !p_overlay_cgame_id.is_null() {
        // # Safety: 指针由 steamclient 传入, 指向 CGameID.
        let raw = unsafe { std::ptr::read_volatile(p_overlay_cgame_id) };
        if let Some(remapped) = crate::onlinefix::remap_overlay_cgame_id(raw) {
            // # Safety: 只改 CGameID 低 24 位, 保留 type/mod.
            unsafe { std::ptr::write_volatile(p_overlay_cgame_id, remapped) };
            emit_log(&format!(
                "onlinefix_env_overlay 480 -> {}",
                crate::onlinefix::real_app_id().unwrap_or(0)
            ));
        }
    }
    call_build_spawn_env_block_original(
        p_this,
        p_cgame_id,
        a3,
        env,
        p_overlay_cgame_id,
        a6,
        a7,
        a8,
        a9,
        a10,
        a11,
    )
}

#[allow(clippy::too_many_arguments)]
unsafe fn call_build_spawn_env_block_original(
    p_this: *mut c_void,
    p_cgame_id: *mut u64,
    a3: *mut c_void,
    env: *mut c_void,
    p_overlay_cgame_id: *mut u64,
    a6: *mut c_void,
    a7: i32,
    a8: *mut c_void,
    a9: *mut c_void,
    a10: u32,
    a11: u8,
) -> i64 {
    let mut guard = BUILD_ENV_HOOK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(hook) = guard.as_mut() else {
        return 0;
    };
    let target = hook.target() as *const c_void;
    let detached = hook.detach().is_ok();
    // # Safety: target 是已验签原入口, 参数布局一致.
    let out = unsafe {
        let func: BuildSpawnEnvBlockFn = std::mem::transmute(target);
        func(
            p_this,
            p_cgame_id,
            a3,
            env,
            p_overlay_cgame_id,
            a6,
            a7,
            a8,
            a9,
            a10,
            a11,
        )
    };
    if detached {
        let _ = unsafe { hook.attach() };
    }
    out
}

/// # Safety
/// 须由对应原函数入口调用; 所有参数原样转发.
unsafe extern "C" fn hk_build_spawn_env_block_v2(
    p_this: *mut c_void,
    context: *mut c_void,
    a3: *mut c_void,
    a4: *mut c_void,
    a5: *mut c_void,
    a6: *mut c_void,
) -> i64 {
    if !context.is_null() {
        let slot =
            unsafe { (context as *mut u8).add(SPAWN_ENV_OVERLAY_GAME_ID_OFFSET) as *mut u64 };
        let raw = unsafe { std::ptr::read_unaligned(slot) };
        if let Some(remapped) = crate::onlinefix::remap_overlay_cgame_id(raw) {
            // # Safety: 只改调用方结构体里的 overlay CGameID.
            unsafe { std::ptr::write_unaligned(slot, remapped) };
            emit_log(&format!(
                "onlinefix_env_overlay 480 -> {}",
                crate::onlinefix::real_app_id().unwrap_or(0)
            ));
        }
    }
    call_build_spawn_env_block_v2_original(p_this, context, a3, a4, a5, a6)
}

unsafe fn call_build_spawn_env_block_v2_original(
    p_this: *mut c_void,
    context: *mut c_void,
    a3: *mut c_void,
    a4: *mut c_void,
    a5: *mut c_void,
    a6: *mut c_void,
) -> i64 {
    let mut guard = BUILD_ENV_HOOK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(hook) = guard.as_mut() else {
        return 0;
    };
    let target = hook.target() as *const c_void;
    let detached = hook.detach().is_ok();
    // # Safety: target 是已验签原入口, 参数布局一致.
    let out = unsafe {
        let func: BuildSpawnEnvBlockV2Fn = std::mem::transmute(target);
        func(p_this, context, a3, a4, a5, a6)
    };
    if detached {
        let _ = unsafe { hook.attach() };
    }
    out
}

/// # Safety
/// 须由对应原函数入口调用; 所有参数原样转发.
unsafe extern "C" fn hk_opted_in_mask(p_this: *mut c_void, app_id: u32) -> i64 {
    let effective = remap_opted_in_app_id(app_id);
    if effective != app_id {
        emit_log(&format!("onlinefix_opted_in {app_id} -> {effective}"));
    }
    call_opted_in_mask_original(p_this, effective)
}

unsafe fn call_opted_in_mask_original(p_this: *mut c_void, app_id: u32) -> i64 {
    let mut guard = OPTED_IN_HOOK.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(hook) = guard.as_mut() else {
        return 0;
    };
    let target = hook.target() as *const c_void;
    let detached = hook.detach().is_ok();
    // # Safety: target 是已验签原入口, 参数布局一致.
    let out = unsafe {
        let func: OptedInMaskFn = std::mem::transmute(target);
        func(p_this, app_id)
    };
    if detached {
        let _ = unsafe { hook.attach() };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_pattern_store_skips_all_hooks() {
        let report = try_install_onlinefix_hooks(&PatternStore::new());
        assert!(report.attached.is_empty());
        assert_eq!(report.skipped.len(), HOOK_SYMBOLS.len());
        assert!(!report.is_complete());
        assert!(report.summary_line().starts_with("onlinefix=attached=0"));
        assert!(!is_onlinefix_hook_ready());
    }
}
