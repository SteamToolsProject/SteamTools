//! 安装器只暂停本机已核对的两个共享文件. 各文件的实际位置也是中断恢复记录.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use stt_platform::{sha256_bytes, GuardedFile};

use crate::{backup_path, worker, UpdateError, COMPONENTS, DWMAPI_FILE_NAME, XINPUT_FILE_NAME};

const SHARED: [&str; 2] = [DWMAPI_FILE_NAME, XINPUT_FILE_NAME];
const RECEIPT: &str = "installed.sha256";

fn saved(root: &Path, name: &str) -> PathBuf {
    root.join(format!("{name}.stt-paused"))
}

// 只有明确不存在才算空闲. 目录、断开的链接和无法读取的文件都要保留.
fn vacant(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

pub(crate) fn check_active(root: &Path) -> Result<(), UpdateError> {
    if SHARED.iter().all(|name| vacant(&saved(root, name))) {
        Ok(())
    } else {
        Err(UpdateError::Paused)
    }
}

struct Change {
    file: GuardedFile,
    from: PathBuf,
    to: PathBuf,
}

fn verify_receipt(root: &Path, digest: &str) -> io::Result<(GuardedFile, String)> {
    let file = GuardedFile::open(&stt_platform::data_dir(root).join(RECEIPT))?;
    let record = file.read_text(512)?;
    if !sha256_bytes(record.as_bytes()).eq_ignore_ascii_case(digest)
        || record.lines().count() != 6
        || record.lines().skip(3).any(|line| line != "-")
    {
        return Err(io::Error::other("安装记录已变化或有未处理的备份"));
    }
    Ok((file, record))
}

// mask 由向导确认页传入. 0 表示暂停, 其余值仅恢复已暂存的文件.
// 先锁住所有原件, 后续按同一句柄改名. 失败时原路撤销, 绝不覆盖新出现的文件.
fn apply(
    root: &Path,
    mask: u8,
    digest: &str,
    mut before_move: impl FnMut(usize),
) -> io::Result<()> {
    let (_receipt, record) = verify_receipt(root, digest)?;
    let mut unchanged = Vec::new();
    let mut changes = Vec::new();
    for (index, (spec, expected)) in COMPONENTS.iter().zip(record.lines()).enumerate() {
        let live = root.join(spec.name);
        let inactive = saved(root, spec.name);
        let paused = index != 0 && mask & (1 << (index - 1)) != 0;
        let (from, to) = if paused {
            (inactive, live)
        } else {
            (live, inactive)
        };
        if !vacant(&backup_path(root, spec.name)) || (index != 0 && !vacant(&to)) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let file = GuardedFile::open(&from)?;
        if crate::ownership::is_ost_file(expected) || !file.sha256()?.eq_ignore_ascii_case(expected)
        {
            return Err(io::Error::other("文件与确认的安装记录不符"));
        }
        if index == 0 || (mask != 0 && !paused) {
            unchanged.push(file);
        } else {
            changes.push(Change { file, from, to });
        }
    }
    for (index, change) in changes.iter().enumerate() {
        before_move(index);
        if let Err(error) = change.file.rename_noclobber(&change.to) {
            for previous in changes[..index].iter().rev() {
                previous.file.rename_noclobber(&previous.from)?;
            }
            return Err(error);
        }
    }
    Ok(())
}

/// 安装器已核对整套发布文件. 取得更新锁后再次核对确认时的记录及每个文件.
pub fn change_state(root: &Path, mask: u8, digest: &str) -> Result<(), UpdateError> {
    if mask > 3 || !root.is_absolute() || !root.join("steam.exe").is_file() {
        return Err(UpdateError::Ownership(RECEIPT));
    }
    let _lock = worker::acquire_lock(root)?;
    apply(root, mask, digest, |_| {}).map_err(|_| UpdateError::Ownership(RECEIPT))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lock_file, ownership::Ownership};

    fn fixture(root: &Path) -> String {
        fs::write(root.join("steam.exe"), b"fixture").unwrap();
        for spec in COMPONENTS {
            fs::write(root.join(spec.name), spec.name).unwrap();
        }
        Ownership::fixture(root);
        stt_platform::sha256_file(&stt_platform::data_dir(root).join(RECEIPT)).unwrap()
    }

    fn verify(root: &Path, mask: u8) {
        for (i, name) in SHARED.iter().enumerate() {
            let path = if mask & (1 << i) == 0 {
                root.join(name)
            } else {
                saved(root, name)
            };
            assert_eq!(fs::read(path).unwrap(), name.as_bytes());
        }
        assert_eq!(check_active(root).is_ok(), mask == 0);
        assert!(!lock_file(root).exists());
    }

    #[test]
    fn second_destination_taken_rolls_back_without_clobbering() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let digest = fixture(root);
        for mask in [0, 3] {
            let taken = if mask == 0 {
                saved(root, SHARED[1])
            } else {
                root.join(SHARED[1])
            };
            let result = apply(root, mask, &digest, |index| {
                if index == 1 {
                    fs::write(&taken, b"external").unwrap();
                }
            });
            assert!(result.is_err());
            assert_eq!(fs::read(&taken).unwrap(), b"external");
            fs::remove_file(&taken).unwrap();
            verify(root, mask);
            change_state(root, mask, &digest).unwrap();
        }
        verify(root, 0);
    }

    #[test]
    fn occupied_rollback_preserves_both_copies_until_retry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let digest = fixture(root);
        let original = root.join(SHARED[0]);
        let other = saved(root, SHARED[1]);
        let result = apply(root, 0, &digest, |index| {
            if index == 1 {
                fs::write(&original, b"external-a").unwrap();
                fs::write(&other, b"external-b").unwrap();
            }
        });
        assert!(result.is_err());
        assert!(change_state(root, 1, &digest).is_err());
        verify(root, 1);
        assert_eq!(fs::read(&original).unwrap(), b"external-a");
        assert_eq!(fs::read(&other).unwrap(), b"external-b");
        fs::remove_file(original).unwrap();
        fs::remove_file(other).unwrap();
        change_state(root, 1, &digest).unwrap();
        verify(root, 0);
    }

    #[test]
    fn process_exit_between_renames_recovers_both_directions() {
        const CHILD: &str = "STT_TEST_PAUSE_INTERRUPT";
        if let Ok(mask) = std::env::var(CHILD) {
            let root = Path::new(".");
            assert_eq!(fs::read("steam.exe").unwrap(), b"fixture");
            let _guard = worker::acquire_lock(root).unwrap();
            let path = stt_platform::data_dir(root).join(RECEIPT);
            let digest = stt_platform::sha256_file(&path).unwrap();
            apply(root, mask.parse().unwrap(), &digest, |index| {
                if index == 1 {
                    std::process::exit(42);
                }
            })
            .unwrap();
            panic!("expected child exit");
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let digest = fixture(root);
        for (start, partial) in [(0, 1), (3, 2)] {
            if start == 3 {
                change_state(root, 0, &digest).unwrap();
            }
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "maintenance::tests::process_exit_between_renames_recovers_both_directions",
                ])
                .current_dir(root)
                .env(CHILD, start.to_string())
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(42));
            verify(root, partial);
            assert!(change_state(root, start, &digest).is_err());
            change_state(root, partial, &digest).unwrap();
            verify(root, 0);
        }
    }

    #[test]
    fn modified_receipt_link_backup_and_locked_file_prevent_any_move() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let digest = fixture(root);
        let shared = root.join(SHARED[1]);
        let receipt = stt_platform::data_dir(root).join(RECEIPT);
        let original = fs::read_to_string(&receipt).unwrap();
        fs::write(&receipt, original.to_ascii_uppercase()).unwrap();
        assert!(change_state(root, 0, &digest).is_err());
        fs::write(receipt, original).unwrap();
        let link = root.join("link");
        fs::hard_link(&shared, &link).unwrap();
        assert!(change_state(root, 0, &digest).is_err());
        fs::remove_file(link).unwrap();
        let backup = backup_path(root, SHARED[1]);
        fs::write(&backup, b"other").unwrap();
        assert!(change_state(root, 0, &digest).is_err());
        assert_eq!(fs::read(&backup).unwrap(), b"other");
        fs::remove_file(backup).unwrap();
        let file = GuardedFile::open(&shared).unwrap();
        assert!(change_state(root, 0, &digest).is_err());
        drop(file);
        verify(root, 0);
        change_state(root, 0, &digest).unwrap();
        verify(root, 3);
    }
}
