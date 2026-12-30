//! 节点租约与心跳: 过期回收 + 包级冲突检测.

use std::collections::HashMap;

use crate::node_id::NodeId;
use crate::wire::Heartbeat;

pub const LEASE_EXPIRY_MS: i64 = 360_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInfo {
    pub node_id: NodeId,
    pub peer_id: u64,
    pub ip: u32,
    pub last_heartbeat_ms: i64,
    pub name: String,
    pub is_local: bool,
}

impl NodeInfo {
    pub fn is_lease_expired(&self, now_ms: i64) -> bool {
        now_ms - self.last_heartbeat_ms >= LEASE_EXPIRY_MS
    }
}

/// 包级冲突的仲裁结果: 输家 peer 需要被强制释放.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictResolution {
    pub loser_peer_id: u64,
    pub winner_node_id: NodeId,
}

#[derive(Debug, Default)]
pub struct HeartbeatManager {
    by_node: HashMap<NodeId, NodeInfo>,
    by_ip: HashMap<u32, NodeId>,
}

impl HeartbeatManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn handle_heartbeat(
        &mut self,
        heartbeat: &Heartbeat,
        peer_id: u64,
        peer_name: &str,
        now_ms: i64,
    ) {
        if let Some(node) = self.by_node.get_mut(&heartbeat.node_id) {
            node.last_heartbeat_ms = now_ms;
            return;
        }
        let info = NodeInfo {
            node_id: heartbeat.node_id,
            peer_id,
            ip: heartbeat.ip,
            last_heartbeat_ms: now_ms,
            name: peer_name.to_owned(),
            is_local: false,
        };
        self.by_ip.insert(info.ip, info.node_id);
        self.by_node.insert(info.node_id, info);
    }

    pub fn register_node(
        &mut self,
        node_id: NodeId,
        peer_id: u64,
        ip: u32,
        name: &str,
        now_ms: i64,
        is_local: bool,
    ) {
        let info = NodeInfo {
            node_id,
            peer_id,
            ip,
            last_heartbeat_ms: now_ms,
            name: name.to_owned(),
            is_local,
        };
        self.by_ip.insert(ip, node_id);
        self.by_node.insert(node_id, info);
    }

    pub fn unregister_node(&mut self, node_id: NodeId) {
        if let Some(info) = self.by_node.remove(&node_id) {
            self.by_ip.remove(&info.ip);
        }
    }

    /// 回收租约过期的远端节点, 返回 (node_id, ip).
    pub fn expire(&mut self, now_ms: i64) -> Vec<(NodeId, u32)> {
        let expired: Vec<NodeId> = self
            .by_node
            .iter()
            .filter(|(_, info)| !info.is_local && info.is_lease_expired(now_ms))
            .map(|(node, _)| *node)
            .collect();
        let mut out = Vec::with_capacity(expired.len());
        for node in expired {
            if let Some(info) = self.by_node.remove(&node) {
                self.by_ip.remove(&info.ip);
                out.push((node, info.ip));
            }
        }
        out
    }

    pub fn find_node_by_ip(&self, ip: u32) -> Option<NodeId> {
        self.by_ip.get(&ip).copied()
    }

    pub fn nodes(&self) -> impl Iterator<Item = &NodeInfo> {
        self.by_node.values()
    }

    /// 同一 IP 出现不同节点时的包级仲裁.
    pub fn detect_conflict(
        &mut self,
        source_ip: u32,
        sender_node: NodeId,
    ) -> Option<ConflictResolution> {
        let existing = self.by_ip.get(&source_ip).copied()?;
        if existing == sender_node {
            return None;
        }
        if existing.has_priority(&sender_node) {
            let loser = self.by_node.get(&sender_node)?.peer_id;
            return Some(ConflictResolution {
                loser_peer_id: loser,
                winner_node_id: existing,
            });
        }
        let loser_peer_id = self.by_node.get(&existing)?.peer_id;
        self.by_ip.insert(source_ip, sender_node);
        Some(ConflictResolution {
            loser_peer_id,
            winner_node_id: sender_node,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(byte: u8) -> NodeId {
        NodeId::from_bytes([byte; 32])
    }

    #[test]
    fn heartbeat_refreshes_existing_node() {
        let mut hb = HeartbeatManager::new();
        let payload = Heartbeat {
            ip: 0x0A00_0001,
            node_id: node(1),
            timestamp_ms: 0,
        };
        hb.handle_heartbeat(&payload, 10, "a", 100);
        hb.handle_heartbeat(&payload, 10, "a", 500);
        let entries: Vec<_> = hb.nodes().collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].last_heartbeat_ms, 500);
    }

    #[test]
    fn expire_removes_only_remote_nodes() {
        let mut hb = HeartbeatManager::new();
        hb.register_node(node(1), 1, 0x0A00_0001, "local", 0, true);
        hb.register_node(node(2), 2, 0x0A00_0002, "remote", 0, false);
        let expired = hb.expire(LEASE_EXPIRY_MS + 1);
        assert_eq!(expired, vec![(node(2), 0x0A00_0002)]);
        assert!(hb.find_node_by_ip(0x0A00_0001).is_some());
        assert!(hb.find_node_by_ip(0x0A00_0002).is_none());
    }

    #[test]
    fn conflict_keeps_higher_priority_node() {
        let mut hb = HeartbeatManager::new();
        hb.register_node(node(1), 11, 0x0A00_0001, "low", 0, false);
        hb.register_node(node(9), 99, 0x0A00_0009, "high", 0, false);
        let resolution = hb.detect_conflict(0x0A00_0001, node(9)).unwrap();
        assert_eq!(resolution.winner_node_id, node(9));
        assert_eq!(resolution.loser_peer_id, 11);
        assert_eq!(hb.find_node_by_ip(0x0A00_0001), Some(node(9)));
    }
}
