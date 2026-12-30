//! TCP 转发模式的多路复用状态机: 只决定该发什么帧, 不碰 socket.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::multiplex::{
    decode_frame, encode_data, encode_disconnect, ConnectionId, Frame, PacketType,
};

/// 单帧数据上限, 与上游一致.
pub const TUNNEL_CHUNK_BYTES: usize = 1100;
/// 目标端口连接失败后的冷却时间 (毫秒).
pub const RECENT_FAIL_COOLDOWN_MS: u64 = 1000;
/// 目标尚未连上时最多缓存多少帧数据.
const MAX_PENDING_FRAMES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunnelRole {
    Host,
    Client,
}

/// 调用方需要执行的动作.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelAction {
    /// 通过 Steam 传输发送该帧字节.
    SendFrame(Vec<u8>),
    /// 写给本机已建立的本地连接 (访客侧是本地客户端, 房主侧是目标服务).
    DeliverLocal { id: ConnectionId, data: Vec<u8> },
    /// 房主侧新建到本地目标端口的连接.
    OpenTarget { id: ConnectionId },
    /// 关闭本地客户端连接.
    CloseLocal { id: ConnectionId },
    /// 关闭房主侧目标连接.
    CloseTarget { id: ConnectionId },
}

#[derive(Debug, Default)]
pub struct TunnelCore {
    role: Option<TunnelRole>,
    /// 本机监听器接受的客户端连接.
    local: HashSet<ConnectionId>,
    /// 房主侧为目标服务建立的连接.
    targets: HashSet<ConnectionId>,
    /// 房主侧等待目标连接建立期间缓存的数据.
    pending: HashMap<ConnectionId, VecDeque<Vec<u8>>>,
    /// 已回过一次 Disconnect 的未知连接, 避免重复回包.
    missing: HashSet<ConnectionId>,
    /// 最近连接目标失败的连接与时间.
    recent_fail: HashMap<ConnectionId, u64>,
}

impl TunnelCore {
    pub fn new(role: TunnelRole) -> Self {
        Self {
            role: Some(role),
            ..Self::default()
        }
    }

    pub fn role(&self) -> Option<TunnelRole> {
        self.role
    }

    pub fn is_local(&self, id: &ConnectionId) -> bool {
        self.local.contains(id)
    }

    pub fn is_target(&self, id: &ConnectionId) -> bool {
        self.targets.contains(id)
    }

    /// 本机监听器接受了一个客户端连接.
    pub fn on_local_connected(&mut self, id: ConnectionId) {
        self.local.insert(id);
        self.missing.remove(&id);
    }

    /// 本机客户端产生数据, 按 1100 字节切片后发帧.
    pub fn on_local_data(&mut self, id: ConnectionId, data: &[u8]) -> Vec<TunnelAction> {
        if !self.local.contains(&id) {
            return Vec::new();
        }
        self.chunk_data(&id, data)
    }

    /// 本机客户端关闭.
    pub fn on_local_closed(&mut self, id: ConnectionId) -> Vec<TunnelAction> {
        if !self.local.remove(&id) {
            return Vec::new();
        }
        vec![TunnelAction::SendFrame(encode_disconnect(&id))]
    }

    /// 房主侧目标连接建立成功, 冲刷之前缓存的数据.
    pub fn on_target_connected(&mut self, id: ConnectionId) -> Vec<TunnelAction> {
        self.targets.insert(id);
        self.recent_fail.remove(&id);
        let mut out = Vec::new();
        if let Some(queue) = self.pending.remove(&id) {
            for data in queue {
                out.push(TunnelAction::DeliverLocal { id, data });
            }
        }
        out
    }

    /// 房主侧目标连接失败, 回 Disconnect 并进入冷却.
    pub fn on_target_connect_failed(&mut self, id: ConnectionId, now_ms: u64) -> Vec<TunnelAction> {
        self.pending.remove(&id);
        self.recent_fail.insert(id, now_ms);
        vec![TunnelAction::SendFrame(encode_disconnect(&id))]
    }

    /// 房主侧目标连接关闭.
    pub fn on_target_closed(&mut self, id: ConnectionId) -> Vec<TunnelAction> {
        if !self.targets.remove(&id) {
            return Vec::new();
        }
        self.pending.remove(&id);
        vec![TunnelAction::SendFrame(encode_disconnect(&id))]
    }

    /// 房主侧目标连接产生数据, 发回对端.
    pub fn on_target_data(&mut self, id: ConnectionId, data: &[u8]) -> Vec<TunnelAction> {
        if !self.targets.contains(&id) {
            return Vec::new();
        }
        self.chunk_data(&id, data)
    }

    /// 收到对端的多路复用帧.
    pub fn on_remote_frame(&mut self, frame: Frame<'_>, now_ms: u64) -> Vec<TunnelAction> {
        let id = frame.id;
        match frame.kind {
            PacketType::Data => self.on_remote_data(id, frame.payload, now_ms),
            PacketType::Disconnect => self.on_remote_disconnect(id),
        }
    }

    /// 收到对端的原始帧字节.
    pub fn on_remote_bytes(&mut self, bytes: &[u8], now_ms: u64) -> Vec<TunnelAction> {
        match decode_frame(bytes) {
            Ok(frame) => self.on_remote_frame(frame, now_ms),
            Err(_) => Vec::new(),
        }
    }

    fn on_remote_data(
        &mut self,
        id: ConnectionId,
        payload: &[u8],
        now_ms: u64,
    ) -> Vec<TunnelAction> {
        match self.role {
            Some(TunnelRole::Host) => {
                if self.local.contains(&id) || self.targets.contains(&id) {
                    return vec![TunnelAction::DeliverLocal {
                        id,
                        data: payload.to_vec(),
                    }];
                }
                if let Some(t) = self.recent_fail.get(&id) {
                    if now_ms.saturating_sub(*t) < RECENT_FAIL_COOLDOWN_MS {
                        return Vec::new();
                    }
                    self.recent_fail.remove(&id);
                }
                let mut out = Vec::new();
                if !self.pending.contains_key(&id) {
                    out.push(TunnelAction::OpenTarget { id });
                }
                let queue = self.pending.entry(id).or_default();
                if queue.len() < MAX_PENDING_FRAMES {
                    queue.push_back(payload.to_vec());
                }
                out
            }
            Some(TunnelRole::Client) => {
                if self.local.contains(&id) {
                    self.missing.remove(&id);
                    vec![TunnelAction::DeliverLocal {
                        id,
                        data: payload.to_vec(),
                    }]
                } else if self.missing.insert(id) {
                    vec![TunnelAction::SendFrame(encode_disconnect(&id))]
                } else {
                    Vec::new()
                }
            }
            None => Vec::new(),
        }
    }

    /// 收到断开帧或成员离房时, 同步清理该连接的所有状态.
    pub fn on_remote_disconnect(&mut self, id: ConnectionId) -> Vec<TunnelAction> {
        let mut out = Vec::new();
        if self.local.remove(&id) {
            out.push(TunnelAction::CloseLocal { id });
        }
        if self.targets.remove(&id) {
            out.push(TunnelAction::CloseTarget { id });
        }
        self.missing.remove(&id);
        self.pending.remove(&id);
        self.recent_fail.remove(&id);
        out
    }

    fn chunk_data(&self, id: &ConnectionId, data: &[u8]) -> Vec<TunnelAction> {
        if data.is_empty() {
            return Vec::new();
        }
        data.chunks(TUNNEL_CHUNK_BYTES)
            .map(|chunk| TunnelAction::SendFrame(encode_data(id, chunk)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> ConnectionId {
        ConnectionId::parse(text).unwrap()
    }

    #[test]
    fn local_data_chunks_at_1100_bytes() {
        let mut core = TunnelCore::new(TunnelRole::Client);
        core.on_local_connected(id("abc123"));
        let actions = core.on_local_data(id("abc123"), &vec![7u8; TUNNEL_CHUNK_BYTES * 2 + 5]);
        assert_eq!(actions.len(), 3);
        let TunnelAction::SendFrame(first) = &actions[0] else {
            panic!("expect frame");
        };
        let frame = decode_frame(first).unwrap();
        assert_eq!(frame.payload.len(), TUNNEL_CHUNK_BYTES);
    }

    #[test]
    fn host_opens_target_once_and_queues_until_connected() {
        let mut core = TunnelCore::new(TunnelRole::Host);
        let cid = id("abc123");
        let actions = core.on_remote_bytes(&encode_data(&cid, b"hello"), 0);
        assert_eq!(actions, vec![TunnelAction::OpenTarget { id: cid }]);
        let actions = core.on_remote_bytes(&encode_data(&cid, b"world"), 0);
        assert!(actions.is_empty());
        let actions = core.on_target_connected(cid);
        assert_eq!(
            actions,
            vec![
                TunnelAction::DeliverLocal {
                    id: cid,
                    data: b"hello".to_vec()
                },
                TunnelAction::DeliverLocal {
                    id: cid,
                    data: b"world".to_vec()
                },
            ]
        );
        let actions = core.on_target_data(cid, b"reply");
        assert!(matches!(actions[0], TunnelAction::SendFrame(_)));
    }

    #[test]
    fn client_delivers_to_local_and_disconnects_unknown_once() {
        let mut core = TunnelCore::new(TunnelRole::Client);
        let known = id("abc123");
        let unknown = id("zzz999");
        core.on_local_connected(known);
        let actions = core.on_remote_bytes(&encode_data(&known, b"hi"), 0);
        assert_eq!(
            actions,
            vec![TunnelAction::DeliverLocal {
                id: known,
                data: b"hi".to_vec()
            }]
        );
        let first = core.on_remote_bytes(&encode_data(&unknown, b"x"), 0);
        assert!(matches!(first[0], TunnelAction::SendFrame(_)));
        assert!(core
            .on_remote_bytes(&encode_data(&unknown, b"y"), 0)
            .is_empty());
    }

    #[test]
    fn remote_disconnect_closes_local_or_target() {
        let mut client = TunnelCore::new(TunnelRole::Client);
        let cid = id("abc123");
        client.on_local_connected(cid);
        let actions = client.on_remote_bytes(&encode_disconnect(&cid), 0);
        assert_eq!(actions, vec![TunnelAction::CloseLocal { id: cid }]);

        let mut host = TunnelCore::new(TunnelRole::Host);
        host.on_remote_bytes(&encode_data(&cid, b"x"), 0);
        host.on_target_connected(cid);
        let actions = host.on_remote_bytes(&encode_disconnect(&cid), 0);
        assert_eq!(actions, vec![TunnelAction::CloseTarget { id: cid }]);
    }

    #[test]
    fn failed_target_enters_cooldown() {
        let mut core = TunnelCore::new(TunnelRole::Host);
        let cid = id("abc123");
        core.on_remote_bytes(&encode_data(&cid, b"x"), 0);
        let actions = core.on_target_connect_failed(cid, 1000);
        assert!(matches!(actions[0], TunnelAction::SendFrame(_)));
        assert!(core
            .on_remote_bytes(&encode_data(&cid, b"y"), 1500)
            .is_empty());
        let actions = core.on_remote_bytes(&encode_data(&cid, b"z"), 2500);
        assert_eq!(actions, vec![TunnelAction::OpenTarget { id: cid }]);
    }
}
