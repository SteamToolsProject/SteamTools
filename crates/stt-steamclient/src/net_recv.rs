//! manifest request code 的接收 hook 与共享 RecvPkt hook.

#![cfg_attr(not(feature = "download-request-code"), allow(dead_code))]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering};
use std::sync::Mutex;

use stt_hook::InlineHook;
use stt_metadata::PatternStore;

#[cfg(feature = "download-request-code")]
use crate::request_code::ManifestCodeResponseRewrite;
use crate::verified::resolve_verified_symbol;

const SYMBOL: &str = "RecvPkt";

/// 单帧上限: 8 字节头加 1024 命令前缀加 64 KiB 载荷, 与 net_send 共用.
pub(crate) const MAX_PACKET_SIZE: usize = 8 + 1024 + 65_536;

/// 旧版 CNetPacket: connection +0x00, data +0x08, size +0x10.
const LEGACY_DATA_OFFSET: usize = 0x08;
const LEGACY_SIZE_OFFSET: usize = 0x10;
/// 新版在 connection 后插入两个 u32 version stamp, 字段整体后移 8 字节.
const STAMPED_DATA_OFFSET: usize = 0x10;
const STAMPED_SIZE_OFFSET: usize = 0x18;

const LAYOUT_UNKNOWN: u8 = 0;
const LAYOUT_LEGACY: u8 = 1;
const LAYOUT_STAMPED: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PacketLayout {
    Legacy,
    Stamped,
}

impl PacketLayout {
    fn from_code(code: u8) -> Option<Self> {
        match code {
            LAYOUT_LEGACY => Some(Self::Legacy),
            LAYOUT_STAMPED => Some(Self::Stamped),
            _ => None,
        }
    }

    fn code(self) -> u8 {
        match self {
            Self::Legacy => LAYOUT_LEGACY,
            Self::Stamped => LAYOUT_STAMPED,
        }
    }

    fn data_offset(self) -> usize {
        match self {
            Self::Legacy => LEGACY_DATA_OFFSET,
            Self::Stamped => STAMPED_DATA_OFFSET,
        }
    }

    fn size_offset(self) -> usize {
        match self {
            Self::Legacy => LEGACY_SIZE_OFFSET,
            Self::Stamped => STAMPED_SIZE_OFFSET,
        }
    }

    /// # Safety
    /// `packet` 须指向有效 CNetPacket, 且布局与该对象匹配.
    unsafe fn read_data(self, packet: *mut c_void) -> *mut u8 {
        unsafe {
            std::ptr::read_unaligned((packet as *const u8).add(self.data_offset()) as *const *mut u8)
        }
    }

    /// # Safety
    /// `packet` 须指向有效 CNetPacket, 且布局与该对象匹配.
    unsafe fn read_size(self, packet: *mut c_void) -> u32 {
        unsafe {
            std::ptr::read_unaligned((packet as *const u8).add(self.size_offset()) as *const u32)
        }
    }

    /// # Safety
    /// `packet` 须指向有效且可写的 CNetPacket, 且布局与该对象匹配.
    unsafe fn write(self, packet: *mut c_void, data: *mut u8, size: u32) {
        unsafe {
            std::ptr::write_unaligned(
                (packet as *mut u8).add(self.data_offset()) as *mut *mut u8,
                data,
            );
            std::ptr::write_unaligned(
                (packet as *mut u8).add(self.size_offset()) as *mut u32,
                size,
            );
        }
    }
}

type RecvPacketFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;

static TARGET: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static PACKET_LAYOUT: AtomicU8 = AtomicU8::new(LAYOUT_UNKNOWN);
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

/// 首次遇到有效包时按内存形态判定布局: 新版放前面, 旧版 +0x10 是小整数不会被当成可读指针.
fn resolve_packet_layout(packet: *mut c_void) -> Option<PacketLayout> {
    if let Some(layout) = PacketLayout::from_code(PACKET_LAYOUT.load(Ordering::Relaxed)) {
        return Some(layout);
    }
    for layout in [PacketLayout::Stamped, PacketLayout::Legacy] {
        if packet_candidate_valid(packet, layout) {
            let _ = PACKET_LAYOUT.compare_exchange(
                LAYOUT_UNKNOWN,
                layout.code(),
                Ordering::SeqCst,
                Ordering::Relaxed,
            );
            return Some(layout);
        }
    }
    None
}

fn packet_candidate_valid(packet: *mut c_void, layout: PacketLayout) -> bool {
    // # Safety
    // packet 由原函数传入, 指向有效 CNetPacket.
    unsafe {
        let data = layout.read_data(packet);
        let size = layout.read_size(packet);
        if data.is_null() || size == 0 || size as usize > MAX_PACKET_SIZE {
            return false;
        }
        stt_platform::is_readable_range(data, size as usize)
    }
}

/// # Safety
/// 由已验证 ABI 的入口调用, packet 布局在运行时按版本自适应.
unsafe extern "C" fn hk_recv_packet(object: *mut c_void, packet: *mut c_void) -> *mut c_void {
    let target = TARGET.load(Ordering::SeqCst);
    if target.is_null() {
        return std::ptr::null_mut();
    }
    if packet.is_null() {
        return call_original(target, object, packet);
    }
    let Some(layout) = resolve_packet_layout(packet) else {
        return call_original(target, object, packet);
    };
    // # Safety
    // layout 已通过指针/长度校验, packet 非空.
    let (data, size) = unsafe { (layout.read_data(packet), layout.read_size(packet)) };
    let presence_active = PRESENCE_ACTIVE.load(Ordering::SeqCst);
    let net_active = NET_ACTIVE.load(Ordering::SeqCst);
    if (!is_active() && !presence_active && !net_active)
        || data.is_null()
        || size as usize > MAX_PACKET_SIZE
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
            let _ = call_with_rewritten_packet(packet, layout, &mut data, size, |packet| {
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
        let input = std::slice::from_raw_parts(data.cast_const(), size as usize);
        if let Some(mut rewritten) = crate::presence::rewrite_incoming_frame(input) {
            if let Ok(rewritten_size) = u32::try_from(rewritten.len()) {
                return call_with_rewritten_packet(
                    packet,
                    layout,
                    &mut rewritten,
                    rewritten_size,
                    |packet| call_original(target, object, packet),
                );
            }
            return call_original(target, object, packet);
        }
    }

    if net_active {
        let input = std::slice::from_raw_parts(data.cast_const(), size as usize);
        if let Some(mut rewritten) = crate::net_consumers::rewrite_incoming_frame(input) {
            if let Ok(rewritten_size) = u32::try_from(rewritten.len()) {
                return call_with_rewritten_packet(
                    packet,
                    layout,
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
        let input = std::slice::from_raw_parts(data.cast_const(), size as usize);
        match crate::request_code::rewrite_manifest_code_runtime_response(2, input) {
            ManifestCodeResponseRewrite::Passthrough => call_original(target, object, packet),
            ManifestCodeResponseRewrite::Rewritten {
                packet: mut data, ..
            } => {
                let Ok(size) = u32::try_from(data.len()) else {
                    return call_original(target, object, packet);
                };
                call_with_rewritten_packet(packet, layout, &mut data, size, |packet| {
                    call_original(target, object, packet)
                })
            }
        }
    }
    #[cfg(not(feature = "download-request-code"))]
    call_original(target, object, packet)
}

unsafe fn call_with_rewritten_packet(
    packet: *mut c_void,
    layout: PacketLayout,
    data: &mut [u8],
    size: u32,
    call: impl FnOnce(*mut c_void) -> *mut c_void,
) -> *mut c_void {
    // # Safety
    // packet 与 layout 匹配.
    let (original_data, original_size) =
        unsafe { (layout.read_data(packet), layout.read_size(packet)) };
    // # Safety
    // packet 可写, data 在调用期间有效.
    unsafe { layout.write(packet, data.as_mut_ptr(), size) };
    let result = call(packet);
    // # Safety
    // 还原原字段.
    unsafe { layout.write(packet, original_data, original_size) };
    result
}

unsafe fn call_original(
    target: *mut c_void,
    object: *mut c_void,
    packet: *mut c_void,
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
        for layout in [PacketLayout::Legacy, PacketLayout::Stamped] {
            let mut original = vec![1u8, 2, 3];
            let mut packet_buf = [0u8; 0x20];
            let packet = packet_buf.as_mut_ptr().cast::<c_void>();
            // # Safety: packet_buf 足够容纳两种布局字段.
            unsafe { layout.write(packet, original.as_mut_ptr(), original.len() as u32) };
            let mut rewritten = vec![4u8, 5, 6, 7];
            let rewritten_len = rewritten.len() as u32;
            let rewritten_ptr = rewritten.as_mut_ptr();
            let marker = std::ptr::dangling_mut::<c_void>();

            let result = unsafe {
                call_with_rewritten_packet(
                    packet,
                    layout,
                    &mut rewritten,
                    rewritten_len,
                    |current| {
                        assert_eq!(layout.read_data(current), rewritten_ptr);
                        assert_eq!(layout.read_size(current), rewritten_len);
                        marker
                    },
                )
            };

            assert_eq!(result, marker);
            // # Safety: packet_buf 仍有效.
            unsafe {
                assert_eq!(layout.read_data(packet), original.as_mut_ptr());
                assert_eq!(layout.read_size(packet), 3);
            }
        }
    }

    #[test]
    fn legacy_and_stamped_layouts_use_distinct_offsets() {
        assert_eq!(PacketLayout::Legacy.data_offset(), 0x08);
        assert_eq!(PacketLayout::Legacy.size_offset(), 0x10);
        assert_eq!(PacketLayout::Stamped.data_offset(), 0x10);
        assert_eq!(PacketLayout::Stamped.size_offset(), 0x18);
    }

    #[test]
    fn packet_candidate_detects_legacy_and_stamped_by_pointer_shape() {
        let data = [1u8, 2, 3];

        let mut legacy = [0u8; 0x28];
        legacy[0x08..0x10].copy_from_slice(&(data.as_ptr() as usize).to_le_bytes());
        legacy[0x10..0x14].copy_from_slice(&(data.len() as u32).to_le_bytes());
        let legacy_ptr = legacy.as_mut_ptr().cast::<c_void>();
        assert!(packet_candidate_valid(legacy_ptr, PacketLayout::Legacy));
        assert!(!packet_candidate_valid(legacy_ptr, PacketLayout::Stamped));

        let mut stamped = [0u8; 0x30];
        stamped[0x10..0x18].copy_from_slice(&(data.as_ptr() as usize).to_le_bytes());
        stamped[0x18..0x1C].copy_from_slice(&(data.len() as u32).to_le_bytes());
        let stamped_ptr = stamped.as_mut_ptr().cast::<c_void>();
        assert!(packet_candidate_valid(stamped_ptr, PacketLayout::Stamped));
        assert!(!packet_candidate_valid(stamped_ptr, PacketLayout::Legacy));
    }
}
