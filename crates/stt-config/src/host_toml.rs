//! 宿主级 `steamtools.toml` 结构.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{ConfigError, Result};
use crate::intent::{valid_connect_room_name, CONNECT_MODES, MAX_CONNECT_ROOM_NAME};
use crate::tools::{default_tool_enabled_map, ToolId};

pub const HOST_TOML_NAME: &str = "steamtools.toml";
pub const LEGACY_TOML_NAME: &str = "opensteamtool.toml";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostConfig {
    #[serde(default)]
    pub log: LogSection,
    #[serde(default)]
    pub catalog: CatalogSection,
    #[serde(default)]
    pub manifest: ManifestSection,
    #[serde(default)]
    pub pattern: PatternSection,
    #[serde(default)]
    pub store_accel: StoreAccelSection,
    #[serde(default)]
    pub update: UpdateSection,
    #[serde(default)]
    pub ticket: TicketSection,
    /// 好友可见性: `display = "none"` 关闭在线修复名称广播改写.
    #[serde(default)]
    pub presence: PresenceSection,
    /// 家庭共享同时玩: 出站上报里摘掉指定 AppID.
    #[serde(default)]
    pub family_share: FamilyShareSection,
    /// 成就与统计.
    #[serde(default)]
    pub stats: StatsSection,
    /// 云存档重定向 (本地仓库或 Steam 760 云存储).
    #[serde(default)]
    pub cloud: CloudSection,
    /// 游戏进程库注入.
    #[serde(default)]
    pub inject: InjectSection,
    /// 内置联机组网.
    #[serde(default)]
    pub connect: ConnectSection,
    /// 工具 id 对应是否启用, 缺省走工具默认值.
    #[serde(default)]
    pub tools: ToolsSection,
}

/// 好友播报设置.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceSection {
    #[serde(default = "default_presence_display")]
    pub display: String,
}

impl Default for PresenceSection {
    fn default() -> Self {
        Self {
            display: default_presence_display(),
        }
    }
}

fn default_presence_display() -> String {
    "spacewar".into()
}

/// 家庭共享同时玩设置.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FamilyShareSection {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub appids: Vec<u32>,
}

/// 成就与统计设置.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsSection {
    /// 是否允许从外部 stats API 解析成就 SteamID. 默认开.
    #[serde(default = "default_stats_enable_api")]
    pub enable_api: bool,
}

impl Default for StatsSection {
    fn default() -> Self {
        Self {
            enable_api: default_stats_enable_api(),
        }
    }
}

fn default_stats_enable_api() -> bool {
    true
}

/// 云存档重定向设置.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudSection {
    /// 是否接管规则内 app 的云存档; 默认开.
    #[serde(default = "default_cloud_enabled")]
    pub enabled: bool,
    /// 后端: `local` 本地仓库 + 回环 HTTP, `steam760` 走 760 云存储.
    #[serde(default = "default_cloud_mode")]
    pub mode: String,
    /// 本地仓库根目录; 空则用 Steam 根目录下 `steamtools/cloud`.
    #[serde(default)]
    pub root: String,
}

impl Default for CloudSection {
    fn default() -> Self {
        Self {
            enabled: default_cloud_enabled(),
            mode: default_cloud_mode(),
            root: String::new(),
        }
    }
}

fn default_cloud_enabled() -> bool {
    true
}

fn default_cloud_mode() -> String {
    "steam760".into()
}

impl CloudSection {
    /// 归一化后端名; 兼容旧值 `native` -> local, `external` -> steam760.
    pub fn normalized_mode(&self) -> &'static str {
        match self.mode.trim().to_ascii_lowercase().as_str() {
            "steam760" | "external" => "steam760",
            _ => "local",
        }
    }

    pub fn validate(&self) -> Result<()> {
        let mode = self.mode.trim().to_ascii_lowercase();
        if !matches!(mode.as_str(), "local" | "native" | "steam760" | "external") {
            return Err(ConfigError::Invalid(
                "cloud.mode must be local or steam760".into(),
            ));
        }
        if !self.root.trim().is_empty() {
            validate_library_path("cloud.root", &self.root)?;
        }
        Ok(())
    }
}

/// 游戏进程库注入设置.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectSection {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub library_x64: String,
    #[serde(default)]
    pub library_x86: String,
}

impl InjectSection {
    pub fn validate(&self) -> Result<()> {
        if !self.library_x64.trim().is_empty() {
            validate_library_path("inject.library_x64", &self.library_x64)?;
        }
        if !self.library_x86.trim().is_empty() {
            validate_library_path("inject.library_x86", &self.library_x86)?;
        }
        if self.enabled && self.library_x64.trim().is_empty() && self.library_x86.trim().is_empty()
        {
            return Err(ConfigError::Invalid(
                "inject.enabled requires library_x64 or library_x86".into(),
            ));
        }
        Ok(())
    }
}

/// 内置联机组网设置; 开关走工具 id `connect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectSection {
    /// `tcp` 只转发单端口, `tun` 走虚拟网卡.
    #[serde(default = "default_connect_mode")]
    pub mode: String,
    /// 本机监听端口 (只绑定回环).
    #[serde(default = "default_connect_bind_port")]
    pub bind_port: u16,
    /// 房主侧转发到的本机端口.
    #[serde(default = "default_connect_local_port")]
    pub local_port: u16,
    /// 房间名.
    #[serde(default = "default_connect_room_name")]
    pub room_name: String,
    /// 是否公开到大厅列表.
    #[serde(default = "default_connect_publish")]
    pub publish: bool,
    /// 访客侧目标端口 (tcp 模式).
    #[serde(default = "default_connect_remote_port")]
    pub remote_port: u16,
}

fn default_connect_mode() -> String {
    "tcp".into()
}

fn default_connect_bind_port() -> u16 {
    8888
}

fn default_connect_local_port() -> u16 {
    25565
}

fn default_connect_room_name() -> String {
    "ConnectTool 房间".into()
}

fn default_connect_publish() -> bool {
    true
}

fn default_connect_remote_port() -> u16 {
    25565
}

impl Default for ConnectSection {
    fn default() -> Self {
        Self {
            mode: default_connect_mode(),
            bind_port: default_connect_bind_port(),
            local_port: default_connect_local_port(),
            room_name: default_connect_room_name(),
            publish: default_connect_publish(),
            remote_port: default_connect_remote_port(),
        }
    }
}

impl ConnectSection {
    pub fn validate(&self) -> Result<()> {
        if !CONNECT_MODES.contains(&self.mode.trim()) {
            return Err(ConfigError::Invalid(
                "connect.mode must be tcp or tun".into(),
            ));
        }
        if self.bind_port == 0 || self.local_port == 0 || self.remote_port == 0 {
            return Err(ConfigError::Invalid("connect ports must not be 0".into()));
        }
        if !valid_connect_room_name(self.room_name.trim()) {
            return Err(ConfigError::Invalid(format!(
                "connect.room_name must be 1..={MAX_CONNECT_ROOM_NAME} UTF-8 bytes without NUL or line breaks"
            )));
        }
        Ok(())
    }
}

fn validate_library_path(field: &str, path: &str) -> Result<()> {
    let path = path.trim();
    if path.is_empty() || path.len() > MAX_PATH_LEN {
        return Err(ConfigError::Invalid(format!(
            "{field} must be non-empty and at most {MAX_PATH_LEN} bytes"
        )));
    }
    if path.contains(['\0', '\n', '\r']) {
        return Err(ConfigError::Invalid(format!(
            "{field} must not contain NUL, CR, or LF"
        )));
    }
    Ok(())
}

/// 票据 forge 配置.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketSection {
    /// IPC 票据 forge 模式: off / record / forge. 默认 forge.
    #[serde(default = "default_ticket_ipc_forge_mode")]
    pub ipc_forge_mode: String,
}

impl Default for TicketSection {
    fn default() -> Self {
        Self {
            ipc_forge_mode: default_ticket_ipc_forge_mode(),
        }
    }
}

fn default_ticket_ipc_forge_mode() -> String {
    "forge".to_owned()
}

/// 商店网页访问 helper 的受限网络配置.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreAccelSection {
    #[serde(default = "default_store_accel_listen_port")]
    pub listen_port: u16,
    /// 只能是字面 IP, 不能是主机名, 避免 helper 自身落回系统 DNS.
    #[serde(default = "default_store_accel_resolver")]
    pub resolver: String,
    #[serde(default = "default_store_accel_dns_timeout_ms")]
    pub dns_timeout_ms: u32,
    #[serde(default = "default_store_accel_connect_timeout_ms")]
    pub connect_timeout_ms: u32,
    #[serde(default = "default_store_accel_max_connections")]
    pub max_connections: usize,
    #[serde(default)]
    pub egress: StoreAccelEgress,
    /// `http_connect` 出口的固定 IPv4 地址和端口, 由用户自有中继提供.
    #[serde(default)]
    pub upstream: String,
    /// 可选的用户本机 Clash HTTP 代理, 只允许 loopback 地址; 本地候选失败后最多回退一次.
    #[serde(default)]
    pub clash_fallback: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreAccelEgress {
    /// 未配置出口时不启动 helper, 不能改系统 PAC.
    #[default]
    Disabled,
    /// 本机用受信 DNS 得到目标 IP 后直接连 Steam.
    DirectDns,
    /// 本地候选 IP 优选, 动态请求可回退到用户本机代理.
    LocalCdn,
    /// 连接用户提供的 HTTP CONNECT 中继, 由中继解析并出站.
    HttpConnect,
}

fn default_store_accel_listen_port() -> u16 {
    18_942
}

fn default_store_accel_resolver() -> String {
    "1.1.1.1:53".into()
}

fn default_store_accel_dns_timeout_ms() -> u32 {
    2_000
}

fn default_store_accel_connect_timeout_ms() -> u32 {
    5_000
}

fn default_store_accel_max_connections() -> usize {
    32
}

impl Default for StoreAccelSection {
    fn default() -> Self {
        Self {
            listen_port: default_store_accel_listen_port(),
            resolver: default_store_accel_resolver(),
            dns_timeout_ms: default_store_accel_dns_timeout_ms(),
            connect_timeout_ms: default_store_accel_connect_timeout_ms(),
            max_connections: default_store_accel_max_connections(),
            egress: StoreAccelEgress::Disabled,
            upstream: String::new(),
            clash_fallback: String::new(),
        }
    }
}

impl StoreAccelSection {
    pub fn validate(&self) -> Result<()> {
        const MAX_TIMEOUT_MS: u32 = 60_000;
        const MAX_CONNECTIONS: usize = 256;
        if self.listen_port == 0 {
            return Err(ConfigError::Invalid(
                "store_accel.listen_port must not be 0".into(),
            ));
        }
        let resolver = self
            .resolver
            .parse::<std::net::SocketAddrV4>()
            .map_err(|_| {
                ConfigError::Invalid(
                    "store_accel.resolver must be an IPv4 address with port".into(),
                )
            })?;
        if resolver.port() == 0 {
            return Err(ConfigError::Invalid(
                "store_accel.resolver port must not be 0".into(),
            ));
        }
        if [self.dns_timeout_ms, self.connect_timeout_ms]
            .into_iter()
            .any(|timeout| timeout == 0 || timeout > MAX_TIMEOUT_MS)
        {
            return Err(ConfigError::Invalid(
                "store_accel timeout must be within 1..=60000 ms".into(),
            ));
        }
        if self.max_connections == 0 || self.max_connections > MAX_CONNECTIONS {
            return Err(ConfigError::Invalid(format!(
                "store_accel.max_connections must be within 1..={MAX_CONNECTIONS}"
            )));
        }
        match self.egress {
            StoreAccelEgress::Disabled
            | StoreAccelEgress::DirectDns
            | StoreAccelEgress::LocalCdn
                if !self.upstream.is_empty() =>
            {
                return Err(ConfigError::Invalid(
                    "store_accel.upstream requires egress = http_connect".into(),
                ));
            }
            StoreAccelEgress::Disabled | StoreAccelEgress::DirectDns => {}
            StoreAccelEgress::LocalCdn => {}
            StoreAccelEgress::HttpConnect => {
                let upstream = self
                    .upstream
                    .parse::<std::net::SocketAddrV4>()
                    .map_err(|_| {
                        ConfigError::Invalid(
                            "store_accel.upstream must be an IPv4 address with port".into(),
                        )
                    })?;
                if upstream.port() == 0 {
                    return Err(ConfigError::Invalid(
                        "store_accel.upstream port must not be 0".into(),
                    ));
                }
            }
        }
        if !self.clash_fallback.is_empty() {
            let fallback = self
                .clash_fallback
                .parse::<std::net::SocketAddrV4>()
                .map_err(|_| {
                    ConfigError::Invalid(
                        "store_accel.clash_fallback must be a loopback IPv4 address and port"
                            .into(),
                    )
                })?;
            if !fallback.ip().is_loopback() || fallback.port() == 0 {
                return Err(ConfigError::Invalid(
                    "store_accel.clash_fallback must be a loopback IPv4 address and port".into(),
                ));
            }
            if self.egress != StoreAccelEgress::LocalCdn {
                return Err(ConfigError::Invalid(
                    "store_accel.clash_fallback requires egress = local_cdn".into(),
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSection {
    /// 是否在启动时检查并应用新版本. 默认开; 关掉后完全不做网络请求.
    #[serde(default = "default_update_enabled")]
    pub enabled: bool,
    /// 更新通道, 目前只有 stable.
    #[serde(default = "default_update_channel")]
    pub channel: String,
}

fn default_update_enabled() -> bool {
    true
}

fn default_update_channel() -> String {
    "stable".into()
}

impl Default for UpdateSection {
    fn default() -> Self {
        Self {
            enabled: default_update_enabled(),
            channel: default_update_channel(),
        }
    }
}

impl UpdateSection {
    pub fn validate(&self) -> Result<()> {
        if self.channel != "stable" {
            return Err(ConfigError::Invalid("update.channel must be stable".into()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogMode {
    /// 内置社区多源聚合, 开箱即用的默认入库源.
    #[default]
    Community,
    /// 不配置完整目录源, 入库操作明确失败.
    Disabled,
    /// 从 URL 模板拉取 SteamTools wire v1.
    CustomHttp,
    /// 从固定的 `config/lua/catalog.lua` 调用 SteamTools wire v1 扩展.
    Lua,
    /// 仅用于显式开发模式的确定性假数据.
    Mock,
}

impl CatalogMode {
    pub const ALL: [Self; 5] = [
        Self::Disabled,
        Self::CustomHttp,
        Self::Lua,
        Self::Community,
        Self::Mock,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::CustomHttp => "custom_http",
            Self::Lua => "lua",
            Self::Community => "community",
            Self::Mock => "mock",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_str() == value)
    }
}

/// Catalog 配置, 和 manifest 源独立.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSection {
    #[serde(default)]
    pub mode: CatalogMode,
    #[serde(default)]
    pub url_template: String,
    #[serde(default = "default_timeout_5s")]
    pub timeout_resolve_ms: u32,
    #[serde(default = "default_timeout_5s")]
    pub timeout_connect_ms: u32,
    #[serde(default = "default_timeout_10s")]
    pub timeout_send_ms: u32,
    #[serde(default = "default_timeout_10s")]
    pub timeout_recv_ms: u32,
    #[serde(default = "default_catalog_response_limit")]
    pub max_response_bytes: usize,
    /// 入库后自动添加 DLC, 默认开.
    #[serde(default = "default_auto_dlc")]
    pub auto_dlc: bool,
    #[serde(default = "default_max_dlc")]
    pub max_dlc: u32,
    /// DLC 扩展总预算 (含列表兜底 HTTP), 毫秒.
    #[serde(default = "default_dlc_timeout_ms")]
    pub dlc_timeout_ms: u32,
}

impl Default for CatalogSection {
    fn default() -> Self {
        Self {
            mode: CatalogMode::Community,
            url_template: String::new(),
            timeout_resolve_ms: default_timeout_5s(),
            timeout_connect_ms: default_timeout_5s(),
            timeout_send_ms: default_timeout_10s(),
            timeout_recv_ms: default_timeout_10s(),
            max_response_bytes: default_catalog_response_limit(),
            auto_dlc: default_auto_dlc(),
            max_dlc: default_max_dlc(),
            dlc_timeout_ms: default_dlc_timeout_ms(),
        }
    }
}

fn default_catalog_response_limit() -> usize {
    stt_catalog::CatalogLimits::default().max_wire_bytes
}

fn default_auto_dlc() -> bool {
    true
}

fn default_max_dlc() -> u32 {
    64
}

fn default_dlc_timeout_ms() -> u32 {
    15_000
}

impl CatalogSection {
    pub fn validate(&self) -> Result<()> {
        const MAX_TIMEOUT_MS: u32 = 60_000;
        let timeouts = [
            self.timeout_resolve_ms,
            self.timeout_connect_ms,
            self.timeout_send_ms,
            self.timeout_recv_ms,
            self.dlc_timeout_ms,
        ];
        if timeouts
            .into_iter()
            .any(|timeout| timeout == 0 || timeout > MAX_TIMEOUT_MS)
        {
            return Err(ConfigError::Invalid(
                "catalog timeout must be within 1..=60000 ms".into(),
            ));
        }
        let max_wire_bytes = stt_catalog::CatalogLimits::default().max_wire_bytes;
        if self.max_response_bytes == 0 || self.max_response_bytes > max_wire_bytes {
            return Err(ConfigError::Invalid(format!(
                "catalog.max_response_bytes must be within 1..={max_wire_bytes}"
            )));
        }
        let max_apps = stt_catalog::CatalogLimits::default().max_apps as u32;
        if self.max_dlc == 0 || self.max_dlc > max_apps {
            return Err(ConfigError::Invalid(format!(
                "catalog.max_dlc must be within 1..={max_apps}"
            )));
        }
        if self.mode == CatalogMode::CustomHttp {
            stt_catalog::validate_url_template(&self.url_template)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogSection {
    #[serde(default = "default_log_level")]
    pub level: String,
}

fn default_log_level() -> String {
    "debug".into()
}

impl Default for LogSection {
    fn default() -> Self {
        Self {
            level: default_log_level(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestSection {
    #[serde(default = "default_manifest_url")]
    pub url: String,
    #[serde(default = "default_manifest_failover")]
    pub failover: bool,
    #[serde(default = "default_timeout_5s")]
    pub timeout_resolve_ms: u32,
    #[serde(default = "default_timeout_5s")]
    pub timeout_connect_ms: u32,
    #[serde(default = "default_timeout_10s")]
    pub timeout_send_ms: u32,
    #[serde(default = "default_timeout_10s")]
    pub timeout_recv_ms: u32,
}

fn default_manifest_url() -> String {
    // 旧源已不可用, 用 manifestdex.
    "manifestdex".into()
}
fn default_manifest_failover() -> bool {
    true
}
fn default_timeout_5s() -> u32 {
    5000
}
fn default_timeout_10s() -> u32 {
    10000
}

impl Default for ManifestSection {
    fn default() -> Self {
        Self {
            url: default_manifest_url(),
            failover: default_manifest_failover(),
            timeout_resolve_ms: default_timeout_5s(),
            timeout_connect_ms: default_timeout_5s(),
            timeout_send_ms: default_timeout_10s(),
            timeout_recv_ms: default_timeout_10s(),
        }
    }
}

impl ManifestSection {
    pub fn validate(&self) -> Result<()> {
        const MAX_TIMEOUT_MS: u32 = 60_000;
        if !matches!(
            self.url.as_str(),
            "20770407" | "manifestdex" | "opensteamtool" | "steamrun" | "wudrm"
        ) {
            return Err(ConfigError::Invalid(
                "manifest.url must be 20770407, manifestdex, opensteamtool, steamrun, or wudrm"
                    .into(),
            ));
        }
        let timeouts = [
            self.timeout_resolve_ms,
            self.timeout_connect_ms,
            self.timeout_send_ms,
            self.timeout_recv_ms,
        ];
        if timeouts
            .into_iter()
            .any(|timeout| timeout == 0 || timeout > MAX_TIMEOUT_MS)
        {
            return Err(ConfigError::Invalid(
                "manifest timeout must be within 1..=60000 ms".into(),
            ));
        }
        Ok(())
    }
}

pub const DEFAULT_PATTERN_MIRRORS: &[&str] = &[
    "https://gh-proxy.com/https://raw.githubusercontent.com/SteamToolsProject/SteamTools-Patterns/main",
    "https://ghproxy.net/https://raw.githubusercontent.com/SteamToolsProject/SteamTools-Patterns/main",
];
pub const MAX_PATTERN_MIRRORS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternSection {
    /// 联网更新 pattern 缓存; 关闭后仍可使用内置资源和已有缓存.
    #[serde(default = "default_pattern_update_enabled")]
    pub update_enabled: bool,
    /// 两次更新检查的间隔, 小时.
    #[serde(default = "default_pattern_update_interval_hours")]
    pub update_interval_hours: u32,
    /// SteamTools-Patterns 仓库根的 HTTPS 镜像, 按顺序在官方源之后尝试.
    #[serde(default = "default_pattern_mirrors")]
    pub mirrors: Vec<String>,
}

fn default_pattern_update_enabled() -> bool {
    true
}

fn default_pattern_update_interval_hours() -> u32 {
    24
}

fn default_pattern_mirrors() -> Vec<String> {
    DEFAULT_PATTERN_MIRRORS
        .iter()
        .map(|mirror| (*mirror).to_owned())
        .collect()
}

impl Default for PatternSection {
    fn default() -> Self {
        Self {
            update_enabled: default_pattern_update_enabled(),
            update_interval_hours: default_pattern_update_interval_hours(),
            mirrors: default_pattern_mirrors(),
        }
    }
}

impl PatternSection {
    pub fn validate(&self) -> Result<()> {
        if self.update_interval_hours == 0 || self.update_interval_hours > 720 {
            return Err(ConfigError::Invalid(
                "pattern.update_interval_hours must be within 1..=720".into(),
            ));
        }
        if self.mirrors.len() > MAX_PATTERN_MIRRORS {
            return Err(ConfigError::Invalid(format!(
                "pattern.mirrors supports at most {MAX_PATTERN_MIRRORS} entries"
            )));
        }
        for mirror in &self.mirrors {
            let rest = mirror.strip_prefix("https://").unwrap_or("");
            let authority = rest.split('/').next().unwrap_or("");
            let valid_authority = !authority.is_empty()
                && !authority.starts_with(':')
                && !authority.contains('@')
                && !authority.contains('\\');
            let valid_url = mirror.len() <= 512
                && valid_authority
                && !mirror.chars().any(|c| c.is_whitespace() || c.is_control())
                && !mirror.contains(['?', '#']);
            if !valid_url {
                return Err(ConfigError::Invalid(format!(
                    "pattern.mirrors entry must be an HTTPS base URL without query or fragment: {mirror}"
                )));
            }
        }
        Ok(())
    }
}

/// 单条路径长度上限.
const MAX_PATH_LEN: usize = 260;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ToolsSection {
    #[serde(default)]
    pub enabled: HashMap<String, bool>,
}

impl HostConfig {
    pub fn parse_str(s: &str) -> Result<Self> {
        let mut config: Self = toml::from_str(s)?;
        config.connect.mode = config.connect.mode.trim().to_owned();
        config.connect.room_name = config.connect.room_name.trim().to_owned();
        for mirror in &mut config.pattern.mirrors {
            *mirror = mirror.trim().trim_end_matches('/').to_owned();
        }
        config.catalog.validate()?;
        config.manifest.validate()?;
        config.pattern.validate()?;
        config.store_accel.validate()?;
        config.update.validate()?;
        config.cloud.validate()?;
        config.inject.validate()?;
        config.connect.validate()?;
        Ok(config)
    }

    pub fn load_file(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse_str(&text)
    }

    /// 优先 `steamtools.toml`, 否则读旧的 `opensteamtool.toml`.
    pub fn resolve_path(steam_root: &Path) -> Option<PathBuf> {
        let primary = steam_root.join(HOST_TOML_NAME);
        if primary.is_file() {
            return Some(primary);
        }
        let legacy = steam_root.join(LEGACY_TOML_NAME);
        if legacy.is_file() {
            return Some(legacy);
        }
        None
    }

    pub fn load_from_steam_root(steam_root: &Path) -> Result<Self> {
        match Self::resolve_path(steam_root) {
            Some(p) => Self::load_file(&p),
            None => Ok(Self::default()),
        }
    }

    pub fn is_tool_enabled(&self, id: ToolId) -> bool {
        self.tools
            .enabled
            .get(id.as_str())
            .copied()
            .unwrap_or_else(|| id.default_enabled())
    }

    /// 合并已知工具默认开关 (给 UI / 导出用).
    pub fn effective_tool_map(&self) -> HashMap<String, bool> {
        let mut map = default_tool_enabled_map();
        for (k, v) in &self.tools.enabled {
            map.insert(k.clone(), *v);
        }
        map
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_minimal_defaults() {
        let c = HostConfig::parse_str("").unwrap();
        assert_eq!(c.log.level, "debug");
        assert_eq!(c.catalog.mode, CatalogMode::Community);
        assert_eq!(c.manifest.url, "manifestdex");
        assert!(c.manifest.failover);
        assert!(c.pattern.update_enabled);
        assert_eq!(c.pattern.update_interval_hours, 24);
        assert_eq!(
            c.pattern.mirrors,
            DEFAULT_PATTERN_MIRRORS
                .iter()
                .map(|mirror| (*mirror).to_owned())
                .collect::<Vec<_>>()
        );
        assert_eq!(c.store_accel.egress, StoreAccelEgress::Disabled);
        assert!(c.update.enabled);
        assert_eq!(c.update.channel, "stable");
        assert!(c.is_tool_enabled(ToolId::CatalogAdd));
        assert!(c.is_tool_enabled(ToolId::LibraryUx));
        assert!(!c.is_tool_enabled(ToolId::StoreAccel));
        assert!(!c.is_tool_enabled(ToolId::Connect));
        assert_eq!(c.connect.mode, "tcp");
        assert_eq!(c.connect.bind_port, 8888);
        assert_eq!(c.connect.local_port, 25565);
        assert_eq!(c.connect.remote_port, 25565);
        assert!(c.connect.publish);
    }

    #[test]
    fn pattern_section_accepts_custom_https_mirror_and_trims_slash() {
        let config = HostConfig::parse_str(
            r#"
[pattern]
update_enabled = false
update_interval_hours = 6
mirrors = [" https://mirror.example/steamtools-patterns/ "]
"#,
        )
        .unwrap();

        assert!(!config.pattern.update_enabled);
        assert_eq!(config.pattern.update_interval_hours, 6);
        assert_eq!(
            config.pattern.mirrors,
            ["https://mirror.example/steamtools-patterns"]
        );
    }

    #[test]
    fn pattern_section_rejects_insecure_or_malformed_mirrors() {
        for mirror in [
            "http://mirror.example/patterns",
            "https://user@mirror.example/patterns",
            "https://mirror.example/patterns?token=value",
            "https://mirror.example/patterns#fragment",
            "https://",
            "",
        ] {
            let input = format!("[pattern]\nmirrors = [{mirror:?}]");
            assert!(
                HostConfig::parse_str(&input).is_err(),
                "mirror should be rejected: {mirror}"
            );
        }
        assert!(HostConfig::parse_str("[pattern]\nupdate_interval_hours = 0").is_err());
        assert!(HostConfig::parse_str("[pattern]\nupdate_interval_hours = 721").is_err());
    }

    #[test]
    fn connect_room_name_matches_panel_byte_limit() {
        let name = "房".repeat(21) + "a";
        for (value, valid) in [(&name, true), (&(name.clone() + "b"), false)] {
            let input = format!("[connect]\nmode = ' tcp '\nroom_name = ' {value} '");
            let parsed = HostConfig::parse_str(&input);
            assert_eq!(parsed.is_ok(), valid);
            assert_eq!(
                crate::ConfigIntent::set_connect_room_name(value).is_some(),
                valid
            );
            if let Ok(config) = parsed {
                assert_eq!(config.connect.mode, "tcp");
                assert_eq!(config.connect.room_name, name);
            }
        }
    }

    #[test]
    fn parse_connect_section_and_validate() {
        let c = HostConfig::parse_str(
            "[connect]\nmode = \"tun\"\nbind_port = 9000\nlocal_port = 25566\nremote_port = 25567\nroom_name = \"room\"\npublish = false\n",
        )
        .unwrap();
        assert_eq!(c.connect.mode, "tun");
        assert_eq!(c.connect.bind_port, 9000);
        assert_eq!(c.connect.local_port, 25566);
        assert_eq!(c.connect.remote_port, 25567);
        assert_eq!(c.connect.room_name, "room");
        assert!(!c.connect.publish);
        assert!(HostConfig::parse_str("[connect]\nmode = \"bogus\"\n").is_err());
        assert!(HostConfig::parse_str("[connect]\nbind_port = 0\n").is_err());
        assert!(HostConfig::parse_str("[connect]\nroom_name = \"\"\n").is_err());
    }

    #[test]
    fn parse_update_section() {
        let c = HostConfig::parse_str("[update]\nenabled = false\n").unwrap();
        assert!(!c.update.enabled);
    }

    #[test]
    fn update_rejects_unknown_channel() {
        let error = HostConfig::parse_str("[update]\nchannel = \"beta\"\n").unwrap_err();
        assert!(error.to_string().contains("update.channel"));
    }

    #[test]
    fn parse_tools_enabled() {
        let toml = r#"
[tools.enabled]
catalog_add = true
library_ux = false
store_accel = true
"#;
        let c = HostConfig::parse_str(toml).unwrap();
        assert!(c.is_tool_enabled(ToolId::CatalogAdd));
        assert!(!c.is_tool_enabled(ToolId::LibraryUx));
        assert!(c.is_tool_enabled(ToolId::StoreAccel));
    }

    #[test]
    fn parse_manifest_section() {
        let toml = r#"
[manifest]
url = "wudrm"
timeout_recv_ms = 2000
"#;
        let c = HostConfig::parse_str(toml).unwrap();
        assert_eq!(c.manifest.url, "wudrm");
        assert_eq!(c.manifest.timeout_recv_ms, 2000);
    }

    #[test]
    fn manifest_source_and_timeouts_are_bounded() {
        assert!(HostConfig::parse_str("[manifest]\nurl = \"custom\"").is_err());
        assert!(HostConfig::parse_str("[manifest]\nurl = \"wudrm\"\ntimeout_recv_ms = 0").is_err());
        assert!(HostConfig::parse_str(
            "[manifest]\nurl = \"steamrun\"\ntimeout_connect_ms = 60001"
        )
        .is_err());
        assert!(HostConfig::parse_str("[manifest]\nurl = \"20770407\"").is_ok());
    }

    #[test]
    fn manifest_failover_toggle_parses() {
        let off = HostConfig::parse_str("[manifest]\nfailover = false\n").unwrap();
        assert!(!off.manifest.failover);
        let on =
            HostConfig::parse_str("[manifest]\nurl = \"20770407\"\nfailover = true\n").unwrap();
        assert_eq!(on.manifest.url, "20770407");
        assert!(on.manifest.failover);
    }

    /// fork 配置里我们尚未实现的段, 解析时应静默忽略且不改默认值.
    #[test]
    fn fork_unknown_sections_are_ignored() {
        let baseline = HostConfig::parse_str("").unwrap();
        let sections = [
            "[stats]\nenable_api = true",
            "[presence]\ndisplay = \"spacewar\"",
            "[family_share]\nenabled = false",
            "[inject]\nenabled = false",
            "[remote]\norder = \"gh-proxy-first\"",
        ];
        for section in sections {
            let config = HostConfig::parse_str(section)
                .unwrap_or_else(|error| panic!("fork section rejected: {section}: {error}"));
            assert_eq!(config, baseline, "fork section changed defaults: {section}");
        }
    }

    #[test]
    fn fork_manifest_and_log_fields_parse() {
        let config = HostConfig::parse_str(
            "[log]\nlevel = \"info\"\n[manifest]\nurl = \"20770407\"\nfailover = false\n",
        )
        .unwrap();
        assert_eq!(config.log.level, "info");
        assert_eq!(config.manifest.url, "20770407");
        assert!(!config.manifest.failover);
    }

    #[test]
    fn presence_and_family_share_sections_parse() {
        let config = HostConfig::parse_str(
            "[presence]\ndisplay = \"none\"\n[family_share]\nenabled = true\nappids = [1234567, 42]\n",
        )
        .unwrap();
        assert_eq!(config.presence.display, "none");
        assert!(config.family_share.enabled);
        assert_eq!(config.family_share.appids, vec![1_234_567, 42]);

        let defaults = HostConfig::parse_str("").unwrap();
        assert_eq!(defaults.presence.display, "spacewar");
        assert!(!defaults.family_share.enabled);
        assert!(defaults.family_share.appids.is_empty());
    }

    #[test]
    fn parse_custom_http_catalog() {
        let config = HostConfig::parse_str(
            r#"
[catalog]
mode = "custom_http"
url_template = "http://127.0.0.1:8081/catalog/{app_id}"
timeout_recv_ms = 2000
"#,
        )
        .unwrap();

        assert_eq!(config.catalog.mode, CatalogMode::CustomHttp);
        assert_eq!(config.catalog.timeout_recv_ms, 2000);
    }

    #[test]
    fn custom_http_requires_valid_template() {
        let error = HostConfig::parse_str("[catalog]\nmode = \"custom_http\"\n").unwrap_err();

        assert!(error.to_string().contains("URL template"));
    }

    #[test]
    fn catalog_timeout_cannot_be_infinite() {
        let error = HostConfig::parse_str("[catalog]\ntimeout_recv_ms = 0\n").unwrap_err();

        assert!(error.to_string().contains("timeout"));
    }

    #[test]
    fn store_accel_requires_bounded_ip_resolver() {
        assert!(HostConfig::parse_str("[store_accel]\nresolver = \"dns.example:53\"").is_err());
        assert!(HostConfig::parse_str("[store_accel]\nresolver = \"1.1.1.1:0\"").is_err());
        assert!(HostConfig::parse_str("[store_accel]\nmax_connections = 0").is_err());
        assert!(HostConfig::parse_str("[store_accel]\ndns_timeout_ms = 60001").is_err());

        let parsed = HostConfig::parse_str("[store_accel]\nresolver = \"9.9.9.9:53\"").unwrap();
        assert_eq!(parsed.store_accel.resolver, "9.9.9.9:53");
    }

    #[test]
    fn store_accel_http_connect_requires_fixed_upstream() {
        assert!(HostConfig::parse_str("[store_accel]\negress = \"http_connect\"").is_err());
        assert!(HostConfig::parse_str(
            "[store_accel]\negress = \"http_connect\"\nupstream = \"proxy.example:3128\""
        )
        .is_err());
        assert!(HostConfig::parse_str("[store_accel]\nupstream = \"1.1.1.1:3128\"").is_err());

        let parsed = HostConfig::parse_str(
            "[store_accel]\negress = \"http_connect\"\nupstream = \"203.0.113.9:3128\"",
        )
        .unwrap();
        assert_eq!(parsed.store_accel.egress, StoreAccelEgress::HttpConnect);
    }

    #[test]
    fn store_accel_direct_dns_requires_explicit_egress() {
        assert!(HostConfig::parse_str("[store_accel]\nupstream = \"203.0.113.9:3128\"").is_err());

        let parsed = HostConfig::parse_str("[store_accel]\negress = \"direct_dns\"").unwrap();
        assert_eq!(parsed.store_accel.egress, StoreAccelEgress::DirectDns);
    }

    #[test]
    fn store_accel_local_cdn_accepts_loopback_clash_fallback() {
        let parsed = HostConfig::parse_str(
            "[store_accel]\negress = \"local_cdn\"\nclash_fallback = \"127.0.0.1:7890\"",
        )
        .unwrap();
        assert_eq!(parsed.store_accel.egress, StoreAccelEgress::LocalCdn);
        assert_eq!(parsed.store_accel.clash_fallback, "127.0.0.1:7890");
    }

    #[test]
    fn store_accel_clash_fallback_is_loopback_only() {
        assert!(HostConfig::parse_str(
            "[store_accel]\negress = \"local_cdn\"\nclash_fallback = \"8.8.8.8:7890\"",
        )
        .is_err());
        assert!(HostConfig::parse_str(
            "[store_accel]\negress = \"direct_dns\"\nclash_fallback = \"127.0.0.1:7890\"",
        )
        .is_err());
    }

    #[test]
    fn legacy_lua_section_is_ignored() {
        let parsed = HostConfig::parse_str("[lua]\npaths = [\"D:/extra/lua\"]").unwrap();
        assert_eq!(parsed, HostConfig::default());
    }

    #[test]
    fn stats_cloud_inject_defaults() {
        let parsed = HostConfig::parse_str("").unwrap();
        assert!(parsed.stats.enable_api);
        assert!(parsed.cloud.enabled);
        assert_eq!(parsed.cloud.mode, "steam760");
        assert!(parsed.cloud.root.is_empty());
        // 只写 mode 时 enabled 仍走默认开的 serde default.
        let mode_only = HostConfig::parse_str("[cloud]\nmode = \"local\"\n").unwrap();
        assert!(mode_only.cloud.enabled);
        assert!(!parsed.inject.enabled);
        assert!(parsed.inject.library_x64.is_empty());
        assert!(parsed.inject.library_x86.is_empty());
    }

    #[test]
    fn stats_cloud_inject_parse_values() {
        let parsed = HostConfig::parse_str(
            "[stats]\nenable_api = false\n\n[cloud]\nenabled = false\nmode = \"local\"\n\n[inject]\nenabled = true\nlibrary_x64 = \"mods/x64.dll\"\nlibrary_x86 = \"mods/x86.dll\"\n",
        )
        .unwrap();
        assert!(!parsed.stats.enable_api);
        assert!(!parsed.cloud.enabled);
        assert_eq!(parsed.cloud.normalized_mode(), "local");
        assert!(parsed.inject.enabled);
        assert_eq!(parsed.inject.library_x64, "mods/x64.dll");
        assert_eq!(parsed.inject.library_x86, "mods/x86.dll");
    }

    #[test]
    fn cloud_modes_and_legacy_aliases_parse_with_root() {
        let parsed = HostConfig::parse_str(
            "[cloud]\nenabled = true\nmode = \"local\"\nroot = \"steamtools/saves\"\n",
        )
        .unwrap();
        assert!(parsed.cloud.enabled);
        assert_eq!(parsed.cloud.normalized_mode(), "local");
        assert_eq!(parsed.cloud.root, "steamtools/saves");

        // 旧 mode 值兼容: native -> local, external -> steam760; 旧 library 键被忽略.
        let legacy = HostConfig::parse_str(
            "[cloud]\nenabled = true\nmode = \"native\"\nlibrary = \"cloud_redirect.dll\"\n",
        )
        .unwrap();
        assert_eq!(legacy.cloud.normalized_mode(), "local");
        let legacy = HostConfig::parse_str("[cloud]\nmode = \"external\"\n").unwrap();
        assert_eq!(legacy.cloud.normalized_mode(), "steam760");
        let parsed = HostConfig::parse_str("[cloud]\nmode = \"steam760\"\n").unwrap();
        assert_eq!(parsed.cloud.normalized_mode(), "steam760");
    }

    #[test]
    fn cloud_and_inject_reject_bad_paths() {
        assert!(HostConfig::parse_str("[cloud]\nmode = \"ftp\"\n").is_err());
        assert!(HostConfig::parse_str("[cloud]\nmode = \"local\"\nroot = \"a\\nb\"\n").is_err());
        assert!(HostConfig::parse_str("[inject]\nenabled = true\n").is_err());
        assert!(
            HostConfig::parse_str("[inject]\nenabled = true\nlibrary_x64 = \"a\\nb\"\n").is_err()
        );
        // 关闭时允许空路径.
        assert!(HostConfig::parse_str("[inject]\nenabled = false\n").is_ok());
    }
}
