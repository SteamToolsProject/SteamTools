//! CMsgClientPersonaState 的 protobuf 重写与 Rich Presence KV 解析.
//!
//! 对照上游 `Hooks_NetPacket.cpp` 的 RichPresence 分支: 只改好友列表里
//! 账号自己的条目 (game_played_app_id / gameid / game_name / rich_presence),
//! 其余字段原样保留.

use stt_core::AppId;

use crate::wire::{encode_varint, parse_field, WireValue};

const FIELD_STATUS_FLAGS: u32 = 1;
const FIELD_FRIENDS: u32 = 2;
const FRIEND_FIELD_ID: u32 = 1;
const FRIEND_FIELD_GAME_PLAYED_APP_ID: u32 = 3;
const FRIEND_FIELD_GAME_NAME: u32 = 55;
const FRIEND_FIELD_GAME_ID: u32 = 56;
const FRIEND_FIELD_RICH_PRESENCE: u32 = 71;
const KV_FIELD_KEY: u32 = 1;
const KV_FIELD_VALUE: u32 = 2;
const STATUS_FLAG_RICH_PRESENCE: u64 = 0x1000;

/// 要写入自身 PersonaState 的游戏状态; `app_id == 0` 表示清除 (停止游戏).
pub(crate) struct PersonaGameState<'a> {
    pub app_id: AppId,
    pub game_name: Option<&'a str>,
    pub kvs: &'a [(String, String)],
}

fn encode_tag(number: u32, wire_type: u8, out: &mut Vec<u8>) {
    encode_varint(u64::from(number << 3) | u64::from(wire_type), out);
}

fn encode_varint_field(number: u32, value: u64, out: &mut Vec<u8>) {
    encode_tag(number, 0, out);
    encode_varint(value, out);
}

fn encode_fixed64_field(number: u32, value: u64, out: &mut Vec<u8>) {
    encode_tag(number, 1, out);
    out.extend_from_slice(&value.to_le_bytes());
}

fn encode_bytes_field(number: u32, bytes: &[u8], out: &mut Vec<u8>) {
    encode_tag(number, 2, out);
    encode_varint(bytes.len() as u64, out);
    out.extend_from_slice(bytes);
}

fn read_fixed64(bytes: &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// 从 CMsgProtoBufHeader 取 steamid (field 1, fixed64).
pub(crate) fn extract_header_steam_id(header: &[u8]) -> Option<u64> {
    let mut cursor = 0;
    let mut steam_id = None;
    while cursor < header.len() {
        let Some(field) = parse_field(header, &mut cursor) else {
            break;
        };
        if field.number == 1 && field.wire_type == 1 && field.end == field.tag_end + 8 {
            steam_id = read_fixed64(&header[field.tag_end..field.end]);
        }
    }
    steam_id.filter(|&id| id != 0)
}

/// 解析 CMsgClientRichPresenceUpload.rich_presence_kv 的 KV1 字节流.
///
/// 结构: 0x00 开结构, 0x01 字符串 KV, 0x08 关结构; 遇到未知类型停止并返回已收集部分.
pub(crate) fn extract_string_kvs(data: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut pos = 0;
    let mut depth = 0usize;
    while pos < data.len() {
        let kind = data[pos];
        pos += 1;
        match kind {
            0x08 => {
                if depth > 0 {
                    depth -= 1;
                } else {
                    break;
                }
            }
            0x00 => {
                let Some(_name) = read_cstr(data, &mut pos) else {
                    return out;
                };
                depth += 1;
            }
            0x01 => {
                let Some(key) = read_cstr(data, &mut pos) else {
                    return out;
                };
                let Some(value) = read_cstr(data, &mut pos) else {
                    return out;
                };
                out.push((key, value));
            }
            _ => return out,
        }
    }
    out
}

fn read_cstr(data: &[u8], pos: &mut usize) -> Option<String> {
    let start = *pos;
    let end = start + data[start..].iter().position(|&byte| byte == 0)?;
    *pos = end + 1;
    Some(String::from_utf8_lossy(&data[start..end]).into_owned())
}

fn friend_entry_id(entry: &[u8]) -> Option<u64> {
    let mut cursor = 0;
    let mut friend_id = None;
    while cursor < entry.len() {
        let field = parse_field(entry, &mut cursor)?;
        if field.number == FRIEND_FIELD_ID && field.wire_type == 1 && field.end == field.tag_end + 8
        {
            friend_id = read_fixed64(&entry[field.tag_end..field.end]);
        }
    }
    friend_id
}

/// body 里是否含指定 friendid 的条目; 畸形返回 None.
pub(crate) fn has_friend(body: &[u8], friend_id: u64) -> Option<bool> {
    let mut cursor = 0;
    let mut found = false;
    while cursor < body.len() {
        let field = parse_field(body, &mut cursor)?;
        if field.number == FIELD_FRIENDS && field.wire_type == 2 {
            if let WireValue::Bytes(entry) = field.value {
                if friend_entry_id(entry) == Some(friend_id) {
                    found = true;
                }
            }
        }
    }
    Some(found)
}

/// 重写 PersonaState body: 只改 friend_id 对应的条目和顶层 status_flags.
pub(crate) fn rewrite_persona_body(
    body: &[u8],
    friend_id: u64,
    state: &PersonaGameState<'_>,
) -> Option<Vec<u8>> {
    let mut cursor = 0;
    let mut fields = Vec::new();
    while cursor < body.len() {
        fields.push(parse_field(body, &mut cursor)?);
    }
    let mut self_found = false;
    let mut old_status = 0u64;
    for field in &fields {
        if field.number == FIELD_STATUS_FLAGS && field.wire_type == 0 {
            if let WireValue::Varint(value) = field.value {
                old_status = value;
            }
        } else if field.number == FIELD_FRIENDS && field.wire_type == 2 {
            if let WireValue::Bytes(entry) = field.value {
                if friend_entry_id(entry) == Some(friend_id) {
                    self_found = true;
                }
            }
        }
    }
    if !self_found {
        return None;
    }

    let set_rich_bit = state.app_id == 0 || !state.kvs.is_empty();
    let new_status = if set_rich_bit {
        old_status | STATUS_FLAG_RICH_PRESENCE
    } else {
        old_status & !STATUS_FLAG_RICH_PRESENCE
    };

    let mut output = Vec::with_capacity(body.len() + 64);
    let mut status_written = false;
    for field in &fields {
        if field.number == FIELD_STATUS_FLAGS && field.wire_type == 0 {
            if !status_written {
                encode_varint_field(FIELD_STATUS_FLAGS, new_status, &mut output);
                status_written = true;
            }
            continue;
        }
        if field.number == FIELD_FRIENDS && field.wire_type == 2 {
            if let WireValue::Bytes(entry) = field.value {
                if friend_entry_id(entry) == Some(friend_id) {
                    let rewritten = rewrite_friend_entry(entry, state)?;
                    encode_bytes_field(FIELD_FRIENDS, &rewritten, &mut output);
                    continue;
                }
            }
        }
        output.extend_from_slice(&body[field.start..field.end]);
    }
    if !status_written && new_status != 0 {
        encode_varint_field(FIELD_STATUS_FLAGS, new_status, &mut output);
    }
    Some(output)
}

fn rewrite_friend_entry(entry: &[u8], state: &PersonaGameState<'_>) -> Option<Vec<u8>> {
    let mut cursor = 0;
    let mut output = Vec::with_capacity(entry.len() + 64);
    while cursor < entry.len() {
        let field = parse_field(entry, &mut cursor)?;
        match field.number {
            FRIEND_FIELD_GAME_PLAYED_APP_ID | FRIEND_FIELD_GAME_ID | FRIEND_FIELD_RICH_PRESENCE => {
                continue
            }
            FRIEND_FIELD_GAME_NAME
                if state.app_id == 0 || state.game_name.is_some_and(|name| !name.is_empty()) =>
            {
                continue
            }
            _ => {}
        }
        output.extend_from_slice(&entry[field.start..field.end]);
    }

    if state.app_id != 0 {
        encode_varint_field(
            FRIEND_FIELD_GAME_PLAYED_APP_ID,
            u64::from(state.app_id),
            &mut output,
        );
        if let Some(name) = state.game_name.filter(|name| !name.is_empty()) {
            encode_bytes_field(FRIEND_FIELD_GAME_NAME, name.as_bytes(), &mut output);
        }
        encode_fixed64_field(FRIEND_FIELD_GAME_ID, u64::from(state.app_id), &mut output);
        for (key, value) in state.kvs {
            let mut kv = Vec::with_capacity(key.len() + value.len() + 8);
            encode_bytes_field(KV_FIELD_KEY, key.as_bytes(), &mut kv);
            encode_bytes_field(KV_FIELD_VALUE, value.as_bytes(), &mut kv);
            encode_bytes_field(FRIEND_FIELD_RICH_PRESENCE, &kv, &mut output);
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint_field(number: u32, value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        encode_varint_field(number, value, &mut out);
        out
    }

    fn fixed64_field(number: u32, value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        encode_fixed64_field(number, value, &mut out);
        out
    }

    fn bytes_field(number: u32, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_bytes_field(number, bytes, &mut out);
        out
    }

    fn friend(friend_id: u64, extra: &[u8]) -> Vec<u8> {
        let mut out = fixed64_field(FRIEND_FIELD_ID, friend_id);
        out.extend_from_slice(extra);
        out
    }

    fn persona(status: u64, friends: &[Vec<u8>]) -> Vec<u8> {
        let mut out = varint_field(FIELD_STATUS_FLAGS, status);
        for entry in friends {
            out.extend_from_slice(&bytes_field(FIELD_FRIENDS, entry));
        }
        out
    }

    fn fields(body: &[u8]) -> Vec<(u32, u8, Vec<u8>)> {
        let mut cursor = 0;
        let mut out = Vec::new();
        while cursor < body.len() {
            let field = parse_field(body, &mut cursor).unwrap();
            let raw = body[field.start..field.end].to_vec();
            out.push((field.number, field.wire_type, raw));
        }
        out
    }

    fn find_field(field_list: &[(u32, u8, Vec<u8>)], number: u32) -> Vec<&[u8]> {
        field_list
            .iter()
            .filter(|(num, _, _)| *num == number)
            .map(|(_, _, raw)| raw.as_slice())
            .collect()
    }

    fn parse_bytes_payload(raw: &[u8]) -> Vec<u8> {
        let mut cursor = 0;
        let field = parse_field(raw, &mut cursor).unwrap();
        match field.value {
            WireValue::Bytes(bytes) => bytes.to_vec(),
            _ => panic!("not bytes"),
        }
    }

    fn parse_varint_payload(raw: &[u8]) -> u64 {
        let mut cursor = 0;
        let field = parse_field(raw, &mut cursor).unwrap();
        match field.value {
            WireValue::Varint(value) => value,
            _ => panic!("not varint"),
        }
    }

    fn parse_fixed64_payload(raw: &[u8]) -> u64 {
        let mut cursor = 0;
        let field = parse_field(raw, &mut cursor).unwrap();
        read_fixed64(&raw[field.tag_end..field.end]).unwrap()
    }

    #[test]
    fn header_steam_id_is_parsed() {
        let mut header = varint_field(2, 7);
        header.extend_from_slice(&fixed64_field(1, 76_561_197_990_000_001));
        assert_eq!(
            extract_header_steam_id(&header),
            Some(76_561_197_990_000_001)
        );
        assert_eq!(extract_header_steam_id(&fixed64_field(1, 0)), None);
        assert_eq!(extract_header_steam_id(&[0x08]), None);
    }

    #[test]
    fn kv1_extracts_string_pairs() {
        let mut data = Vec::new();
        data.push(0x00);
        data.extend_from_slice(b"RP\0");
        data.push(0x01);
        data.extend_from_slice(b"status\0In Game\0");
        data.push(0x01);
        data.extend_from_slice(b"game\0Test Game\0");
        data.push(0x08);
        assert_eq!(
            extract_string_kvs(&data),
            vec![
                ("status".to_string(), "In Game".to_string()),
                ("game".to_string(), "Test Game".to_string()),
            ]
        );
        data.push(0xFF);
        assert_eq!(extract_string_kvs(&data).len(), 2);
    }

    #[test]
    fn rewrite_start_sets_game_fields_and_rich_bit() {
        let body = persona(
            0x3,
            &[
                friend(100, &varint_field(2, 1)),
                friend(
                    200,
                    &[
                        varint_field(FRIEND_FIELD_GAME_PLAYED_APP_ID, 480),
                        bytes_field(FRIEND_FIELD_GAME_NAME, b"Old"),
                        fixed64_field(FRIEND_FIELD_GAME_ID, 480),
                        bytes_field(FRIEND_FIELD_RICH_PRESENCE, b"old"),
                        varint_field(2, 1),
                    ]
                    .concat(),
                ),
            ],
        );
        let kvs = vec![("status".to_string(), "In Game".to_string())];
        let state = PersonaGameState {
            app_id: 1_903_340,
            game_name: Some("Real Game"),
            kvs: &kvs,
        };
        let rewritten = rewrite_persona_body(&body, 100, &state).unwrap();
        let top = fields(&rewritten);
        assert_eq!(parse_varint_payload(find_field(&top, 1)[0]), 0x1003);
        let friends = find_field(&top, FIELD_FRIENDS);
        assert_eq!(friends.len(), 2);
        let self_entry = parse_bytes_payload(friends[0]);
        let self_fields = fields(&self_entry);
        assert_eq!(
            parse_fixed64_payload(self_field(&self_fields, FRIEND_FIELD_ID)),
            100
        );
        assert_eq!(
            parse_varint_payload(self_field(&self_fields, FRIEND_FIELD_GAME_PLAYED_APP_ID)),
            1_903_340
        );
        assert_eq!(
            parse_fixed64_payload(self_field(&self_fields, FRIEND_FIELD_GAME_ID)),
            1_903_340
        );
        assert_eq!(
            parse_bytes_payload(self_field(&self_fields, FRIEND_FIELD_GAME_NAME)),
            b"Real Game"
        );
        let rp = parse_bytes_payload(self_field(&self_fields, FRIEND_FIELD_RICH_PRESENCE));
        let rp_fields = fields(&rp);
        assert_eq!(rp_fields.len(), 2);
        assert_eq!(rp_fields[0].0, KV_FIELD_KEY);
        assert_eq!(parse_bytes_payload(&rp_fields[0].2), b"status");
        assert_eq!(rp_fields[1].0, KV_FIELD_VALUE);
        assert_eq!(parse_bytes_payload(&rp_fields[1].2), b"In Game");

        // 第二个好友原样保留.
        let original_top = fields(&body);
        let original_second = parse_bytes_payload(find_field(&original_top, FIELD_FRIENDS)[1]);
        assert_eq!(parse_bytes_payload(friends[1]), original_second);
        let second = fields(&original_second);
        assert_eq!(
            parse_varint_payload(self_field(&second, FRIEND_FIELD_GAME_PLAYED_APP_ID)),
            480
        );
    }

    fn self_field(list: &[(u32, u8, Vec<u8>)], number: u32) -> &[u8] {
        let found = find_field(list, number);
        assert_eq!(found.len(), 1, "field {number} count");
        found[0]
    }

    #[test]
    fn empty_kv_clears_rich_bit_and_omits_rp() {
        let body = persona(
            0x1005,
            &[friend(
                100,
                &bytes_field(FRIEND_FIELD_RICH_PRESENCE, b"stale"),
            )],
        );
        let state = PersonaGameState {
            app_id: 42,
            game_name: None,
            kvs: &[],
        };
        let rewritten = rewrite_persona_body(&body, 100, &state).unwrap();
        let top = fields(&rewritten);
        assert_eq!(parse_varint_payload(find_field(&top, 1)[0]), 0x5);
        let self_entry = parse_bytes_payload(find_field(&top, FIELD_FRIENDS)[0]);
        let self_fields = fields(&self_entry);
        assert!(find_field(&self_fields, FRIEND_FIELD_RICH_PRESENCE).is_empty());
        assert_eq!(
            parse_varint_payload(self_field(&self_fields, FRIEND_FIELD_GAME_PLAYED_APP_ID)),
            42
        );
    }

    #[test]
    fn stop_clears_game_fields_and_sets_rich_bit() {
        let body = persona(
            0x1,
            &[friend(
                100,
                &[
                    varint_field(FRIEND_FIELD_GAME_PLAYED_APP_ID, 480),
                    bytes_field(FRIEND_FIELD_GAME_NAME, b"Old"),
                    fixed64_field(FRIEND_FIELD_GAME_ID, 480),
                    bytes_field(FRIEND_FIELD_RICH_PRESENCE, b"kv"),
                    varint_field(2, 3),
                ]
                .concat(),
            )],
        );
        let state = PersonaGameState {
            app_id: 0,
            game_name: Some("ignored"),
            kvs: &[],
        };
        let rewritten = rewrite_persona_body(&body, 100, &state).unwrap();
        let top = fields(&rewritten);
        assert_eq!(parse_varint_payload(find_field(&top, 1)[0]), 0x1001);
        let self_entry = parse_bytes_payload(find_field(&top, FIELD_FRIENDS)[0]);
        let self_fields = fields(&self_entry);
        assert!(find_field(&self_fields, FRIEND_FIELD_GAME_PLAYED_APP_ID).is_empty());
        assert!(find_field(&self_fields, FRIEND_FIELD_GAME_NAME).is_empty());
        assert!(find_field(&self_fields, FRIEND_FIELD_GAME_ID).is_empty());
        assert!(find_field(&self_fields, FRIEND_FIELD_RICH_PRESENCE).is_empty());
        assert_eq!(parse_varint_payload(self_field(&self_fields, 2)), 3);
    }

    #[test]
    fn missing_self_or_malformed_returns_none() {
        let body = persona(0x1, &[friend(555, &friend_extra())]);
        let state = PersonaGameState {
            app_id: 42,
            game_name: None,
            kvs: &[],
        };
        assert_eq!(has_friend(&body, 100), Some(false));
        assert_eq!(has_friend(&body, 555), Some(true));
        assert!(rewrite_persona_body(&body, 100, &state).is_none());
        assert!(rewrite_persona_body(&[0xFF], 100, &state).is_none());
    }

    fn friend_extra() -> Vec<u8> {
        varint_field(2, 1)
    }
}
