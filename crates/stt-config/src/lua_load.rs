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
    /// 目标内容相同, 删掉旧文件.
    pub deduped: Vec<String>,
    /// 目标被别的文件占了, 把它挪到 `import_<id>.lua` 再改名.
    pub displaced: Vec<(String, String)>,
    pub errors: Vec<String>,
}

/// 把默认目录里的 `stt_<id>.lua` 改回 `<id>.lua`.
///
/// 目标已存在时: 内容相同直接删旧文件; 不同则把已有文件挪到 `import_<id>.lua`
/// 再改名, 避免覆盖别的工具写的规则.
pub fn migrate_legacy_lua_names(steam_root: &Path) -> LuaRenameReport {
    let dir = default_lua_dir(steam_root);
    let mut report = LuaRenameReport::default();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return report;
    };
    let mut legacy: Vec<(u32, PathBuf)> = Vec::new();
    for ent in rd.flatten() {
        let path = ent.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(id) = legacy_lua_app_id(name) else {
            continue;
        };
        legacy.push((id, path));
    }
    legacy.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (id, src) in legacy {
        let src_name = file_name_string(&src);
        let target = dir.join(format!("{id}.lua"));
        let target_name = format!("{id}.lua");
        if !target.exists() {
            match std::fs::rename(&src, &target) {
                Ok(()) => report.renamed.push((src_name, target_name)),
                Err(e) => report.errors.push(format!("{src_name}: {e}")),
            }
            continue;
        }
        if same_file_content(&src, &target) {
            match std::fs::remove_file(&src) {
                Ok(()) => report.deduped.push(src_name),
                Err(e) => report.errors.push(format!("{src_name}: {e}")),
            }
            continue;
        }
        let Some(displaced) = free_import_name(&dir, id) else {
            report
                .errors
                .push(format!("{src_name}: 没有空闲的 import_{id} 文件名"));
            continue;
        };
        if let Err(e) = std::fs::rename(&target, &displaced) {
            report.errors.push(format!("{target_name}: {e}"));
            continue;
        }
        match std::fs::rename(&src, &target) {
            Ok(()) => {
                report
                    .displaced
                    .push((target_name.clone(), file_name_string(&displaced)));
                report.renamed.push((src_name, target_name));
            }
            Err(e) => {
                // 改名失败: 把已有文件挪回去, 别留下半截状态.
                let _ = std::fs::rename(&displaced, &target);
                report.errors.push(format!("{src_name}: {e}"));
            }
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

fn free_import_name(dir: &Path, id: u32) -> Option<PathBuf> {
    let first = dir.join(format!("import_{id}.lua"));
    if !first.exists() {
        return Some(first);
    }
    for n in 2..100 {
        let alt = dir.join(format!("import_{id}_{n}.lua"));
        if !alt.exists() {
            return Some(alt);
        }
    }
    None
}

fn same_file_content(a: &Path, b: &Path) -> bool {
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn file_name_string(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_owned()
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
        fs::write(lua_dir.join("stt_730.lua"), "addappid(730)\n").unwrap();
        fs::write(lua_dir.join("stt_42.lua"), "addappid(42)\n").unwrap();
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
    }

    #[test]
    fn migration_dedupes_identical_target_and_displaces_different_one() {
        let root = tempfile::tempdir().unwrap();
        let lua_dir = root.path().join("config").join("lua");
        fs::create_dir_all(&lua_dir).unwrap();
        // 目标内容相同: 删旧文件.
        fs::write(lua_dir.join("stt_730.lua"), "addappid(730)\n").unwrap();
        fs::write(lua_dir.join("730.lua"), "addappid(730)\n").unwrap();
        // 目标内容不同: 已有文件挪到 import_42.lua, 旧受管文件改名成 42.lua.
        fs::write(lua_dir.join("stt_42.lua"), "addappid(42)\naddappid(420)\n").unwrap();
        fs::write(lua_dir.join("42.lua"), "addappid(42)\n").unwrap();

        let report = migrate_legacy_lua_names(root.path());
        assert_eq!(report.deduped, vec!["stt_730.lua".to_owned()]);
        assert_eq!(
            report.displaced,
            vec![("42.lua".to_owned(), "import_42.lua".to_owned())]
        );
        assert_eq!(
            report.renamed,
            vec![("stt_42.lua".to_owned(), "42.lua".to_owned())]
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(lua_dir.join("730.lua").is_file());
        assert!(!lua_dir.join("stt_730.lua").exists());
        assert!(lua_dir.join("42.lua").is_file());
        assert!(lua_dir.join("import_42.lua").is_file());
        assert!(!lua_dir.join("stt_42.lua").exists());

        // 迁移后两边的规则都还在.
        let (rules, load) = load_lua_directories(root.path());
        assert_eq!(load.files_ok, 3, "{load:?}");
        assert!(rules.is_owned(42));
        assert!(rules.is_owned(420));
        assert!(rules.is_owned(730));
    }

    #[test]
    fn migration_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let lua_dir = root.path().join("config").join("lua");
        fs::create_dir_all(&lua_dir).unwrap();
        fs::write(lua_dir.join("stt_730.lua"), "addappid(730)\n").unwrap();
        assert_eq!(migrate_legacy_lua_names(root.path()).renamed.len(), 1);
        let second = migrate_legacy_lua_names(root.path());
        assert!(second.renamed.is_empty());
        assert!(second.deduped.is_empty());
        assert!(second.displaced.is_empty());
        assert!(second.errors.is_empty());
    }
}
