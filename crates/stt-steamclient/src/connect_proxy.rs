//! 联机运行时子进程代理.
//!
//! Steam 客户端进程内无法创建 Steamworks IPC pipe, 所以把 Steam API 适配层放到
//! 独立联机辅助子进程; 本模块负责拉起子进程, 经 JSON 行转发命令与状态.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use stt_connect::{NodeId, RoomPhase, VPN_SALT};

use crate::connect::{
    connect_paths, refresh_local_view, ConnectConfig, ConnectProbe, ConnectStatus, ConnectView,
};

const STATE_INTERVAL: Duration = Duration::from_millis(25);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const ROOM_POLL_INTERVAL: Duration = Duration::from_millis(2);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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
        #[serde(flatten)]
        config: ConnectConfig,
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

#[derive(Debug, PartialEq, Serialize, Deserialize)]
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
        view: ConnectView,
    },
}

pub(crate) mod phase_wire {
    use serde::{Deserialize, Deserializer, Serializer};
    use stt_connect::RoomPhase;

    pub fn serialize<S: Serializer>(phase: &RoomPhase, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(phase.as_str())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<RoomPhase, D::Error> {
        Ok(match String::deserialize(de)?.as_str() {
            "reconnecting" => RoomPhase::Reconnecting,
            "creating" => RoomPhase::Creating,
            "joining" => RoomPhase::Joining,
            "joined" => RoomPhase::Joined,
            "leaving" => RoomPhase::Leaving,
            "failed" => RoomPhase::Failed,
            _ => RoomPhase::Idle,
        })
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
            NodeId::generate(self.steam_id, VPN_SALT)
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
    _components: Vec<File>,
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
    view: Arc<ConnectView>,
    active: bool,
    failure: Option<String>,
}

impl ProxyState {
    fn is_current(&self, generation: u64) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.generation == generation)
    }

    fn enabled_config(&self) -> Result<&ConnectConfig, String> {
        self.config
            .as_ref()
            .filter(|config| config.enabled)
            .ok_or_else(|| "工具未启用".to_owned())
    }

    fn mark_started(&mut self, steam_id: u64) -> Result<(), String> {
        let config = self.enabled_config()?;
        // 首次状态可能紧跟启动回执到达, 不要用空快照覆盖它.
        if !self.view.active {
            self.view = Arc::new(ConnectView {
                active: true,
                mode: config.mode.clone(),
                steam_id,
                bind_port: config.bind_port,
                local_port: config.local_port,
                ..ConnectView::default()
            });
        }
        self.active = true;
        self.failure = None;
        Ok(())
    }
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

struct PendingReply {
    generation: u64,
    id: u64,
    receiver: Receiver<ReplyData>,
}

fn request<F>(state: &mut ProxyState, build: F) -> Result<PendingReply, String>
where
    F: FnOnce(u64) -> HelperCmd,
{
    let Some(session) = state.session.as_mut() else {
        let message = state
            .failure
            .clone()
            .unwrap_or_else(|| "联机服务正在启动, 请稍候再试".to_owned());
        return Err(message);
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
    Ok(PendingReply {
        generation: session.generation,
        id,
        receiver: rx,
    })
}

fn expect_reply(rx: PendingReply, timeout: Duration) -> Result<ReplyData, String> {
    match rx.receiver.recv_timeout(timeout) {
        Ok(reply) if reply.ok => Ok(reply),
        Ok(reply) => Err(if reply.error.is_empty() {
            "联机辅助进程未返回原因".to_owned()
        } else {
            reply.error
        }),
        Err(RecvTimeoutError::Timeout) => {
            // 每个辅助进程都从 1 开始编号, 不能删掉新进程的同号请求.
            if let Some(session) = lock_state()
                .session
                .as_mut()
                .filter(|session| session.generation == rx.generation)
            {
                session.pending.remove(&rx.id);
            }
            Err("联机辅助进程响应超时".to_owned())
        }
        Err(RecvTimeoutError::Disconnected) => Err("联机辅助进程已退出".to_owned()),
    }
}

fn abort_session(state: &mut ProxyState) {
    if let Some(mut session) = state.session.take() {
        session.process.kill();
    }
    state.active = false;
    state.view = Arc::default();
}

/// 清掉启动失败原因, 让界面回到"连接中"状态 (等待 Steam 就绪时用).
pub(crate) fn clear_failure() {
    lock_state().failure = None;
}

/// 配置变化同步到子进程 (无子进程时只记住配置, 启动时再发).
pub(crate) fn configure(config: &ConnectConfig) {
    if !config.enabled {
        {
            let mut state = lock_state();
            state.config = Some(config.clone());
            state.failure = None;
        }
        shutdown();
        return;
    }
    let restart = {
        let mut state = lock_state();
        state.config = Some(config.clone());
        state.failure = None;
        match state.session.as_ref() {
            // 提权进程同时具备 TCP 和 TUN 能力, 切回 TCP 时不要销毁它.
            Some(session) => !session_can_run(session.elevated, config),
            None => return,
        }
    };
    if restart {
        // 旧辅助进程能力不足时, 关掉它让后台线程按新配置重启.
        shutdown();
        return;
    }
    let receiver = {
        let mut state = lock_state();
        request(&mut state, |id| HelperCmd::Configure {
            id,
            config: config.clone(),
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

fn session_can_run(elevated: bool, config: &ConnectConfig) -> bool {
    elevated || !needs_elevation(config)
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

fn spawn_helper(
    helper: &Path,
    config: &ConnectConfig,
    components: Vec<File>,
) -> Result<Session, String> {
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
    let mut session = Session {
        generation,
        _components: components,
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
        session.process.kill();
        return Err("无法启动联机辅助读取线程".to_owned());
    }
    Ok(session)
}

fn prepare_session(
    prepare: impl Fn(&Path) -> Result<Vec<File>, String>,
) -> Result<PendingReply, String> {
    let mut state = lock_state();
    if state.active {
        return Err("已启动".to_owned());
    }
    state.failure = None;
    state.view = Arc::default();
    loop {
        // 等待系统授权时用户可能改了端口、模式或关闭工具. 发配置前在同一把锁下复核.
        let config = match state.enabled_config() {
            Ok(config) => config.clone(),
            Err(error) => {
                abort_session(&mut state);
                return Err(error);
            }
        };
        let need = needs_elevation(&config);
        if state
            .session
            .as_ref()
            .is_some_and(|session| session_can_run(session.elevated, &config))
        {
            return start_request(&mut state, |id| HelperCmd::Configure { id, config });
        }
        abort_session(&mut state);
        let helper = state
            .helper
            .clone()
            .ok_or_else(|| "未配置联机辅助程序".to_owned())?;
        drop(state);
        let components = prepare(&helper)?;
        if !helper.is_file() {
            return Err(format!("缺少联机辅助程序 {}", helper.display()));
        }
        // 解压期间可能已关闭工具或切换模式, 不要再弹过期的授权框.
        state = lock_state();
        if needs_elevation(state.enabled_config()?) != need {
            continue;
        }
        drop(state);
        let mut session = spawn_helper(&helper, &config, components)?;
        state = lock_state();
        if state.session.is_some() || state.active {
            session.process.kill();
            return Err("已启动".to_owned());
        }
        state.session = Some(session);
    }
}

/// 仅在需要创建子进程时准备文件, 复用会话时跳过磁盘操作.
pub fn connect_start_with_helper(
    prepare: impl Fn(&Path) -> Result<Vec<File>, String>,
) -> Result<ConnectProbe, String> {
    let configure_rx = prepare_session(prepare).inspect_err(|err| {
        let mut state = lock_state();
        if !state.active && state.enabled_config().is_ok() {
            state.failure = Some(err.clone());
        }
    })?;
    let generation = configure_rx.generation;
    if let Err(message) = expect_reply(configure_rx, Duration::from_secs(3)) {
        let mut state = lock_state();
        if state.generation == generation {
            abort_session(&mut state);
            state.failure = Some(message.clone());
        }
        return Err(message);
    }

    let start_rx = {
        let mut state = lock_state();
        if !state.is_current(generation) {
            return Err("联机辅助进程已退出".to_owned());
        }
        state.enabled_config()?;
        start_request(&mut state, |id| HelperCmd::Start { id })?
    };
    let reply = expect_reply(start_rx, Duration::from_secs(20));
    let mut state = lock_state();
    if !state.is_current(generation) {
        return Err("联机辅助进程已退出".to_owned());
    }
    // 启动失败时保留辅助进程, 等待 Steam 就绪后重试可避免重复弹 UAC.
    let probe = reply
        .and_then(|reply| {
            reply
                .probe
                .ok_or_else(|| "联机辅助进程未返回探测信息".to_owned())
        })
        .inspect_err(|err| state.failure = Some(err.clone()))?
        .into_probe();
    state.mark_started(probe.steam_id)?;
    Ok(probe)
}

fn start_request(
    state: &mut ProxyState,
    build: impl FnOnce(u64) -> HelperCmd,
) -> Result<PendingReply, String> {
    request(state, build).inspect_err(|message| {
        abort_session(state);
        state.failure = Some(message.clone());
    })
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

pub(crate) fn view() -> Arc<ConnectView> {
    Arc::clone(&lock_state().view)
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

fn send_command(timeout: Duration, build: impl FnOnce(u64) -> HelperCmd) -> Result<(), String> {
    // 先释放代理锁, 读取线程才能投递回执.
    let rx = request(&mut lock_state(), build)?;
    expect_reply(rx, timeout).map(|_| ())
}

pub(crate) fn create_lobby() -> Result<(), String> {
    send_command(Duration::from_secs(5), |id| HelperCmd::CreateLobby { id })
}

pub(crate) fn refresh_lobbies() -> Result<(), String> {
    send_command(Duration::from_secs(3), |id| HelperCmd::RefreshLobbies {
        id,
    })
}

pub(crate) fn join_lobby(lobby_id: u64) -> Result<(), String> {
    if lobby_id == 0 {
        return Err("大厅 ID 为空".to_owned());
    }
    send_command(Duration::from_secs(3), |id| HelperCmd::JoinLobby {
        id,
        lobby_id,
    })
}

pub(crate) fn leave_lobby() -> Result<(), String> {
    send_command(Duration::from_secs(2), |id| HelperCmd::LeaveLobby { id })
}

pub(crate) fn send_chat(text: &str) -> Result<(), String> {
    send_command(Duration::from_secs(3), |id| HelperCmd::SendChat {
        id,
        text: text.to_owned(),
    })
}

pub(crate) fn shutdown() {
    let (generation, receiver) = {
        let mut state = lock_state();
        state.active = false;
        state.failure = None;
        let Some(generation) = state.session.as_ref().map(|s| s.generation) else {
            return;
        };
        let reply = request(&mut state, |id| HelperCmd::Shutdown { id }).ok();
        (generation, reply)
    };
    if let Some(rx) = receiver {
        let _ = expect_reply(rx, Duration::from_secs(3));
    }
    let session = {
        let mut state = lock_state();
        if state.generation != generation {
            return;
        }
        state.view = Arc::default();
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
                state.view = Arc::new(view);
            }
        }
    }
    let mut state = lock_state();
    if state.is_current(generation) {
        let was_active = state.active;
        state.session = None;
        state.active = false;
        state.view = Arc::default();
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
    last_state: &mut Option<HelperMsg>,
) {
    let Ok(command) = serde_json::from_str::<HelperCmd>(line) else {
        return;
    };
    let id = command.id();
    let result: Result<Option<ProxyProbe>, String> = match command {
        HelperCmd::Configure { config, .. } => {
            crate::connect::configure_connect(config);
            Ok(None)
        }
        HelperCmd::Start { .. } => crate::connect::connect_start().map(|probe| {
            crate::connect::tune_helper_network();
            *started = true;
            *last_state = None;
            Some(ProxyProbe::from_probe(&probe))
        }),
        HelperCmd::CreateLobby { .. } => crate::connect::connect_create_lobby().map(|()| None),
        HelperCmd::RefreshLobbies { .. } => {
            crate::connect::connect_refresh_lobbies().map(|()| None)
        }
        HelperCmd::JoinLobby { lobby_id, .. } => {
            crate::connect::connect_join_lobby(lobby_id).map(|()| None)
        }
        HelperCmd::LeaveLobby { .. } => crate::connect::connect_try_leave_lobby().map(|()| None),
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

fn emit_state(
    writer: &mut dyn Write,
    last: &mut Option<HelperMsg>,
    refresh: impl FnOnce(&mut ConnectView) -> bool,
) -> std::io::Result<()> {
    if let Some(HelperMsg::State { view }) = last {
        if !refresh(view) {
            return Ok(());
        }
    } else {
        let mut view = ConnectView::default();
        refresh(&mut view);
        *last = Some(HelperMsg::State { view });
    }
    let mut line = serde_json::to_vec(last)?;
    line.push(b'\n');
    writer.write_all(&line)?;
    writer.flush()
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
    let mut last_state = None;
    let mut last_emit = Instant::now()
        .checked_sub(STATE_INTERVAL)
        .unwrap_or_else(Instant::now);
    while !exit {
        while !exit {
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
                if emit_state(&mut writer, &mut last_state, refresh_local_view).is_err() {
                    break;
                }
            }
        }
        let interval = if started && crate::connect::connect_lobby_id() != 0 {
            ROOM_POLL_INTERVAL
        } else {
            POLL_INTERVAL
        };
        std::thread::sleep(interval);
    }
    if started {
        crate::connect::connect_shutdown();
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::{ConnectChatEntry, ConnectLobbyInfo, ConnectMemberInfo, ConnectTunRoute};

    #[test]
    fn startup_uses_latest_config_and_preserves_the_first_pushed_view() {
        let mut state = ProxyState {
            config: Some(ConnectConfig {
                enabled: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        state.config.as_mut().unwrap().bind_port = 9001;
        state.mark_started(7).unwrap();
        assert_eq!(state.view.bind_port, 9001);
        let pushed = Arc::new(ConnectView {
            active: true,
            lobby_id: 42,
            ..Default::default()
        });
        state.active = false;
        state.view = Arc::clone(&pushed);
        state.mark_started(7).unwrap();
        assert!(Arc::ptr_eq(&state.view, &pushed));
    }

    #[test]
    fn elevated_helper_can_be_reused_for_tcp_and_tun() {
        let tcp = ConnectConfig {
            enabled: true,
            mode: "tcp".into(),
            ..Default::default()
        };
        let tun = ConnectConfig {
            enabled: true,
            mode: "tun".into(),
            ..Default::default()
        };
        assert!(session_can_run(true, &tcp));
        assert!(session_can_run(true, &tun));
        assert!(session_can_run(false, &tcp));
        assert_eq!(session_can_run(false, &tun), !needs_elevation(&tun));
    }

    #[test]
    fn late_start_reply_cannot_reenable_disabled_tool() {
        let mut state = ProxyState {
            config: Some(ConnectConfig::default()),
            ..Default::default()
        };
        assert!(state.mark_started(7).is_err());
        assert!(!state.active && !state.view.active);
    }

    #[test]
    fn leave_without_running_helper_reports_failure() {
        assert!(leave_lobby().is_err());
    }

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
                link: Some(stt_config::ConnectLinkView {
                    relayed: Some(true),
                    ping_ms: Some(23),
                    queue_ms: Some(1300),
                    quality_local: Some(998),
                    quality_remote: None,
                    limit_exceeded: 169,
                }),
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
        let mut out = Vec::new();
        let mut last = None;
        emit_state(&mut out, &mut last, |cached| {
            *cached = view.clone();
            true
        })
        .unwrap();
        emit_state(&mut out, &mut last, |cached| {
            assert_eq!(*cached, view);
            false
        })
        .unwrap();
        assert_eq!(out.iter().filter(|b| **b == b'\n').count(), 1);
        let wire: HelperMsg = serde_json::from_slice(&out).unwrap();
        assert_eq!(wire, HelperMsg::State { view });
        out.clear();
        emit_state(&mut out, &mut last, |cached| {
            *cached = ConnectView::default();
            true
        })
        .unwrap();
        let wire: HelperMsg = serde_json::from_slice(&out).unwrap();
        assert!(matches!(wire, HelperMsg::State { view } if view.members.is_empty()));
    }

    #[test]
    fn legacy_members_have_no_link_sample() {
        let view: ConnectView =
            serde_json::from_str(r#"{"members":[{"steam_id":7,"name":"host"}]}"#).unwrap();
        assert_eq!(view.members[0].link, None);
    }

    #[test]
    fn configure_uses_flat_fields_for_existing_helpers() {
        let cmd = HelperCmd::Configure {
            id: 1,
            config: ConnectConfig::default(),
        };
        let json = serde_json::to_value(cmd).unwrap();
        assert_eq!(json["cmd"], "configure");
        assert_eq!(json["bind_port"], 8888);
        assert!(json.get("config").is_none());
        let HelperCmd::Configure { config, .. } = serde_json::from_value(json).unwrap() else {
            panic!("expected configure");
        };
        assert_eq!(config, ConnectConfig::default());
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
            let wire = serde_json::to_value(ConnectView {
                phase,
                ..ConnectView::default()
            })
            .unwrap();
            assert_eq!(wire["phase"], phase.as_str());
            assert_eq!(
                serde_json::from_value::<ConnectView>(wire).unwrap().phase,
                phase
            );
        }
        let legacy: ConnectView = serde_json::from_str(r#"{"phase":"unknown"}"#).unwrap();
        assert_eq!(legacy.phase, RoomPhase::Idle);
        assert!(legacy.chat.is_empty());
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
