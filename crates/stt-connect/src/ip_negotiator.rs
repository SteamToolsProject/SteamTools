//! 分布式 IP 协商: 候选 IP 生成, 探针超时, 冲突仲裁.

use std::collections::HashSet;
use std::net::Ipv4Addr;

use crate::node_id::NodeId;
use crate::wire::{ProbeRequest, ProbeResponse};

/// 探针等待时间 (毫秒).
pub const PROBE_TIMEOUT_MS: u64 = 500;
/// 心跳过期阈值 (毫秒).
pub const HEARTBEAT_EXPIRY_MS: i64 = 180_000;
/// 单个对端的冲突信息.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictInfo {
    pub node_id: NodeId,
    pub last_heartbeat_ms: i64,
    pub peer_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NegotiationState {
    Idle,
    Probing,
    Stable,
}

/// 协商动作, 由调用方转成网络发送.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NegotiationAction {
    BroadcastProbe(ProbeRequest),
    SendProbeResponse {
        target_peer: u64,
        response: ProbeResponse,
    },
    BroadcastAnnounce {
        ip: u32,
        node_id: NodeId,
    },
    SendForcedRelease {
        target_peer: u64,
        ip: u32,
        winner: NodeId,
    },
    Claimed {
        ip: u32,
        node_id: NodeId,
    },
}

#[derive(Debug)]
pub struct IpNegotiator {
    local_node_id: NodeId,
    base_ip: u32,
    subnet_mask: u32,
    state: NegotiationState,
    candidate_ip: u32,
    local_ip: u32,
    probe_offset: u32,
    probe_started_ms: Option<u64>,
    conflicts: Vec<ConflictInfo>,
    used_ips: HashSet<u32>,
}

impl IpNegotiator {
    pub fn new() -> Self {
        Self {
            local_node_id: NodeId::from_bytes([0u8; 32]),
            base_ip: 0,
            subnet_mask: 0,
            state: NegotiationState::Idle,
            candidate_ip: 0,
            local_ip: 0,
            probe_offset: 0,
            probe_started_ms: None,
            conflicts: Vec::new(),
            used_ips: HashSet::new(),
        }
    }

    pub fn initialize(
        &mut self,
        local_node_id: NodeId,
        _local_peer_id: u64,
        base_ip: u32,
        subnet_mask: u32,
    ) {
        self.local_node_id = local_node_id;
        self.base_ip = base_ip;
        self.subnet_mask = subnet_mask;
        self.reset();
    }

    pub fn reset(&mut self) {
        self.used_ips.clear();
        self.conflicts.clear();
        self.state = NegotiationState::Idle;
        self.candidate_ip = 0;
        self.local_ip = 0;
        self.probe_offset = 0;
        self.probe_started_ms = None;
    }

    pub fn state(&self) -> NegotiationState {
        self.state
    }

    pub fn local_ip(&self) -> u32 {
        self.local_ip
    }

    pub fn candidate_ip(&self) -> u32 {
        self.candidate_ip
    }

    pub fn local_node_id(&self) -> NodeId {
        self.local_node_id
    }

    pub fn mark_ip_used(&mut self, ip: u32) {
        self.used_ips.insert(ip);
    }

    pub fn mark_ip_unused(&mut self, ip: u32) {
        self.used_ips.remove(&ip);
    }

    /// 开始一轮协商, 返回第一个探测动作.
    pub fn start(&mut self, now_ms: u64) -> NegotiationAction {
        self.conflicts.clear();
        let candidate = self.generate_candidate(self.probe_offset);
        self.candidate_ip = self.find_next_available(candidate);
        self.state = NegotiationState::Probing;
        self.probe_started_ms = Some(now_ms);
        self.broadcast_probe()
    }

    /// 探针超时后判定: 抢占成功返回 Claimed, 失败则重新选偏移.
    pub fn check_timeout(&mut self, now_ms: u64) -> Option<NegotiationAction> {
        if self.state != NegotiationState::Probing {
            return None;
        }
        let started = self.probe_started_ms?;
        if now_ms.saturating_sub(started) < PROBE_TIMEOUT_MS {
            return None;
        }
        let can_claim = self.conflicts.drain(..).all(|conflict| {
            (now_ms as i64).saturating_sub(conflict.last_heartbeat_ms) >= HEARTBEAT_EXPIRY_MS
                || self.local_node_id.has_priority(&conflict.node_id)
        });
        if can_claim && !self.used_ips.contains(&self.candidate_ip) {
            let ip = self.candidate_ip;
            self.state = NegotiationState::Stable;
            self.local_ip = ip;
            self.probe_started_ms = None;
            return Some(NegotiationAction::Claimed {
                ip,
                node_id: self.local_node_id,
            });
        }
        self.probe_offset = self.probe_offset.wrapping_add(1);
        Some(self.start(now_ms))
    }

    pub fn handle_probe_request(
        &mut self,
        request: ProbeRequest,
        sender_peer: u64,
        now_ms: u64,
    ) -> Vec<NegotiationAction> {
        let requested_ip = request.ip;
        let should_respond = match self.state {
            NegotiationState::Stable => requested_ip == self.local_ip,
            NegotiationState::Probing => {
                if requested_ip == self.candidate_ip {
                    if self.local_node_id.has_priority(&request.node_id) {
                        true
                    } else {
                        self.probe_offset = self.probe_offset.wrapping_add(1);
                        return vec![self.start(now_ms)];
                    }
                } else {
                    false
                }
            }
            NegotiationState::Idle => false,
        };
        if !should_respond {
            return Vec::new();
        }
        vec![NegotiationAction::SendProbeResponse {
            target_peer: sender_peer,
            response: ProbeResponse {
                ip: requested_ip,
                node_id: self.local_node_id,
                last_heartbeat_ms: now_ms as i64,
            },
        }]
    }

    pub fn handle_probe_response(&mut self, response: ProbeResponse, sender_peer: u64) {
        if self.state != NegotiationState::Probing || response.ip != self.candidate_ip {
            return;
        }
        self.conflicts.push(ConflictInfo {
            node_id: response.node_id,
            last_heartbeat_ms: response.last_heartbeat_ms,
            peer_id: sender_peer,
        });
    }

    pub fn handle_address_announce(
        &mut self,
        announced_ip: u32,
        node_id: NodeId,
        peer_id: u64,
        now_ms: u64,
    ) -> Vec<NegotiationAction> {
        if announced_ip == self.local_ip && self.state == NegotiationState::Stable {
            if !self.local_node_id.has_priority(&node_id) {
                self.probe_offset = self.probe_offset.wrapping_add(1);
                return vec![self.start(now_ms)];
            }
            return vec![NegotiationAction::SendForcedRelease {
                target_peer: peer_id,
                ip: announced_ip,
                winner: self.local_node_id,
            }];
        }
        self.mark_ip_used(announced_ip);
        Vec::new()
    }

    pub fn handle_forced_release(
        &mut self,
        released_ip: u32,
        winner: NodeId,
        now_ms: u64,
    ) -> Vec<NegotiationAction> {
        let should_release = match self.state {
            NegotiationState::Stable => released_ip == self.local_ip,
            NegotiationState::Probing => released_ip == self.candidate_ip,
            NegotiationState::Idle => false,
        };
        if should_release && !self.local_node_id.has_priority(&winner) {
            self.probe_offset = self.probe_offset.wrapping_add(1);
            self.state = NegotiationState::Idle;
            return vec![self.start(now_ms)];
        }
        Vec::new()
    }

    pub fn announce_action(&self) -> Option<NegotiationAction> {
        (self.state == NegotiationState::Stable && self.local_ip != 0).then_some({
            NegotiationAction::BroadcastAnnounce {
                ip: self.local_ip,
                node_id: self.local_node_id,
            }
        })
    }

    fn broadcast_probe(&mut self) -> NegotiationAction {
        NegotiationAction::BroadcastProbe(ProbeRequest {
            ip: self.candidate_ip,
            node_id: self.local_node_id,
        })
    }

    fn generate_candidate(&self, offset: u32) -> u32 {
        let bytes = self.local_node_id.as_bytes();
        let mut hash = bytes[31] as u32 | ((bytes[30] as u32) << 8) | ((bytes[29] as u32) << 16);
        hash = (hash.wrapping_add(offset)) & 0x00FF_FFFF;
        let host_part = (hash % self.max_hosts()) + 1;
        (self.base_ip & self.subnet_mask) | host_part
    }

    fn max_hosts(&self) -> u32 {
        (!self.subnet_mask).saturating_sub(1).max(1)
    }

    fn find_next_available(&self, start_ip: u32) -> u32 {
        let max_hosts = self.max_hosts();
        let mut host_part = start_ip & !self.subnet_mask;
        if host_part == 0 || host_part > max_hosts {
            host_part = 1;
        }
        let mut candidate = (self.base_ip & self.subnet_mask) | host_part;
        let mut attempts = 0;
        while self.used_ips.contains(&candidate) && attempts < max_hosts {
            host_part = host_part.wrapping_add(1);
            if host_part > max_hosts {
                host_part = 1;
            }
            candidate = (self.base_ip & self.subnet_mask) | host_part;
            attempts += 1;
        }
        candidate
    }
}

impl Default for IpNegotiator {
    fn default() -> Self {
        Self::new()
    }
}

pub fn u32_to_ipv4(ip: u32) -> Ipv4Addr {
    Ipv4Addr::from(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(byte: u8) -> NodeId {
        NodeId::from_bytes([byte; 32])
    }

    #[test]
    fn start_probes_candidate_within_subnet() {
        let mut n = IpNegotiator::new();
        n.initialize(node(1), 1, 0x0A00_0000, 0xFF00_0000);
        let action = n.start(0);
        let NegotiationAction::BroadcastProbe(req) = action else {
            panic!("expect probe");
        };
        assert_eq!(req.ip & 0xFF00_0000, 0x0A00_0000);
        assert_eq!(n.state(), NegotiationState::Probing);
    }

    #[test]
    fn final_host_is_usable_and_a_full_subnet_is_not_claimed() {
        let mut n = IpNegotiator::new();
        n.initialize(node(0), 1, 0, 0xffff_fffc);
        n.mark_ip_used(1);
        n.start(0);
        assert_eq!(n.candidate_ip(), 2);
        n.mark_ip_used(2);
        n.check_timeout(PROBE_TIMEOUT_MS);
        assert_eq!(n.state(), NegotiationState::Probing);
        n.mark_ip_unused(1);
        n.start(1000);
        assert_eq!(n.candidate_ip(), 1);
    }

    #[test]
    fn claim_after_timeout_without_conflicts() {
        let mut n = IpNegotiator::new();
        n.initialize(node(1), 1, 0x0A00_0000, 0xFF00_0000);
        let _ = n.start(100);
        assert!(n.check_timeout(200).is_none());
        let action = n.check_timeout(700).unwrap();
        let NegotiationAction::Claimed { ip, .. } = action else {
            panic!("expect claimed");
        };
        assert_eq!(n.local_ip(), ip);
        assert_eq!(n.state(), NegotiationState::Stable);
    }

    #[test]
    fn loses_arbitration_when_higher_priority_responds() {
        let mut n = IpNegotiator::new();
        n.initialize(node(1), 1, 0x0A00_0000, 0xFF00_0000);
        let NegotiationAction::BroadcastProbe(req) = n.start(100) else {
            panic!("expect probe");
        };
        n.handle_probe_response(
            ProbeResponse {
                ip: req.ip,
                node_id: node(9),
                last_heartbeat_ms: 100,
            },
            99,
        );
        let action = n.check_timeout(700).unwrap();
        assert!(matches!(action, NegotiationAction::BroadcastProbe(_)));
        assert_eq!(n.state(), NegotiationState::Probing);
    }

    #[test]
    fn forced_release_restarts_negotiation() {
        let mut n = IpNegotiator::new();
        n.initialize(node(1), 1, 0x0A00_0000, 0xFF00_0000);
        let _ = n.start(0);
        let _ = n.check_timeout(600).unwrap();
        let actions = n.handle_forced_release(n.local_ip(), node(9), 1000);
        assert_eq!(actions.len(), 1);
        assert_eq!(n.state(), NegotiationState::Probing);
    }
}
