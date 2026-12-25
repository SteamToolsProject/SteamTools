//! 出站/入站网络帧改写: 在线修复名称, 家庭共享过滤与 PersonaState 注入.
//!
//! 对照上游 `Hooks_NetPacket.cpp`: `-onlinefix` 的 480 条目把
//! `game_extra_info` 换成真实游戏名; 配置 `[family_share]` 后摘掉指定 AppID;
//! 假许可游戏用 shortcut / 480 的 CGameID 重写 Rich Presence 上报, 并缓存
//! 自身 PersonaState 做本地注入.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, RwLock};

use stt_core::AppId;
use stt_metadata::PatternStore;

use crate::persona::{self, PersonaGameState};
use crate::wire::{encode_varint, parse_field, WireValue};

const BINARY_OPCODE: u32 = 2;
const PROTO_FLAG: u32 = 0x8000_0000;
const EMSG_CLIENT_GAMES_PLAYED: u32 = 742;
const EMSG_CLIENT_GAMES_PLAYED_WITH_DATA_BLOB: u32 = 5410;
const EMSG_CLIENT_PERSONA_STATE: u32 = 766;
const EMSG_CLIENT_RICH_PRESENCE_UPLOAD: u32 = 7501;
const EMSG_SERVICE_METHOD_RESPONSE: u32 = 147;
const EMSG_CLIENT_SHARED_LIBRARY_STOP_PLAYING: u32 = 9406;
const NOTIFY_RUNNING_APPS_JOB: &[u8] = b"NotifyRunningApps";
const FRAME_HEADER_SIZE: usize = 8;
const MAX_PROTO_HEADER_SIZE: usize = 1024;
const MAX_BODY_SIZE: usize = 65_536;
const MAX_PLAIN_APP_ID: AppId = 0x00FF_FFFF;
const ONLINE_FIX_APP_ID: AppId = crate::onlinefix::ONLINE_FIX_APP_ID;

const FIELD_GAMES_PLAYED: u32 = 1;
const FIELD_GAME_ID: u32 = 2;
const FIELD_GAME_EXTRA_INFO: u32 = 7;
const FIELD_OWNER_ID: u32 = 12;
const FIELD_RICH_PRESENCE_UPLOAD_KV: u32 = 1;
const SHORTCUT_MARKER: [u8; 7] = [0x02, b'a', b'p', b'p', b'i', b'd', 0x00];

static PRESENCE_BROADCAST: AtomicBool = AtomicBool::new(true);
static FAMILY_SHARE_APPS: OnceLock<RwLock<HashSet<AppId>>> = OnceLock::new();
static GAME_NAME_ROOT: OnceLock<PathBuf> = OnceLock::new();
static GAME_NAME_CACHE: OnceLock<Mutex<HashMap<AppId, Option<String>>>> = OnceLock::new();
static PRESENCE_RUNTIME: OnceLock<Mutex<PresenceRuntime>> = OnceLock::new();

#[derive(Default)]
struct PresenceRuntime {
    local_steam_id: u64,
    playing_app_id: AppId,
    rp_kvs: HashMap<AppId, Vec<(String, String)>>,
    self_header: Option<Vec<u8>>,
    self_body: Option<Vec<u8>>,
    shortcuts: Option<Option<u64>>,
}

/// 出站帧改写结果.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresenceRewrite {
    Passthrough,
    Rewritten {
        packet: Vec<u8>,
        renamed: usize,
        removed: usize,
        rich_renamed: usize,
    },
}

#[derive(Debug, Clone, Copy)]
struct GamesPlayedContext<'a> {
    broadcast: bool,
    onlinefix_real_app_id: Option<AppId>,
    game_name: Option<&'a str>,
    family_share_app_ids: &'a HashSet<AppId>,
}

#[derive(Debug, Clone, Copy)]
struct RichPresenceTail<'a> {
    app_id: AppId,
    game_id: u64,
    game_name: &'a str,
}

#[derive(Debug, Clone, Copy)]
struct ProtoFrame<'a> {
    emsg: u32,
    header: &'a [u8],
    body: &'a [u8],
}

fn presence_runtime() -> &'static Mutex<PresenceRuntime> {
    PRESENCE_RUNTIME.get_or_init(|| Mutex::new(PresenceRuntime::default()))
}

fn unpack_proto_frame(packet: &[u8]) -> Option<ProtoFrame<'_>> {
    if packet.len() < FRAME_HEADER_SIZE {
        return None;
    }
    let message = read_u32_le(packet, 0)?;
    if message & PROTO_FLAG == 0 {
        return None;
    }
    let header_size = read_u32_le(packet, 4).and_then(|value| usize::try_from(value).ok())?;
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

fn build_proto_frame(emsg: u32, header: &[u8], body: &[u8]) -> Option<Vec<u8>> {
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

/// 安装 presence 网络 hook: 先挂 RecvPkt (PersonaState), 再挂发送 hook.
///
/// RecvPkt 缺 pattern 只影响本地 PersonaState 注入, 不影响出站改写.
pub fn try_install_presence_net_hook(patterns: &PatternStore) -> Result<(), String> {
    let recv_result = crate::net_recv::try_install_presence_consumer(patterns);
    crate::net_send::try_install_presence_consumer(patterns)?;
    if let Err(error) = recv_result {
        emit_log(&format!("presence_recv=skipped {error}"));
    }
    Ok(())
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

/// 处理一帧出站数据; 只处理二进制 proto 帧.
pub fn rewrite_presence_frame(opcode: u32, packet: &[u8]) -> PresenceRewrite {
    if opcode != BINARY_OPCODE {
        return PresenceRewrite::Passthrough;
    }
    let Some(frame) = unpack_proto_frame(packet) else {
        return PresenceRewrite::Passthrough;
    };
    match frame.emsg {
        EMSG_CLIENT_GAMES_PLAYED | EMSG_CLIENT_GAMES_PLAYED_WITH_DATA_BLOB => {
            handle_games_played_send(packet, frame)
        }
        EMSG_CLIENT_RICH_PRESENCE_UPLOAD => {
            handle_rich_presence_upload(frame.body);
            PresenceRewrite::Passthrough
        }
        _ => PresenceRewrite::Passthrough,
    }
}

fn handle_games_played_send(packet: &[u8], frame: ProtoFrame<'_>) -> PresenceRewrite {
    let broadcast = PRESENCE_BROADCAST.load(Ordering::Relaxed);
    let Some(entry_app_ids) = games_played_app_ids(frame.body) else {
        return PresenceRewrite::Passthrough;
    };
    let topmost = entry_app_ids.last().copied().unwrap_or(0);
    let header_steam_id = persona::extract_header_steam_id(frame.header);

    let (new_tracked, old_tracked) = {
        let mut rt = presence_runtime()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(steam_id) = header_steam_id {
            rt.local_steam_id = steam_id;
        }
        let new_tracked =
            if topmost != 0 && topmost != ONLINE_FIX_APP_ID && crate::hooks::is_configured(topmost)
            {
                topmost
            } else {
                0
            };
        let old = rt.playing_app_id;
        rt.playing_app_id = new_tracked;
        (new_tracked, old)
    };
    if let Some(steam_id) = header_steam_id {
        crate::cloud::set_cloud_account_id((steam_id & 0xFFFF_FFFF) as u32);
    }
    if old_tracked != new_tracked {
        if old_tracked != 0 {
            crate::cloud::notify_cloud_app_running(old_tracked, false);
        }
        if new_tracked != 0 {
            crate::cloud::notify_cloud_app_running(new_tracked, true);
        }
        emit_log(&format!(
            "presence_tracking app={new_tracked} previous={old_tracked}"
        ));
        if broadcast {
            if new_tracked != 0 {
                let name = game_name_for(new_tracked);
                schedule_inject(new_tracked, name);
            } else if topmost == 0 {
                schedule_inject(0, None);
            }
        }
    }

    let onlinefix_real = crate::onlinefix::real_app_id().filter(|&id| id != ONLINE_FIX_APP_ID);
    let game_name = if broadcast {
        onlinefix_real.and_then(game_name_for)
    } else {
        None
    };
    let tracked_name = if broadcast
        && new_tracked != 0
        && topmost == new_tracked
        && !crate::hooks::is_native_owned(new_tracked)
    {
        game_name_for(new_tracked)
    } else {
        None
    };
    let rich_presence_tail = tracked_name.as_deref().map(|name| {
        let game_id = shortcut_game_id().unwrap_or(u64::from(ONLINE_FIX_APP_ID));
        RichPresenceTail {
            app_id: new_tracked,
            game_id,
            game_name: name,
        }
    });
    let family = family_share_apps()
        .read()
        .unwrap_or_else(PoisonError::into_inner);
    let ctx = GamesPlayedContext {
        broadcast,
        onlinefix_real_app_id: onlinefix_real,
        game_name: game_name.as_deref(),
        family_share_app_ids: &family,
    };
    let rewrite =
        rewrite_games_played_frame_with_tail(BINARY_OPCODE, packet, &ctx, rich_presence_tail);
    drop(family);
    if let PresenceRewrite::Rewritten {
        renamed,
        removed,
        rich_renamed,
        ..
    } = &rewrite
    {
        if *renamed > 0 {
            emit_log(&format!(
                "onlinefix_presence_renamed app={ONLINE_FIX_APP_ID} real={} name_len={}",
                onlinefix_real.unwrap_or(0),
                game_name.as_deref().map_or(0, str::len)
            ));
        }
        if *rich_renamed > 0 {
            let tail = rich_presence_tail;
            emit_log(&format!(
                "presence_rich_renamed app={} game_id=0x{:016x}",
                tail.map_or(0, |item| item.app_id),
                tail.map_or(0, |item| item.game_id)
            ));
        }
        if *removed > 0 {
            emit_log(&format!("family_share_filtered removed={removed}"));
        }
    }
    rewrite
}

fn handle_rich_presence_upload(body: &[u8]) {
    let Some(kv_bytes) = rich_presence_kv_bytes(body) else {
        return;
    };
    let playing = {
        let rt = presence_runtime()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if rt.local_steam_id == 0 || rt.playing_app_id == 0 {
            return;
        }
        rt.playing_app_id
    };
    let kvs = persona::extract_string_kvs(kv_bytes);
    {
        let mut rt = presence_runtime()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        rt.rp_kvs.insert(playing, kvs);
    }
    if PRESENCE_BROADCAST.load(Ordering::Relaxed) {
        let name = game_name_for(playing);
        schedule_inject(playing, name);
    }
}

fn rich_presence_kv_bytes(body: &[u8]) -> Option<&[u8]> {
    let mut cursor = 0;
    let mut kv = None;
    while cursor < body.len() {
        let field = parse_field(body, &mut cursor)?;
        if field.number == FIELD_RICH_PRESENCE_UPLOAD_KV && field.wire_type == 2 {
            if let WireValue::Bytes(bytes) = field.value {
                kv = Some(bytes);
            }
        }
    }
    kv
}

fn build_persona_packet(
    header: &[u8],
    body: &[u8],
    friend_id: u64,
    state: &PersonaGameState<'_>,
) -> Option<Vec<u8>> {
    let new_body = persona::rewrite_persona_body(body, friend_id, state)?;
    build_proto_frame(EMSG_CLIENT_PERSONA_STATE, header, &new_body)
}

fn schedule_inject(app_id: AppId, game_name: Option<String>) {
    let (friend_id, self_header, self_body, kvs) = {
        let rt = presence_runtime()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if rt.local_steam_id == 0 {
            return;
        }
        let Some(header) = rt.self_header.clone() else {
            return;
        };
        let Some(body) = rt.self_body.clone() else {
            return;
        };
        let kvs = if app_id == 0 {
            Vec::new()
        } else {
            rt.rp_kvs.get(&app_id).cloned().unwrap_or_default()
        };
        (rt.local_steam_id, header, body, kvs)
    };
    let state = PersonaGameState {
        app_id,
        game_name: game_name.as_deref(),
        kvs: &kvs,
    };
    let Some(packet) = build_persona_packet(&self_header, &self_body, friend_id, &state) else {
        return;
    };
    if crate::net_queue::enqueue(packet, Some("presence_inject_delivered")) {
        emit_log(&format!("presence_inject_built app={app_id}"));
    }
}

pub(crate) fn log_inject_delivered(bytes: usize) {
    emit_log(&format!("presence_inject_delivered bytes={bytes}"));
}

/// 当前跟踪中的假入库游戏 AppID; 未跟踪返回 0.
pub(crate) fn playing_app_id() -> AppId {
    presence_runtime()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .playing_app_id
}

/// 处理入站帧: 缓存自身 PersonaState 模板, 跟踪中的游戏存在时回写游戏字段;
/// 家庭共享名单开启时摘掉停玩指令与运行占用通知.
pub(crate) fn rewrite_incoming_frame(packet: &[u8]) -> Option<Vec<u8>> {
    let frame = unpack_proto_frame(packet)?;
    match frame.emsg {
        EMSG_CLIENT_PERSONA_STATE => handle_persona_incoming(frame),
        EMSG_CLIENT_SHARED_LIBRARY_STOP_PLAYING => {
            let family = family_share_apps()
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            if family.is_empty() {
                return None;
            }
            let (body, removed) = rewrite_stop_playing_body(frame.body, &family)?;
            drop(family);
            let packet = build_proto_frame(frame.emsg, frame.header, &body)?;
            emit_log(&format!("family_share_stop_filtered removed={removed}"));
            Some(packet)
        }
        EMSG_SERVICE_METHOD_RESPONSE => {
            let job = proto_header_target_job_name(frame.header)?;
            if !contains_subslice(job, NOTIFY_RUNNING_APPS_JOB) {
                return None;
            }
            let family = family_share_apps()
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            if family.is_empty() {
                return None;
            }
            let (body, cleared) = rewrite_running_apps_body(frame.body, &family)?;
            drop(family);
            let packet = build_proto_frame(frame.emsg, frame.header, &body)?;
            emit_log(&format!("family_share_running_filtered cleared={cleared}"));
            Some(packet)
        }
        _ => None,
    }
}

fn proto_header_target_job_name(header: &[u8]) -> Option<&[u8]> {
    let mut cursor = 0;
    let mut job = None;
    while cursor < header.len() {
        let field = parse_field(header, &mut cursor)?;
        if field.number == 12 && field.wire_type == 2 {
            if let WireValue::Bytes(bytes) = field.value {
                job = Some(bytes);
            }
        }
    }
    job
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn stop_app_app_id(entry: &[u8]) -> Option<u32> {
    let mut cursor = 0;
    let mut app_id = None;
    while cursor < entry.len() {
        let field = parse_field(entry, &mut cursor)?;
        if field.number == 1 && field.wire_type == 0 {
            if let WireValue::Varint(value) = field.value {
                app_id = Some((value & 0xFFFF_FFFF) as u32);
            }
        }
    }
    app_id
}

enum StopItem<'a> {
    Raw { raw: &'a [u8], number: usize },
    StopApp { app_id: Option<u32>, raw: &'a [u8] },
}

fn rewrite_stop_playing_body(body: &[u8], family: &HashSet<AppId>) -> Option<(Vec<u8>, usize)> {
    let mut cursor = 0;
    let mut items = Vec::new();
    while cursor < body.len() {
        let field = parse_field(body, &mut cursor)?;
        let raw = &body[field.start..field.end];
        if field.number == 2 && field.wire_type == 2 {
            if let WireValue::Bytes(entry) = field.value {
                items.push(StopItem::StopApp {
                    app_id: stop_app_app_id(entry),
                    raw,
                });
                continue;
            }
        }
        items.push(StopItem::Raw {
            raw,
            number: field.number as usize,
        });
    }
    let mut removed = 0usize;
    let mut kept_entries = 0usize;
    for item in &items {
        if let StopItem::StopApp { app_id, .. } = item {
            if app_id.is_some_and(|id| family.contains(&id)) {
                removed += 1;
            } else {
                kept_entries += 1;
            }
        }
    }
    if removed == 0 {
        return None;
    }
    let mut output = Vec::with_capacity(body.len());
    for item in items {
        match item {
            StopItem::Raw { number: 1, .. } if kept_entries == 0 => {}
            StopItem::Raw { raw, .. } => output.extend_from_slice(raw),
            StopItem::StopApp { app_id, raw } => {
                if !app_id.is_some_and(|id| family.contains(&id)) {
                    output.extend_from_slice(raw);
                }
            }
        }
    }
    Some((output, removed))
}

fn running_app_info(entry: &[u8]) -> Option<(Option<u32>, bool, bool)> {
    let mut cursor = 0;
    let mut app_id = None;
    let mut locked = false;
    let mut has_playing_members = false;
    while cursor < entry.len() {
        let field = parse_field(entry, &mut cursor)?;
        match (field.number, field.wire_type, field.value) {
            (1, 0, WireValue::Varint(value)) => app_id = Some((value & 0xFFFF_FFFF) as u32),
            (2, 0, WireValue::Varint(value)) => locked = value != 0,
            (3, 2, WireValue::Bytes(_)) => has_playing_members = true,
            _ => {}
        }
    }
    Some((app_id, locked, has_playing_members))
}

fn rewrite_cleared_running_app(entry: &[u8]) -> Option<Vec<u8>> {
    let mut cursor = 0;
    let mut output = Vec::with_capacity(entry.len());
    while cursor < entry.len() {
        let field = parse_field(entry, &mut cursor)?;
        if field.number == 2 || field.number == 3 {
            continue;
        }
        output.extend_from_slice(&entry[field.start..field.end]);
    }
    Some(output)
}

fn rewrite_running_apps_body(body: &[u8], family: &HashSet<AppId>) -> Option<(Vec<u8>, usize)> {
    let mut cursor = 0;
    let mut output = Vec::with_capacity(body.len());
    let mut cleared = 0usize;
    while cursor < body.len() {
        let field = parse_field(body, &mut cursor)?;
        let raw = &body[field.start..field.end];
        if field.number == 2 && field.wire_type == 2 {
            if let WireValue::Bytes(entry) = field.value {
                let (app_id, locked, has_playing_members) = running_app_info(entry)?;
                if let Some(app_id) = app_id {
                    if family.contains(&app_id) && (locked || has_playing_members) {
                        let rewritten = rewrite_cleared_running_app(entry)?;
                        write_bytes_field(field.number, &rewritten, &mut output);
                        cleared += 1;
                        continue;
                    }
                }
            }
        }
        output.extend_from_slice(raw);
    }
    (cleared > 0).then_some((output, cleared))
}

fn handle_persona_incoming(frame: ProtoFrame<'_>) -> Option<Vec<u8>> {
    let friend_id = {
        let rt = presence_runtime()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        rt.local_steam_id
    };
    if friend_id == 0 {
        return None;
    }
    if persona::has_friend(frame.body, friend_id) != Some(true) {
        return None;
    }
    {
        let mut rt = presence_runtime()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        rt.self_header = Some(frame.header.to_vec());
        rt.self_body = Some(frame.body.to_vec());
    }
    if !PRESENCE_BROADCAST.load(Ordering::Relaxed) {
        return None;
    }
    let (playing, kvs) = {
        let rt = presence_runtime()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if rt.playing_app_id == 0 {
            return None;
        }
        (
            rt.playing_app_id,
            rt.rp_kvs
                .get(&rt.playing_app_id)
                .cloned()
                .unwrap_or_default(),
        )
    };
    let name = game_name_for(playing);
    let state = PersonaGameState {
        app_id: playing,
        game_name: name.as_deref(),
        kvs: &kvs,
    };
    let patched = build_persona_packet(frame.header, frame.body, friend_id, &state)?;
    emit_log(&format!("presence_persona_patched app={playing}"));
    Some(patched)
}

#[cfg(test)]
fn rewrite_games_played_frame(
    opcode: u32,
    packet: &[u8],
    ctx: &GamesPlayedContext<'_>,
) -> PresenceRewrite {
    rewrite_games_played_frame_with_tail(opcode, packet, ctx, None)
}

fn rewrite_games_played_frame_with_tail(
    opcode: u32,
    packet: &[u8],
    ctx: &GamesPlayedContext<'_>,
    tail: Option<RichPresenceTail<'_>>,
) -> PresenceRewrite {
    if opcode != BINARY_OPCODE {
        return PresenceRewrite::Passthrough;
    }
    let Some(frame) = unpack_proto_frame(packet) else {
        return PresenceRewrite::Passthrough;
    };
    if frame.emsg != EMSG_CLIENT_GAMES_PLAYED
        && frame.emsg != EMSG_CLIENT_GAMES_PLAYED_WITH_DATA_BLOB
    {
        return PresenceRewrite::Passthrough;
    }
    let Some((body, renamed, removed, rich_renamed)) =
        rewrite_games_played_body(frame.body, ctx, tail)
    else {
        return PresenceRewrite::Passthrough;
    };
    let Some(packet) = build_proto_frame(frame.emsg, frame.header, &body) else {
        return PresenceRewrite::Passthrough;
    };
    PresenceRewrite::Rewritten {
        packet,
        renamed,
        removed,
        rich_renamed,
    }
}

enum BodyItem<'a> {
    Raw(&'a [u8]),
    Game(&'a [u8]),
}

fn rewrite_games_played_body(
    body: &[u8],
    ctx: &GamesPlayedContext<'_>,
    tail: Option<RichPresenceTail<'_>>,
) -> Option<(Vec<u8>, usize, usize, usize)> {
    let mut cursor = 0;
    let mut items = Vec::new();
    while cursor < body.len() {
        let field = parse_field(body, &mut cursor)?;
        if field.number == FIELD_GAMES_PLAYED && field.wire_type == 2 {
            if let WireValue::Bytes(entry) = field.value {
                items.push(BodyItem::Game(entry));
                continue;
            }
        }
        items.push(BodyItem::Raw(&body[field.start..field.end]));
    }

    let onlinefix_ready = ctx.broadcast
        && ctx
            .onlinefix_real_app_id
            .is_some_and(|id| id != 0 && id != ONLINE_FIX_APP_ID)
        && ctx.game_name.is_some_and(|name| !name.is_empty());
    let will_rename_480 = onlinefix_ready
        && items.iter().any(|item| match item {
            BodyItem::Game(entry) => game_entry_app_id(entry) == Some(ONLINE_FIX_APP_ID),
            BodyItem::Raw(_) => false,
        });
    let effective_tail = if will_rename_480 { None } else { tail };
    let last_game_index = items
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, item)| matches!(item, BodyItem::Game(_)).then_some(index));

    let mut output = Vec::with_capacity(body.len());
    let mut renamed = 0usize;
    let mut removed = 0usize;
    let mut rich_renamed = 0usize;
    for (item_index, item) in items.into_iter().enumerate() {
        let entry = match item {
            BodyItem::Raw(raw) => {
                output.extend_from_slice(raw);
                continue;
            }
            BodyItem::Game(entry) => entry,
        };
        let is_tail = effective_tail.is_some() && Some(item_index) == last_game_index;
        let rewrite = rewrite_game_played(entry, ctx, if is_tail { effective_tail } else { None });
        let (new_entry, counter) = match rewrite {
            GamePlayedRewrite::Keep => {
                encode_varint(u64::from((FIELD_GAMES_PLAYED << 3) | 2), &mut output);
                encode_varint(entry.len() as u64, &mut output);
                output.extend_from_slice(entry);
                continue;
            }
            GamePlayedRewrite::Drop => {
                removed += 1;
                continue;
            }
            GamePlayedRewrite::Rename(new_entry) => (new_entry, &mut renamed),
            GamePlayedRewrite::RichRename(new_entry) => (new_entry, &mut rich_renamed),
        };
        encode_varint(u64::from((FIELD_GAMES_PLAYED << 3) | 2), &mut output);
        encode_varint(new_entry.len() as u64, &mut output);
        output.extend_from_slice(&new_entry);
        *counter += 1;
    }
    (renamed > 0 || removed > 0 || rich_renamed > 0).then_some((
        output,
        renamed,
        removed,
        rich_renamed,
    ))
}

enum GamePlayedRewrite {
    Keep,
    Drop,
    Rename(Vec<u8>),
    RichRename(Vec<u8>),
}

fn game_entry_game_id(entry: &[u8]) -> Option<u64> {
    let mut cursor = 0;
    let mut game_id = None;
    while cursor < entry.len() {
        let field = parse_field(entry, &mut cursor)?;
        if field.number == FIELD_GAME_ID && field.wire_type == 1 && field.end == field.tag_end + 8 {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&entry[field.tag_end..field.end]);
            game_id = Some(u64::from_le_bytes(bytes));
        }
    }
    game_id
}

fn game_entry_app_id(entry: &[u8]) -> Option<AppId> {
    game_entry_game_id(entry).map(|id| (id & 0xFFFF_FFFF) as AppId)
}

fn games_played_app_ids(body: &[u8]) -> Option<Vec<AppId>> {
    let mut cursor = 0;
    let mut ids = Vec::new();
    while cursor < body.len() {
        let field = parse_field(body, &mut cursor)?;
        if field.number != FIELD_GAMES_PLAYED || field.wire_type != 2 {
            continue;
        }
        let WireValue::Bytes(entry) = field.value else {
            continue;
        };
        ids.push(game_entry_app_id(entry).unwrap_or(0));
    }
    Some(ids)
}

fn rewrite_game_played(
    entry: &[u8],
    ctx: &GamesPlayedContext<'_>,
    tail: Option<RichPresenceTail<'_>>,
) -> GamePlayedRewrite {
    let Some(game_id) = game_entry_game_id(entry) else {
        return GamePlayedRewrite::Keep;
    };
    let low_app_id = (game_id & 0xFFFF_FFFF) as AppId;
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
    if let Some(tail) = tail.filter(|tail| tail.app_id == low_app_id) {
        if let Some(rewritten) = rewrite_rich_presence_entry(entry, tail.game_id, tail.game_name) {
            let final_app_id = (tail.game_id & 0xFFFF_FFFF) as AppId;
            if (tail.game_id >> 24) == 0 && ctx.family_share_app_ids.contains(&final_app_id) {
                return GamePlayedRewrite::Drop;
            }
            return GamePlayedRewrite::RichRename(rewritten);
        }
    }
    // 只处理普通 Steam 游戏 (type/mod 为 0), 快捷方式低位相同不能误删.
    if (game_id >> 24) == 0 && ctx.family_share_app_ids.contains(&low_app_id) {
        return GamePlayedRewrite::Drop;
    }
    GamePlayedRewrite::Keep
}

fn write_bytes_field(number: u32, bytes: &[u8], out: &mut Vec<u8>) {
    encode_varint(u64::from((number << 3) | 2), out);
    encode_varint(bytes.len() as u64, out);
    out.extend_from_slice(bytes);
}

fn write_fixed64_field(number: u32, value: u64, out: &mut Vec<u8>) {
    encode_varint(u64::from((number << 3) | 1), out);
    out.extend_from_slice(&value.to_le_bytes());
}

fn rewrite_game_extra_info(entry: &[u8], name: &str) -> Option<Vec<u8>> {
    let mut cursor = 0;
    let mut output = Vec::with_capacity(entry.len().saturating_add(name.len()).saturating_add(8));
    let mut replaced = false;
    while cursor < entry.len() {
        let field = parse_field(entry, &mut cursor)?;
        if field.number == FIELD_GAME_EXTRA_INFO && field.wire_type == 2 {
            write_bytes_field(FIELD_GAME_EXTRA_INFO, name.as_bytes(), &mut output);
            replaced = true;
        } else {
            output.extend_from_slice(&entry[field.start..field.end]);
        }
    }
    if !replaced {
        write_bytes_field(FIELD_GAME_EXTRA_INFO, name.as_bytes(), &mut output);
    }
    Some(output)
}

fn rewrite_rich_presence_entry(entry: &[u8], new_game_id: u64, name: &str) -> Option<Vec<u8>> {
    let mut cursor = 0;
    let mut output = Vec::with_capacity(entry.len().saturating_add(name.len()).saturating_add(8));
    let mut game_id_replaced = false;
    let mut extra_replaced = false;
    while cursor < entry.len() {
        let field = parse_field(entry, &mut cursor)?;
        if field.number == FIELD_GAME_ID && field.wire_type == 1 && field.end == field.tag_end + 8 {
            write_fixed64_field(FIELD_GAME_ID, new_game_id, &mut output);
            game_id_replaced = true;
        } else if field.number == FIELD_GAME_EXTRA_INFO && field.wire_type == 2 {
            write_bytes_field(FIELD_GAME_EXTRA_INFO, name.as_bytes(), &mut output);
            extra_replaced = true;
        } else if field.number == FIELD_OWNER_ID && field.wire_type == 0 {
            continue;
        } else {
            output.extend_from_slice(&entry[field.start..field.end]);
        }
    }
    if !game_id_replaced {
        write_fixed64_field(FIELD_GAME_ID, new_game_id, &mut output);
    }
    if !extra_replaced {
        write_bytes_field(FIELD_GAME_EXTRA_INFO, name.as_bytes(), &mut output);
    }
    Some(output)
}

fn shortcut_game_id() -> Option<u64> {
    {
        let rt = presence_runtime()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = rt.shortcuts {
            return cached;
        }
    }
    let root = GAME_NAME_ROOT.get()?;
    let found = find_shortcut_game_id(root);
    let mut rt = presence_runtime()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    rt.shortcuts = Some(found);
    found
}

fn find_shortcut_game_id(root: &Path) -> Option<u64> {
    let entries = std::fs::read_dir(root.join("userdata")).ok()?;
    for entry in entries.flatten() {
        let path = entry.path().join("config").join("shortcuts.vdf");
        let Ok(data) = std::fs::read(path) else {
            continue;
        };
        if let Some(game_id) = parse_shortcut_game_id(&data) {
            return Some(game_id);
        }
    }
    None
}

fn parse_shortcut_game_id(data: &[u8]) -> Option<u64> {
    let marker_len = SHORTCUT_MARKER.len();
    if data.len() < marker_len + 4 {
        return None;
    }
    for start in 0..=data.len() - marker_len - 4 {
        if data[start..start + marker_len] == SHORTCUT_MARKER[..] {
            let bytes = &data[start + marker_len..start + marker_len + 4];
            let app_id = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            return Some((u64::from(app_id) << 32) | (2u64 << 24));
        }
    }
    None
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
                rich_renamed: 0,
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
                rich_renamed: 0,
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
                rich_renamed: 0,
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
                rich_renamed: 0,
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

    #[test]
    fn rich_presence_tail_rewrites_game_id_name_and_clears_owner() {
        let family = empty_family();
        let ctx = GamesPlayedContext {
            broadcast: true,
            onlinefix_real_app_id: None,
            game_name: None,
            family_share_app_ids: &family,
        };
        let shortcut_id = (0xDEADu64 << 32) | (2u64 << 24);
        let tail = RichPresenceTail {
            app_id: 42,
            game_id: shortcut_id,
            game_name: "Fake Game",
        };
        let body = games_body(&[game_entry(42, Some("Old Name"), Some(55))], None);
        let packet = frame(EMSG_CLIENT_GAMES_PLAYED, &[], &body);
        let expected_body = games_body(&[game_entry(shortcut_id, Some("Fake Game"), None)], None);
        let expected = frame(EMSG_CLIENT_GAMES_PLAYED, &[], &expected_body);
        assert_eq!(
            rewrite_games_played_frame_with_tail(BINARY_OPCODE, &packet, &ctx, Some(tail)),
            PresenceRewrite::Rewritten {
                packet: expected,
                renamed: 0,
                removed: 0,
                rich_renamed: 1,
            }
        );
    }

    #[test]
    fn onlinefix_rename_takes_precedence_over_rich_tail() {
        let family = empty_family();
        let ctx = GamesPlayedContext {
            broadcast: true,
            onlinefix_real_app_id: Some(1_903_340),
            game_name: Some("Real Game"),
            family_share_app_ids: &family,
        };
        let tail = RichPresenceTail {
            app_id: 42,
            game_id: 480,
            game_name: "Fake Game",
        };
        let body = games_body(
            &[
                game_entry(480, Some("Spacewar"), None),
                game_entry(42, Some("Old"), Some(55)),
            ],
            None,
        );
        let packet = frame(EMSG_CLIENT_GAMES_PLAYED, &[], &body);
        let expected_body = games_body(
            &[
                game_entry(480, Some("Real Game"), None),
                game_entry(42, Some("Old"), Some(55)),
            ],
            None,
        );
        let expected = frame(EMSG_CLIENT_GAMES_PLAYED, &[], &expected_body);
        assert_eq!(
            rewrite_games_played_frame_with_tail(BINARY_OPCODE, &packet, &ctx, Some(tail)),
            PresenceRewrite::Rewritten {
                packet: expected,
                renamed: 1,
                removed: 0,
                rich_renamed: 0,
            }
        );
    }

    #[test]
    fn shortcut_marker_extracts_game_id() {
        let mut data = vec![0x00, 0x01, 0x02];
        data.extend_from_slice(&SHORTCUT_MARKER);
        data.extend_from_slice(&123u32.to_le_bytes());
        data.push(0x08);
        assert_eq!(
            parse_shortcut_game_id(&data),
            Some((123u64 << 32) | (2u64 << 24))
        );
        assert_eq!(parse_shortcut_game_id(&data[..10]), None);

        let root = tempfile::tempdir().unwrap();
        let config_dir = root.path().join("userdata").join("123456").join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("shortcuts.vdf"), &data).unwrap();
        assert_eq!(
            find_shortcut_game_id(root.path()),
            Some((123u64 << 32) | (2u64 << 24))
        );
    }

    fn kv_entry(key: &str, value: &str) -> Vec<u8> {
        let mut out = tag_bytes(1, key.as_bytes());
        out.extend_from_slice(&tag_bytes(2, value.as_bytes()));
        out
    }

    fn persona_friend(
        friend_id: u64,
        app_id: u32,
        game_name: &str,
        rich_presence: Option<(&str, &str)>,
    ) -> Vec<u8> {
        let mut out = tag_fixed64(1, friend_id);
        out.extend_from_slice(&tag_varint(3, u64::from(app_id)));
        out.extend_from_slice(&tag_bytes(55, game_name.as_bytes()));
        out.extend_from_slice(&tag_fixed64(56, u64::from(app_id)));
        if let Some((key, value)) = rich_presence {
            out.extend_from_slice(&tag_bytes(71, &kv_entry(key, value)));
        }
        out
    }

    fn persona_body(status_flags: u64, friends: &[Vec<u8>]) -> Vec<u8> {
        let mut out = tag_varint(1, status_flags);
        for friend in friends {
            out.extend_from_slice(&tag_bytes(2, friend));
        }
        out
    }

    #[test]
    fn build_persona_packet_rewrites_self_and_keeps_other_friend() {
        let header = [0xAA, 0xBB];
        let body = persona_body(
            3,
            &[
                persona_friend(100, 480, "Old", Some(("old", "x"))),
                persona_friend(200, 480, "Other", None),
            ],
        );
        let kvs = vec![("status".to_string(), "In Game".to_string())];
        let state = PersonaGameState {
            app_id: 42,
            game_name: Some("New Game"),
            kvs: &kvs,
        };
        let packet = build_persona_packet(&header, &body, 100, &state).unwrap();
        let frame = unpack_proto_frame(&packet).unwrap();
        assert_eq!(frame.emsg, EMSG_CLIENT_PERSONA_STATE);
        assert_eq!(frame.header, header);
        assert_eq!(persona::has_friend(frame.body, 100), Some(true));
        assert_eq!(persona::has_friend(frame.body, 200), Some(true));

        let mut cursor = 0;
        let mut status = None;
        let mut friends = Vec::new();
        while cursor < frame.body.len() {
            let field = parse_field(frame.body, &mut cursor).unwrap();
            match (field.number, field.value) {
                (1, WireValue::Varint(value)) => status = Some(value),
                (2, WireValue::Bytes(entry)) => friends.push(entry),
                _ => {}
            }
        }
        assert_eq!(status, Some(0x1003));
        assert_eq!(friends.len(), 2);
        let self_entry = friends[0];
        let mut values = HashMap::new();
        let mut rich = Vec::new();
        let mut cursor = 0;
        while cursor < self_entry.len() {
            let field = parse_field(self_entry, &mut cursor).unwrap();
            match (field.number, field.value) {
                (3, WireValue::Varint(value)) => {
                    values.insert(3, value);
                }
                (56, WireValue::Fixed) => {
                    let mut bytes = [0u8; 8];
                    bytes.copy_from_slice(&self_entry[field.tag_end..field.end]);
                    values.insert(56, u64::from_le_bytes(bytes));
                }
                (55, WireValue::Bytes(name)) => {
                    values.insert(55, name.len() as u64);
                    assert_eq!(name, b"New Game");
                }
                (71, WireValue::Bytes(kv)) => rich.push(kv.to_vec()),
                _ => {}
            }
        }
        assert_eq!(values.get(&3), Some(&42));
        assert_eq!(values.get(&56), Some(&42));
        assert_eq!(values.get(&55), Some(&8));
        assert_eq!(rich.len(), 1);
        assert_eq!(rich[0], kv_entry("status", "In Game"));
    }

    #[test]
    fn build_persona_packet_requires_self_entry() {
        let body = persona_body(0, &[persona_friend(200, 480, "Other", None)]);
        let state = PersonaGameState {
            app_id: 42,
            game_name: None,
            kvs: &[],
        };
        assert_eq!(build_persona_packet(&[], &body, 100, &state), None);
    }

    #[test]
    fn rich_presence_upload_kv_is_extracted() {
        let kv = [
            0x00, b'R', b'P', 0x00, 0x01, b's', b't', 0x00, b'o', b'k', 0x00, 0x08,
        ];
        let mut body = tag_bytes(FIELD_RICH_PRESENCE_UPLOAD_KV, &kv);
        body.extend_from_slice(&tag_fixed64(2, 42));
        assert_eq!(rich_presence_kv_bytes(&body), Some(kv.as_slice()));

        let no_kv = tag_fixed64(2, 42);
        assert_eq!(rich_presence_kv_bytes(&no_kv), None);
    }

    fn reset_presence_runtime() {
        let mut rt = presence_runtime()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *rt = PresenceRuntime::default();
    }

    #[test]
    fn persona_cache_drives_inject_and_live_patch() {
        reset_presence_runtime();
        {
            let mut rt = presence_runtime()
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            rt.local_steam_id = 100;
            rt.playing_app_id = 42;
        }
        let header = [0xAA, 0xBB];
        let body = persona_body(
            0,
            &[
                persona_friend(100, 0, "", None),
                persona_friend(200, 480, "Other", None),
            ],
        );
        let incoming = build_proto_frame(EMSG_CLIENT_PERSONA_STATE, &header, &body).unwrap();
        let patched = rewrite_incoming_frame(&incoming).expect("self push should be patched");
        assert_ne!(patched, incoming);
        let frame = unpack_proto_frame(&patched).unwrap();
        assert_eq!(frame.emsg, EMSG_CLIENT_PERSONA_STATE);
        assert_eq!(frame.header, header);

        let kv = [
            0x00, b'R', b'P', 0x00, 0x01, b's', b't', b'a', b't', b'u', b's', 0x00, b'I', b'n',
            b' ', b'G', b'a', b'm', b'e', 0x00, 0x08,
        ];
        let mut upload_body = tag_bytes(FIELD_RICH_PRESENCE_UPLOAD_KV, &kv);
        upload_body.extend_from_slice(&tag_fixed64(2, 100));
        let upload =
            build_proto_frame(EMSG_CLIENT_RICH_PRESENCE_UPLOAD, &header, &upload_body).unwrap();
        assert_eq!(
            rewrite_presence_frame(BINARY_OPCODE, &upload),
            PresenceRewrite::Passthrough
        );
        let pending = crate::net_queue::drain()
            .into_iter()
            .next()
            .expect("upload should stage persona inject")
            .packet;
        let inject = unpack_proto_frame(&pending).unwrap();
        assert_eq!(inject.emsg, EMSG_CLIENT_PERSONA_STATE);
        assert_eq!(inject.header, header);
        {
            let rt = presence_runtime()
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            assert_eq!(
                rt.rp_kvs.get(&42),
                Some(&vec![("status".to_string(), "In Game".to_string())])
            );
        }
        reset_presence_runtime();
    }

    fn stop_app_entry(app_id: Option<u32>, owner_id: Option<u32>) -> Vec<u8> {
        let mut entry = Vec::new();
        if let Some(app_id) = app_id {
            entry.extend_from_slice(&tag_varint(1, u64::from(app_id)));
        }
        if let Some(owner_id) = owner_id {
            entry.extend_from_slice(&tag_varint(2, u64::from(owner_id)));
        }
        entry
    }

    #[test]
    fn stop_playing_filters_target_apps_and_clears_countdown() {
        let family = HashSet::from([42u32]);
        let mut body = tag_varint(1, 30);
        body.extend_from_slice(&tag_bytes(2, &stop_app_entry(Some(42), Some(7))));
        body.extend_from_slice(&tag_bytes(2, &stop_app_entry(Some(77), Some(8))));
        let (filtered, removed) = rewrite_stop_playing_body(&body, &family).unwrap();
        assert_eq!(removed, 1);
        let mut expected = tag_varint(1, 30);
        expected.extend_from_slice(&tag_bytes(2, &stop_app_entry(Some(77), Some(8))));
        assert_eq!(filtered, expected);

        let mut all_target = tag_varint(1, 30);
        all_target.extend_from_slice(&tag_bytes(2, &stop_app_entry(Some(42), None)));
        let (empty, removed) = rewrite_stop_playing_body(&all_target, &family).unwrap();
        assert_eq!(removed, 1);
        assert!(empty.is_empty());

        let unrelated = tag_bytes(2, &stop_app_entry(Some(77), None));
        assert_eq!(rewrite_stop_playing_body(&unrelated, &family), None);
    }

    fn running_app_entry(app_id: u32, locked: bool, members: bool) -> Vec<u8> {
        let mut entry = tag_varint(1, u64::from(app_id));
        if locked {
            entry.extend_from_slice(&tag_varint(2, 1));
        }
        if members {
            entry.extend_from_slice(&tag_bytes(3, &tag_fixed64(1, 99)));
        }
        entry
    }

    #[test]
    fn running_apps_clears_locked_or_playing_target() {
        let family = HashSet::from([42u32]);
        let mut body = tag_varint(1, 777);
        body.extend_from_slice(&tag_bytes(2, &running_app_entry(42, true, true)));
        body.extend_from_slice(&tag_bytes(2, &running_app_entry(77, true, false)));
        let (filtered, cleared) = rewrite_running_apps_body(&body, &family).unwrap();
        assert_eq!(cleared, 1);
        let mut expected = tag_varint(1, 777);
        expected.extend_from_slice(&tag_bytes(2, &running_app_entry(42, false, false)));
        expected.extend_from_slice(&tag_bytes(2, &running_app_entry(77, true, false)));
        assert_eq!(filtered, expected);

        let idle = {
            let mut body = tag_varint(1, 777);
            body.extend_from_slice(&tag_bytes(2, &running_app_entry(42, false, false)));
            body
        };
        assert_eq!(rewrite_running_apps_body(&idle, &family), None);
    }

    #[test]
    fn header_target_job_name_is_extracted() {
        let header = tag_bytes(12, b"FamilyGroupsClient.NotifyRunningApps#1");
        assert_eq!(
            proto_header_target_job_name(&header),
            Some(b"FamilyGroupsClient.NotifyRunningApps#1".as_slice())
        );
        let other = tag_bytes(12, b"Other.Job#1");
        assert!(!contains_subslice(
            proto_header_target_job_name(&other).unwrap(),
            NOTIFY_RUNNING_APPS_JOB
        ));
    }
}
