//! 共享脚本目录里, 文件名只用于定位, 写入记录和当前内容一起决定归属.

use std::fs::{self, File};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use stt_platform::GuardedFile;
use tempfile::NamedTempFile;

use crate::{ConfigError, Result};

const ABSENT: &str = "-";
const PREVIOUS: &str = "stt-old";
const STAGED: &str = "stt-new";

fn io_error(path: &Path, source: io::Error) -> ConfigError {
    ConfigError::Io {
        path: path.to_owned(),
        source,
    }
}

// 只接收默认 config/lua 下的直接子文件. 记录不含脚本内容和绝对路径.
fn receipt(path: &Path) -> Result<PathBuf> {
    let invalid = || ConfigError::Invalid("脚本不在默认目录".into());
    let root = path.ancestors().nth(3).ok_or_else(invalid)?;
    if path.parent() != Some(root.join("config").join("lua").as_path())
        || !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("lua"))
    {
        return Err(invalid());
    }
    let name = path.file_name().ok_or_else(invalid)?;
    let key = stt_platform::sha256_bytes(name.as_encoded_bytes());
    Ok(stt_platform::data_dir(root)
        .join("lua-ownership")
        .join(format!("{key}.sha256")))
}

fn conflict() -> ConfigError {
    ConfigError::Invalid("同名脚本没有写入记录或内容已改变, 已保留原文件".into())
}

// 锁文件不保存数据. 独占由系统句柄控制, 进程异常退出后可以直接重开.
fn lock(record: &Path) -> Result<(std::sync::MutexGuard<'static, ()>, File)> {
    // 同进程的批量操作排队, 避免并行任务互相报文件占用.
    static CHANGES: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let guard = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    let dir = record.parent().expect("receipt directory");
    fs::create_dir_all(dir).map_err(|e| io_error(dir, e))?;
    let lock = dir.join("changes.lock");
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(&lock)
        .map_err(|e| io_error(&lock, e))?;
    Ok((guard, file))
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(path, e)),
    }
}

// 内容相同的外部副本也有不同的文件标识. 旧记录只在首次操作时按原摘要核对.
fn stamp(id: &str, digest: &str) -> String {
    let combined = stt_platform::sha256_bytes(format!("{id}:{digest}").as_bytes());
    format!("v2:{combined}")
}

struct Checked {
    file: GuardedFile,
    stamp: String,
    digest: String,
}

impl Checked {
    fn open(path: &Path) -> Result<Self> {
        let file = GuardedFile::open(path).map_err(|e| io_error(path, e))?;
        let digest = file.sha256().map_err(|e| io_error(path, e))?;
        Ok(Self {
            stamp: stamp(file.identity(), &digest),
            file,
            digest,
        })
    }

    fn matches(&self, expected: &str) -> bool {
        self.stamp == expected || self.digest == expected
    }
}

fn read_record(record: &Path) -> Result<String> {
    if !exists(record)? {
        return Ok(ABSENT.into());
    }
    let meta = fs::symlink_metadata(record).map_err(|e| io_error(record, e))?;
    if !meta.is_file() || meta.len() > 160 {
        return Err(conflict());
    }
    let bytes = fs::read(record).map_err(|e| io_error(record, e))?;
    Ok(String::from_utf8(bytes).unwrap_or_default())
}

fn stage(path: &Path, text: &str) -> Result<NamedTempFile> {
    let dir = path.parent().expect("script or receipt directory");
    let mut tmp = NamedTempFile::new_in(dir).map_err(|e| io_error(dir, e))?;
    tmp.write_all(text.as_bytes())
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|e| io_error(path, e))?;
    Ok(tmp)
}

fn save(record: &Path, value: &str) -> Result<()> {
    if value == ABSENT {
        return fs::remove_file(record).map_err(|e| io_error(record, e));
    }
    stage(record, value)?
        .persist(record)
        .map_err(|e| io_error(record, e.error))?;
    Ok(())
}

fn valid_stamp(s: &str) -> bool {
    s == ABSENT
        || s.strip_prefix("v2:")
            .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

// 双行记录保存变更前后的文件标识. 只有新文件到位才提交, 否则恢复旧文件.
fn recover(path: &Path, record: &Path) -> Result<String> {
    let contents = read_record(record)?;
    let Some((before, after)) = contents.split_once('\n') else {
        return Ok(contents);
    };
    if !valid_stamp(before) || !valid_stamp(after) || before == after {
        return Err(conflict());
    }
    let previous = path.with_added_extension(PREVIOUS);
    let staged = path.with_added_extension(STAGED);
    let current = exists(path)?.then(|| Checked::open(path)).transpose()?;
    let actual = current.as_ref().map_or(ABSENT, |c| c.stamp.as_str());
    let old = exists(&previous)?
        .then(|| Checked::open(&previous))
        .transpose()?;
    let new = exists(&staged)?
        .then(|| Checked::open(&staged))
        .transpose()?;
    if old.as_ref().is_some_and(|c| c.stamp != before)
        || new.as_ref().is_some_and(|c| c.stamp != after)
    {
        return Err(conflict());
    }
    let resolved = if actual == after {
        if let Some(old) = old {
            old.file.remove().map_err(|e| io_error(&previous, e))?;
        }
        after
    } else if actual == before && old.is_none() {
        before
    } else if actual == ABSENT {
        old.ok_or_else(conflict)?
            .file
            .rename_noclobber(path)
            .map_err(|e| io_error(path, e))?;
        before
    } else {
        // 其他进程占用了原位置. 两份都留给用户, 不自动替换.
        return Err(conflict());
    };
    if let Some(new) = new {
        new.file.remove().map_err(|e| io_error(&staged, e))?;
    }
    save(record, resolved)?;
    Ok(resolved.to_owned())
}

pub(crate) fn write(path: &Path, text: &str, allow_refresh: bool) -> Result<()> {
    let record = receipt(path)?;
    let _lock = lock(&record)?;
    let expected = recover(path, &record)?;
    let previous = path.with_added_extension(PREVIOUS);
    let staged = path.with_added_extension(STAGED);
    if exists(&previous)? || exists(&staged)? {
        return Err(conflict());
    }
    let current = if exists(path)? {
        if !allow_refresh || expected == ABSENT {
            return Err(conflict());
        }
        let checked = Checked::open(path)?;
        if !checked.matches(&expected) {
            return Err(conflict());
        }
        Some(checked)
    } else {
        None
    };
    let before = current.as_ref().map_or(ABSENT, |c| c.stamp.as_str());
    let script = stage(path, text)?;
    let id = stt_platform::file_identity(script.as_file()).map_err(|e| io_error(path, e))?;
    let after = stamp(&id, &stt_platform::sha256_bytes(text.as_bytes()));
    save(&record, &format!("{before}\n{after}"))?;
    let pending_record = &record;
    let apply = (move || {
        script
            .persist_noclobber(&staged)
            .map_err(|e| io_error(&staged, e.error))?;
        let next = Checked::open(&staged)?;
        if next.stamp != after {
            return Err(conflict());
        }
        if let Some(old) = &current {
            old.file
                .rename_noclobber(&previous)
                .map_err(|e| io_error(&previous, e))?;
        }
        #[cfg(test)]
        tests::checkpoint("before_publish", path);
        next.file
            .rename_noclobber(path)
            .map_err(|e| io_error(path, e))?;
        #[cfg(test)]
        tests::checkpoint("after_publish", path);
        // 正常完成时保持两份文件的句柄, 不按文件名重新打开.
        if let Some(old) = current {
            old.file.remove().map_err(|e| io_error(&previous, e))?;
        }
        save(pending_record, &after)
    })();
    if apply.is_err() {
        recover(path, &record)?;
    }
    apply
}

#[cfg(feature = "lua")]
pub(crate) fn remove(path: &Path) -> Result<bool> {
    let record = receipt(path)?;
    if !exists(&record)? {
        return Ok(false);
    }
    let _lock = lock(&record)?;
    let expected = recover(path, &record)?;
    if !exists(path)? || expected == ABSENT {
        return Ok(false);
    }
    let current = Checked::open(path)?;
    if !current.matches(&expected) {
        return Ok(false);
    }
    save(&record, &format!("{}\n{ABSENT}", current.stamp))?;
    #[cfg(test)]
    tests::checkpoint("before_remove", path);
    current.file.remove().map_err(|e| io_error(path, e))?;
    #[cfg(test)]
    tests::checkpoint("after_remove", path);
    save(&record, ABSENT)?;
    Ok(true)
}

#[cfg(feature = "lua")]
pub(crate) fn recover_sidecar(sidecar: &Path) -> Result<()> {
    let path = sidecar.with_extension("");
    let record = receipt(&path)?;
    if exists(&record)? {
        let _lock = lock(&record)?;
        recover(&path, &record)?;
    }
    Ok(())
}

// 只改名有记录的文件. 目标或目标记录已存在时, 即使内容相同也保留.
#[cfg(feature = "lua")]
pub(crate) fn migrate(src: &Path, dest: &Path) -> Result<bool> {
    let record = receipt(src)?;
    let target = receipt(dest)?;
    if !exists(&record)? {
        return Ok(false);
    }
    let _lock = lock(&record)?;
    let expected = recover(src, &record)?;
    if exists(dest)? || exists(&target)? || expected == ABSENT {
        return Ok(false);
    }
    let current = Checked::open(src)?;
    if !current.matches(&expected) {
        return Ok(false);
    }
    stage(&target, &current.stamp)?
        .persist_noclobber(&target)
        .map_err(|e| io_error(&target, e.error))?;
    if let Err(e) = current.file.rename_noclobber(dest) {
        save(&target, ABSENT)?;
        return Err(io_error(dest, e));
    }
    save(&record, ABSENT)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config/lua/42.lua");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        (root, path)
    }

    pub(super) fn checkpoint(point: &str, path: &Path) {
        let Ok(action) = std::env::var("STT_LUA_TEST_STEP") else {
            return;
        };
        if action == point {
            std::process::exit(73);
        }
        if action == "other_writer" && point == "before_publish" {
            run_child(path.ancestors().nth(3).unwrap(), "occupy", 0);
        }
        if action == "blocked_cleanup" && point == "after_remove" {
            // 在子进程退出前一直拒绝删除. 只读属性不能保证删除失败.
            static HELD: std::sync::OnceLock<File> = std::sync::OnceLock::new();
            let file = File::options()
                .read(true)
                .share_mode(1)
                .open(receipt(path).unwrap())
                .unwrap();
            HELD.set(file).unwrap();
        }
    }

    #[test]
    fn child() {
        let Ok(step) = std::env::var("STT_LUA_TEST_STEP") else {
            return;
        };
        let path = std::env::current_dir().unwrap().join("config/lua/42.lua");
        assert!(path.starts_with(std::env::temp_dir()));
        match step.as_str() {
            "blocked" => {
                assert!(write(&path.with_file_name("other.lua"), "-- other", false).is_err());
                assert!(write(&path, "-- changed", true).is_err());
                assert!(fs::write(&path, "-- changed").is_err());
                assert!(fs::remove_file(&path).is_err());
                assert!(fs::rename(&path, path.with_extension("other")).is_err());
            }
            "other_writer" => assert!(write(&path, "-- new", true).is_err()),
            "occupy" => fs::write(path, "-- outside").unwrap(),
            #[cfg(feature = "lua")]
            "blocked_cleanup" => assert!(remove(&path).is_err()),
            #[cfg(feature = "lua")]
            "before_remove" | "after_remove" => {
                remove(&path).unwrap();
            }
            _ => write(&path, "-- new", true).unwrap(),
        }
    }

    fn run_child(root: &Path, step: &str, code: i32) {
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "lua_ownership::tests::child"])
            .current_dir(root)
            .env("STT_LUA_TEST_STEP", step)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(code), "{result:?}");
    }

    #[test]
    fn refresh_and_legacy_receipt() {
        let (_root, path) = fixture();
        write(&path, "-- old", false).unwrap();
        let record = receipt(&path).unwrap();
        fs::write(&record, stt_platform::sha256_bytes(b"-- old")).unwrap();
        write(&path, "-- new", true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"-- new");
        assert!(read_record(&record).unwrap().starts_with("v2:"));
        assert!(!path.with_added_extension(PREVIOUS).exists());
        assert!(!path.with_added_extension(STAGED).exists());
    }

    #[cfg(feature = "lua")]
    #[test]
    fn read_only_or_locked_record_blocks_changes_before_mutating_script() {
        let (_root, path) = fixture();
        write(&path, "-- old", false).unwrap();
        let record = receipt(&path).unwrap();
        let saved = read_record(&record).unwrap();
        let check = || {
            assert!(write(&path, "-- new", true).is_err());
            assert!(remove(&path).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"-- old");
            assert_eq!(read_record(&record).unwrap(), saved);
        };
        let original = fs::metadata(&record).unwrap().permissions();
        let mut read_only = original.clone();
        read_only.set_readonly(true);
        fs::set_permissions(&record, read_only).unwrap();
        check();
        fs::set_permissions(&record, original).unwrap();
        let held = File::options()
            .read(true)
            .share_mode(1)
            .open(&record)
            .unwrap();
        check();
        drop(held);
        let original = fs::metadata(&path).unwrap().permissions();
        let mut read_only = original.clone();
        read_only.set_readonly(true);
        fs::set_permissions(&path, read_only).unwrap();
        check();
        fs::set_permissions(&path, original).unwrap();
        assert!(remove(&path).unwrap());
    }

    #[test]
    fn unavailable_record_does_not_publish_untracked_file() {
        let (_root, path) = fixture();
        let record = receipt(&path).unwrap();
        fs::create_dir_all(&record).unwrap();
        assert!(write(&path, "-- new", false).is_err());
        assert!(!path.exists() && record.is_dir());
    }

    #[cfg(feature = "lua")]
    #[test]
    fn failed_record_cleanup_can_be_retried_after_unlocking() {
        let (root, path) = fixture();
        write(&path, "-- old", false).unwrap();
        let record = receipt(&path).unwrap();
        run_child(root.path(), "blocked_cleanup", 0);
        assert!(!path.exists());
        assert!(read_record(&record).unwrap().ends_with("\n-"));
        write(&path, "-- new", false).unwrap();
        assert!(remove(&path).unwrap());
        assert!(!path.exists() && !record.exists());
    }

    #[test]
    fn changed_rollback_copy_is_not_restored_or_deleted() {
        let (root, path) = fixture();
        write(&path, "-- old", false).unwrap();
        run_child(root.path(), "before_publish", 73);
        let backup = path.with_added_extension(PREVIOUS);
        fs::write(&backup, "-- off").unwrap();
        assert!(write(&path, "-- new", true).is_err());
        assert!(!path.exists());
        assert_eq!(fs::read(backup).unwrap(), b"-- off");
    }

    #[cfg(feature = "lua")]
    #[test]
    fn outside_hard_link_blocks_refresh_and_removal() {
        let (root, path) = fixture();
        write(&path, "-- old", false).unwrap();
        let linked = root.path().join("other.txt");
        fs::hard_link(&path, &linked).unwrap();
        assert!(write(&path, "-- new", true).is_err());
        assert!(remove(&path).is_err());
        assert_eq!(fs::read(&linked).unwrap(), b"-- old");
        assert_eq!(fs::read(&path).unwrap(), b"-- old");
    }

    #[test]
    fn interruption_before_and_after_publication() {
        for initial in [true, false] {
            for step in ["before_publish", "after_publish"] {
                let (root, path) = fixture();
                if !initial {
                    write(&path, "-- old", false).unwrap();
                }
                run_child(root.path(), step, 73);
                let record = receipt(&path).unwrap();
                let _lock = lock(&record).unwrap();
                let resolved = recover(&path, &record).unwrap();
                assert_eq!(recover(&path, &record).unwrap(), resolved);
                if step == "before_publish" && initial {
                    assert_eq!(resolved, ABSENT);
                    assert!(!path.exists() && !record.exists());
                } else {
                    let text = if step == "before_publish" {
                        "-- old"
                    } else {
                        "-- new"
                    };
                    assert_eq!(fs::read_to_string(&path).unwrap(), text);
                    assert_eq!(Checked::open(&path).unwrap().stamp, resolved);
                }
                assert!(!path.with_added_extension(PREVIOUS).exists());
                assert!(!path.with_added_extension(STAGED).exists());
            }
        }
    }

    #[test]
    fn other_process_cannot_replace_checked_script_or_take_lock() {
        let (root, path) = fixture();
        write(&path, "-- old", false).unwrap();
        let _lock = lock(&receipt(&path).unwrap()).unwrap();
        let checked = Checked::open(&path).unwrap();
        run_child(root.path(), "blocked", 0);
        assert_eq!(checked.digest, stt_platform::sha256_file(&path).unwrap());
    }

    #[test]
    fn new_occupant_wins_and_old_bytes_survive() {
        let (root, path) = fixture();
        write(&path, "-- old", false).unwrap();
        run_child(root.path(), "other_writer", 0);
        assert_eq!(fs::read(&path).unwrap(), b"-- outside");
        assert_eq!(
            fs::read(path.with_added_extension(PREVIOUS)).unwrap(),
            b"-- old"
        );
        assert!(write(&path, "-- retry", true).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"-- outside");
        fs::remove_file(&path).unwrap();
        recover(&path, &receipt(&path).unwrap()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"-- old");
    }

    #[cfg(feature = "lua")]
    #[test]
    fn interruption_before_and_after_removal() {
        for step in ["before_remove", "after_remove"] {
            let (root, path) = fixture();
            write(&path, "-- old", false).unwrap();
            run_child(root.path(), step, 73);
            let record = receipt(&path).unwrap();
            let resolved = recover(&path, &record).unwrap();
            assert_eq!(path.exists(), step == "before_remove");
            assert_eq!(record.exists(), path.exists());
            assert_eq!(resolved == ABSENT, !path.exists());
            assert_eq!(remove(&path).unwrap(), step == "before_remove");
        }
    }

    #[cfg(feature = "lua")]
    #[test]
    fn reject_new_file_with_identical_content_and_damaged_record() {
        let (_root, path) = fixture();
        write(&path, "-- old", false).unwrap();
        fs::rename(&path, path.with_extension("away")).unwrap();
        fs::write(&path, "-- old").unwrap();
        assert!(!remove(&path).unwrap());
        assert!(write(&path, "-- replace", true).is_err());
        fs::write(receipt(&path).unwrap(), [0xff, 0xfe]).unwrap();
        assert!(!remove(&path).unwrap());
        assert!(write(&path, "-- replace", true).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"-- old");
    }

    #[cfg(feature = "lua")]
    #[test]
    fn startup_recovers_interrupted_refresh_before_loading_scripts() {
        let (root, path) = fixture();
        write(&path, "-- old", false).unwrap();
        run_child(root.path(), "before_publish", 73);
        assert!(!path.exists());
        let report = crate::migrate_legacy_lua_names(root.path());
        assert!(report.errors.is_empty(), "{report:?}");
        assert_eq!(fs::read(&path).unwrap(), b"-- old");
        assert!(!path.with_added_extension(PREVIOUS).exists());
        assert!(!path.with_added_extension(STAGED).exists());
    }
}
