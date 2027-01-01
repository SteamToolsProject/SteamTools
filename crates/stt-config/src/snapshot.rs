//! 配置页只读快照, 由宿主推给页面.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::intent::{
    CATALOG_MODES, CLOUD_MODES, CONNECT_MODES, IPC_FORGE_MODES, LOG_LEVELS, MANIFEST_SOURCES,
    MAX_CONNECT_CHAT_BYTES, MAX_CONNECT_ROOM_NAME,
};
use crate::tools::ToolId;
use crate::ConfigState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolView {
    pub id: &'static str,
    pub name: &'static str,
    pub enabled: bool,
    /// 兼容旧面板的快照字段.
    pub placeholder: bool,
    /// 开着不等于跑起来了, 缺 pattern 时会降级.
    pub detail: String,
}

/// 宿主给的工具状态, id 对应一句话.
pub type ToolDetails = std::collections::HashMap<&'static str, String>;

/// 每个远端成员的 Steam 会话采样. 质量为按序送达的千分比.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectLinkView {
    pub relayed: Option<bool>,
    pub ping_ms: Option<u32>,
    pub queue_ms: Option<u32>,
    pub quality_local: Option<u16>,
    pub quality_remote: Option<u16>,
    pub limit_exceeded: u32,
}

/// 联机房间成员, SteamID 用字符串避免 JS 精度丢失.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectMemberView {
    pub steam_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<ConnectLinkView>,
}

/// 大厅列表条目.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectLobbyView {
    pub id: String,
    pub name: String,
    pub host_name: String,
    pub host_id: String,
    pub mode: String,
    pub members: i32,
}

/// 房间聊天条目.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectChatView {
    pub sender_id: String,
    pub sender_name: String,
    pub text: String,
}

/// TUN 模式路由项.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectTunRouteView {
    pub ip: String,
    pub steam_id: String,
    pub name: String,
    pub is_local: bool,
}

/// 宿主采集的联机运行态.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectRuntimeFacts {
    pub active: bool,
    pub phase: String,
    pub effective_mode: String,
    pub steam_id: String,
    pub lobby_id: String,
    pub host_id: String,
    pub is_host: bool,
    pub listening: bool,
    pub local_clients: usize,
    pub searching: bool,
    pub tun_ip: String,
    pub tun_device: String,
    pub routes: Vec<ConnectTunRouteView>,
    pub members: Vec<ConnectMemberView>,
    pub lobbies: Vec<ConnectLobbyView>,
    pub chat: Vec<ConnectChatView>,
    pub invite_lobby: String,
    pub error: String,
}

/// 联机页快照: 配置 + 运行态.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectSnapshot {
    pub enabled: bool,
    pub mode: String,
    pub modes: &'static [&'static str],
    pub bind_port: u16,
    pub local_port: u16,
    pub room_name: String,
    pub max_room_name_bytes: usize,
    pub max_chat_bytes: usize,
    pub publish: bool,
    pub status: String,
    pub active: bool,
    pub phase: String,
    pub effective_mode: String,
    pub steam_id: String,
    pub lobby_id: String,
    pub host_id: String,
    pub is_host: bool,
    pub listening: bool,
    pub local_clients: usize,
    pub searching: bool,
    pub tun_ip: String,
    pub tun_device: String,
    pub routes: Vec<ConnectTunRouteView>,
    pub members: Vec<ConnectMemberView>,
    pub lobbies: Vec<ConnectLobbyView>,
    pub chat: Vec<ConnectChatView>,
    pub invite_lobby: String,
    pub error: String,
}

/// 宿主才知道或不适合每轮重算的数据.
#[derive(Debug, Default, Clone)]
pub struct HostFacts {
    pub tool_details: ToolDetails,
    pub update_status: String,
    /// 宿主按规则修订号缓存列表和本地图片.
    pub managed: Vec<u32>,
    /// 找不到显示名时页面回退到 AppId.
    pub managed_names: Arc<BTreeMap<u32, String>>,
    pub managed_original_names: Arc<BTreeMap<u32, String>>,
    /// data URI 跨快照共享, 序列化格式仍为普通对象.
    pub managed_capsules: Arc<BTreeMap<u32, String>>,
    /// 没有条目表示还没审过.
    pub managed_missing_dlc: BTreeMap<u32, u32>,
    /// 联机运行态.
    pub connect_runtime: ConnectRuntimeFacts,
}
/// 状态页展示的开源组件与免责声明, 每项为 (标签, 正文).
const ABOUT: &[(&str, &str)] = &[
    (
        "开源组件",
        "Preact · esbuild · TypeScript · Lua 5.4 (mlua) · serde · serde_json · thiserror · toml · toml_edit · aes · sha2 · zip · rustls · webpki-roots · keyvalues-parser · windows-rs · Feather Icons · 许可证: MIT / Apache-2.0 / ISC / CDLA-Permissive-2.0",
    ),
    (
        "参考项目",
        "OpenSteamTool (GPL-3.0) · CloudRedirect (MIT) · Steamcommunity 302 · OpenList (AGPL-3.0) · ConnectTool (MIT)",
    ),
    (
        "免责声明",
        "此项目仅用于学习参考, 严禁用于任何形式的商业用途, 也不做任何担保.",
    ),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigSnapshot {
    pub version: &'static str,
    pub tools: Vec<ToolView>,
    pub log_level: String,
    pub log_levels: &'static [&'static str],
    pub catalog_mode: String,
    pub catalog_modes: &'static [&'static str],
    pub catalog_url_template: String,
    pub catalog_status: String,
    pub catalog_auto_dlc: bool,
    pub manifest_url: String,
    pub manifest_failover: bool,
    pub manifest_sources: &'static [&'static str],
    /// IPC 票据 forge 模式: off / record / forge.
    pub ipc_forge_mode: String,
    pub ipc_forge_modes: &'static [&'static str],
    /// 成就统计是否允许外部 API.
    pub stats_enable_api: bool,
    /// 云存档重定向开关, 后端模式与本地仓库根目录.
    pub cloud_enabled: bool,
    pub cloud_mode: String,
    pub cloud_modes: &'static [&'static str],
    pub cloud_root: String,
    /// 游戏进程注入开关与库路径.
    pub inject_enabled: bool,
    pub inject_library_x64: String,
    pub inject_library_x86: String,
    pub owned_count: usize,
    pub epoch: u64,
    pub channel: String,
    pub note: String,
    pub update_status: String,
    pub about: &'static [(&'static str, &'static str)],
    /// 我们入库的 app, 升序, 库右键菜单靠它判断归属.
    pub managed: Vec<u32>,
    /// 只来自本机 appinfo 缓存.
    pub managed_names: Arc<BTreeMap<u32, String>>,
    pub managed_original_names: Arc<BTreeMap<u32, String>>,
    pub managed_capsules: Arc<BTreeMap<u32, String>>,
    /// 只含已审过且确实缺 DLC 的, 页面据此显示补全入口.
    pub managed_missing_dlc: BTreeMap<u32, u32>,
    /// 联机页.
    pub connect: ConnectSnapshot,
}

impl ConfigSnapshot {
    /// 不带宿主补给的快照, 测试用.
    pub fn from_state(state: &ConfigState, steam_root: &Path, channel: &str, note: &str) -> Self {
        let managed = managed_apps(state, steam_root);
        let names = crate::managed_app_names(steam_root, &managed);
        let facts = HostFacts {
            managed_names: Arc::new(names.display),
            managed_original_names: Arc::new(names.originals),
            managed_capsules: Arc::new(crate::app_capsule_data_uris(steam_root, &managed)),
            managed,
            ..HostFacts::default()
        };
        Self::new(state, channel, note, &facts)
    }

    pub fn new(state: &ConfigState, channel: &str, note: &str, facts: &HostFacts) -> Self {
        let host = state.host();
        let tools = state.tools();
        Self {
            version: env!("CARGO_PKG_VERSION"),
            tools: ToolId::ALL
                .iter()
                .map(|id| ToolView {
                    id: id.as_str(),
                    name: id.display_name(),
                    enabled: tools.is_enabled(*id),
                    placeholder: false,
                    detail: facts
                        .tool_details
                        .get(id.as_str())
                        .cloned()
                        .unwrap_or_default(),
                })
                .collect(),
            // host 已是副本, 直接搬字段.
            log_level: host.log.level,
            log_levels: LOG_LEVELS,
            catalog_mode: host.catalog.mode.as_str().to_owned(),
            catalog_modes: CATALOG_MODES,
            catalog_url_template: host.catalog.url_template,
            catalog_status: match host.catalog.mode {
                crate::CatalogMode::Disabled => "已禁用".to_owned(),
                crate::CatalogMode::CustomHttp => "自定义接口".to_owned(),
                crate::CatalogMode::Lua => "本地脚本".to_owned(),
                crate::CatalogMode::Community => "社区多源".to_owned(),
                crate::CatalogMode::Mock => "开发模式".to_owned(),
            },
            catalog_auto_dlc: host.catalog.auto_dlc,
            manifest_url: host.manifest.url,
            manifest_failover: host.manifest.failover,
            manifest_sources: MANIFEST_SOURCES,
            ipc_forge_mode: host.ticket.ipc_forge_mode,
            ipc_forge_modes: IPC_FORGE_MODES,
            stats_enable_api: host.stats.enable_api,
            cloud_enabled: host.cloud.enabled,
            cloud_mode: host.cloud.normalized_mode().to_owned(),
            cloud_modes: CLOUD_MODES,
            cloud_root: host.cloud.root,
            inject_enabled: host.inject.enabled,
            inject_library_x64: host.inject.library_x64,
            inject_library_x86: host.inject.library_x86,
            owned_count: state.owned_count(),
            epoch: state.rules_epoch(),
            channel: channel.to_owned(),
            note: note.to_owned(),
            update_status: facts.update_status.clone(),
            about: ABOUT,
            managed: facts.managed.clone(),
            managed_names: facts.managed_names.clone(),
            managed_original_names: facts.managed_original_names.clone(),
            managed_capsules: facts.managed_capsules.clone(),
            managed_missing_dlc: facts.managed_missing_dlc.clone(),
            connect: ConnectSnapshot {
                enabled: tools.is_enabled(ToolId::Connect),
                mode: host.connect.mode.clone(),
                modes: CONNECT_MODES,
                bind_port: host.connect.bind_port,
                local_port: host.connect.local_port,
                room_name: host.connect.room_name.clone(),
                max_room_name_bytes: MAX_CONNECT_ROOM_NAME,
                max_chat_bytes: MAX_CONNECT_CHAT_BYTES,
                publish: host.connect.publish,
                status: if !tools.is_enabled(ToolId::Connect) {
                    "已关闭".to_owned()
                } else if facts.connect_runtime.active {
                    "已启动".to_owned()
                } else if facts.connect_runtime.error.is_empty() {
                    "待启动".to_owned()
                } else {
                    format!("启动失败: {}", facts.connect_runtime.error)
                },
                active: facts.connect_runtime.active,
                phase: facts.connect_runtime.phase.clone(),
                effective_mode: facts.connect_runtime.effective_mode.clone(),
                steam_id: facts.connect_runtime.steam_id.clone(),
                lobby_id: facts.connect_runtime.lobby_id.clone(),
                host_id: facts.connect_runtime.host_id.clone(),
                is_host: facts.connect_runtime.is_host,
                listening: facts.connect_runtime.listening,
                local_clients: facts.connect_runtime.local_clients,
                searching: facts.connect_runtime.searching,
                tun_ip: facts.connect_runtime.tun_ip.clone(),
                tun_device: facts.connect_runtime.tun_device.clone(),
                routes: facts.connect_runtime.routes.clone(),
                members: facts.connect_runtime.members.clone(),
                lobbies: facts.connect_runtime.lobbies.clone(),
                chat: facts.connect_runtime.chat.clone(),
                invite_lobby: facts.connect_runtime.invite_lobby.clone(),
                error: facts.connect_runtime.error.clone(),
            },
        }
    }
}

/// 一次扫描得到全部受管应用和其中只含 DLC 的应用, 调用方按 rules_revision 缓存.
pub fn managed_app_lists(state: &ConfigState, steam_root: &Path) -> (Vec<u32>, Vec<u32>) {
    let dir = ConfigState::default_lua_dir(steam_root);
    let mut managed = Vec::new();
    let mut dlc_only = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (managed, dlc_only);
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(managed_app_id_from_filename) else {
            continue;
        };
        if !state.with_rules(|r| r.is_owned(id)) {
            // 仅含 DLC 时主游戏不在规则里. 其他未加载的文件不计入列表.
            if !crate::catalog_add::is_dlc_only_lua_file(&entry.path()) {
                continue;
            }
            dlc_only.push(id);
        }
        managed.push(id);
    }
    for ids in [&mut managed, &mut dlc_only] {
        ids.sort_unstable();
        ids.dedup();
    }
    (managed, dlc_only)
}

pub fn managed_apps(state: &ConfigState, steam_root: &Path) -> Vec<u32> {
    managed_app_lists(state, steam_root).0
}

/// 只解锁了 DLC 的已拥有主游戏 (主游戏本身不在规则里).
pub fn dlc_only_apps(state: &ConfigState, steam_root: &Path) -> Vec<u32> {
    managed_app_lists(state, steam_root).1
}

/// 从 `730.lua` / `import_730.lua` / 旧版 `stt_730.lua` 这类文件名里取 730.
fn managed_app_id_from_filename(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".lua")?;
    // 旧版受管文件带 stt_ 前缀, 迁移后不再产生, 但读到仍认.
    if let Some(id) = stem.strip_prefix("stt_") {
        return id.parse().ok().filter(|v| *v != 0);
    }
    if let Some(rest) = stem.strip_prefix("import_") {
        let id_part = rest.split('_').next()?;
        return id_part.parse().ok().filter(|v| *v != 0);
    }
    // 纯数字文件名也认.
    if !stem.is_empty() && stem.chars().all(|c| c.is_ascii_digit()) {
        return stem.parse().ok().filter(|v| *v != 0);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_toml::HostConfig;

    #[test]
    fn snapshot_shares_cached_art_and_names() {
        let facts = HostFacts {
            managed_names: Arc::new(BTreeMap::from([(1, "sample".into())])),
            managed_original_names: Arc::new(BTreeMap::from([(1, "original".into())])),
            managed_capsules: Arc::new(BTreeMap::from([(1, "a".repeat(65_536))])),
            ..HostFacts::default()
        };
        let snap = ConfigSnapshot::new(&ConfigState::new(), "pipe", "", &facts);
        assert!(Arc::ptr_eq(&snap.managed_capsules, &facts.managed_capsules));
        assert!(Arc::ptr_eq(&snap.managed_names, &facts.managed_names));
        assert!(Arc::ptr_eq(
            &snap.managed_original_names,
            &facts.managed_original_names
        ));
    }

    #[cfg(feature = "lua")]
    #[test]
    fn managed_lists_only_our_own_files() {
        let root = tempfile::tempdir().unwrap();
        let dir = ConfigState::default_lua_dir(root.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("730.lua"), "addappid(730)\n").unwrap();
        std::fs::write(dir.join("mine.lua"), "addappid(777)\n").unwrap();

        let state = ConfigState::new();
        state.reload_lua_dirs(root.path());
        let snap = ConfigSnapshot::from_state(&state, root.path(), "pipe", "");
        assert_eq!(snap.managed, vec![730]);
    }

    #[cfg(feature = "lua")]
    #[test]
    fn legacy_stt_prefixed_files_are_still_managed() {
        let root = tempfile::tempdir().unwrap();
        let dir = ConfigState::default_lua_dir(root.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stt_730.lua"), "addappid(730)\n").unwrap();

        let state = ConfigState::new();
        state.reload_lua_dirs(root.path());
        let snap = ConfigSnapshot::from_state(&state, root.path(), "pipe", "");
        assert_eq!(snap.managed, vec![730]);
    }

    #[cfg(feature = "lua")]
    #[test]
    fn managed_skips_files_that_did_not_load() {
        let root = tempfile::tempdir().unwrap();
        let dir = ConfigState::default_lua_dir(root.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("730.lua"), "this is not lua ((\n").unwrap();

        let state = ConfigState::new();
        state.reload_lua_dirs(root.path());
        let snap = ConfigSnapshot::from_state(&state, root.path(), "pipe", "");
        assert!(snap.managed.is_empty());
    }

    #[cfg(feature = "lua")]
    #[test]
    fn managed_lists_dlc_only_files_and_dlc_only_apps_separates_them() {
        let root = tempfile::tempdir().unwrap();
        let dir = ConfigState::default_lua_dir(root.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("730.lua"), "addappid(730)\n").unwrap();
        std::fs::write(
            dir.join("42.lua"),
            format!(
                "{}\naddappid(500, 0)\n",
                crate::catalog_add::DLC_ONLY_LUA_HEADER
            ),
        )
        .unwrap();

        let state = ConfigState::new();
        state.reload_lua_dirs(root.path());
        let snap = ConfigSnapshot::from_state(&state, root.path(), "pipe", "");
        assert_eq!(snap.managed, vec![42, 730]);
        assert_eq!(crate::dlc_only_apps(&state, root.path()), vec![42]);
        assert!(!state.with_rules(|r| r.is_owned(42)));
        assert!(state.with_rules(|r| r.is_owned(500)));
    }

    #[test]
    fn tool_detail_comes_from_the_host() {
        let state = ConfigState::new();
        let mut facts = HostFacts::default();
        facts
            .tool_details
            .insert("library_ux", "缺 pattern, 已降级".into());
        let snap = ConfigSnapshot::new(&state, "pipe", "", &facts);
        let ux = snap.tools.iter().find(|t| t.id == "library_ux").unwrap();
        assert_eq!(ux.detail, "缺 pattern, 已降级");
    }

    #[test]
    fn snapshot_carries_about() {
        let state = ConfigState::new();
        let snap = ConfigSnapshot::from_state(&state, Path::new("C:/steam"), "pipe", "");
        assert!(snap
            .about
            .iter()
            .any(|(label, text)| *label == "开源组件" && text.contains("Preact")));
        assert!(snap.about.iter().any(
            |(label, text)| *label == "免责声明" && text.contains("严禁用于任何形式的商业用途")
        ));
        assert!(snap
            .about
            .iter()
            .any(|(label, text)| *label == "参考项目" && text.contains("ConnectTool")));
    }

    #[test]
    fn snapshot_lists_every_tool() {
        let state = ConfigState::new();
        let snap = ConfigSnapshot::from_state(&state, Path::new("C:/steam"), "pipe", "");
        assert_eq!(snap.tools.len(), ToolId::ALL.len());
        let ui = snap.tools.iter().find(|t| t.id == "config_ui").unwrap();
        assert!(ui.enabled);
        let accel = snap.tools.iter().find(|t| t.id == "store_accel").unwrap();
        assert!(!accel.enabled);
        assert!(!accel.placeholder);
        let download = snap.tools.iter().find(|t| t.id == "download_kit").unwrap();
        assert!(download.enabled);
        assert!(!download.placeholder);
    }

    #[test]
    fn snapshot_follows_host_config() {
        let state = ConfigState::new();
        state.apply_host(
            HostConfig::parse_str(
                "[tools.enabled]\nlibrary_ux = false\n\n[catalog]\nmode = \"mock\"\n\n[manifest]\nurl = \"wudrm\"\n",
            )
            .unwrap(),
        );
        let snap = ConfigSnapshot::from_state(&state, Path::new("C:/steam"), "pipe", "saved");
        assert!(
            !snap
                .tools
                .iter()
                .find(|t| t.id == "library_ux")
                .unwrap()
                .enabled
        );
        assert_eq!(snap.manifest_url, "wudrm");
        assert_eq!(snap.catalog_mode, "mock");
        assert!(snap.catalog_status.contains("开发模式"));
        assert!(snap.catalog_auto_dlc, "auto_dlc 默认开");
        assert_eq!(snap.note, "saved");
    }

    #[test]
    fn snapshot_reflects_auto_dlc_off() {
        let state = ConfigState::new();
        state.apply_host(
            HostConfig::parse_str("[catalog]\nmode = \"mock\"\nauto_dlc = false\n").unwrap(),
        );
        let snap = ConfigSnapshot::from_state(&state, Path::new("C:/steam"), "pipe", "");
        assert!(!snap.catalog_auto_dlc);
    }

    #[test]
    fn snapshot_reflects_ipc_forge_mode() {
        let state = ConfigState::new();
        let snap = ConfigSnapshot::from_state(&state, Path::new("C:/steam"), "pipe", "");
        assert_eq!(snap.ipc_forge_mode, "forge");
        assert_eq!(snap.ipc_forge_modes, ["off", "record", "forge"]);

        state.apply_host(HostConfig::parse_str("[ticket]\nipc_forge_mode = \"record\"\n").unwrap());
        let snap = ConfigSnapshot::from_state(&state, Path::new("C:/steam"), "pipe", "");
        assert_eq!(snap.ipc_forge_mode, "record");
    }

    #[test]
    fn snapshot_reflects_ecosystem_sections() {
        let state = ConfigState::new();
        let snap = ConfigSnapshot::from_state(&state, Path::new("C:/steam"), "pipe", "");
        assert!(snap.stats_enable_api);
        assert!(snap.cloud_enabled);
        assert_eq!(snap.cloud_mode, "steam760");
        assert_eq!(snap.cloud_modes, ["local", "steam760"]);
        assert!(snap.cloud_root.is_empty());
        assert!(!snap.inject_enabled);

        state.apply_host(
            HostConfig::parse_str(
                "[stats]\nenable_api = false\n\n[cloud]\nenabled = false\nmode = \"native\"\nroot = \"saves\"\n\n[inject]\nenabled = true\nlibrary_x64 = \"x64.dll\"\n",
            )
            .unwrap(),
        );
        let snap = ConfigSnapshot::from_state(&state, Path::new("C:/steam"), "pipe", "");
        assert!(!snap.stats_enable_api);
        assert!(!snap.cloud_enabled);
        assert_eq!(snap.cloud_mode, "local");
        assert_eq!(snap.cloud_root, "saves");
        assert!(snap.inject_enabled);
        assert_eq!(snap.inject_library_x64, "x64.dll");
    }

    #[test]
    fn snapshot_carries_missing_dlc_map_from_facts() {
        let state = ConfigState::new();
        let facts = HostFacts {
            managed_missing_dlc: BTreeMap::from([(730, 3)]),
            ..HostFacts::default()
        };
        let snap = ConfigSnapshot::new(&state, "pipe", "", &facts);
        assert_eq!(snap.managed_missing_dlc.get(&730), Some(&3));
        // 不带宿主补给时为空表.
        assert!(
            ConfigSnapshot::from_state(&state, Path::new("C:/steam"), "pipe", "")
                .managed_missing_dlc
                .is_empty()
        );
    }

    #[test]
    fn snapshot_reflects_connect_section_and_runtime() {
        let state = ConfigState::new();
        let snap = ConfigSnapshot::from_state(&state, Path::new("fixture-root"), "pipe", "");
        assert!(!snap.connect.enabled);
        assert_eq!(snap.connect.status, "已关闭");
        assert_eq!(snap.connect.mode, "tcp");
        assert!(snap.connect.modes.contains(&"tcp"));
        assert!(snap.connect.modes.contains(&"tun"));
        assert_eq!(snap.connect.bind_port, 8888);
        assert_eq!(snap.connect.local_port, 25565);
        assert_eq!(snap.connect.max_room_name_bytes, MAX_CONNECT_ROOM_NAME);
        assert_eq!(snap.connect.max_chat_bytes, MAX_CONNECT_CHAT_BYTES);
        assert!(snap.connect.publish);

        state.apply_host(
            HostConfig::parse_str(
                "[tools.enabled]\nconnect = true\n\n[connect]\nbind_port = 9000\nlocal_port = 25566\nroom_name = \"联机房\"\npublish = false\n",
            )
            .unwrap(),
        );
        let facts = HostFacts {
            connect_runtime: ConnectRuntimeFacts {
                active: true,
                phase: "joined".into(),
                effective_mode: "tcp".into(),
                steam_id: "7656119".into(),
                lobby_id: "109775".into(),
                host_id: "7656119".into(),
                is_host: true,
                listening: true,
                local_clients: 2,
                tun_ip: "10.0.0.7".into(),
                routes: vec![ConnectTunRouteView {
                    ip: "10.0.0.7".into(),
                    steam_id: "7656119".into(),
                    name: "Qiao".into(),
                    is_local: true,
                }],
                members: vec![
                    ConnectMemberView {
                        steam_id: "7656119".into(),
                        name: "Qiao".into(),
                        link: None,
                    },
                    ConnectMemberView {
                        steam_id: "2".into(),
                        name: "Lin".into(),
                        link: Some(ConnectLinkView {
                            relayed: Some(false),
                            ping_ms: Some(21),
                            queue_ms: Some(0),
                            limit_exceeded: 3,
                            ..Default::default()
                        }),
                    },
                ],
                ..ConnectRuntimeFacts::default()
            },
            ..HostFacts::default()
        };
        let snap = ConfigSnapshot::new(&state, "pipe", "", &facts);
        assert!(snap.connect.enabled);
        assert_eq!(snap.connect.status, "已启动");
        assert_eq!(snap.connect.bind_port, 9000);
        assert_eq!(snap.connect.local_port, 25566);
        assert_eq!(snap.connect.room_name, "联机房");
        assert!(!snap.connect.publish);
        assert!(snap.connect.active);
        assert!(snap.connect.is_host);
        assert_eq!(snap.connect.phase, "joined");
        assert_eq!(snap.connect.effective_mode, "tcp");
        assert_eq!(snap.connect.lobby_id, "109775");
        assert_eq!(snap.connect.members.len(), 2);
        assert_eq!(snap.connect.members[0].name, "Qiao");
        assert!(snap.connect.members[0].link.is_none());
        let link = snap.connect.members[1].link.unwrap();
        assert_eq!(link.ping_ms, Some(21));
        assert_eq!(link.queue_ms, Some(0));
        assert_eq!(link.limit_exceeded, 3);
        assert_eq!(snap.connect.tun_ip, "10.0.0.7");
        assert_eq!(snap.connect.routes.len(), 1);
        assert!(snap.connect.routes[0].is_local);
    }

    #[test]
    fn snapshot_connect_reports_runtime_error() {
        let state = ConfigState::new();
        state.apply_host(HostConfig::parse_str("[tools.enabled]\nconnect = true\n").unwrap());
        let facts = HostFacts {
            connect_runtime: ConnectRuntimeFacts {
                error: "SteamAPI_Init 失败".into(),
                ..ConnectRuntimeFacts::default()
            },
            ..HostFacts::default()
        };
        let snap = ConfigSnapshot::new(&state, "pipe", "", &facts);
        assert_eq!(snap.connect.status, "启动失败: SteamAPI_Init 失败");
    }
}
