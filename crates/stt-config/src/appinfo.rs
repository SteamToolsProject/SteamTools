//! 只从本地缓存读名称和封面, `common/name` 的键编号是 4.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

const APPINFO_PATH: &str = "appcache/appinfo.vdf";
const LIBRARY_CACHE_PATH: &str = "appcache/librarycache";
const COMMON_NAME_SUFFIX: [u8; 10] = [0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x04, 0x00, 0x00, 0x00];
const MAX_NAME_LEN: usize = 256;

pub fn app_names(steam_root: &Path, app_ids: &[u32]) -> BTreeMap<u32, String> {
    let path = steam_root.join(APPINFO_PATH);
    let Ok(bytes) = std::fs::read(path) else {
        return BTreeMap::new();
    };

    let wanted: HashSet<u32> = app_ids.iter().copied().collect();
    let mut names = BTreeMap::new();
    let suffix_len = COMMON_NAME_SUFFIX.len();
    let pattern_len = 4 + suffix_len;
    let Some(last_offset) = bytes.len().checked_sub(pattern_len) else {
        return names;
    };
    if wanted.is_empty() {
        return names;
    }
    for offset in 0..=last_offset {
        if bytes[offset + 4..offset + 4 + suffix_len] != COMMON_NAME_SUFFIX {
            continue;
        }
        let app_id = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]);
        if wanted.contains(&app_id) {
            if let Some(name) = read_name(&bytes, offset + pattern_len) {
                names.insert(app_id, name);
            }
        }
    }
    names
}

/// 复用 Steam 本地已下载的封面缓存, 优先横幅, 没有再退回竖版.
pub fn app_capsule_path(steam_root: &Path, app_id: u32) -> Option<PathBuf> {
    let dir = steam_root.join(LIBRARY_CACHE_PATH).join(app_id.to_string());
    for name in ["header.jpg", "capsule_616x353.jpg", "library_600x900.jpg"] {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// 只收页面要用的图: 本地缓存优先, 没有就让面板自己回退.
pub fn app_capsule_paths(steam_root: &Path, app_ids: &[u32]) -> BTreeMap<u32, String> {
    let mut paths = BTreeMap::new();
    for app_id in app_ids {
        if let Some(path) = app_capsule_path(steam_root, *app_id) {
            paths.insert(*app_id, path.display().to_string());
        }
    }
    paths
}

/// 把本地已下载的封面读成 data URI. 页面 CSP 会拦 file://, 只能把字节带进快照.
/// 读取失败或文件过大直接跳过, 让面板走回退.
pub fn app_capsule_data_uris(steam_root: &Path, app_ids: &[u32]) -> BTreeMap<u32, String> {
    const MAX_CAPSULE_BYTES: u64 = 256 * 1024;
    let mut uris = BTreeMap::new();
    for app_id in app_ids {
        let Some(path) = app_capsule_path(steam_root, *app_id) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.len() == 0 || meta.len() > MAX_CAPSULE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        uris.insert(
            *app_id,
            format!("data:image/jpeg;base64,{}", base64_encode(&bytes)),
        );
    }
    uris
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(n >> 6) as usize & 63] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[n as usize & 63] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
fn find_name(bytes: &[u8], app_id: u32) -> Option<String> {
    let mut pattern = [0u8; 14];
    pattern[..4].copy_from_slice(&app_id.to_le_bytes());
    pattern[4..].copy_from_slice(&COMMON_NAME_SUFFIX);
    let offset = bytes
        .windows(pattern.len())
        .position(|window| window == pattern)?;
    read_name(bytes, offset + pattern.len())
}

fn read_name(bytes: &[u8], start: usize) -> Option<String> {
    let relative_end = bytes[start..bytes.len().min(start + MAX_NAME_LEN)]
        .iter()
        .position(|byte| *byte == 0)?;
    let raw = &bytes[start..start + relative_end];
    let Ok(name) = std::str::from_utf8(raw) else {
        return None;
    };
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return None;
    }
    Some(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_name_from_binary_appinfo_shape() {
        let mut bytes = 730u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&COMMON_NAME_SUFFIX);
        bytes.extend_from_slice(b"Example Game\0");
        assert_eq!(find_name(&bytes, 730).as_deref(), Some("Example Game"));
    }

    #[test]
    fn ignores_invalid_or_missing_names() {
        let mut bytes = 42u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&COMMON_NAME_SUFFIX);
        bytes.extend_from_slice(b"\xff\0");
        assert!(find_name(&bytes, 42).is_none());
        assert!(find_name(&bytes, 43).is_none());
    }

    #[test]
    fn finds_local_capsule_and_prefers_header() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(LIBRARY_CACHE_PATH).join("730");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("library_600x900.jpg"), b"x").unwrap();

        assert_eq!(
            app_capsule_path(root.path(), 730),
            Some(dir.join("library_600x900.jpg"))
        );
        std::fs::write(dir.join("capsule_616x353.jpg"), b"x").unwrap();
        assert_eq!(
            app_capsule_path(root.path(), 730),
            Some(dir.join("capsule_616x353.jpg"))
        );
        std::fs::write(dir.join("header.jpg"), b"x").unwrap();
        assert_eq!(
            app_capsule_path(root.path(), 730),
            Some(dir.join("header.jpg"))
        );
        assert!(app_capsule_path(root.path(), 731).is_none());

        let uris = app_capsule_data_uris(root.path(), &[730, 731]);
        let uri = uris.get(&730).expect("local capsule becomes a data uri");
        assert!(uri.starts_with("data:image/jpeg;base64,"));
        assert!(!uris.contains_key(&731));
    }

    #[test]
    fn reads_requested_names_from_steam_root_cache() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(APPINFO_PATH);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = 730u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&COMMON_NAME_SUFFIX);
        bytes.extend_from_slice(b"Example Game\0");
        std::fs::write(path, bytes).unwrap();

        let names = app_names(root.path(), &[730, 731]);
        assert_eq!(names.get(&730).map(String::as_str), Some("Example Game"));
        assert!(!names.contains_key(&731));
    }
}
