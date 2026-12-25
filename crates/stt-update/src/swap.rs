//! 已加载的 DLL 不能覆盖写, 先改名腾位再拷新文件.

use std::path::{Path, PathBuf};

use crate::error::UpdateError;
use crate::version::Version;
use crate::{staging_dir, state_file, update_dir, HOST_FILE_NAME};

pub fn read_applied_tag(steam_root: &Path) -> Option<String> {
    let path = state_file(steam_root);
    let text = std::fs::read_to_string(path).ok()?;
    let tag = text.trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_owned())
    }
}

fn write_applied_tag(steam_root: &Path, tag: &str) -> Result<(), UpdateError> {
    let dir = update_dir(steam_root);
    std::fs::create_dir_all(&dir).map_err(|source| UpdateError::Io {
        path: dir.clone(),
        source,
    })?;
    let path = state_file(steam_root);
    std::fs::write(&path, tag).map_err(|source| UpdateError::Io { path, source })
}

/// 当前进程仍用旧映射, 重启 Steam 后才生效.
pub fn apply_staged(steam_root: &Path, tag: &str) -> Result<(), UpdateError> {
    let staged = staging_dir(steam_root).join(HOST_FILE_NAME);
    let target = steam_root.join(HOST_FILE_NAME);
    let old = steam_root.join(format!("{HOST_FILE_NAME}.old"));
    let new = steam_root.join(format!("{HOST_FILE_NAME}.new"));

    if !staged.is_file() {
        return Err(UpdateError::Io {
            path: staged,
            source: std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "staged host missing before swap",
            ),
        });
    }

    // 先把新文件完整落到同目录 .new; 这步失败目标名还没动.
    if new.exists() {
        std::fs::remove_file(&new).map_err(|source| UpdateError::Io {
            path: new.clone(),
            source,
        })?;
    }
    std::fs::copy(&staged, &new).map_err(|source| UpdateError::Io {
        path: new.clone(),
        source,
    })?;
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(&new) {
        let _ = file.sync_all();
    }

    // 同目录新名写入: 目标名被已加载 DLL 占着, 先腾名 (改名允许).
    if target.exists() {
        if old.exists() {
            std::fs::remove_file(&old).map_err(|source| UpdateError::Io {
                path: old.clone(),
                source,
            })?;
        }
        std::fs::rename(&target, &old).map_err(|source| UpdateError::Io {
            path: old.clone(),
            source,
        })?;
    }
    // 拷贝完成再落最终名: 万一失败, 把旧宿主改回去, 别留缺名状态.
    if let Err(source) = std::fs::rename(&new, &target) {
        if !target.exists() && old.is_file() {
            let _ = std::fs::rename(&old, &target);
        }
        return Err(UpdateError::Io {
            path: target.clone(),
            source,
        });
    }
    write_applied_tag(steam_root, tag)?;
    Ok(())
}

/// 宿主缺失但有 `.old` 时改回去, 保证能启动.
pub fn rollback_if_broken(steam_root: &Path) -> Result<bool, UpdateError> {
    let target = steam_root.join(HOST_FILE_NAME);
    let old = steam_root.join(format!("{HOST_FILE_NAME}.old"));
    if !target.exists() && old.exists() {
        std::fs::rename(&old, &target).map_err(|source| UpdateError::Io {
            path: target,
            source,
        })?;
        return Ok(true);
    }
    Ok(false)
}

/// 返回清理数, 仅供日志.
pub fn cleanup_after_apply(steam_root: &Path) -> Result<u32, UpdateError> {
    let mut removed = 0u32;
    for name in [
        format!("{HOST_FILE_NAME}.old"),
        format!("{HOST_FILE_NAME}.new"),
    ] {
        let path = steam_root.join(name);
        if path.exists() {
            std::fs::remove_file(&path).map_err(|source| UpdateError::Io {
                path: path.clone(),
                source,
            })?;
            removed += 1;
        }
    }
    let staging = staging_dir(steam_root);
    if staging.is_dir() {
        std::fs::remove_dir_all(&staging).map_err(|source| UpdateError::Io {
            path: staging.clone(),
            source,
        })?;
        removed += 1;
    }
    let state = state_file(steam_root);
    if state.exists() {
        std::fs::remove_file(&state).map_err(|source| UpdateError::Io {
            path: state.clone(),
            source,
        })?;
        removed += 1;
    }
    // update 目录本身腾空后一起清掉, 别留空壳.
    let update = update_dir(steam_root);
    if update.is_dir() && std::fs::remove_dir(&update).is_ok() {
        removed += 1;
    }
    Ok(removed)
}

pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("workspace version must be semver")
}

pub fn applied_tag_path(steam_root: &Path) -> PathBuf {
    state_file(steam_root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_host_bytes(tag: &str) -> Vec<u8> {
        format!("host-{tag}").into_bytes()
    }

    fn stage_fake(root: &Path, tag: &str) {
        let dir = staging_dir(root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(HOST_FILE_NAME), fake_host_bytes(tag)).unwrap();
    }

    #[test]
    fn apply_swaps_host_and_writes_tag() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(HOST_FILE_NAME), b"old-host").unwrap();
        stage_fake(root.path(), "v0.2.0");

        apply_staged(root.path(), "v0.2.0").unwrap();

        let target = root.path().join(HOST_FILE_NAME);
        assert_eq!(std::fs::read(&target).unwrap(), fake_host_bytes("v0.2.0"));
        assert!(root.path().join(format!("{HOST_FILE_NAME}.old")).is_file());
        assert_eq!(read_applied_tag(root.path()).as_deref(), Some("v0.2.0"));
    }

    #[test]
    fn apply_installs_host_even_when_target_missing() {
        let root = tempfile::tempdir().unwrap();
        stage_fake(root.path(), "v0.2.1");

        apply_staged(root.path(), "v0.2.1").unwrap();

        let target = root.path().join(HOST_FILE_NAME);
        assert_eq!(std::fs::read(&target).unwrap(), fake_host_bytes("v0.2.1"));
        assert!(!root.path().join(format!("{HOST_FILE_NAME}.old")).exists());
        assert!(!root.path().join(format!("{HOST_FILE_NAME}.new")).exists());
    }

    #[test]
    fn apply_rollback_restores_old_when_target_missing() {
        let root = tempfile::tempdir().unwrap();
        // 只有 .old, 模拟 swap 中断.
        std::fs::write(
            root.path().join(format!("{HOST_FILE_NAME}.old")),
            b"old-host",
        )
        .unwrap();

        let rolled_back = rollback_if_broken(root.path()).unwrap();
        assert!(rolled_back);
        assert!(root.path().join(HOST_FILE_NAME).is_file());
        assert!(!root.path().join(format!("{HOST_FILE_NAME}.old")).exists());
    }

    #[test]
    fn cleanup_removes_old_staging_and_state() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(format!("{HOST_FILE_NAME}.old")), b"old").unwrap();
        stage_fake(root.path(), "v0.2.0");
        write_applied_tag(root.path(), "v0.2.0").unwrap();

        let removed = cleanup_after_apply(root.path()).unwrap();
        assert_eq!(removed, 4);
        assert!(!root.path().join(format!("{HOST_FILE_NAME}.old")).exists());
        assert!(!staging_dir(root.path()).exists());
        assert!(!state_file(root.path()).exists());
        assert!(!update_dir(root.path()).exists());
    }

    #[test]
    fn cleanup_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let first = cleanup_after_apply(root.path()).unwrap();
        let second = cleanup_after_apply(root.path()).unwrap();
        assert_eq!(first, 0);
        assert_eq!(second, 0);
    }
}
