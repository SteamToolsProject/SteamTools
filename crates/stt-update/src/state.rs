//! 待重启生效的更新状态: tag + 每文件期望 SHA-256.

use std::path::Path;

use crate::error::UpdateError;
use crate::{state_file, update_dir};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedFile {
    pub name: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedState {
    pub tag: String,
    pub files: Vec<AppliedFile>,
}

impl AppliedState {
    pub fn new(tag: &str) -> Self {
        Self {
            tag: tag.to_owned(),
            files: Vec::new(),
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut tag = None;
        let mut files = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if let Some(value) = line.strip_prefix("tag=") {
                if is_valid_tag(value) {
                    tag = Some(value.to_owned());
                }
            } else if let Some(rest) = line.strip_prefix("file ") {
                let Some((name, sha)) = rest.split_once('=') else {
                    continue;
                };
                if is_valid_name(name) && is_sha256(sha) {
                    files.push(AppliedFile {
                        name: name.to_owned(),
                        sha256: sha.to_ascii_lowercase(),
                    });
                }
            }
        }
        Some(Self { tag: tag?, files })
    }

    pub fn render(&self) -> String {
        let mut out = format!("tag={}\n", self.tag);
        for file in &self.files {
            out.push_str(&format!("file {}={}\n", file.name, file.sha256));
        }
        out
    }

    pub fn upsert(&mut self, name: &str, sha256: &str) {
        if let Some(existing) = self.files.iter_mut().find(|file| file.name == name) {
            existing.sha256 = sha256.to_ascii_lowercase();
        } else {
            self.files.push(AppliedFile {
                name: name.to_owned(),
                sha256: sha256.to_ascii_lowercase(),
            });
        }
    }

    pub fn remove(&mut self, name: &str) {
        self.files.retain(|file| file.name != name);
    }
}

fn is_valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 64
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
}

fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !name.contains("..")
}

fn is_sha256(sha: &str) -> bool {
    sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn read_state(steam_root: &Path) -> Result<Option<AppliedState>, UpdateError> {
    let path = state_file(steam_root);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(UpdateError::Io { path, source }),
    };
    Ok(AppliedState::parse(&text))
}

pub fn write_state(steam_root: &Path, state: &AppliedState) -> Result<(), UpdateError> {
    let dir = update_dir(steam_root);
    std::fs::create_dir_all(&dir).map_err(|source| UpdateError::Io {
        path: dir.clone(),
        source,
    })?;
    let path = state_file(steam_root);
    let tmp = dir.join("state.txt.tmp");
    let bytes = state.render();
    write_synced(&tmp, bytes.as_bytes())?;
    std::fs::rename(&tmp, &path).map_err(|source| UpdateError::Io {
        path: path.clone(),
        source,
    })
}

pub(crate) fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), UpdateError> {
    use std::io::Write;

    let mut file = std::fs::File::create(path).map_err(|source| UpdateError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    file.write_all(bytes).map_err(|source| UpdateError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    file.sync_all().map_err(|source| UpdateError::Io {
        path: path.to_path_buf(),
        source,
    })
}

pub fn remove_state(steam_root: &Path) -> Result<(), UpdateError> {
    let path = state_file(steam_root);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(UpdateError::Io { path, source }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(ch: char) -> String {
        ch.to_string().repeat(64)
    }

    #[test]
    fn round_trips_state() {
        let mut state = AppliedState::new("v0.3.3");
        state.upsert("stbase.dll", &sha('a'));
        state.upsert("dwmapi.dll", &sha('b'));
        let rendered = state.render();
        assert_eq!(AppliedState::parse(&rendered), Some(state));
    }

    #[test]
    fn skips_malformed_lines() {
        let text = format!(
            "tag=v0.3.3\nfile ../evil={}\nfile stbase.dll=nothex\nfile dwmapi.dll={}\n",
            sha('a'),
            sha('c')
        );
        let state = AppliedState::parse(&text).unwrap();
        assert_eq!(state.tag, "v0.3.3");
        assert_eq!(state.files.len(), 1);
        assert_eq!(state.files[0].name, "dwmapi.dll");
    }

    #[test]
    fn upsert_replaces_existing_and_remove_filters() {
        let mut state = AppliedState::new("v0.3.3");
        state.upsert("stbase.dll", &sha('a'));
        state.upsert("stbase.dll", &sha('b'));
        assert_eq!(state.files.len(), 1);
        assert_eq!(state.files[0].sha256, sha('b'));
        state.remove("stbase.dll");
        assert!(state.files.is_empty());
    }

    #[test]
    fn missing_tag_is_invalid() {
        assert_eq!(AppliedState::parse("file stbase.dll=abc"), None);
    }

    #[test]
    fn writes_and_reads_state_file() {
        let root = tempfile::tempdir().unwrap();
        let mut state = AppliedState::new("v0.3.3");
        state.upsert("dwmapi.dll", &sha('d'));
        write_state(root.path(), &state).unwrap();
        assert_eq!(read_state(root.path()).unwrap(), Some(state));
        remove_state(root.path()).unwrap();
        assert_eq!(read_state(root.path()).unwrap(), None);
    }
}
