//! Steam IPC 握手事件: 识别调用进程 / AppID, 驱动 Denuvo 授权窗口与持久化.
//!
//! 游戏进程建立 Steam IPC 管道时会先发 Handshake (带 pid). 用 pid 反查进程路径
//! 与环境变量判定 appid; 仅在真游戏进程且 app 在配置内时进入后续逻辑.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use stt_core::AppId;
use stt_platform::{process_creation_time, process_env_var, process_image_path};

use crate::denuvo::{DenuvoAuthStage, DenuvoAuthState};
use crate::protection_process::scan_process_protection;

const STEAM_PROCESS_NAMES: [&str; 6] = [
    "steam.exe",
    "steamwebhelper.exe",
    "steamservice.exe",
    "steamerrorreporter.exe",
    "gameoverlayui.exe",
    "gameoverlayui64.exe",
];

const STEAM_APP_ID_MASK: u64 = 0xFF_FFFF;
const APP_TICKET_STEAM_ID_OFFSET: usize = 8;
const APP_TICKET_MIN_STEAM_ID: usize = APP_TICKET_STEAM_ID_OFFSET + 8;

/// IPC 握手请求体 (layout: command u8 + version u32 + pid u32 + tid u32).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeRequest {
    pub version: u32,
    pub pid: u32,
    pub tid: u32,
}

/// 解析握手请求字节; 非 Handshake 或长度不足返回 None.
pub fn parse_handshake_request(bytes: &[u8]) -> Option<HandshakeRequest> {
    if bytes.len() < 13 || bytes[0] != crate::ipc::ipc_message::COMMAND_HANDSHAKE {
        return None;
    }
    Some(HandshakeRequest {
        version: u32::from_le_bytes(bytes[1..5].try_into().ok()?),
        pid: u32::from_le_bytes(bytes[5..9].try_into().ok()?),
        tid: u32::from_le_bytes(bytes[9..13].try_into().ok()?),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ProcessKey {
    pid: u32,
    creation_time: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessSnapshot {
    pub pid: u32,
    pub creation_time: u64,
    pub image_path: Option<PathBuf>,
    pub image_name: String,
    pub steam_client_process: bool,
    pub likely_game_process: bool,
    pub in_steam_library: bool,
    pub steam_app_id: Option<AppId>,
    pub steam_game_id_app_id: Option<AppId>,
    pub steam_overlay_game_id_app_id: Option<AppId>,
}

impl ProcessSnapshot {
    pub fn resolve_app_id(&self) -> AppId {
        self.steam_overlay_game_id_app_id
            .or(self.steam_game_id_app_id)
            .or(self.steam_app_id)
            .unwrap_or(0)
    }
}

fn parse_u64_masked_app_id(value: &str) -> Option<AppId> {
    let raw = value.trim().parse::<u64>().ok()?;
    let app_id = (raw & STEAM_APP_ID_MASK) as u32;
    (app_id != 0).then_some(app_id)
}

fn parse_u32_app_id(value: &str) -> Option<AppId> {
    let raw = value.trim().parse::<u32>().ok()?;
    (raw != 0).then_some(raw)
}

fn resolve_app_id_env(
    overlay: Option<&str>,
    game: Option<&str>,
    app: Option<&str>,
) -> (Option<AppId>, Option<AppId>, Option<AppId>) {
    (
        app.and_then(parse_u32_app_id),
        game.and_then(parse_u64_masked_app_id),
        overlay.and_then(parse_u64_masked_app_id),
    )
}

fn is_steam_process_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    STEAM_PROCESS_NAMES.contains(&lower.as_str())
}

fn is_under_steam_library(path: &Path) -> bool {
    let lower = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    lower.contains("\\steamapps\\common\\")
}

fn inspect_process(pid: u32) -> ProcessSnapshot {
    let creation_time = process_creation_time(pid).unwrap_or(0);
    let image_path = process_image_path(pid);
    let image_name = image_path
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let steam_client_process = is_steam_process_name(&image_name);
    let (steam_app_id, steam_game_id_app_id, steam_overlay_game_id_app_id) = resolve_app_id_env(
        process_env_var(pid, "SteamOverlayGameId").as_deref(),
        process_env_var(pid, "SteamGameId").as_deref(),
        process_env_var(pid, "SteamAppId").as_deref(),
    );
    let has_env = steam_app_id.is_some()
        || steam_game_id_app_id.is_some()
        || steam_overlay_game_id_app_id.is_some();
    let in_steam_library = image_path.as_deref().is_some_and(is_under_steam_library);
    ProcessSnapshot {
        pid,
        creation_time,
        image_path,
        image_name,
        steam_client_process,
        likely_game_process: !steam_client_process && has_env,
        in_steam_library,
        steam_app_id,
        steam_game_id_app_id,
        steam_overlay_game_id_app_id,
    }
}

#[derive(Debug)]
struct PipeBinding {
    process_key: ProcessKey,
    is_game: bool,
}

struct ProcessEntry {
    app_id: AppId,
    state: DenuvoAuthState,
    authorization_pipe: Option<u32>,
}

impl ProcessEntry {
    fn new(app_id: AppId) -> Self {
        Self {
            app_id,
            state: DenuvoAuthState::new(),
            authorization_pipe: None,
        }
    }
}

#[derive(Default)]
struct Runtime {
    processes: HashMap<ProcessKey, ProcessEntry>,
    pipes: HashMap<u32, PipeBinding>,
}

fn runtime() -> &'static Mutex<Runtime> {
    static RUNTIME: OnceLock<Mutex<Runtime>> = OnceLock::new();
    RUNTIME.get_or_init(|| Mutex::new(Runtime::default()))
}

fn lock_runtime() -> std::sync::MutexGuard<'static, Runtime> {
    runtime()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn emit_log(line: &str) {
    crate::ipc::hooks::emit_log(line);
}

/// 处理一条 IPC 请求; Handshake 进状态机, Destroy 清 pipe/进程绑定.
///
/// # Safety
/// p_read 须指向有效 CUtlBuffer.
pub(crate) unsafe fn handle_ipc_message(pipe: u32, p_read: *const u8) {
    let Some(len) = (unsafe { crate::ipc::ipc_buffer::written_len(p_read) }) else {
        return;
    };
    if len == 0 {
        return;
    }
    let Some(mut view) =
        (unsafe { crate::ipc::ipc_buffer::ReadView::from_buffer_head(p_read, len) })
    else {
        return;
    };
    let Some(command) = view.read_u8() else {
        return;
    };
    if command == crate::ipc::ipc_message::COMMAND_DESTROY {
        on_destroy(pipe);
        return;
    }
    if command != crate::ipc::ipc_message::COMMAND_HANDSHAKE || len < 13 {
        return;
    }
    let bytes = unsafe { crate::ipc::ipc_buffer::read_buffer_written(p_read, 13) };
    let Some(request) = parse_handshake_request(&bytes) else {
        return;
    };
    on_handshake(pipe, request);
}

/// 管道销毁: 去掉绑定; 进程没有其它管道时一并删掉状态, 重连重新握手扫描.
fn on_destroy(pipe: u32) -> bool {
    let Some((process_key, process_removed)) = ({
        let mut rt = lock_runtime();
        match rt.pipes.remove(&pipe) {
            Some(binding) => {
                let key = binding.process_key;
                let still_used = rt.pipes.values().any(|other| other.process_key == key);
                if !still_used {
                    rt.processes.remove(&key);
                }
                Some((key, !still_used))
            }
            None => None,
        }
    }) else {
        return false;
    };
    emit_log(&format!(
        "ipc_pipe_destroy pipe=0x{pipe:08x} pid={} process_removed={process_removed}",
        process_key.pid
    ));
    true
}

fn on_handshake(pipe: u32, request: HandshakeRequest) {
    if pipe == 0 || request.pid == 0 {
        return;
    }
    let snapshot = inspect_process(request.pid);
    if snapshot.creation_time == 0 {
        emit_log(&format!(
            "ipc_handshake_skip pipe=0x{pipe:08x} pid={} reason=no_process",
            request.pid
        ));
        return;
    }
    let app_id = snapshot.resolve_app_id();
    let configured = app_id != 0 && crate::hooks::is_configured(app_id);
    if !snapshot.likely_game_process || !configured {
        emit_log(&format!(
            "ipc_handshake_skip pipe=0x{pipe:08x} pid={} appid={} game={} configured={}",
            snapshot.pid, app_id, snapshot.likely_game_process, configured
        ));
        return;
    }

    let process_key = ProcessKey {
        pid: snapshot.pid,
        creation_time: snapshot.creation_time,
    };
    crate::inject::maybe_inject_game_process(snapshot.pid, snapshot.creation_time, app_id);
    let (forced_log, need_scan) = {
        let mut rt = lock_runtime();
        let (forced, scan) = {
            let entry = rt
                .processes
                .entry(process_key)
                .or_insert_with(|| ProcessEntry::new(app_id));
            entry.app_id = app_id;
            if crate::hooks::is_forced_denuvo(app_id) {
                if !entry.state.denuvo() {
                    entry.state.force_denuvo();
                    (true, false)
                } else {
                    (false, false)
                }
            } else if !entry.state.scanned() {
                (false, true)
            } else {
                (false, false)
            }
        };
        rt.pipes.insert(
            pipe,
            PipeBinding {
                process_key,
                is_game: snapshot.in_steam_library,
            },
        );
        (forced, scan)
    };
    if forced_log {
        emit_log(&format!(
            "denuvo_forced appid={app_id} protection_scan=skipped"
        ));
    }
    if need_scan {
        let report = scan_process_protection(snapshot.pid);
        emit_log(&format!("denuvo_scan {}", report.summary_line()));
        let mut rt = lock_runtime();
        if let Some(entry) = rt.processes.get_mut(&process_key) {
            entry.state.apply_scan(report.denuvo_detected);
        }
    }

    let ended = {
        let mut rt = lock_runtime();
        let Some(entry) = rt.processes.get_mut(&process_key) else {
            return;
        };
        if crate::hooks::is_forced_denuvo(app_id) && !entry.state.denuvo() {
            entry.state.force_denuvo();
        }
        let ended = entry.state.on_handshake(app_id);
        if ended {
            emit_log(&format!(
                "denuvo_auth_end appid={} stage={} handshakes={}",
                app_id,
                entry.state.stage().as_str(),
                entry.state.handshake_count()
            ));
        } else if entry.state.in_authorization_window() && entry.authorization_pipe.is_none() {
            entry.authorization_pipe = Some(pipe);
            emit_log(&format!(
                "denuvo_auth_pipe pipe=0x{pipe:08x} appid={} stage={}",
                app_id,
                entry.state.stage().as_str()
            ));
        }
        emit_log(&format!(
            "ipc_handshake pipe=0x{pipe:08x} pid={} appid={} in_library={} denuvo={} stage={} handshakes={}",
            snapshot.pid,
            app_id,
            snapshot.in_steam_library,
            entry.state.denuvo(),
            entry.state.stage().as_str(),
            entry.state.handshake_count()
        ));
        ended
    };
    if ended {
        persist_authorization(app_id);
    }
}

/// 管道是否已映射到进程 (已见过合法的游戏握手).
pub(crate) fn is_pipe_known(pipe: u32) -> bool {
    lock_runtime().pipes.contains_key(&pipe)
}

/// 该管道背后的进程是否是装在 Steam 库目录下的真游戏.
pub(crate) fn is_game_pipe(pipe: u32) -> bool {
    lock_runtime()
        .pipes
        .get(&pipe)
        .is_some_and(|binding| binding.is_game)
}

/// 管道是否处于 Denuvo 授权窗口 (仅首次握手选中的管道).
pub(crate) fn is_authorized_pipe(pipe: u32) -> bool {
    let rt = lock_runtime();
    let Some(binding) = rt.pipes.get(&pipe) else {
        return false;
    };
    let Some(entry) = rt.processes.get(&binding.process_key) else {
        return false;
    };
    entry.state.denuvo()
        && entry.state.stage() == DenuvoAuthStage::Authorizing
        && entry.authorization_pipe == Some(pipe)
}

/// 管道对应进程的 AppID.
pub(crate) fn pipe_app_id(pipe: u32) -> Option<AppId> {
    let rt = lock_runtime();
    let binding = rt.pipes.get(&pipe)?;
    rt.processes
        .get(&binding.process_key)
        .map(|entry| entry.app_id)
}

/// 从 AppTicket 偏移 8 读票主 SteamID.
pub(crate) fn extract_ticket_steam_id(ticket: &[u8]) -> Option<u64> {
    if ticket.len() < APP_TICKET_MIN_STEAM_ID {
        return None;
    }
    let steam_id = u64::from_le_bytes(
        ticket[APP_TICKET_STEAM_ID_OFFSET..APP_TICKET_MIN_STEAM_ID]
            .try_into()
            .ok()?,
    );
    (steam_id != 0).then_some(steam_id)
}

#[cfg(feature = "download-key")]
fn live_app_ticket(app_id: AppId) -> Option<Vec<u8>> {
    crate::key::cached_live_app_ticket(app_id)
        .or_else(|| stt_platform::read_app_ticket(app_id).ok())
}

#[cfg(not(feature = "download-key"))]
fn live_app_ticket(app_id: AppId) -> Option<Vec<u8>> {
    stt_platform::read_app_ticket(app_id).ok()
}

/// 授权窗口结束时把本次会话的票与身份整套写入凭据库.
fn persist_authorization(app_id: AppId) {
    if app_id == 0 || !crate::hooks::is_configured(app_id) {
        emit_log(&format!(
            "denuvo_persist_skip appid={app_id} reason=not_configured"
        ));
        return;
    }
    let Some(app_ticket) = live_app_ticket(app_id) else {
        emit_log(&format!(
            "denuvo_persist_skip appid={app_id} reason=no_appticket"
        ));
        return;
    };
    let Some(steam_id) = extract_ticket_steam_id(&app_ticket) else {
        emit_log(&format!(
            "denuvo_persist_skip appid={app_id} reason=bad_appticket size={}",
            app_ticket.len()
        ));
        return;
    };
    let eticket = stt_platform::read_eticket(app_id)
        .ok()
        .filter(|bytes| !bytes.is_empty());
    let app_ok = stt_platform::write_app_ticket(app_id, &app_ticket).is_ok();
    let id_ok = stt_platform::write_steam_id(app_id, steam_id).is_ok();
    let e_ok = eticket
        .as_deref()
        .is_some_and(|bytes| stt_platform::write_eticket(app_id, bytes).is_ok());
    emit_log(&format!(
        "denuvo_persist appid={app_id} appticket={}({}) eticket={}({}) id_ok={}",
        app_ticket.len(),
        app_ok,
        eticket.as_deref().map_or(0, <[u8]>::len),
        e_ok,
        id_ok
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_request_parses_pid() {
        let mut bytes = vec![crate::ipc::ipc_message::COMMAND_HANDSHAKE];
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&4242u32.to_le_bytes());
        bytes.extend_from_slice(&7u32.to_le_bytes());
        let request = parse_handshake_request(&bytes).unwrap();
        assert_eq!(request.version, 1);
        assert_eq!(request.pid, 4242);
        assert_eq!(request.tid, 7);
    }

    #[test]
    fn handshake_request_rejects_other_commands_and_short_input() {
        assert!(parse_handshake_request(&[]).is_none());
        let mut short = vec![crate::ipc::ipc_message::COMMAND_HANDSHAKE];
        short.extend_from_slice(&[0u8; 11]);
        assert!(parse_handshake_request(&short).is_none());
        let other = [crate::ipc::ipc_message::COMMAND_INTERFACE_CALL; 16];
        assert!(parse_handshake_request(&other).is_none());
    }

    #[test]
    fn env_app_id_prefers_overlay_then_game_then_app() {
        let (app, game, overlay) = resolve_app_id_env(Some("1903340"), Some("480"), Some("1234"));
        let snapshot = ProcessSnapshot {
            pid: 1,
            creation_time: 1,
            image_path: None,
            image_name: String::new(),
            steam_client_process: false,
            likely_game_process: true,
            in_steam_library: false,
            steam_app_id: app,
            steam_game_id_app_id: game,
            steam_overlay_game_id_app_id: overlay,
        };
        assert_eq!(snapshot.resolve_app_id(), 1_903_340);
    }

    #[test]
    fn game_id_masks_to_24_bits() {
        assert_eq!(parse_u64_masked_app_id("0x1000001"), None);
        assert_eq!(parse_u64_masked_app_id("4294967297"), Some(1));
        assert_eq!(parse_u64_masked_app_id("1903340"), Some(1_903_340));
        assert_eq!(parse_u64_masked_app_id("abc"), None);
        assert_eq!(parse_u32_app_id("0"), None);
        assert_eq!(parse_u32_app_id("480"), Some(480));
    }

    #[test]
    fn steam_library_and_process_names_are_detected() {
        assert!(is_under_steam_library(Path::new(
            "D:\\SteamLibrary\\steamapps\\common\\Game\\game.exe"
        )));
        assert!(is_under_steam_library(Path::new(
            "D:/steamapps/common/Game/game.exe"
        )));
        assert!(!is_under_steam_library(Path::new("C:\\Tool\\tool.exe")));
        assert!(is_steam_process_name("Steam.exe"));
        assert!(is_steam_process_name("gameoverlayui64.exe"));
        assert!(!is_steam_process_name("game.exe"));
    }

    #[test]
    fn destroy_removes_pipe_and_last_process_state() {
        let process_key = ProcessKey {
            pid: 999_991,
            creation_time: 0xABCD,
        };
        {
            let mut rt = lock_runtime();
            rt.processes.insert(process_key, ProcessEntry::new(42));
            rt.pipes.insert(
                0x7A01,
                PipeBinding {
                    process_key,
                    is_game: true,
                },
            );
            rt.pipes.insert(
                0x7A02,
                PipeBinding {
                    process_key,
                    is_game: true,
                },
            );
        }
        assert!(on_destroy(0x7A01));
        {
            let rt = lock_runtime();
            assert!(!rt.pipes.contains_key(&0x7A01));
            assert!(rt.pipes.contains_key(&0x7A02));
            assert!(rt.processes.contains_key(&process_key));
        }
        assert!(on_destroy(0x7A02));
        {
            let rt = lock_runtime();
            assert!(!rt.pipes.contains_key(&0x7A02));
            assert!(!rt.processes.contains_key(&process_key));
        }
        assert!(!on_destroy(0x7A02));
    }

    #[test]
    fn ticket_steam_id_extraction_checks_length_and_zero() {
        let mut ticket = vec![0u8; 24];
        ticket[8..16].copy_from_slice(&76561198000000000u64.to_le_bytes());
        assert_eq!(
            extract_ticket_steam_id(&ticket),
            Some(76_561_198_000_000_000)
        );
        assert_eq!(extract_ticket_steam_id(&ticket[..15]), None);
        let zero = vec![0u8; 24];
        assert_eq!(extract_ticket_steam_id(&zero), None);
    }
}
