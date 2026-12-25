//! manifest request code 的接收 hook 与共享 RecvPkt hook.

#![cfg_attr(not(feature = "download-request-code"), allow(dead_code))]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::Mutex;

use stt_hook::InlineHook;
use stt_metadata::PatternStore;

#[cfg(feature = "download-request-code")]
use crate::request_code::ManifestCodeResponseRewrite;
use crate::verified::resolve_verified_symbol;

const SYMBOL: &str = "RecvPkt";

/// 单帧上限: 8 字节头加 1024 命令前缀加 64 KiB 载荷, 与 net_send 共用.
pub(crate) const MAX_PACKET_SIZE: usize = 8 + 1024 + 65_536;

#[repr(C)]
struct NetPacket {
    connection: usize,
    data: *mut u8,
    size: u32,
}

const _: () = {
    assert!(std::mem::offset_of!(NetPacket, connection) == 0x00);
    assert!(std::mem::offset_of!(NetPacket, data) == 0x08);
    assert!(std::mem::offset_of!(NetPacket, size) == 0x10);
};

type RecvPacketFn = unsafe extern "C" fn(*mut c_void, *mut NetPacket) -> *mut c_void;

static TARGET: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ATTACHED: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static PRESENCE_ACTIVE: AtomicBool = AtomicBool::new(false);
static NET_ACTIVE: AtomicBool = AtomicBool::new(false);
static HOOK: Mutex<Option<InlineHook>> = Mutex::new(None);

pub(crate) fn is_attached() -> bool {
    ATTACHED.load(Ordering::SeqCst)
}

pub(crate) fn is_active() -> bool {
    is_attached() && ACTIVE.load(Ordering::SeqCst)
}

pub(crate) fn set_active(active: bool) {
    ACTIVE.store(active && is_attached(), Ordering::SeqCst);
}

/// 激活 presence 的入站 PersonaState 处理; RecvPkt 与 request-code 共用.
pub(crate) fn try_install_presence_consumer(patterns: &PatternStore) -> Result<(), String> {
    try_install(patterns)?;
    PRESENCE_ACTIVE.store(true, Ordering::SeqCst);
    Ok(())
}

/// 激活通用入站 consumer (stats/cloud/legacy 应答投递与改写).
pub(crate) fn try_install_net_consumer(patterns: &PatternStore) -> Result<(), String> {
    try_install(patterns)?;
    NET_ACTIVE.store(true, Ordering::SeqCst);
    Ok(())
}

pub(crate) fn try_install(patterns: &PatternStore) -> Result<(), String> {
    if is_attached() {
        return Ok(());
    }

    let target = resolve_verified_symbol(patterns, SYMBOL).map_err(|error| error.to_string())?;
    let mut slot = HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(hook) = slot.as_mut() {
        if !hook.is_installed() {
            // # Safety
            // 地址已按 SHA 和入口签名验证.
            unsafe { hook.attach() }
                .map_err(|error| format!("RecvPkt hook reattach 失败: {error}"))?;
        }
        ATTACHED.store(true, Ordering::SeqCst);
        return Ok(());
    }

    // # Safety
    // SHA, RVA 和入口签名已验证.
    let mut hook = unsafe { InlineHook::new(target, hk_recv_packet as *const c_void) }
        .map_err(|error| format!("RecvPkt hook 初始化失败: {error}"))?;
    TARGET.store(target, Ordering::SeqCst);
    // # Safety
    // target 和 detour ABI 已验证.
    if let Err(error) = unsafe { hook.attach() } {
        TARGET.store(std::ptr::null_mut(), Ordering::SeqCst);
        return Err(format!("RecvPkt hook attach 失败: {error}"));
    }
    *slot = Some(hook);
    ATTACHED.store(true, Ordering::SeqCst);
    Ok(())
}

/// # Safety
/// 由已验证 ABI 的入口调用, packet 布局已验证.
unsafe extern "C" fn hk_recv_packet(object: *mut c_void, packet: *mut NetPacket) -> *mut c_void {
    let target = TARGET.load(Ordering::SeqCst);
    if target.is_null() {
        return std::ptr::null_mut();
    }
    let Some(packet) = packet.as_mut() else {
        return call_original(target, object, packet);
    };
    let presence_active = PRESENCE_ACTIVE.load(Ordering::SeqCst);
    let net_active = NET_ACTIVE.load(Ordering::SeqCst);
    if (!is_active() && !presence_active && !net_active)
        || packet.data.is_null()
        || packet.size as usize > MAX_PACKET_SIZE
    {
        return call_original(target, object, packet);
    }

    if presence_active || net_active {
        // 借用当前 carrier packet 逐个投递缓存的入站包, 调完还原.
        for pending in crate::net_queue::drain() {
            let mut data = pending.packet;
            let Ok(size) = u32::try_from(data.len()) else {
                continue;
            };
            let _ = call_with_rewritten_packet(packet, &mut data, size, |packet| {
                call_original(target, object, packet)
            });
            if let Some(tag) = pending.log_tag {
                if tag == "presence_inject_delivered" {
                    crate::presence::log_inject_delivered(data.len());
                } else {
                    crate::ipc::hooks::emit_log(&format!("{tag} bytes={}", data.len()));
                }
            }
        }
    }

    if presence_active {
        let input = std::slice::from_raw_parts(packet.data.cast_const(), packet.size as usize);
        if let Some(mut rewritten) = crate::presence::rewrite_incoming_frame(input) {
            if let Ok(rewritten_size) = u32::try_from(rewritten.len()) {
                return call_with_rewritten_packet(
                    packet,
                    &mut rewritten,
                    rewritten_size,
                    |packet| call_original(target, object, packet),
                );
            }
            return call_original(target, object, packet);
        }
    }

    if net_active {
        let input = std::slice::from_raw_parts(packet.data.cast_const(), packet.size as usize);
        if let Some(mut rewritten) = crate::net_consumers::rewrite_incoming_frame(input) {
            if let Ok(rewritten_size) = u32::try_from(rewritten.len()) {
                return call_with_rewritten_packet(
                    packet,
                    &mut rewritten,
                    rewritten_size,
                    |packet| call_original(target, object, packet),
                );
            }
            return call_original(target, object, packet);
        }
    }

    if !is_active() {
        return call_original(target, object, packet);
    }
    #[cfg(feature = "download-request-code")]
    {
        let input = std::slice::from_raw_parts(packet.data.cast_const(), packet.size as usize);
        match crate::request_code::rewrite_manifest_code_runtime_response(2, input) {
            ManifestCodeResponseRewrite::Passthrough => call_original(target, object, packet),
            ManifestCodeResponseRewrite::Rewritten {
                packet: mut data, ..
            } => {
                let Ok(size) = u32::try_from(data.len()) else {
                    return call_original(target, object, packet);
                };
                call_with_rewritten_packet(packet, &mut data, size, |packet| {
                    call_original(target, object, packet)
                })
            }
        }
    }
    #[cfg(not(feature = "download-request-code"))]
    call_original(target, object, packet)
}

unsafe fn call_with_rewritten_packet(
    packet: &mut NetPacket,
    data: &mut [u8],
    size: u32,
    call: impl FnOnce(*mut NetPacket) -> *mut c_void,
) -> *mut c_void {
    let original_data = packet.data;
    let original_size = packet.size;
    packet.data = data.as_mut_ptr();
    packet.size = size;
    let result = call(packet);
    packet.data = original_data;
    packet.size = original_size;
    result
}

unsafe fn call_original(
    target: *mut c_void,
    object: *mut c_void,
    packet: *mut NetPacket,
) -> *mut c_void {
    call_original_while_unhooked(|| {
        let original: RecvPacketFn = std::mem::transmute(target);
        original(object, packet)
    })
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// call 只能调用原入口, 调用期间补丁已卸下.
unsafe fn call_original_while_unhooked(call: impl FnOnce() -> *mut c_void) -> Option<*mut c_void> {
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
        ACTIVE.store(false, Ordering::SeqCst);
        PRESENCE_ACTIVE.store(false, Ordering::SeqCst);
        NET_ACTIVE.store(false, Ordering::SeqCst);
        #[cfg(feature = "download-request-code")]
        crate::net_send::deactivate_consumer(crate::DownloadCapability::RequestCode);
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewritten_packet_is_visible_only_during_original_call() {
        let mut original = vec![1, 2, 3];
        let original_ptr = original.as_mut_ptr();
        let mut packet = NetPacket {
            connection: 7,
            data: original_ptr,
            size: original.len() as u32,
        };
        let mut rewritten = vec![4, 5, 6, 7];
        let rewritten_ptr = rewritten.as_mut_ptr();
        let marker = std::ptr::dangling_mut::<c_void>();

        let result = unsafe {
            call_with_rewritten_packet(&mut packet, &mut rewritten, 4, |current| {
                let current = &*current;
                assert_eq!(current.data, rewritten_ptr);
                assert_eq!(current.size, 4);
                marker
            })
        };

        assert_eq!(result, marker);
        assert_eq!(packet.data, original_ptr);
        assert_eq!(packet.size, 3);
    }
}
