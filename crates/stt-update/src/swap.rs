//! 原子替换组件与启动恢复: 保留 .old, 确认生效后再清理.

use std::path::Path;
use std::time::Duration;

use crate::component::{ComponentSpec, COMPONENTS};
use crate::error::UpdateError;
use crate::state;
use crate::version::Version;
use crate::{backup_path, component_path, legacy_state_file, staging_dir, state_file, update_dir};

const SWAP_ATTEMPTS: usize = 3;
const RETRY_DELAY_MS: u64 = 60;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    pub confirmed: Vec<String>,
    pub restored: Vec<String>,
    pub cleaned: u32,
}

/// 启动时收尾上次更新: 确认已生效的清理备份, 未完成或中断的恢复旧文件.
pub fn recover(steam_root: &Path) -> Result<RecoveryReport, UpdateError> {
    let mut report = RecoveryReport::default();
    let legacy = legacy_state_file(steam_root);
    if legacy.is_file() {
        let _ = std::fs::remove_file(&legacy);
    }

    let parsed = state::read_state(steam_root)?;
    if let Some(state) = parsed {
        for file in &state.files {
            let Some(spec) = COMPONENTS.iter().find(|spec| spec.name == file.name) else {
                continue;
            };
            let target = component_path(steam_root, spec.name);
            let backup = backup_path(steam_root, spec.name);
            if hash_if_exists(&target)?.as_deref() == Some(file.sha256.as_str()) {
                remove_if_exists(&backup)?;
                report.confirmed.push(spec.name.to_owned());
            } else if !target.exists() && backup.is_file() {
                std::fs::rename(&backup, &target).map_err(|source| UpdateError::Io {
                    path: target.clone(),
                    source,
                })?;
                report.restored.push(spec.name.to_owned());
            }
        }
        state::remove_state(steam_root)?;
    } else {
        let path = state_file(steam_root);
        if path.is_file() {
            let _ = std::fs::remove_file(&path);
        }
    }

    for spec in &COMPONENTS {
        let target = component_path(steam_root, spec.name);
        let backup = backup_path(steam_root, spec.name);
        if !backup.is_file() {
            continue;
        }
        if target.exists() {
            remove_if_exists(&backup)?;
            report.cleaned += 1;
        } else {
            std::fs::rename(&backup, &target).map_err(|source| UpdateError::Io {
                path: target.clone(),
                source,
            })?;
            report.restored.push(spec.name.to_owned());
        }
    }

    clear_staging(steam_root);
    cleanup_update_dir(steam_root);
    Ok(report)
}

/// 替换已存在的目标文件; 替换后由调用方校验哈希并维护 state.
pub fn apply_staged(
    steam_root: &Path,
    spec: &ComponentSpec,
    staged: &Path,
    expected: &str,
) -> Result<(), UpdateError> {
    let target = component_path(steam_root, spec.name);
    let backup = backup_path(steam_root, spec.name);
    remove_if_exists(&backup)?;

    if !target.exists() {
        std::fs::rename(staged, &target).map_err(|source| UpdateError::Io {
            path: target.clone(),
            source,
        })?;
        return verify_after_swap(steam_root, spec, expected, false);
    }

    swap_into_place(&target, staged, &backup).map_err(|source| UpdateError::Io {
        path: target.clone(),
        source,
    })?;
    verify_after_swap(steam_root, spec, expected, true)
}

fn verify_after_swap(
    steam_root: &Path,
    spec: &ComponentSpec,
    expected: &str,
    had_target: bool,
) -> Result<(), UpdateError> {
    let target = component_path(steam_root, spec.name);
    let backup = backup_path(steam_root, spec.name);
    let actual = stt_platform::sha256_file(&target).map_err(|source| UpdateError::Io {
        path: target.clone(),
        source,
    })?;
    if actual != expected {
        if had_target {
            let _ = restore_backup(&target, &backup);
        } else {
            let _ = std::fs::remove_file(&target);
        }
        return Err(UpdateError::ChecksumMismatch {
            name: spec.name.to_owned(),
            expected: expected.to_owned(),
            actual,
        });
    }
    Ok(())
}

fn swap_into_place(target: &Path, staged: &Path, backup: &Path) -> std::io::Result<()> {
    let mut last_error = None;
    for attempt in 0..SWAP_ATTEMPTS {
        match stt_platform::replace_file_atomic(target, staged, Some(backup)) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < SWAP_ATTEMPTS {
                    std::thread::sleep(Duration::from_millis(
                        RETRY_DELAY_MS * (attempt as u64 + 1),
                    ));
                }
            }
        }
    }
    match rename_swap(target, staged, backup) {
        Ok(()) => Ok(()),
        Err(_) => Err(last_error.unwrap_or_else(|| std::io::Error::other("swap failed"))),
    }
}

/// ReplaceFileW 不可用时的退路: 目标会短暂缺名, 失败时恢复旧文件.
fn rename_swap(target: &Path, staged: &Path, backup: &Path) -> std::io::Result<()> {
    if backup.exists() {
        std::fs::remove_file(backup)?;
    }
    std::fs::rename(target, backup)?;
    match std::fs::rename(staged, target) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::rename(backup, target);
            Err(error)
        }
    }
}

fn restore_backup(target: &Path, backup: &Path) -> std::io::Result<()> {
    if !backup.is_file() {
        return Ok(());
    }
    if target.exists() && stt_platform::replace_file_atomic(target, backup, None).is_ok() {
        return Ok(());
    }
    if target.exists() {
        std::fs::remove_file(target)?;
    }
    std::fs::rename(backup, target)
}

pub(crate) fn hash_if_exists(path: &Path) -> Result<Option<String>, UpdateError> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {
            let hash = stt_platform::sha256_file(path).map_err(|source| UpdateError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            Ok(Some(hash))
        }
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(UpdateError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn remove_if_exists(path: &Path) -> Result<(), UpdateError> {
    if !path.exists() {
        return Ok(());
    }
    let mut last = None;
    for attempt in 0..SWAP_ATTEMPTS {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                last = Some(error);
                if attempt + 1 < SWAP_ATTEMPTS {
                    std::thread::sleep(Duration::from_millis(
                        RETRY_DELAY_MS * (attempt as u64 + 1),
                    ));
                }
            }
        }
    }
    Err(UpdateError::Io {
        path: path.to_path_buf(),
        source: last.unwrap_or_else(|| std::io::Error::other("remove failed")),
    })
}

pub fn clear_staging(steam_root: &Path) {
    let dir = staging_dir(steam_root);
    if dir.is_dir() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    let state_tmp = update_dir(steam_root).join("state.txt.tmp");
    let _ = std::fs::remove_file(state_tmp);
}

pub fn cleanup_update_dir(steam_root: &Path) {
    let dir = update_dir(steam_root);
    if dir.is_dir() && !state_file(steam_root).exists() {
        let _ = std::fs::remove_dir(&dir);
    }
}

pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("workspace version must be semver")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{write_state, AppliedFile, AppliedState};

    fn host_spec() -> &'static ComponentSpec {
        &COMPONENTS[0]
    }

    fn stage_fake(root: &Path, name: &str, body: &[u8]) -> std::path::PathBuf {
        let dir = staging_dir(root);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn apply_swaps_target_and_keeps_backup() {
        let root = tempfile::tempdir().unwrap();
        let spec = host_spec();
        let target = root.path().join(spec.name);
        std::fs::write(&target, b"old-host").unwrap();
        let staged = stage_fake(root.path(), spec.name, b"new-host");
        let expected = stt_platform::sha256_bytes(b"new-host");

        apply_staged(root.path(), spec, &staged, &expected).unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"new-host");
        assert_eq!(
            std::fs::read(backup_path(root.path(), spec.name)).unwrap(),
            b"old-host"
        );
        assert!(!staged.exists());
    }

    #[test]
    fn apply_installs_when_target_missing() {
        let root = tempfile::tempdir().unwrap();
        let spec = host_spec();
        let staged = stage_fake(root.path(), spec.name, b"new-host");
        let expected = stt_platform::sha256_bytes(b"new-host");

        apply_staged(root.path(), spec, &staged, &expected).unwrap();

        assert_eq!(
            std::fs::read(root.path().join(spec.name)).unwrap(),
            b"new-host"
        );
        assert!(!backup_path(root.path(), spec.name).exists());
    }

    #[test]
    fn apply_rolls_back_when_verification_fails() {
        let root = tempfile::tempdir().unwrap();
        let spec = host_spec();
        let target = root.path().join(spec.name);
        std::fs::write(&target, b"old-host").unwrap();
        let staged = stage_fake(root.path(), spec.name, b"new-host");
        let expected = stt_platform::sha256_bytes(b"other");

        assert!(matches!(
            apply_staged(root.path(), spec, &staged, &expected),
            Err(UpdateError::ChecksumMismatch { .. })
        ));
        assert_eq!(std::fs::read(&target).unwrap(), b"old-host");
    }

    #[test]
    fn recover_confirms_applied_and_removes_backup() {
        let root = tempfile::tempdir().unwrap();
        let spec = host_spec();
        let new_bytes = b"new-host";
        let expected = stt_platform::sha256_bytes(new_bytes);
        std::fs::write(root.path().join(spec.name), new_bytes).unwrap();
        std::fs::write(backup_path(root.path(), spec.name), b"old-host").unwrap();
        let state = AppliedState {
            tag: "v0.3.3".to_owned(),
            files: vec![AppliedFile {
                name: spec.name.to_owned(),
                sha256: expected,
            }],
        };
        write_state(root.path(), &state).unwrap();

        let report = recover(root.path()).unwrap();

        assert_eq!(report.confirmed, vec![spec.name.to_owned()]);
        assert!(!backup_path(root.path(), spec.name).exists());
        assert!(!state_file(root.path()).exists());
    }

    #[test]
    fn recover_restores_missing_target_from_backup() {
        let root = tempfile::tempdir().unwrap();
        let spec = host_spec();
        std::fs::write(backup_path(root.path(), spec.name), b"old-host").unwrap();

        let report = recover(root.path()).unwrap();

        assert_eq!(report.restored, vec![spec.name.to_owned()]);
        assert_eq!(
            std::fs::read(root.path().join(spec.name)).unwrap(),
            b"old-host"
        );
        assert!(!backup_path(root.path(), spec.name).exists());
    }

    #[test]
    fn recover_drops_unapplied_state_and_cleans_staging() {
        let root = tempfile::tempdir().unwrap();
        let spec = host_spec();
        std::fs::write(root.path().join(spec.name), b"old-host").unwrap();
        let state = AppliedState {
            tag: "v0.3.3".to_owned(),
            files: vec![AppliedFile {
                name: spec.name.to_owned(),
                sha256: stt_platform::sha256_bytes(b"new-host"),
            }],
        };
        write_state(root.path(), &state).unwrap();
        std::fs::create_dir_all(staging_dir(root.path())).unwrap();
        std::fs::write(staging_dir(root.path()).join("tmp"), b"x").unwrap();

        let report = recover(root.path()).unwrap();

        assert!(report.confirmed.is_empty());
        assert_eq!(
            std::fs::read(root.path().join(spec.name)).unwrap(),
            b"old-host"
        );
        assert!(!state_file(root.path()).exists());
        assert!(!staging_dir(root.path()).exists());
    }

    #[test]
    fn recover_is_idempotent_and_clears_legacy_state() {
        let root = tempfile::tempdir().unwrap();
        let legacy = legacy_state_file(root.path());
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "v0.3.2").unwrap();

        let first = recover(root.path()).unwrap();
        let second = recover(root.path()).unwrap();

        assert_eq!(first, RecoveryReport::default());
        assert_eq!(second, RecoveryReport::default());
        assert!(!legacy.exists());
    }

    #[test]
    fn current_version_parses() {
        let text = env!("CARGO_PKG_VERSION");
        assert!(Version::parse(text).is_some());
    }
}
