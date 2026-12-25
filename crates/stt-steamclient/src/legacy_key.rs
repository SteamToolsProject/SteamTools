//! Legacy CD Key: 730 请求本地应答, 785 响应入队投递.
//!
//! 对照上游 `LegacyCDKey.cpp` 与 `Hooks_NetPacket_LegacyKey`: 非 proto 结构帧,
//! 布局为 `ExtendedMsgHdr` + `MsgClientGetLegacyGameKey`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};

use stt_core::AppId;

use crate::net_consumers::SendRewrite;

const EMSG_CLIENT_GET_LEGACY_GAME_KEY: u32 = 730;
const EMSG_CLIENT_GET_LEGACY_GAME_KEY_RESPONSE: u32 = 785;
const PROTO_FLAG: u32 = 0x8000_0000;
/// packed `ExtendedMsgHdr`: eMsg(4) + cubHdr(1) + hdrVersion(2) + jobTarget(8)
/// + jobSource(8) + canary(1) + steamId(8) + sessionId(4).
const EXTENDED_MSG_HDR_SIZE: usize = 36;
const REQUEST_BODY_SIZE: usize = 4;
const RESPONSE_BODY_SIZE: usize = 12;
const ERESULT_OK: u32 = 1;
const GID_NIL: u64 = u64::MAX;
const MAX_KEY_LEN: usize = 256;
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

static LEGACY_KEYS: OnceLock<Mutex<HashMap<AppId, String>>> = OnceLock::new();

fn legacy_keys() -> &'static Mutex<HashMap<AppId, String>> {
    LEGACY_KEYS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 替换 lua `setlegacycdkey` 覆盖表; 返回生效条数.
pub fn replace_legacy_cd_keys(entries: impl IntoIterator<Item = (AppId, String)>) -> usize {
    let mut map = HashMap::new();
    for (app_id, key) in entries {
        if app_id != 0 && !key.is_empty() && key.len() <= MAX_KEY_LEN {
            map.insert(app_id, key);
        }
    }
    let count = map.len();
    *legacy_keys().lock().unwrap_or_else(PoisonError::into_inner) = map;
    count
}

fn fnv1a(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &byte in bytes {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// 确定性合成 `XXXX-XXXX-XXXX-XXXX`, 同 appId+accountId 重启一致.
pub(crate) fn synthesize(app_id: AppId, account_id: u32) -> String {
    let seed_a = format!("{app_id}:{account_id}");
    let seed_b = format!("OST:{account_id}:{app_id}");
    let mut bits =
        (u64::from(fnv1a(seed_a.as_bytes())) << 32) | u64::from(fnv1a(seed_b.as_bytes()));
    let mut key = String::with_capacity(19);
    for index in 0..16 {
        if index > 0 && index % 4 == 0 {
            key.push('-');
        }
        key.push(ALPHABET[(bits & 31) as usize] as char);
        bits = bits.rotate_right(4);
    }
    key
}

/// 解析该 app 的 legacy key; 非 managed app 返回 None.
fn resolve_with(app_id: AppId, account_id: u32, managed: bool) -> Option<(String, &'static str)> {
    if app_id == 0 || !managed {
        return None;
    }
    let override_key = legacy_keys()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&app_id)
        .cloned();
    match override_key {
        Some(key) => Some((key, "override")),
        None => Some((synthesize(app_id, account_id), "synth")),
    }
}

fn read_u32_le(input: &[u8], offset: usize) -> Option<u32> {
    let bytes = input.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_u64_le(input: &[u8], offset: usize) -> Option<u64> {
    let bytes = input.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

fn write_u32_le(output: &mut [u8], offset: usize, value: u32) {
    output[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u64_le(output: &mut [u8], offset: usize, value: u64) {
    output[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

/// 处理出站帧; 命中 managed app 时本地应答并抑制原发送.
pub(crate) fn handle_send_frame(opcode: u32, packet: &[u8]) -> SendRewrite {
    handle_send_frame_with(opcode, packet, crate::hooks::is_configured)
}

fn handle_send_frame_with(
    opcode: u32,
    packet: &[u8],
    managed: impl Fn(AppId) -> bool,
) -> SendRewrite {
    if opcode != 2 || packet.len() < EXTENDED_MSG_HDR_SIZE + REQUEST_BODY_SIZE {
        return SendRewrite::Passthrough;
    }
    let Some(emsg) = read_u32_le(packet, 0) else {
        return SendRewrite::Passthrough;
    };
    if emsg & PROTO_FLAG != 0 || emsg != EMSG_CLIENT_GET_LEGACY_GAME_KEY {
        return SendRewrite::Passthrough;
    }
    let Some(app_id) = read_u32_le(packet, EXTENDED_MSG_HDR_SIZE) else {
        return SendRewrite::Passthrough;
    };
    let Some(steam_id) = read_u64_le(packet, 24) else {
        return SendRewrite::Passthrough;
    };
    let account_id = (steam_id & 0xFFFF_FFFF) as u32;
    let Some((key, source)) = resolve_with(app_id, account_id, managed(app_id)) else {
        return SendRewrite::Passthrough;
    };
    let Some(response) = build_response(packet, app_id, &key) else {
        return SendRewrite::Passthrough;
    };
    if !crate::net_queue::enqueue(response, Some("legacy_key_delivered")) {
        return SendRewrite::Passthrough;
    }
    crate::ipc::hooks::emit_log(&format!("legacy_key_answered app={app_id} source={source}"));
    SendRewrite::Suppress
}

fn build_response(request: &[u8], app_id: AppId, key: &str) -> Option<Vec<u8>> {
    let cch_key = u32::try_from(key.len().checked_add(1)?).ok()?;
    let total = EXTENDED_MSG_HDR_SIZE
        .checked_add(RESPONSE_BODY_SIZE)?
        .checked_add(cch_key as usize)?;
    if total > crate::net_queue::MAX_PENDING_PACKET_SIZE {
        return None;
    }
    let mut response = vec![0u8; total];
    response[..EXTENDED_MSG_HDR_SIZE].copy_from_slice(&request[..EXTENDED_MSG_HDR_SIZE]);
    write_u32_le(&mut response, 0, EMSG_CLIENT_GET_LEGACY_GAME_KEY_RESPONSE);
    let job_source = read_u64_le(request, 15)?;
    write_u64_le(&mut response, 7, job_source);
    write_u64_le(&mut response, 15, GID_NIL);
    let body = EXTENDED_MSG_HDR_SIZE;
    write_u32_le(&mut response, body, app_id);
    write_u32_le(&mut response, body + 4, ERESULT_OK);
    write_u32_le(&mut response, body + 8, cch_key);
    let key_offset = body + RESPONSE_BODY_SIZE;
    response[key_offset..key_offset + key.len()].copy_from_slice(key.as_bytes());
    Some(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request_frame(app_id: u32, steam_id: u64, job_source: u64) -> Vec<u8> {
        let mut frame = vec![0u8; EXTENDED_MSG_HDR_SIZE + REQUEST_BODY_SIZE];
        write_u32_le(&mut frame, 0, EMSG_CLIENT_GET_LEGACY_GAME_KEY);
        frame[4] = 36;
        frame[5..7].copy_from_slice(&1u16.to_le_bytes());
        write_u64_le(&mut frame, 15, job_source);
        write_u64_le(&mut frame, 24, steam_id);
        write_u32_le(&mut frame, EXTENDED_MSG_HDR_SIZE, app_id);
        frame
    }

    #[test]
    fn synthesized_key_is_deterministic_and_formatted() {
        let a = synthesize(730, 12345);
        let b = synthesize(730, 12345);
        assert_eq!(a, b);
        assert_eq!(a.len(), 19);
        assert_eq!(a.as_bytes()[4], b'-');
        assert_eq!(a.as_bytes()[9], b'-');
        assert_eq!(a.as_bytes()[14], b'-');
        assert!(a
            .bytes()
            .filter(|byte| *byte != b'-')
            .all(|byte| ALPHABET.contains(&byte)));
        assert_ne!(a, synthesize(731, 12345));
        assert_ne!(a, synthesize(730, 12346));
    }

    #[test]
    fn unmanaged_app_passes_through() {
        crate::net_queue::clear();
        let frame = request_frame(999_999, 76561198028121353, 7);
        assert!(matches!(
            handle_send_frame_with(2, &frame, |_| false),
            SendRewrite::Passthrough
        ));
        assert!(crate::net_queue::drain().is_empty());
    }

    #[test]
    fn managed_app_answers_with_override_and_suppresses() {
        crate::net_queue::clear();
        replace_legacy_cd_keys([(4242, "AAAA-BBBB-CCCC-DDDD".to_owned())]);
        let frame = request_frame(4242, 76561198028121353, 0x1122_3344);
        assert!(matches!(
            handle_send_frame_with(2, &frame, |id| id == 4242),
            SendRewrite::Suppress
        ));
        let drained = crate::net_queue::drain();
        assert_eq!(drained.len(), 1);
        let response = &drained[0].packet;
        assert_eq!(read_u32_le(response, 0), Some(785));
        assert_eq!(read_u64_le(response, 7), Some(0x1122_3344));
        assert_eq!(read_u64_le(response, 15), Some(GID_NIL));
        let body = EXTENDED_MSG_HDR_SIZE;
        assert_eq!(read_u32_le(response, body), Some(4242));
        assert_eq!(read_u32_le(response, body + 4), Some(ERESULT_OK));
        assert_eq!(read_u32_le(response, body + 8), Some(20));
        assert_eq!(&response[body + 12..body + 12 + 19], b"AAAA-BBBB-CCCC-DDDD");
        assert_eq!(response[body + 12 + 19], 0);
        replace_legacy_cd_keys([]);
    }

    #[test]
    fn managed_app_without_override_uses_synthesized_key() {
        crate::net_queue::clear();
        replace_legacy_cd_keys([]);
        let frame = request_frame(4242, 76561198028121353, 9);
        assert!(matches!(
            handle_send_frame_with(2, &frame, |id| id == 4242),
            SendRewrite::Suppress
        ));
        let drained = crate::net_queue::drain();
        assert_eq!(drained.len(), 1);
        let response = &drained[0].packet;
        let body = EXTENDED_MSG_HDR_SIZE;
        let cch = read_u32_le(response, body + 8).unwrap() as usize;
        assert_eq!(cch, 20);
        let key = std::str::from_utf8(&response[body + 12..body + 12 + 19]).unwrap();
        assert_eq!(key, synthesize(4242, 76561198028121353u64 as u32));
    }

    #[test]
    fn proto_frame_is_ignored() {
        let mut frame = request_frame(4242, 1, 1);
        write_u32_le(&mut frame, 0, EMSG_CLIENT_GET_LEGACY_GAME_KEY | PROTO_FLAG);
        assert!(matches!(
            handle_send_frame_with(2, &frame, |_| true),
            SendRewrite::Passthrough
        ));
    }
}
