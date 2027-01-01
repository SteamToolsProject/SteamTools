//! 扫描 lua 目录并加载规则.

use std::path::{Path, PathBuf};

use stt_core::AppRules;

use crate::error::{ConfigError, Result};
use crate::lua_dsl::apply_lua_chunk;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LuaLoadReport {
    pub dirs_scanned: usize,
    pub files_ok: usize,
    pub files_err: usize,
    pub errors: Vec<String>,
}

pub fn default_lua_dir(steam_root: &Path) -> PathBuf {
    steam_root.join("config").join("lua")
}

/// 只看一层, 不递归, 结果排序.
pub fn list_lua_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => return out,
    };
    for ent in rd.flatten() {
        let path = ent.path();
        if !path.is_file() {
            continue;
        }
        let is_lua = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lua"));
        if is_lua {
            out.push(path);
        }
    }
    out.sort();
    out
}

pub fn load_lua_directories(steam_root: &Path) -> (AppRules, LuaLoadReport) {
    let dir = default_lua_dir(steam_root);
    let mut rules = AppRules::new();
    let mut report = LuaLoadReport {
        dirs_scanned: 1,
        ..Default::default()
    };

    for path in list_lua_files(&dir) {
        match load_one_lua_file(&mut rules, &path) {
            Ok(()) => report.files_ok += 1,
            Err(e) => {
                report.files_err += 1;
                report.errors.push(format!("{}: {e}", path.display()));
            }
        }
    }

    (rules, report)
}

fn load_one_lua_file(rules: &mut AppRules, path: &Path) -> Result<()> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    apply_lua_chunk(rules, &text)
}

/// 旧版受管 lua 的 `stt_` 前缀; 新文件直接用 `{app_id}.lua`.
const LEGACY_LUA_PREFIX: &str = "stt_";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LuaRenameReport {
    /// `stt_<id>.lua` 改成 `<id>.lua`.
    pub renamed: Vec<(String, String)>,
    /// 保留旧接口. 共享目录不再自动去重或挪动同名脚本.
    pub deduped: Vec<String>,
    pub displaced: Vec<(String, String)>,
    pub errors: Vec<String>,
}

/// 启动时恢复中断的脚本变更. 只有来源明确且目标空闲的旧文件才改名.
pub fn migrate_legacy_lua_names(steam_root: &Path) -> LuaRenameReport {
    let dir = default_lua_dir(steam_root);
    let mut report = LuaRenameReport::default();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return report;
    };
    let mut legacy: Vec<(u32, PathBuf)> = Vec::new();
    for ent in rd.flatten() {
        let path = ent.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.ends_with(".stt-old") || name.ends_with(".stt-new") {
            if crate::lua_ownership::recover_sidecar(&path).is_err() {
                report
                    .errors
                    .push(format!("{name}: 脚本恢复暂停, 请检查文件冲突或占用"));
            }
            continue;
        }
        let Some(id) = legacy_lua_app_id(name) else {
            continue;
        };
        legacy.push((id, path));
    }
    legacy.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (id, src) in legacy {
        let src_name = src.file_name().unwrap().to_string_lossy().into_owned();
        let target_name = format!("{id}.lua");
        match crate::lua_ownership::migrate(&src, &dir.join(&target_name)) {
            Ok(true) => report.renamed.push((src_name, target_name)),
            Ok(false) => {}
            Err(_) => report.errors.push(format!("{src_name}: 无法安全迁移脚本")),
        }
    }
    report
}

fn legacy_lua_app_id(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".lua")?;
    let id = stem.strip_prefix(LEGACY_LUA_PREFIX)?;
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    id.parse().ok().filter(|id| *id != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn loads_sorted_lua_from_default_dir() {
        let root = tempfile::tempdir().unwrap();
        let lua_dir = root.path().join("config").join("lua");
        fs::create_dir_all(&lua_dir).unwrap();
        fs::write(lua_dir.join("b.lua"), "addappid(2)\n").unwrap();
        fs::write(lua_dir.join("a.lua"), "addappid(1)\naddtoken(1, \"9\")\n").unwrap();
        fs::write(lua_dir.join("skip.txt"), "nope\n").unwrap();

        let (rules, report) = load_lua_directories(root.path());
        assert_eq!(report.files_ok, 2);
        assert_eq!(report.files_err, 0);
        assert!(rules.is_owned(1));
        assert!(rules.is_owned(2));
        assert_eq!(rules.access_token(1), Some(9));
        assert!(rules.epoch() > 0);
    }

    #[test]
    fn migrates_stt_prefixed_lua_to_appid_names() {
        let root = tempfile::tempdir().unwrap();
        let lua_dir = root.path().join("config").join("lua");
        fs::create_dir_all(&lua_dir).unwrap();
        for id in [730, 42] {
            let path = lua_dir.join(format!("stt_{id}.lua"));
            crate::lua_ownership::write(&path, "-- managed", false).unwrap();
        }
        fs::write(lua_dir.join("mine.lua"), "addappid(777)\n").unwrap();

        let report = migrate_legacy_lua_names(root.path());
        assert_eq!(
            report.renamed,
            vec![
                ("stt_42.lua".to_owned(), "42.lua".to_owned()),
                ("stt_730.lua".to_owned(), "730.lua".to_owned())
            ]
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(lua_dir.join("42.lua").is_file());
        assert!(lua_dir.join("730.lua").is_file());
        assert!(!lua_dir.join("stt_42.lua").exists());
        assert!(!lua_dir.join("stt_730.lua").exists());
        assert!(lua_dir.join("mine.lua").is_file());
        assert!(crate::lua_ownership::remove(&lua_dir.join("42.lua")).unwrap());
    }

    #[test]
    fn migration_preserves_unrecorded_duplicates_and_occupied_targets() {
        let root = tempfile::tempdir().unwrap();
        let lua_dir = root.path().join("config").join("lua");
        fs::create_dir_all(&lua_dir).unwrap();
        // 没有写入记录的旧文件保留原名.
        fs::write(lua_dir.join("stt_13.lua"), "-- original").unwrap();
        fs::write(lua_dir.join("stt_730.lua"), "addappid(730)\n").unwrap();
        fs::write(lua_dir.join("730.lua"), "addappid(730)\n").unwrap();
        let src = lua_dir.join("stt_42.lua");
        crate::lua_ownership::write(&src, "-- managed", false).unwrap();
        fs::write(lua_dir.join("42.lua"), "addappid(42)\n").unwrap();

        let report = migrate_legacy_lua_names(root.path());
        assert!(report.renamed.is_empty());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(lua_dir.join("stt_13.lua").exists());
        assert!(lua_dir.join("730.lua").exists());
        assert!(lua_dir.join("stt_730.lua").exists());
        assert_eq!(fs::read(&src).unwrap(), b"-- managed");
        assert_eq!(fs::read(lua_dir.join("42.lua")).unwrap(), b"addappid(42)\n");
        assert!(!lua_dir.join("import_42.lua").exists());
    }

    #[test]
    fn migration_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let lua_dir = root.path().join("config").join("lua");
        fs::create_dir_all(&lua_dir).unwrap();
        crate::lua_ownership::write(&lua_dir.join("stt_730.lua"), "-- managed", false).unwrap();
        assert_eq!(migrate_legacy_lua_names(root.path()).renamed.len(), 1);
        let second = migrate_legacy_lua_names(root.path());
        assert!(second.renamed.is_empty());
        assert!(second.errors.is_empty());
    }
}
