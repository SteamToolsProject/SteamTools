//! 成就与统计: SteamID 解析, 151/147 与 818/819 改写, 成就定义/解锁/进度合成.
//!
//! 对照上游 `Hooks_NetPacket_{UserStats,AchievementsProgress,UserAchievements}`、
//! `StatsClient.cpp` 与 `StatsSchemaCache.cpp`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use stt_core::AppId;

use crate::net_consumers::SendRewrite;
use crate::proto::{
    build_proto_frame, find_bytes_field, find_fixed64_field, find_varint_field,
    parse_service_header, remove_field, replace_fixed64_field, replace_varint_field,
    unpack_proto_frame, write_bytes_field, write_fixed32_field, write_varint_field, ProtoFrame,
    ServiceHeader, BINARY_OPCODE, EMSG_SERVICE_METHOD_REQUEST, EMSG_SERVICE_METHOD_RESPONSE,
};
use crate::stats_schema;
use crate::wire::{decode_varint, parse_field, WireValue};

const EMSG_CLIENT_GET_USER_STATS: u32 = 818;
const EMSG_CLIENT_GET_USER_STATS_RESPONSE: u32 = 819;
const EMSG_CLIENT_STORE_USER_STATS2: u32 = 5466;
const ERESULT_OK: u64 = 1;
const DEFAULT_STAT_STEAM_ID: u64 = 76561198028121353;
const STATS_API_BASE: &str = "https://stats.luastools.xyz";
const MAX_JOB_ENTRIES: usize = 1024;
const MAX_ACH_CACHE: usize = 256;
const MAX_ACHIEVEMENTS: usize = 4096;
const MAX_GROUPS: usize = 256;

#[derive(Debug, Clone, Default)]
struct AchDef {
    internal_key: u32,
    internal_name: String,
    groupid: u32,
    max_progress_int: i32,
    max_progress_float: f32,
}

#[derive(Debug, Clone, Default)]
struct GroupDef {
    groupid: u32,
    total_achievements: u32,
}

#[derive(Debug, Clone, Default)]
struct GameAchCache {
    achievements: Vec<AchDef>,
    groups: Vec<GroupDef>,
    schema_version: i32,
    schema_hash: u32,
}

#[derive(Default)]
struct StatsState {
    enable_api: bool,
    steam_root: Option<PathBuf>,
    steam_ids: HashMap<AppId, u64>,
    api_cache: HashMap<AppId, u64>,
    api_failed: HashSet<AppId>,
    api_inflight: HashSet<AppId>,
    job_app: HashMap<u64, AppId>,
    progress_jobs: HashMap<u64, Vec<AppId>>,
    game_ach_jobs: HashMap<u64, AppId>,
    user_ach_jobs: HashMap<u64, AppId>,
    ach_cache: HashMap<AppId, GameAchCache>,
}

static STATS: OnceLock<Mutex<StatsState>> = OnceLock::new();

fn stats_state() -> &'static Mutex<StatsState> {
    STATS.get_or_init(|| Mutex::new(StatsState::default()))
}

fn emit_log(line: &str) {
    crate::ipc::hooks::emit_log(line);
}

/// 配置 stats 开关与 Steam 根目录; 由宿主在配置同步时调用.
pub fn configure_stats(enable_api: bool, steam_root: &Path) {
    let mut state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
    state.enable_api = enable_api;
    state.steam_root = Some(steam_root.to_path_buf());
}

/// 替换 lua `setStat` 覆盖表; 返回生效条数.
pub fn replace_stats_steam_ids(entries: impl IntoIterator<Item = (AppId, u64)>) -> usize {
    let mut map = HashMap::new();
    for (app_id, steam_id) in entries {
        if app_id != 0 && steam_id != 0 {
            map.insert(app_id, steam_id);
        }
    }
    let count = map.len();
    stats_state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .steam_ids = map;
    count
}

/// 解析该 app 的成就 SteamID: setStat > API 缓存 > 预设回退.
pub fn stats_steam_id_for(app_id: AppId) -> u64 {
    resolve_steam_id(app_id)
}

fn resolve_steam_id(app_id: AppId) -> u64 {
    let mut state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&steam_id) = state.steam_ids.get(&app_id) {
        return steam_id;
    }
    if let Some(&steam_id) = state.api_cache.get(&app_id) {
        return steam_id;
    }
    let should_fetch = state.enable_api
        && !state.api_failed.contains(&app_id)
        && !state.api_inflight.contains(&app_id);
    if should_fetch {
        state.api_inflight.insert(app_id);
        drop(state);
        spawn_api_fetch(app_id);
    }
    DEFAULT_STAT_STEAM_ID
}

fn spawn_api_fetch(app_id: AppId) {
    let spawned = std::thread::Builder::new()
        .name("stt-stats-api".into())
        .spawn(move || {
            let url = format!("{STATS_API_BASE}/{app_id}");
            let options = stt_platform::WinHttpGetOptions {
                timeouts: stt_platform::WinHttpTimeouts {
                    resolve_ms: 3_000,
                    connect_ms: 3_000,
                    send_ms: 3_000,
                    receive_ms: 3_000,
                },
                max_body_bytes: 64,
            };
            let resolved = stt_platform::winhttp_get(&url, options)
                .ok()
                .and_then(|response| {
                    if response.status != 200 {
                        return None;
                    }
                    let text = std::str::from_utf8(&response.body).ok()?.trim();
                    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                        return None;
                    }
                    let steam_id: u64 = text.parse().ok()?;
                    (steam_id != 0).then_some(steam_id)
                });
            let source = {
                let mut state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
                state.api_inflight.remove(&app_id);
                match resolved {
                    Some(steam_id) => {
                        state.api_cache.insert(app_id, steam_id);
                        "api"
                    }
                    None => {
                        state.api_failed.insert(app_id);
                        "fallback"
                    }
                }
            };
            emit_log(&format!(
                "stats_steamid_source app={app_id} source={source}"
            ));
        });
    if spawned.is_err() {
        let mut state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
        state.api_inflight.remove(&app_id);
        state.api_failed.insert(app_id);
    }
}

/// 处理出站帧.
pub(crate) fn handle_send_frame(opcode: u32, packet: &[u8]) -> SendRewrite {
    handle_send_frame_with(opcode, packet, &crate::hooks::is_configured)
}

fn handle_send_frame_with(
    opcode: u32,
    packet: &[u8],
    managed: &dyn Fn(AppId) -> bool,
) -> SendRewrite {
    if opcode != BINARY_OPCODE {
        return SendRewrite::Passthrough;
    }
    let Some(frame) = unpack_proto_frame(packet) else {
        return SendRewrite::Passthrough;
    };
    match frame.emsg {
        EMSG_SERVICE_METHOD_REQUEST => handle_service_send(frame, managed),
        EMSG_CLIENT_GET_USER_STATS => handle_client_get_user_stats_send(frame, managed),
        EMSG_CLIENT_STORE_USER_STATS2 => {
            let app_id = crate::presence::playing_app_id();
            if app_id != 0 {
                crate::cloud::notify_cloud_stats_stored(app_id);
            }
            SendRewrite::Passthrough
        }
        _ => SendRewrite::Passthrough,
    }
}

fn handle_service_send(frame: ProtoFrame<'_>, managed: &dyn Fn(AppId) -> bool) -> SendRewrite {
    let Some(job) = find_bytes_field(frame.header, 12) else {
        return SendRewrite::Passthrough;
    };
    let Ok(job_name) = std::str::from_utf8(job) else {
        return SendRewrite::Passthrough;
    };
    if job_name.contains("GetAchievementsProgress") {
        record_progress_job(frame, managed);
        return SendRewrite::Passthrough;
    }
    if job_name.contains("GetGameAchievements") {
        record_game_ach_job(frame, managed);
        return SendRewrite::Passthrough;
    }
    if job_name.contains("GetUserAchievements") {
        record_user_ach_job(frame, managed);
        return SendRewrite::Passthrough;
    }
    if job_name.contains("GetUserStats") {
        return rewrite_get_user_stats_request(frame, managed);
    }
    SendRewrite::Passthrough
}

fn rewrite_get_user_stats_request(
    frame: ProtoFrame<'_>,
    managed: &dyn Fn(AppId) -> bool,
) -> SendRewrite {
    let Some(app_id) = find_varint_field(frame.body, 2).and_then(|value| u32::try_from(value).ok())
    else {
        return SendRewrite::Passthrough;
    };
    if app_id == 0 || !managed(app_id) {
        return SendRewrite::Passthrough;
    }
    if find_bytes_field(frame.body, 3).is_some_and(|sha| !sha.is_empty()) {
        return SendRewrite::Passthrough;
    }
    if let Some(job_id) = parse_service_header(frame.header).and_then(|hdr| hdr.job_id_source) {
        let mut state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
        if state.job_app.len() >= MAX_JOB_ENTRIES {
            state.job_app.clear();
        }
        state.job_app.insert(job_id, app_id);
    }
    let steam_id = resolve_steam_id(app_id);
    let Some(new_body) = replace_varint_field(frame.body, 1, steam_id) else {
        return SendRewrite::Passthrough;
    };
    let Some(packet) = build_proto_frame(frame.emsg, frame.header, &new_body) else {
        return SendRewrite::Passthrough;
    };
    emit_log(&format!("stats_userstats_rewritten app={app_id}"));
    SendRewrite::Replace(packet)
}

fn record_progress_job(frame: ProtoFrame<'_>, managed: &dyn Fn(AppId) -> bool) {
    let Some(app_ids) = parse_progress_app_ids(frame.body) else {
        return;
    };
    let lua_apps: Vec<AppId> = app_ids
        .into_iter()
        .filter(|&id| id != 0 && managed(id))
        .collect();
    if lua_apps.is_empty() {
        return;
    }
    let Some(job_id) = parse_service_header(frame.header).and_then(|hdr| hdr.job_id_source) else {
        return;
    };
    let mut state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
    if state.progress_jobs.len() >= MAX_JOB_ENTRIES {
        state.progress_jobs.clear();
    }
    state.progress_jobs.insert(job_id, lua_apps);
}

fn parse_progress_app_ids(body: &[u8]) -> Option<Vec<AppId>> {
    let mut out = Vec::new();
    let mut cursor = 0;
    while cursor < body.len() {
        let field = parse_field(body, &mut cursor)?;
        if field.number != 3 {
            continue;
        }
        match field.value {
            WireValue::Varint(value) => {
                if let Ok(id) = u32::try_from(value) {
                    out.push(id);
                }
            }
            WireValue::Bytes(bytes) => {
                let mut pos = 0;
                while pos < bytes.len() {
                    let (value, next) = decode_varint(bytes, pos)?;
                    pos = next;
                    if let Ok(id) = u32::try_from(value) {
                        out.push(id);
                    }
                }
            }
            _ => {}
        }
    }
    Some(out)
}

fn record_game_ach_job(frame: ProtoFrame<'_>, managed: &dyn Fn(AppId) -> bool) {
    let Some(app_id) = find_varint_field(frame.body, 1).and_then(|value| u32::try_from(value).ok())
    else {
        return;
    };
    if app_id == 0 || !managed(app_id) {
        return;
    }
    if find_varint_field(frame.body, 3).is_some_and(|value| value != 0) {
        return;
    }
    let Some(job_id) = parse_service_header(frame.header).and_then(|hdr| hdr.job_id_source) else {
        return;
    };
    let mut state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
    if state.game_ach_jobs.len() >= MAX_JOB_ENTRIES {
        state.game_ach_jobs.clear();
    }
    state.game_ach_jobs.insert(job_id, app_id);
}

fn record_user_ach_job(frame: ProtoFrame<'_>, managed: &dyn Fn(AppId) -> bool) {
    let Some(app_id) = find_varint_field(frame.body, 2).and_then(|value| u32::try_from(value).ok())
    else {
        return;
    };
    if app_id == 0 || !managed(app_id) {
        return;
    }
    let Some(job_id) = parse_service_header(frame.header).and_then(|hdr| hdr.job_id_source) else {
        return;
    };
    let mut state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
    if state.user_ach_jobs.len() >= MAX_JOB_ENTRIES {
        state.user_ach_jobs.clear();
    }
    state.user_ach_jobs.insert(job_id, app_id);
}

fn handle_client_get_user_stats_send(
    frame: ProtoFrame<'_>,
    managed: &dyn Fn(AppId) -> bool,
) -> SendRewrite {
    let Some(game_id) = find_fixed64_field(frame.body, 1) else {
        return SendRewrite::Passthrough;
    };
    let app_id = (game_id & 0x00FF_FFFF) as u32;
    if app_id == 0 || !managed(app_id) {
        return SendRewrite::Passthrough;
    }
    let Some(body) = replace_varint_field(frame.body, 3, u64::MAX) else {
        return SendRewrite::Passthrough;
    };
    let steam_id = resolve_steam_id(app_id);
    let Some(body) = replace_fixed64_field(&body, 4, steam_id) else {
        return SendRewrite::Passthrough;
    };
    let Some(packet) = build_proto_frame(frame.emsg, frame.header, &body) else {
        return SendRewrite::Passthrough;
    };
    emit_log(&format!(
        "stats_client_get_user_stats_rewritten app={app_id}"
    ));
    SendRewrite::Replace(packet)
}

/// 处理入站帧.
pub(crate) fn handle_recv_frame(packet: &[u8]) -> Option<Vec<u8>> {
    handle_recv_frame_with(packet, &crate::hooks::is_configured)
}

fn handle_recv_frame_with(packet: &[u8], managed: &dyn Fn(AppId) -> bool) -> Option<Vec<u8>> {
    let frame = unpack_proto_frame(packet)?;
    match frame.emsg {
        EMSG_SERVICE_METHOD_RESPONSE => handle_service_recv(frame, managed),
        EMSG_CLIENT_GET_USER_STATS_RESPONSE => handle_client_get_user_stats_recv(frame, managed),
        _ => None,
    }
}

fn handle_service_recv(frame: ProtoFrame<'_>, managed: &dyn Fn(AppId) -> bool) -> Option<Vec<u8>> {
    let hdr = parse_service_header(frame.header)?;
    let job = hdr.target_job_name?;
    let job_name = std::str::from_utf8(job).ok()?;
    if job_name.contains("GetAchievementsProgress") {
        return handle_progress_recv(frame, hdr);
    }
    if job_name.contains("GetGameAchievements") {
        handle_game_ach_recv(frame, hdr);
        return None;
    }
    if job_name.contains("GetUserAchievements") {
        return handle_user_ach_recv(frame, hdr, managed);
    }
    if job_name.contains("GetUserStats") {
        return handle_user_stats_recv(frame, hdr, managed);
    }
    None
}

fn handle_user_stats_recv(
    frame: ProtoFrame<'_>,
    hdr: ServiceHeader<'_>,
    managed: &dyn Fn(AppId) -> bool,
) -> Option<Vec<u8>> {
    let app_id = hdr.job_id_target.and_then(|job_id| {
        stats_state()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .job_app
            .remove(&job_id)
    });
    let new_header = replace_varint_field(frame.header, 13, ERESULT_OK)?;
    let new_body = match app_id {
        Some(app_id) if managed(app_id) => {
            let body = remove_field(frame.body, 4)?;
            emit_log(&format!("stats_userstats_response_stripped app={app_id}"));
            body
        }
        _ => frame.body.to_vec(),
    };
    build_proto_frame(frame.emsg, &new_header, &new_body)
}

fn handle_progress_recv(frame: ProtoFrame<'_>, hdr: ServiceHeader<'_>) -> Option<Vec<u8>> {
    let job_id = hdr.job_id_target?;
    let lua_apps = {
        let mut state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
        state.progress_jobs.remove(&job_id)?
    };
    let steam_root = {
        let state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
        state.steam_root.clone()?
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as u32;
    let mut entries: Vec<(AppId, Vec<u8>)> = Vec::new();
    let mut other_fields = Vec::new();
    let mut cursor = 0;
    while cursor < frame.body.len() {
        let field = parse_field(frame.body, &mut cursor)?;
        if field.number == 1 && field.wire_type == 2 {
            if let WireValue::Bytes(bytes) = field.value {
                let app_id = find_varint_field(bytes, 1)
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(0);
                entries.push((app_id, bytes.to_vec()));
            }
        } else {
            other_fields.extend_from_slice(&frame.body[field.start..field.end]);
        }
    }
    let mut changed = false;
    for app_id in lua_apps {
        let Some(total) = stats_schema::achievement_total(&steam_root, app_id) else {
            continue;
        };
        let unlocked = progress_unlocked(app_id, total);
        let entry = build_progress_entry(app_id, unlocked, total, now);
        if let Some(existing) = entries.iter_mut().find(|(id, _)| *id == app_id) {
            existing.1 = entry;
        } else {
            entries.push((app_id, entry));
        }
        changed = true;
        emit_log(&format!(
            "achievements_progress_injected app={app_id} unlocked={unlocked} total={total}"
        ));
    }
    if !changed {
        return None;
    }
    let mut body = other_fields;
    for (_, entry) in &entries {
        write_bytes_field(1, entry, &mut body);
    }
    let new_header = replace_varint_field(frame.header, 13, ERESULT_OK)?;
    build_proto_frame(frame.emsg, &new_header, &body)
}

fn progress_unlocked(app_id: AppId, total: u32) -> u32 {
    if crate::cloud::is_cloud_active() {
        let blocks = crate::cloud::cloud_get_achievements(app_id);
        if !blocks.is_empty() {
            let mut count = 0u32;
            for block in blocks {
                let mut bits = block.bits;
                while bits != 0 {
                    count += bits & 1;
                    bits >>= 1;
                }
            }
            return count.min(total);
        }
    }
    total
}

fn build_progress_entry(app_id: AppId, unlocked: u32, total: u32, now: u32) -> Vec<u8> {
    let mut out = Vec::new();
    write_varint_field(1, u64::from(app_id), &mut out);
    write_varint_field(2, u64::from(unlocked), &mut out);
    write_varint_field(3, u64::from(total), &mut out);
    let percentage = if total == 0 {
        0.0
    } else {
        unlocked as f32 * 100.0 / total as f32
    };
    write_fixed32_field(4, percentage.to_bits(), &mut out);
    write_varint_field(5, u64::from(unlocked >= total), &mut out);
    write_varint_field(6, u64::from(now), &mut out);
    out
}

fn handle_game_ach_recv(frame: ProtoFrame<'_>, hdr: ServiceHeader<'_>) {
    let Some(job_id) = hdr.job_id_target else {
        return;
    };
    let app_id = {
        let mut state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
        state.game_ach_jobs.remove(&job_id)
    };
    let Some(app_id) = app_id else {
        return;
    };
    let Some(cache) = parse_game_ach_response(frame.body) else {
        return;
    };
    let count = cache.achievements.len();
    let groups = cache.groups.len();
    {
        let mut state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
        if state.ach_cache.len() >= MAX_ACH_CACHE && !state.ach_cache.contains_key(&app_id) {
            state.ach_cache.clear();
        }
        state.ach_cache.insert(app_id, cache);
    }
    emit_log(&format!(
        "achievements_cached app={app_id} count={count} groups={groups}"
    ));
}

fn parse_game_ach_response(body: &[u8]) -> Option<GameAchCache> {
    let mut cache = GameAchCache::default();
    let mut cursor = 0;
    while cursor < body.len() {
        let field = parse_field(body, &mut cursor)?;
        match (field.number, field.wire_type, field.value) {
            (1, 2, WireValue::Bytes(bytes)) => {
                if cache.achievements.len() < MAX_ACHIEVEMENTS {
                    if let Some(def) = parse_ach_def(bytes) {
                        cache.achievements.push(def);
                    }
                }
            }
            (2, 0, WireValue::Varint(value)) => cache.schema_version = value as i32,
            (3, 2, WireValue::Bytes(bytes)) => {
                if cache.groups.len() < MAX_GROUPS {
                    if let Some(group) = parse_group_def(bytes) {
                        cache.groups.push(group);
                    }
                }
            }
            (4, 0, WireValue::Varint(value)) => cache.schema_hash = value as u32,
            _ => {}
        }
    }
    Some(cache)
}

fn parse_ach_def(bytes: &[u8]) -> Option<AchDef> {
    let mut def = AchDef::default();
    let mut cursor = 0;
    while cursor < bytes.len() {
        let field = parse_field(bytes, &mut cursor)?;
        match (field.number, field.wire_type, field.value) {
            (1, 2, WireValue::Bytes(value)) => {
                def.internal_name = String::from_utf8_lossy(value).into_owned();
            }
            (8, 0, WireValue::Varint(value)) => def.internal_key = value as u32,
            (10, 0, WireValue::Varint(value)) => def.max_progress_int = value as i32,
            (11, 0, WireValue::Varint(value)) => def.groupid = value as u32,
            (15, 5, _) => {
                let raw = bytes.get(field.tag_end..field.tag_end + 4)?;
                def.max_progress_float = f32::from_bits(u32::from_le_bytes(raw.try_into().ok()?));
            }
            _ => {}
        }
    }
    Some(def)
}

fn parse_group_def(bytes: &[u8]) -> Option<GroupDef> {
    let mut group = GroupDef::default();
    let mut cursor = 0;
    while cursor < bytes.len() {
        let field = parse_field(bytes, &mut cursor)?;
        match (field.number, field.wire_type, field.value) {
            (1, 0, WireValue::Varint(value)) => group.groupid = value as u32,
            (8, 0, WireValue::Varint(value)) => group.total_achievements = value as u32,
            _ => {}
        }
    }
    Some(group)
}

fn handle_user_ach_recv(
    frame: ProtoFrame<'_>,
    hdr: ServiceHeader<'_>,
    managed: &dyn Fn(AppId) -> bool,
) -> Option<Vec<u8>> {
    let job_id = hdr.job_id_target?;
    let app_id = {
        let mut state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
        state.user_ach_jobs.remove(&job_id)?
    };
    if !managed(app_id) {
        return None;
    }
    let (cache, steam_root) = {
        let state = stats_state().lock().unwrap_or_else(PoisonError::into_inner);
        (
            state.ach_cache.get(&app_id).cloned()?,
            state.steam_root.clone()?,
        )
    };
    if cache.achievements.is_empty() {
        return None;
    }
    let steam_id3 = hdr
        .steam_id
        .map(|steam_id| (steam_id & 0xFFFF_FFFF) as u32)
        .unwrap_or(0);
    let real_state = stats_schema::achievement_schema(&steam_root, app_id).and_then(|schema| {
        stats_schema::load_real_unlock_state(&steam_root, app_id, steam_id3, &schema)
    });
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as u32;
    let mut body = Vec::new();
    let mut group_done: HashMap<u32, (u32, u32)> = HashMap::new();
    for def in &cache.achievements {
        let (unlocked, unlock_time) = match real_state
            .as_ref()
            .and_then(|state| state.get(&def.internal_name))
        {
            Some(real) => (real.unlocked, real.unlock_time),
            None => (true, now),
        };
        let mut entry = Vec::new();
        write_varint_field(1, u64::from(def.internal_key), &mut entry);
        write_varint_field(2, u64::from(unlocked), &mut entry);
        write_fixed32_field(3, unlock_time, &mut entry);
        if unlocked {
            if def.max_progress_int > 0 {
                write_varint_field(4, def.max_progress_int as u64, &mut entry);
            }
            if def.max_progress_float > 0.0 {
                write_fixed32_field(5, def.max_progress_float.to_bits(), &mut entry);
            }
            let done = group_done.entry(def.groupid).or_insert((0, 0));
            done.0 += 1;
            if unlock_time > done.1 {
                done.1 = unlock_time;
            }
        } else {
            write_varint_field(4, 0, &mut entry);
            write_fixed32_field(5, 0, &mut entry);
        }
        write_bytes_field(1, &entry, &mut body);
    }
    write_varint_field(2, cache.schema_version as u64, &mut body);
    write_varint_field(3, u64::from(cache.schema_hash), &mut body);
    for group in &cache.groups {
        let mut entry = Vec::new();
        write_varint_field(1, u64::from(group.groupid), &mut entry);
        write_varint_field(2, 1, &mut entry);
        let (completed, last_time) = group_done.get(&group.groupid).copied().unwrap_or((0, 0));
        write_varint_field(3, u64::from(completed), &mut entry);
        let is_completed = group.total_achievements > 0 && completed >= group.total_achievements;
        write_varint_field(4, u64::from(is_completed), &mut entry);
        write_fixed32_field(9, if is_completed { last_time } else { 0 }, &mut entry);
        write_bytes_field(4, &entry, &mut body);
    }
    let new_header = replace_varint_field(frame.header, 13, ERESULT_OK)?;
    let packet = build_proto_frame(frame.emsg, &new_header, &body)?;
    emit_log(&format!(
        "achievements_synthesized app={app_id} achievements={} groups={}",
        cache.achievements.len(),
        cache.groups.len()
    ));
    Some(packet)
}

fn handle_client_get_user_stats_recv(
    frame: ProtoFrame<'_>,
    managed: &dyn Fn(AppId) -> bool,
) -> Option<Vec<u8>> {
    let game_id = find_fixed64_field(frame.body, 1)?;
    let app_id = (game_id & 0x00FF_FFFF) as u32;
    if app_id == 0 || !managed(app_id) {
        return None;
    }
    let mut body = remove_field(frame.body, 5)?;
    body = remove_field(&body, 6)?;
    body = replace_varint_field(&body, 2, ERESULT_OK)?;
    let blocks = crate::cloud::cloud_get_achievements(app_id);
    if !blocks.is_empty() {
        let mut crc = 0u32;
        for block in &blocks {
            let mut stat = Vec::new();
            write_varint_field(1, u64::from(block.stat_id), &mut stat);
            write_varint_field(2, u64::from(block.bits), &mut stat);
            write_bytes_field(5, &stat, &mut body);
            let mut ach = Vec::new();
            write_varint_field(1, u64::from(block.stat_id), &mut ach);
            for time in block.unlock_times {
                write_fixed32_field(2, time, &mut ach);
            }
            write_bytes_field(6, &ach, &mut body);
            crc ^= block.bits ^ block.stat_id;
        }
        body = replace_varint_field(&body, 3, u64::from(crc))?;
    }
    emit_log(&format!(
        "stats_client_get_user_stats_response app={app_id} cr_blocks={}",
        blocks.len()
    ));
    build_proto_frame(frame.emsg, frame.header, &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::write_fixed64_field;

    const APP: AppId = 4242;

    fn managed(id: AppId) -> bool {
        id == APP
    }

    fn service_request(job_name: &str, job_source: u64, body: &[u8]) -> Vec<u8> {
        let mut header = Vec::new();
        write_fixed64_field(10, job_source, &mut header);
        write_bytes_field(12, job_name.as_bytes(), &mut header);
        build_proto_frame(EMSG_SERVICE_METHOD_REQUEST, &header, body).unwrap()
    }

    fn service_response(job_name: &str, job_target: u64, body: &[u8]) -> Vec<u8> {
        let mut header = Vec::new();
        write_fixed64_field(11, job_target, &mut header);
        write_bytes_field(12, job_name.as_bytes(), &mut header);
        write_varint_field(13, 2, &mut header);
        build_proto_frame(EMSG_SERVICE_METHOD_RESPONSE, &header, body).unwrap()
    }

    fn reset_state() {
        let mut state = stats_state().lock().unwrap();
        state.steam_ids.clear();
        state.api_cache.clear();
        state.api_failed.clear();
        state.api_inflight.clear();
        state.job_app.clear();
        state.progress_jobs.clear();
        state.game_ach_jobs.clear();
        state.user_ach_jobs.clear();
        state.ach_cache.clear();
        state.enable_api = false;
    }

    #[test]
    fn get_user_stats_request_rewrites_steam_id_and_tracks_job() {
        reset_state();
        replace_stats_steam_ids([(APP, 76561198000000001)]);
        let mut body = Vec::new();
        write_varint_field(1, 1, &mut body);
        write_varint_field(2, u64::from(APP), &mut body);
        let packet = service_request("Player.GetUserStats#1", 77, &body);
        let SendRewrite::Replace(rewritten) = handle_send_frame_with(2, &packet, &managed) else {
            panic!("expected rewrite");
        };
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(find_varint_field(frame.body, 1), Some(76561198000000001));
        assert_eq!(find_varint_field(frame.body, 2), Some(u64::from(APP)));

        let mut response_body = Vec::new();
        write_bytes_field(1, b"sha", &mut response_body);
        write_bytes_field(4, b"stats", &mut response_body);
        let response = service_response("Player.GetUserStats#1", 77, &response_body);
        let rewritten = handle_recv_frame_with(&response, &managed).unwrap();
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(parse_service_header(frame.header).unwrap().eresult, Some(1));
        assert_eq!(find_bytes_field(frame.body, 4), None);
        assert_eq!(find_bytes_field(frame.body, 1), Some(b"sha".as_slice()));
        replace_stats_steam_ids([]);
    }

    #[test]
    fn get_user_stats_with_sha_schema_passes_through() {
        reset_state();
        let mut body = Vec::new();
        write_varint_field(2, u64::from(APP), &mut body);
        write_bytes_field(3, b"sha", &mut body);
        let packet = service_request("Player.GetUserStats#1", 78, &body);
        assert!(matches!(
            handle_send_frame_with(2, &packet, &managed),
            SendRewrite::Passthrough
        ));
    }

    #[test]
    fn unmanaged_app_passes_through() {
        reset_state();
        let mut body = Vec::new();
        write_varint_field(2, 9999, &mut body);
        let packet = service_request("Player.GetUserStats#1", 79, &body);
        assert!(matches!(
            handle_send_frame_with(2, &packet, &managed),
            SendRewrite::Passthrough
        ));
    }

    #[test]
    fn client_get_user_stats_818_rewrites_schema_version_and_steam_id() {
        reset_state();
        replace_stats_steam_ids([(APP, 76561198000000002)]);
        let mut body = Vec::new();
        write_fixed64_field(1, u64::from(APP), &mut body);
        write_varint_field(3, 5, &mut body);
        let packet = build_proto_frame(EMSG_CLIENT_GET_USER_STATS, &[], &body).unwrap();
        let SendRewrite::Replace(rewritten) = handle_send_frame_with(2, &packet, &managed) else {
            panic!("expected rewrite");
        };
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(find_varint_field(frame.body, 3), Some(u64::MAX));
        assert_eq!(find_fixed64_field(frame.body, 4), Some(76561198000000002));
        replace_stats_steam_ids([]);
    }

    #[test]
    fn client_get_user_stats_819_clears_stats_and_sets_ok() {
        reset_state();
        let mut body = Vec::new();
        write_fixed64_field(1, u64::from(APP), &mut body);
        write_varint_field(2, 2, &mut body);
        let mut stat = Vec::new();
        write_varint_field(1, 1, &mut stat);
        write_varint_field(2, 5, &mut stat);
        write_bytes_field(5, &stat, &mut body);
        let packet = build_proto_frame(EMSG_CLIENT_GET_USER_STATS_RESPONSE, &[], &body).unwrap();
        let rewritten = handle_recv_frame_with(&packet, &managed).unwrap();
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(find_varint_field(frame.body, 2), Some(1));
        assert_eq!(find_bytes_field(frame.body, 5), None);
    }

    #[test]
    fn game_achievements_cache_and_user_achievements_synthesis() {
        reset_state();
        let root = tempfile::tempdir().unwrap();
        configure_stats(false, root.path());
        let mut body = Vec::new();
        write_varint_field(1, u64::from(APP), &mut body);
        let request = service_request("Player.GetGameAchievements#1", 100, &body);
        assert!(matches!(
            handle_send_frame_with(2, &request, &managed),
            SendRewrite::Passthrough
        ));

        let mut ach = Vec::new();
        write_bytes_field(1, b"ACH_ONE", &mut ach);
        write_varint_field(8, 11, &mut ach);
        write_varint_field(10, 1, &mut ach);
        write_varint_field(11, 1, &mut ach);
        let mut group = Vec::new();
        write_varint_field(1, 1, &mut group);
        write_varint_field(8, 1, &mut group);
        let mut resp_body = Vec::new();
        write_bytes_field(1, &ach, &mut resp_body);
        write_varint_field(2, 3, &mut resp_body);
        write_bytes_field(3, &group, &mut resp_body);
        write_varint_field(4, 99, &mut resp_body);
        let response = service_response("Player.GetGameAchievements#1", 100, &resp_body);
        assert!(handle_recv_frame_with(&response, &managed).is_none());

        let mut user_body = Vec::new();
        write_varint_field(2, u64::from(APP), &mut user_body);
        let request = service_request("Player.GetUserAchievements#1", 101, &user_body);
        assert!(matches!(
            handle_send_frame_with(2, &request, &managed),
            SendRewrite::Passthrough
        ));
        let response = service_response("Player.GetUserAchievements#1", 101, &[]);
        let rewritten = handle_recv_frame_with(&response, &managed).unwrap();
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(parse_service_header(frame.header).unwrap().eresult, Some(1));
        let entry = find_bytes_field(frame.body, 1).unwrap();
        assert_eq!(find_varint_field(entry, 1), Some(11));
        assert_eq!(find_varint_field(entry, 2), Some(1));
        assert_eq!(find_varint_field(frame.body, 2), Some(3));
        assert_eq!(find_varint_field(frame.body, 3), Some(99));
    }

    #[test]
    fn progress_response_injects_schema_total() {
        reset_state();
        let root = tempfile::tempdir().unwrap();
        configure_stats(false, root.path());
        let stats_dir = root.path().join("appcache").join("stats");
        std::fs::create_dir_all(&stats_dir).unwrap();
        // 最小 schema: app -> stats -> 0 -> type ACHIEVEMENTS + bits -> 0/1.
        let mut schema = Vec::new();
        let push_group = |out: &mut Vec<u8>, name: &str, body: &[u8]| {
            out.push(0);
            out.extend_from_slice(name.as_bytes());
            out.push(0);
            out.extend_from_slice(body);
            out.push(8);
        };
        let mut bits = Vec::new();
        for index in 0..2 {
            let mut bit = Vec::new();
            bit.push(1);
            bit.extend_from_slice(b"name\0");
            bit.extend_from_slice(format!("ACH_{index}\0").as_bytes());
            push_group(&mut bits, &index.to_string(), &bit);
        }
        let mut stat = Vec::new();
        stat.push(1);
        stat.extend_from_slice(b"type\0ACHIEVEMENTS\0");
        push_group(&mut stat, "bits", &bits);
        let mut stats = Vec::new();
        push_group(&mut stats, "0", &stat);
        let mut app = Vec::new();
        push_group(&mut app, "stats", &stats);
        push_group(&mut schema, &APP.to_string(), &app);
        schema.push(8);
        std::fs::write(
            stats_dir.join(format!("UserGameStatsSchema_{APP}.bin")),
            schema,
        )
        .unwrap();

        let mut body = Vec::new();
        write_varint_field(3, u64::from(APP), &mut body);
        let request = service_request("Player.GetAchievementsProgress#1", 200, &body);
        assert!(matches!(
            handle_send_frame_with(2, &request, &managed),
            SendRewrite::Passthrough
        ));
        let response = service_response("Player.GetAchievementsProgress#1", 200, &[]);
        let rewritten = handle_recv_frame_with(&response, &managed).unwrap();
        let frame = unpack_proto_frame(&rewritten).unwrap();
        let entry = find_bytes_field(frame.body, 1).unwrap();
        assert_eq!(find_varint_field(entry, 1), Some(u64::from(APP)));
        assert_eq!(find_varint_field(entry, 2), Some(2));
        assert_eq!(find_varint_field(entry, 3), Some(2));
        assert_eq!(find_varint_field(entry, 5), Some(1));
    }
}
