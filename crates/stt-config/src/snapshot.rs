//! 配置页只读快照, 由宿主推给页面.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::intent::{CATALOG_MODES, CLOUD_MODES, IPC_FORGE_MODES, LOG_LEVELS, MANIFEST_SOURCES};
use crate::tools::ToolId;
use crate::ConfigState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolView {
    pub id: &'static str,
    pub name: &'static str,
    pub enabled: bool,
    /// 未实现的工具, 页面要标出来.
    pub placeholder: bool,
    /// 开着不等于跑起来了, 缺 pattern 时会降级.
    pub detail: String,
}

/// 宿主给的工具状态, id 对应一句话.
pub type ToolDetails = std::collections::HashMap<&'static str, String>;

/// 宿主才知道或不适合每轮重算的数据.
#[derive(Debug, Default, Clone)]
pub struct HostFacts {
    pub tool_details: ToolDetails,
    pub update_status: String,
    /// 我们入库的 app, 宿主按 epoch 缓存.
    pub managed: Vec<u32>,
    /// 找不到显示名时页面回退到 AppId.
    pub managed_names: BTreeMap<u32, String>,
    /// 本地已下载封面的绝对路径, 页面优先复用, 没有就不给条目.
    pub managed_capsules: BTreeMap<u32, String>,
    /// 没有条目表示还没审过.
    pub managed_missing_dlc: BTreeMap<u32, u32>,
}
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
    /// 云存档重定向开关, 模式, 库路径与 native 仓库根目录.
    pub cloud_enabled: bool,
    pub cloud_mode: String,
    pub cloud_modes: &'static [&'static str],
    pub cloud_library: String,
    pub cloud_root: String,
    /// 游戏进程注入开关与库路径.
    pub inject_enabled: bool,
    pub inject_library_x64: String,
    pub inject_library_x86: String,
    /// 额外目录, 默认目录单独放在 lua_dir.
    pub lua_paths: Vec<String>,
    pub lua_dir: String,
    pub owned_count: usize,
    pub epoch: u64,
    pub channel: String,
    pub note: String,
    pub update_status: String,
    /// 我们入库的 app, 升序, 库右键菜单靠它判断归属.
    pub managed: Vec<u32>,
    /// 只来自本机 appinfo 缓存.
    pub managed_names: BTreeMap<u32, String>,
    /// 本地已下载封面的绝对路径, 页面优先复用, 没有就不给条目.
    pub managed_capsules: BTreeMap<u32, String>,
    /// 只含已审过且确实缺 DLC 的, 页面据此显示补全入口.
    pub managed_missing_dlc: BTreeMap<u32, u32>,
}

impl ConfigSnapshot {
    /// 不带宿主补给的快照, 测试用.
    pub fn from_state(state: &ConfigState, steam_root: &Path, channel: &str, note: &str) -> Self {
        let facts = HostFacts {
            managed: managed_apps(state, steam_root),
            ..HostFacts::default()
        };
        let mut facts = facts;
        facts.managed_names = crate::app_names(steam_root, &facts.managed);
        facts.managed_capsules = crate::app_capsule_data_uris(steam_root, &facts.managed);
        Self::new(state, steam_root, channel, note, &facts)
    }

    pub fn new(
        state: &ConfigState,
        steam_root: &Path,
        channel: &str,
        note: &str,
        facts: &HostFacts,
    ) -> Self {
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
                    placeholder: id.is_placeholder(),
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
            cloud_mode: host.cloud.mode,
            cloud_modes: CLOUD_MODES,
            cloud_library: host.cloud.library,
            cloud_root: host.cloud.root,
            inject_enabled: host.inject.enabled,
            inject_library_x64: host.inject.library_x64,
            inject_library_x86: host.inject.library_x86,
            lua_paths: host.lua.paths,
            lua_dir: ConfigState::default_lua_dir(steam_root)
                .display()
                .to_string(),
            owned_count: state.owned_count(),
            epoch: state.rules_epoch(),
            channel: channel.to_owned(),
            note: note.to_owned(),
            update_status: facts.update_status.clone(),
            managed: facts.managed.clone(),
            managed_names: facts.managed_names.clone(),
            managed_capsules: facts.managed_capsules.clone(),
            managed_missing_dlc: facts.managed_missing_dlc.clone(),
        }
    }
}

/// 我们入库的 app, 按文件名认, 不按合并后的 owned.
/// 扫目录较贵, 调用方按 epoch 缓存.
pub fn managed_apps(state: &ConfigState, steam_root: &Path) -> Vec<u32> {
    let dir = ConfigState::default_lua_dir(steam_root);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut ids: Vec<u32> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let name = name.to_str()?;
            let id = managed_app_id_from_filename(name)?;
            // 文件在但没进规则, 说明 lua 没加载成功.
            state.with_rules(|r| r.is_owned(id)).then_some(id)
        })
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// 从 `stt_730.lua` 这类文件名里取 730.
fn managed_app_id_from_filename(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".lua")?;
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

    #[cfg(feature = "lua")]
    #[test]
    fn managed_lists_only_our_own_files() {
        let root = tempfile::tempdir().unwrap();
        let dir = ConfigState::default_lua_dir(root.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stt_730.lua"), "addappid(730)\n").unwrap();
        std::fs::write(dir.join("mine.lua"), "addappid(777)\n").unwrap();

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
        std::fs::write(dir.join("stt_730.lua"), "this is not lua ((\n").unwrap();

        let state = ConfigState::new();
        state.reload_lua_dirs(root.path());
        let snap = ConfigSnapshot::from_state(&state, root.path(), "pipe", "");
        assert!(snap.managed.is_empty());
    }

    #[test]
    fn tool_detail_comes_from_the_host() {
        let state = ConfigState::new();
        let mut facts = HostFacts::default();
        facts
            .tool_details
            .insert("library_ux", "缺 pattern, 已降级".into());
        let snap = ConfigSnapshot::new(&state, Path::new("C:/steam"), "pipe", "", &facts);
        let ux = snap.tools.iter().find(|t| t.id == "library_ux").unwrap();
        assert_eq!(ux.detail, "缺 pattern, 已降级");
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
        assert!(!snap.cloud_enabled);
        assert_eq!(snap.cloud_mode, "external");
        assert_eq!(snap.cloud_modes, ["external", "native"]);
        assert_eq!(snap.cloud_library, "cloud_redirect.dll");
        assert!(snap.cloud_root.is_empty());
        assert!(!snap.inject_enabled);

        state.apply_host(
            HostConfig::parse_str(
                "[stats]\nenable_api = false\n\n[cloud]\nenabled = true\nmode = \"native\"\nroot = \"saves\"\n\n[inject]\nenabled = true\nlibrary_x64 = \"x64.dll\"\n",
            )
            .unwrap(),
        );
        let snap = ConfigSnapshot::from_state(&state, Path::new("C:/steam"), "pipe", "");
        assert!(!snap.stats_enable_api);
        assert!(snap.cloud_enabled);
        assert_eq!(snap.cloud_mode, "native");
        assert_eq!(snap.cloud_root, "saves");
        assert_eq!(snap.cloud_library, "cloud_redirect.dll");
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
        let snap = ConfigSnapshot::new(&state, Path::new("C:/steam"), "pipe", "", &facts);
        assert_eq!(snap.managed_missing_dlc.get(&730), Some(&3));
        // 不带宿主补给时为空表.
        assert!(
            ConfigSnapshot::from_state(&state, Path::new("C:/steam"), "pipe", "")
                .managed_missing_dlc
                .is_empty()
        );
    }
}
