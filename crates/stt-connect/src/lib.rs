//! 内置联机的纯逻辑核心: 报文格式, 节点身份, IP 协商, 心跳, 多路复用.

mod error;
mod heartbeat;
mod ip_negotiator;
mod multiplex;
mod node_id;
mod room;
mod tunnel;
mod vpn;
mod wire;

pub use error::{ConnectError, Result};
pub use heartbeat::{ConflictResolution, HeartbeatManager, NodeInfo};
pub use ip_negotiator::{
    u32_to_ipv4, ConflictInfo, IpNegotiator, NegotiationAction, NegotiationState,
    HEARTBEAT_EXPIRY_MS, PROBE_TIMEOUT_MS,
};
pub use multiplex::{
    decode_frame, encode_data, encode_disconnect, ConnectionId, Frame, PacketType,
    CONNECTION_ID_LEN, HEADER_LEN,
};
pub use node_id::NodeId;
pub use room::{RoomEvent, RoomPhase, RoomState};
pub use tunnel::{
    TunnelAction, TunnelCore, TunnelRole, RECENT_FAIL_COOLDOWN_MS, TUNNEL_CHUNK_BYTES,
};
pub use vpn::{
    VpnAction, VpnCore, VpnRoute, VPN_BASE_IP, VPN_HEARTBEAT_INTERVAL_MS, VPN_MTU, VPN_SALT,
    VPN_SUBNET_MASK,
};
pub use wire::{
    decode_envelope, decode_payload, decode_route_entries, encode_envelope, encode_payload,
    encode_route_entries, AddressAnnounce, Envelope, ForcedRelease, Heartbeat, ProbeRequest,
    ProbeResponse, RouteEntry, VpnMessageType, VpnPacketWrapper, WirePayload, ADDRESS_ANNOUNCE_LEN,
    FORCED_RELEASE_LEN, HEARTBEAT_LEN, NODE_ID_SIZE, PROBE_REQUEST_LEN, PROBE_RESPONSE_LEN,
    ROUTE_ENTRY_LEN, VPN_HEADER_LEN, VPN_PACKET_WRAPPER_LEN,
};
