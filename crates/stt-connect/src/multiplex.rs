//! 6 字节连接 ID 与 Data/Disconnect 帧 (1.5.x 多路复用线格式).

use crate::error::{ConnectError, Result};

pub const CONNECTION_ID_LEN: usize = 6;
/// 6 字节 ID + 1 字节结束符 + 4 字节小端类型.
pub const HEADER_LEN: usize = CONNECTION_ID_LEN + 1 + 4;

/// 连接 ID, 只允许 ASCII 字母与数字.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConnectionId([u8; CONNECTION_ID_LEN]);

impl ConnectionId {
    pub fn parse(value: &str) -> Result<Self> {
        let bytes = value.as_bytes();
        if bytes.len() != CONNECTION_ID_LEN || !bytes.iter().all(|b| b.is_ascii_alphanumeric()) {
            return Err(ConnectError::InvalidConnectionId);
        }
        let mut out = [0u8; CONNECTION_ID_LEN];
        out.copy_from_slice(bytes);
        Ok(Self(out))
    }

    pub fn as_str(&self) -> &str {
        // 构造时已校验 ASCII.
        std::str::from_utf8(&self.0).unwrap_or("")
    }
}

/// 一个多路复用帧的类型.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum PacketType {
    Data = 0,
    Disconnect = 1,
}

impl PacketType {
    pub fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Data),
            1 => Some(Self::Disconnect),
            _ => None,
        }
    }
}

/// 解码后的帧; payload 对 Data 帧是数据, 对 Disconnect 帧为空.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame<'a> {
    pub id: ConnectionId,
    pub kind: PacketType,
    pub payload: &'a [u8],
}

/// 编码 Data 帧: ID + 结束符 + 小端类型 + 数据.
pub fn encode_data(id: &ConnectionId, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&id.0);
    out.push(0);
    out.extend_from_slice(&(PacketType::Data as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// 编码 Disconnect 帧: 不带负载.
pub fn encode_disconnect(id: &ConnectionId) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN);
    out.extend_from_slice(&id.0);
    out.push(0);
    out.extend_from_slice(&(PacketType::Disconnect as u32).to_le_bytes());
    out
}

/// 解码一个完整帧; 尾部多出的字节不属于本帧, 调用方须处理分帧.
pub fn decode_frame(data: &[u8]) -> Result<Frame<'_>> {
    if data.len() < HEADER_LEN {
        return Err(ConnectError::TruncatedFrame);
    }
    if data[CONNECTION_ID_LEN] != 0 {
        return Err(ConnectError::MissingIdTerminator);
    }
    let id_text = std::str::from_utf8(&data[..CONNECTION_ID_LEN])
        .map_err(|_| ConnectError::InvalidConnectionId)?;
    let id = ConnectionId::parse(id_text)?;
    let raw_type = u32::from_le_bytes([
        data[CONNECTION_ID_LEN + 1],
        data[CONNECTION_ID_LEN + 2],
        data[CONNECTION_ID_LEN + 3],
        data[CONNECTION_ID_LEN + 4],
    ]);
    let kind = PacketType::from_u32(raw_type).ok_or(ConnectError::UnknownPacketType)?;
    let payload = &data[HEADER_LEN..];
    if kind == PacketType::Disconnect && !payload.is_empty() {
        return Err(ConnectError::UnexpectedDisconnectPayload);
    }
    Ok(Frame { id, kind, payload })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_frame_round_trips() {
        let id = ConnectionId::parse("Ab12Cd").unwrap();
        let raw = encode_data(&id, b"hello");
        assert_eq!(raw.len(), HEADER_LEN + 5);
        let frame = decode_frame(&raw).unwrap();
        assert_eq!(frame.id, id);
        assert_eq!(frame.kind, PacketType::Data);
        assert_eq!(frame.payload, b"hello");
    }

    #[test]
    fn disconnect_frame_round_trips() {
        let id = ConnectionId::parse("Ab12Cd").unwrap();
        let raw = encode_disconnect(&id);
        let frame = decode_frame(&raw).unwrap();
        assert_eq!(frame.kind, PacketType::Disconnect);
        assert!(frame.payload.is_empty());
    }

    #[test]
    fn rejects_invalid_id_terminator_and_type() {
        assert_eq!(decode_frame(&[0u8; 10]), Err(ConnectError::TruncatedFrame));
        let mut bad = encode_data(&ConnectionId::parse("Ab12Cd").unwrap(), b"x");
        bad[6] = 1;
        assert_eq!(decode_frame(&bad), Err(ConnectError::MissingIdTerminator));
        let mut bad_type = encode_data(&ConnectionId::parse("Ab12Cd").unwrap(), b"x");
        bad_type[7] = 9;
        assert_eq!(
            decode_frame(&bad_type),
            Err(ConnectError::UnknownPacketType)
        );
    }
}
