//! 联机运行时子进程代理.
//!
//! Steam 客户端进程内无法创建 Steamworks IPC pipe, 所以把 Steam API 适配层放到
//! 独立联机辅助子进程; 本模块负责拉起子进程, 经 JSON 行转发命令与状态.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use stt_connect::{NodeId, RoomPhase};

use crate::connect::{
    clear_start_failure, connect_paths, set_start_failure, ConnectChatEntry, ConnectConfig,
    ConnectLobbyInfo, ConnectMemberInfo, ConnectProbe, ConnectStatus, ConnectTunRoute, ConnectView,
};

const CONNECT_SALT: &[u8] = b"ConnectTool_VPN_Salt_v1";
const STATE_INTERVAL: Duration = Duration::from_millis(25);
const POLL_INTERVAL: Duration = Duration::from_millis(5);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ProxyRoute {
    pub ip: String,
    pub steam_id: u64,
    pub name: String,
    pub is_local: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ProxyMember {
    pub steam_id: u64,
    pub name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ProxyLobby {
    pub id: u64,
    pub name: String,
    pub host_name: String,
    pub host_id: u64,
    pub mode: String,
    pub members: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ProxyChat {
    pub sender_id: u64,
    pub sender_name: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ProxyView {
    pub active: bool,
    pub mode: String,
    pub phase: String,
    pub steam_id: u64,
    pub lobby_id: u64,
    pub is_host: bool,
    pub host_id: u64,
    pub listening: bool,
    pub bind_port: u16,
    pub local_port: u16,
    pub local_clients: usize,
    pub searching: bool,
    pub lobby_matches: u32,
    pub tun_ip: String,
    pub tun_device: String,
    pub routes: Vec<ProxyRoute>,
    pub members: Vec<ProxyMember>,
    pub lobbies: Vec<ProxyLobby>,
    pub chat: Vec<ProxyChat>,
    pub invite_lobby: u64,
    pub error: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ProxyProbe {
    pub steam_running: bool,
    pub init_ok: bool,
    pub networking_sockets: bool,
    pub networking_messages: bool,
    pub matchmaking: bool,
    pub steam_id: u64,
    pub node_id: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub(crate) enum HelperCmd {
    Configure {
        id: u64,
        enabled: bool,
        mode: String,
        bind_port: u16,
        local_port: u16,
        room_name: String,
        publish: bool,
        remote_port: u16,
    },
    Start {
        id: u64,
    },
    CreateLobby {
        id: u64,
    },
    RefreshLobbies {
        id: u64,
    },
    JoinLobby {
        id: u64,
        lobby_id: u64,
    },
    LeaveLobby {
        id: u64,
    },
    SendChat {
        id: u64,
        text: String,
    },
    Shutdown {
        id: u64,
    },
}

impl HelperCmd {
    const fn id(&self) -> u64 {
        match self {
            Self::Configure { id, .. }
            | Self::Start { id }
            | Self::CreateLobby { id }
            | Self::RefreshLobbies { id }
            | Self::JoinLobby { id, .. }
            | Self::LeaveLobby { id }
            | Self::SendChat { id, .. }
            | Self::Shutdown { id } => *id,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum HelperMsg {
    Reply {
        id: u64,
        ok: bool,
        #[serde(default)]
        error: String,
        #[serde(default)]
        probe: Option<ProxyProbe>,
    },
    State {
        view: ProxyView,
    },
}

fn phase_name(phase: RoomPhase) -> &'static str {
    match phase {
        RoomPhase::Idle => "idle",
        RoomPhase::Reconnecting => "reconnecting",
        RoomPhase::Creating => "creating",
        RoomPhase::Joining => "joining",
        RoomPhase::Joined => "joined",
        RoomPhase::Leaving => "leaving",
        RoomPhase::Failed => "failed",
    }
}

fn phase_from_name(name: &str) -> RoomPhase {
    match name {
        "reconnecting" => RoomPhase::Reconnecting,
        "creating" => RoomPhase::Creating,
        "joining" => RoomPhase::Joining,
        "joined" => RoomPhase::Joined,
        "leaving" => RoomPhase::Leaving,
        "failed" => RoomPhase::Failed,
        _ => RoomPhase::Idle,
    }
}

impl ProxyView {
    pub(crate) fn from_view(view: &ConnectView) -> Self {
        Self {
            active: view.active,
            mode: view.mode.clone(),
            phase: phase_name(view.phase).to_owned(),
            steam_id: view.steam_id,
            lobby_id: view.lobby_id,
            is_host: view.is_host,
            host_id: view.host_id,
            listening: view.listening,
            bind_port: view.bind_port,
            local_port: view.local_port,
            local_clients: view.local_clients,
            searching: view.searching,
            lobby_matches: view.lobby_matches,
            tun_ip: view.tun_ip.clone(),
            tun_device: view.tun_device.clone(),
            routes: view
                .routes
                .iter()
                .map(|route| ProxyRoute {
                    ip: route.ip.clone(),
                    steam_id: route.steam_id,
                    name: route.name.clone(),
                    is_local: route.is_local,
                })
                .collect(),
            members: view
                .members
                .iter()
                .map(|member| ProxyMember {
                    steam_id: member.steam_id,
                    name: member.name.clone(),
                })
                .collect(),
            lobbies: view
                .lobbies
                .iter()
                .map(|lobby| ProxyLobby {
                    id: lobby.id,
                    name: lobby.name.clone(),
                    host_name: lobby.host_name.clone(),
                    host_id: lobby.host_id,
                    mode: lobby.mode.clone(),
                    members: lobby.members,
                })
                .collect(),
            chat: view
                .chat
                .iter()
                .map(|entry| ProxyChat {
                    sender_id: entry.sender_id,
                    sender_name: entry.sender_name.clone(),
                    text: entry.text.clone(),
                })
                .collect(),
            invite_lobby: view.invite_lobby,
            error: view.error.clone(),
        }
    }

    pub(crate) fn into_view(self) -> ConnectView {
        ConnectView {
            active: self.active,
            mode: self.mode,
            phase: phase_from_name(&self.phase),
            steam_id: self.steam_id,
            lobby_id: self.lobby_id,
            is_host: self.is_host,
            host_id: self.host_id,
            listening: self.listening,
            bind_port: self.bind_port,
            local_port: self.local_port,
            local_clients: self.local_clients,
            searching: self.searching,
            lobby_matches: self.lobby_matches,
            tun_ip: self.tun_ip,
            tun_device: self.tun_device,
            routes: self
                .routes
                .into_iter()
                .map(|route| ConnectTunRoute {
                    ip: route.ip,
                    steam_id: route.steam_id,
                    name: route.name,
                    is_local: route.is_local,
                })
                .collect(),
            members: self
                .members
                .into_iter()
                .map(|member| ConnectMemberInfo {
                    steam_id: member.steam_id,
                    name: member.name,
                })
                .collect(),
            lobbies: self
                .lobbies
                .into_iter()
                .map(|lobby| ConnectLobbyInfo {
                    id: lobby.id,
                    name: lobby.name,
                    host_name: lobby.host_name,
                    host_id: lobby.host_id,
                    mode: lobby.mode,
                    members: lobby.members,
                })
                .collect(),
            chat: self
                .chat
                .into_iter()
                .map(|entry| ConnectChatEntry {
                    sender_id: entry.sender_id,
                    sender_name: entry.sender_name,
                    text: entry.text,
                })
                .collect(),
            invite_lobby: self.invite_lobby,
            error: self.error,
        }
    }
}

impl ProxyProbe {
    fn from_probe(probe: &ConnectProbe) -> Self {
        Self {
            steam_running: probe.steam_running,
            init_ok: probe.init_ok,
            networking_sockets: probe.networking_sockets,
            networking_messages: probe.networking_messages,
            matchmaking: probe.matchmaking,
            steam_id: probe.steam_id,
            node_id: probe.node_id.as_bytes().to_vec(),
        }
    }

    fn into_probe(self) -> ConnectProbe {
        let mut bytes = [0u8; 32];
        let len = self.node_id.len().min(bytes.len());
        bytes[..len].copy_from_slice(&self.node_id[..len]);
        let node_id = if len == 32 {
            NodeId::from_bytes(bytes)
        } else {
            NodeId::generate(self.steam_id, CONNECT_SALT)
        };
        ConnectProbe {
            steam_running: self.steam_running,
            init_ok: self.init_ok,
            networking_sockets: self.networking_sockets,
            networking_messages: self.networking_messages,
            matchmaking: self.matchmaking,
            steam_id: self.steam_id,
            node_id,
        }
    }
}

#[derive(Debug)]
struct ReplyData {
    ok: bool,
    error: String,
    probe: Option<ProxyProbe>,
}

enum HelperProcess {
    Child(Child),
    Elevated(stt_platform::ElevatedProcess),
}

impl HelperProcess {
    fn kill(&mut self) {
        match self {
            Self::Child(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            Self::Elevated(process) => process.kill(),
        }
    }

    fn try_wait(&mut self) -> bool {
        match self {
            Self::Child(child) => matches!(child.try_wait(), Ok(Some(_))),
            Self::Elevated(process) => process.try_wait(),
        }
    }
}

struct Session {
    generation: u64,
    process: HelperProcess,
    writer: TcpStream,
    next_id: u64,
    pending: HashMap<u64, mpsc::Sender<ReplyData>>,
    elevated: bool,
}

#[derive(Default)]
struct ProxyState {
    helper: Option<PathBuf>,
    config: Option<ConnectConfig>,
    generation: u64,
    session: Option<Session>,
    view: ConnectView,
    active: bool,
    failure: Option<String>,
    probe: Option<ConnectProbe>,
}

static PROXY: OnceLock<Mutex<ProxyState>> = OnceLock::new();

fn lock_state() -> MutexGuard<'static, ProxyState> {
    PROXY
        .get_or_init(|| Mutex::new(ProxyState::default()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// 宿主指定辅助程序路径; 设置后联机 API 走子进程代理.
pub(crate) fn set_helper_path(path: Option<PathBuf>) {
    lock_state().helper = path;
}

pub(crate) fn is_configured() -> bool {
    lock_state().helper.is_some()
}

fn request<F>(state: &mut ProxyState, build: F) -> Result<Receiver<ReplyData>, String>
where
    F: FnOnce(u64) -> HelperCmd,
{
    if state.session.is_none() {
        let message = state
            .failure
            .clone()
            .unwrap_or_else(|| "联机服务正在启动, 请稍候再试".to_owned());
        return Err(message);
    }
    let Some(session) = state.session.as_mut() else {
        return Err("联机辅助进程未启动".to_owned());
    };
    let id = session.next_id;
    session.next_id += 1;
    let line = serde_json::to_string(&build(id)).map_err(|err| format!("请求序列化失败: {err}"))?;
    let (tx, rx) = mpsc::channel();
    session.pending.insert(id, tx);
    if writeln!(session.writer, "{line}").is_err() || session.writer.flush().is_err() {
        session.pending.remove(&id);
        return Err("写入联机辅助进程失败".to_owned());
    }
    Ok(rx)
}

fn expect_reply(rx: Receiver<ReplyData>, timeout: Duration) -> Result<ReplyData, String> {
    match rx.recv_timeout(timeout) {
        Ok(reply) if reply.ok => Ok(reply),
        Ok(reply) => Err(if reply.error.is_empty() {
            "联机辅助进程未返回原因".to_owned()
        } else {
            reply.error
        }),
        Err(RecvTimeoutError::Timeout) => Err("联机辅助进程响应超时".to_owned()),
        Err(RecvTimeoutError::Disconnected) => Err("联机辅助进程已退出".to_owned()),
    }
}

fn abort_session(state: &mut ProxyState) {
    if let Some(mut session) = state.session.take() {
        session.process.kill();
    }
    state.view = ConnectView::default();
    state.probe = None;
}

fn set_proxy_failure(message: Option<String>) {
    let mut state = lock_state();
    state.failure = message.clone();
    match message {
        Some(message) => set_start_failure(&message),
        None => clear_start_failure(),
    }
}

/// 清掉启动失败原因, 让界面回到"连接中"状态 (等待 Steam 就绪时用).
pub(crate) fn clear_failure() {
    set_proxy_failure(None);
}

/// 配置变化同步到子进程 (无子进程时只记住配置, 启动时再发).
pub(crate) fn configure(config: &ConnectConfig) {
    if !config.enabled {
        {
            let mut state = lock_state();
            state.config = Some(config.clone());
            state.failure = None;
        }
        clear_start_failure();
        shutdown();
        return;
    }
    let restart = {
        let mut state = lock_state();
        state.config = Some(config.clone());
        state.failure = None;
        clear_start_failure();
        match state.session.as_ref() {
            Some(session) => session.elevated != needs_elevation(config),
            None => return,
        }
    };
    if restart {
        // 模式切换需要不同的权限级别, 关掉旧辅助进程让后台线程按新配置重启.
        shutdown();
        return;
    }
    let receiver = {
        let mut state = lock_state();
        request(&mut state, |id| HelperCmd::Configure {
            id,
            enabled: config.enabled,
            mode: config.mode.clone(),
            bind_port: config.bind_port,
            local_port: config.local_port,
            room_name: config.room_name.clone(),
            publish: config.publish,
            remote_port: config.remote_port,
        })
        .ok()
    };
    if let Some(rx) = receiver {
        let _ = expect_reply(rx, Duration::from_secs(2));
    }
}

fn needs_elevation(config: &ConnectConfig) -> bool {
    config.mode == "tun" && !stt_platform::is_elevated()
}

fn random_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::with_capacity(32);
    for _ in 0..2 {
        let state = std::collections::hash_map::RandomState::new();
        let mut hasher = state.build_hasher();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        hasher.write_u128(nanos);
        hasher.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", hasher.finish()));
    }
    out
}

fn accept_helper(listener: &TcpListener, token: &str) -> Result<TcpStream, String> {
    listener
        .set_nonblocking(true)
        .map_err(|err| format!("联机辅助通道设置失败: {err}"))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err("联机辅助进程连接超时".to_owned());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => return Err(format!("联机辅助通道接收失败: {err}")),
        }
    };
    stream
        .set_nonblocking(false)
        .map_err(|err| format!("联机辅助通道设置失败: {err}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|err| format!("联机辅助通道设置失败: {err}"))?;
    let clone = stream
        .try_clone()
        .map_err(|err| format!("联机辅助通道复制失败: {err}"))?;
    let mut reader = BufReader::new(clone);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|err| format!("联机辅助握手失败: {err}"))?;
    if line.trim() != token {
        return Err("联机辅助握手校验失败".to_owned());
    }
    stream
        .set_read_timeout(None)
        .map_err(|err| format!("联机辅助通道设置失败: {err}"))?;
    Ok(stream)
}

fn spawn_helper(helper: &PathBuf, config: &ConnectConfig) -> Result<Session, String> {
    let (dll, wintun) = connect_paths();
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|err| format!("联机辅助通道创建失败: {err}"))?;
    let port = listener
        .local_addr()
        .map_err(|err| format!("联机辅助通道地址读取失败: {err}"))?
        .port();
    let token = random_token();
    let mut args = vec![
        "--port".to_owned(),
        port.to_string(),
        "--token".to_owned(),
        token.clone(),
    ];
    if let Some(dll) = dll {
        args.push("--dll".to_owned());
        args.push(dll.to_string_lossy().into_owned());
    }
    if let Some(wintun) = wintun {
        args.push("--wintun".to_owned());
        args.push(wintun.to_string_lossy().into_owned());
    }
    let elevated = needs_elevation(config);
    let mut process = if elevated {
        match stt_platform::spawn_elevated(helper, &args, None) {
            Ok(process) => HelperProcess::Elevated(process),
            Err(stt_platform::ElevateError::Cancelled) => {
                return Err(
                    "已取消授权, 无法配置 TUN 虚拟网卡. 可重新启用联机工具或切换到 TCP 转发"
                        .to_owned(),
                );
            }
            Err(err) => return Err(format!("请求管理员权限失败: {err}")),
        }
    } else {
        let mut command = Command::new(helper);
        command.args(&args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("联机辅助进程启动失败: {err}"))?;
        HelperProcess::Child(child)
    };
    let stream = match accept_helper(&listener, &token) {
        Ok(stream) => stream,
        Err(err) => {
            process.kill();
            return Err(err);
        }
    };
    let writer = match stream.try_clone() {
        Ok(writer) => writer,
        Err(err) => {
            process.kill();
            return Err(format!("联机辅助通道复制失败: {err}"));
        }
    };
    let generation = {
        let mut state = lock_state();
        state.generation += 1;
        state.generation
    };
    let session = Session {
        generation,
        process,
        writer,
        next_id: 1,
        pending: HashMap::new(),
        elevated,
    };
    let reader = std::thread::Builder::new()
        .name("connect-helper-out".to_owned())
        .spawn(move || read_helper_output(stream, generation));
    if reader.is_err() {
        return Err("无法启动联机辅助读取线程".to_owned());
    }
    Ok(session)
}

pub(crate) fn start(config: &ConnectConfig) -> Result<ConnectProbe, String> {
    let (helper, reuse) = {
        let mut state = lock_state();
        if state.active {
            return Err("已启动".to_owned());
        }
        state.config = Some(config.clone());
        state.failure = None;
        state.view = ConnectView::default();
        let need = needs_elevation(config);
        let reuse = state
            .session
            .as_ref()
            .is_some_and(|session| session.elevated == need);
        if !reuse && state.session.is_some() {
            abort_session(&mut state);
        }
        (state.helper.clone(), reuse)
    };
    if !reuse {
        let Some(helper) = helper else {
            let message = "未配置联机辅助程序".to_owned();
            set_proxy_failure(Some(message.clone()));
            return Err(message);
        };
        if !helper.is_file() {
            let message = format!("缺少联机辅助程序 {}", helper.display());
            set_proxy_failure(Some(message.clone()));
            return Err(message);
        }
        let session = match spawn_helper(&helper, config) {
            Ok(session) => session,
            Err(message) => {
                set_proxy_failure(Some(message.clone()));
                return Err(message);
            }
        };
        let mut state = lock_state();
        if !state.config.as_ref().is_some_and(|current| current.enabled) {
            drop(state);
            let mut session = session;
            session.process.kill();
            return Err("工具未启用".to_owned());
        }
        state.session = Some(session);
    }

    let configure_rx = {
        let mut state = lock_state();
        let result = request(&mut state, |id| HelperCmd::Configure {
            id,
            enabled: config.enabled,
            mode: config.mode.clone(),
            bind_port: config.bind_port,
            local_port: config.local_port,
            room_name: config.room_name.clone(),
            publish: config.publish,
            remote_port: config.remote_port,
        });
        match result {
            Ok(rx) => rx,
            Err(message) => {
                abort_session(&mut state);
                set_proxy_failure(Some(message.clone()));
                return Err(message);
            }
        }
    };
    if let Err(message) = expect_reply(configure_rx, Duration::from_secs(3)) {
        let mut state = lock_state();
        abort_session(&mut state);
        drop(state);
        set_proxy_failure(Some(message.clone()));
        return Err(message);
    }

    let start_rx = {
        let mut state = lock_state();
        match request(&mut state, |id| HelperCmd::Start { id }) {
            Ok(rx) => rx,
            Err(message) => {
                abort_session(&mut state);
                set_proxy_failure(Some(message.clone()));
                return Err(message);
            }
        }
    };
    let reply = match expect_reply(start_rx, Duration::from_secs(20)) {
        Ok(reply) => reply,
        Err(message) => {
            // 保留辅助进程, 下次重试直接复用, 避免重复弹 UAC.
            set_proxy_failure(Some(message.clone()));
            return Err(message);
        }
    };
    let Some(probe_wire) = reply.probe else {
        let message = "联机辅助进程未返回探测信息".to_owned();
        set_proxy_failure(Some(message.clone()));
        return Err(message);
    };
    let probe = probe_wire.into_probe();
    {
        let mut state = lock_state();
        state.active = true;
        state.failure = None;
        state.probe = Some(probe.clone());
        state.view = ConnectView {
            active: true,
            mode: config.mode.clone(),
            bind_port: config.bind_port,
            local_port: config.local_port,
            ..ConnectView::default()
        };
    }
    clear_start_failure();
    Ok(probe)
}

pub(crate) fn is_ready() -> bool {
    lock_state().active
}

pub(crate) fn status() -> ConnectStatus {
    let state = lock_state();
    if state.active {
        return ConnectStatus::Active;
    }
    match state.config.as_ref() {
        Some(config) if config.enabled => {
            ConnectStatus::Failed(state.failure.clone().unwrap_or_else(|| "未启动".to_owned()))
        }
        _ => ConnectStatus::Disabled,
    }
}

pub(crate) fn view() -> ConnectView {
    lock_state().view.clone()
}

pub(crate) fn steam_id() -> u64 {
    lock_state().view.steam_id
}

pub(crate) fn lobby_id() -> u64 {
    lock_state().view.lobby_id
}

pub(crate) fn phase() -> RoomPhase {
    lock_state().view.phase
}

pub(crate) fn last_error() -> String {
    lock_state().view.error.clone()
}

pub(crate) fn member_count() -> i32 {
    let state = lock_state();
    if state.view.lobby_id == 0 {
        0
    } else {
        state.view.members.len() as i32
    }
}

pub(crate) fn lobby_owner() -> u64 {
    let state = lock_state();
    if state.view.lobby_id == 0 {
        0
    } else {
        state.view.host_id
    }
}

pub(crate) fn create_lobby() -> Result<(), String> {
    let rx = {
        let mut state = lock_state();
        request(&mut state, |id| HelperCmd::CreateLobby { id })?
    };
    expect_reply(rx, Duration::from_secs(5)).map(|_| ())
}

pub(crate) fn refresh_lobbies() -> Result<(), String> {
    let rx = {
        let mut state = lock_state();
        request(&mut state, |id| HelperCmd::RefreshLobbies { id })?
    };
    expect_reply(rx, Duration::from_secs(3)).map(|_| ())
}

pub(crate) fn join_lobby(lobby_id: u64) -> Result<(), String> {
    if lobby_id == 0 {
        return Err("大厅 ID 为空".to_owned());
    }
    let rx = {
        let mut state = lock_state();
        request(&mut state, |id| HelperCmd::JoinLobby { id, lobby_id })?
    };
    expect_reply(rx, Duration::from_secs(3)).map(|_| ())
}

pub(crate) fn leave_lobby() {
    let receiver = {
        let mut state = lock_state();
        request(&mut state, |id| HelperCmd::LeaveLobby { id }).ok()
    };
    if let Some(rx) = receiver {
        let _ = rx.recv_timeout(Duration::from_secs(2));
    }
}

pub(crate) fn send_chat(text: &str) -> Result<(), String> {
    let rx = {
        let mut state = lock_state();
        request(&mut state, |id| HelperCmd::SendChat {
            id,
            text: text.to_owned(),
        })?
    };
    expect_reply(rx, Duration::from_secs(3)).map(|_| ())
}

pub(crate) fn shutdown() {
    let receiver = {
        let mut state = lock_state();
        state.active = false;
        state.failure = None;
        clear_start_failure();
        if state.session.is_none() {
            return;
        }
        request(&mut state, |id| HelperCmd::Shutdown { id }).ok()
    };
    if let Some(rx) = receiver {
        let _ = rx.recv_timeout(Duration::from_secs(3));
    }
    let session = {
        let mut state = lock_state();
        state.view = ConnectView::default();
        state.probe = None;
        state.session.take()
    };
    if let Some(mut session) = session {
        let deadline = Instant::now() + Duration::from_millis(3000);
        loop {
            if session.process.try_wait() {
                break;
            }
            if Instant::now() >= deadline {
                session.process.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}

pub(crate) fn pump() {}

fn read_helper_output(stream: TcpStream, generation: u64) {
    let reader = BufReader::new(stream);
    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<HelperMsg>(trimmed) else {
            continue;
        };
        let mut state = lock_state();
        let Some(session) = state.session.as_mut() else {
            return;
        };
        if session.generation != generation {
            return;
        }
        match message {
            HelperMsg::Reply {
                id,
                ok,
                error,
                probe,
            } => {
                if let Some(sender) = session.pending.remove(&id) {
                    let _ = sender.send(ReplyData { ok, error, probe });
                }
            }
            HelperMsg::State { view } => {
                state.view = view.into_view();
            }
        }
    }
    let mut state = lock_state();
    if state
        .session
        .as_ref()
        .is_some_and(|session| session.generation == generation)
    {
        let was_active = state.active;
        state.session = None;
        state.active = false;
        state.view = ConnectView::default();
        state.probe = None;
        if was_active && state.failure.is_none() {
            state.failure = Some("联机辅助进程已退出".to_owned());
        }
    }
}

fn handle_helper_cmd(
    line: &str,
    out: &mut dyn Write,
    started: &mut bool,
    exit: &mut bool,
    last_state: &mut String,
) {
    let Ok(command) = serde_json::from_str::<HelperCmd>(line) else {
        return;
    };
    let id = command.id();
    let result: Result<Option<ProxyProbe>, String> = match command {
        HelperCmd::Configure {
            enabled,
            mode,
            bind_port,
            local_port,
            room_name,
            publish,
            remote_port,
            ..
        } => {
            crate::connect::configure_connect(ConnectConfig {
                enabled,
                mode,
                bind_port,
                local_port,
                room_name,
                publish,
                remote_port,
            });
            Ok(None)
        }
        HelperCmd::Start { .. } => crate::connect::connect_start().map(|probe| {
            *started = true;
            last_state.clear();
            Some(ProxyProbe::from_probe(&probe))
        }),
        HelperCmd::CreateLobby { .. } => crate::connect::connect_create_lobby().map(|()| None),
        HelperCmd::RefreshLobbies { .. } => {
            crate::connect::connect_refresh_lobbies().map(|()| None)
        }
        HelperCmd::JoinLobby { lobby_id, .. } => {
            crate::connect::connect_join_lobby(lobby_id).map(|()| None)
        }
        HelperCmd::LeaveLobby { .. } => {
            crate::connect::connect_leave_lobby();
            Ok(None)
        }
        HelperCmd::SendChat { text, .. } => crate::connect::connect_send_chat(&text).map(|()| None),
        HelperCmd::Shutdown { .. } => {
            *exit = true;
            Ok(None)
        }
    };
    let message = match result {
        Ok(probe) => HelperMsg::Reply {
            id,
            ok: true,
            error: String::new(),
            probe,
        },
        Err(error) => HelperMsg::Reply {
            id,
            ok: false,
            error,
            probe: None,
        },
    };
    if let Ok(json) = serde_json::to_string(&message) {
        let _ = writeln!(out, "{json}");
        let _ = out.flush();
    }
}

type HelperChannel = (Box<dyn BufRead + Send>, Box<dyn Write + Send>);

fn connect_helper_channel(
    port: Option<u16>,
    token: Option<&str>,
) -> Result<Option<HelperChannel>, String> {
    let Some(port) = port else {
        return Ok(None);
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let stream = loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(stream) => break stream,
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => return Err(format!("连接宿主通道失败: {err}")),
        }
    };
    let mut writer = stream
        .try_clone()
        .map_err(|err| format!("复制宿主通道失败: {err}"))?;
    if let Some(token) = token {
        writeln!(writer, "{token}").map_err(|err| format!("发送握手失败: {err}"))?;
        writer
            .flush()
            .map_err(|err| format!("发送握手失败: {err}"))?;
    }
    Ok(Some((Box::new(BufReader::new(stream)), Box::new(writer))))
}

/// 辅助进程入口: 解析参数, 循环处理宿主命令并回传联机状态.
pub fn run_connect_helper() -> i32 {
    let mut dll: Option<PathBuf> = None;
    let mut wintun: Option<PathBuf> = None;
    let mut port: Option<u16> = None;
    let mut token: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dll" => dll = args.next().map(PathBuf::from),
            "--wintun" => wintun = args.next().map(PathBuf::from),
            "--port" => port = args.next().and_then(|value| value.parse().ok()),
            "--token" => token = args.next(),
            _ => {}
        }
    }
    if dll.is_none() || wintun.is_none() {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                if dll.is_none() {
                    let candidate = dir.join("steam_api64.dll");
                    if candidate.is_file() {
                        dll = Some(candidate);
                    }
                }
                if wintun.is_none() {
                    let candidate = dir.join("wintun.dll");
                    if candidate.is_file() {
                        wintun = Some(candidate);
                    }
                }
            }
        }
    }
    crate::connect::set_connect_library_path(dll);
    crate::connect::set_connect_tun_library_path(wintun);

    let (reader, mut writer): HelperChannel = match connect_helper_channel(port, token.as_deref()) {
        Ok(Some((reader, writer))) => (reader, writer),
        Ok(None) => (
            Box::new(BufReader::new(std::io::stdin())),
            Box::new(std::io::stdout()),
        ),
        Err(_) => return 1,
    };
    let (tx, rx) = mpsc::channel::<String>();
    let spawned = std::thread::Builder::new()
        .name("connect-helper-in".to_owned())
        .spawn(move || {
            for line in reader.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    if spawned.is_err() {
        return 1;
    }
    let mut started = false;
    let mut exit = false;
    let mut last_state = String::new();
    let mut last_emit = Instant::now()
        .checked_sub(STATE_INTERVAL)
        .unwrap_or_else(Instant::now);
    while !exit {
        loop {
            match rx.try_recv() {
                Ok(line) => handle_helper_cmd(
                    &line,
                    &mut *writer,
                    &mut started,
                    &mut exit,
                    &mut last_state,
                ),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    exit = true;
                    break;
                }
            }
        }
        if exit {
            break;
        }
        if started {
            crate::connect::connect_pump();
            if last_emit.elapsed() >= STATE_INTERVAL {
                last_emit = Instant::now();
                let message = HelperMsg::State {
                    view: ProxyView::from_view(&crate::connect::connect_view()),
                };
                if let Ok(json) = serde_json::to_string(&message) {
                    if json != last_state {
                        if writeln!(writer, "{json}")
                            .and_then(|_| writer.flush())
                            .is_err()
                        {
                            break;
                        }
                        last_state = json;
                    }
                }
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    if started {
        crate::connect::connect_shutdown();
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_view_roundtrips_through_json() {
        let view = ConnectView {
            active: true,
            mode: "tun".into(),
            phase: RoomPhase::Joined,
            steam_id: u64::MAX - 1,
            lobby_id: 42,
            is_host: true,
            host_id: 7,
            listening: true,
            bind_port: 8888,
            local_port: 25565,
            local_clients: 2,
            searching: false,
            lobby_matches: 3,
            tun_ip: "10.1.2.3".into(),
            tun_device: "SteamVPN".into(),
            routes: vec![ConnectTunRoute {
                ip: "10.1.2.4".into(),
                steam_id: 99,
                name: "friend".into(),
                is_local: false,
            }],
            members: vec![ConnectMemberInfo {
                steam_id: 7,
                name: "host".into(),
            }],
            lobbies: vec![ConnectLobbyInfo {
                id: 42,
                name: "room".into(),
                host_name: "host".into(),
                host_id: 7,
                mode: "tun".into(),
                members: 2,
            }],
            chat: vec![ConnectChatEntry {
                sender_id: 7,
                sender_name: "host".into(),
                text: "hi".into(),
            }],
            invite_lobby: 5,
            error: String::new(),
        };
        let json = serde_json::to_string(&ProxyView::from_view(&view)).expect("serialize");
        let wire: ProxyView = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(wire.into_view(), view);
    }

    #[test]
    fn phase_names_cover_all_variants() {
        for phase in [
            RoomPhase::Idle,
            RoomPhase::Reconnecting,
            RoomPhase::Creating,
            RoomPhase::Joining,
            RoomPhase::Joined,
            RoomPhase::Leaving,
            RoomPhase::Failed,
        ] {
            assert_eq!(phase_from_name(phase_name(phase)), phase);
        }
        assert_eq!(phase_from_name("unknown"), RoomPhase::Idle);
    }

    #[test]
    fn command_json_uses_snake_case_tags() {
        let line = serde_json::to_string(&HelperCmd::JoinLobby {
            id: 9,
            lobby_id: 12,
        })
        .expect("serialize");
        assert!(line.contains("\"cmd\":\"join_lobby\""));
        let parsed: HelperCmd = serde_json::from_str(&line).expect("parse");
        assert!(matches!(
            parsed,
            HelperCmd::JoinLobby {
                id: 9,
                lobby_id: 12
            }
        ));
    }
}
