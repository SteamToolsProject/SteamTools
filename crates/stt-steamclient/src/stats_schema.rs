//! Steam 成就 schema 与本地解锁存档解析 (二进制 KeyValues).
//!
//! 对照上游 `StatsSchemaCache.cpp`: 只读 `<Steam>/appcache/stats` 下的
//! `UserGameStatsSchema_<appid>.bin` 与 `UserGameStats_<steamid3>_<appid>.bin`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use stt_core::AppId;

pub(crate) mod display;

const MAX_SCHEMA_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_DEPTH: usize = 24;
const MAX_NAME_BYTES: usize = 4096;
const MAX_NODES: usize = 65_536;

#[derive(Debug, Clone, PartialEq, Eq)]
enum KvKind {
    None,
    String(String),
    Int32(i32),
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct KvNode {
    name: String,
    kind: KvKind,
    children: Vec<KvNode>,
}

impl KvNode {
    fn find(&self, key: &str) -> Option<&KvNode> {
        self.children
            .iter()
            .find(|child| child.name.eq_ignore_ascii_case(key))
    }

    fn string_value(&self) -> Option<&str> {
        match &self.kind {
            KvKind::String(value) => Some(value.as_str()),
            _ => None,
        }
    }

    fn int32_value(&self) -> Option<i32> {
        match &self.kind {
            KvKind::Int32(value) => Some(*value),
            KvKind::String(value) => value.trim().parse::<i32>().ok(),
            _ => None,
        }
    }
}

struct KvReader<'a> {
    data: &'a [u8],
    pos: usize,
    nodes: usize,
}

impl<'a> KvReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            nodes: 0,
        }
    }

    fn read_u8(&mut self) -> Option<u8> {
        let byte = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(byte)
    }

    fn read_u32(&mut self) -> Option<u32> {
        let bytes = self.data.get(self.pos..self.pos.checked_add(4)?)?;
        self.pos += 4;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        let end = self.pos.checked_add(count)?;
        if end > self.data.len() {
            return None;
        }
        self.pos = end;
        Some(())
    }

    fn read_string(&mut self) -> Option<String> {
        let start = self.pos;
        let mut len = 0usize;
        loop {
            let byte = self.read_u8()?;
            if byte == 0 {
                break;
            }
            len += 1;
            if len > MAX_NAME_BYTES {
                return None;
            }
        }
        let bytes = self.data.get(start..start + len)?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    fn read_nodes(&mut self, out: &mut Vec<KvNode>, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        loop {
            let raw = self.read_u8()?;
            if raw == 8 {
                return Some(());
            }
            if raw > 8 {
                return None;
            }
            let name = self.read_string()?;
            let mut node = KvNode {
                name,
                kind: KvKind::None,
                children: Vec::new(),
            };
            match raw {
                0 => self.read_nodes(&mut node.children, depth + 1)?,
                1 => {
                    let value = self.read_string()?;
                    node.kind = KvKind::String(value);
                }
                2 => {
                    let value = self.read_u32()? as i32;
                    node.kind = KvKind::Int32(value);
                }
                3 | 6 | 7 => {
                    self.skip(4)?;
                    node.kind = KvKind::Other;
                }
                4 | 5 => {
                    self.skip(8)?;
                    node.kind = KvKind::Other;
                }
                _ => return None,
            }
            self.nodes += 1;
            if self.nodes > MAX_NODES {
                return None;
            }
            out.push(node);
        }
    }
}

fn parse_kv(data: &[u8]) -> Option<Vec<KvNode>> {
    if data.is_empty() {
        return None;
    }
    let mut reader = KvReader::new(data);
    let mut nodes = Vec::new();
    reader.read_nodes(&mut nodes, 0)?;
    Some(nodes)
}

fn read_kv_file(path: &Path) -> Option<Vec<KvNode>> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_SCHEMA_FILE_BYTES {
        return None;
    }
    let data = std::fs::read(path).ok()?;
    parse_kv(&data)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SchemaAchievement {
    pub stat_name: String,
    pub bit_index: u32,
    pub internal_name: String,
    pub restricted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AchievementSchema {
    pub achievements: Vec<SchemaAchievement>,
}

impl AchievementSchema {
    pub(crate) fn total(&self) -> u32 {
        self.achievements.len() as u32
    }
}

fn is_achievement_stat(stat: &KvNode) -> bool {
    if let Some(type_str) = stat.find("type").and_then(KvNode::string_value) {
        if type_str.eq_ignore_ascii_case("ACHIEVEMENTS")
            || type_str.eq_ignore_ascii_case("GROUPACHIEVEMENTS")
        {
            return true;
        }
    }
    matches!(
        stat.find("type_int").and_then(KvNode::int32_value),
        Some(4 | 5)
    )
}

fn restricted(node: &KvNode) -> bool {
    node.children.iter().any(|flag| {
        (flag.name.eq_ignore_ascii_case("permission") || flag.name.eq_ignore_ascii_case("archived"))
            && flag.int32_value() != Some(0)
    })
}

fn visit_achievements(
    root: &[KvNode],
    app_id: AppId,
    mut visit: impl FnMut(&KvNode, &KvNode, &str),
) {
    let app_name = app_id.to_string();
    let Some(app_node) = root
        .iter()
        .find(|node| node.name.eq_ignore_ascii_case(&app_name))
    else {
        return;
    };
    let Some(stats) = app_node.find("stats") else {
        return;
    };
    for stat in &stats.children {
        if !is_achievement_stat(stat) {
            continue;
        }
        let Some(bits) = stat.find("bits") else {
            continue;
        };
        for bit in &bits.children {
            let internal_name = bit
                .find("name")
                .and_then(KvNode::string_value)
                .unwrap_or_default();
            visit(stat, bit, internal_name);
        }
    }
}

fn collect_schema_achievements(root: &[KvNode], app_id: AppId) -> AchievementSchema {
    let mut schema = AchievementSchema::default();
    visit_achievements(root, app_id, |stat, bit, id| {
        schema.achievements.push(SchemaAchievement {
            stat_name: stat.name.clone(),
            bit_index: bit.name.trim().parse::<u32>().unwrap_or(0),
            internal_name: id.to_owned(),
            restricted: restricted(stat) || restricted(bit),
        });
    });
    schema
}

struct CachedSchema {
    mtime: Option<SystemTime>,
    schema: AchievementSchema,
}

static SCHEMA_CACHE: OnceLock<Mutex<HashMap<(PathBuf, AppId), CachedSchema>>> = OnceLock::new();

fn schema_cache() -> &'static Mutex<HashMap<(PathBuf, AppId), CachedSchema>> {
    SCHEMA_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn schema_path(steam_root: &Path, app_id: AppId) -> PathBuf {
    steam_root
        .join("appcache")
        .join("stats")
        .join(format!("UserGameStatsSchema_{app_id}.bin"))
}

/// 读取并缓存成就 schema; 文件不存在或畸形返回 None.
pub(crate) fn achievement_schema(steam_root: &Path, app_id: AppId) -> Option<AchievementSchema> {
    if app_id == 0 {
        return None;
    }
    let path = schema_path(steam_root, app_id);
    let mtime = std::fs::metadata(&path).ok()?.modified().ok();
    let cache_key = (path.clone(), app_id);
    {
        let cache = schema_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = cache.get(&cache_key) {
            if entry.mtime == mtime {
                return Some(entry.schema.clone());
            }
        }
    }
    let root = read_kv_file(&path)?;
    let schema = collect_schema_achievements(&root, app_id);
    let mut cache = schema_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    cache.insert(
        cache_key,
        CachedSchema {
            mtime,
            schema: schema.clone(),
        },
    );
    Some(schema)
}

/// 成就总数; 无 schema 返回 None.
pub(crate) fn achievement_total(steam_root: &Path, app_id: AppId) -> Option<u32> {
    let schema = achievement_schema(steam_root, app_id)?;
    let total = schema.total();
    (total > 0).then_some(total)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RealUnlock {
    pub unlocked: bool,
    pub unlock_time: u32,
}

fn find_archive_path(steam_root: &Path, app_id: AppId, steam_id3: u32) -> Option<PathBuf> {
    let dir = steam_root.join("appcache").join("stats");
    if steam_id3 != 0 {
        let candidate = dir.join(format!("UserGameStats_{steam_id3}_{app_id}.bin"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let suffix = format!("_{app_id}.bin");
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(&dir).ok()?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("UserGameStats_") || !name.ends_with(&suffix) {
            continue;
        }
        let middle = &name["UserGameStats_".len()..name.len() - suffix.len()];
        if middle.is_empty() || middle.eq_ignore_ascii_case("Schema") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let Ok(mtime) = metadata.modified() else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|(best_time, _)| mtime > *best_time)
        {
            best = Some((mtime, entry.path()));
        }
    }
    best.map(|(_, path)| path)
}

fn collect_stat_nodes<'a>(nodes: &'a [KvNode], out: &mut HashMap<String, &'a KvNode>) {
    for node in nodes {
        if !matches!(node.kind, KvKind::None) {
            continue;
        }
        if node.find("data").is_some()
            || node.find("pendingbits").is_some()
            || node.find("AchievementTimes").is_some()
        {
            out.insert(node.name.clone(), node);
        }
        collect_stat_nodes(&node.children, out);
    }
}

/// 读取本地解锁存档, 返回 internal_name -> 解锁状态; 无存档返回 None.
pub(crate) fn load_real_unlock_state(
    steam_root: &Path,
    app_id: AppId,
    steam_id3: u32,
    schema: &AchievementSchema,
) -> Option<HashMap<String, RealUnlock>> {
    if schema.achievements.is_empty() {
        return None;
    }
    let path = find_archive_path(steam_root, app_id, steam_id3)?;
    let root = read_kv_file(&path)?;
    let mut stat_nodes = HashMap::new();
    collect_stat_nodes(&root, &mut stat_nodes);
    let mut out = HashMap::new();
    for bit in &schema.achievements {
        let mut unlock = RealUnlock::default();
        if let Some(stat_node) = stat_nodes.get(&bit.stat_name) {
            let mut mask = 0u32;
            let mut has_mask = false;
            if let Some(pending) = stat_node.find("pendingbits").and_then(KvNode::int32_value) {
                mask = pending as u32;
                has_mask = true;
            }
            if let Some(data) = stat_node.find("data").and_then(KvNode::int32_value) {
                mask = data as u32;
                has_mask = true;
            }
            if has_mask {
                unlock.unlocked = ((mask >> (bit.bit_index & 31)) & 1) != 0;
            }
            if let Some(times) = stat_node.find("AchievementTimes") {
                let index = bit.bit_index.to_string();
                if let Some(time) = times.find(&index).and_then(KvNode::int32_value) {
                    unlock.unlock_time = time as u32;
                }
            }
        }
        if !bit.internal_name.is_empty() {
            out.insert(bit.internal_name.clone(), unlock);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv_string(out: &mut Vec<u8>, name: &str, value: &str) {
        out.push(1);
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.extend_from_slice(value.as_bytes());
        out.push(0);
    }

    fn kv_int(out: &mut Vec<u8>, name: &str, value: i32) {
        out.push(2);
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn kv_group(out: &mut Vec<u8>, name: &str, body: impl FnOnce(&mut Vec<u8>)) {
        out.push(0);
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        body(out);
        out.push(8);
    }

    fn sample_schema(app_id: u32) -> Vec<u8> {
        let mut out = Vec::new();
        kv_group(&mut out, &app_id.to_string(), |out| {
            kv_group(out, "stats", |out| {
                kv_group(out, "0", |out| {
                    kv_string(out, "type", "ACHIEVEMENTS");
                    kv_int(out, "type_int", 4);
                    kv_group(out, "bits", |out| {
                        kv_group(out, "0", |out| {
                            kv_string(out, "name", "ACH_ONE");
                        });
                        kv_group(out, "1", |out| {
                            kv_string(out, "name", "ACH_TWO");
                            kv_string(out, "permission", "2");
                        });
                    });
                });
                kv_group(out, "1", |out| {
                    kv_string(out, "type", "STAT");
                    kv_int(out, "type_int", 1);
                });
            });
        });
        out.push(8);
        out
    }

    #[test]
    fn parses_schema_achievements() {
        let data = sample_schema(4242);
        let root = parse_kv(&data).unwrap();
        let schema = collect_schema_achievements(&root, 4242);
        assert_eq!(schema.total(), 2);
        assert_eq!(schema.achievements[0].stat_name, "0");
        assert_eq!(schema.achievements[0].bit_index, 0);
        assert_eq!(schema.achievements[0].internal_name, "ACH_ONE");
        assert_eq!(schema.achievements[1].bit_index, 1);
        assert_eq!(schema.achievements[1].internal_name, "ACH_TWO");
        assert!(!schema.achievements[0].restricted);
        assert!(schema.achievements[1].restricted);
    }

    #[test]
    fn matches_each_field_and_preserves_permissions_and_steam_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = schema_path(dir.path(), 42);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = Vec::new();
        kv_group(&mut bytes, "42", |out| {
            kv_group(out, "stats", |out| {
                kv_group(out, "0", |out| {
                    kv_string(out, "type", "ACHIEVEMENTS");
                    kv_int(out, "permission", 2);
                    kv_group(out, "bits", |out| {
                        kv_group(out, "1", |out| {
                            kv_string(out, "name", "TEST");
                            kv_group(out, "display", |out| {
                                kv_group(out, "name", |out| {
                                    kv_string(out, "english", "Start");
                                    kv_string(out, "SChinese", "启程");
                                    kv_string(out, "tchinese", "啟程");
                                });
                                kv_group(out, "desc", |out| {
                                    kv_string(out, "schinese", " ");
                                    kv_string(out, "token", "unused");
                                    kv_string(out, "english", "First step");
                                });
                            });
                        });
                    });
                });
            });
        });
        bytes.push(8);
        std::fs::write(&path, bytes).unwrap();
        for (tag, title) in [("zh-CN", "启程"), ("zh-HK", "啟程"), ("en-US", "Start")] {
            let entries = display::load(dir.path(), 42, tag);
            let row = &entries["TEST"];
            assert!(row.restricted);
            assert_eq!(row.name.resolve(|| unreachable!()), title);
            if tag != "en-US" {
                assert_eq!(row.description.resolve(|| "Départ".into()), "Départ");
            }
            assert_eq!(row.description.resolve(String::new), "First step");
        }
        let entries = display::load(dir.path(), 42, "fr-CA");
        assert_eq!(entries["TEST"].name.resolve(|| "Début".into()), "Début");
        assert!(display::load(dir.path(), 7, "zh-CN").is_empty());
    }

    #[test]
    fn archived_or_malformed_permissions_are_read_only() {
        let mut bytes = Vec::new();
        kv_group(&mut bytes, "0", |out| kv_int(out, "archived", 1));
        kv_group(&mut bytes, "1", |out| {
            kv_string(out, "permission", "invalid")
        });
        kv_group(&mut bytes, "2", |out| {
            kv_string(out, "permission", "0");
            kv_int(out, "archived", 0);
        });
        bytes.push(8);
        let nodes = parse_kv(&bytes).unwrap();
        assert!(restricted(&nodes[0]));
        assert!(restricted(&nodes[1]));
        assert!(!restricted(&nodes[2]));
    }

    #[test]
    fn rejects_truncated_or_oversized_depth() {
        let data = sample_schema(4242);
        assert!(parse_kv(&data[..data.len() - 3]).is_none());
        assert!(parse_kv(&[]).is_none());
        let mut deep = Vec::new();
        for _ in 0..40 {
            deep.push(0);
            deep.push(b'x');
            deep.push(0);
        }
        assert!(parse_kv(&deep).is_none());
    }

    #[test]
    fn reads_real_unlock_state_from_archive() {
        let root = tempfile::tempdir().unwrap();
        let stats_dir = root.path().join("appcache").join("stats");
        std::fs::create_dir_all(&stats_dir).unwrap();
        std::fs::write(
            stats_dir.join("UserGameStatsSchema_4242.bin"),
            sample_schema(4242),
        )
        .unwrap();
        let mut archive = Vec::new();
        kv_group(&mut archive, "cache", |out| {
            kv_group(out, "0", |out| {
                kv_int(out, "data", 0b10);
                kv_group(out, "AchievementTimes", |out| {
                    kv_int(out, "1", 1_700_000_000);
                });
            });
        });
        archive.push(8);
        std::fs::write(stats_dir.join("UserGameStats_123_4242.bin"), archive).unwrap();

        let schema = achievement_schema(root.path(), 4242).unwrap();
        let state = load_real_unlock_state(root.path(), 4242, 123, &schema).unwrap();
        assert!(!state["ACH_ONE"].unlocked);
        assert!(state["ACH_TWO"].unlocked);
        assert_eq!(state["ACH_TWO"].unlock_time, 1_700_000_000);
    }

    #[test]
    fn missing_schema_returns_none() {
        let root = tempfile::tempdir().unwrap();
        assert!(achievement_schema(root.path(), 9999).is_none());
        assert!(achievement_total(root.path(), 9999).is_none());
    }
}
