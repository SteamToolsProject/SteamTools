//! 本地云存档存储: 文本 manifest + 内容寻址 blob + 上传暂存区.
//!
//! 目录布局 `<root>/<account>/<app>/`:
//! - `manifest.dat`: change number 与文件元数据
//! - `blobs/<sha1>`: 文件内容
//! - `staging/<sha1(name)>`: 上传中的临时内容

use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use super::sha1::{hex_decode, hex_encode, sha1};

const DEFAULT_ROOT_TOKEN: &str = "%GameInstall%";
const MAX_CLEAN_NAME_BYTES: usize = 512;
const MANIFEST_HEADER: &str = "v1";
pub(crate) const MAX_RAW_BYTES: usize = 512 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileMeta {
    pub sha: [u8; 20],
    pub size: u64,
    pub timestamp: u64,
    pub platforms: u32,
    /// 原始上传带的根 token, 如 `%GameInstall%`.
    pub token: String,
}

impl FileMeta {
    pub(crate) fn token_or_default(&self) -> &str {
        if self.token.is_empty() {
            DEFAULT_ROOT_TOKEN
        } else {
            self.token.as_str()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Manifest {
    pub change_number: u64,
    pub files: BTreeMap<String, FileMeta>,
}

impl Manifest {
    fn encode(&self) -> String {
        let mut out = String::new();
        out.push_str(MANIFEST_HEADER);
        out.push('\n');
        out.push_str(&format!("cn\t{}\n", self.change_number));
        for (name, meta) in &self.files {
            out.push_str(&format!(
                "file\t{}\t{}\t{}\t{}\t{}\t{}\n",
                hex_encode(&meta.sha),
                meta.size,
                meta.timestamp,
                meta.platforms,
                meta.token,
                name
            ));
        }
        out
    }

    fn decode(text: &str) -> Self {
        let mut manifest = Manifest::default();
        let mut lines = text.lines();
        if lines.next() != Some(MANIFEST_HEADER) {
            return manifest;
        }
        for line in lines {
            let mut parts = line.splitn(7, '\t');
            match parts.next() {
                Some("cn") => {
                    manifest.change_number = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                }
                Some("file") => {
                    let Some(sha) = parts
                        .next()
                        .and_then(hex_decode)
                        .and_then(|bytes| <[u8; 20]>::try_from(bytes).ok())
                    else {
                        continue;
                    };
                    let size = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                    let timestamp = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                    let platforms = parts
                        .next()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(u32::MAX);
                    let token = parts.next().unwrap_or_default().to_owned();
                    let Some(name) = parts.next() else {
                        continue;
                    };
                    if !is_valid_clean_name(name) {
                        continue;
                    }
                    manifest.files.insert(
                        name.to_owned(),
                        FileMeta {
                            sha,
                            size,
                            timestamp,
                            platforms,
                            token,
                        },
                    );
                }
                _ => {}
            }
        }
        manifest
    }
}

/// 去掉 `%Root%` 前缀并把反斜杠归一为 `/`; 非法名字返回 None.
pub(crate) fn clean_name(filename: &str) -> Option<String> {
    let stripped = strip_root_token(filename);
    let normalized = stripped.replace('\\', "/");
    let trimmed = normalized.trim_start_matches('/');
    if is_valid_clean_name(trimmed) {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

/// 校验已去掉根 token 的相对云路径 (不含首斜杠).
pub(crate) fn is_valid_clean_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_CLEAN_NAME_BYTES {
        return false;
    }
    if name.starts_with('/') || name.ends_with('/') || name.contains('\\') || name.starts_with('%')
    {
        return false;
    }
    if name.chars().any(char::is_control) {
        return false;
    }
    for segment in name.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return false;
        }
        if segment.contains(':') {
            return false;
        }
    }
    true
}

pub(crate) fn strip_root_token(filename: &str) -> &str {
    if let Some(rest) = filename.strip_prefix('%') {
        if let Some(end) = rest.find('%') {
            let after = &rest[end + 1..];
            if !after.is_empty() {
                return after.trim_start_matches(['\r', '\n']);
            }
        }
    }
    filename
}

pub(crate) fn extract_root_token(filename: &str) -> String {
    if let Some(rest) = filename.strip_prefix('%') {
        if let Some(end) = rest.find('%') {
            if end + 1 < rest.len() {
                return filename[..end + 2].to_owned();
            }
        }
    }
    String::new()
}

pub(crate) fn app_dir(root: &Path, account_id: u32, app_id: u32) -> PathBuf {
    root.join(account_id.to_string()).join(app_id.to_string())
}

pub(crate) fn manifest_path(root: &Path, account_id: u32, app_id: u32) -> PathBuf {
    app_dir(root, account_id, app_id).join("manifest.dat")
}

pub(crate) fn blob_dir(root: &Path, account_id: u32, app_id: u32) -> PathBuf {
    app_dir(root, account_id, app_id).join("blobs")
}

fn staging_dir(root: &Path, account_id: u32, app_id: u32) -> PathBuf {
    app_dir(root, account_id, app_id).join("staging")
}

pub(crate) fn blob_path(root: &Path, account_id: u32, app_id: u32, sha: &[u8; 20]) -> PathBuf {
    blob_dir(root, account_id, app_id).join(hex_encode(sha))
}

pub(crate) fn staging_path(root: &Path, account_id: u32, app_id: u32, name: &str) -> PathBuf {
    staging_dir(root, account_id, app_id).join(hex_encode(&sha1(name.as_bytes())))
}

/// 读 manifest; 不存在或损坏返回默认空表.
pub(crate) fn load_manifest(root: &Path, account_id: u32, app_id: u32) -> Manifest {
    let path = manifest_path(root, account_id, app_id);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Manifest::default();
    };
    Manifest::decode(&text)
}

/// 原子写 manifest (先写临时文件再替换).
pub(crate) fn save_manifest(
    root: &Path,
    account_id: u32,
    app_id: u32,
    manifest: &Manifest,
) -> std::io::Result<()> {
    let dir = app_dir(root, account_id, app_id);
    std::fs::create_dir_all(&dir)?;
    let path = manifest_path(root, account_id, app_id);
    write_atomic(&path, manifest.encode().as_bytes())
}

pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path has no parent",
        ));
    };
    std::fs::create_dir_all(parent)?;
    let temp = path.with_extension(format!(
        "{}.tmp",
        path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("new")
    ));
    std::fs::write(&temp, data)?;
    if std::fs::rename(&temp, path).is_err() {
        // Windows 上目标已存在时 rename 可能失败, 先删再换.
        let _ = std::fs::remove_file(path);
        std::fs::rename(&temp, path)?;
    }
    Ok(())
}

pub(crate) fn write_blob(
    root: &Path,
    account_id: u32,
    app_id: u32,
    sha: &[u8; 20],
    data: &[u8],
) -> std::io::Result<()> {
    write_atomic(&blob_path(root, account_id, app_id, sha), data)
}

pub(crate) fn read_blob(
    root: &Path,
    account_id: u32,
    app_id: u32,
    sha: &[u8; 20],
) -> Option<Vec<u8>> {
    std::fs::read(blob_path(root, account_id, app_id, sha)).ok()
}

pub(crate) fn blob_exists(root: &Path, account_id: u32, app_id: u32, sha: &[u8; 20]) -> bool {
    blob_path(root, account_id, app_id, sha).is_file()
}

pub(crate) fn remove_blob(root: &Path, account_id: u32, app_id: u32, sha: &[u8; 20]) {
    let _ = std::fs::remove_file(blob_path(root, account_id, app_id, sha));
}

pub(crate) fn write_staging(
    root: &Path,
    account_id: u32,
    app_id: u32,
    name: &str,
    data: &[u8],
) -> std::io::Result<()> {
    write_atomic(&staging_path(root, account_id, app_id, name), data)
}

pub(crate) fn read_staging(
    root: &Path,
    account_id: u32,
    app_id: u32,
    name: &str,
) -> Option<Vec<u8>> {
    std::fs::read(staging_path(root, account_id, app_id, name)).ok()
}

pub(crate) fn remove_staging(root: &Path, account_id: u32, app_id: u32, name: &str) {
    let _ = std::fs::remove_file(staging_path(root, account_id, app_id, name));
}

/// 解包 Steam 云端压缩封装 (单条目名为 `z` 的 ZIP); 非该格式返回 None.
pub(crate) fn maybe_decompress_cloud_zip(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 4 || data[..4] != [0x50, 0x4b, 0x03, 0x04] {
        return None;
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(data)).ok()?;
    if archive.len() != 1 {
        return None;
    }
    let mut entry = archive.by_index(0).ok()?;
    if entry.name() != "z" || entry.size() > MAX_RAW_BYTES as u64 {
        return None;
    }
    let mut out = Vec::with_capacity(entry.size() as usize);
    entry.read_to_end(&mut out).ok()?;
    Some(out)
}

const UNRESERVED: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.~";

/// 百分号编码单个路径段, 保留 RFC 3986 unreserved 字符.
pub(crate) fn encode_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        if UNRESERVED.contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// 解码百分号编码的路径段.
pub(crate) fn decode_segment(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                if index + 2 >= bytes.len() {
                    return None;
                }
                let high = hex_value(bytes[index + 1])?;
                let low = hex_value(bytes[index + 2])?;
                out.push((high << 4) | low);
                index += 3;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_root_token_and_paths() {
        assert_eq!(
            clean_name("%WinAppDataLocalLow%/Game/save.dat").as_deref(),
            Some("Game/save.dat")
        );
        assert_eq!(
            clean_name("%GameInstall%\\Save\\slot.sav").as_deref(),
            Some("Save/slot.sav")
        );
        assert_eq!(clean_name("plain.dat").as_deref(), Some("plain.dat"));
        assert_eq!(clean_name("%OnlyToken%"), None);
        assert_eq!(clean_name("a/../b"), None);
        assert_eq!(clean_name("C:/x.dat"), None);
        assert_eq!(clean_name("a//b"), None);
        assert_eq!(clean_name(""), None);
    }

    #[test]
    fn extracts_root_token() {
        assert_eq!(
            extract_root_token("%WinAppDataLocalLow%/Game/save.dat"),
            "%WinAppDataLocalLow%"
        );
        assert_eq!(extract_root_token("plain.dat"), "");
        assert_eq!(extract_root_token("%OnlyToken%"), "");
    }

    #[test]
    fn manifest_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let sha = sha1(b"save");
        let mut manifest = Manifest {
            change_number: 7,
            ..Manifest::default()
        };
        manifest.files.insert(
            "Game/save.dat".into(),
            FileMeta {
                sha,
                size: 4,
                timestamp: 1_700_000_000,
                platforms: u32::MAX,
                token: "%GameInstall%".into(),
            },
        );
        save_manifest(root.path(), 12, 34, &manifest).unwrap();
        let loaded = load_manifest(root.path(), 12, 34);
        assert_eq!(loaded, manifest);
        // 缺文件时返回空 manifest.
        assert_eq!(load_manifest(root.path(), 12, 35), Manifest::default());
    }

    #[test]
    fn url_segment_round_trip() {
        let name = "Game/save slot 01.dat";
        let encoded = encode_segment(name);
        assert_eq!(encoded, "Game%2Fsave%20slot%2001.dat");
        assert_eq!(decode_segment(&encoded).as_deref(), Some(name));
        assert_eq!(decode_segment("bad%2").as_deref(), None);
        assert_eq!(decode_segment("bad%zz").as_deref(), None);
    }

    #[test]
    fn rejects_corrupt_or_bad_manifest() {
        let root = tempfile::tempdir().unwrap();
        let path = manifest_path(root.path(), 1, 2);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "v1\ncn\t3\nfile\t0000000000000000000000000000000000000000\t1\t2\t4294967295\t\t../evil\nfile\tzz\t1\t2\t1\t\tok.dat\n",
        )
        .unwrap();
        let manifest = load_manifest(root.path(), 1, 2);
        assert_eq!(manifest.change_number, 3);
        assert!(manifest.files.is_empty());
    }

    #[test]
    fn rejects_non_cloud_zip() {
        assert!(maybe_decompress_cloud_zip(b"plain").is_none());
        assert!(maybe_decompress_cloud_zip(b"PK\x03\x04garbage").is_none());
    }

    #[test]
    fn blob_and_staging_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let data = b"hello cloud";
        let sha = sha1(data);
        write_blob(root.path(), 1, 2, &sha, data).unwrap();
        assert_eq!(
            read_blob(root.path(), 1, 2, &sha).as_deref(),
            Some(data.as_slice())
        );
        write_staging(root.path(), 1, 2, "Game/a.dat", data).unwrap();
        assert_eq!(
            read_staging(root.path(), 1, 2, "Game/a.dat").as_deref(),
            Some(data.as_slice())
        );
        remove_staging(root.path(), 1, 2, "Game/a.dat");
        assert!(read_staging(root.path(), 1, 2, "Game/a.dat").is_none());
    }
}
