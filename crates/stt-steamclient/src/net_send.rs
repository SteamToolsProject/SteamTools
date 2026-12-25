//! 多个 consumer 共用的发送 hook.

#![cfg_attr(
    not(any(feature = "download-token", feature = "download-request-code")),
    allow(dead_code)
)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::Mutex;

use stt_hook::InlineHook;
use stt_metadata::PatternStore;

use crate::verified::resolve_verified_symbol;
use crate::{DownloadCapability, DownloadCapabilityStatus, DownloadKitReport};

const SYMBOL: &str = "BBuildAndAsyncSendFrame";
/// 单帧上限: 8 字节头加 1024 命令前缀加 64 KiB 载荷.
const MAX_PACKET_SIZE: usize = 8 + 1024 + 65_536;

type BuildAndSendFrameFn = unsafe extern "C" fn(*mut c_void, u8, *mut u8, u32) -> u8;

static TARGET: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ATTACHED: AtomicBool = AtomicBool::new(false);
static TOKEN_ACTIVE: AtomicBool = AtomicBool::new(false);
static REQUEST_CODE_ACTIVE: AtomicBool = AtomicBool::new(false);
static PRESENCE_ACTIVE: AtomicBool = AtomicBool::new(false);
static NET_ACTIVE: AtomicBool = AtomicBool::new(false);
static HOOK: Mutex<Option<InlineHook>> = Mutex::new(None);

pub(crate) fn is_consumer_attached(capability: DownloadCapability) -> bool {
    ATTACHED.load(Ordering::SeqCst) && consumer_active(capability).load(Ordering::SeqCst)
}

pub(crate) fn is_presence_attached() -> bool {
    ATTACHED.load(Ordering::SeqCst) && PRESENCE_ACTIVE.load(Ordering::SeqCst)
}

pub(crate) fn is_net_attached() -> bool {
    ATTACHED.load(Ordering::SeqCst) && NET_ACTIVE.load(Ordering::SeqCst)
}

/// 安装/激活 presence 出站改写 consumer; 与 token/request_code 共用同一 hook.
pub(crate) fn try_install_presence_consumer(patterns: &PatternStore) -> Result<(), String> {
    install_shared_consumer(patterns, &PRESENCE_ACTIVE)
}

/// 安装/激活通用出站 consumer (stats/cloud/legacy).
pub(crate) fn try_install_net_consumer(patterns: &PatternStore) -> Result<(), String> {
    install_shared_consumer(patterns, &NET_ACTIVE)
}

fn install_shared_consumer(
    patterns: &PatternStore,
    active: &'static AtomicBool,
) -> Result<(), String> {
    let mut slot = HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(hook) = slot.as_mut() {
        if !hook.is_installed() {
            // # Safety
            // 地址此前已按 SHA 和入口签名验证过.
            unsafe { hook.attach() }
                .map_err(|error| format!("send hook reattach failed: {error}"))?;
        }
        ATTACHED.store(true, Ordering::SeqCst);
        active.store(true, Ordering::SeqCst);
        return Ok(());
    }
    let target = resolve_verified_symbol(patterns, SYMBOL).map_err(|error| error.to_string())?;
    // # Safety
    // SHA, RVA 和入口签名已验证.
    let mut hook = unsafe { InlineHook::new(target, hk_send_frame as *const c_void) }
        .map_err(|error| format!("send hook init failed: {error}"))?;
    TARGET.store(target, Ordering::SeqCst);
    // # Safety
    // target 和 detour ABI 已验证.
    if let Err(error) = unsafe { hook.attach() } {
        TARGET.store(std::ptr::null_mut(), Ordering::SeqCst);
        return Err(format!("send hook attach failed: {error}"));
    }
    *slot = Some(hook);
    ATTACHED.store(true, Ordering::SeqCst);
    active.store(true, Ordering::SeqCst);
    Ok(())
}

#[cfg(feature = "download-request-code")]
pub(crate) fn deactivate_consumer(capability: DownloadCapability) {
    consumer_active(capability).store(false, Ordering::SeqCst);
}

/// 已有 hook 时只激活 consumer, 不再验入口签名.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SharedSendInstallAction {
    AlreadyActive,
    SkipNotLogicOnly,
    /// hook 已存在, 只打开本 consumer.
    ActivateExisting,
    InstallFresh,
}

pub(crate) fn decide_shared_send_action(
    already_active: bool,
    status: DownloadCapabilityStatus,
    hook_slot_occupied: bool,
) -> SharedSendInstallAction {
    if already_active {
        return SharedSendInstallAction::AlreadyActive;
    }
    if status != DownloadCapabilityStatus::LogicOnly {
        return SharedSendInstallAction::SkipNotLogicOnly;
    }
    if hook_slot_occupied {
        SharedSendInstallAction::ActivateExisting
    } else {
        SharedSendInstallAction::InstallFresh
    }
}

pub(crate) fn try_install_consumer(
    report: &mut DownloadKitReport,
    patterns: &PatternStore,
    capability_kind: DownloadCapability,
    label: &str,
) {
    let Some(capability) = report
        .capabilities
        .iter_mut()
        .find(|item| item.capability == capability_kind)
    else {
        return;
    };

    let already_active = is_consumer_attached(capability_kind);
    // 先看 hook 是否已被另一 consumer 装上, 已 patch 的入口不能再验签名.
    let hook_occupied = {
        let slot = HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.is_some()
    };
    match decide_shared_send_action(already_active, capability.status, hook_occupied) {
        SharedSendInstallAction::AlreadyActive => {
            capability.status = DownloadCapabilityStatus::HooksAttached;
            capability.detail = Some(format!("{label} hook 已挂上"));
            return;
        }
        SharedSendInstallAction::SkipNotLogicOnly => return,
        SharedSendInstallAction::ActivateExisting => {
            let mut slot = HOOK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(hook) = slot.as_mut() {
                if !hook.is_installed() {
                    if let Err(error) = unsafe { hook.attach() } {
                        capability.detail = Some(format!("{label} hook reattach 失败: {error}"));
                        return;
                    }
                }
            } else {
                // 锁后发现 hook 没了, 本轮跳过等下一轮.
                capability.detail = Some(format!("{label} shared hook vanished; wait rearm"));
                return;
            }
            ATTACHED.store(true, Ordering::SeqCst);
            consumer_active(capability_kind).store(true, Ordering::SeqCst);
            capability.status = DownloadCapabilityStatus::HooksAttached;
            capability.detail = Some(format!("{label} hook 已挂上 (shared send)"));
            return;
        }
        SharedSendInstallAction::InstallFresh => {}
    }

    let target = match resolve_verified_symbol(patterns, SYMBOL) {
        Ok(target) => target,
        Err(error) => {
            capability.detail = Some(error.to_string());
            return;
        }
    };
    let mut slot = HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // 锁内再确认一次, 另一线程可能刚装完.
    if let Some(hook) = slot.as_mut() {
        if !hook.is_installed() {
            if let Err(error) = unsafe { hook.attach() } {
                capability.detail = Some(format!("{label} hook reattach 失败: {error}"));
                return;
            }
        }
        ATTACHED.store(true, Ordering::SeqCst);
        consumer_active(capability_kind).store(true, Ordering::SeqCst);
        capability.status = DownloadCapabilityStatus::HooksAttached;
        capability.detail = Some(format!("{label} hook 已挂上 (shared send)"));
        return;
    }

    // # Safety
    // SHA, RVA 和入口签名已验证.
    let mut hook = match unsafe { InlineHook::new(target, hk_send_frame as *const c_void) } {
        Ok(hook) => hook,
        Err(error) => {
            capability.detail = Some(format!("{label} hook 初始化失败: {error}"));
            return;
        }
    };
    TARGET.store(target, Ordering::SeqCst);
    if let Err(error) = unsafe { hook.attach() } {
        TARGET.store(std::ptr::null_mut(), Ordering::SeqCst);
        capability.detail = Some(format!("{label} hook attach 失败: {error}"));
        return;
    }
    *slot = Some(hook);
    ATTACHED.store(true, Ordering::SeqCst);
    consumer_active(capability_kind).store(true, Ordering::SeqCst);
    capability.status = DownloadCapabilityStatus::HooksAttached;
    capability.detail = Some(format!("{label} hook 已挂上"));
}

fn consumer_active(capability: DownloadCapability) -> &'static AtomicBool {
    match capability {
        DownloadCapability::AccessToken => &TOKEN_ACTIVE,
        DownloadCapability::RequestCode => &REQUEST_CODE_ACTIVE,
        DownloadCapability::ManifestOverride | DownloadCapability::DepotKey => {
            unreachable!("non-NetPacket capability")
        }
    }
}

/// # Safety
/// 由已验证 ABI 的入口调用, 指针沿用原函数契约.
unsafe extern "C" fn hk_send_frame(
    object: *mut c_void,
    opcode: u8,
    data: *mut u8,
    size: u32,
) -> u8 {
    let target = TARGET.load(Ordering::SeqCst);
    if target.is_null() {
        return 0;
    }

    if NET_ACTIVE.load(Ordering::SeqCst) && !data.is_null() && size as usize <= MAX_PACKET_SIZE {
        let packet = std::slice::from_raw_parts(data.cast_const(), size as usize);
        match crate::net_consumers::rewrite_send_frame(u32::from(opcode), packet) {
            crate::net_consumers::SendRewrite::Passthrough => {}
            crate::net_consumers::SendRewrite::Replace(mut rewritten) => {
                if let Ok(rewritten_size) = u32::try_from(rewritten.len()) {
                    return call_original(
                        target,
                        object,
                        opcode,
                        rewritten.as_mut_ptr(),
                        rewritten_size,
                    );
                }
            }
            crate::net_consumers::SendRewrite::Suppress => return 1,
        }
    }

    if PRESENCE_ACTIVE.load(Ordering::SeqCst) && !data.is_null() && size as usize <= MAX_PACKET_SIZE
    {
        let packet = std::slice::from_raw_parts(data.cast_const(), size as usize);
        if let crate::presence::PresenceRewrite::Rewritten {
            packet: mut rewritten,
            ..
        } = crate::presence::rewrite_presence_frame(u32::from(opcode), packet)
        {
            if let Ok(rewritten_size) = u32::try_from(rewritten.len()) {
                return call_original(
                    target,
                    object,
                    opcode,
                    rewritten.as_mut_ptr(),
                    rewritten_size,
                );
            }
        }
    }

    #[cfg(feature = "download-request-code")]
    if REQUEST_CODE_ACTIVE.load(Ordering::SeqCst)
        && !data.is_null()
        && size as usize <= MAX_PACKET_SIZE
    {
        let packet = std::slice::from_raw_parts(data.cast_const(), size as usize);
        crate::request_code::submit_manifest_code_frame(u32::from(opcode), packet);
    }

    #[cfg(feature = "download-token")]
    let rewrite = if TOKEN_ACTIVE.load(Ordering::SeqCst) {
        crate::token::record_access_token_call();
        if data.is_null() || size as usize > MAX_PACKET_SIZE {
            crate::token::AccessTokenRewrite::Passthrough
        } else {
            let packet = std::slice::from_raw_parts(data.cast_const(), size as usize);
            crate::token::rewrite_access_token_snapshot_frame(u32::from(opcode), packet)
        }
    } else {
        crate::token::AccessTokenRewrite::Passthrough
    };

    #[cfg(not(feature = "download-token"))]
    let rewrite = ();

    call_rewritten_or_original(target, object, opcode, data, size, rewrite)
}

#[cfg(feature = "download-token")]
unsafe fn call_rewritten_or_original(
    target: *mut c_void,
    object: *mut c_void,
    opcode: u8,
    data: *mut u8,
    size: u32,
    rewrite: crate::token::AccessTokenRewrite,
) -> u8 {
    match rewrite {
        crate::token::AccessTokenRewrite::Passthrough => {
            call_original(target, object, opcode, data, size)
        }
        crate::token::AccessTokenRewrite::Rewritten {
            mut packet,
            patched_apps,
        } => {
            let Ok(rewritten_size) = u32::try_from(packet.len()) else {
                return call_original(target, object, opcode, data, size);
            };
            crate::token::record_access_token_patch(patched_apps);
            call_original(target, object, opcode, packet.as_mut_ptr(), rewritten_size)
        }
    }
}

#[cfg(not(feature = "download-token"))]
unsafe fn call_rewritten_or_original(
    target: *mut c_void,
    object: *mut c_void,
    opcode: u8,
    data: *mut u8,
    size: u32,
    _rewrite: (),
) -> u8 {
    call_original(target, object, opcode, data, size)
}

unsafe fn call_original(
    target: *mut c_void,
    object: *mut c_void,
    opcode: u8,
    data: *mut u8,
    size: u32,
) -> u8 {
    call_original_while_unhooked(|| {
        let original: BuildAndSendFrameFn = std::mem::transmute(target);
        original(object, opcode, data, size)
    })
    .unwrap_or(0)
}

/// # Safety
/// call 只能调用原入口, 调用期间补丁已卸下.
unsafe fn call_original_while_unhooked(call: impl FnOnce() -> u8) -> Option<u8> {
    let mut slot = HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let hook = slot.as_mut()?;
    if hook.detach().is_err() {
        return None;
    }
    let result = call();
    if hook.attach().is_err() {
        ATTACHED.store(false, Ordering::SeqCst);
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_consumer_activates_existing_shared_hook_without_resignature() {
        // hook 已存在时只激活, 不能再验已 patch 的入口.
        assert_eq!(
            decide_shared_send_action(false, DownloadCapabilityStatus::LogicOnly, true),
            SharedSendInstallAction::ActivateExisting
        );
    }

    #[test]
    fn first_consumer_installs_fresh_when_hook_empty() {
        assert_eq!(
            decide_shared_send_action(false, DownloadCapabilityStatus::LogicOnly, false),
            SharedSendInstallAction::InstallFresh
        );
    }

    #[test]
    fn already_active_is_noop() {
        assert_eq!(
            decide_shared_send_action(true, DownloadCapabilityStatus::LogicOnly, true),
            SharedSendInstallAction::AlreadyActive
        );
    }

    #[test]
    fn non_logic_only_is_skipped_even_if_hook_exists() {
        assert_eq!(
            decide_shared_send_action(false, DownloadCapabilityStatus::DataMissing, true),
            SharedSendInstallAction::SkipNotLogicOnly
        );
        assert_eq!(
            decide_shared_send_action(false, DownloadCapabilityStatus::ToolDisabled, false),
            SharedSendInstallAction::SkipNotLogicOnly
        );
    }
}
