//! TUN 组网的纯状态机: IP 协商, 路由表, 心跳, IP 包转发.

use std::collections::HashMap;

use crate::heartbeat::HeartbeatManager;
use crate::ip_negotiator::{IpNegotiator, NegotiationAction, NegotiationState};
use crate::node_id::NodeId;
use crate::wire::{
    decode_envelope, decode_payload, decode_route_entries, encode_envelope, encode_payload,
    encode_route_entries, AddressAnnounce, ForcedRelease, Heartbeat, ProbeRequest, ProbeResponse,
    RouteEntry, VpnMessageType, VpnPacketWrapper, VPN_PACKET_WRAPPER_LEN,
};

/// 节点身份盐, 与上游一致.
pub const VPN_SALT: &[u8] = b"ConnectTool_VPN_Salt_v1";
/// 默认虚拟网段 10.0.0.0/8.
pub const VPN_BASE_IP: u32 = 0x0A00_0000;
pub const VPN_SUBNET_MASK: u32 = 0xFF00_0000;
pub const VPN_MTU: u32 = 1400;
/// 心跳发送间隔 (毫秒).
pub const VPN_HEARTBEAT_INTERVAL_MS: u64 = 60_000;

const IPV4_MIN_HEADER: usize = 20;

/// 路由表展示项.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VpnRoute {
    pub ip: u32,
    pub steam_id: u64,
    pub node_id: NodeId,
    pub name: String,
    pub is_local: bool,
}

/// 核心层产出的待执行动作, 由传输层落实.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VpnAction {
    Send {
        peer: u64,
        data: Vec<u8>,
        reliable: bool,
    },
    Broadcast {
        data: Vec<u8>,
        reliable: bool,
    },
    WriteTun(Vec<u8>),
    ConfigureLocal {
        ip: u32,
    },
}

/// 纯逻辑 VPN 节点状态机.
pub struct VpnCore {
    local_steam_id: u64,
    local_name: String,
    local_node_id: NodeId,
    base_ip: u32,
    subnet_mask: u32,
    local_ip: u32,
    started: bool,
    negotiator: IpNegotiator,
    heartbeat: HeartbeatManager,
    routes: HashMap<u32, VpnRoute>,
    last_heartbeat_sent_ms: u64,
}

impl VpnCore {
    pub fn new(local_steam_id: u64, local_name: &str) -> Self {
        let local_node_id = NodeId::generate(local_steam_id, VPN_SALT);
        Self {
            local_steam_id,
            local_name: local_name.to_owned(),
            local_node_id,
            base_ip: VPN_BASE_IP,
            subnet_mask: VPN_SUBNET_MASK,
            local_ip: 0,
            started: false,
            negotiator: IpNegotiator::new(),
            heartbeat: HeartbeatManager::new(),
            routes: HashMap::new(),
            last_heartbeat_sent_ms: 0,
        }
    }

    pub fn start(&mut self, now_ms: u64) -> Vec<VpnAction> {
        self.local_ip = 0;
        self.started = true;
        self.routes.clear();
        self.heartbeat = HeartbeatManager::new();
        self.negotiator.reset();
        self.negotiator.initialize(
            self.local_node_id,
            self.local_steam_id,
            self.base_ip,
            self.subnet_mask,
        );
        self.last_heartbeat_sent_ms = now_ms;
        let action = self.negotiator.start(now_ms);
        self.convert_negotiation(vec![action])
    }

    pub fn reset(&mut self) {
        self.started = false;
        self.local_ip = 0;
        self.routes.clear();
        self.heartbeat = HeartbeatManager::new();
        self.negotiator.reset();
    }

    pub fn is_started(&self) -> bool {
        self.started
    }

    pub fn local_ip(&self) -> u32 {
        self.local_ip
    }

    pub fn state(&self) -> NegotiationState {
        self.negotiator.state()
    }

    pub fn local_node_id(&self) -> NodeId {
        self.local_node_id
    }

    /// 新成员加入: 已拿到 IP 时单播当前地址与路由表.
    pub fn add_peer(&mut self, peer_id: u64) -> Vec<VpnAction> {
        if peer_id == 0 || peer_id == self.local_steam_id || self.local_ip == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        if let Some(data) = payload_data(
            VpnMessageType::AddressAnnounce,
            &AddressAnnounce {
                ip: self.local_ip,
                node_id: self.local_node_id,
            },
        ) {
            out.push(VpnAction::Send {
                peer: peer_id,
                data,
                reliable: true,
            });
        }
        if let Some(data) = self.route_update_data() {
            out.push(VpnAction::Send {
                peer: peer_id,
                data,
                reliable: true,
            });
        }
        out
    }

    /// 成员离开: 清掉他的路由与租约.
    pub fn remove_peer(&mut self, peer_id: u64) {
        let ips: Vec<u32> = self
            .routes
            .iter()
            .filter(|(_, route)| route.steam_id == peer_id && !route.is_local)
            .map(|(ip, _)| *ip)
            .collect();
        for ip in ips {
            if let Some(route) = self.routes.remove(&ip) {
                self.heartbeat.unregister_node(route.node_id);
                self.negotiator.mark_ip_unused(ip);
            }
        }
    }

    pub fn routes(&self) -> Vec<VpnRoute> {
        let mut out: Vec<VpnRoute> = self.routes.values().cloned().collect();
        out.sort_by_key(|route| route.ip);
        out
    }

    /// 本机 TUN 读到一个 IP 包.
    pub fn on_tun_packet(&mut self, packet: &[u8]) -> Vec<VpnAction> {
        if !self.started || self.local_ip == 0 {
            return Vec::new();
        }
        let Some((source_ip, dest_ip)) = ipv4_addrs(packet) else {
            return Vec::new();
        };
        let wrapper = VpnPacketWrapper {
            node_id: self.local_node_id,
            source_ip,
        };
        let Ok(mut payload) = encode_payload(&wrapper) else {
            return Vec::new();
        };
        payload.extend_from_slice(packet);
        let Ok(data) = encode_envelope(VpnMessageType::IpPacket, &payload) else {
            return Vec::new();
        };
        if dest_ip == self.local_ip {
            return vec![VpnAction::WriteTun(packet.to_vec())];
        }
        if self.is_broadcast(dest_ip) {
            return vec![VpnAction::Broadcast {
                data,
                reliable: false,
            }];
        }
        match self.routes.get(&dest_ip) {
            Some(route) if route.is_local || route.steam_id == self.local_steam_id => {
                vec![VpnAction::WriteTun(packet.to_vec())]
            }
            Some(route) => vec![VpnAction::Send {
                peer: route.steam_id,
                data,
                reliable: false,
            }],
            None => Vec::new(),
        }
    }

    /// 收到某个成员经 Steam 发来的 VPN 报文.
    pub fn on_message(
        &mut self,
        sender: u64,
        sender_name: &str,
        data: &[u8],
        now_ms: u64,
    ) -> Vec<VpnAction> {
        if sender == 0 || sender == self.local_steam_id {
            return Vec::new();
        }
        let Ok(envelope) = decode_envelope(data) else {
            return Vec::new();
        };
        let payload = envelope.payload;
        let mut out = Vec::new();
        match envelope.kind {
            VpnMessageType::IpPacket => {
                if payload.len() <= VPN_PACKET_WRAPPER_LEN {
                    return out;
                }
                let Ok(wrapper) =
                    decode_payload::<VpnPacketWrapper>(&payload[..VPN_PACKET_WRAPPER_LEN])
                else {
                    return out;
                };
                let packet = &payload[VPN_PACKET_WRAPPER_LEN..];
                let Some((_, dest_ip)) = ipv4_addrs(packet) else {
                    return out;
                };
                let conflict_ip = if wrapper.source_ip != 0 {
                    wrapper.source_ip
                } else {
                    dest_ip
                };
                if let Some(conflict) = self.heartbeat.detect_conflict(conflict_ip, wrapper.node_id)
                {
                    if let Some(data) = payload_data(
                        VpnMessageType::ForcedRelease,
                        &ForcedRelease {
                            ip: conflict_ip,
                            winner_node_id: conflict.winner_node_id,
                        },
                    ) {
                        out.push(VpnAction::Send {
                            peer: conflict.loser_peer_id,
                            data,
                            reliable: true,
                        });
                    }
                }
                if dest_ip == self.local_ip || self.is_broadcast(dest_ip) {
                    out.push(VpnAction::WriteTun(packet.to_vec()));
                } else if let Some(route) = self.routes.get(&dest_ip) {
                    if !route.is_local && route.steam_id != sender {
                        if let Ok(data) = encode_envelope(VpnMessageType::IpPacket, payload) {
                            out.push(VpnAction::Send {
                                peer: route.steam_id,
                                data,
                                reliable: false,
                            });
                        }
                    }
                }
            }
            VpnMessageType::RouteUpdate => {
                for entry in decode_route_entries(payload) {
                    if entry.steam_id == self.local_steam_id
                        || self.routes.contains_key(&entry.ip)
                        || entry.steam_id == 0
                    {
                        continue;
                    }
                    if (entry.ip & self.subnet_mask) != (self.base_ip & self.subnet_mask) {
                        continue;
                    }
                    let node_id = NodeId::generate(entry.steam_id, VPN_SALT);
                    self.routes.insert(
                        entry.ip,
                        VpnRoute {
                            ip: entry.ip,
                            steam_id: entry.steam_id,
                            node_id,
                            name: String::new(),
                            is_local: false,
                        },
                    );
                }
            }
            VpnMessageType::ProbeRequest => {
                if let Ok(request) = decode_payload::<ProbeRequest>(payload) {
                    let actions = self
                        .negotiator
                        .handle_probe_request(request, sender, now_ms);
                    out.extend(self.convert_negotiation(actions));
                }
            }
            VpnMessageType::ProbeResponse => {
                if let Ok(response) = decode_payload::<ProbeResponse>(payload) {
                    self.negotiator.handle_probe_response(response, sender);
                }
            }
            VpnMessageType::AddressAnnounce => {
                if let Ok(announce) = decode_payload::<AddressAnnounce>(payload) {
                    let announced_ip = announce.ip;
                    let known = self.routes.contains_key(&announced_ip);
                    let actions = self.negotiator.handle_address_announce(
                        announced_ip,
                        announce.node_id,
                        sender,
                        now_ms,
                    );
                    out.extend(self.convert_negotiation(actions));
                    if announced_ip != self.local_ip {
                        self.update_route(
                            announced_ip,
                            sender,
                            announce.node_id,
                            sender_name,
                            false,
                        );
                    }
                    if !known && self.routes.contains_key(&announced_ip) {
                        if let Some(data) = self.route_update_data() {
                            out.push(VpnAction::Broadcast {
                                data,
                                reliable: true,
                            });
                        }
                    }
                }
            }
            VpnMessageType::ForcedRelease => {
                if let Ok(release) = decode_payload::<ForcedRelease>(payload) {
                    let previous = self.local_ip;
                    let actions = self.negotiator.handle_forced_release(
                        release.ip,
                        release.winner_node_id,
                        now_ms,
                    );
                    if previous != 0 && self.negotiator.state() != NegotiationState::Stable {
                        self.drop_route(previous);
                        self.local_ip = 0;
                    }
                    out.extend(self.convert_negotiation(actions));
                }
            }
            VpnMessageType::Heartbeat => {
                if let Ok(heartbeat) = decode_payload::<Heartbeat>(payload) {
                    self.heartbeat
                        .handle_heartbeat(&heartbeat, sender, sender_name, now_ms as i64);
                }
            }
            VpnMessageType::HeartbeatAck | VpnMessageType::SessionHello => {}
        }
        out
    }

    /// 周期推进: IP 探针超时, 心跳发送与租约回收.
    pub fn tick(&mut self, now_ms: u64) -> Vec<VpnAction> {
        if !self.started {
            return Vec::new();
        }
        let mut out = Vec::new();
        if self.negotiator.state() == NegotiationState::Probing {
            if let Some(action) = self.negotiator.check_timeout(now_ms) {
                match action {
                    NegotiationAction::Claimed { ip, .. } => {
                        self.local_ip = ip;
                        let name = self.local_name.clone();
                        self.update_route(ip, self.local_steam_id, self.local_node_id, &name, true);
                        self.heartbeat.register_node(
                            self.local_node_id,
                            self.local_steam_id,
                            ip,
                            &name,
                            now_ms as i64,
                            true,
                        );
                        self.last_heartbeat_sent_ms = now_ms;
                        out.push(VpnAction::ConfigureLocal { ip });
                        if let Some(data) = payload_data(
                            VpnMessageType::AddressAnnounce,
                            &AddressAnnounce {
                                ip,
                                node_id: self.local_node_id,
                            },
                        ) {
                            out.push(VpnAction::Broadcast {
                                data,
                                reliable: true,
                            });
                        }
                        if let Some(data) = self.route_update_data() {
                            out.push(VpnAction::Broadcast {
                                data,
                                reliable: true,
                            });
                        }
                    }
                    other => out.extend(self.convert_negotiation(vec![other])),
                }
            }
        }
        if self.local_ip != 0 {
            if now_ms.saturating_sub(self.last_heartbeat_sent_ms) >= VPN_HEARTBEAT_INTERVAL_MS {
                self.last_heartbeat_sent_ms = now_ms;
                if let Some(data) = payload_data(
                    VpnMessageType::Heartbeat,
                    &Heartbeat {
                        ip: self.local_ip,
                        node_id: self.local_node_id,
                        timestamp_ms: now_ms as i64,
                    },
                ) {
                    out.push(VpnAction::Broadcast {
                        data,
                        reliable: true,
                    });
                }
            }
            for (node_id, ip) in self.heartbeat.expire(now_ms as i64) {
                if self.routes.get(&ip).map(|route| route.node_id) == Some(node_id) {
                    self.routes.remove(&ip);
                }
                self.negotiator.mark_ip_unused(ip);
            }
        }
        out
    }

    fn convert_negotiation(&self, actions: Vec<NegotiationAction>) -> Vec<VpnAction> {
        let mut out = Vec::new();
        for action in actions {
            match action {
                NegotiationAction::BroadcastProbe(request) => {
                    if let Some(data) = payload_data(VpnMessageType::ProbeRequest, &request) {
                        out.push(VpnAction::Broadcast {
                            data,
                            reliable: true,
                        });
                    }
                }
                NegotiationAction::SendProbeResponse {
                    target_peer,
                    response,
                } => {
                    if let Some(data) = payload_data(VpnMessageType::ProbeResponse, &response) {
                        out.push(VpnAction::Send {
                            peer: target_peer,
                            data,
                            reliable: true,
                        });
                    }
                }
                NegotiationAction::BroadcastAnnounce { ip, node_id } => {
                    if let Some(data) = payload_data(
                        VpnMessageType::AddressAnnounce,
                        &AddressAnnounce { ip, node_id },
                    ) {
                        out.push(VpnAction::Broadcast {
                            data,
                            reliable: true,
                        });
                    }
                }
                NegotiationAction::SendForcedRelease {
                    target_peer,
                    ip,
                    winner,
                } => {
                    if let Some(data) = payload_data(
                        VpnMessageType::ForcedRelease,
                        &ForcedRelease {
                            ip,
                            winner_node_id: winner,
                        },
                    ) {
                        out.push(VpnAction::Send {
                            peer: target_peer,
                            data,
                            reliable: true,
                        });
                    }
                }
                NegotiationAction::Claimed { .. } => {}
            }
        }
        out
    }

    fn update_route(
        &mut self,
        ip: u32,
        steam_id: u64,
        node_id: NodeId,
        name: &str,
        is_local: bool,
    ) {
        let stale: Vec<u32> = self
            .routes
            .iter()
            .filter(|(existing_ip, route)| route.steam_id == steam_id && **existing_ip != ip)
            .map(|(existing_ip, _)| *existing_ip)
            .collect();
        for existing_ip in stale {
            self.routes.remove(&existing_ip);
        }
        self.routes.insert(
            ip,
            VpnRoute {
                ip,
                steam_id,
                node_id,
                name: name.to_owned(),
                is_local,
            },
        );
        self.negotiator.mark_ip_used(ip);
    }

    fn drop_route(&mut self, ip: u32) {
        if let Some(route) = self.routes.remove(&ip) {
            if route.is_local {
                self.heartbeat.unregister_node(route.node_id);
            }
            self.negotiator.mark_ip_unused(ip);
        }
    }

    fn route_update_data(&self) -> Option<Vec<u8>> {
        let entries: Vec<RouteEntry> = self
            .routes
            .values()
            .map(|route| RouteEntry {
                steam_id: route.steam_id,
                ip: route.ip,
            })
            .collect();
        let mut entries = entries;
        entries.sort_by_key(|entry| entry.ip);
        let payload = encode_route_entries(&entries);
        encode_envelope(VpnMessageType::RouteUpdate, &payload).ok()
    }

    fn is_broadcast(&self, ip: u32) -> bool {
        if ip == u32::MAX {
            return true;
        }
        let subnet_broadcast = (self.base_ip & self.subnet_mask) | !self.subnet_mask;
        if ip == subnet_broadcast {
            return true;
        }
        let first = (ip >> 24) & 0xFF;
        (224..=239).contains(&first)
    }
}

fn payload_data<T: crate::wire::WirePayload>(kind: VpnMessageType, value: &T) -> Option<Vec<u8>> {
    let payload = encode_payload(value).ok()?;
    encode_envelope(kind, &payload).ok()
}

fn ipv4_addrs(packet: &[u8]) -> Option<(u32, u32)> {
    if packet.len() < IPV4_MIN_HEADER || (packet[0] >> 4) != 4 {
        return None;
    }
    let source = u32::from_be_bytes([packet[12], packet[13], packet[14], packet[15]]);
    let dest = u32::from_be_bytes([packet[16], packet[17], packet[18], packet[19]]);
    Some((source, dest))
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};

    use super::*;
    use crate::wire::{decode_envelope, decode_route_entries, encode_route_entries};

    #[derive(Default)]
    struct SimNet {
        inbox: HashMap<u64, VecDeque<(u64, Vec<u8>)>>,
        configured: HashMap<u64, u32>,
        tun_writes: HashMap<u64, Vec<Vec<u8>>>,
    }

    impl SimNet {
        fn new(ids: &[u64]) -> Self {
            let mut net = Self::default();
            for &id in ids {
                net.inbox.entry(id).or_default();
            }
            net
        }

        fn dispatch(&mut self, from: u64, actions: Vec<VpnAction>) {
            for action in actions {
                match action {
                    VpnAction::Send { peer, data, .. } => {
                        if let Some(queue) = self.inbox.get_mut(&peer) {
                            queue.push_back((from, data));
                        }
                    }
                    VpnAction::Broadcast { data, .. } => {
                        for (&id, queue) in self.inbox.iter_mut() {
                            if id != from {
                                queue.push_back((from, data.clone()));
                            }
                        }
                    }
                    VpnAction::WriteTun(packet) => {
                        self.tun_writes.entry(from).or_default().push(packet);
                    }
                    VpnAction::ConfigureLocal { ip } => {
                        self.configured.insert(from, ip);
                    }
                }
            }
        }

        fn drain(&mut self, id: u64) -> Vec<(u64, Vec<u8>)> {
            self.inbox
                .get_mut(&id)
                .map(|queue| queue.drain(..).collect())
                .unwrap_or_default()
        }
    }

    fn ipv4_packet(source: u32, dest: u32) -> Vec<u8> {
        let mut packet = vec![0u8; 28];
        packet[0] = 0x45;
        packet[12..16].copy_from_slice(&source.to_be_bytes());
        packet[16..20].copy_from_slice(&dest.to_be_bytes());
        packet
    }

    fn negotiate_pair(now: u64) -> (VpnCore, VpnCore, SimNet) {
        let mut a = VpnCore::new(1001, "A");
        let mut b = VpnCore::new(2002, "B");
        let mut net = SimNet::new(&[1001, 2002]);
        net.dispatch(1001, a.start(now));
        net.dispatch(2002, b.start(now));
        for step in 1..=30u64 {
            let tick_now = now + step * 100;
            let incoming = net.drain(1001);
            for (sender, data) in incoming {
                net.dispatch(1001, a.on_message(sender, "B", &data, tick_now));
            }
            let incoming = net.drain(2002);
            for (sender, data) in incoming {
                net.dispatch(2002, b.on_message(sender, "A", &data, tick_now));
            }
            net.dispatch(1001, a.tick(tick_now));
            net.dispatch(2002, b.tick(tick_now));
        }
        (a, b, net)
    }

    #[test]
    fn pair_negotiates_distinct_ips_and_learns_routes() {
        let (a, b, net) = negotiate_pair(0);
        let a_ip = a.local_ip();
        let b_ip = b.local_ip();
        assert_ne!(a_ip, 0);
        assert_ne!(b_ip, 0);
        assert_ne!(a_ip, b_ip);
        assert_eq!(net.configured.get(&1001), Some(&a_ip));
        assert_eq!(net.configured.get(&2002), Some(&b_ip));
        assert_eq!((a_ip >> 24) & 0xFF, 10);

        let a_routes = a.routes();
        let b_route = a_routes
            .iter()
            .find(|route| route.steam_id == 2002)
            .unwrap();
        assert_eq!(b_route.ip, b_ip);
        assert!(!b_route.is_local);
        assert!(a_routes
            .iter()
            .any(|route| route.is_local && route.ip == a_ip));

        let b_routes = b.routes();
        let a_route = b_routes
            .iter()
            .find(|route| route.steam_id == 1001)
            .unwrap();
        assert_eq!(a_route.ip, a_ip);
        assert!(!a_route.is_local);
    }

    #[test]
    fn tun_packets_route_and_loop_back() {
        let (mut a, mut b, mut net) = negotiate_pair(0);
        let a_ip = a.local_ip();
        let b_ip = b.local_ip();
        let now = 5_000;

        let packet = ipv4_packet(a_ip, b_ip);
        let actions = a.on_tun_packet(&packet);
        assert!(matches!(
            actions.as_slice(),
            [VpnAction::Send {
                peer: 2002,
                reliable: false,
                ..
            }]
        ));
        net.dispatch(1001, actions);
        let incoming = net.drain(2002);
        assert_eq!(incoming.len(), 1);
        let actions = b.on_message(1001, "A", &incoming[0].1, now);
        assert_eq!(actions, vec![VpnAction::WriteTun(packet.clone())]);

        let actions = a.on_tun_packet(&ipv4_packet(a_ip, a_ip));
        assert_eq!(actions, vec![VpnAction::WriteTun(ipv4_packet(a_ip, a_ip))]);

        let broadcast = ipv4_packet(a_ip, (VPN_BASE_IP & VPN_SUBNET_MASK) | !VPN_SUBNET_MASK);
        let actions = a.on_tun_packet(&broadcast);
        assert!(matches!(
            actions.as_slice(),
            [VpnAction::Broadcast {
                reliable: false,
                ..
            }]
        ));

        let unknown = a.on_tun_packet(&ipv4_packet(a_ip, 0x0A12_3456));
        assert!(unknown.is_empty());
    }

    #[test]
    fn route_update_adds_unknown_peer_and_peer_leave_cleans_up() {
        let mut core = VpnCore::new(1001, "A");
        let _ = core.start(0);
        let entries = [
            RouteEntry {
                steam_id: 3003,
                ip: 0x0A00_0009,
            },
            RouteEntry {
                steam_id: 1001,
                ip: 0x0A00_000A,
            },
            RouteEntry {
                steam_id: 4004,
                ip: 0xC0A8_0005,
            },
        ];
        let payload = encode_route_entries(&entries);
        let message = encode_envelope(VpnMessageType::RouteUpdate, &payload).unwrap();
        let actions = core.on_message(3003, "C", &message, 1000);
        assert!(actions.is_empty());
        let routes = core.routes();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].ip, 0x0A00_0009);
        assert_eq!(routes[0].steam_id, 3003);
        assert_eq!(routes[0].node_id, NodeId::generate(3003, VPN_SALT));

        core.remove_peer(3003);
        assert!(core.routes().is_empty());
    }

    #[test]
    fn heartbeat_is_broadcast_every_interval() {
        let (mut a, _b, _net) = negotiate_pair(0);
        let claim_at = 500;
        let none = a.tick(claim_at + VPN_HEARTBEAT_INTERVAL_MS - 1);
        assert!(none.is_empty(), "unexpected actions: {none:?}");
        let actions = a.tick(claim_at + VPN_HEARTBEAT_INTERVAL_MS);
        let [VpnAction::Broadcast {
            data,
            reliable: true,
        }] = actions.as_slice()
        else {
            panic!("expect heartbeat broadcast, got {actions:?}");
        };
        let envelope = decode_envelope(data).unwrap();
        assert_eq!(envelope.kind, VpnMessageType::Heartbeat);
        let heartbeat = decode_payload::<Heartbeat>(envelope.payload).unwrap();
        assert_eq!(heartbeat.ip, a.local_ip());
        assert_eq!(heartbeat.node_id, a.local_node_id());
    }

    #[test]
    fn add_peer_after_stable_sends_address_and_routes() {
        let (mut a, _b, _net) = negotiate_pair(0);
        let actions = a.add_peer(5005);
        assert_eq!(actions.len(), 2);
        assert!(matches!(
            &actions[0],
            VpnAction::Send {
                peer: 5005,
                reliable: true,
                ..
            }
        ));
        assert_eq!(
            decode_envelope(match &actions[0] {
                VpnAction::Send { data, .. } => data,
                _ => unreachable!(),
            })
            .unwrap()
            .kind,
            VpnMessageType::AddressAnnounce
        );
        assert_eq!(
            decode_envelope(match &actions[1] {
                VpnAction::Send { data, .. } => data,
                _ => unreachable!(),
            })
            .unwrap()
            .kind,
            VpnMessageType::RouteUpdate
        );
        assert!(decode_route_entries(
            decode_envelope(match &actions[1] {
                VpnAction::Send { data, .. } => data,
                _ => unreachable!(),
            })
            .unwrap()
            .payload
        )
        .iter()
        .any(|entry| entry.steam_id == 1001));
    }
}
