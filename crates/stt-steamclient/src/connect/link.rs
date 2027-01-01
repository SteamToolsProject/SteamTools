//! Steam 会话诊断. 只读取已建立的会话, 不发探测包.

use std::collections::HashMap;
use std::ffi::c_void;

use stt_config::ConnectLinkView;

use super::{NetIdentity, SteamApi};

const CONNECTED: i32 = 3;
const RELAYED: i32 = 16;
const LIMIT_EXCEEDED: i32 = 25;

// steamnetworkingtypes.h: SteamNetConnectionInfo_t. 地址和调试文本只作占位.
#[repr(C)]
pub(super) struct ConnectionInfo {
    identity: NetIdentity,
    user_data: i64,
    listen_socket: u32,
    address: [u8; 18],
    pad: u16,
    remote_pop: u32,
    relay_pop: u32,
    state: i32,
    end_reason: i32,
    end_debug: [u8; 128],
    description: [u8; 128],
    flags: i32,
    reserved: [u32; 63],
}

// SteamNetConnectionRealTimeStatus_t. 保留完整输出空间, 包括未展示的字段.
#[repr(C)]
#[derive(Default)]
pub(super) struct RealTimeStatus {
    state: i32,
    ping_ms: i32,
    quality_local: f32,
    quality_remote: f32,
    out_packets: f32,
    out_bytes: f32,
    in_packets: f32,
    in_bytes: f32,
    send_rate: i32,
    pending_unreliable: i32,
    pending_reliable: i32,
    sent_unacked: i32,
    queue_us: i64,
    max_jitter_us: i32,
    reserved: [u32; 15],
}

const _: () = {
    assert!(size_of::<ConnectionInfo>() == 696);
    assert!(std::mem::offset_of!(ConnectionInfo, flags) == 440);
    assert!(size_of::<RealTimeStatus>() == 120);
    assert!(std::mem::offset_of!(RealTimeStatus, queue_us) == 48);
};

pub(super) type SessionInfoFn = unsafe extern "C" fn(
    *mut c_void,
    *const NetIdentity,
    *mut ConnectionInfo,
    *mut RealTimeStatus,
) -> i32;

fn quality(value: f32) -> Option<u16> {
    (0.0..=1.0)
        .contains(&value)
        .then(|| (value * 1000.0).round() as u16)
}

fn sample(state: i32, flags: i32, status: &RealTimeStatus) -> ConnectLinkView {
    if state != CONNECTED || status.state != CONNECTED {
        return ConnectLinkView::default();
    }
    ConnectLinkView {
        relayed: Some(flags & RELAYED != 0),
        ping_ms: status.ping_ms.try_into().ok(),
        queue_ms: u64::try_from(status.queue_us)
            .ok()
            .and_then(|us| us.div_ceil(1000).try_into().ok()),
        quality_local: quality(status.quality_local),
        quality_remote: quality(status.quality_remote),
        limit_exceeded: 0,
    }
}

impl SteamApi {
    pub(super) fn session_link(&self, messages: *mut c_void, peer: u64) -> ConnectLinkView {
        let Some(query) = self.session_info.filter(|_| !messages.is_null()) else {
            return ConnectLinkView::default();
        };
        let mut identity = NetIdentity::zeroed();
        let mut status = RealTimeStatus::default();
        // # Safety
        // 运行时锁保证接口有效. info 只含数字和字节数组, 全零合法, 两个输出均由本栈帧持有.
        unsafe {
            let mut info: ConnectionInfo = std::mem::zeroed();
            (self.identity_set_steam_id)(&mut identity, peer);
            let state = query(messages, &identity, &mut info, &mut status);
            sample(state, info.flags, &status)
        }
    }
}

/// 发送路径只在拒发时更新计数. 成员列表刷新时再发布, 避免逐包推送快照.
#[derive(Default)]
pub(super) struct RoomLinks(HashMap<u64, ConnectLinkView>);

impl RoomLinks {
    pub(super) fn member(&mut self, local: u64, peer: u64) -> Option<ConnectLinkView> {
        (peer != local).then(|| *self.0.entry(peer).or_default())
    }

    pub(super) fn sent(&mut self, peer: u64, result: i32) {
        if result == LIMIT_EXCEEDED {
            if let Some(link) = self.0.get_mut(&peer) {
                link.limit_exceeded = link.limit_exceeded.saturating_add(1);
            }
        }
    }

    pub(super) fn refresh(&mut self, mut read: impl FnMut(u64) -> ConnectLinkView) {
        for (&peer, link) in &mut self.0 {
            *link = ConnectLinkView {
                limit_exceeded: link.limit_exceeded,
                ..read(peer)
            };
        }
    }

    pub(super) fn remove(&mut self, peer: u64) {
        self.0.remove(&peer);
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_sample_distinguishes_relay_queue_and_both_directions() {
        let mut status = RealTimeStatus {
            state: CONNECTED,
            ping_ms: 23,
            quality_local: 0.998,
            quality_remote: 0.97,
            queue_us: 1_300_001,
            ..Default::default()
        };
        let link = sample(CONNECTED, RELAYED | 8, &status);
        assert_eq!(link.relayed, Some(true));
        assert_eq!(link.ping_ms, Some(23));
        assert_eq!(link.queue_ms, Some(1301));
        assert_eq!(link.quality_local, Some(998));
        assert_eq!(link.quality_remote, Some(970));
        status.queue_us = 0;
        let direct = sample(CONNECTED, 8, &status);
        assert_eq!(direct.relayed, Some(false));
        assert_eq!(direct.queue_ms, Some(0));
    }

    #[test]
    fn missing_or_invalid_samples_never_report_healthy_values() {
        let mut status = RealTimeStatus {
            state: CONNECTED,
            ping_ms: -1,
            quality_local: f32::NAN,
            quality_remote: -1.0,
            queue_us: -1,
            ..Default::default()
        };
        let link = sample(CONNECTED, 0, &status);
        assert_eq!(link.ping_ms, None);
        assert_eq!(link.quality_local, None);
        assert_eq!(link.quality_remote, None);
        assert_eq!(link.queue_ms, None);
        assert_eq!(sample(0, RELAYED, &status), ConnectLinkView::default());
        status.state = 2;
        assert_eq!(sample(CONNECTED, 0, &status), ConnectLinkView::default());
    }

    #[test]
    fn rejection_counts_follow_current_peers_and_expired_samples_clear() {
        let mut links = RoomLinks::default();
        assert!(links.member(1, 1).is_none());
        links.member(1, 2);
        links.member(1, 3);
        links.sent(2, 1);
        links.sent(2, 3);
        links.sent(2, LIMIT_EXCEEDED);
        links.sent(4, LIMIT_EXCEEDED);
        let mut calls = 0;
        links.refresh(|_| {
            calls += 1;
            ConnectLinkView {
                ping_ms: Some(25),
                ..Default::default()
            }
        });
        assert_eq!(calls, 2);
        assert_eq!(links.member(1, 2).unwrap().ping_ms, Some(25));
        assert_eq!(links.member(1, 3).unwrap().limit_exceeded, 0);
        links.refresh(|_| ConnectLinkView::default());
        let link = links.member(1, 2).unwrap();
        assert_eq!(link.limit_exceeded, 1);
        assert_eq!(link.ping_ms, None);
        links.remove(2);
        assert_eq!(links.member(1, 2).unwrap().limit_exceeded, 0);
        links.sent(3, LIMIT_EXCEEDED);
        links.clear();
        assert_eq!(links.member(1, 3).unwrap().limit_exceeded, 0);
    }
}
