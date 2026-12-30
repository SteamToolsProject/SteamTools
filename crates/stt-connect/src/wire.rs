//! 线上报文: 3 字节信封 + 固定布局负载 (布局与 1.5.x 兼容).

use crate::error::{ConnectError, Result};
use crate::node_id::NodeId;

pub const NODE_ID_SIZE: usize = 32;
/// 信封头: 1 字节类型 + 2 字节大端长度.
pub const VPN_HEADER_LEN: usize = 3;

/// VpnMessageType 的线上编号.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VpnMessageType {
    IpPacket = 1,
    RouteUpdate = 3,
    ProbeRequest = 10,
    ProbeResponse = 11,
    AddressAnnounce = 12,
    ForcedRelease = 13,
    Heartbeat = 14,
    HeartbeatAck = 15,
    SessionHello = 20,
}

impl VpnMessageType {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::IpPacket),
            3 => Some(Self::RouteUpdate),
            10 => Some(Self::ProbeRequest),
            11 => Some(Self::ProbeResponse),
            12 => Some(Self::AddressAnnounce),
            13 => Some(Self::ForcedRelease),
            14 => Some(Self::Heartbeat),
            15 => Some(Self::HeartbeatAck),
            20 => Some(Self::SessionHello),
            _ => None,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

/// 解码后的信封视图.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Envelope<'a> {
    pub kind: VpnMessageType,
    pub payload: &'a [u8],
}

/// 编码信封: 类型 + 长度 (大端) + 负载.
pub fn encode_envelope(kind: VpnMessageType, payload: &[u8]) -> Result<Vec<u8>> {
    let len = u16::try_from(payload.len()).map_err(|_| ConnectError::PayloadTooLarge)?;
    let mut out = Vec::with_capacity(VPN_HEADER_LEN + payload.len());
    out.push(kind.as_u8());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// 解一头; 负载长度不足或类型未知都报错.
pub fn decode_envelope(data: &[u8]) -> Result<Envelope<'_>> {
    if data.len() < VPN_HEADER_LEN {
        return Err(ConnectError::TruncatedHeader);
    }
    let kind = VpnMessageType::from_u8(data[0]).ok_or(ConnectError::UnknownMessageType)?;
    let len = u16::from_be_bytes([data[1], data[2]]) as usize;
    if data.len() < VPN_HEADER_LEN + len {
        return Err(ConnectError::TruncatedPayload);
    }
    Ok(Envelope {
        kind,
        payload: &data[VPN_HEADER_LEN..VPN_HEADER_LEN + len],
    })
}

pub const PROBE_REQUEST_LEN: usize = 4 + NODE_ID_SIZE;
pub const PROBE_RESPONSE_LEN: usize = 4 + NODE_ID_SIZE + 8;
pub const ADDRESS_ANNOUNCE_LEN: usize = 4 + NODE_ID_SIZE;
pub const FORCED_RELEASE_LEN: usize = 4 + NODE_ID_SIZE;
pub const HEARTBEAT_LEN: usize = 4 + NODE_ID_SIZE + 8;

/// 固定布局的负载编解码, 统一按大端写 4 字节字段.
pub trait WirePayload: Sized {
    const LEN: usize;
    fn encode(&self, out: &mut [u8]) -> Result<()>;
    fn decode(bytes: &[u8]) -> Result<Self>;
}

fn read_u32_be(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn write_u32_be(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

fn read_i64_be(bytes: &[u8], offset: usize) -> i64 {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes[offset..offset + 8]);
    i64::from_be_bytes(raw)
}

fn write_i64_be(bytes: &mut [u8], offset: usize, value: i64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
}

fn read_node_id(bytes: &[u8], offset: usize) -> NodeId {
    let mut raw = [0u8; NODE_ID_SIZE];
    raw.copy_from_slice(&bytes[offset..offset + NODE_ID_SIZE]);
    NodeId::from_bytes(raw)
}

fn write_node_id(bytes: &mut [u8], offset: usize, node: &NodeId) {
    bytes[offset..offset + NODE_ID_SIZE].copy_from_slice(node.as_bytes());
}

fn check_len(bytes: &[u8], expected: usize) -> Result<()> {
    if bytes.len() != expected {
        return Err(ConnectError::InvalidPayloadSize);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeRequest {
    pub ip: u32,
    pub node_id: NodeId,
}

impl WirePayload for ProbeRequest {
    const LEN: usize = PROBE_REQUEST_LEN;

    fn encode(&self, out: &mut [u8]) -> Result<()> {
        check_len(out, Self::LEN)?;
        write_u32_be(out, 0, self.ip);
        write_node_id(out, 4, &self.node_id);
        Ok(())
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        check_len(bytes, Self::LEN)?;
        Ok(Self {
            ip: read_u32_be(bytes, 0),
            node_id: read_node_id(bytes, 4),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeResponse {
    pub ip: u32,
    pub node_id: NodeId,
    pub last_heartbeat_ms: i64,
}

impl WirePayload for ProbeResponse {
    const LEN: usize = PROBE_RESPONSE_LEN;

    fn encode(&self, out: &mut [u8]) -> Result<()> {
        check_len(out, Self::LEN)?;
        write_u32_be(out, 0, self.ip);
        write_node_id(out, 4, &self.node_id);
        write_i64_be(out, 4 + NODE_ID_SIZE, self.last_heartbeat_ms);
        Ok(())
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        check_len(bytes, Self::LEN)?;
        Ok(Self {
            ip: read_u32_be(bytes, 0),
            node_id: read_node_id(bytes, 4),
            last_heartbeat_ms: read_i64_be(bytes, 4 + NODE_ID_SIZE),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddressAnnounce {
    pub ip: u32,
    pub node_id: NodeId,
}

impl WirePayload for AddressAnnounce {
    const LEN: usize = ADDRESS_ANNOUNCE_LEN;

    fn encode(&self, out: &mut [u8]) -> Result<()> {
        check_len(out, Self::LEN)?;
        write_u32_be(out, 0, self.ip);
        write_node_id(out, 4, &self.node_id);
        Ok(())
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        check_len(bytes, Self::LEN)?;
        Ok(Self {
            ip: read_u32_be(bytes, 0),
            node_id: read_node_id(bytes, 4),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForcedRelease {
    pub ip: u32,
    pub winner_node_id: NodeId,
}

impl WirePayload for ForcedRelease {
    const LEN: usize = FORCED_RELEASE_LEN;

    fn encode(&self, out: &mut [u8]) -> Result<()> {
        check_len(out, Self::LEN)?;
        write_u32_be(out, 0, self.ip);
        write_node_id(out, 4, &self.winner_node_id);
        Ok(())
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        check_len(bytes, Self::LEN)?;
        Ok(Self {
            ip: read_u32_be(bytes, 0),
            winner_node_id: read_node_id(bytes, 4),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Heartbeat {
    pub ip: u32,
    pub node_id: NodeId,
    pub timestamp_ms: i64,
}

impl WirePayload for Heartbeat {
    const LEN: usize = HEARTBEAT_LEN;

    fn encode(&self, out: &mut [u8]) -> Result<()> {
        check_len(out, Self::LEN)?;
        write_u32_be(out, 0, self.ip);
        write_node_id(out, 4, &self.node_id);
        write_i64_be(out, 4 + NODE_ID_SIZE, self.timestamp_ms);
        Ok(())
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        check_len(bytes, Self::LEN)?;
        Ok(Self {
            ip: read_u32_be(bytes, 0),
            node_id: read_node_id(bytes, 4),
            timestamp_ms: read_i64_be(bytes, 4 + NODE_ID_SIZE),
        })
    }
}

/// IP 包外层封装: 发送方节点 ID + 源 IP (大端).
pub const VPN_PACKET_WRAPPER_LEN: usize = NODE_ID_SIZE + 4;
/// 路由表条目: SteamID (小端) + IP (大端).
pub const ROUTE_ENTRY_LEN: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VpnPacketWrapper {
    pub node_id: NodeId,
    pub source_ip: u32,
}

impl WirePayload for VpnPacketWrapper {
    const LEN: usize = VPN_PACKET_WRAPPER_LEN;

    fn encode(&self, out: &mut [u8]) -> Result<()> {
        check_len(out, Self::LEN)?;
        write_node_id(out, 0, &self.node_id);
        write_u32_be(out, NODE_ID_SIZE, self.source_ip);
        Ok(())
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        check_len(bytes, Self::LEN)?;
        Ok(Self {
            node_id: read_node_id(bytes, 0),
            source_ip: read_u32_be(bytes, NODE_ID_SIZE),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteEntry {
    pub steam_id: u64,
    pub ip: u32,
}

pub fn encode_route_entries(entries: &[RouteEntry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * ROUTE_ENTRY_LEN);
    for entry in entries {
        out.extend_from_slice(&entry.steam_id.to_le_bytes());
        out.extend_from_slice(&entry.ip.to_be_bytes());
    }
    out
}

/// 尾部不足 12 字节的部分忽略, 与上游按整条解析一致.
pub fn decode_route_entries(bytes: &[u8]) -> Vec<RouteEntry> {
    let mut out = Vec::with_capacity(bytes.len() / ROUTE_ENTRY_LEN);
    for chunk in bytes.as_chunks::<ROUTE_ENTRY_LEN>().0 {
        let mut steam = [0u8; 8];
        steam.copy_from_slice(&chunk[..8]);
        out.push(RouteEntry {
            steam_id: u64::from_le_bytes(steam),
            ip: read_u32_be(chunk, 8),
        });
    }
    out
}

/// 泛型编码固定布局负载, 返回恰好 LEN 字节.
pub fn encode_payload<T: WirePayload>(value: &T) -> Result<Vec<u8>> {
    let mut out = vec![0u8; T::LEN];
    value.encode(&mut out)?;
    Ok(out)
}

/// 泛型解码固定布局负载.
pub fn decode_payload<T: WirePayload>(bytes: &[u8]) -> Result<T> {
    T::decode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_round_trips_and_uses_big_endian_length() {
        let payload = [1u8, 2, 3];
        let encoded = encode_envelope(VpnMessageType::Heartbeat, &payload).unwrap();
        assert_eq!(&encoded[..3], &[14, 0, 3]);
        let decoded = decode_envelope(&encoded).unwrap();
        assert_eq!(decoded.kind, VpnMessageType::Heartbeat);
        assert_eq!(decoded.payload, &payload);
    }

    #[test]
    fn envelope_rejects_bad_input() {
        assert_eq!(
            decode_envelope(&[14, 0]),
            Err(ConnectError::TruncatedHeader)
        );
        assert_eq!(
            decode_envelope(&[99, 0, 0]),
            Err(ConnectError::UnknownMessageType)
        );
        assert_eq!(
            decode_envelope(&[14, 0, 4, 1, 2]),
            Err(ConnectError::TruncatedPayload)
        );
    }

    #[test]
    fn probe_request_layout_is_stable() {
        let req = ProbeRequest {
            ip: 0x0A00_0005,
            node_id: NodeId::from_bytes([7u8; NODE_ID_SIZE]),
        };
        let bytes = encode_payload(&req).unwrap();
        assert_eq!(bytes.len(), 36);
        assert_eq!(&bytes[..4], &[0x0A, 0x00, 0x00, 0x05]);
        assert_eq!(&bytes[4..], &[7u8; 32]);
        assert_eq!(decode_payload::<ProbeRequest>(&bytes).unwrap(), req);
    }

    #[test]
    fn heartbeat_layout_is_stable() {
        let hb = Heartbeat {
            ip: 0x0A00_0007,
            node_id: NodeId::from_bytes([9u8; NODE_ID_SIZE]),
            timestamp_ms: 0x0102_0304_0506_0708,
        };
        let bytes = encode_payload(&hb).unwrap();
        assert_eq!(bytes.len(), 44);
        assert_eq!(&bytes[36..], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(decode_payload::<Heartbeat>(&bytes).unwrap(), hb);
    }

    #[test]
    fn fixed_payload_rejects_wrong_size() {
        assert_eq!(
            decode_payload::<ProbeRequest>(&[0u8; 35]),
            Err(ConnectError::InvalidPayloadSize)
        );
    }

    #[test]
    fn ip_packet_wrapper_layout_is_stable() {
        let wrapper = VpnPacketWrapper {
            node_id: NodeId::from_bytes([3u8; NODE_ID_SIZE]),
            source_ip: 0x0A00_0005,
        };
        let bytes = encode_payload(&wrapper).unwrap();
        assert_eq!(bytes.len(), 36);
        assert_eq!(&bytes[..32], &[3u8; 32]);
        assert_eq!(&bytes[32..], &[0x0A, 0x00, 0x00, 0x05]);
        assert_eq!(decode_payload::<VpnPacketWrapper>(&bytes).unwrap(), wrapper);
    }

    #[test]
    fn route_entries_use_le_steam_id_and_be_ip() {
        let entries = [
            RouteEntry {
                steam_id: 0x0102_0304_0506_0708,
                ip: 0x0A00_0001,
            },
            RouteEntry {
                steam_id: 0x1122_3344_5566_7788,
                ip: 0x0A00_0002,
            },
        ];
        let bytes = encode_route_entries(&entries);
        assert_eq!(bytes.len(), 24);
        assert_eq!(&bytes[..8], &[8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(&bytes[8..12], &[0x0A, 0x00, 0x00, 0x01]);
        assert_eq!(decode_route_entries(&bytes), entries);
        assert_eq!(decode_route_entries(&bytes[..17]).len(), 1);
    }
}
