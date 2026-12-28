//! 入库清单包: 优先提取本机真实 Steam 数据, 缺失回退现有入库 lua, 打成可分享 zip.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use stt_core::{AppId, CatalogBundle, DepotId, ManifestOverride};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::appinfo::app_names;
use crate::catalog_add::{format_catalog_lua, is_valid_depot_key, manifest_file_name};
use crate::error::{ConfigError, Result};
use crate::lua_dsl::eval_lua_to_bundle_readonly;
use crate::lua_load::list_lua_files;

const MAX_LUA_BYTES: u64 = 2 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 32 * 1024 * 1024;
const MAX_APP_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CONFIG_VDF_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DEPOT_ENTRIES: usize = 4096;
const MAX_VDF_DEPTH: usize = 64;
const PACKAGE_FORMAT: &str = "steamtools-manifest-package/1";

/// 清单包数据来源.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportSource {
    /// 来自本机真实 Steam 安装数据.
    SteamLocal,
    /// 来自现有入库 lua / 本地清单.
    Managed,
}

impl ExportSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SteamLocal => "steam_local",
            Self::Managed => "managed",
        }
    }

    const fn note_label(self) -> &'static str {
        match self {
            Self::SteamLocal => "本机 Steam 数据",
            Self::Managed => "现有入库数据",
        }
    }
}

/// 导出结果.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPackageOutcome {
    pub app_id: AppId,
    pub name: String,
    pub path: PathBuf,
    pub source: ExportSource,
    pub apps: usize,
    pub manifest_files: usize,
    pub keys_from_real: usize,
    pub missing_keys: Vec<DepotId>,
    pub missing_manifests: Vec<DepotId>,
}

impl ExportPackageOutcome {
    pub fn source_label(&self) -> &'static str {
        self.source.note_label()
    }

    pub fn summary_line(&self) -> String {
        format!(
            "package_export=ok app={} source={} path={} manifests={} keys_real={} missing_keys={} missing_manifests={}",
            self.app_id,
            self.source.as_str(),
            self.path.display(),
            self.manifest_files,
            self.keys_from_real,
            id_list(&self.missing_keys),
            id_list(&self.missing_manifests)
        )
    }

    pub fn note_line(&self) -> String {
        let mut note = format!(
            "已导出清单包 ({}) {}: {}",
            self.source.note_label(),
            self.name,
            self.path.display()
        );
        let mut extra = Vec::new();
        if self.manifest_files > 0 {
            extra.push(format!("{} 个 manifest", self.manifest_files));
        }
        if self.keys_from_real > 0 {
            extra.push(format!("{} 个本机密钥", self.keys_from_real));
        }
        if !self.missing_keys.is_empty() {
            extra.push(format!("缺密钥 {}", id_list(&self.missing_keys)));
        }
        if !self.missing_manifests.is_empty() {
            extra.push(format!("缺 manifest {}", id_list(&self.missing_manifests)));
        }
        if !extra.is_empty() {
            note.push_str(&format!(" ({})", extra.join(", ")));
        }
        note
    }
}

fn id_list(ids: &[DepotId]) -> String {
    if ids.is_empty() {
        "-".to_owned()
    } else {
        ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalDepot {
    depot_id: DepotId,
    manifest_gid: u64,
    size: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct LocalInstall {
    name: Option<String>,
    build_id: Option<String>,
    depots: Vec<LocalDepot>,
}

#[derive(Debug, Clone, PartialEq)]
enum VdfValue {
    Str(String),
    Map(VdfMap),
}

type VdfMap = BTreeMap<String, VdfValue>;

/// 导出指定 app 的清单包 zip.
///
/// `prefer_local` 为真时优先用本机真实安装数据; 本机 `config.vdf` 有真实 key 时也优先本机.
/// `real_key` 由宿主提供, 用于补充读取 Steam ConfigStore 里的真实 depot key.
pub fn export_app_package(
    steam_root: &Path,
    app_id: AppId,
    lua_dirs: &[PathBuf],
    prefer_local: bool,
    real_key: Option<fn(DepotId) -> Option<String>>,
) -> Result<ExportPackageOutcome> {
    if app_id == 0 {
        return Err(ConfigError::Invalid("appid 无效".into()));
    }
    let local = read_local_install(steam_root, app_id);
    let has_local = local.as_ref().is_some_and(|item| !item.depots.is_empty());
    let managed = load_managed_bundle(lua_dirs, app_id);
    let local_keys = if has_local {
        read_config_depot_keys(steam_root)
    } else {
        BTreeMap::new()
    };
    let local_has_real_keys = local.as_ref().is_some_and(|install| {
        install
            .depots
            .iter()
            .any(|depot| local_keys.contains_key(&depot.depot_id))
    });
    let use_local = has_local && (prefer_local || managed.is_none() || local_has_real_keys);
    if !use_local && managed.is_none() {
        return Err(ConfigError::Invalid(
            "没有可导出的清单数据 (未安装且未入库)".into(),
        ));
    }

    let mut bundle = managed.unwrap_or_default();
    strip_private_fields(&mut bundle);
    let dirs = depotcache_dirs(steam_root);
    let mut keys_from_real = 0usize;
    let source = if use_local {
        if let Some(install) = local.as_ref() {
            keys_from_real =
                apply_local_install(&mut bundle, app_id, install, real_key, &local_keys, &dirs);
        }
        ExportSource::SteamLocal
    } else {
        if !bundle.apps.contains(&app_id) {
            bundle.apps.push(app_id);
        }
        ExportSource::Managed
    };
    if !bundle.apps.contains(&app_id) {
        bundle.apps.push(app_id);
    }
    ensure_export_depots(&mut bundle, app_id);

    let local_name = local.as_ref().and_then(|item| item.name.clone());
    let name = local_name.or_else(|| app_names(steam_root, &[app_id]).remove(&app_id));
    let display_name = name.clone().unwrap_or_else(|| format!("App {app_id}"));

    let (manifest_entries, missing_manifests) = collect_manifest_blobs(&bundle, &dirs);
    let missing_keys = collect_missing_keys(&bundle);
    let manifest_files = manifest_entries.len();
    let lua = format_catalog_lua(app_id, &bundle);
    let build_id = local
        .as_ref()
        .and_then(|item| item.build_id.clone())
        .unwrap_or_default();
    let meta = package_json(&PackageMeta {
        app_id,
        name: &display_name,
        source,
        build_id: &build_id,
        manifest_files,
        keys_from_real,
        missing_keys: &missing_keys,
        missing_manifests: &missing_manifests,
    });

    let exports_dir = stt_platform::ensure_data_dir(steam_root)
        .map_err(|source| ConfigError::Io {
            path: stt_platform::data_dir(steam_root),
            source,
        })?
        .join("exports");
    std::fs::create_dir_all(&exports_dir).map_err(|source| ConfigError::Io {
        path: exports_dir.clone(),
        source,
    })?;
    let stem_name = name
        .as_deref()
        .map(sanitize_file_part)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| format!("app_{app_id}"));
    let path = exports_dir.join(format!("{app_id}_{stem_name}.zip"));
    write_package_zip(
        &path,
        &format!("{app_id}.lua"),
        &lua,
        &manifest_entries,
        &meta,
    )?;

    Ok(ExportPackageOutcome {
        app_id,
        name: display_name,
        path,
        source,
        apps: bundle.apps.len(),
        manifest_files,
        keys_from_real,
        missing_keys,
        missing_manifests,
    })
}

fn strip_private_fields(bundle: &mut CatalogBundle) {
    bundle.app_tickets.clear();
    bundle.etickets.clear();
    bundle.steam_ids.clear();
    bundle.legacy_cd_keys.clear();
}

fn ensure_export_depots(bundle: &mut CatalogBundle, app_id: AppId) {
    let mut extra: Vec<DepotId> = bundle
        .manifests
        .keys()
        .copied()
        .chain(bundle.depot_keys.keys().copied())
        .filter(|depot_id| !bundle.apps.contains(depot_id))
        .collect();
    extra.sort_unstable();
    extra.dedup();
    let depots = bundle.app_depots.entry(app_id).or_default();
    for depot_id in extra {
        if !depots.contains(&depot_id) {
            depots.push(depot_id);
        }
    }
}

fn apply_local_install(
    bundle: &mut CatalogBundle,
    app_id: AppId,
    install: &LocalInstall,
    real_key: Option<fn(DepotId) -> Option<String>>,
    local_keys: &BTreeMap<DepotId, String>,
    dirs: &[PathBuf],
) -> usize {
    if !bundle.apps.contains(&app_id) {
        bundle.apps.push(app_id);
    }
    let install_ids: BTreeSet<DepotId> =
        install.depots.iter().map(|depot| depot.depot_id).collect();
    bundle
        .app_depots
        .insert(app_id, install_ids.iter().copied().collect());
    let mut real_count = 0usize;
    for depot in &install.depots {
        let local_manifest = manifest_file_exists(dirs, depot.depot_id, depot.manifest_gid);
        if local_manifest || !bundle.manifests.contains_key(&depot.depot_id) {
            bundle.manifests.insert(
                depot.depot_id,
                ManifestOverride {
                    manifest_gid: depot.manifest_gid,
                    size: depot.size,
                },
            );
        }
        let key = real_key
            .and_then(|lookup| lookup(depot.depot_id))
            .filter(|key| is_valid_depot_key(&key.trim().to_ascii_lowercase()))
            .or_else(|| local_keys.get(&depot.depot_id).cloned());
        if let Some(key) = key {
            let key = key.trim().to_ascii_lowercase();
            if is_valid_depot_key(&key) {
                bundle.depot_keys.insert(depot.depot_id, key);
                real_count += 1;
            }
        }
    }
    bundle
        .manifests
        .retain(|depot_id, _| install_ids.contains(depot_id));
    bundle
        .depot_keys
        .retain(|depot_id, _| install_ids.contains(depot_id));
    real_count
}

fn read_config_depot_keys(steam_root: &Path) -> BTreeMap<DepotId, String> {
    let path = steam_root.join("config").join("config.vdf");
    let Ok(meta) = std::fs::metadata(&path) else {
        return BTreeMap::new();
    };
    if meta.len() == 0 || meta.len() > MAX_CONFIG_VDF_BYTES {
        return BTreeMap::new();
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    let Some(doc) = parse_vdf(&text) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    if let Some(depots) = config_depots_map(&doc) {
        collect_config_depot_keys(depots, &mut out);
    }
    out
}

fn config_depots_map(doc: &VdfMap) -> Option<&VdfMap> {
    let mut current = doc;
    for key in ["installconfigstore", "software", "valve", "steam", "depots"] {
        current = vdf_map(current, key)?;
    }
    Some(current)
}

fn collect_config_depot_keys(map: &VdfMap, out: &mut BTreeMap<DepotId, String>) {
    for (key, value) in map {
        let Ok(depot_id) = key.parse::<DepotId>() else {
            continue;
        };
        if depot_id == 0 {
            continue;
        }
        let VdfValue::Map(entry) = value else {
            continue;
        };
        let Some(key_hex) = vdf_str(entry, "decryptionkey") else {
            continue;
        };
        let key_hex = key_hex.trim().to_ascii_lowercase();
        if is_valid_depot_key(&key_hex) {
            out.insert(depot_id, key_hex);
        }
        if out.len() >= MAX_DEPOT_ENTRIES {
            break;
        }
    }
}

fn collect_manifest_blobs(
    bundle: &CatalogBundle,
    dirs: &[PathBuf],
) -> (Vec<(String, Vec<u8>)>, Vec<DepotId>) {
    let mut entries = Vec::new();
    let mut missing = Vec::new();
    let mut depots: Vec<(&DepotId, &ManifestOverride)> = bundle.manifests.iter().collect();
    depots.sort_unstable_by_key(|(depot, _)| **depot);
    for (depot_id, over) in depots {
        let name = manifest_file_name(*depot_id, over.manifest_gid);
        if let Some(bytes) = find_manifest_bytes(dirs, *depot_id, over.manifest_gid) {
            entries.push((name, bytes));
        } else {
            missing.push(*depot_id);
        }
    }
    (entries, missing)
}

fn collect_missing_keys(bundle: &CatalogBundle) -> Vec<DepotId> {
    let mut depots: BTreeSet<DepotId> = bundle.manifests.keys().copied().collect();
    for depot_id in bundle.app_depots.values().flatten().copied() {
        if bundle.manifests.contains_key(&depot_id) {
            depots.insert(depot_id);
        }
    }
    depots
        .into_iter()
        .filter(|depot_id| {
            !bundle
                .depot_keys
                .get(depot_id)
                .is_some_and(|key| is_valid_depot_key(key))
        })
        .collect()
}

fn find_manifest_bytes(dirs: &[PathBuf], depot_id: DepotId, manifest_gid: u64) -> Option<Vec<u8>> {
    let name = manifest_file_name(depot_id, manifest_gid);
    for dir in dirs {
        let path = dir.join(&name);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.len() == 0 || meta.len() > MAX_MANIFEST_BYTES {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            if !bytes.is_empty() && bytes.len() as u64 <= MAX_MANIFEST_BYTES {
                return Some(bytes);
            }
        }
    }
    None
}

fn manifest_file_exists(dirs: &[PathBuf], depot_id: DepotId, manifest_gid: u64) -> bool {
    let name = manifest_file_name(depot_id, manifest_gid);
    dirs.iter().any(|dir| {
        std::fs::metadata(dir.join(&name))
            .is_ok_and(|meta| meta.len() > 0 && meta.len() <= MAX_MANIFEST_BYTES)
    })
}

fn load_managed_bundle(lua_dirs: &[PathBuf], app_id: AppId) -> Option<CatalogBundle> {
    let candidates = app_lua_candidates(lua_dirs, app_id);
    for path in &candidates {
        if let Some(bundle) = try_load_bundle(path, app_id) {
            return Some(bundle);
        }
    }
    for dir in lua_dirs {
        for path in list_lua_files(dir) {
            if candidates.iter().any(|candidate| candidate == &path) {
                continue;
            }
            if let Some(bundle) = try_load_bundle(&path, app_id) {
                return Some(bundle);
            }
        }
    }
    None
}

fn app_lua_candidates(lua_dirs: &[PathBuf], app_id: AppId) -> Vec<PathBuf> {
    let names = [
        format!("{app_id}.lua"),
        format!("import_{app_id}.lua"),
        // 旧版受管文件带 stt_ 前缀, 迁移前仍能导出.
        format!("stt_{app_id}.lua"),
    ];
    let mut out = Vec::new();
    for dir in lua_dirs {
        for name in &names {
            let path = dir.join(name);
            if path.is_file() && !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}

fn try_load_bundle(path: &Path, app_id: AppId) -> Option<CatalogBundle> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_LUA_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let bundle = eval_lua_to_bundle_readonly(&text).ok()?;
    let mentions = bundle.apps.contains(&app_id) || bundle.app_depots.contains_key(&app_id);
    mentions.then_some(bundle)
}

fn depotcache_dirs(steam_root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    push_unique(&mut out, &mut seen, steam_root.join("depotcache"));
    push_unique(
        &mut out,
        &mut seen,
        steam_root.join("config").join("depotcache"),
    );
    for lib in library_roots(steam_root) {
        push_unique(
            &mut out,
            &mut seen,
            lib.join("steamapps").join("depotcache"),
        );
        push_unique(&mut out, &mut seen, lib.join("depotcache"));
    }
    out
}

fn push_unique(out: &mut Vec<PathBuf>, seen: &mut BTreeSet<String>, path: PathBuf) {
    let key = path.to_string_lossy().to_ascii_lowercase();
    if seen.insert(key) {
        out.push(path);
    }
}

fn library_roots(steam_root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    push_unique(&mut out, &mut seen, steam_root.to_path_buf());
    for rel in ["steamapps/libraryfolders.vdf", "config/libraryfolders.vdf"] {
        let path = steam_root.join(rel);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some(doc) = parse_vdf(&text) else {
            continue;
        };
        let mut values = Vec::new();
        collect_library_paths(&doc, &mut values);
        for value in values {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                push_unique(&mut out, &mut seen, PathBuf::from(trimmed));
            }
        }
    }
    out
}

fn collect_library_paths(map: &VdfMap, out: &mut Vec<String>) {
    for (key, value) in map {
        match value {
            VdfValue::Str(text) if key == "path" => out.push(text.clone()),
            VdfValue::Map(child) => collect_library_paths(child, out),
            _ => {}
        }
    }
    if let Some(lib) = vdf_map(map, "libraryfolders") {
        for (key, value) in lib {
            if key.chars().all(|ch| ch.is_ascii_digit()) {
                if let VdfValue::Str(text) = value {
                    out.push(text.clone());
                }
            }
        }
    }
}

fn read_local_install(steam_root: &Path, app_id: AppId) -> Option<LocalInstall> {
    for lib in library_roots(steam_root) {
        let path = lib
            .join("steamapps")
            .join(format!("appmanifest_{app_id}.acf"));
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.len() == 0 || meta.len() > MAX_APP_MANIFEST_BYTES {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some(root) = parse_vdf(&text) else {
            continue;
        };
        let state = vdf_map(&root, "appstate").unwrap_or(&root);
        let name = vdf_str(state, "name")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let build_id = vdf_str(state, "buildid").map(str::to_owned);
        let depots = parse_installed_depots(state);
        return Some(LocalInstall {
            name,
            build_id,
            depots,
        });
    }
    None
}

fn parse_installed_depots(state: &VdfMap) -> Vec<LocalDepot> {
    let mut depots = Vec::new();
    if let Some(map) = vdf_map(state, "installeddepots") {
        for (key, value) in map {
            let Ok(depot_id) = key.parse::<DepotId>() else {
                continue;
            };
            if depot_id == 0 {
                continue;
            }
            let VdfValue::Map(entry) = value else {
                continue;
            };
            let Some(gid) = vdf_str(entry, "manifest")
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|gid| *gid != 0)
            else {
                continue;
            };
            let size = vdf_str(entry, "size")
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or(0);
            depots.push(LocalDepot {
                depot_id,
                manifest_gid: gid,
                size,
            });
            if depots.len() >= MAX_DEPOT_ENTRIES {
                break;
            }
        }
    }
    if depots.is_empty() {
        if let Some(map) = vdf_map(state, "mounteddepots") {
            for (key, value) in map {
                let Ok(depot_id) = key.parse::<DepotId>() else {
                    continue;
                };
                let VdfValue::Str(gid_text) = value else {
                    continue;
                };
                let Some(gid) = gid_text.trim().parse::<u64>().ok().filter(|gid| *gid != 0) else {
                    continue;
                };
                if depot_id != 0 {
                    depots.push(LocalDepot {
                        depot_id,
                        manifest_gid: gid,
                        size: 0,
                    });
                }
                if depots.len() >= MAX_DEPOT_ENTRIES {
                    break;
                }
            }
        }
    }
    depots.sort_by_key(|depot| depot.depot_id);
    depots.dedup_by_key(|depot| depot.depot_id);
    depots
}

fn vdf_map<'a>(map: &'a VdfMap, key: &str) -> Option<&'a VdfMap> {
    match map.get(key)? {
        VdfValue::Map(child) => Some(child),
        VdfValue::Str(_) => None,
    }
}

fn vdf_str<'a>(map: &'a VdfMap, key: &str) -> Option<&'a str> {
    match map.get(key)? {
        VdfValue::Str(value) => Some(value.as_str()),
        VdfValue::Map(_) => None,
    }
}

fn parse_vdf(text: &str) -> Option<VdfMap> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut parser = VdfParser {
        data: text.as_bytes(),
        pos: 0,
    };
    parser.parse_document()
}

struct VdfParser<'a> {
    data: &'a [u8],
    pos: usize,
}

impl VdfParser<'_> {
    fn skip_trivia(&mut self) {
        loop {
            while self.pos < self.data.len() && self.data[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if self.pos + 1 < self.data.len()
                && self.data[self.pos] == b'/'
                && self.data[self.pos + 1] == b'/'
            {
                while self.pos < self.data.len() && self.data[self.pos] != b'\n' {
                    self.pos += 1;
                }
                continue;
            }
            break;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_trivia();
        self.data.get(self.pos).copied()
    }

    fn parse_string(&mut self) -> Option<String> {
        self.skip_trivia();
        if self.data.get(self.pos) != Some(&b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        while self.pos < self.data.len() {
            let byte = self.data[self.pos];
            self.pos += 1;
            match byte {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let next = *self.data.get(self.pos)?;
                    self.pos += 1;
                    match next {
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'r' => out.push(b'\r'),
                        other => out.push(other),
                    }
                }
                other => out.push(other),
            }
        }
        None
    }

    fn parse_document(&mut self) -> Option<VdfMap> {
        let mut root = VdfMap::new();
        while self.peek().is_some() {
            if self.data[self.pos] == b'}' {
                self.pos += 1;
                continue;
            }
            let key = self.parse_string()?;
            let value = self.parse_value(0)?;
            root.insert(key.to_ascii_lowercase(), value);
        }
        Some(root)
    }

    fn parse_value(&mut self, depth: usize) -> Option<VdfValue> {
        match self.peek()? {
            b'{' => self.parse_map(depth + 1).map(VdfValue::Map),
            _ => self.parse_string().map(VdfValue::Str),
        }
    }

    fn parse_map(&mut self, depth: usize) -> Option<VdfMap> {
        if depth > MAX_VDF_DEPTH {
            return None;
        }
        if self.peek()? != b'{' {
            return None;
        }
        self.pos += 1;
        let mut map = VdfMap::new();
        loop {
            let next = self.peek()?;
            if next == b'}' {
                self.pos += 1;
                return Some(map);
            }
            let key = self.parse_string()?;
            let value = self.parse_value(depth)?;
            map.insert(key.to_ascii_lowercase(), value);
        }
    }
}

fn sanitize_file_part(name: &str) -> String {
    let mut out = String::new();
    for (count, ch) in name.chars().enumerate() {
        if count >= 48 {
            break;
        }
        let ch = if ch.is_control()
            || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        {
            '_'
        } else {
            ch
        };
        out.push(ch);
    }
    out.trim_matches(|ch: char| ch == ' ' || ch == '.')
        .to_owned()
}

struct PackageMeta<'a> {
    app_id: AppId,
    name: &'a str,
    source: ExportSource,
    build_id: &'a str,
    manifest_files: usize,
    keys_from_real: usize,
    missing_keys: &'a [DepotId],
    missing_manifests: &'a [DepotId],
}

fn package_json(meta: &PackageMeta<'_>) -> String {
    let missing_keys = meta
        .missing_keys
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let missing_manifests = meta
        .missing_manifests
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{{\n  \"format\": \"{PACKAGE_FORMAT}\",\n  \"app_id\": {},\n  \"name\": \"{}\",\n  \"source\": \"{}\",\n  \"build_id\": \"{}\",\n  \"manifest_count\": {},\n  \"keys_from_real\": {},\n  \"missing_keys\": [{missing_keys}],\n  \"missing_manifests\": [{missing_manifests}]\n}}\n",
        meta.app_id,
        json_escape(meta.name),
        meta.source.as_str(),
        json_escape(meta.build_id),
        meta.manifest_files,
        meta.keys_from_real
    )
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => out.push_str(&format!("\\u{:04x}", u32::from(ch))),
            ch => out.push(ch),
        }
    }
    out
}

fn write_package_zip(
    path: &Path,
    lua_name: &str,
    lua: &str,
    manifests: &[(String, Vec<u8>)],
    meta: &str,
) -> Result<()> {
    let mut tmp_name = path.file_name().unwrap_or_default().to_owned();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    let result = (|| -> std::io::Result<()> {
        let file = File::create(&tmp)?;
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file("package.json", options)
            .map_err(std::io::Error::other)?;
        zip.write_all(meta.as_bytes())?;
        zip.start_file(lua_name, options)
            .map_err(std::io::Error::other)?;
        zip.write_all(lua.as_bytes())?;
        for (name, bytes) in manifests {
            zip.start_file(format!("manifests/{name}"), options)
                .map_err(std::io::Error::other)?;
            zip.write_all(bytes)?;
        }
        zip.finish()?;
        Ok(())
    })();
    if let Err(source) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(ConfigError::Io { path: tmp, source });
    }
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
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
    use std::io::Read;

    fn read_zip(path: &Path) -> BTreeMap<String, Vec<u8>> {
        let file = File::open(path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut out = BTreeMap::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            let name = entry.name().to_owned();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            out.insert(name, bytes);
        }
        out
    }

    fn key(byte: u8) -> String {
        format!("{byte:02x}").repeat(32)
    }

    #[test]
    fn exports_managed_lua_and_manifest_without_private_fields() {
        let root = tempfile::tempdir().unwrap();
        let lua_dir = root.path().join("config").join("lua");
        std::fs::create_dir_all(&lua_dir).unwrap();
        let key = key(0xab);
        let body = format!(
            "addappid(42, 0)\naddappid(43, 0, \"{key}\")\nsetmanifestid(43, \"99\", 123)\nsetappticket(42, \"aabb\")\nseteticket(42, \"ccdd\")\nsetstat(42, \"76561198000000000\")\n"
        );
        std::fs::write(lua_dir.join("42.lua"), body).unwrap();
        let depotcache = root.path().join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        std::fs::write(depotcache.join("43_99.manifest"), b"manifest-bytes").unwrap();

        let outcome =
            export_app_package(root.path(), 42, std::slice::from_ref(&lua_dir), false, None)
                .unwrap();
        assert_eq!(outcome.source, ExportSource::Managed);
        assert_eq!(outcome.manifest_files, 1);
        assert_eq!(outcome.name, "App 42");
        assert!(
            outcome.path.ends_with("42_app_42.zip"),
            "{}",
            outcome.path.display()
        );

        let entries = read_zip(&outcome.path);
        let lua = String::from_utf8(entries["42.lua"].clone()).unwrap();
        assert!(lua.contains("addappid(42"), "{lua}");
        assert!(lua.contains("addappid(43, 0, \"abab"), "{lua}");
        assert!(lua.contains("setmanifestid(43, \"99\", 123)"), "{lua}");
        assert!(!lua.contains("setAppticket"), "{lua}");
        assert!(!lua.contains("setETicket"), "{lua}");
        assert!(!lua.contains("setStat"), "{lua}");
        assert_eq!(entries["manifests/43_99.manifest"], b"manifest-bytes");
        let meta = String::from_utf8(entries["package.json"].clone()).unwrap();
        assert!(meta.contains("\"source\": \"managed\""), "{meta}");
        assert!(meta.contains("\"manifest_count\": 1"), "{meta}");
        assert!(!meta.contains("76561198000000000"), "{meta}");
    }

    use std::cell::RefCell;
    thread_local! {
        static TEST_REAL_KEY: RefCell<Option<String>> = const { RefCell::new(None) };
    }
    fn test_real_key(depot_id: DepotId) -> Option<String> {
        (depot_id == 78)
            .then(|| TEST_REAL_KEY.with(|slot| slot.borrow().clone()))
            .flatten()
    }

    #[test]
    fn prefers_local_appmanifest_manifest_and_real_key() {
        let root = tempfile::tempdir().unwrap();
        let lua_dir = root.path().join("config").join("lua");
        std::fs::create_dir_all(&lua_dir).unwrap();
        let old_key = key(0x11);
        std::fs::write(
            lua_dir.join("77.lua"),
            format!("addappid(77)\naddappid(78, 0, \"{old_key}\")\nsetmanifestid(78, \"80\", 1)\nsetAppticket(77, \"aabb\")\n"),
        )
        .unwrap();

        let steamapps = root.path().join("steamapps");
        std::fs::create_dir_all(&steamapps).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_77.acf"),
            r#""AppState"
{
    "appid" "77"
    "name" "Example Game"
    "buildid" "1234"
    "InstalledDepots"
    {
        "78"
        {
            "manifest" "555"
            "size" "4096"
        }
    }
}
"#,
        )
        .unwrap();
        let depotcache = root.path().join("config").join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        std::fs::write(depotcache.join("78_555.manifest"), b"real-manifest").unwrap();

        let real_key = key(0xcd);
        TEST_REAL_KEY.with(|slot| *slot.borrow_mut() = Some(real_key.clone()));
        let outcome = export_app_package(
            root.path(),
            77,
            std::slice::from_ref(&lua_dir),
            true,
            Some(test_real_key),
        )
        .unwrap();
        assert_eq!(outcome.source, ExportSource::SteamLocal);
        assert_eq!(outcome.name, "Example Game");
        assert_eq!(outcome.manifest_files, 1);
        assert_eq!(outcome.keys_from_real, 1);
        assert!(outcome.path.ends_with("77_Example Game.zip"));

        let entries = read_zip(&outcome.path);
        let lua = String::from_utf8(entries["77.lua"].clone()).unwrap();
        assert!(
            lua.contains(&format!("addappid(78, 0, \"{real_key}\")")),
            "{lua}"
        );
        assert!(lua.contains("setmanifestid(78, \"555\", 4096)"), "{lua}");
        assert!(lua.contains("setappdepots(77, {78})"), "{lua}");
        assert!(!lua.contains("setAppticket"), "{lua}");
        assert_eq!(entries["manifests/78_555.manifest"], b"real-manifest");
        let meta = String::from_utf8(entries["package.json"].clone()).unwrap();
        assert!(meta.contains("\"source\": \"steam_local\""), "{meta}");
        assert!(meta.contains("\"build_id\": \"1234\""), "{meta}");
    }

    #[test]
    fn local_export_falls_back_to_managed_manifest_when_local_missing() {
        let root = tempfile::tempdir().unwrap();
        let lua_dir = root.path().join("config").join("lua");
        std::fs::create_dir_all(&lua_dir).unwrap();
        let old_key = key(0x22);
        std::fs::write(
            lua_dir.join("88.lua"),
            format!(
                "addappid(88)\naddappid(89, 0, \"{old_key}\")\nsetmanifestid(89, \"111\", 5)\n"
            ),
        )
        .unwrap();
        let depotcache = root.path().join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        std::fs::write(depotcache.join("89_111.manifest"), b"managed-manifest").unwrap();
        let steamapps = root.path().join("steamapps");
        std::fs::create_dir_all(&steamapps).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_88.acf"),
            "\"AppState\" { \"name\" \"Fallback\" \"InstalledDepots\" { \"89\" { \"manifest\" \"222\" \"size\" \"9\" } } }",
        )
        .unwrap();

        let outcome =
            export_app_package(root.path(), 88, std::slice::from_ref(&lua_dir), true, None)
                .unwrap();
        assert_eq!(outcome.source, ExportSource::SteamLocal);
        assert_eq!(outcome.manifest_files, 1);
        assert!(outcome.missing_manifests.is_empty(), "{outcome:?}");
        let entries = read_zip(&outcome.path);
        assert_eq!(entries["manifests/89_111.manifest"], b"managed-manifest");
        let lua = String::from_utf8(entries["88.lua"].clone()).unwrap();
        assert!(lua.contains("setmanifestid(89, \"111\", 5)"), "{lua}");
    }

    #[test]
    fn local_export_drops_managed_depots_not_installed() {
        let root = tempfile::tempdir().unwrap();
        let lua_dir = root.path().join("config").join("lua");
        std::fs::create_dir_all(&lua_dir).unwrap();
        let key78 = key(0x33);
        let key79 = key(0x44);
        std::fs::write(
            lua_dir.join("76.lua"),
            format!(
                "addappid(76)\naddappid(78, 0, \"{key78}\")\naddappid(79, 0, \"{key79}\")\nsetmanifestid(78, \"555\", 1)\nsetmanifestid(79, \"666\", 2)\n"
            ),
        )
        .unwrap();
        let depotcache = root.path().join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        std::fs::write(depotcache.join("78_555.manifest"), b"m78").unwrap();
        std::fs::write(depotcache.join("79_666.manifest"), b"m79").unwrap();
        let steamapps = root.path().join("steamapps");
        std::fs::create_dir_all(&steamapps).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_76.acf"),
            "\"AppState\" { \"name\" \"Only Installed\" \"InstalledDepots\" { \"78\" { \"manifest\" \"555\" \"size\" \"1\" } } }",
        )
        .unwrap();

        let outcome =
            export_app_package(root.path(), 76, std::slice::from_ref(&lua_dir), true, None)
                .unwrap();
        assert_eq!(outcome.source, ExportSource::SteamLocal);
        assert_eq!(outcome.manifest_files, 1);
        let entries = read_zip(&outcome.path);
        let lua = String::from_utf8(entries["76.lua"].clone()).unwrap();
        assert!(lua.contains("addappid(78"), "{lua}");
        assert!(!lua.contains("addappid(79"), "{lua}");
        assert!(!entries.contains_key("manifests/79_666.manifest"));
    }

    #[test]
    fn local_export_reads_depot_keys_from_config_vdf() {
        let root = tempfile::tempdir().unwrap();
        let steamapps = root.path().join("steamapps");
        std::fs::create_dir_all(&steamapps).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_66.acf"),
            "\"AppState\" { \"name\" \"Config Keys\" \"InstalledDepots\" { \"67\" { \"manifest\" \"888\" \"size\" \"1\" } } }",
        )
        .unwrap();
        let depotcache = root.path().join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        std::fs::write(depotcache.join("67_888.manifest"), b"m67").unwrap();
        let config_dir = root.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let key_hex = key(0x55);
        std::fs::write(
            config_dir.join("config.vdf"),
            format!(
                "\"InstallConfigStore\" {{ \"Software\" {{ \"Valve\" {{ \"Steam\" {{ \"depots\" {{ \"67\" {{ \"DecryptionKey\" \"{key_hex}\" }} }} }} }} }} }}"
            ),
        )
        .unwrap();

        let outcome = export_app_package(root.path(), 66, &[], true, None).unwrap();
        assert_eq!(outcome.source, ExportSource::SteamLocal);
        assert_eq!(outcome.keys_from_real, 1);
        assert!(outcome.missing_keys.is_empty(), "{outcome:?}");
        let entries = read_zip(&outcome.path);
        let lua = String::from_utf8(entries["66.lua"].clone()).unwrap();
        assert!(
            lua.contains(&format!("addappid(67, 0, \"{key_hex}\")")),
            "{lua}"
        );
    }

    #[test]
    fn local_config_keys_override_managed_even_without_license_flag() {
        let root = tempfile::tempdir().unwrap();
        let lua_dir = root.path().join("config").join("lua");
        std::fs::create_dir_all(&lua_dir).unwrap();
        let old_key = key(0x66);
        std::fs::write(
            lua_dir.join("65.lua"),
            format!(
                "addappid(65)\naddappid(68, 0, \"{old_key}\")\nsetmanifestid(68, \"111\", 1)\n"
            ),
        )
        .unwrap();
        let steamapps = root.path().join("steamapps");
        std::fs::create_dir_all(&steamapps).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_65.acf"),
            "\"AppState\" { \"name\" \"Real Owned\" \"InstalledDepots\" { \"68\" { \"manifest\" \"222\" \"size\" \"2\" } } }",
        )
        .unwrap();
        let depotcache = root.path().join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        std::fs::write(depotcache.join("68_222.manifest"), b"m222").unwrap();
        let config_dir = root.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let real_key = key(0x77);
        std::fs::write(
            config_dir.join("config.vdf"),
            format!(
                "\"InstallConfigStore\" {{ \"Software\" {{ \"Valve\" {{ \"Steam\" {{ \"depots\" {{ \"68\" {{ \"DecryptionKey\" \"{real_key}\" }} }} }} }} }} }}"
            ),
        )
        .unwrap();

        let outcome =
            export_app_package(root.path(), 65, std::slice::from_ref(&lua_dir), false, None)
                .unwrap();
        assert_eq!(outcome.source, ExportSource::SteamLocal);
        assert_eq!(outcome.keys_from_real, 1);
        let entries = read_zip(&outcome.path);
        let lua = String::from_utf8(entries["65.lua"].clone()).unwrap();
        assert!(
            lua.contains(&format!("addappid(68, 0, \"{real_key}\")")),
            "{lua}"
        );
        assert!(lua.contains("setmanifestid(68, \"222\", 2)"), "{lua}");
    }

    #[test]
    fn local_export_reports_missing_manifest_and_key() {
        let root = tempfile::tempdir().unwrap();
        let steamapps = root.path().join("steamapps");
        std::fs::create_dir_all(&steamapps).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_90.acf"),
            "\"AppState\" { \"name\" \"No Files\" \"InstalledDepots\" { \"91\" { \"manifest\" \"123\" \"size\" \"9\" } } }",
        )
        .unwrap();

        let outcome = export_app_package(
            root.path(),
            90,
            &[root.path().join("config").join("lua")],
            true,
            None,
        )
        .unwrap();
        assert_eq!(outcome.source, ExportSource::SteamLocal);
        assert_eq!(outcome.missing_keys, vec![91]);
        assert_eq!(outcome.missing_manifests, vec![91]);
        assert_eq!(outcome.manifest_files, 0);
        let note = outcome.note_line();
        assert!(note.contains("缺密钥 91"), "{note}");
        assert!(note.contains("缺 manifest 91"), "{note}");
    }

    #[test]
    fn libraryfolders_and_old_mounted_depots_parse() {
        let root = tempfile::tempdir().unwrap();
        let lib = root.path().join("otherlib");
        std::fs::create_dir_all(lib.join("steamapps")).unwrap();
        std::fs::create_dir_all(root.path().join("steamapps")).unwrap();
        std::fs::write(
            root.path().join("steamapps").join("libraryfolders.vdf"),
            format!(
                "\"libraryfolders\" {{ \"0\" {{ \"path\" \"{}\" }} }}",
                lib.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();
        std::fs::write(
            lib.join("steamapps").join("appmanifest_99.acf"),
            "\"AppState\" { \"name\" \"From Lib\" \"MountedDepots\" { \"100\" \"777\" } }",
        )
        .unwrap();

        let roots = library_roots(root.path());
        assert!(roots.contains(&lib), "{roots:?}");
        let install = read_local_install(root.path(), 99).unwrap();
        assert_eq!(install.name.as_deref(), Some("From Lib"));
        assert_eq!(
            install.depots,
            vec![LocalDepot {
                depot_id: 100,
                manifest_gid: 777,
                size: 0
            }]
        );
    }

    #[test]
    fn no_data_is_an_error() {
        let root = tempfile::tempdir().unwrap();
        let err = export_app_package(root.path(), 123, &[], true, None).unwrap_err();
        assert!(err.to_string().contains("没有可导出的清单数据"), "{err}");
    }
}
