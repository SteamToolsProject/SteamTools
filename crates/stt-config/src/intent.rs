//! 配置页意图只在这里校验, 落盘定点改 toml 以保留注释和键序.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, Item, Table};

use crate::error::{ConfigError, Result};
use crate::host_toml::{CatalogMode, HostConfig, HOST_TOML_NAME};
use crate::tools::ToolId;
use crate::ConfigState;

pub const LOG_LEVELS: &[&str] = &["trace", "debug", "info", "warn", "error"];

/// 允许的 manifest 源名字.
pub const MANIFEST_SOURCES: &[&str] = &[
    "20770407",
    "manifestdex",
    "opensteamtool",
    "steamrun",
    "wudrm",
];

/// 允许的 IPC 票据 forge 模式.
pub const IPC_FORGE_MODES: &[&str] = &["off", "record", "forge"];

/// 允许的云存档后端模式.
pub const CLOUD_MODES: &[&str] = &["local", "steam760"];

/// 允许的联机组网模式.
pub const CONNECT_MODES: &[&str] = &["tcp", "tun"];
/// 与已有 TOML 配置保持一致, 长度按 UTF-8 字节计算.
pub const MAX_CONNECT_ROOM_NAME: usize = 64;
pub const MAX_CONNECT_CHAT_BYTES: usize = 512;
/// SteamID64 最多 20 位十进制.
const MAX_LOBBY_ID_LEN: usize = 20;

pub(crate) fn valid_connect_room_name(trimmed: &str) -> bool {
    !trimmed.is_empty()
        && trimmed.len() <= MAX_CONNECT_ROOM_NAME
        && !trimmed.contains(['\0', '\n', '\r'])
}

pub const CATALOG_MODES: &[&str] = &["disabled", "custom_http", "lua", "community", "mock"];

const MAX_PATH_LEN: usize = 260;

/// 清单包 zip 体积上限与分块上限 (分块按 base64 传输).
pub const MAX_PACKAGE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_PACKAGE_CHUNKS: u32 = 512;
pub const MAX_PACKAGE_CHUNK_BYTES: usize = 512 * 1024;
const MAX_PACKAGE_CHUNK_B64: usize = (MAX_PACKAGE_CHUNK_BYTES / 3 + 1) * 4;

/// 页面能提出的改动; 构造函数就是白名单.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigIntent {
    SetTool {
        id: ToolId,
        on: bool,
    },
    SetLogLevel(String),
    SetCatalogMode(CatalogMode),
    SetCatalogUrlTemplate(String),
    SetCatalogAutoDlc(bool),
    SetManifestUrl(String),
    SetManifestFailover(bool),
    SetIpcForgeMode(String),
    SetStatsEnableApi(bool),
    SetCloudEnabled(bool),
    SetCloudMode(String),
    SetCloudRoot(String),
    SetInjectEnabled(bool),
    SetInjectLibraryX64(String),
    SetInjectLibraryX86(String),
    SetConnectMode(String),
    SetConnectBindPort(u16),
    SetConnectLocalPort(u16),
    SetConnectRoomName(String),
    SetConnectPublish(bool),
    /// 以下联机动作不写 toml, 由宿主直接调 Steam 适配层.
    ConnectCreate,
    ConnectRefresh,
    ConnectJoin {
        lobby_id: String,
    },
    ConnectLeave,
    ConnectSendChat {
        text: String,
    },
    /// 重新拉一次清单并覆盖那个 app 的 lua.
    RefreshApp(u32),
    /// 补全 DLC: 强制按全量 DLC 模式重拉一次, 无视全局 auto_dlc 开关.
    CompleteDlc(u32),
    /// 撤掉入库: 删我们写的那个 lua.
    RemoveApp(u32),
    /// 导出该 app 的入库清单包 (zip), 不写 toml.
    ExportPackage(u32),
    /// 在资源管理器定位刚导出的清单包, 不写 toml.
    OpenExportFolder(u32),
    /// 面板拖入的 lua 文本: (文件名, 内容). 不写 toml, 由宿主导入.
    ImportLua {
        files: Vec<(String, String)>,
    },
    /// 面板分块上传的清单包 zip, 宿主重组后导入.
    ImportPackageChunk {
        upload_id: String,
        name: String,
        index: u32,
        total: u32,
        total_bytes: u64,
        data: String,
    },
}

impl ConfigIntent {
    pub fn set_tool(id: &str, on: bool) -> Option<Self> {
        ToolId::parse(id).map(|id| Self::SetTool { id, on })
    }

    pub fn set_log_level(level: &str) -> Option<Self> {
        LOG_LEVELS
            .contains(&level)
            .then(|| Self::SetLogLevel(level.to_owned()))
    }

    pub fn set_manifest_url(source: &str) -> Option<Self> {
        MANIFEST_SOURCES
            .contains(&source)
            .then(|| Self::SetManifestUrl(source.to_owned()))
    }

    pub fn set_manifest_failover(on: bool) -> Self {
        Self::SetManifestFailover(on)
    }

    pub fn set_ipc_forge_mode(mode: &str) -> Option<Self> {
        IPC_FORGE_MODES
            .contains(&mode)
            .then(|| Self::SetIpcForgeMode(mode.to_owned()))
    }

    pub fn set_catalog_mode(mode: &str) -> Option<Self> {
        CatalogMode::parse(mode).map(Self::SetCatalogMode)
    }

    pub fn set_catalog_url_template(template: &str) -> Option<Self> {
        let template = template.trim();
        stt_catalog::validate_url_template_remote(template)
            .is_ok()
            .then(|| Self::SetCatalogUrlTemplate(template.to_owned()))
    }

    pub fn set_catalog_auto_dlc(on: bool) -> Self {
        Self::SetCatalogAutoDlc(on)
    }

    pub fn set_stats_enable_api(on: bool) -> Self {
        Self::SetStatsEnableApi(on)
    }

    pub fn set_cloud_enabled(on: bool) -> Self {
        Self::SetCloudEnabled(on)
    }

    pub fn set_cloud_mode(mode: &str) -> Option<Self> {
        CLOUD_MODES
            .contains(&mode)
            .then(|| Self::SetCloudMode(mode.to_owned()))
    }

    pub fn set_cloud_root(path: &str) -> Option<Self> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Some(Self::SetCloudRoot(String::new()));
        }
        sane_path(trimmed).map(Self::SetCloudRoot)
    }

    pub fn set_inject_enabled(on: bool) -> Self {
        Self::SetInjectEnabled(on)
    }

    pub fn set_inject_library_x64(path: &str) -> Option<Self> {
        sane_path(path).map(Self::SetInjectLibraryX64)
    }

    pub fn set_inject_library_x86(path: &str) -> Option<Self> {
        sane_path(path).map(Self::SetInjectLibraryX86)
    }

    pub fn set_connect_mode(mode: &str) -> Option<Self> {
        CONNECT_MODES
            .contains(&mode)
            .then(|| Self::SetConnectMode(mode.to_owned()))
    }

    pub fn set_connect_bind_port(port: u16) -> Option<Self> {
        (port != 0).then_some(Self::SetConnectBindPort(port))
    }

    pub fn set_connect_local_port(port: u16) -> Option<Self> {
        (port != 0).then_some(Self::SetConnectLocalPort(port))
    }

    pub fn set_connect_room_name(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        valid_connect_room_name(trimmed).then(|| Self::SetConnectRoomName(trimmed.to_owned()))
    }

    pub fn set_connect_publish(on: bool) -> Self {
        Self::SetConnectPublish(on)
    }

    pub fn connect_create() -> Self {
        Self::ConnectCreate
    }

    pub fn connect_refresh() -> Self {
        Self::ConnectRefresh
    }

    pub fn connect_join(lobby_id: &str) -> Option<Self> {
        let trimmed = lobby_id.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_LOBBY_ID_LEN
            || !trimmed.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        trimmed.parse::<u64>().ok().filter(|id| *id != 0)?;
        Some(Self::ConnectJoin {
            lobby_id: trimmed.to_owned(),
        })
    }

    pub fn connect_leave() -> Self {
        Self::ConnectLeave
    }

    pub fn connect_send_chat(text: &str) -> Option<Self> {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_CONNECT_CHAT_BYTES || trimmed.contains('\0') {
            return None;
        }
        Some(Self::ConnectSendChat {
            text: trimmed.to_owned(),
        })
    }

    /// 联机动作类意图, 由宿主转给 Steam 适配层.
    pub fn is_connect_action(&self) -> bool {
        matches!(
            self,
            Self::ConnectCreate
                | Self::ConnectRefresh
                | Self::ConnectJoin { .. }
                | Self::ConnectLeave
                | Self::ConnectSendChat { .. }
        )
    }

    /// 改 [connect] 或联机开关的意图, 宿主落盘后要立即同步运行态.
    pub fn touches_connect(&self) -> bool {
        matches!(
            self,
            Self::SetConnectMode(_)
                | Self::SetConnectBindPort(_)
                | Self::SetConnectLocalPort(_)
                | Self::SetConnectRoomName(_)
                | Self::SetConnectPublish(_)
        ) || matches!(
            self,
            Self::SetTool {
                id: ToolId::Connect,
                ..
            }
        )
    }

    pub fn refresh_app(app_id: u32) -> Option<Self> {
        (app_id > 0).then_some(Self::RefreshApp(app_id))
    }

    pub fn complete_dlc(app_id: u32) -> Option<Self> {
        (app_id > 0).then_some(Self::CompleteDlc(app_id))
    }

    pub fn remove_app(app_id: u32) -> Option<Self> {
        (app_id > 0).then_some(Self::RemoveApp(app_id))
    }

    pub fn export_package(app_id: u32) -> Option<Self> {
        (app_id > 0).then_some(Self::ExportPackage(app_id))
    }

    pub fn open_export_folder(app_id: u32) -> Option<Self> {
        (app_id > 0).then_some(Self::OpenExportFolder(app_id))
    }

    /// 校验并规整一块清单包上传.
    pub fn import_package_chunk(
        upload_id: &str,
        name: &str,
        index: u32,
        total: u32,
        total_bytes: u64,
        data: &str,
    ) -> Option<Self> {
        if upload_id.is_empty()
            || upload_id.len() > 64
            || !upload_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return None;
        }
        let leaf = name.rsplit(['/', '\\']).next().unwrap_or("").trim();
        let is_zip = leaf
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("zip"));
        if leaf.is_empty() || leaf.len() > 180 || !is_zip || leaf.contains(['\0', '\n', '\r']) {
            return None;
        }
        if total == 0
            || total > MAX_PACKAGE_CHUNKS
            || index >= total
            || total_bytes == 0
            || total_bytes > MAX_PACKAGE_BYTES
        {
            return None;
        }
        if data.is_empty()
            || data.len() > MAX_PACKAGE_CHUNK_B64
            || !data
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
        {
            return None;
        }
        Some(Self::ImportPackageChunk {
            upload_id: upload_id.to_owned(),
            name: leaf.to_owned(),
            index,
            total,
            total_bytes,
            data: data.to_owned(),
        })
    }

    pub fn import_lua(files: Vec<(String, String)>) -> Option<Self> {
        const MAX_FILES: usize = 16;
        const MAX_BYTES: usize = 2 * 1024 * 1024;
        if files.is_empty() || files.len() > MAX_FILES {
            return None;
        }
        let mut cleaned = Vec::with_capacity(files.len());
        for (name, body) in files {
            let name = name.trim();
            if name.is_empty() || name.len() > 180 || body.len() > MAX_BYTES {
                return None;
            }
            if name.contains(['\0', '\n', '\r']) || body.contains('\0') {
                return None;
            }
            cleaned.push((name.to_owned(), body));
        }
        Some(Self::ImportLua { files: cleaned })
    }

    /// 针对某个 app 的意图不改 toml, 由宿主拿 provider 去执行.
    pub fn app_target(&self) -> Option<u32> {
        match self {
            Self::RefreshApp(id)
            | Self::CompleteDlc(id)
            | Self::RemoveApp(id)
            | Self::ExportPackage(id)
            | Self::OpenExportFolder(id) => Some(*id),
            _ => None,
        }
    }

    pub fn is_import(&self) -> bool {
        matches!(
            self,
            Self::ImportLua { .. } | Self::ImportPackageChunk { .. }
        )
    }

    fn apply_to(&self, host: &mut HostConfig) -> Result<String> {
        match self {
            Self::SetTool { id, on } => {
                host.tools.enabled.insert(id.as_str().to_owned(), *on);
                Ok(format!("{}={on}", id.as_str()))
            }
            Self::SetLogLevel(level) => {
                host.log.level = level.clone();
                Ok(format!("log.level={level}"))
            }
            Self::SetCatalogMode(mode) => {
                host.catalog.mode = *mode;
                host.catalog.validate()?;
                Ok(format!("catalog.mode={}", mode.as_str()))
            }
            Self::SetCatalogUrlTemplate(template) => {
                host.catalog.url_template = template.clone();
                Ok("catalog.url_template 已更新".into())
            }
            Self::SetCatalogAutoDlc(on) => {
                host.catalog.auto_dlc = *on;
                Ok(format!("catalog.auto_dlc={on}"))
            }
            Self::SetManifestUrl(source) => {
                host.manifest.url = source.clone();
                Ok(format!("manifest.url={source}"))
            }
            Self::SetManifestFailover(on) => {
                host.manifest.failover = *on;
                Ok(format!("manifest.failover={on}"))
            }
            Self::SetIpcForgeMode(mode) => {
                host.ticket.ipc_forge_mode = mode.clone();
                Ok(format!("ticket.ipc_forge_mode={mode}"))
            }
            Self::SetStatsEnableApi(on) => {
                host.stats.enable_api = *on;
                Ok(format!("stats.enable_api={on}"))
            }
            Self::SetCloudEnabled(on) => {
                host.cloud.enabled = *on;
                host.cloud.validate()?;
                Ok(format!("cloud.enabled={on}"))
            }
            Self::SetCloudMode(mode) => {
                host.cloud.mode = mode.clone();
                host.cloud.validate()?;
                Ok(format!("cloud.mode={mode}"))
            }
            Self::SetCloudRoot(path) => {
                host.cloud.root = path.clone();
                host.cloud.validate()?;
                Ok("cloud.root 已更新".into())
            }
            Self::SetInjectEnabled(on) => {
                host.inject.enabled = *on;
                host.inject.validate()?;
                Ok(format!("inject.enabled={on}"))
            }
            Self::SetInjectLibraryX64(path) => {
                host.inject.library_x64 = path.clone();
                host.inject.validate()?;
                Ok("inject.library_x64 已更新".into())
            }
            Self::SetInjectLibraryX86(path) => {
                host.inject.library_x86 = path.clone();
                host.inject.validate()?;
                Ok("inject.library_x86 已更新".into())
            }
            Self::SetConnectMode(mode) => {
                host.connect.mode = mode.clone();
                host.connect.validate()?;
                Ok(format!("connect.mode={mode}"))
            }
            Self::SetConnectBindPort(port) => {
                host.connect.bind_port = *port;
                host.connect.validate()?;
                Ok(format!("connect.bind_port={port}"))
            }
            Self::SetConnectLocalPort(port) => {
                host.connect.local_port = *port;
                host.connect.validate()?;
                Ok(format!("connect.local_port={port}"))
            }
            Self::SetConnectRoomName(name) => {
                host.connect.room_name = name.clone();
                host.connect.validate()?;
                Ok("connect.room_name 已更新".into())
            }
            Self::SetConnectPublish(on) => {
                host.connect.publish = *on;
                host.connect.validate()?;
                Ok(format!("connect.publish={on}"))
            }
            // 这些不动 toml, 由宿主接手.
            Self::RefreshApp(_)
            | Self::CompleteDlc(_)
            | Self::RemoveApp(_)
            | Self::ExportPackage(_)
            | Self::OpenExportFolder(_)
            | Self::ImportLua { .. }
            | Self::ImportPackageChunk { .. }
            | Self::ConnectCreate
            | Self::ConnectRefresh
            | Self::ConnectJoin { .. }
            | Self::ConnectLeave
            | Self::ConnectSendChat { .. } => {
                Err(ConfigError::Invalid("该意图不写 toml, 应由宿主处理".into()))
            }
        }
    }
}

/// 路径的基本体检; 目录存不存在留到落盘前查.
fn sane_path(path: &str) -> Option<String> {
    let path = path.trim();
    if path.is_empty() || path.len() > MAX_PATH_LEN {
        return None;
    }
    if path.contains(['\0', '\n', '\r']) {
        return None;
    }
    Some(path.to_owned())
}

/// 先写盘再改内存, 写盘失败不改内存.
pub fn apply_intent(
    state: &ConfigState,
    steam_root: &Path,
    intent: &ConfigIntent,
) -> Result<String> {
    debug_assert!(
        intent.app_target().is_none() && !intent.is_import() && !intent.is_connect_action(),
        "app/导入/联机动作意图该走宿主, 不该进 apply_intent"
    );
    let mut host = state.host();
    let note = intent.apply_to(&mut host)?;
    save_host_change(steam_root, intent)?;
    state.apply_host(host);
    Ok(note)
}

/// 旧配置仅用于兼容读取, 保存时始终使用自己的文件.
pub fn host_toml_write_path(steam_root: &Path) -> PathBuf {
    steam_root.join(HOST_TOML_NAME)
}

/// 定点改一个键并原子替换文件.
pub fn save_host_change(steam_root: &Path, intent: &ConfigIntent) -> Result<PathBuf> {
    let path = host_toml_write_path(steam_root);
    let text = match HostConfig::resolve_path(steam_root) {
        Some(input) => std::fs::read_to_string(&input).map_err(|source| ConfigError::Io {
            path: input,
            source,
        })?,
        None => String::new(),
    };
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e| ConfigError::Invalid(format!("{} 解析失败: {e}", path.display())))?;
    match intent {
        ConfigIntent::SetTool { id, on } => {
            let table = table_at(&mut doc, &["tools", "enabled"])?;
            table[id.as_str()] = toml_edit::value(*on);
        }
        ConfigIntent::SetLogLevel(level) => {
            let table = table_at(&mut doc, &["log"])?;
            table["level"] = toml_edit::value(level.as_str());
        }
        ConfigIntent::SetCatalogMode(mode) => {
            let table = table_at(&mut doc, &["catalog"])?;
            table["mode"] = toml_edit::value(mode.as_str());
        }
        ConfigIntent::SetCatalogUrlTemplate(template) => {
            let table = table_at(&mut doc, &["catalog"])?;
            table["url_template"] = toml_edit::value(template.as_str());
        }
        ConfigIntent::SetCatalogAutoDlc(on) => {
            let table = table_at(&mut doc, &["catalog"])?;
            table["auto_dlc"] = toml_edit::value(*on);
        }
        ConfigIntent::SetManifestUrl(source) => {
            let table = table_at(&mut doc, &["manifest"])?;
            table["url"] = toml_edit::value(source.as_str());
        }
        ConfigIntent::SetManifestFailover(on) => {
            let table = table_at(&mut doc, &["manifest"])?;
            table["failover"] = toml_edit::value(*on);
        }
        ConfigIntent::SetIpcForgeMode(mode) => {
            let table = table_at(&mut doc, &["ticket"])?;
            table["ipc_forge_mode"] = toml_edit::value(mode.as_str());
        }
        ConfigIntent::SetStatsEnableApi(on) => {
            let table = table_at(&mut doc, &["stats"])?;
            table["enable_api"] = toml_edit::value(*on);
        }
        ConfigIntent::SetCloudEnabled(on) => {
            let table = table_at(&mut doc, &["cloud"])?;
            table["enabled"] = toml_edit::value(*on);
        }
        ConfigIntent::SetCloudMode(mode) => {
            let table = table_at(&mut doc, &["cloud"])?;
            table["mode"] = toml_edit::value(mode.as_str());
        }
        ConfigIntent::SetCloudRoot(path) => {
            let table = table_at(&mut doc, &["cloud"])?;
            table["root"] = toml_edit::value(path.as_str());
        }
        ConfigIntent::SetInjectEnabled(on) => {
            let table = table_at(&mut doc, &["inject"])?;
            table["enabled"] = toml_edit::value(*on);
        }
        ConfigIntent::SetInjectLibraryX64(path) => {
            let table = table_at(&mut doc, &["inject"])?;
            table["library_x64"] = toml_edit::value(path.as_str());
        }
        ConfigIntent::SetInjectLibraryX86(path) => {
            let table = table_at(&mut doc, &["inject"])?;
            table["library_x86"] = toml_edit::value(path.as_str());
        }
        ConfigIntent::SetConnectMode(mode) => {
            let table = table_at(&mut doc, &["connect"])?;
            table["mode"] = toml_edit::value(mode.as_str());
        }
        ConfigIntent::SetConnectBindPort(port) => {
            let table = table_at(&mut doc, &["connect"])?;
            table["bind_port"] = toml_edit::value(*port as i64);
        }
        ConfigIntent::SetConnectLocalPort(port) => {
            let table = table_at(&mut doc, &["connect"])?;
            table["local_port"] = toml_edit::value(*port as i64);
        }
        ConfigIntent::SetConnectRoomName(name) => {
            let table = table_at(&mut doc, &["connect"])?;
            table["room_name"] = toml_edit::value(name.as_str());
        }
        ConfigIntent::SetConnectPublish(on) => {
            let table = table_at(&mut doc, &["connect"])?;
            table["publish"] = toml_edit::value(*on);
        }
        // 这些意图不会走到这里.
        ConfigIntent::RefreshApp(_)
        | ConfigIntent::CompleteDlc(_)
        | ConfigIntent::RemoveApp(_)
        | ConfigIntent::ExportPackage(_)
        | ConfigIntent::OpenExportFolder(_)
        | ConfigIntent::ImportLua { .. }
        | ConfigIntent::ImportPackageChunk { .. }
        | ConfigIntent::ConnectCreate
        | ConfigIntent::ConnectRefresh
        | ConfigIntent::ConnectJoin { .. }
        | ConfigIntent::ConnectLeave
        | ConfigIntent::ConnectSendChat { .. } => {
            return Err(ConfigError::Invalid("该意图不写 toml".into()))
        }
    }
    write_atomic(&path, &doc.to_string())?;
    Ok(path)
}

/// 沿路径取表, 缺的段补上. 中间段建成隐式表, 免得多出一行空 `[tools]`.
fn table_at<'a>(doc: &'a mut DocumentMut, path: &[&str]) -> Result<&'a mut Table> {
    let mut table = doc.as_table_mut();
    for key in path {
        let entry = table.entry(key).or_insert({
            let mut fresh = Table::new();
            fresh.set_implicit(true);
            Item::Table(fresh)
        });
        table = entry
            .as_table_mut()
            .ok_or_else(|| ConfigError::Invalid(format!("{key} 不是一个表")))?;
    }
    // 叶子表要写进键值, 不能是隐式的.
    table.set_implicit(false);
    Ok(table)
}

/// 先写同目录临时文件再改名: 中途断电也不会留下半份配置.
pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let mut name: OsString = path.file_name().unwrap_or_default().to_owned();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    std::fs::write(&tmp, text).map_err(|source| ConfigError::Io {
        path: tmp.clone(),
        source,
    })?;
    std::fs::rename(&tmp, path).map_err(|source| {
        let _ = std::fs::remove_file(&tmp);
        ConfigError::Io {
            path: path.to_path_buf(),
            source,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_toml::LEGACY_TOML_NAME;

    #[test]
    fn set_tool_takes_known_ids_only() {
        assert!(ConfigIntent::set_tool("library_ux", false).is_some());
        assert!(ConfigIntent::set_tool("rm -rf", false).is_none());
    }

    #[test]
    fn set_log_level_takes_known_levels_only() {
        assert!(ConfigIntent::set_log_level("info").is_some());
        assert!(ConfigIntent::set_log_level("verbose").is_none());
    }

    #[test]
    fn set_manifest_url_refuses_arbitrary_urls() {
        assert!(ConfigIntent::set_manifest_url("wudrm").is_some());
        assert!(ConfigIntent::set_manifest_url("20770407").is_some());
        assert!(ConfigIntent::set_manifest_url("http://evil.test/x").is_none());
    }

    #[test]
    fn manifest_failover_persists() {
        let root = tempfile::tempdir().unwrap();
        let state = ConfigState::new();
        let intent = ConfigIntent::set_manifest_failover(false);
        apply_intent(&state, root.path(), &intent).unwrap();
        let fresh = HostConfig::load_from_steam_root(root.path()).unwrap();
        assert!(!fresh.manifest.failover);
        assert!(!state.host().manifest.failover);
    }

    /// 第一次保存沿用旧配置, 此后两边互不影响.
    #[test]
    fn saving_legacy_config_leaves_original_untouched() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(LEGACY_TOML_NAME);
        std::fs::write(
            &path,
            "[manifest]\nurl = \"20770407\"\n\n[family_share]\nenabled = false\n\n[presence]\ndisplay = \"spacewar\"\n",
        )
        .unwrap();
        let state = ConfigState::new();
        state.load_host_from_steam_root(root.path()).unwrap();
        assert_eq!(state.host().manifest.url, "20770407");
        let original = std::fs::read(&path).unwrap();

        apply_intent(
            &state,
            root.path(),
            &ConfigIntent::set_manifest_failover(true),
        )
        .unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), original);
        let text = std::fs::read_to_string(root.path().join(HOST_TOML_NAME)).unwrap();
        assert!(text.contains("[family_share]"), "{text}");
        assert!(text.contains("[presence]"), "{text}");
        assert!(text.contains("failover = true"), "{text}");
        std::fs::write(&path, b"[broken").unwrap();
        save_host_change(root.path(), &ConfigIntent::set_manifest_failover(false)).unwrap();
        let fresh = HostConfig::load_from_steam_root(root.path()).unwrap();
        assert_eq!(fresh.manifest.url, "20770407");
        assert!(!fresh.manifest.failover);
        assert_eq!(std::fs::read(&path).unwrap(), b"[broken");
    }

    #[test]
    fn invalid_legacy_config_does_not_create_empty_primary() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(LEGACY_TOML_NAME);
        std::fs::write(&old, [0xff]).unwrap();
        let change = ConfigIntent::set_manifest_failover(true);
        assert!(save_host_change(root.path(), &change).is_err());
        assert!(!host_toml_write_path(root.path()).exists());
        assert_eq!(std::fs::read(old).unwrap(), [0xff]);
    }

    #[test]
    fn ipc_forge_mode_takes_known_modes_only() {
        assert_eq!(
            ConfigIntent::set_ipc_forge_mode("forge"),
            Some(ConfigIntent::SetIpcForgeMode("forge".into()))
        );
        assert!(ConfigIntent::set_ipc_forge_mode("record").is_some());
        assert!(ConfigIntent::set_ipc_forge_mode("off").is_some());
        assert!(ConfigIntent::set_ipc_forge_mode("exploit").is_none());
    }

    #[test]
    fn ipc_forge_mode_defaults_to_forge_and_persists() {
        assert_eq!(HostConfig::default().ticket.ipc_forge_mode, "forge");
        let root = tempfile::tempdir().unwrap();
        let state = ConfigState::new();
        let intent = ConfigIntent::set_ipc_forge_mode("record").unwrap();
        apply_intent(&state, root.path(), &intent).unwrap();
        let fresh = HostConfig::load_from_steam_root(root.path()).unwrap();
        assert_eq!(fresh.ticket.ipc_forge_mode, "record");
    }

    #[test]
    fn catalog_intents_are_bounded() {
        assert_eq!(
            ConfigIntent::set_catalog_mode("mock"),
            Some(ConfigIntent::SetCatalogMode(CatalogMode::Mock))
        );
        assert_eq!(
            ConfigIntent::set_catalog_mode("community"),
            Some(ConfigIntent::SetCatalogMode(CatalogMode::Community))
        );
        assert!(
            ConfigIntent::set_catalog_url_template("https://catalog.test/v1/{app_id}").is_some()
        );
        assert!(ConfigIntent::set_catalog_url_template("http://x/no-placeholder").is_none());
    }

    #[test]
    fn catalog_changes_keep_manifest_source() {
        let root = tempfile::tempdir().unwrap();
        let state = ConfigState::new();
        apply_intent(
            &state,
            root.path(),
            &ConfigIntent::set_catalog_url_template("https://catalog.test/v1/{app_id}").unwrap(),
        )
        .unwrap();
        apply_intent(
            &state,
            root.path(),
            &ConfigIntent::set_catalog_mode("custom_http").unwrap(),
        )
        .unwrap();

        let fresh = HostConfig::load_from_steam_root(root.path()).unwrap();
        assert_eq!(fresh.catalog.mode, CatalogMode::CustomHttp);
        assert_eq!(fresh.manifest.url, "manifestdex");
    }

    #[test]
    fn complete_dlc_is_an_app_intent_not_a_toml_write() {
        let intent = ConfigIntent::complete_dlc(730).unwrap();
        assert_eq!(intent.app_target(), Some(730));
        assert!(ConfigIntent::complete_dlc(0).is_none());

        let root = tempfile::tempdir().unwrap();
        for intent in [
            intent,
            ConfigIntent::refresh_app(730).unwrap(),
            ConfigIntent::remove_app(730).unwrap(),
        ] {
            let mut host = HostConfig::default();
            assert!(matches!(
                intent.apply_to(&mut host),
                Err(ConfigError::Invalid(_))
            ));
            assert_eq!(host, HostConfig::default());
            assert!(matches!(
                save_host_change(root.path(), &intent),
                Err(ConfigError::Invalid(_))
            ));
        }
        assert!(!root.path().join(HOST_TOML_NAME).exists());
    }

    #[test]
    fn export_and_package_chunk_intents_are_not_toml_writes() {
        let export = ConfigIntent::export_package(730).unwrap();
        assert_eq!(export.app_target(), Some(730));
        assert!(!export.is_import());
        assert!(ConfigIntent::export_package(0).is_none());

        let chunk = ConfigIntent::import_package_chunk("u1", "pack.zip", 0, 2, 10, "QUJD")
            .expect("valid chunk");
        assert!(chunk.is_import());
        assert_eq!(chunk.app_target(), None);

        let open = ConfigIntent::open_export_folder(730).unwrap();
        assert_eq!(open.app_target(), Some(730));
        assert!(ConfigIntent::open_export_folder(0).is_none());

        let root = tempfile::tempdir().unwrap();
        let mut host = HostConfig::default();
        for intent in [export, open, chunk] {
            assert!(matches!(
                intent.apply_to(&mut host),
                Err(ConfigError::Invalid(_))
            ));
            assert!(matches!(
                save_host_change(root.path(), &intent),
                Err(ConfigError::Invalid(_))
            ));
        }
        assert!(!root.path().join(HOST_TOML_NAME).exists());
    }

    #[test]
    fn package_chunk_constructor_validates_bounds() {
        assert!(ConfigIntent::import_package_chunk("u1", "pack.zip", 0, 1, 1, "QQ==").is_some());
        assert!(
            ConfigIntent::import_package_chunk("u1", "dir\\pack.ZIP", 1, 2, 2, "QQ==").is_some()
        );
        assert!(ConfigIntent::import_package_chunk("", "pack.zip", 0, 1, 1, "QQ==").is_none());
        assert!(
            ConfigIntent::import_package_chunk("bad id", "pack.zip", 0, 1, 1, "QQ==").is_none()
        );
        assert!(ConfigIntent::import_package_chunk("u1", "pack.txt", 0, 1, 1, "QQ==").is_none());
        assert!(ConfigIntent::import_package_chunk("u1", "pack.zip", 1, 1, 1, "QQ==").is_none());
        assert!(ConfigIntent::import_package_chunk(
            "u1",
            "pack.zip",
            0,
            1,
            MAX_PACKAGE_BYTES + 1,
            "QQ=="
        )
        .is_none());
        assert!(
            ConfigIntent::import_package_chunk("u1", "pack.zip", 0, 1, 1, "not base64!").is_none()
        );
        let too_long = "A".repeat(MAX_PACKAGE_CHUNK_B64 + 1);
        assert!(ConfigIntent::import_package_chunk("u1", "pack.zip", 0, 1, 1, &too_long).is_none());
    }

    #[test]
    fn paths_are_trimmed_and_bounded() {
        assert_eq!(
            ConfigIntent::set_inject_library_x64("  D:/lib.dll  "),
            Some(ConfigIntent::SetInjectLibraryX64("D:/lib.dll".into()))
        );
        assert!(ConfigIntent::set_inject_library_x64("").is_none());
        assert!(ConfigIntent::set_inject_library_x64("D:/lib.dll\nmore").is_none());
        assert!(ConfigIntent::set_inject_library_x64(&"x".repeat(MAX_PATH_LEN + 1)).is_none());
    }

    #[test]
    fn toggling_a_tool_keeps_comments_and_other_keys() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(HOST_TOML_NAME);
        std::fs::write(
            &path,
            "# 我的配置\n[log]\nlevel = \"debug\" # 别动\n\n[tools.enabled]\ncatalog_add = true\n",
        )
        .unwrap();

        let state = ConfigState::new();
        state.load_host_from_steam_root(root.path()).unwrap();
        let intent = ConfigIntent::set_tool("library_ux", false).unwrap();
        apply_intent(&state, root.path(), &intent).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# 我的配置"), "{text}");
        assert!(text.contains("level = \"debug\" # 别动"), "{text}");
        assert!(text.contains("catalog_add = true"), "{text}");
        assert!(text.contains("library_ux = false"), "{text}");
        assert!(!state.tools().is_enabled(ToolId::LibraryUx));
    }

    #[test]
    fn writing_creates_the_file_when_there_is_none() {
        let root = tempfile::tempdir().unwrap();
        let state = ConfigState::new();
        let intent = ConfigIntent::set_log_level("warn").unwrap();
        apply_intent(&state, root.path(), &intent).unwrap();

        let text = std::fs::read_to_string(root.path().join(HOST_TOML_NAME)).unwrap();
        assert!(text.contains("[log]"), "{text}");
        assert!(text.contains("level = \"warn\""), "{text}");
        // 没写过的段不该凭空多出来.
        assert!(!text.contains("[tools"), "{text}");
        assert_eq!(state.host().log.level, "warn");
    }

    #[test]
    fn tool_toggle_reaches_disk_and_reloads_the_same() {
        let root = tempfile::tempdir().unwrap();
        let state = ConfigState::new();
        apply_intent(
            &state,
            root.path(),
            &ConfigIntent::set_tool("store_accel", true).unwrap(),
        )
        .unwrap();

        let fresh = ConfigState::new();
        fresh.load_host_from_steam_root(root.path()).unwrap();
        assert!(fresh.tools().is_enabled(ToolId::StoreAccel));
    }

    #[test]
    fn a_broken_config_file_is_not_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(HOST_TOML_NAME);
        std::fs::write(&path, "this is not = = toml\n").unwrap();
        let state = ConfigState::new();
        let intent = ConfigIntent::set_log_level("info").unwrap();
        assert!(apply_intent(&state, root.path(), &intent).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "this is not = = toml\n"
        );
    }

    #[test]
    fn connect_id_and_chat_accept_exact_limits() {
        assert!(ConfigIntent::connect_join("18446744073709551615").is_some());
        assert!(ConfigIntent::connect_join("18446744073709551616").is_none());
        let text = "消息".repeat(85) + "ok";
        assert!(ConfigIntent::connect_send_chat(&text).is_some());
        assert!(ConfigIntent::connect_send_chat(&(text + "!")).is_none());
    }

    #[test]
    fn connect_constructors_validate_inputs() {
        assert_eq!(
            ConfigIntent::set_connect_mode("tcp"),
            Some(ConfigIntent::SetConnectMode("tcp".into()))
        );
        assert_eq!(
            ConfigIntent::set_connect_mode("tun"),
            Some(ConfigIntent::SetConnectMode("tun".into()))
        );
        assert!(ConfigIntent::set_connect_mode("udp").is_none());
        assert!(ConfigIntent::set_connect_bind_port(0).is_none());
        assert!(ConfigIntent::set_connect_bind_port(8888).is_some());
        assert!(ConfigIntent::set_connect_local_port(0).is_none());
        assert_eq!(
            ConfigIntent::set_connect_room_name("  房  "),
            Some(ConfigIntent::SetConnectRoomName("房".into()))
        );
        assert!(ConfigIntent::set_connect_room_name("  ").is_none());
        assert!(
            ConfigIntent::set_connect_room_name(&"x".repeat(MAX_CONNECT_ROOM_NAME + 1)).is_none()
        );
        assert_eq!(
            ConfigIntent::connect_join(" 123456789012345678 "),
            Some(ConfigIntent::ConnectJoin {
                lobby_id: "123456789012345678".into()
            })
        );
        assert!(ConfigIntent::connect_join("").is_none());
        assert!(ConfigIntent::connect_join("0").is_none());
        assert!(ConfigIntent::connect_join("abc").is_none());
        assert!(ConfigIntent::connect_join("123456789012345678901").is_none());
        assert_eq!(
            ConfigIntent::connect_send_chat("  hi  "),
            Some(ConfigIntent::ConnectSendChat { text: "hi".into() })
        );
        assert!(ConfigIntent::connect_send_chat("   ").is_none());
        assert!(ConfigIntent::connect_send_chat(&"x".repeat(MAX_CONNECT_CHAT_BYTES + 1)).is_none());

        for action in [
            ConfigIntent::connect_create(),
            ConfigIntent::connect_refresh(),
            ConfigIntent::connect_join("123").unwrap(),
            ConfigIntent::connect_leave(),
            ConfigIntent::connect_send_chat("hi").unwrap(),
        ] {
            assert!(action.is_connect_action());
            assert!(!action.touches_connect());
            assert!(action.app_target().is_none());
            assert!(matches!(
                action.apply_to(&mut HostConfig::default()),
                Err(ConfigError::Invalid(_))
            ));
        }
        assert!(ConfigIntent::set_connect_bind_port(9000)
            .unwrap()
            .touches_connect());
        assert!(ConfigIntent::set_tool("connect", true)
            .unwrap()
            .touches_connect());
        assert!(!ConfigIntent::set_tool("catalog_add", true)
            .unwrap()
            .touches_connect());
    }

    #[test]
    fn connect_settings_round_trip_through_toml() {
        let root = tempfile::tempdir().unwrap();
        let state = ConfigState::new();
        for intent in [
            ConfigIntent::set_connect_bind_port(9000).unwrap(),
            ConfigIntent::set_connect_local_port(25566).unwrap(),
            ConfigIntent::set_connect_room_name("我的房间").unwrap(),
            ConfigIntent::set_connect_publish(false),
            ConfigIntent::set_connect_mode("tcp").unwrap(),
        ] {
            apply_intent(&state, root.path(), &intent).unwrap();
        }
        let text = std::fs::read_to_string(root.path().join(HOST_TOML_NAME)).unwrap();
        assert!(text.contains("[connect]"), "{text}");
        assert!(text.contains("bind_port = 9000"), "{text}");
        assert!(text.contains("local_port = 25566"), "{text}");
        assert!(text.contains("room_name = \"我的房间\""), "{text}");
        assert!(text.contains("publish = false"), "{text}");
        assert!(text.contains("mode = \"tcp\""), "{text}");

        let fresh = ConfigState::new();
        fresh.load_host_from_steam_root(root.path()).unwrap();
        let connect = fresh.host().connect;
        assert_eq!(connect.bind_port, 9000);
        assert_eq!(connect.local_port, 25566);
        assert_eq!(connect.room_name, "我的房间");
        assert!(!connect.publish);
    }
}
