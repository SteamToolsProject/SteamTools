//! 联机组网的 Steamworks 适配层 (FFI / unsafe 集中在本模块).

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{c_char, c_void, CStr, CString};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use stt_connect::{
    decode_frame, encode_envelope, u32_to_ipv4, ConnectionId, NodeId, RoomPhase, TunnelAction,
    TunnelCore, TunnelRole, VpnAction, VpnCore, VpnMessageType, VPN_MTU, VPN_SALT, VPN_SUBNET_MASK,
};
use stt_platform::{DynamicLibrary, TunDevice, TunError};

use crate::connect_proxy as proxy;

pub(crate) mod achievements;
mod link;
mod requests;
use requests::{LobbyRequests, PendingCreate, PendingRoom, ReplyKind, TimedCall};

const STEAM_APP_ID: u32 = 480;
const STEAM_APP_ID_ENV: &str = "SteamAppId";
const STEAM_GAME_ID_ENV: &str = "SteamGameId";
/// 上游 `SteamAPI_Init()` 内联包装传给内部初始化的接口版本串.
const STEAM_UTILS_VERSION: &CStr = c"SteamUtils010";
/// 公开大厅, 与上游一致.
const LOBBY_TYPE_PUBLIC: i32 = 2;
const LOBBY_MAX_MEMBERS: i32 = 250;
const LOBBY_LIST_MAX: i32 = 100;
const LOBBY_COMPARISON_EQUAL: i32 = 0;
const LOBBY_KEY_TAG: &str = "ct_tag";
const LOBBY_KEY_NAME: &str = "ct_name";
const LOBBY_KEY_HOST_NAME: &str = "ct_host_name";
const LOBBY_KEY_HOST_ID: &str = "ct_host_id";
const LOBBY_KEY_MODE: &str = "ct_mode";
const LOBBY_TAG_VALUE: &str = "1";
const CHAT_ENTRY_TYPE_CHAT: i32 = 1;
const CHAT_MAX_ENTRIES: usize = 60;
const CHAT_MAX_BYTES: usize = 512;
const MAX_MEMBERS: i32 = 256;
const CALLBACK_GAME_LOBBY_JOIN_REQUESTED: i32 = 333;
const CALLBACK_LOBBY_ENTER: i32 = 504;
const CALLBACK_LOBBY_DATA_UPDATE: i32 = 505;
const CALLBACK_LOBBY_CHAT_UPDATE: i32 = 506;
const CALLBACK_LOBBY_CHAT_MSG: i32 = 507;
const CALLBACK_LOBBY_MATCH_LIST: i32 = 510;
const CALLBACK_LOBBY_CREATED: i32 = 513;
const CALLBACK_API_CALL_COMPLETED: i32 = 703;
const CALLBACK_SESSION_REQUEST: i32 = 1251;
const LOBBY_CREATED_SIZE: usize = 16;
const LOBBY_ENTER_SIZE: usize = 24;
const LOBBY_DATA_UPDATE_SIZE: usize = 24;
const LOBBY_CHAT_UPDATE_SIZE: usize = 32;
const LOBBY_CHAT_MSG_SIZE: usize = 24;
const LOBBY_MATCH_LIST_SIZE: usize = 4;
const JOIN_REQUESTED_SIZE: usize = 16;
const IDENTITY_SIZE: usize = 136;
/// Reliable | AutoRestartBrokenSession.
const SEND_FLAGS: i32 = 0x8 | 0x20;
/// UnreliableNoNagle | NoDelay.
const SEND_UNRELIABLE_FLAGS: i32 = 1 | 4;
const NETWORKING_CHANNEL: i32 = 0;
const RECV_BATCH: usize = 64;
const MAX_RECV_PER_PUMP: usize = 256;
const TUN_READ_BUDGET: usize = 64;
const TUN_ADAPTER_NAME: &str = "SteamVPN";
const LOCAL_READ_BYTES: usize = 8192;
const MAX_STREAM_OUT: usize = 512 * 1024;
const MAX_ACCEPT_PER_PUMP: usize = 16;
const TARGET_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);
const ROOM_CHECK_INTERVAL: Duration = Duration::from_millis(1000);
const NO_CONNECTION: i32 = 3;
const LOOPBACK: [u8; 4] = [127, 0, 0, 1];

type SteamApiInitSafe = unsafe extern "C" fn() -> u8;
type SteamInternalInit = unsafe extern "C" fn(*const c_char, *mut c_void) -> u8;
type SteamApiShutdown = unsafe extern "C" fn();
type SteamApiIsSteamRunning = unsafe extern "C" fn() -> u8;
type SteamUserAccessor = unsafe extern "C" fn() -> *mut c_void;
type SteamUserLoggedOn = unsafe extern "C" fn(*mut c_void) -> u8;
type SteamUserGetSteamId = unsafe extern "C" fn(*mut c_void) -> u64;
type SteamFriendsAccessor = unsafe extern "C" fn() -> *mut c_void;
type SteamFriendsGetPersonaName = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type SteamNetworkingSocketsFn = unsafe extern "C" fn() -> *mut c_void;
type SteamNetworkingMessagesFn = unsafe extern "C" fn() -> *mut c_void;
type SteamNetworkingUtilsFn = unsafe extern "C" fn() -> *mut c_void;
type SetGlobalConfigInt32 = unsafe extern "C" fn(*mut c_void, i32, i32) -> bool;
type SteamMatchmakingFn = unsafe extern "C" fn() -> *mut c_void;
type SteamGetHSteamPipe = unsafe extern "C" fn() -> i32;
type ManualDispatchInit = unsafe extern "C" fn();
type ManualDispatchRunFrame = unsafe extern "C" fn(i32);
type ManualDispatchGetNextCallback = unsafe extern "C" fn(i32, *mut CallbackMsg) -> u8;
type ManualDispatchFreeLastCallback = unsafe extern "C" fn(i32);
type ManualDispatchGetApiCallResult =
    unsafe extern "C" fn(i32, u64, *mut c_void, i32, i32, *mut u8) -> u8;
type MatchmakingCreateLobby = unsafe extern "C" fn(*mut c_void, i32, i32) -> u64;
type MatchmakingJoinLobby = unsafe extern "C" fn(*mut c_void, u64) -> u64;
type MatchmakingLeaveLobby = unsafe extern "C" fn(*mut c_void, u64);
type MatchmakingSetLobbyData =
    unsafe extern "C" fn(*mut c_void, u64, *const c_char, *const c_char) -> u8;
type MatchmakingGetLobbyData =
    unsafe extern "C" fn(*mut c_void, u64, *const c_char) -> *const c_char;
type MatchmakingSetLobbyJoinable = unsafe extern "C" fn(*mut c_void, u64, u8) -> u8;
type MatchmakingGetNumLobbyMembers = unsafe extern "C" fn(*mut c_void, u64) -> i32;
type MatchmakingGetLobbyOwner = unsafe extern "C" fn(*mut c_void, u64) -> u64;
type MatchmakingRequestLobbyList = unsafe extern "C" fn(*mut c_void) -> u64;
type MatchmakingAddStringFilter =
    unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, i32);
type MatchmakingAddCountFilter = unsafe extern "C" fn(*mut c_void, i32);
type MatchmakingAddDistanceFilter = unsafe extern "C" fn(*mut c_void, i32);
type MatchmakingGetLobbyByIndex = unsafe extern "C" fn(*mut c_void, i32) -> u64;
type MatchmakingRequestLobbyData = unsafe extern "C" fn(*mut c_void, u64) -> u8;
type MatchmakingSendLobbyChatMsg = unsafe extern "C" fn(*mut c_void, u64, *const c_void, i32) -> u8;
type MatchmakingGetLobbyChatEntry =
    unsafe extern "C" fn(*mut c_void, u64, i32, *mut u64, *mut c_void, i32, *mut i32) -> i32;
type MatchmakingGetLobbyMemberByIndex = unsafe extern "C" fn(*mut c_void, u64, i32) -> u64;
type FriendsGetFriendPersonaName = unsafe extern "C" fn(*mut c_void, u64) -> *const c_char;
type IdentitySetSteamId64 = unsafe extern "C" fn(*mut NetIdentity, u64);
type IdentityGetSteamId64 = unsafe extern "C" fn(*const NetIdentity) -> u64;
type MessagesSendToUser =
    unsafe extern "C" fn(*mut c_void, *const NetIdentity, *const c_void, u32, i32, i32) -> i32;
type MessagesReceiveOnChannel =
    unsafe extern "C" fn(*mut c_void, i32, *mut *mut NetMessageHead, i32) -> i32;
type MessagesAcceptSession = unsafe extern "C" fn(*mut c_void, *const NetIdentity) -> u8;
type MessagesCloseSession = unsafe extern "C" fn(*mut c_void, *const NetIdentity) -> u8;
type MessageRelease = unsafe extern "C" fn(*mut NetMessageHead);

/// SteamNetworkingIdentity 的不透明存储, 只经 SDK 导出函数读写.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct NetIdentity([u8; IDENTITY_SIZE]);

impl NetIdentity {
    fn zeroed() -> Self {
        Self([0u8; IDENTITY_SIZE])
    }
}

/// SteamNetworkingMessage_t 的前缀; 只读这几个字段, 其余交给 SDK.
#[repr(C)]
struct NetMessageHead {
    data: *const c_void,
    size: i32,
    conn: u32,
    identity: NetIdentity,
}

#[repr(C)]
struct CallbackMsg {
    steam_user: i32,
    callback_id: i32,
    param: *mut u8,
    param_size: i32,
}

#[repr(C)]
#[derive(Default)]
struct SteamApiCallCompleted {
    async_call: u64,
    callback_id: i32,
    param_size: u32,
}

#[repr(C)]
#[derive(Default)]
struct LobbyCreated {
    result: i32,
    lobby_id: u64,
}

#[repr(C)]
#[derive(Default)]
struct LobbyEnter {
    lobby_id: u64,
    chat_permissions: u32,
    locked: u8,
    chat_room_enter_response: u32,
}

#[repr(C)]
#[derive(Default)]
struct LobbyDataUpdate {
    lobby_id: u64,
    member_id: u64,
    success: u8,
}

#[repr(C)]
#[derive(Default)]
struct LobbyChatUpdate {
    lobby_id: u64,
    user_changed: u64,
    making_change: u64,
    state_change: u32,
}

#[repr(C)]
#[derive(Default)]
struct LobbyChatMsg {
    lobby_id: u64,
    user: u64,
    entry_type: u8,
    chat_id: u32,
}

#[repr(C)]
#[derive(Default)]
struct LobbyMatchList {
    lobbies_matching: u32,
}

#[repr(C)]
#[derive(Default)]
struct GameLobbyJoinRequested {
    lobby_id: u64,
    friend_id: u64,
}

/// 房间成员.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectMemberInfo {
    pub steam_id: u64,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<stt_config::ConnectLinkView>,
}

/// 大厅列表里的一个房间.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectLobbyInfo {
    pub id: u64,
    pub name: String,
    pub host_name: String,
    pub host_id: u64,
    pub mode: String,
    pub members: i32,
}

/// 房间聊天的一条消息.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectChatEntry {
    pub sender_id: u64,
    pub sender_name: String,
    pub text: String,
}

/// TUN 模式的路由项 (展示用).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectTunRoute {
    pub ip: String,
    pub steam_id: u64,
    pub name: String,
    pub is_local: bool,
}

/// 线程安全快照, 供宿主映射到 UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectView {
    pub active: bool,
    pub mode: String,
    #[serde(with = "proxy::phase_wire")]
    pub phase: RoomPhase,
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
    pub routes: Vec<ConnectTunRoute>,
    pub members: Vec<ConnectMemberInfo>,
    pub lobbies: Vec<ConnectLobbyInfo>,
    pub chat: Vec<ConnectChatEntry>,
    pub invite_lobby: u64,
    pub error: String,
}

impl Default for ConnectView {
    fn default() -> Self {
        Self {
            active: false,
            mode: "tcp".into(),
            phase: RoomPhase::Idle,
            steam_id: 0,
            lobby_id: 0,
            is_host: false,
            host_id: 0,
            listening: false,
            bind_port: 0,
            local_port: 0,
            local_clients: 0,
            searching: false,
            lobby_matches: 0,
            tun_ip: String::new(),
            tun_device: String::new(),
            routes: Vec::new(),
            members: Vec::new(),
            lobbies: Vec::new(),
            chat: Vec::new(),
            invite_lobby: 0,
            error: String::new(),
        }
    }
}

/// 联机工具配置.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectConfig {
    pub enabled: bool,
    pub mode: String,
    pub bind_port: u16,
    pub local_port: u16,
    pub room_name: String,
    pub publish: bool,
    pub remote_port: u16,
}

impl Default for ConnectConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: "tcp".into(),
            bind_port: 8888,
            local_port: 25565,
            room_name: "ConnectTool 房间".into(),
            publish: true,
            remote_port: 25565,
        }
    }
}

/// 探测结果, 供计划与真机验证日志打印.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectProbe {
    pub steam_running: bool,
    pub init_ok: bool,
    pub networking_sockets: bool,
    pub networking_messages: bool,
    pub matchmaking: bool,
    pub steam_id: u64,
    pub node_id: NodeId,
}

impl ConnectProbe {
    fn unavailable(steam_running: bool) -> Self {
        Self {
            steam_running,
            init_ok: false,
            networking_sockets: false,
            networking_messages: false,
            matchmaking: false,
            steam_id: 0,
            node_id: NodeId::from_bytes([0u8; 32]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectStatus {
    Disabled,
    NotSteam,
    LibraryMissing,
    Failed(String),
    Active,
}

/// 与辅助程序版本资源中的 OriginalFilename 保持一致.
pub const CONNECT_HELPER_FILE_NAME: &str = env!("STT_CONNECT_HELPER_FILE_NAME");

static CONNECT_CONFIG: Mutex<Option<ConnectConfig>> = Mutex::new(None);
static CONNECT_DLL_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static CONNECT_TUN_DLL_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static CONNECT_ACTIVE: AtomicBool = AtomicBool::new(false);
static CONNECT_STEAM_ID: AtomicU64 = AtomicU64::new(0);
static CONNECT_LOBBY_ID: AtomicU64 = AtomicU64::new(0);
static CONNECT_START_FAILURE: Mutex<Option<String>> = Mutex::new(None);
static CONNECT_RUNTIME: Mutex<Option<ConnectRuntime>> = Mutex::new(None);

struct SteamApi {
    _lib: DynamicLibrary,
    init_safe: Option<SteamApiInitSafe>,
    init_internal: Option<SteamInternalInit>,
    shutdown: SteamApiShutdown,
    is_steam_running: SteamApiIsSteamRunning,
    steam_user: SteamUserAccessor,
    logged_on: SteamUserLoggedOn,
    get_steam_id: SteamUserGetSteamId,
    steam_friends: SteamFriendsAccessor,
    get_persona_name: SteamFriendsGetPersonaName,
    networking_sockets: SteamNetworkingSocketsFn,
    networking_messages: SteamNetworkingMessagesFn,
    matchmaking: SteamMatchmakingFn,
    get_hsteam_pipe: SteamGetHSteamPipe,
    manual_dispatch_init: ManualDispatchInit,
    manual_dispatch_run_frame: ManualDispatchRunFrame,
    manual_dispatch_get_next: ManualDispatchGetNextCallback,
    manual_dispatch_free_last: ManualDispatchFreeLastCallback,
    manual_dispatch_get_result: ManualDispatchGetApiCallResult,
    create_lobby: MatchmakingCreateLobby,
    join_lobby: MatchmakingJoinLobby,
    leave_lobby: MatchmakingLeaveLobby,
    set_lobby_data: MatchmakingSetLobbyData,
    get_lobby_data: MatchmakingGetLobbyData,
    set_lobby_joinable: MatchmakingSetLobbyJoinable,
    get_num_lobby_members: MatchmakingGetNumLobbyMembers,
    get_lobby_owner: MatchmakingGetLobbyOwner,
    request_lobby_list: MatchmakingRequestLobbyList,
    add_string_filter: MatchmakingAddStringFilter,
    add_count_filter: MatchmakingAddCountFilter,
    add_distance_filter: MatchmakingAddDistanceFilter,
    get_lobby_by_index: MatchmakingGetLobbyByIndex,
    request_lobby_data: MatchmakingRequestLobbyData,
    send_lobby_chat: MatchmakingSendLobbyChatMsg,
    get_lobby_chat_entry: MatchmakingGetLobbyChatEntry,
    get_lobby_member_by_index: MatchmakingGetLobbyMemberByIndex,
    get_friend_persona_name: FriendsGetFriendPersonaName,
    identity_set_steam_id: IdentitySetSteamId64,
    identity_get_steam_id: IdentityGetSteamId64,
    send_message: MessagesSendToUser,
    session_info: Option<link::SessionInfoFn>,
    receive_messages: MessagesReceiveOnChannel,
    accept_session: MessagesAcceptSession,
    close_session: MessagesCloseSession,
    release_message: MessageRelease,
}

enum ReadState {
    Data(usize),
    Empty,
    Closed,
}

/// 非阻塞 socket 槽, 带待写缓冲.
struct StreamSlot {
    stream: TcpStream,
    out: Vec<u8>,
    out_pos: usize,
}

impl StreamSlot {
    fn new(stream: TcpStream) -> Self {
        let _ = stream.set_nodelay(true);
        let _ = stream.set_nonblocking(true);
        Self {
            stream,
            out: Vec::new(),
            out_pos: 0,
        }
    }

    fn pending_out(&self) -> usize {
        self.out.len() - self.out_pos
    }

    fn enqueue(&mut self, data: &[u8]) -> bool {
        if data.is_empty() {
            return true;
        }
        if self.pending_out() + data.len() > MAX_STREAM_OUT {
            return false;
        }
        self.out.extend_from_slice(data);
        true
    }

    fn flush(&mut self) -> bool {
        while self.out_pos < self.out.len() {
            match self.stream.write(&self.out[self.out_pos..]) {
                Ok(0) => return false,
                Ok(n) => self.out_pos += n,
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return false,
            }
        }
        if self.out_pos == self.out.len() {
            self.out.clear();
            self.out_pos = 0;
        } else if self.out_pos >= LOCAL_READ_BYTES * 4 {
            self.out.drain(..self.out_pos);
            self.out_pos = 0;
        }
        true
    }

    fn read(&mut self, buf: &mut [u8]) -> ReadState {
        match self.stream.read(buf) {
            Ok(0) => ReadState::Closed,
            Ok(n) => ReadState::Data(n),
            Err(err) if err.kind() == ErrorKind::WouldBlock => ReadState::Empty,
            Err(err) if err.kind() == ErrorKind::Interrupted => ReadState::Empty,
            Err(_) => ReadState::Closed,
        }
    }
}

/// 房主本机直连: 本地游戏连接 <-> 本机目标服务连接.
struct LocalPipe {
    local: StreamSlot,
    target: StreamSlot,
}

struct ConnectRuntime {
    api: SteamApi,
    pipe: i32,
    matchmaking: usize,
    messages: usize,
    steam_id: u64,
    persona: String,
    config: ConnectConfig,
    phase: RoomPhase,
    lobby_id: u64,
    is_host: bool,
    host_steam_id: u64,
    requests: LobbyRequests,
    lobbies: Vec<ConnectLobbyInfo>,
    last_lobby_matches: u32,
    members: Vec<ConnectMemberInfo>,
    links: link::RoomLinks,
    chat: Vec<ConnectChatEntry>,
    invite_lobby: u64,
    last_error: String,
    listener: Option<TcpListener>,
    tunnel: TunnelCore,
    local_streams: HashMap<ConnectionId, StreamSlot>,
    target_streams: HashMap<ConnectionId, StreamSlot>,
    peer_of: HashMap<ConnectionId, u64>,
    pipes: HashMap<u64, LocalPipe>,
    next_pipe_id: u64,
    id_counter: u64,
    last_room_check: Instant,
    effective_mode: String,
    vpn: VpnCore,
    tun: Option<TunDevice>,
    tun_ip: u32,
}

impl ConnectRuntime {
    fn matchmaking_ptr(&self) -> *mut c_void {
        self.matchmaking as *mut c_void
    }

    fn messages_ptr(&self) -> *mut c_void {
        self.messages as *mut c_void
    }
}

fn load_steam_library() -> Result<DynamicLibrary, &'static str> {
    if let Ok(guard) = CONNECT_DLL_PATH.lock() {
        if let Some(path) = guard.as_ref() {
            if path.is_file() {
                if let Ok(lib) = DynamicLibrary::load(path) {
                    return Ok(lib);
                }
            }
        }
    }
    DynamicLibrary::load(Path::new("steam_api64.dll")).map_err(|_| "library")
}

impl SteamApi {
    fn load() -> Result<Self, &'static str> {
        Self::from_library(load_steam_library()?)
    }

    fn from_library(lib: DynamicLibrary) -> Result<Self, &'static str> {
        // # Safety
        // 符号名与签名由 Steamworks SDK 固定, 调用约定与 SDK 一致.
        unsafe {
            macro_rules! sym {
                ($name:literal, $ty:ty) => {
                    lib.symbol($name)
                        .map(|p| std::mem::transmute::<*const c_void, $ty>(p))
                        .ok_or($name)?
                };
            }
            let init_safe = lib
                .symbol("SteamAPI_InitSafe")
                .map(|p| std::mem::transmute::<*const c_void, SteamApiInitSafe>(p));
            let init_internal = lib
                .symbol("SteamInternal_SteamAPI_Init")
                .map(|p| std::mem::transmute::<*const c_void, SteamInternalInit>(p));
            if init_safe.is_none() && init_internal.is_none() {
                return Err("SteamAPI_InitSafe");
            }
            Ok(Self {
                init_safe,
                init_internal,
                shutdown: sym!("SteamAPI_Shutdown", SteamApiShutdown),
                is_steam_running: sym!("SteamAPI_IsSteamRunning", SteamApiIsSteamRunning),
                steam_user: sym!("SteamAPI_SteamUser_v023", SteamUserAccessor),
                logged_on: sym!("SteamAPI_ISteamUser_BLoggedOn", SteamUserLoggedOn),
                get_steam_id: sym!("SteamAPI_ISteamUser_GetSteamID", SteamUserGetSteamId),
                steam_friends: sym!("SteamAPI_SteamFriends_v018", SteamFriendsAccessor),
                get_persona_name: sym!(
                    "SteamAPI_ISteamFriends_GetPersonaName",
                    SteamFriendsGetPersonaName
                ),
                networking_sockets: sym!(
                    "SteamAPI_SteamNetworkingSockets_SteamAPI_v012",
                    SteamNetworkingSocketsFn
                ),
                networking_messages: sym!(
                    "SteamAPI_SteamNetworkingMessages_SteamAPI_v002",
                    SteamNetworkingMessagesFn
                ),
                matchmaking: sym!("SteamAPI_SteamMatchmaking_v009", SteamMatchmakingFn),
                get_hsteam_pipe: sym!("SteamAPI_GetHSteamPipe", SteamGetHSteamPipe),
                manual_dispatch_init: sym!("SteamAPI_ManualDispatch_Init", ManualDispatchInit),
                manual_dispatch_run_frame: sym!(
                    "SteamAPI_ManualDispatch_RunFrame",
                    ManualDispatchRunFrame
                ),
                manual_dispatch_get_next: sym!(
                    "SteamAPI_ManualDispatch_GetNextCallback",
                    ManualDispatchGetNextCallback
                ),
                manual_dispatch_free_last: sym!(
                    "SteamAPI_ManualDispatch_FreeLastCallback",
                    ManualDispatchFreeLastCallback
                ),
                manual_dispatch_get_result: sym!(
                    "SteamAPI_ManualDispatch_GetAPICallResult",
                    ManualDispatchGetApiCallResult
                ),
                create_lobby: sym!(
                    "SteamAPI_ISteamMatchmaking_CreateLobby",
                    MatchmakingCreateLobby
                ),
                join_lobby: sym!("SteamAPI_ISteamMatchmaking_JoinLobby", MatchmakingJoinLobby),
                leave_lobby: sym!(
                    "SteamAPI_ISteamMatchmaking_LeaveLobby",
                    MatchmakingLeaveLobby
                ),
                set_lobby_data: sym!(
                    "SteamAPI_ISteamMatchmaking_SetLobbyData",
                    MatchmakingSetLobbyData
                ),
                get_lobby_data: sym!(
                    "SteamAPI_ISteamMatchmaking_GetLobbyData",
                    MatchmakingGetLobbyData
                ),
                set_lobby_joinable: sym!(
                    "SteamAPI_ISteamMatchmaking_SetLobbyJoinable",
                    MatchmakingSetLobbyJoinable
                ),
                get_num_lobby_members: sym!(
                    "SteamAPI_ISteamMatchmaking_GetNumLobbyMembers",
                    MatchmakingGetNumLobbyMembers
                ),
                get_lobby_owner: sym!(
                    "SteamAPI_ISteamMatchmaking_GetLobbyOwner",
                    MatchmakingGetLobbyOwner
                ),
                request_lobby_list: sym!(
                    "SteamAPI_ISteamMatchmaking_RequestLobbyList",
                    MatchmakingRequestLobbyList
                ),
                add_string_filter: sym!(
                    "SteamAPI_ISteamMatchmaking_AddRequestLobbyListStringFilter",
                    MatchmakingAddStringFilter
                ),
                add_count_filter: sym!(
                    "SteamAPI_ISteamMatchmaking_AddRequestLobbyListResultCountFilter",
                    MatchmakingAddCountFilter
                ),
                add_distance_filter: sym!(
                    "SteamAPI_ISteamMatchmaking_AddRequestLobbyListDistanceFilter",
                    MatchmakingAddDistanceFilter
                ),
                get_lobby_by_index: sym!(
                    "SteamAPI_ISteamMatchmaking_GetLobbyByIndex",
                    MatchmakingGetLobbyByIndex
                ),
                request_lobby_data: sym!(
                    "SteamAPI_ISteamMatchmaking_RequestLobbyData",
                    MatchmakingRequestLobbyData
                ),
                send_lobby_chat: sym!(
                    "SteamAPI_ISteamMatchmaking_SendLobbyChatMsg",
                    MatchmakingSendLobbyChatMsg
                ),
                get_lobby_chat_entry: sym!(
                    "SteamAPI_ISteamMatchmaking_GetLobbyChatEntry",
                    MatchmakingGetLobbyChatEntry
                ),
                get_lobby_member_by_index: sym!(
                    "SteamAPI_ISteamMatchmaking_GetLobbyMemberByIndex",
                    MatchmakingGetLobbyMemberByIndex
                ),
                get_friend_persona_name: sym!(
                    "SteamAPI_ISteamFriends_GetFriendPersonaName",
                    FriendsGetFriendPersonaName
                ),
                identity_set_steam_id: sym!(
                    "SteamAPI_SteamNetworkingIdentity_SetSteamID64",
                    IdentitySetSteamId64
                ),
                identity_get_steam_id: sym!(
                    "SteamAPI_SteamNetworkingIdentity_GetSteamID64",
                    IdentityGetSteamId64
                ),
                send_message: sym!(
                    "SteamAPI_ISteamNetworkingMessages_SendMessageToUser",
                    MessagesSendToUser
                ),
                session_info: lib
                    .symbol("SteamAPI_ISteamNetworkingMessages_GetSessionConnectionInfo")
                    .map(|p| std::mem::transmute::<*const c_void, link::SessionInfoFn>(p)),
                receive_messages: sym!(
                    "SteamAPI_ISteamNetworkingMessages_ReceiveMessagesOnChannel",
                    MessagesReceiveOnChannel
                ),
                accept_session: sym!(
                    "SteamAPI_ISteamNetworkingMessages_AcceptSessionWithUser",
                    MessagesAcceptSession
                ),
                close_session: sym!(
                    "SteamAPI_ISteamNetworkingMessages_CloseSessionWithUser",
                    MessagesCloseSession
                ),
                release_message: sym!("SteamAPI_SteamNetworkingMessage_t_Release", MessageRelease),
                _lib: lib,
            })
        }
    }

    fn init(&self) -> Result<&'static str, String> {
        // # Safety
        // 两个入口都是 Steamworks SDK 固定签名; 错误缓冲按 SDK 约定给 1024 字节.
        unsafe {
            if let Some(init) = self.init_safe {
                if init() != 0 {
                    return Ok("safe");
                }
            }
            if let Some(init) = self.init_internal {
                let mut err = [0u8; 1024];
                let code = init(
                    STEAM_UTILS_VERSION.as_ptr(),
                    err.as_mut_ptr() as *mut c_void,
                );
                if code == 0 {
                    return Ok("internal");
                }
                let msg = CStr::from_ptr(err.as_ptr() as *const c_char)
                    .to_string_lossy()
                    .into_owned();
                return Err(format!("code={code} msg={msg}"));
            }
            Err("缺少初始化入口".to_owned())
        }
    }

    fn steam_id(&self) -> u64 {
        // # Safety
        // 初始化成功后访问器返回有效接口指针.
        unsafe {
            let user = (self.steam_user)();
            if user.is_null() {
                0
            } else {
                (self.get_steam_id)(user)
            }
        }
    }

    fn persona_name(&self) -> String {
        // # Safety
        // 初始化成功后好友接口有效; 返回字符串由 SDK 持有.
        unsafe {
            let friends = (self.steam_friends)();
            if friends.is_null() {
                return String::new();
            }
            let name = (self.get_persona_name)(friends);
            if name.is_null() {
                return String::new();
            }
            CStr::from_ptr(name).to_string_lossy().into_owned()
        }
    }

    fn persona_for(&self, steam_id: u64) -> String {
        if steam_id == 0 {
            return String::new();
        }
        // # Safety
        // 初始化成功后好友接口有效; 返回字符串由 SDK 持有.
        unsafe {
            let friends = (self.steam_friends)();
            if friends.is_null() {
                return String::new();
            }
            let ptr = (self.get_friend_persona_name)(friends, steam_id);
            if ptr.is_null() {
                String::new()
            } else {
                CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        }
    }

    fn send_to_flags(&self, messages: *mut c_void, steam_id: u64, data: &[u8], flags: i32) -> i32 {
        let mut identity = NetIdentity::zeroed();
        // # Safety
        // identity 在本栈帧, SDK 只读; data 在调用期间有效.
        unsafe {
            (self.identity_set_steam_id)(&mut identity, steam_id);
            (self.send_message)(
                messages,
                &identity,
                data.as_ptr().cast(),
                data.len() as u32,
                flags,
                NETWORKING_CHANNEL,
            )
        }
    }

    fn accept_session(&self, messages: *mut c_void, steam_id: u64) {
        if messages.is_null() || steam_id == 0 {
            return;
        }
        let mut identity = NetIdentity::zeroed();
        // # Safety
        // identity 在本栈帧, SDK 只读.
        unsafe {
            (self.identity_set_steam_id)(&mut identity, steam_id);
            (self.accept_session)(messages, &identity);
        }
    }

    fn close_session(&self, messages: *mut c_void, steam_id: u64) {
        if messages.is_null() || steam_id == 0 {
            return;
        }
        let mut identity = NetIdentity::zeroed();
        // # Safety
        // identity 在本栈帧, SDK 只读.
        unsafe {
            (self.identity_set_steam_id)(&mut identity, steam_id);
            (self.close_session)(messages, &identity);
        }
    }
}

fn set_app_id_env() {
    std::env::set_var(STEAM_APP_ID_ENV, STEAM_APP_ID.to_string());
    std::env::set_var(STEAM_GAME_ID_ENV, STEAM_APP_ID.to_string());
}

/// 宿主指定 `steam_api64.dll` 的固定路径 (缺文件时回退到默认搜索).
pub fn set_connect_library_path(path: Option<PathBuf>) {
    if let Ok(mut slot) = CONNECT_DLL_PATH.lock() {
        *slot = path;
    }
}

/// 宿主指定 `wintun.dll` 的固定路径 (缺文件时回退默认搜索).
pub fn set_connect_tun_library_path(path: Option<PathBuf>) {
    stt_platform::set_wintun_library_path(path.clone());
    if let Ok(mut slot) = CONNECT_TUN_DLL_PATH.lock() {
        *slot = path;
    }
}

/// 宿主指定联机辅助程序路径; 设置后联机 API 经子进程执行 Steamworks 调用.
pub fn set_connect_helper_path(path: Option<PathBuf>) {
    proxy::set_helper_path(path);
}

pub fn connect_helper_configured() -> bool {
    proxy::is_configured()
}

/// 清掉启动失败原因, 让界面回到"连接中"状态.
pub fn clear_connect_start_failure() {
    if proxy::is_configured() {
        proxy::clear_failure();
    } else {
        clear_start_failure();
    }
}

pub(crate) fn connect_paths() -> (Option<PathBuf>, Option<PathBuf>) {
    let dll = CONNECT_DLL_PATH.lock().ok().and_then(|slot| slot.clone());
    let wintun = CONNECT_TUN_DLL_PATH
        .lock()
        .ok()
        .and_then(|slot| slot.clone());
    (dll, wintun)
}

/// 只加载 SDK 并做一次最小探测, 不启动任何后台线程.
pub fn connect_probe_minimal() -> ConnectProbe {
    let steam_running = {
        let lib = match load_steam_library() {
            Ok(lib) => lib,
            Err(_) => return ConnectProbe::unavailable(false),
        };
        lib.symbol("SteamAPI_IsSteamRunning")
            .map(|p| {
                // # Safety
                // 符号类型与 SDK 一致.
                let f = unsafe { std::mem::transmute::<*const c_void, SteamApiIsSteamRunning>(p) };
                unsafe { f() != 0 }
            })
            .unwrap_or(false)
    };
    let Ok(api) = SteamApi::load() else {
        return ConnectProbe::unavailable(steam_running);
    };
    set_app_id_env();
    // # Safety
    // Steam API 符号约定与 SDK 一致; 初始化只在宿主工作线程执行.
    let init_ok = api.init().is_ok();
    let sockets = init_ok && {
        let ptr = unsafe { (api.networking_sockets)() };
        !ptr.is_null()
    };
    let messages = init_ok && {
        let ptr = unsafe { (api.networking_messages)() };
        !ptr.is_null()
    };
    let matchmaking = init_ok && {
        let ptr = unsafe { (api.matchmaking)() };
        !ptr.is_null()
    };
    let steam_id = if init_ok { api.steam_id() } else { 0 };
    if init_ok {
        unsafe { (api.shutdown)() };
    }
    ConnectProbe {
        steam_running,
        init_ok,
        networking_sockets: sockets,
        networking_messages: messages,
        matchmaking,
        steam_id,
        node_id: NodeId::generate(steam_id, VPN_SALT),
    }
}

/// 宿主配置变化时同步到本模块.
pub fn configure_connect(config: ConnectConfig) {
    if proxy::is_configured() {
        proxy::configure(&config);
        return;
    }
    if !config.enabled {
        stop_connect();
        if let Ok(mut slot) = CONNECT_START_FAILURE.lock() {
            *slot = None;
        }
    }
    if let Ok(mut guard) = CONNECT_RUNTIME.lock() {
        if let Some(rt) = guard.as_mut() {
            let mode_changed = rt.config.mode != config.mode;
            if rt.lobby_id == 0 {
                rt.effective_mode = config.mode.clone();
                if mode_changed {
                    rt.last_error.clear();
                    if rt.phase == RoomPhase::Failed {
                        rt.phase = RoomPhase::Idle;
                    }
                    rt.stop_vpn();
                }
            }
            let rebind = rt.lobby_id != 0
                && rt.effective_mode == "tcp"
                && (config.bind_port != rt.config.bind_port
                    || config.local_port != rt.config.local_port);
            rt.config = config.clone();
            if rebind {
                rt.listener = None;
                rt.start_listener();
            }
        }
    }
    if let Ok(mut slot) = CONNECT_CONFIG.lock() {
        *slot = Some(config);
    }
}

pub fn connect_is_ready() -> bool {
    if proxy::is_configured() {
        return proxy::is_ready();
    }
    CONNECT_ACTIVE.load(Ordering::Acquire)
}

pub fn connect_steam_id() -> u64 {
    if proxy::is_configured() {
        return proxy::steam_id();
    }
    CONNECT_STEAM_ID.load(Ordering::Acquire)
}

pub fn connect_lobby_id() -> u64 {
    if proxy::is_configured() {
        return proxy::lobby_id();
    }
    CONNECT_LOBBY_ID.load(Ordering::Acquire)
}

pub fn connect_status() -> ConnectStatus {
    if proxy::is_configured() {
        return proxy::status();
    }
    if CONNECT_ACTIVE.load(Ordering::Acquire) {
        return ConnectStatus::Active;
    }
    match CONNECT_CONFIG.lock().ok().and_then(|c| c.as_ref().cloned()) {
        Some(config) if config.enabled => {
            let failure = CONNECT_START_FAILURE
                .lock()
                .ok()
                .and_then(|slot| slot.clone());
            ConnectStatus::Failed(failure.unwrap_or_else(|| "未启动".into()))
        }
        _ => ConnectStatus::Disabled,
    }
}

/// 当前房间阶段; 未启动返回 Idle.
pub fn connect_phase() -> RoomPhase {
    if proxy::is_configured() {
        return proxy::phase();
    }
    CONNECT_RUNTIME
        .lock()
        .ok()
        .and_then(|r| r.as_ref().map(|rt| rt.phase))
        .unwrap_or(RoomPhase::Idle)
}

/// 最近一次错误; 无错误返回空串.
pub fn connect_last_error() -> String {
    if proxy::is_configured() {
        return proxy::last_error();
    }
    CONNECT_RUNTIME
        .lock()
        .ok()
        .and_then(|r| r.as_ref().map(|rt| rt.last_error.clone()))
        .unwrap_or_default()
}

pub(crate) fn set_start_failure(message: &str) {
    if let Ok(mut slot) = CONNECT_START_FAILURE.lock() {
        *slot = Some(message.to_owned());
    }
}

pub(crate) fn clear_start_failure() {
    if let Ok(mut slot) = CONNECT_START_FAILURE.lock() {
        *slot = None;
    }
}

// 参考 connecttool-qt 的 steam_vpn_networking_manager.cpp. 保留用户的 ICE 隐私设置.
fn tune_network(mut set: impl FnMut(i32, i32) -> bool) {
    // Steamworks ESteamNetworkingConfigValue, 速率单位为字节每秒.
    const SEND_BUFFER_SIZE: i32 = 9;
    const SEND_RATE_MIN: i32 = 10;
    const SEND_RATE_MAX: i32 = 11;
    const RECV_BUFFER_SIZE: i32 = 47;
    const RECV_BUFFER_MESSAGES: i32 = 48;
    const MIB: i32 = 1024 * 1024;

    // 只提高上限时 SDK 仍按下限发送. 给区块突发留出带宽, 不再扩大缓冲.
    if set(SEND_RATE_MAX, 2 * MIB) && set(SEND_RATE_MIN, 2 * MIB) {
        set(SEND_BUFFER_SIZE, 2 * MIB);
    }
    set(RECV_BUFFER_SIZE, 2 * MIB);
    set(RECV_BUFFER_MESSAGES, 2048);
}

// 全局参数只在独立助手中设置, 在首个房间建立会话前生效.
pub(crate) fn tune_helper_network() {
    let Ok(guard) = CONNECT_RUNTIME.lock() else {
        return;
    };
    let Some(rt) = guard.as_ref() else {
        return;
    };
    let lib = &rt.api._lib;
    // # Safety
    // 运行时锁保证 SDK 已初始化且不会卸载, 使用 Steamworks flat API 的固定签名.
    unsafe {
        let (Some(accessor), Some(setter)) = (
            lib.symbol("SteamAPI_SteamNetworkingUtils_SteamAPI_v004"),
            lib.symbol("SteamAPI_ISteamNetworkingUtils_SetGlobalConfigValueInt32"),
        ) else {
            return;
        };
        let utils = std::mem::transmute::<*const c_void, SteamNetworkingUtilsFn>(accessor)();
        if !utils.is_null() {
            let set = std::mem::transmute::<*const c_void, SetGlobalConfigInt32>(setter);
            tune_network(|key, value| set(utils, key, value));
        }
    }
}

/// 启动联机服务并接管 Steam 回调泵 (由宿主后台线程周期调用 `connect_pump`).
pub fn connect_start() -> Result<ConnectProbe, String> {
    if CONNECT_ACTIVE.load(Ordering::Acquire) {
        return Err("已启动".into());
    }
    if proxy::is_configured() {
        return proxy::connect_start_with_helper(|_| Ok(Vec::new()));
    }
    let config = CONNECT_CONFIG
        .lock()
        .ok()
        .and_then(|c| c.as_ref().cloned())
        .ok_or_else(|| "未配置".to_string())?;
    if !config.enabled {
        return Err("工具未启用".into());
    }
    let api = match SteamApi::load() {
        Ok(api) => api,
        Err(err) => {
            let message = format!("steam_api64.dll 加载失败: {err}");
            set_start_failure(&message);
            return Err(message);
        }
    };
    set_app_id_env();
    if let Err(detail) = api.init() {
        let message = format!("SteamAPI_Init 失败: {detail}");
        set_start_failure(&message);
        return Err(message);
    }
    // # Safety
    // 初始化成功后接口访问器有效.
    let sockets = unsafe { (api.networking_sockets)() };
    let messages = unsafe { (api.networking_messages)() };
    let matchmaking = unsafe { (api.matchmaking)() };
    if sockets.is_null() || messages.is_null() || matchmaking.is_null() {
        let pipe_diag = unsafe { (api.get_hsteam_pipe)() };
        let user_null = unsafe { (api.steam_user)() }.is_null();
        // # Safety
        // 与 init 配对的关闭调用.
        unsafe { (api.shutdown)() };
        let message = format!(
            "Steam 网络/大厅接口不可用 (sockets={} messages={} matchmaking={} pipe={pipe_diag} user_null={user_null})",
            !sockets.is_null(),
            !messages.is_null(),
            !matchmaking.is_null()
        );
        set_start_failure(&message);
        return Err(message);
    }
    let steam_id = api.steam_id();
    let persona = api.persona_name();
    // # Safety
    // 初始化成功后接口访问器有效.
    let pipe = unsafe { (api.get_hsteam_pipe)() };
    unsafe { (api.manual_dispatch_init)() };
    let node_id = NodeId::generate(steam_id, VPN_SALT);
    let steam_running = unsafe { (api.is_steam_running)() != 0 };
    let effective_mode = config.mode.clone();
    let display = display_name(&persona, steam_id);
    let runtime = ConnectRuntime {
        api,
        pipe,
        matchmaking: matchmaking as usize,
        messages: messages as usize,
        steam_id,
        persona,
        config,
        phase: RoomPhase::Idle,
        lobby_id: 0,
        is_host: false,
        host_steam_id: 0,
        requests: LobbyRequests::default(),
        lobbies: Vec::new(),
        last_lobby_matches: 0,
        members: Vec::new(),
        links: link::RoomLinks::default(),
        chat: Vec::new(),
        invite_lobby: 0,
        last_error: String::new(),
        listener: None,
        tunnel: TunnelCore::default(),
        local_streams: HashMap::new(),
        target_streams: HashMap::new(),
        peer_of: HashMap::new(),
        pipes: HashMap::new(),
        next_pipe_id: 1,
        id_counter: steam_id ^ unix_ms(),
        last_room_check: Instant::now()
            .checked_sub(ROOM_CHECK_INTERVAL)
            .unwrap_or_else(Instant::now),
        effective_mode,
        vpn: VpnCore::new(steam_id, &display),
        tun: None,
        tun_ip: 0,
    };
    if let Ok(mut slot) = CONNECT_RUNTIME.lock() {
        *slot = Some(runtime);
    }
    CONNECT_STEAM_ID.store(steam_id, Ordering::Release);
    CONNECT_LOBBY_ID.store(0, Ordering::Release);
    CONNECT_ACTIVE.store(true, Ordering::Release);
    clear_start_failure();
    Ok(ConnectProbe {
        steam_running,
        init_ok: true,
        networking_sockets: true,
        networking_messages: true,
        matchmaking: true,
        steam_id,
        node_id,
    })
}

/// 创建公开大厅, 结果在下一次或之后的 `connect_pump` 中落地.
pub fn connect_create_lobby() -> Result<(), String> {
    if proxy::is_configured() {
        return proxy::create_lobby();
    }
    let mut guard = CONNECT_RUNTIME
        .lock()
        .map_err(|_| "运行时锁失败".to_string())?;
    let rt = guard.as_mut().ok_or_else(|| "未启动".to_string())?;
    if rt.lobby_id != 0 {
        return Err("已在房间中".into());
    }
    if rt.requests.room.is_some() {
        return Err("正在创建或加入房间".into());
    }
    if rt.config.mode == "tcp" {
        validate_tcp_ports(&rt.config)?;
    }
    if rt.config.mode == "tun" && !stt_platform::is_elevated() {
        return Err(TunError::NotElevated.to_string());
    }
    rt.last_error.clear();
    // 确认进房后再由 start_vpn 打开网卡, 等待联网期间不创建或反复拆卸设备.
    let now = Instant::now();
    rt.requests.room = Some(PendingRoom::Create(PendingCreate::new(now)));
    rt.pump_create(now);
    Ok(())
}

/// 加入指定大厅.
pub fn connect_join_lobby(lobby_id: u64) -> Result<(), String> {
    if proxy::is_configured() {
        return proxy::join_lobby(lobby_id);
    }
    if lobby_id == 0 {
        return Err("大厅 ID 为空".into());
    }
    let mut guard = CONNECT_RUNTIME
        .lock()
        .map_err(|_| "运行时锁失败".to_string())?;
    let rt = guard.as_mut().ok_or_else(|| "未启动".to_string())?;
    if rt.lobby_id != 0 {
        return Err("已在房间中".into());
    }
    if rt.requests.room.is_some() {
        return Err("正在创建或加入房间".into());
    }
    rt.last_error.clear();
    rt.invite_lobby = 0;
    // # Safety
    // matchmaking 指针有效.
    let call = unsafe { (rt.api.join_lobby)(rt.matchmaking_ptr(), lobby_id) };
    if call == 0 {
        rt.phase = RoomPhase::Failed;
        rt.last_error = "JoinLobby 未返回调用句柄".into();
        return Err(rt.last_error.clone());
    }
    rt.requests.room = Some(PendingRoom::Join {
        lobby_id,
        call: TimedCall::new(call, Instant::now()),
    });
    rt.phase = RoomPhase::Joining;
    Ok(())
}

/// 兼容只需尽力退出的调用方. 面板用 connect_try_leave_lobby 确认结果.
pub fn connect_leave_lobby() {
    let _ = connect_try_leave_lobby();
}

/// 离开当前大厅, 同时拆掉监听与所有转发连接.
pub fn connect_try_leave_lobby() -> Result<(), String> {
    if proxy::is_configured() {
        return proxy::leave_lobby();
    }
    let mut guard = CONNECT_RUNTIME
        .lock()
        .map_err(|_| "运行时锁失败".to_string())?;
    let rt = guard.as_mut().ok_or_else(|| "联机服务未启动".to_string())?;
    rt.reset_to_idle();
    Ok(())
}

/// 搜索公开房间 (ct_tag=1), 结果在之后的 `connect_pump` 中刷新.
pub fn connect_refresh_lobbies() -> Result<(), String> {
    if proxy::is_configured() {
        return proxy::refresh_lobbies();
    }
    let mut guard = CONNECT_RUNTIME
        .lock()
        .map_err(|_| "运行时锁失败".to_string())?;
    let rt = guard.as_mut().ok_or_else(|| "未启动".to_string())?;
    if rt.requests.search.is_some() {
        return Err("正在搜索".into());
    }
    let (Ok(key), Ok(value)) = (CString::new(LOBBY_KEY_TAG), CString::new(LOBBY_TAG_VALUE)) else {
        return Err("过滤条件无效".into());
    };
    let mm = rt.matchmaking_ptr();
    // # Safety
    // matchmaking 接口有效; key/value 以 NUL 结尾.
    let call = unsafe {
        (rt.api.add_string_filter)(mm, key.as_ptr(), value.as_ptr(), LOBBY_COMPARISON_EQUAL);
        (rt.api.add_distance_filter)(mm, 3);
        (rt.api.add_count_filter)(mm, LOBBY_LIST_MAX);
        (rt.api.request_lobby_list)(mm)
    };
    if call == 0 {
        return Err("RequestLobbyList 未返回调用句柄".into());
    }
    rt.requests.search = Some(TimedCall::new(call, Instant::now()));
    rt.last_error.clear();
    Ok(())
}

/// 向当前房间发一条聊天消息.
pub fn connect_send_chat(text: &str) -> Result<(), String> {
    if proxy::is_configured() {
        return proxy::send_chat(text);
    }
    let text = text.trim();
    if text.is_empty() {
        return Err("消息为空".into());
    }
    if text.len() > CHAT_MAX_BYTES {
        return Err(format!("消息超过 {CHAT_MAX_BYTES} 字节"));
    }
    if text.contains('\0') {
        return Err("消息包含非法字符".into());
    }
    let mut guard = CONNECT_RUNTIME
        .lock()
        .map_err(|_| "运行时锁失败".to_string())?;
    let rt = guard.as_mut().ok_or_else(|| "未启动".to_string())?;
    if rt.lobby_id == 0 {
        return Err("不在房间中".into());
    }
    // # Safety
    // matchmaking 接口有效; 文本切片在调用期间有效.
    let ok = unsafe {
        (rt.api.send_lobby_chat)(
            rt.matchmaking_ptr(),
            rt.lobby_id,
            text.as_ptr().cast(),
            text.len() as i32,
        )
    };
    if ok == 0 {
        return Err("发送消息失败".into());
    }
    Ok(())
}

/// 供宿主轮询. 代理只在辅助进程推送变化时替换快照.
pub fn connect_shared_view() -> Arc<ConnectView> {
    if proxy::is_configured() {
        return proxy::view();
    }
    Arc::new(local_view())
}

/// 当前房间与传输状态的独立副本.
pub fn connect_view() -> ConnectView {
    if proxy::is_configured() {
        return (*proxy::view()).clone();
    }
    local_view()
}

fn local_view() -> ConnectView {
    let mut view = ConnectView::default();
    refresh_local_view(&mut view);
    view
}

fn refresh_list<T: Clone + PartialEq>(cached: &mut Vec<T>, current: &[T]) -> bool {
    if cached == current {
        return false;
    }
    current.clone_into(cached);
    true
}

pub(crate) fn refresh_local_view(view: &mut ConnectView) -> bool {
    let guard = CONNECT_RUNTIME.lock().ok();
    let Some(rt) = guard.as_deref().and_then(Option::as_ref) else {
        return std::mem::take(view) != ConnectView::default();
    };
    let mut next = ConnectView {
        active: CONNECT_ACTIVE.load(Ordering::Acquire),
        mode: rt.effective_mode.clone(),
        phase: rt.phase,
        steam_id: rt.steam_id,
        lobby_id: rt.lobby_id,
        is_host: rt.is_host,
        host_id: rt.host_steam_id,
        listening: rt.listener.is_some(),
        bind_port: rt.config.bind_port,
        local_port: rt.config.local_port,
        local_clients: rt.local_streams.len() + rt.target_streams.len() + rt.pipes.len(),
        searching: rt.requests.search.is_some(),
        lobby_matches: rt.last_lobby_matches,
        tun_ip: if rt.tun_ip == 0 {
            String::new()
        } else {
            u32_to_ipv4(rt.tun_ip).to_string()
        },
        tun_device: rt
            .tun
            .as_ref()
            .filter(|device| device.is_open())
            .map(|device| device.device_name().to_owned())
            .unwrap_or_default(),
        routes: rt
            .vpn
            .routes()
            .into_iter()
            .map(|route| ConnectTunRoute {
                ip: u32_to_ipv4(route.ip).to_string(),
                steam_id: route.steam_id,
                name: if route.is_local {
                    display_name(&rt.persona, route.steam_id)
                } else if route.name.is_empty() {
                    display_name(&rt.api.persona_for(route.steam_id), route.steam_id)
                } else {
                    route.name
                },
                is_local: route.is_local,
            })
            .collect(),
        members: Vec::new(),
        lobbies: Vec::new(),
        chat: Vec::new(),
        invite_lobby: rt.invite_lobby,
        error: rt.last_error.clone(),
    };
    next.active &= CONNECT_ACTIVE.load(Ordering::Acquire);
    update_view(view, next, &rt.members, &rt.lobbies, &rt.chat)
}

fn update_view(
    view: &mut ConnectView,
    next: ConnectView,
    current_members: &[ConnectMemberInfo],
    current_lobbies: &[ConnectLobbyInfo],
    current_chat: &[ConnectChatEntry],
) -> bool {
    // 先比较不含列表的部分. 列表逐项独立更新, 聊天变化不需要复制全部房间.
    let members = std::mem::take(&mut view.members);
    let lobbies = std::mem::take(&mut view.lobbies);
    let chat = std::mem::take(&mut view.chat);
    let mut changed = *view != next;
    *view = ConnectView {
        members,
        lobbies,
        chat,
        ..next
    };
    changed |= refresh_list(&mut view.members, current_members);
    changed |= refresh_list(&mut view.lobbies, current_lobbies);
    changed |= refresh_list(&mut view.chat, current_chat);
    changed
}

/// 当前房间成员数; 不在房间返回 0.
pub fn connect_member_count() -> i32 {
    if proxy::is_configured() {
        return proxy::member_count();
    }
    let Ok(guard) = CONNECT_RUNTIME.lock() else {
        return 0;
    };
    let Some(rt) = guard.as_ref() else {
        return 0;
    };
    if rt.lobby_id == 0 {
        return 0;
    }
    // # Safety
    // matchmaking 指针有效.
    unsafe { (rt.api.get_num_lobby_members)(rt.matchmaking_ptr(), rt.lobby_id) }
}

/// 当前房间房主 SteamID; 不在房间返回 0.
pub fn connect_lobby_owner() -> u64 {
    if proxy::is_configured() {
        return proxy::lobby_owner();
    }
    let Ok(guard) = CONNECT_RUNTIME.lock() else {
        return 0;
    };
    let Some(rt) = guard.as_ref() else {
        return 0;
    };
    if rt.lobby_id == 0 {
        return 0;
    }
    unsafe { (rt.api.get_lobby_owner)(rt.matchmaking_ptr(), rt.lobby_id) }
}

/// 取大厅元数据; 不存在返回 None.
pub fn connect_lobby_data(key: &str) -> Option<String> {
    if proxy::is_configured() {
        return None;
    }
    let Ok(guard) = CONNECT_RUNTIME.lock() else {
        return None;
    };
    let rt = guard.as_ref()?;
    if rt.lobby_id == 0 {
        return None;
    }
    let ckey = CString::new(key).ok()?;
    // # Safety
    // key 以 NUL 结尾; 返回字符串由 SDK 持有.
    unsafe {
        let ptr = (rt.api.get_lobby_data)(rt.matchmaking_ptr(), rt.lobby_id, ckey.as_ptr());
        if ptr.is_null() {
            None
        } else {
            Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
        }
    }
}

/// 周期泵: 处理 ManualDispatch 回调, 驱动房间与 TCP 转发.
pub fn connect_pump() {
    if proxy::is_configured() {
        proxy::pump();
        return;
    }
    let Ok(mut guard) = CONNECT_RUNTIME.lock() else {
        return;
    };
    let Some(rt) = guard.as_mut() else {
        return;
    };
    let now = Instant::now();
    let now_ms = unix_ms();
    if let Some(reason) = rt.requests.room_timeout(now) {
        rt.reset_room_failed(&reason);
    }
    if rt.requests.expire_search(now) && rt.can_report_search_error() {
        rt.last_error = "搜索房间超时, 请刷新重试".into();
    }
    // # Safety
    // 运行时持有已初始化的 Steam API; 所有回调参数由 SDK 提供.
    unsafe {
        (rt.api.manual_dispatch_run_frame)(rt.pipe);
        let mut msg = CallbackMsg {
            steam_user: 0,
            callback_id: 0,
            param: std::ptr::null_mut(),
            param_size: 0,
        };
        while (rt.api.manual_dispatch_get_next)(rt.pipe, &mut msg) != 0 {
            let size = msg.param_size.max(0) as usize;
            match msg.callback_id {
                CALLBACK_API_CALL_COMPLETED if !msg.param.is_null() && size >= 16 => {
                    let completed = &*(msg.param as *const SteamApiCallCompleted);
                    rt.handle_api_call_completed(completed.async_call);
                }
                // CreateLobby / JoinLobby 只处理匹配句柄的调用结果, 忽略重复的 LobbyEnter 广播.
                CALLBACK_LOBBY_DATA_UPDATE
                    if !msg.param.is_null() && size >= LOBBY_DATA_UPDATE_SIZE =>
                {
                    let update = &*(msg.param as *const LobbyDataUpdate);
                    if update.lobby_id != 0 && update.success != 0 {
                        if update.member_id == 0 || update.member_id == update.lobby_id {
                            if let Some(i) = rt.lobbies.iter().position(|l| l.id == update.lobby_id)
                            {
                                rt.lobbies[i] = rt.lobby_info(update.lobby_id);
                            }
                        }
                        if update.lobby_id == rt.lobby_id {
                            rt.refresh_members();
                        }
                    }
                }
                CALLBACK_LOBBY_CHAT_UPDATE
                    if !msg.param.is_null() && size >= LOBBY_CHAT_UPDATE_SIZE =>
                {
                    let update = &*(msg.param as *const LobbyChatUpdate);
                    if update.lobby_id != 0 && update.lobby_id == rt.lobby_id {
                        rt.refresh_members();
                    }
                }
                CALLBACK_LOBBY_CHAT_MSG if !msg.param.is_null() && size >= LOBBY_CHAT_MSG_SIZE => {
                    let chat = &*(msg.param as *const LobbyChatMsg);
                    rt.on_chat_msg(chat.lobby_id, chat.chat_id);
                }
                CALLBACK_GAME_LOBBY_JOIN_REQUESTED
                    if !msg.param.is_null() && size >= JOIN_REQUESTED_SIZE =>
                {
                    let request = &*(msg.param as *const GameLobbyJoinRequested);
                    if rt.lobby_id == 0 && request.lobby_id != 0 {
                        rt.invite_lobby = request.lobby_id;
                    }
                }
                CALLBACK_SESSION_REQUEST
                    if !msg.param.is_null() && size >= IDENTITY_SIZE && rt.lobby_id != 0 =>
                {
                    let identity = &*(msg.param as *const NetIdentity);
                    let peer = (rt.api.identity_get_steam_id)(identity);
                    if room_peer(&rt.members, rt.steam_id, peer).is_some() {
                        (rt.api.accept_session)(rt.messages_ptr(), identity);
                    }
                }
                _ => {}
            }
            (rt.api.manual_dispatch_free_last)(rt.pipe);
        }
    }
    rt.pump_create(now);
    if rt.lobby_id != 0 {
        rt.pump_messages(now_ms);
        if rt.effective_mode == "tun" {
            rt.pump_tun(now_ms);
        } else {
            rt.pump_listener();
            rt.pump_streams(now_ms);
        }
    }
    rt.pump_room(now);
}

impl ConnectRuntime {
    fn pump_create(&mut self, now: Instant) {
        let Some(PendingRoom::Create(request)) = self.requests.room.as_mut() else {
            return;
        };
        let ready = request.poll(now, || {
            // # Safety
            // 只在已初始化的 Steamworks 运行时中查询当前用户.
            unsafe {
                let user = (self.api.steam_user)();
                !user.is_null() && (self.api.logged_on)(user) != 0
            }
        });
        match ready {
            false if request.call.is_none() => self.phase = RoomPhase::Reconnecting,
            false => {}
            true => {
                // # Safety
                // matchmaking 接口在运行时生命周期内有效.
                let call = unsafe {
                    (self.api.create_lobby)(
                        self.matchmaking as *mut c_void,
                        LOBBY_TYPE_PUBLIC,
                        LOBBY_MAX_MEMBERS,
                    )
                };
                if call == 0 {
                    self.reset_room_failed("Steam 未接受建房请求, 请稍后再试");
                } else {
                    request.call = Some(call);
                    self.phase = RoomPhase::Creating;
                }
            }
        }
    }

    fn lobby_data_string(&self, lobby: u64, key: &str) -> String {
        let Ok(ckey) = CString::new(key) else {
            return String::new();
        };
        // # Safety
        // matchmaking 接口有效; key 以 NUL 结尾; 返回指针由 SDK 持有.
        unsafe {
            let ptr = (self.api.get_lobby_data)(self.matchmaking_ptr(), lobby, ckey.as_ptr());
            if ptr.is_null() {
                String::new()
            } else {
                CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        }
    }

    fn lobby_info(&self, lobby: u64) -> ConnectLobbyInfo {
        // # Safety
        // matchmaking 接口有效.
        let owner = unsafe { (self.api.get_lobby_owner)(self.matchmaking_ptr(), lobby) };
        let host_id = self
            .lobby_data_string(lobby, LOBBY_KEY_HOST_ID)
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|id| *id != 0)
            .unwrap_or(owner);
        let name = self.lobby_data_string(lobby, LOBBY_KEY_NAME);
        let host_name = self.lobby_data_string(lobby, LOBBY_KEY_HOST_NAME);
        let mode = self.lobby_data_string(lobby, LOBBY_KEY_MODE);
        // # Safety
        // matchmaking 接口有效.
        let members = unsafe { (self.api.get_num_lobby_members)(self.matchmaking_ptr(), lobby) };
        ConnectLobbyInfo {
            id: lobby,
            name: if name.is_empty() {
                "未命名房间".into()
            } else {
                name
            },
            host_name: if host_name.is_empty() {
                if host_id == self.steam_id {
                    display_name(&self.persona, host_id)
                } else {
                    display_name(&self.api.persona_for(host_id), host_id)
                }
            } else {
                host_name
            },
            host_id,
            mode: if mode.is_empty() { "tcp".into() } else { mode },
            members: members.max(0),
        }
    }

    fn accept_peer(&self, steam_id: u64) {
        if steam_id == 0 || steam_id == self.steam_id {
            return;
        }
        self.api.accept_session(self.messages_ptr(), steam_id);
    }

    fn close_peer(&self, steam_id: u64) {
        if steam_id == 0 || steam_id == self.steam_id {
            return;
        }
        self.api.close_session(self.messages_ptr(), steam_id);
    }

    fn clear_tunnel(&mut self) {
        self.listener = None;
        self.local_streams.clear();
        self.target_streams.clear();
        self.pipes.clear();
        self.peer_of.clear();
        self.tunnel = TunnelCore::default();
    }

    fn stop_vpn(&mut self) {
        self.vpn.reset();
        self.tun_ip = 0;
        if let Some(mut device) = self.tun.take() {
            device.close();
        }
    }

    fn ensure_tun_ready(&mut self) -> Result<(), String> {
        if self.tun.as_ref().is_some_and(|device| device.is_open()) {
            return Ok(());
        }
        if !stt_platform::is_elevated() {
            return Err(TunError::NotElevated.to_string());
        }
        match TunDevice::open(TUN_ADAPTER_NAME, VPN_MTU) {
            Ok(device) => {
                self.tun = Some(device);
                self.tun_ip = 0;
                Ok(())
            }
            Err(err) => Err(err.to_string()),
        }
    }

    fn start_vpn(&mut self) -> Result<(), String> {
        self.ensure_tun_ready()?;
        let actions = self.vpn.start(unix_ms());
        self.apply_vpn_actions(actions);
        Ok(())
    }

    fn send_p2p_flags(&mut self, steam_id: u64, data: &[u8], flags: i32) {
        let messages = self.messages_ptr();
        if messages.is_null() || steam_id == 0 || steam_id == self.steam_id || data.is_empty() {
            return;
        }
        let result = self.api.send_to_flags(messages, steam_id, data, flags);
        self.links.sent(steam_id, result);
    }

    fn send_session_hello(&mut self, peer: u64) {
        if let Ok(data) = encode_envelope(VpnMessageType::SessionHello, &[]) {
            self.send_p2p_flags(peer, &data, SEND_FLAGS);
        }
    }

    fn pump_tun(&mut self, now_ms: u64) {
        let Some(device) = self.tun.as_mut() else {
            return;
        };
        let mut packets = Vec::new();
        if let Err(err) = device.read_packets(&mut packets, TUN_READ_BUDGET) {
            self.reset_room_failed(&format!("TUN 读取失败: {err}"));
            return;
        }
        for packet in packets {
            let actions = self.vpn.on_tun_packet(&packet);
            self.apply_vpn_actions(actions);
            if self.lobby_id == 0 {
                return;
            }
        }
        let actions = self.vpn.tick(now_ms);
        self.apply_vpn_actions(actions);
    }

    fn apply_vpn_actions(&mut self, actions: Vec<VpnAction>) {
        for action in actions {
            match action {
                VpnAction::Send {
                    peer,
                    data,
                    reliable,
                } => {
                    let flags = if reliable {
                        SEND_FLAGS
                    } else {
                        SEND_UNRELIABLE_FLAGS
                    };
                    self.send_p2p_flags(peer, &data, flags);
                }
                VpnAction::Broadcast { data, reliable } => {
                    let flags = if reliable {
                        SEND_FLAGS
                    } else {
                        SEND_UNRELIABLE_FLAGS
                    };
                    for index in 0..self.members.len() {
                        self.send_p2p_flags(self.members[index].steam_id, &data, flags);
                    }
                }
                VpnAction::WriteTun(packet) => {
                    let result = match self.tun.as_mut() {
                        Some(device) => device.write_packet(&packet),
                        None => Ok(()),
                    };
                    if let Err(err) = result {
                        self.reset_room_failed(&format!("TUN 写入失败: {err}"));
                        return;
                    }
                }
                VpnAction::ConfigureLocal { ip } => {
                    let mask = Ipv4Addr::from(VPN_SUBNET_MASK);
                    let result = self
                        .tun
                        .as_mut()
                        .map(|device| device.configure_address(u32_to_ipv4(ip), mask));
                    match result {
                        Some(Ok(())) => self.tun_ip = ip,
                        Some(Err(err)) => {
                            self.reset_room_failed(&format!("TUN 配置失败: {err}"));
                            return;
                        }
                        None => {}
                    }
                }
            }
        }
    }

    fn reset_to_idle(&mut self) {
        let lobby = self.requests.cancel_room().unwrap_or(self.lobby_id);
        if lobby != 0 {
            // # Safety
            // matchmaking 指针有效.
            unsafe { (self.api.leave_lobby)(self.matchmaking_ptr(), lobby) };
        }
        for member in &self.members {
            self.close_peer(member.steam_id);
        }
        self.clear_tunnel();
        self.stop_vpn();
        self.effective_mode = self.config.mode.clone();
        self.lobby_id = 0;
        self.is_host = false;
        self.host_steam_id = 0;
        self.members.clear();
        self.links.clear();
        self.chat.clear();
        self.phase = RoomPhase::Idle;
        self.last_error.clear();
        self.invite_lobby = 0;
        CONNECT_LOBBY_ID.store(0, Ordering::Release);
    }

    fn reset_room_failed(&mut self, reason: &str) {
        self.reset_to_idle();
        self.phase = RoomPhase::Failed;
        self.last_error = reason.to_owned();
    }

    fn start_listener(&mut self) {
        if self.listener.is_some() {
            return;
        }
        match room_listener(&self.effective_mode, &self.config) {
            Ok(listener) => self.listener = listener,
            Err(reason) => self.reset_room_failed(&reason),
        }
    }

    fn enter_room(&mut self, lobby_id: u64, requested_host: bool) {
        if self.lobby_id == lobby_id && self.phase == RoomPhase::Joined {
            return;
        }
        self.clear_tunnel();
        self.stop_vpn();
        self.members.clear();
        self.links.clear();
        self.chat.clear();
        self.lobby_id = lobby_id;
        self.last_error.clear();
        // # Safety
        // matchmaking 接口有效.
        let owner = unsafe { (self.api.get_lobby_owner)(self.matchmaking_ptr(), lobby_id) };
        if !requested_host && owner == 0 {
            self.reset_room_failed("无法确认房主, 请刷新列表后重新加入");
            return;
        }
        let as_host = requested_host || owner == self.steam_id;
        self.is_host = as_host;
        self.host_steam_id = if as_host { self.steam_id } else { owner };
        let lobby_mode = self.lobby_data_string(lobby_id, LOBBY_KEY_MODE);
        self.effective_mode = if as_host || (lobby_mode != "tun" && lobby_mode != "tcp") {
            self.config.mode.clone()
        } else {
            lobby_mode
        };
        self.phase = RoomPhase::Joined;
        self.invite_lobby = 0;
        CONNECT_LOBBY_ID.store(lobby_id, Ordering::Release);
        if self.effective_mode != "tun" {
            let role = if as_host {
                TunnelRole::Host
            } else {
                TunnelRole::Client
            };
            self.tunnel = TunnelCore::new(role);
            self.start_listener();
            if self.lobby_id == 0 {
                return;
            }
        }
        if as_host {
            self.apply_lobby_metadata();
        }
        self.refresh_members();
        if self.lobby_id == 0 {
            return;
        }
        if self.effective_mode == "tun" {
            if let Err(err) = self.start_vpn() {
                self.reset_room_failed(&err);
                return;
            }
        }
        if !as_host {
            let host = self.host_steam_id;
            self.accept_peer(host);
        }
    }

    fn apply_lobby_metadata(&self) {
        let lobby = self.lobby_id;
        if lobby == 0 {
            return;
        }
        let mm = self.matchmaking_ptr();
        let set = |key: &str, value: &str| {
            let (Ok(k), Ok(v)) = (CString::new(key), CString::new(value)) else {
                return;
            };
            // # Safety
            // key/value 均以 NUL 结尾; matchmaking 指针有效.
            unsafe { (self.api.set_lobby_data)(mm, lobby, k.as_ptr(), v.as_ptr()) };
        };
        let room = self.config.room_name.trim();
        let room = if room.is_empty() {
            self.persona.as_str()
        } else {
            room
        };
        set(
            LOBBY_KEY_TAG,
            if self.config.publish {
                LOBBY_TAG_VALUE
            } else {
                ""
            },
        );
        set(LOBBY_KEY_NAME, room);
        set(LOBBY_KEY_MODE, &self.effective_mode);
        set(LOBBY_KEY_HOST_NAME, &self.persona);
        set(LOBBY_KEY_HOST_ID, &self.steam_id.to_string());
        // # Safety
        // matchmaking 指针有效.
        unsafe {
            (self.api.set_lobby_joinable)(mm, lobby, 1);
        }
    }

    fn refresh_members(&mut self) {
        if self.lobby_id == 0 {
            return;
        }
        let lobby = self.lobby_id;
        let mm = self.matchmaking_ptr();
        // # Safety
        // matchmaking 接口有效.
        let count = unsafe { (self.api.get_num_lobby_members)(mm, lobby) }.clamp(0, MAX_MEMBERS);
        if let Some(entry) = self.lobbies.iter_mut().find(|entry| entry.id == lobby) {
            entry.members = count;
        }
        let mut members: Vec<ConnectMemberInfo> = Vec::with_capacity(count as usize);
        let mut seen = HashSet::with_capacity(count as usize);
        let previous: HashSet<_> = self.members.iter().map(|m| m.steam_id).collect();
        let mut added = Vec::new();
        for index in 0..count {
            // # Safety
            // matchmaking 接口有效; index 在人数范围内.
            let steam_id = unsafe { (self.api.get_lobby_member_by_index)(mm, lobby, index) };
            if steam_id == 0 || !seen.insert(steam_id) {
                continue;
            }
            let name = if steam_id == self.steam_id {
                display_name(&self.persona, steam_id)
            } else {
                display_name(&self.api.persona_for(steam_id), steam_id)
            };
            if !previous.contains(&steam_id) {
                added.push(steam_id);
            }
            members.push(ConnectMemberInfo {
                steam_id,
                name,
                link: self.links.member(self.steam_id, steam_id),
            });
        }
        let host = self.host_steam_id;
        members.sort_by_key(|m| (m.steam_id != host, m.steam_id));
        self.members = members;
        for steam_id in added {
            if steam_id == self.steam_id {
                continue;
            }
            if self.effective_mode == "tun" {
                self.close_peer(steam_id);
                self.accept_peer(steam_id);
                self.send_session_hello(steam_id);
                let actions = self.vpn.add_peer(steam_id);
                self.apply_vpn_actions(actions);
                if self.lobby_id == 0 {
                    return;
                }
            } else {
                self.accept_peer(steam_id);
            }
        }
        for &steam_id in previous.difference(&seen) {
            if steam_id == self.steam_id {
                continue;
            }
            self.links.remove(steam_id);
            self.close_peer(steam_id);
            if self.effective_mode == "tun" {
                self.vpn.remove_peer(steam_id);
            } else {
                self.peer_of.retain(|id, peer| {
                    if *peer != steam_id {
                        return true;
                    }
                    self.target_streams.remove(id);
                    self.tunnel.on_remote_disconnect(*id);
                    false
                });
            }
        }
    }

    fn become_host(&mut self) {
        self.is_host = true;
        self.host_steam_id = self.steam_id;
        self.clear_tunnel();
        self.last_error.clear();
        if self.effective_mode != "tun" {
            self.tunnel = TunnelCore::new(TunnelRole::Host);
        }
        self.apply_lobby_metadata();
        self.refresh_members();
        if self.effective_mode == "tcp" {
            self.start_listener();
        }
    }

    fn pump_room(&mut self, now: Instant) {
        if self.lobby_id == 0 {
            return;
        }
        if now.duration_since(self.last_room_check) < ROOM_CHECK_INTERVAL {
            return;
        }
        self.last_room_check = now;
        let lobby = self.lobby_id;
        // # Safety
        // matchmaking 接口有效; 返回 0 说明大厅已失效.
        let owner = unsafe { (self.api.get_lobby_owner)(self.matchmaking_ptr(), lobby) };
        if owner == 0 {
            self.reset_room_failed("房间已关闭或房主已离开");
            return;
        }
        if owner != self.host_steam_id {
            if owner == self.steam_id {
                self.become_host();
                return;
            }
            let previous = self.host_steam_id;
            self.host_steam_id = owner;
            self.is_host = false;
            if self.effective_mode != "tun" {
                self.clear_tunnel();
                self.tunnel = TunnelCore::new(TunnelRole::Client);
                self.start_listener();
                if self.lobby_id == 0 {
                    return;
                }
            }
            self.accept_peer(owner);
            if previous != 0 {
                self.close_peer(previous);
            }
        }
        // 复用每秒房间检查. 大厅回调触发的成员刷新只取缓存.
        let messages = self.messages_ptr();
        self.links
            .refresh(|peer| self.api.session_link(messages, peer));
        self.refresh_members();
    }

    fn handle_api_call_completed(&mut self, async_call: u64) {
        match self.requests.take_room(async_call) {
            Some((PendingRoom::Create(request), kind)) => {
                self.finish_create(async_call, request, kind)
            }
            Some((PendingRoom::Join { lobby_id, .. }, kind)) => {
                self.finish_join(async_call, lobby_id, kind)
            }
            None => {
                if self
                    .requests
                    .search
                    .as_ref()
                    .is_some_and(|s| s.id == async_call)
                {
                    self.requests.search = None;
                    self.finish_search(async_call);
                }
            }
        }
    }

    fn finish_create(&mut self, async_call: u64, mut request: PendingCreate, kind: ReplyKind) {
        let mut result = LobbyCreated::default();
        let mut io_failure: u8 = 0;
        // # Safety
        // async_call 是自己发起的 CreateLobby 句柄; 结果结构按 SDK 布局写入.
        let ok = unsafe {
            (self.api.manual_dispatch_get_result)(
                self.pipe,
                async_call,
                (&mut result as *mut LobbyCreated).cast(),
                LOBBY_CREATED_SIZE as i32,
                CALLBACK_LOBBY_CREATED,
                &mut io_failure,
            )
        };
        let success = ok != 0 && io_failure == 0 && result.result == 1 && result.lobby_id != 0;
        if kind == ReplyKind::Retired {
            if success {
                self.leave_late_lobby(result.lobby_id);
            }
        } else if success {
            self.enter_room(result.lobby_id, true);
        } else if request.retry(Instant::now(), ok, io_failure, result.result) {
            self.requests.room = Some(PendingRoom::Create(request));
            self.phase = RoomPhase::Reconnecting;
        } else {
            let reason = if ok != 0 && io_failure == 0 && result.result == NO_CONNECTION {
                request.offline_error()
            } else {
                format!(
                    "Steam 建房失败 (result={} io_failure={io_failure})",
                    result.result
                )
            };
            self.reset_room_failed(&reason);
        }
    }

    fn finish_join(&mut self, async_call: u64, lobby_id: u64, kind: ReplyKind) {
        let mut enter = LobbyEnter::default();
        let mut io_failure: u8 = 0;
        // # Safety
        // async_call 是自己发起的 JoinLobby 句柄; 结果结构按 SDK 布局写入.
        let ok = unsafe {
            (self.api.manual_dispatch_get_result)(
                self.pipe,
                async_call,
                (&mut enter as *mut LobbyEnter).cast(),
                LOBBY_ENTER_SIZE as i32,
                CALLBACK_LOBBY_ENTER,
                &mut io_failure,
            )
        };
        let success = ok != 0 && io_failure == 0 && enter.chat_room_enter_response == 1;
        if success && (kind == ReplyKind::Retired || enter.lobby_id != lobby_id) {
            self.leave_late_lobby(enter.lobby_id);
        }
        if kind == ReplyKind::Retired {
            return;
        }
        if !success {
            self.reset_room_failed(&format!(
                "加入大厅失败: response={} io_failure={io_failure}",
                enter.chat_room_enter_response
            ));
        } else if enter.lobby_id != lobby_id {
            self.reset_room_failed("加入大厅失败, 返回的房间号与请求不符");
        } else {
            self.requests.confirm_join();
            self.enter_room(lobby_id, false);
        }
    }

    fn leave_late_lobby(&mut self, lobby_id: u64) {
        if self.requests.should_leave_late(lobby_id, self.lobby_id) {
            // # Safety
            // 仅退出本运行时已取消且回调确认成功的大厅.
            unsafe { (self.api.leave_lobby)(self.matchmaking_ptr(), lobby_id) };
        }
    }

    fn can_report_search_error(&self) -> bool {
        self.lobby_id == 0 && self.requests.room.is_none() && self.last_error.is_empty()
    }

    fn finish_search(&mut self, async_call: u64) {
        let mut result = LobbyMatchList::default();
        let mut io_failure: u8 = 0;
        // # Safety
        // async_call 是自己发起的 RequestLobbyList 句柄; 结果结构按 SDK 布局写入.
        let ok = unsafe {
            (self.api.manual_dispatch_get_result)(
                self.pipe,
                async_call,
                (&mut result as *mut LobbyMatchList).cast(),
                LOBBY_MATCH_LIST_SIZE as i32,
                CALLBACK_LOBBY_MATCH_LIST,
                &mut io_failure,
            )
        };
        if ok == 0 || io_failure != 0 {
            if self.can_report_search_error() {
                self.last_error = format!("搜索房间失败: ok={ok} io_failure={io_failure}");
            }
            return;
        }
        let count = result.lobbies_matching.min(LOBBY_LIST_MAX as u32);
        self.last_lobby_matches = result.lobbies_matching;
        // 搜索和资料更新回调负责刷新缓存, 快照轮询不再逐条查询 Steam.
        let mut lobbies = Vec::with_capacity(count as usize);
        for index in 0..count as i32 {
            // # Safety
            // matchmaking 接口有效; index 在结果数量范围内.
            let lobby = unsafe { (self.api.get_lobby_by_index)(self.matchmaking_ptr(), index) };
            if lobby != 0 {
                // # Safety
                // matchmaking 接口有效.
                unsafe { (self.api.request_lobby_data)(self.matchmaking_ptr(), lobby) };
                lobbies.push(self.lobby_info(lobby));
            }
        }
        self.lobbies = lobbies;
    }

    fn on_chat_msg(&mut self, lobby_id: u64, chat_id: u32) {
        if lobby_id == 0 || lobby_id != self.lobby_id {
            return;
        }
        let mut sender: u64 = 0;
        let mut entry_type: i32 = 0;
        let mut buf = [0u8; 2048];
        // # Safety
        // matchmaking 接口有效; 输出缓冲在本栈帧内.
        let read = unsafe {
            (self.api.get_lobby_chat_entry)(
                self.matchmaking_ptr(),
                lobby_id,
                chat_id as i32,
                &mut sender,
                buf.as_mut_ptr().cast(),
                (buf.len() - 1) as i32,
                &mut entry_type,
            )
        };
        if read <= 0 || entry_type != CHAT_ENTRY_TYPE_CHAT {
            return;
        }
        let len = (read as usize).min(buf.len());
        let text = String::from_utf8_lossy(&buf[..len]);
        let text = text.trim_end_matches('\0');
        if text.is_empty() || text.starts_with("PING|") {
            return;
        }
        let sender_name = if sender == self.steam_id {
            display_name(&self.persona, sender)
        } else {
            display_name(&self.api.persona_for(sender), sender)
        };
        self.chat.push(ConnectChatEntry {
            sender_id: sender,
            sender_name,
            text: text.to_owned(),
        });
        if self.chat.len() > CHAT_MAX_ENTRIES {
            let overflow = self.chat.len() - CHAT_MAX_ENTRIES;
            self.chat.drain(..overflow);
        }
    }

    fn next_connection_id(&mut self) -> Option<ConnectionId> {
        const ALPHABET: &[u8; 62] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        for _ in 0..16 {
            self.id_counter = self.id_counter.wrapping_add(1);
            let mut x = self.id_counter
                ^ unix_ms().wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ self.steam_id.rotate_left(17);
            x ^= x >> 33;
            x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
            x ^= x >> 33;
            let mut buf = [0u8; 6];
            for slot in &mut buf {
                x ^= x >> 12;
                x = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
                *slot = ALPHABET[(x % ALPHABET.len() as u64) as usize];
            }
            let Ok(text) = std::str::from_utf8(&buf) else {
                continue;
            };
            let Ok(id) = ConnectionId::parse(text) else {
                continue;
            };
            if !self.local_streams.contains_key(&id) && !self.target_streams.contains_key(&id) {
                return Some(id);
            }
        }
        None
    }

    fn on_local_accepted(&mut self, stream: TcpStream) {
        match self.tunnel.role() {
            Some(TunnelRole::Host) => {
                let addr = SocketAddr::from((LOOPBACK, self.config.local_port));
                if let Ok(target) = TcpStream::connect_timeout(&addr, TARGET_CONNECT_TIMEOUT) {
                    let id = self.next_pipe_id;
                    self.next_pipe_id = self.next_pipe_id.wrapping_add(1).max(1);
                    self.pipes.insert(
                        id,
                        LocalPipe {
                            local: StreamSlot::new(stream),
                            target: StreamSlot::new(target),
                        },
                    );
                }
            }
            Some(TunnelRole::Client) => {
                if let Some(id) = self.next_connection_id() {
                    self.tunnel.on_local_connected(id);
                    self.local_streams.insert(id, StreamSlot::new(stream));
                }
            }
            None => {}
        }
    }

    fn pump_listener(&mut self) {
        let mut accepted = Vec::new();
        if let Some(listener) = self.listener.as_ref() {
            for _ in 0..MAX_ACCEPT_PER_PUMP {
                match listener.accept() {
                    Ok((stream, _)) => accepted.push(stream),
                    Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }
        for stream in accepted {
            self.on_local_accepted(stream);
        }
    }

    fn pump_messages(&mut self, now_ms: u64) {
        if self.messages == 0 {
            return;
        }
        let mut received: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut batch: [*mut NetMessageHead; RECV_BATCH] = [std::ptr::null_mut(); RECV_BATCH];
        let messages = self.messages_ptr();
        let mut total = 0usize;
        loop {
            // # Safety
            // messages 接口有效; batch 为本栈数组; SDK 最多写入 RECV_BATCH 个消息指针.
            let count = unsafe {
                (self.api.receive_messages)(
                    messages,
                    NETWORKING_CHANNEL,
                    batch.as_mut_ptr(),
                    RECV_BATCH as i32,
                )
            };
            if count <= 0 {
                break;
            }
            let count = count as usize;
            for slot in batch.iter_mut().take(count) {
                let msg = *slot;
                *slot = std::ptr::null_mut();
                if msg.is_null() {
                    continue;
                }
                // # Safety
                // SDK 返回的消息指针在 Release 前有效; 只读前缀字段并立即拷贝数据.
                let (sender, payload) = unsafe {
                    let head = &*msg;
                    let size = head.size.max(0) as usize;
                    let payload = if head.data.is_null() || size == 0 {
                        Vec::new()
                    } else {
                        std::slice::from_raw_parts(head.data as *const u8, size).to_vec()
                    };
                    let sender = (self.api.identity_get_steam_id)(&head.identity);
                    (self.api.release_message)(msg);
                    (sender, payload)
                };
                if !payload.is_empty() {
                    received.push((sender, payload));
                }
            }
            total += count;
            if count < RECV_BATCH || total >= MAX_RECV_PER_PUMP {
                break;
            }
        }
        for (sender, payload) in received {
            self.handle_p2p_message(sender, &payload, now_ms);
        }
    }

    fn handle_p2p_message(&mut self, sender: u64, data: &[u8], now_ms: u64) {
        if data.is_empty() || self.lobby_id == 0 {
            return;
        }
        let Some(member) = room_peer(&self.members, self.steam_id, sender) else {
            return;
        };
        if self.effective_mode == "tun" {
            if !self.vpn.is_started() {
                return;
            }
            let actions = self.vpn.on_message(sender, &member.name, data, now_ms);
            self.apply_vpn_actions(actions);
            return;
        }
        let Ok(frame) = decode_frame(data) else {
            return;
        };
        match self.tunnel.role() {
            Some(TunnelRole::Host) => match self.peer_of.get(&frame.id) {
                Some(peer) if *peer != sender => return,
                Some(_) => {}
                None => {
                    self.peer_of.insert(frame.id, sender);
                }
            },
            Some(TunnelRole::Client) => {
                if self.host_steam_id != 0 && sender != self.host_steam_id {
                    return;
                }
            }
            None => return,
        }
        let id = frame.id;
        let actions = self.tunnel.on_remote_frame(frame, now_ms);
        self.apply_tunnel_actions(actions, now_ms);
        // 目标连接同步建立. 失败或关闭后, 先把断开帧发给原成员再释放归属.
        if self.is_host && !self.tunnel.is_target(&id) {
            self.peer_of.remove(&id);
        }
    }

    fn apply_tunnel_actions(&mut self, initial: Vec<TunnelAction>, now_ms: u64) {
        let mut queue = VecDeque::from(initial);
        while let Some(action) = queue.pop_front() {
            match action {
                TunnelAction::SendFrame(frame) => {
                    let dest = match self.tunnel.role() {
                        Some(TunnelRole::Client) => self.host_steam_id,
                        Some(TunnelRole::Host) => decode_frame(&frame)
                            .ok()
                            .and_then(|parsed| self.peer_of.get(&parsed.id).copied())
                            .unwrap_or(0),
                        None => 0,
                    };
                    self.send_p2p_flags(dest, &frame, SEND_FLAGS);
                }
                TunnelAction::OpenTarget { id } => {
                    let addr = SocketAddr::from((LOOPBACK, self.config.local_port));
                    match TcpStream::connect_timeout(&addr, TARGET_CONNECT_TIMEOUT) {
                        Ok(stream) => {
                            self.target_streams.insert(id, StreamSlot::new(stream));
                            queue.extend(self.tunnel.on_target_connected(id));
                        }
                        Err(_) => {
                            queue.extend(self.tunnel.on_target_connect_failed(id, now_ms));
                        }
                    }
                }
                TunnelAction::DeliverLocal { id, data } => {
                    let failed = {
                        let map = if self.tunnel.role() == Some(TunnelRole::Host) {
                            &mut self.target_streams
                        } else {
                            &mut self.local_streams
                        };
                        match map.get_mut(&id) {
                            Some(slot) => !slot.enqueue(&data) || !slot.flush(),
                            None => false,
                        }
                    };
                    if failed {
                        if self.tunnel.role() == Some(TunnelRole::Host) {
                            self.target_streams.remove(&id);
                            queue.extend(self.tunnel.on_target_closed(id));
                        } else {
                            self.local_streams.remove(&id);
                            queue.extend(self.tunnel.on_local_closed(id));
                        }
                    }
                }
                TunnelAction::CloseLocal { id } => {
                    self.local_streams.remove(&id);
                }
                TunnelAction::CloseTarget { id } => {
                    self.target_streams.remove(&id);
                    self.peer_of.remove(&id);
                }
            }
        }
    }

    fn pump_streams(&mut self, now_ms: u64) {
        let mut buf = [0u8; LOCAL_READ_BYTES];

        if self.tunnel.role() == Some(TunnelRole::Client) {
            let ids: Vec<ConnectionId> = self.local_streams.keys().copied().collect();
            for id in ids {
                let mut actions = Vec::new();
                let mut closed = false;
                if let Some(slot) = self.local_streams.get_mut(&id) {
                    for _ in 0..4 {
                        match slot.read(&mut buf) {
                            ReadState::Data(n) => {
                                actions.extend(self.tunnel.on_local_data(id, &buf[..n]));
                            }
                            ReadState::Empty => break,
                            ReadState::Closed => {
                                closed = true;
                                break;
                            }
                        }
                    }
                    if !slot.flush() {
                        closed = true;
                    }
                }
                if closed && self.local_streams.remove(&id).is_some() {
                    actions.extend(self.tunnel.on_local_closed(id));
                }
                if !actions.is_empty() {
                    self.apply_tunnel_actions(actions, now_ms);
                }
            }
        }

        if self.tunnel.role() == Some(TunnelRole::Host) {
            let ids: Vec<ConnectionId> = self.target_streams.keys().copied().collect();
            for id in ids {
                let mut actions = Vec::new();
                let mut closed = false;
                if let Some(slot) = self.target_streams.get_mut(&id) {
                    for _ in 0..4 {
                        match slot.read(&mut buf) {
                            ReadState::Data(n) => {
                                actions.extend(self.tunnel.on_target_data(id, &buf[..n]));
                            }
                            ReadState::Empty => break,
                            ReadState::Closed => {
                                closed = true;
                                break;
                            }
                        }
                    }
                    if !slot.flush() {
                        closed = true;
                    }
                }
                if closed {
                    self.target_streams.remove(&id);
                    actions.extend(self.tunnel.on_target_closed(id));
                }
                if !actions.is_empty() {
                    self.apply_tunnel_actions(actions, now_ms);
                }
                if closed {
                    self.peer_of.remove(&id);
                }
            }
        }

        self.pipes.retain(|_, pipe| pump_pipe(pipe, &mut buf));
    }
}

fn room_peer(members: &[ConnectMemberInfo], local: u64, sender: u64) -> Option<&ConnectMemberInfo> {
    if sender == 0 || sender == local {
        return None;
    }
    members.iter().find(|member| member.steam_id == sender)
}

fn validate_tcp_ports(config: &ConnectConfig) -> Result<(), String> {
    if config.bind_port == 0 || config.local_port == 0 {
        return Err("TCP 端口必须在 1 到 65535 之间".into());
    }
    if config.bind_port == config.local_port {
        return Err("房间端口和房主游戏端口不能相同".into());
    }
    Ok(())
}

fn room_listener(mode: &str, config: &ConnectConfig) -> Result<Option<TcpListener>, String> {
    if mode != "tcp" {
        return Ok(None);
    }
    validate_tcp_ports(config)?;
    let addr = SocketAddr::from((LOOPBACK, config.bind_port));
    let listener = TcpListener::bind(addr).map_err(|err| format!("监听 {addr} 失败: {err}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|err| format!("设置非阻塞监听失败: {err}"))?;
    Ok(Some(listener))
}

fn pump_pipe(pipe: &mut LocalPipe, buf: &mut [u8]) -> bool {
    let mut alive = true;
    for _ in 0..4 {
        match pipe.local.read(buf) {
            ReadState::Data(n) => {
                if !pipe.target.enqueue(&buf[..n]) {
                    alive = false;
                    break;
                }
            }
            ReadState::Empty => break,
            ReadState::Closed => {
                alive = false;
                break;
            }
        }
    }
    if alive {
        for _ in 0..4 {
            match pipe.target.read(buf) {
                ReadState::Data(n) => {
                    if !pipe.local.enqueue(&buf[..n]) {
                        alive = false;
                        break;
                    }
                }
                ReadState::Empty => break,
                ReadState::Closed => {
                    alive = false;
                    break;
                }
            }
        }
    }
    alive && pipe.local.flush() && pipe.target.flush()
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn display_name(name: &str, steam_id: u64) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "[unknown]" {
        format!("玩家 {:08x}", (steam_id & 0xFFFF_FFFF) as u32)
    } else {
        trimmed.to_owned()
    }
}

pub fn connect_shutdown() {
    if proxy::is_configured() {
        proxy::shutdown();
        return;
    }
    stop_connect();
}

fn stop_connect() {
    if !CONNECT_ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    if let Ok(mut guard) = CONNECT_RUNTIME.lock() {
        if let Some(mut rt) = guard.take() {
            rt.reset_to_idle();
            // # Safety
            // 与 init 配对的关闭调用.
            unsafe { (rt.api.shutdown)() };
        }
    }
    CONNECT_LOBBY_ID.store(0, Ordering::Release);
    CONNECT_STEAM_ID.store(0, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_sets_rate_before_increasing_queue_capacity() {
        let mut values = Vec::new();
        tune_network(|key, value| {
            values.push((key, value));
            true
        });
        assert_eq!(
            values,
            [
                (11, 2_097_152),
                (10, 2_097_152),
                (9, 2_097_152),
                (47, 2_097_152),
                (48, 2048),
            ]
        );
    }

    #[test]
    fn rejected_rate_does_not_expand_send_queue() {
        for rejected in [11, 10] {
            let mut keys = Vec::new();
            tune_network(|key, _| {
                keys.push(key);
                key != rejected
            });
            assert!(!keys.contains(&9));
            assert_eq!(keys.contains(&10), rejected != 11);
            assert!(keys.ends_with(&[47, 48]));
        }
    }

    #[test]
    fn polling_reuses_unchanged_lists_even_when_other_fields_change() {
        let mut view = ConnectView::default();
        let members = [ConnectMemberInfo {
            steam_id: 7,
            name: "甲".into(),
            link: None,
        }];
        let lobbies = [ConnectLobbyInfo {
            id: 42,
            name: "测试房".into(),
            ..Default::default()
        }];
        let mut chat = [ConnectChatEntry {
            text: "早上好".into(),
            ..Default::default()
        }];
        let poll = |view: &mut ConnectView, searching, chat: &[ConnectChatEntry]| {
            let next = ConnectView {
                searching,
                ..Default::default()
            };
            update_view(view, next, &members, &lobbies, chat)
        };
        assert!(poll(&mut view, false, &chat));
        let name = view.lobbies[0].name.as_ptr();
        assert!(!poll(&mut view, false, &chat));
        assert!(poll(&mut view, true, &chat));
        chat[0].text = "晚安".into();
        assert!(poll(&mut view, true, &chat));
        assert_eq!(view.chat, chat);
        assert_eq!(view.members, members);
        assert_eq!(view.lobbies[0].name.as_ptr(), name);
        assert!(!poll(&mut view, true, &chat));
        assert!(poll(&mut view, true, &[]));
        assert!(view.chat.is_empty());
    }

    #[test]
    fn only_current_remote_members_are_room_peers() {
        let mut members = vec![
            ConnectMemberInfo {
                steam_id: 1,
                name: "local".into(),
                link: None,
            },
            ConnectMemberInfo {
                steam_id: 2,
                name: "guest".into(),
                link: None,
            },
        ];
        assert_eq!(room_peer(&members, 1, 2).unwrap().name, "guest");
        assert!(room_peer(&members, 1, 1).is_none());
        members.pop();
        assert!(room_peer(&members, 1, 2).is_none());
    }

    #[test]
    fn listener_follows_room_mode_even_if_preference_is_tun() {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = socket.local_addr().unwrap();
        let config = ConnectConfig {
            mode: "tun".into(),
            bind_port: addr.port(),
            local_port: 1,
            ..Default::default()
        };
        assert!(room_listener("tun", &config).unwrap().is_none());
        assert!(room_listener("tcp", &config).is_err());
        drop(socket);
        let listener = room_listener("tcp", &config).unwrap().unwrap();
        assert_eq!(listener.local_addr().unwrap(), addr);
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn tcp_refuses_to_forward_to_its_own_listener() {
        let config = ConnectConfig {
            local_port: 8888,
            ..Default::default()
        };
        assert!(room_listener("tcp", &config)
            .unwrap_err()
            .contains("不能相同"));
        assert!(room_listener("tun", &config).unwrap().is_none());
    }

    #[test]
    fn default_config_is_off() {
        let config = ConnectConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.bind_port, 8888);
        assert_eq!(config.local_port, 25565);
    }

    #[test]
    fn configure_then_disable_keeps_status_disabled() {
        configure_connect(ConnectConfig {
            enabled: false,
            ..Default::default()
        });
        assert_eq!(connect_status(), ConnectStatus::Disabled);
    }

    #[test]
    fn display_name_falls_back_for_unknown() {
        assert_eq!(display_name("Alice", 7), "Alice");
        assert_eq!(display_name("  ", 7), "玩家 00000007");
        assert_eq!(
            display_name("[unknown]", 0x110000100000001),
            "玩家 00000001"
        );
    }

    fn write_pumped(stream: &mut TcpStream, data: &[u8], pipe: &mut LocalPipe) {
        let mut sent = 0;
        for _ in 0..1000 {
            while sent < data.len() {
                match stream.write(&data[sent..]) {
                    Ok(0) => panic!("closed"),
                    Ok(n) => sent += n,
                    Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                    Err(err) => panic!("{err}"),
                }
            }
            if sent == data.len() {
                return;
            }
            assert!(pump_pipe(pipe, &mut [0u8; 1024]));
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("write timeout");
    }

    fn read_pumped(stream: &mut TcpStream, want: usize, pipe: &mut LocalPipe) -> Vec<u8> {
        let mut out = vec![0u8; want];
        let mut got = 0;
        for _ in 0..1000 {
            while got < want {
                match stream.read(&mut out[got..]) {
                    Ok(0) => panic!("closed"),
                    Ok(n) => got += n,
                    Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                    Err(err) => panic!("{err}"),
                }
            }
            if got == want {
                return out;
            }
            assert!(pump_pipe(pipe, &mut [0u8; 1024]));
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("read timeout");
    }

    #[test]
    fn pump_pipe_bridges_bytes_both_ways() {
        let left_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let left_addr = left_listener.local_addr().unwrap();
        let mut left = TcpStream::connect(left_addr).unwrap();
        let (left_inner, _) = left_listener.accept().unwrap();

        let right_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let right_addr = right_listener.local_addr().unwrap();
        let mut right = TcpStream::connect(right_addr).unwrap();
        let (right_inner, _) = right_listener.accept().unwrap();

        left.set_nonblocking(true).unwrap();
        right.set_nonblocking(true).unwrap();
        let mut pipe = LocalPipe {
            local: StreamSlot::new(left_inner),
            target: StreamSlot::new(right_inner),
        };

        write_pumped(&mut left, b"ping", &mut pipe);
        assert_eq!(read_pumped(&mut right, 4, &mut pipe), b"ping");
        write_pumped(&mut right, b"pong", &mut pipe);
        assert_eq!(read_pumped(&mut left, 4, &mut pipe), b"pong");
    }
}
