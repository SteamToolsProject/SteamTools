//! 共享 protobuf 帧与 header 字段读写.

use crate::wire::{encode_varint, parse_field, WireValue};

pub(crate) const BINARY_OPCODE: u32 = 2;
pub(crate) const PROTO_FLAG: u32 = 0x8000_0000;
pub(crate) const EMSG_SERVICE_METHOD_REQUEST: u32 = 151;
pub(crate) const EMSG_SERVICE_METHOD_RESPONSE: u32 = 147;
pub(crate) const FRAME_HEADER_SIZE: usize = 8;
pub(crate) const MAX_PROTO_HEADER_SIZE: usize = 1024;
pub(crate) const MAX_BODY_SIZE: usize = 65_536;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ProtoFrame<'a> {
    pub emsg: u32,
    pub header: &'a [u8],
    pub body: &'a [u8],
}

pub(crate) fn unpack_proto_frame(packet: &[u8]) -> Option<ProtoFrame<'_>> {
    if packet.len() < FRAME_HEADER_SIZE {
        return None;
    }
    let message = read_u32_le(packet, 0)?;
    if message & PROTO_FLAG == 0 {
        return None;
    }
    let header_size = usize::try_from(read_u32_le(packet, 4)?).ok()?;
    if header_size > MAX_PROTO_HEADER_SIZE {
        return None;
    }
    let body_offset = FRAME_HEADER_SIZE.checked_add(header_size)?;
    if body_offset > packet.len() || packet.len() - body_offset > MAX_BODY_SIZE {
        return None;
    }
    Some(ProtoFrame {
        emsg: message & !PROTO_FLAG,
        header: &packet[FRAME_HEADER_SIZE..body_offset],
        body: &packet[body_offset..],
    })
}

pub(crate) fn build_proto_frame(emsg: u32, header: &[u8], body: &[u8]) -> Option<Vec<u8>> {
    if header.len() > MAX_PROTO_HEADER_SIZE || body.len() > MAX_BODY_SIZE {
        return None;
    }
    let total = FRAME_HEADER_SIZE
        .checked_add(header.len())?
        .checked_add(body.len())?;
    let header_len = u32::try_from(header.len()).ok()?;
    let mut packet = Vec::with_capacity(total);
    packet.extend_from_slice(&(emsg | PROTO_FLAG).to_le_bytes());
    packet.extend_from_slice(&header_len.to_le_bytes());
    packet.extend_from_slice(header);
    packet.extend_from_slice(body);
    Some(packet)
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ServiceHeader<'a> {
    pub steam_id: Option<u64>,
    pub job_id_source: Option<u64>,
    pub job_id_target: Option<u64>,
    pub target_job_name: Option<&'a [u8]>,
    pub eresult: Option<i64>,
}

pub(crate) fn parse_service_header(header: &[u8]) -> Option<ServiceHeader<'_>> {
    let mut parsed = ServiceHeader::default();
    let mut cursor = 0;
    while cursor < header.len() {
        let field = parse_field(header, &mut cursor)?;
        match (field.number, field.wire_type, field.value) {
            (1, 1, _) => parsed.steam_id = read_fixed_u64(header, field.tag_end),
            (10, 1, _) => parsed.job_id_source = read_fixed_u64(header, field.tag_end),
            (11, 1, _) => parsed.job_id_target = read_fixed_u64(header, field.tag_end),
            (12, 2, WireValue::Bytes(value)) => parsed.target_job_name = Some(value),
            (13, 0, WireValue::Varint(value)) => parsed.eresult = Some(value as i64),
            _ => {}
        }
    }
    Some(parsed)
}

pub(crate) fn read_u32_le(input: &[u8], offset: usize) -> Option<u32> {
    let bytes = input.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

pub(crate) fn read_fixed_u64(input: &[u8], offset: usize) -> Option<u64> {
    let bytes = input.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

pub(crate) fn write_varint_field(number: u32, value: u64, out: &mut Vec<u8>) {
    encode_varint(u64::from(number) << 3, out);
    encode_varint(value, out);
}

pub(crate) fn write_fixed64_field(number: u32, value: u64, out: &mut Vec<u8>) {
    encode_varint((u64::from(number) << 3) | 1, out);
    out.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn write_fixed32_field(number: u32, value: u32, out: &mut Vec<u8>) {
    encode_varint((u64::from(number) << 3) | 5, out);
    out.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn write_bytes_field(number: u32, bytes: &[u8], out: &mut Vec<u8>) {
    encode_varint((u64::from(number) << 3) | 2, out);
    encode_varint(bytes.len() as u64, out);
    out.extend_from_slice(bytes);
}

/// 替换或追加 varint 字段.
pub(crate) fn replace_varint_field(input: &[u8], number: u32, value: u64) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(input.len() + 11);
    let mut cursor = 0;
    while cursor < input.len() {
        let field = parse_field(input, &mut cursor)?;
        if field.number != number || field.wire_type != 0 {
            output.extend_from_slice(&input[field.start..field.end]);
        }
    }
    write_varint_field(number, value, &mut output);
    Some(output)
}

/// 替换或追加 fixed64 字段.
pub(crate) fn replace_fixed64_field(input: &[u8], number: u32, value: u64) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(input.len() + 9);
    let mut cursor = 0;
    while cursor < input.len() {
        let field = parse_field(input, &mut cursor)?;
        if field.number != number || field.wire_type != 1 {
            output.extend_from_slice(&input[field.start..field.end]);
        }
    }
    write_fixed64_field(number, value, &mut output);
    Some(output)
}

/// 删除指定字段的全部出现.
pub(crate) fn remove_field(input: &[u8], number: u32) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(input.len());
    let mut cursor = 0;
    while cursor < input.len() {
        let field = parse_field(input, &mut cursor)?;
        if field.number != number {
            output.extend_from_slice(&input[field.start..field.end]);
        }
    }
    Some(output)
}

/// 读取顶层 varint 字段.
pub(crate) fn find_varint_field(input: &[u8], number: u32) -> Option<u64> {
    let mut cursor = 0;
    while cursor < input.len() {
        let field = parse_field(input, &mut cursor)?;
        if field.number == number {
            if let WireValue::Varint(value) = field.value {
                return Some(value);
            }
        }
    }
    None
}

/// 读取顶层 bytes 字段.
pub(crate) fn find_bytes_field(input: &[u8], number: u32) -> Option<&[u8]> {
    let mut cursor = 0;
    while cursor < input.len() {
        let field = parse_field(input, &mut cursor)?;
        if field.number == number {
            if let WireValue::Bytes(value) = field.value {
                return Some(value);
            }
        }
    }
    None
}

/// 读取顶层 fixed64 字段.
pub(crate) fn find_fixed64_field(input: &[u8], number: u32) -> Option<u64> {
    let mut cursor = 0;
    while cursor < input.len() {
        let field = parse_field(input, &mut cursor)?;
        if field.number == number && field.wire_type == 1 {
            return read_fixed_u64(input, field.tag_end);
        }
    }
    None
}

/// 构造 147 ServiceMethodResponse 的 header.
pub(crate) fn build_service_response_header(
    job_id_target: Option<u64>,
    eresult: i32,
    job_name: &str,
) -> Vec<u8> {
    let mut header = Vec::with_capacity(64);
    if let Some(job_id) = job_id_target {
        write_fixed64_field(11, job_id, &mut header);
    }
    write_bytes_field(12, job_name.as_bytes(), &mut header);
    write_varint_field(13, eresult as u64, &mut header);
    header
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip() {
        let header = build_service_response_header(Some(42), 1, "Cloud.Test#1");
        let frame = build_proto_frame(147, &header, &[1, 2, 3]).unwrap();
        let parsed = unpack_proto_frame(&frame).unwrap();
        assert_eq!(parsed.emsg, 147);
        assert_eq!(parsed.body, &[1, 2, 3]);
        let hdr = parse_service_header(parsed.header).unwrap();
        assert_eq!(hdr.job_id_target, Some(42));
        assert_eq!(hdr.eresult, Some(1));
        assert_eq!(hdr.target_job_name, Some(b"Cloud.Test#1".as_slice()));
    }

    #[test]
    fn field_replace_helpers() {
        let mut body = Vec::new();
        write_varint_field(1, 7, &mut body);
        write_bytes_field(2, b"abc", &mut body);
        let replaced = replace_varint_field(&body, 1, 9).unwrap();
        assert_eq!(find_varint_field(&replaced, 1), Some(9));
        assert_eq!(find_bytes_field(&replaced, 2), Some(b"abc".as_slice()));
        let removed = remove_field(&replaced, 2).unwrap();
        assert_eq!(find_bytes_field(&removed, 2), None);
        let fixed = replace_fixed64_field(&removed, 10, 123).unwrap();
        assert_eq!(find_fixed64_field(&fixed, 10), Some(123));
    }
}
