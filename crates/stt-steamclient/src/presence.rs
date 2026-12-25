//! 出站 CMsgClientGamesPlayed 改写: 在线修复名称与家庭共享过滤.
//!
//! 对照上游 `Hooks_NetPacket_OnlineFix`: `-onlinefix` 的 480 条目把
//! `game_extra_info` 换成真实游戏名; 配置 `[family_share]` 后从上报里摘掉
//! 指定 AppID, 避免服务器给这些游戏建立共享租约.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, RwLock};

use stt_core::AppId;
use stt_metadata::PatternStore;

use crate::wire::{encode_varint, parse_field, WireValue};

const BINARY_OPCODE: u32 = 2;
const PROTO_FLAG: u32 = 0x8000_0000;
const EMSG_CLIENT_GAMES_PLAYED: u32 = 742;
const EMSG_CLIENT_GAMES_PLAYED_WITH_DATA_BLOB: u32 = 5410;
const FRAME_HEADER_SIZE: usize = 8;
const MAX_PROTO_HEADER_SIZE: usize = 1024;
const MAX_BODY_SIZE: usize = 65_536;
const MAX_PLAIN_APP_ID: AppId = 0x00FF_FFFF;
const ONLINE_FIX_APP_ID: AppId = crate::onlinefix::ONLINE_FIX_APP_ID;

const FIELD_GAMES_PLAYED: u32 = 1;
const FIELD_GAME_ID: u32 = 2;
const FIELD_GAME_EXTRA_INFO: u32 = 7;

static PRESENCE_BROADCAST: AtomicBool = AtomicBool::new(true);
static FAMILY_SHARE_APPS: OnceLock<RwLock<HashSet<AppId>>> = OnceLock::new();
static GAME_NAME_ROOT: OnceLock<PathBuf> = OnceLock::new();
static GAME_NAME_CACHE: OnceLock<Mutex<HashMap<AppId, Option<String>>>> = OnceLock::new();

/// 出站帧改写结果.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresenceRewrite {
    Passthrough,
    Rewritten {
        packet: Vec<u8>,
        renamed: usize,
        removed: usize,
    },
}

#[derive(Debug, Clone, Copy)]
struct GamesPlayedContext<'a> {
    broadcast: bool,
    onlinefix_real_app_id: Option<AppId>,
    game_name: Option<&'a str>,
    family_share_app_ids: &'a HashSet<AppId>,
}

fn emit_log(line: &str) {
    crate::ipc::hooks::emit_log(line);
}

/// 开关好友播报的名称改写; `false` 时保留 Steam 原生上报.
pub fn set_presence_broadcast(enabled: bool) {
    PRESENCE_BROADCAST.store(enabled, Ordering::Relaxed);
}

/// 替换家庭共享过滤名单; 非法值 (0/480/超 24 位) 丢弃, 返回生效数量.
pub fn replace_family_share_apps(app_ids: impl IntoIterator<Item = AppId>) -> usize {
    let sanitized = sanitize_family_share_apps(app_ids);
    let count = sanitized.len();
    *family_share_apps()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = sanitized;
    count
}

/// 设置 Steam 根目录, 用于从 appmanifest 读取游戏名.
pub fn set_game_name_root(root: &Path) {
    let _ = GAME_NAME_ROOT.set(root.to_path_buf());
}

/// 安装出站 presence 改写 hook (共享 BBuildAndAsyncSendFrame 发送 hook).
pub fn try_install_presence_net_hook(patterns: &PatternStore) -> Result<(), String> {
    crate::net_send::try_install_presence_consumer(patterns)
}

pub fn is_presence_net_hook_attached() -> bool {
    crate::net_send::is_presence_attached()
}

fn family_share_apps() -> &'static RwLock<HashSet<AppId>> {
    FAMILY_SHARE_APPS.get_or_init(|| RwLock::new(HashSet::new()))
}

fn game_name_cache() -> &'static Mutex<HashMap<AppId, Option<String>>> {
    GAME_NAME_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn sanitize_family_share_apps(app_ids: impl IntoIterator<Item = AppId>) -> HashSet<AppId> {
    app_ids
        .into_iter()
        .filter(|&id| id != 0 && id <= MAX_PLAIN_APP_ID && id != ONLINE_FIX_APP_ID)
        .collect()
}

/// 处理一帧出站数据; 非 742/5410 二进制帧直接透传.
pub fn rewrite_presence_frame(opcode: u32, packet: &[u8]) -> PresenceRewrite {
    let broadcast = PRESENCE_BROADCAST.load(Ordering::Relaxed);
    let onlinefix_real = crate::onlinefix::real_app_id().filter(|&id| id != ONLINE_FIX_APP_ID);
    let game_name = if broadcast {
        onlinefix_real.and_then(game_name_for)
    } else {
        None
    };
    let family = family_share_apps()
        .read()
        .unwrap_or_else(PoisonError::into_inner);
    let ctx = GamesPlayedContext {
        broadcast,
        onlinefix_real_app_id: onlinefix_real,
        game_name: game_name.as_deref(),
        family_share_app_ids: &family,
    };
    let rewrite = rewrite_games_played_frame(opcode, packet, &ctx);
    drop(family);
    if let PresenceRewrite::Rewritten {
        renamed, removed, ..
    } = &rewrite
    {
        if *renamed > 0 {
            emit_log(&format!(
                "onlinefix_presence_renamed app={ONLINE_FIX_APP_ID} real={} name_len={}",
                onlinefix_real.unwrap_or(0),
                game_name.as_deref().map_or(0, str::len)
            ));
        }
        if *removed > 0 {
            emit_log(&format!("family_share_filtered removed={removed}"));
        }
    }
    rewrite
}

fn rewrite_games_played_frame(
    opcode: u32,
    packet: &[u8],
    ctx: &GamesPlayedContext<'_>,
) -> PresenceRewrite {
    if opcode != BINARY_OPCODE || packet.len() < FRAME_HEADER_SIZE {
        return PresenceRewrite::Passthrough;
    }
    let Some(message) = read_u32_le(packet, 0) else {
        return PresenceRewrite::Passthrough;
    };
    if message & PROTO_FLAG == 0 {
        return PresenceRewrite::Passthrough;
    }
    let emsg = message & !PROTO_FLAG;
    if emsg != EMSG_CLIENT_GAMES_PLAYED && emsg != EMSG_CLIENT_GAMES_PLAYED_WITH_DATA_BLOB {
        return PresenceRewrite::Passthrough;
    }
    let Some(header_size) = read_u32_le(packet, 4).and_then(|value| usize::try_from(value).ok())
    else {
        return PresenceRewrite::Passthrough;
    };
    if header_size > MAX_PROTO_HEADER_SIZE {
        return PresenceRewrite::Passthrough;
    }
    let Some(body_offset) = FRAME_HEADER_SIZE.checked_add(header_size) else {
        return PresenceRewrite::Passthrough;
    };
    if body_offset > packet.len() || packet.len() - body_offset > MAX_BODY_SIZE {
        return PresenceRewrite::Passthrough;
    }
    let Some((body, renamed, removed)) = rewrite_games_played_body(&packet[body_offset..], ctx)
    else {
        return PresenceRewrite::Passthrough;
    };
    if body.len() > MAX_BODY_SIZE {
        return PresenceRewrite::Passthrough;
    }
    let Some(new_size) = body_offset.checked_add(body.len()) else {
        return PresenceRewrite::Passthrough;
    };
    let mut rewritten = Vec::with_capacity(new_size);
    rewritten.extend_from_slice(&packet[..body_offset]);
    rewritten.extend_from_slice(&body);
    PresenceRewrite::Rewritten {
        packet: rewritten,
        renamed,
        removed,
    }
}

fn rewrite_games_played_body(
    body: &[u8],
    ctx: &GamesPlayedContext<'_>,
) -> Option<(Vec<u8>, usize, usize)> {
    let mut cursor = 0;
    let mut output = Vec::with_capacity(body.len());
    let mut renamed = 0;
    let mut removed = 0;
    while cursor < body.len() {
        let field = parse_field(body, &mut cursor)?;
        if field.number != FIELD_GAMES_PLAYED || field.wire_type != 2 {
            output.extend_from_slice(&body[field.start..field.end]);
            continue;
        }
        let WireValue::Bytes(entry) = field.value else {
            output.extend_from_slice(&body[field.start..field.end]);
            continue;
        };
        match rewrite_game_played(entry, ctx) {
            GamePlayedRewrite::Keep => output.extend_from_slice(&body[field.start..field.end]),
            GamePlayedRewrite::Drop => removed += 1,
            GamePlayedRewrite::Rename(new_entry) => {
                encode_varint(u64::from((FIELD_GAMES_PLAYED << 3) | 2), &mut output);
                encode_varint(new_entry.len() as u64, &mut output);
                output.extend_from_slice(&new_entry);
                renamed += 1;
            }
        }
    }
    (renamed > 0 || removed > 0).then_some((output, renamed, removed))
}

enum GamePlayedRewrite {
    Keep,
    Drop,
    Rename(Vec<u8>),
}

fn rewrite_game_played(entry: &[u8], ctx: &GamesPlayedContext<'_>) -> GamePlayedRewrite {
    let mut cursor = 0;
    let mut game_id: Option<u64> = None;
    while cursor < entry.len() {
        let Some(field) = parse_field(entry, &mut cursor) else {
            return GamePlayedRewrite::Keep;
        };
        if field.number == FIELD_GAME_ID && field.wire_type == 1 && field.end == field.tag_end + 8 {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&entry[field.tag_end..field.end]);
            game_id = Some(u64::from_le_bytes(bytes));
        }
    }
    let Some(game_id) = game_id else {
        return GamePlayedRewrite::Keep;
    };
    let low_app_id = (game_id & 0xFFFF_FFFF) as AppId;
    // 只处理普通 Steam 游戏 (type/mod 为 0), 快捷方式低位相同不能误删.
    if (game_id >> 24) == 0 && ctx.family_share_app_ids.contains(&low_app_id) {
        return GamePlayedRewrite::Drop;
    }
    if ctx.broadcast
        && low_app_id == ONLINE_FIX_APP_ID
        && ctx
            .onlinefix_real_app_id
            .is_some_and(|id| id != 0 && id != ONLINE_FIX_APP_ID)
    {
        if let Some(name) = ctx.game_name.filter(|name| !name.is_empty()) {
            if let Some(rewritten) = rewrite_game_extra_info(entry, name) {
                return GamePlayedRewrite::Rename(rewritten);
            }
        }
    }
    GamePlayedRewrite::Keep
}

fn rewrite_game_extra_info(entry: &[u8], name: &str) -> Option<Vec<u8>> {
    let mut cursor = 0;
    let mut output = Vec::with_capacity(entry.len().saturating_add(name.len()).saturating_add(8));
    let mut replaced = false;
    while cursor < entry.len() {
        let field = parse_field(entry, &mut cursor)?;
        if field.number == FIELD_GAME_EXTRA_INFO && field.wire_type == 2 {
            encode_varint(u64::from((FIELD_GAME_EXTRA_INFO << 3) | 2), &mut output);
            encode_varint(name.len() as u64, &mut output);
            output.extend_from_slice(name.as_bytes());
            replaced = true;
        } else {
            output.extend_from_slice(&entry[field.start..field.end]);
        }
    }
    if !replaced {
        encode_varint(u64::from((FIELD_GAME_EXTRA_INFO << 3) | 2), &mut output);
        encode_varint(name.len() as u64, &mut output);
        output.extend_from_slice(name.as_bytes());
    }
    Some(output)
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

fn game_name_for(app_id: AppId) -> Option<String> {
    let root = GAME_NAME_ROOT.get()?;
    {
        let cache = game_name_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = cache.get(&app_id) {
            return cached.clone();
        }
    }
    let found = lookup_steam_app_name(root, app_id);
    let mut cache = game_name_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    cache.insert(app_id, found.clone());
    found
}

fn lookup_steam_app_name(steam_root: &Path, app_id: AppId) -> Option<String> {
    if app_id == 0 {
        return None;
    }
    let manifest = format!("appmanifest_{app_id}.acf");
    let direct = steam_root.join("steamapps").join(&manifest);
    if let Some(name) = parse_appmanifest_name_file(&direct) {
        return Some(name);
    }
    let library_file = steam_root.join("steamapps").join("libraryfolders.vdf");
    let text = std::fs::read_to_string(library_file).ok()?;
    for library in vdf_values(&text, "path", None) {
        let candidate = Path::new(&library).join("steamapps").join(&manifest);
        if let Some(name) = parse_appmanifest_name_file(&candidate) {
            return Some(name);
        }
    }
    None
}

fn parse_appmanifest_name_file(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    vdf_values(&text, "name", Some(1)).into_iter().next()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VdfToken {
    Str(String),
    Open,
    Close,
}

fn tokenize_vdf(text: &str) -> Vec<VdfToken> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '{' {
            tokens.push(VdfToken::Open);
            i += 1;
            continue;
        }
        if ch == '}' {
            tokens.push(VdfToken::Close);
            i += 1;
            continue;
        }
        if ch == '"' {
            i += 1;
            let mut out = String::new();
            while i < chars.len() {
                let current = chars[i];
                i += 1;
                if current == '\\' {
                    if i < chars.len() {
                        let esc = chars[i];
                        i += 1;
                        match esc {
                            '\\' => out.push('\\'),
                            '"' => out.push('"'),
                            'n' => out.push('\n'),
                            't' => out.push('\t'),
                            other => {
                                out.push('\\');
                                out.push(other);
                            }
                        }
                    }
                } else if current == '"' {
                    break;
                } else {
                    out.push(current);
                }
            }
            tokens.push(VdfToken::Str(out));
            continue;
        }
        i += 1;
    }
    tokens
}

fn vdf_values(text: &str, key: &str, depth: Option<usize>) -> Vec<String> {
    let mut values = Vec::new();
    let mut depth_now = 0usize;
    let mut pending_key: Option<String> = None;
    for token in tokenize_vdf(text) {
        match token {
            VdfToken::Open => {
                depth_now += 1;
                pending_key = None;
            }
            VdfToken::Close => {
                depth_now = depth_now.saturating_sub(1);
                pending_key = None;
            }
            VdfToken::Str(value) => {
                if let Some(current_key) = pending_key.take() {
                    if current_key == key && depth.is_none_or(|wanted| wanted == depth_now) {
                        values.push(value);
                    }
                } else {
                    pending_key = Some(value);
                }
            }
        }
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag_varint(number: u32, value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        encode_varint(u64::from(number << 3), &mut out);
        encode_varint(value, &mut out);
        out
    }

    fn tag_bytes(number: u32, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_varint(u64::from((number << 3) | 2), &mut out);
        encode_varint(bytes.len() as u64, &mut out);
        out.extend_from_slice(bytes);
        out
    }

    fn tag_fixed64(number: u32, value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        encode_varint(u64::from((number << 3) | 1), &mut out);
        out.extend_from_slice(&value.to_le_bytes());
        out
    }

    fn game_entry(game_id: u64, extra: Option<&str>, owner: Option<u32>) -> Vec<u8> {
        let mut out = tag_fixed64(FIELD_GAME_ID, game_id);
        if let Some(extra) = extra {
            out.extend_from_slice(&tag_bytes(FIELD_GAME_EXTRA_INFO, extra.as_bytes()));
        }
        if let Some(owner) = owner {
            out.extend_from_slice(&tag_varint(12, u64::from(owner)));
        }
        out
    }

    fn games_body(entries: &[Vec<u8>], os_type: Option<u32>) -> Vec<u8> {
        let mut out = Vec::new();
        if let Some(os_type) = os_type {
            out.extend_from_slice(&tag_varint(2, u64::from(os_type)));
        }
        for entry in entries {
            out.extend_from_slice(&tag_bytes(FIELD_GAMES_PLAYED, entry));
        }
        out
    }

    fn frame(emsg: u32, header: &[u8], body: &[u8]) -> Vec<u8> {
        let mut packet = Vec::new();
        packet.extend_from_slice(&(emsg | PROTO_FLAG).to_le_bytes());
        packet.extend_from_slice(&(header.len() as u32).to_le_bytes());
        packet.extend_from_slice(header);
        packet.extend_from_slice(body);
        packet
    }

    fn empty_family() -> HashSet<AppId> {
        HashSet::new()
    }

    #[test]
    fn onlinefix_480_entry_is_renamed() {
        let family = empty_family();
        let ctx = GamesPlayedContext {
            broadcast: true,
            onlinefix_real_app_id: Some(1_903_340),
            game_name: Some("Real Game"),
            family_share_app_ids: &family,
        };
        let header = [0xAA, 0xBB];
        let body = games_body(&[game_entry(480, Some("Spacewar"), Some(55))], Some(1));
        let packet = frame(EMSG_CLIENT_GAMES_PLAYED, &header, &body);
        let expected_body = games_body(&[game_entry(480, Some("Real Game"), Some(55))], Some(1));
        let expected = frame(EMSG_CLIENT_GAMES_PLAYED, &header, &expected_body);
        assert_eq!(
            rewrite_games_played_frame(BINARY_OPCODE, &packet, &ctx),
            PresenceRewrite::Rewritten {
                packet: expected,
                renamed: 1,
                removed: 0,
            }
        );
    }

    #[test]
    fn missing_extra_info_is_appended() {
        let family = empty_family();
        let ctx = GamesPlayedContext {
            broadcast: true,
            onlinefix_real_app_id: Some(1_903_340),
            game_name: Some("Real Game"),
            family_share_app_ids: &family,
        };
        let body = games_body(&[game_entry(480, None, None)], None);
        let packet = frame(EMSG_CLIENT_GAMES_PLAYED_WITH_DATA_BLOB, &[], &body);
        let expected_body = games_body(&[game_entry(480, Some("Real Game"), None)], None);
        let expected = frame(EMSG_CLIENT_GAMES_PLAYED_WITH_DATA_BLOB, &[], &expected_body);
        assert_eq!(
            rewrite_games_played_frame(BINARY_OPCODE, &packet, &ctx),
            PresenceRewrite::Rewritten {
                packet: expected,
                renamed: 1,
                removed: 0,
            }
        );
    }

    #[test]
    fn broadcast_off_or_missing_name_is_passthrough() {
        let family = empty_family();
        let body = games_body(&[game_entry(480, Some("Spacewar"), None)], None);
        let packet = frame(EMSG_CLIENT_GAMES_PLAYED, &[], &body);
        let off_ctx = GamesPlayedContext {
            broadcast: false,
            onlinefix_real_app_id: Some(1_903_340),
            game_name: Some("Real Game"),
            family_share_app_ids: &family,
        };
        assert_eq!(
            rewrite_games_played_frame(BINARY_OPCODE, &packet, &off_ctx),
            PresenceRewrite::Passthrough
        );
        let unnamed_ctx = GamesPlayedContext {
            broadcast: true,
            onlinefix_real_app_id: Some(1_903_340),
            game_name: None,
            family_share_app_ids: &family,
        };
        assert_eq!(
            rewrite_games_played_frame(BINARY_OPCODE, &packet, &unnamed_ctx),
            PresenceRewrite::Passthrough
        );
    }

    #[test]
    fn family_share_removes_only_plain_app_entries() {
        let family = HashSet::from([42u32]);
        let ctx = GamesPlayedContext {
            broadcast: false,
            onlinefix_real_app_id: None,
            game_name: None,
            family_share_app_ids: &family,
        };
        let shortcut = (2u64 << 24) | 42;
        let modded = (1u64 << 32) | 42;
        let entries = [
            game_entry(42, None, None),
            game_entry(77, None, None),
            game_entry(shortcut, None, None),
            game_entry(modded, None, None),
        ];
        let body = games_body(&entries, None);
        let packet = frame(EMSG_CLIENT_GAMES_PLAYED, &[], &body);
        let kept = games_body(&entries[1..], None);
        let expected = frame(EMSG_CLIENT_GAMES_PLAYED, &[], &kept);
        assert_eq!(
            rewrite_games_played_frame(BINARY_OPCODE, &packet, &ctx),
            PresenceRewrite::Rewritten {
                packet: expected,
                renamed: 0,
                removed: 1,
            }
        );
    }

    #[test]
    fn rename_and_family_filter_combine() {
        let family = HashSet::from([42u32]);
        let ctx = GamesPlayedContext {
            broadcast: true,
            onlinefix_real_app_id: Some(1_903_340),
            game_name: Some("Real Game"),
            family_share_app_ids: &family,
        };
        let body = games_body(
            &[
                game_entry(480, Some("Spacewar"), None),
                game_entry(42, None, None),
            ],
            None,
        );
        let packet = frame(EMSG_CLIENT_GAMES_PLAYED, &[], &body);
        let expected_body = games_body(&[game_entry(480, Some("Real Game"), None)], None);
        let expected = frame(EMSG_CLIENT_GAMES_PLAYED, &[], &expected_body);
        assert_eq!(
            rewrite_games_played_frame(BINARY_OPCODE, &packet, &ctx),
            PresenceRewrite::Rewritten {
                packet: expected,
                renamed: 1,
                removed: 1,
            }
        );
    }

    #[test]
    fn unrelated_frames_are_passthrough() {
        let family = empty_family();
        let ctx = GamesPlayedContext {
            broadcast: true,
            onlinefix_real_app_id: Some(1_903_340),
            game_name: Some("Real Game"),
            family_share_app_ids: &family,
        };
        let body = games_body(&[game_entry(480, Some("Spacewar"), None)], None);
        let packet = frame(EMSG_CLIENT_GAMES_PLAYED, &[], &body);
        assert_eq!(
            rewrite_games_played_frame(1, &packet, &ctx),
            PresenceRewrite::Passthrough
        );
        let other_emsg = frame(8903, &[], &body);
        assert_eq!(
            rewrite_games_played_frame(BINARY_OPCODE, &other_emsg, &ctx),
            PresenceRewrite::Passthrough
        );
        let mut non_proto = packet.clone();
        non_proto[0..4].copy_from_slice(&EMSG_CLIENT_GAMES_PLAYED.to_le_bytes());
        assert_eq!(
            rewrite_games_played_frame(BINARY_OPCODE, &non_proto, &ctx),
            PresenceRewrite::Passthrough
        );
        assert_eq!(
            rewrite_games_played_frame(BINARY_OPCODE, &packet[..4], &ctx),
            PresenceRewrite::Passthrough
        );
    }

    #[test]
    fn family_share_ids_are_sanitized() {
        let kept =
            sanitize_family_share_apps([0, 480, 42, 42, MAX_PLAIN_APP_ID, MAX_PLAIN_APP_ID + 1]);
        assert_eq!(kept, HashSet::from([42, MAX_PLAIN_APP_ID]));
    }

    #[test]
    fn appmanifest_name_reads_top_level_name_only() {
        let text = "\"AppState\"\n{\n\t\"appid\"\t\t\"42\"\n\t\"name\"\t\t\"My \\\"Game\\\"\"\n\t\"InstalledDepots\"\n\t{\n\t\t\"name\"\t\t\"ignored\"\n\t}\n}\n";
        assert_eq!(
            vdf_values(text, "name", Some(1)),
            vec!["My \"Game\"".to_string()]
        );
    }

    #[test]
    fn library_folders_paths_are_collected() {
        let text = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Games\\\\Steam\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\SteamLib\"\n\t}\n}\n";
        assert_eq!(
            vdf_values(text, "path", None),
            vec!["C:\\Games\\Steam".to_string(), "D:\\SteamLib".to_string()]
        );
    }

    #[test]
    fn lookup_reads_root_and_library_manifests() {
        let root = tempfile::tempdir().unwrap();
        let steamapps = root.path().join("steamapps");
        std::fs::create_dir_all(&steamapps).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_42.acf"),
            "\"AppState\"\n{\n\t\"name\"\t\t\"Root Game\"\n}\n",
        )
        .unwrap();
        assert_eq!(
            lookup_steam_app_name(root.path(), 42),
            Some("Root Game".to_string())
        );
        assert_eq!(lookup_steam_app_name(root.path(), 43), None);

        let library = tempfile::tempdir().unwrap();
        let lib_steamapps = library.path().join("steamapps");
        std::fs::create_dir_all(&lib_steamapps).unwrap();
        std::fs::write(
            lib_steamapps.join("appmanifest_77.acf"),
            "\"AppState\"\n{\n\t\"name\"\t\t\"Library Game\"\n}\n",
        )
        .unwrap();
        let path_text = library.path().to_string_lossy().replace('\\', "\\\\");
        std::fs::write(
            steamapps.join("libraryfolders.vdf"),
            format!("\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{path_text}\"\n\t}}\n}}\n"),
        )
        .unwrap();
        assert_eq!(
            lookup_steam_app_name(root.path(), 77),
            Some("Library Game".to_string())
        );
    }
}
