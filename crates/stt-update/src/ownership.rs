//! 安装器与更新器共用的文件记录. 固定顺序为三个组件及其备份, 不接受外部路径.

use std::path::{Path, PathBuf};

use crate::swap::hash_if_exists;
use crate::{backup_path, component_path, UpdateError, COMPONENTS};

const RECORD: &str = "installed.sha256";
const COUNT: usize = COMPONENTS.len();
const RELEASES: &str = include_str!("../../../installer/legacy-releases.txt");
const OST_RELEASES: &str = include_str!("../../../installer/ost-releases.txt");

// 即使本地安装记录误收了其他工具的文件, 也不允许替换或恢复这些内容.
pub(crate) fn is_ost_file(hash: &str) -> bool {
    hash.len() == 64
        && OST_RELEASES.lines().any(|row| {
            row.split_ascii_whitespace()
                .skip(2)
                .any(|value| value.eq_ignore_ascii_case(hash))
        })
}

pub(crate) struct Ownership {
    hashes: Vec<String>,
}

fn record_path(root: &Path) -> PathBuf {
    stt_platform::data_dir(root).join(RECORD)
}

impl Ownership {
    pub(crate) fn read(root: &Path) -> Result<Self, UpdateError> {
        Self::read_with_releases(root, RELEASES)
    }

    fn read_with_releases(root: &Path, releases: &str) -> Result<Self, UpdateError> {
        let path = record_path(root);
        let mut hashes = match std::fs::read_to_string(&path) {
            Ok(text) => {
                let hashes: Vec<_> = text.lines().map(str::to_ascii_lowercase).collect();
                if hashes.len() != COUNT * 2
                    || hashes.iter().enumerate().any(|(i, s)| {
                        (i < COUNT || s != "-")
                            && (s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
                    })
                {
                    return Err(UpdateError::Ownership(RECORD));
                }
                hashes
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Self::migrate(root, releases);
            }
            Err(source) => return Err(UpdateError::Io { path, source }),
        };
        // 预写记录后尚未替换, 或已回滚但还没来得及刷新记录.
        let mut changed = false;
        for (i, spec) in COMPONENTS.iter().enumerate() {
            if hashes[i + COUNT] != "-"
                && Self::digest(&backup_path(root, spec.name), spec.name)? == "-"
                && Self::digest(&component_path(root, spec.name), spec.name)? == hashes[i + COUNT]
            {
                hashes[i] = std::mem::replace(&mut hashes[i + COUNT], "-".into());
                changed = true;
            }
        }
        let record = Self { hashes };
        record.check(root)?;
        if changed {
            record.persist(root)?;
        }
        Ok(record)
    }

    // 旧版只认内置清单中的整套文件, 不使用目标目录里的 checksums.sha256.
    fn migrate(root: &Path, releases: &str) -> Result<Self, UpdateError> {
        let mut hashes = Vec::with_capacity(COUNT * 2);
        for spec in &COMPONENTS {
            hashes.push(Self::digest(&component_path(root, spec.name), spec.name)?);
        }
        let primary = hashes.join(" ");
        let published = releases.lines().filter_map(|line| line.split_once(' '));
        if !published.clone().any(|(_, row)| row == primary) {
            return Err(UpdateError::Ownership(RECORD));
        }
        for (i, spec) in COMPONENTS.iter().enumerate() {
            let old = Self::digest(&backup_path(root, spec.name), spec.name)?;
            if old != "-"
                && !published
                    .clone()
                    .any(|(_, row)| row.split(' ').nth(i) == Some(old.as_str()))
            {
                return Err(UpdateError::Ownership(spec.name));
            }
            hashes.push(old);
        }
        let record = Self { hashes };
        record.check(root)?;
        record.persist(root)?;
        Ok(record)
    }

    fn digest(path: &Path, name: &'static str) -> Result<String, UpdateError> {
        match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok("-".into()),
            Err(source) => Err(UpdateError::Io {
                path: path.to_owned(),
                source,
            }),
            Ok(meta) if !meta.is_file() => Err(UpdateError::Ownership(name)),
            Ok(_) => hash_if_exists(path)?
                .filter(|hash| !is_ost_file(hash))
                .ok_or(UpdateError::Ownership(name)),
        }
    }

    pub(crate) fn check(&self, root: &Path) -> Result<(), UpdateError> {
        for (i, spec) in COMPONENTS.iter().enumerate() {
            let target = component_path(root, spec.name);
            let backup = backup_path(root, spec.name);
            for (index, path) in [(i, target), (i + COUNT, backup)] {
                let actual = Self::digest(&path, spec.name)?;
                if actual != "-" && actual != self.hashes[index] {
                    return Err(UpdateError::Ownership(spec.name));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn recovered(
        &mut self,
        root: &Path,
        restored: &[String],
    ) -> Result<(), UpdateError> {
        if self.hashes[COUNT..].iter().all(|s| s == "-") {
            return Ok(());
        }
        for (i, spec) in COMPONENTS.iter().enumerate() {
            let old = std::mem::replace(&mut self.hashes[i + COUNT], "-".into());
            if restored.iter().any(|name| name == spec.name) {
                self.hashes[i] = old;
            }
        }
        self.check(root)?;
        self.persist(root)
    }

    // 先持久化新旧两个摘要. 文件替换成功后, 即使进程立即退出也有记录可供核对.
    pub(crate) fn prepare_swap(
        &mut self,
        root: &Path,
        name: &'static str,
        digest: String,
    ) -> Result<(), UpdateError> {
        let index = COMPONENTS
            .iter()
            .position(|spec| spec.name == name)
            .ok_or(UpdateError::Ownership(name))?;
        let current = Self::digest(&component_path(root, name), name)?;
        if (current != "-" && current != self.hashes[index])
            || Self::digest(&backup_path(root, name), name)? != "-"
        {
            return Err(UpdateError::Ownership(name));
        }
        self.hashes[index + COUNT] = current;
        self.hashes[index] = digest;
        self.persist(root)
    }

    fn persist(&self, root: &Path) -> Result<(), UpdateError> {
        let path = record_path(root);
        let temp = path.with_extension("sha256.tmp");
        let contents = self.hashes.join("\n") + "\n";
        super::state::write_synced(&temp, contents.as_bytes())?;
        std::fs::rename(&temp, &path).map_err(|source| {
            let _ = std::fs::remove_file(&temp);
            UpdateError::Io { path, source }
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture(root: &Path) {
        let mut hashes = vec!["-".to_owned(); COUNT * 2];
        for (i, component) in COMPONENTS.iter().enumerate() {
            hashes[i] = hash_if_exists(&root.join(component.name))
                .unwrap()
                .unwrap_or_else(|| "0".repeat(64));
            hashes[i + COUNT] =
                Self::digest(&backup_path(root, component.name), component.name).unwrap();
        }
        std::fs::create_dir_all(stt_platform::data_dir(root)).unwrap();
        Self { hashes }.persist(root).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ost_list_protects_members_but_not_archives_or_missing_slots() {
        let mut tags = std::collections::HashSet::new();
        for row in OST_RELEASES.lines() {
            let parts: Vec<_> = row.split_ascii_whitespace().collect();
            assert_eq!(parts.len(), 5);
            assert!(tags.insert(parts[0]));
            assert!(!is_ost_file(parts[1]));
            for (i, hash) in parts.iter().enumerate().skip(1) {
                if i == 4 && *hash == "-" {
                    continue;
                }
                assert_eq!(hash.len(), 64);
                assert!(hash.bytes().all(|c| c.is_ascii_hexdigit()));
                if i > 1 {
                    assert!(is_ost_file(&hash.to_ascii_uppercase()));
                    assert!(!RELEASES.contains(hash));
                }
            }
        }
        assert!(!is_ost_file("-"));
        assert!(tags.contains("v1.2.0") && tags.contains("1.4.8"));
    }

    #[test]
    fn published_versions_have_distinct_complete_rows() {
        let mut versions = std::collections::HashSet::new();
        for line in RELEASES.lines() {
            let (version, hashes) = line.split_once(' ').unwrap();
            assert!(versions.insert(version));
            assert!(crate::version::Version::parse(version).is_some());
            assert_eq!(hashes.split(' ').count(), COUNT);
            for digest in hashes.split(' ') {
                assert_eq!(digest.len(), 64);
                assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
                assert_eq!(digest, digest.to_ascii_lowercase());
            }
        }
        assert!(versions.contains("v0.1.0") && versions.contains("v0.3.6"));
        assert!(versions.contains("v0.4.0"));
    }

    #[test]
    fn only_complete_published_sets_and_matching_backup_slots_migrate() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(stt_platform::data_dir(root)).unwrap();
        let mut releases = String::new();
        for version in ["v1", "v2"] {
            releases.push_str(version);
            for spec in COMPONENTS {
                let body = format!("{version}-{}", spec.name);
                std::fs::write(root.join(spec.name), &body).unwrap();
                releases.push(' ');
                releases.push_str(&stt_platform::sha256_bytes(body.as_bytes()));
            }
            releases.push('\n');
        }
        let migrate = || Ownership::read_with_releases(root, &releases);
        let name = COMPONENTS[1].name;
        let backup = backup_path(root, name);
        std::fs::write(root.join(name), format!("v1-{name}")).unwrap();
        assert!(migrate().is_err());
        std::fs::write(root.join(name), format!("v2-{name}")).unwrap();
        std::fs::write(&backup, format!("v1-{}", COMPONENTS[2].name)).unwrap();
        assert!(migrate().is_err());
        assert!(!record_path(root).exists());
        std::fs::write(&backup, format!("v1-{name}")).unwrap();
        migrate().unwrap();
        assert!(record_path(root).is_file());
        Ownership::read(root).unwrap();
        std::fs::write(record_path(root), b"broken").unwrap();
        assert!(migrate().is_err());
        assert_eq!(std::fs::read(record_path(root)).unwrap(), b"broken");
    }

    #[test]
    fn unknown_host_and_unrecorded_backup_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let host = COMPONENTS[0].name;
        std::fs::write(root.join(host), b"unknown").unwrap();
        std::fs::write(backup_path(root, host), b"other").unwrap();
        assert!(Ownership::read(root).is_err());
        assert_eq!(std::fs::read(root.join(host)).unwrap(), b"unknown");
        assert_eq!(std::fs::read(backup_path(root, host)).unwrap(), b"other");
    }

    #[test]
    fn interruption_before_swap_or_after_rollback_keeps_the_original_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let name = COMPONENTS[1].name;
        std::fs::write(root.join(name), b"before").unwrap();
        Ownership::fixture(root);
        let original = std::fs::read(record_path(root)).unwrap();
        Ownership::read(root)
            .unwrap()
            .prepare_swap(root, name, stt_platform::sha256_bytes(b"after"))
            .unwrap();
        assert_ne!(std::fs::read(record_path(root)).unwrap(), original);
        Ownership::read(root).unwrap();
        assert_eq!(std::fs::read(record_path(root)).unwrap(), original);
    }

    #[test]
    fn interruption_after_swap_verifies_both_files_before_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let name = COMPONENTS[1].name;
        let file = root.join(name);
        let old = backup_path(root, name);
        std::fs::write(&file, b"before").unwrap();
        Ownership::fixture(root);
        Ownership::read(root)
            .unwrap()
            .prepare_swap(root, name, stt_platform::sha256_bytes(b"after"))
            .unwrap();
        std::fs::rename(&file, &old).unwrap();
        std::fs::write(&file, b"other").unwrap();
        assert!(Ownership::read(root).is_err());
        assert_eq!(std::fs::read(&old).unwrap(), b"before");
        std::fs::write(&file, b"after").unwrap();
        let mut record = Ownership::read(root).unwrap();
        let report = crate::swap::recover(root).unwrap();
        record.recovered(root, &report.restored).unwrap();
        assert!(!old.exists());
        assert_eq!(std::fs::read(&file).unwrap(), b"after");
        Ownership::read(root).unwrap();
    }

    #[test]
    fn reads_inno_record_and_rejects_missing_primary_digest() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(stt_platform::data_dir(root.path())).unwrap();
        let record = record_path(root.path());
        let hash = "AB".repeat(32);
        let text = format!("{hash}\r\n{hash}\r\n{hash}\r\n-\r\n-\r\n-\r\n");
        std::fs::write(&record, &text).unwrap();
        Ownership::read(root.path()).unwrap();
        std::fs::write(&record, text.replacen(&hash, "-", 1)).unwrap();
        assert!(matches!(
            Ownership::read(root.path()),
            Err(UpdateError::Ownership(RECORD))
        ));
    }
}
