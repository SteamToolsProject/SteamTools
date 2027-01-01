//! 只从本地 Steam 缓存读名称和封面.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use stt_platform::base64_encode;

const APPINFO_PATH: &str = "appcache/appinfo.vdf";
const LIBRARY_CACHE_PATH: &str = "appcache/librarycache";
const APPINFO_V29: u32 = 0x0756_4429;
// 未识别的缓存仍兼容原来的 common/name 查找方式.
const COMMON_NAME_SUFFIX: [u8; 10] = [0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x04, 0x00, 0x00, 0x00];
const MAX_NAME_LEN: usize = 256;

#[derive(Debug, Default)]
pub struct ManagedAppNames {
    pub display: BTreeMap<u32, String>,
    /// 只保留与显示名不同的原名, 供面板搜索.
    pub originals: BTreeMap<u32, String>,
}

pub fn managed_app_names(steam_root: &Path, app_ids: &[u32]) -> ManagedAppNames {
    let locale = stt_platform::user_interface_language().unwrap_or_default();
    cached_names(steam_root, app_ids, crate::steam_languages(&locale))
}

pub fn app_names(steam_root: &Path, app_ids: &[u32]) -> BTreeMap<u32, String> {
    cached_names(steam_root, app_ids, &[]).display
}

fn cached_names(steam_root: &Path, app_ids: &[u32], languages: &[&str]) -> ManagedAppNames {
    if app_ids.is_empty() {
        return ManagedAppNames::default();
    }
    let path = steam_root.join(APPINFO_PATH);
    let Ok(bytes) = std::fs::read(path) else {
        return ManagedAppNames::default();
    };
    let wanted: HashSet<u32> = app_ids.iter().copied().collect();
    let Some((mut records, keys)) = indexed_cache(&bytes) else {
        return ManagedAppNames {
            display: legacy_names(&bytes, &wanted),
            ..ManagedAppNames::default()
        };
    };

    let mut names = ManagedAppNames::default();
    while let Some(id) = take_u32(&mut records).filter(|id| *id != 0) {
        let Some(record) =
            take_u32(&mut records).and_then(|size| records.split_off(..size as usize))
        else {
            break;
        };
        // v29 的 size 包括 60 字节元数据, 不包括 AppId 和 size 自身.
        let Some(data) = record.get(60..).filter(|_| wanted.contains(&id)) else {
            continue;
        };
        let (original, localized) = common_names(data, &keys, languages);
        if let Some(display) = localized.or(original) {
            names.display.insert(id, display.to_owned());
            if let Some(other) = original.filter(|name| *name != display) {
                names.originals.insert(id, other.to_owned());
            }
        }
    }
    names
}

fn take_u32(bytes: &mut &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.split_off(..4)?.try_into().ok()?))
}

fn take_string<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let end = bytes.iter().position(|byte| *byte == 0)?;
    let value = bytes.split_off(..end)?;
    bytes.split_off_first()?;
    Some(value)
}

// v29 的键编号由每份文件末尾的字符串表决定.
fn indexed_cache(bytes: &[u8]) -> Option<(&[u8], Vec<&[u8]>)> {
    let mut header = bytes;
    if take_u32(&mut header)? != APPINFO_V29 {
        return None;
    }
    take_u32(&mut header)?; // universe
    let offset = u64::from_le_bytes(header.split_off(..8)?.try_into().ok()?);
    let (body, mut table) = bytes.split_at_checked(usize::try_from(offset).ok()?)?;
    let records = body.get(16..)?;
    let count = take_u32(&mut table)?;
    let mut keys = Vec::new();
    for _ in 0..count {
        keys.push(take_string(&mut table)?);
    }
    Some((records, keys))
}

fn common_names<'a>(
    mut data: &'a [u8],
    keys: &[&[u8]],
    languages: &[&str],
) -> (Option<&'a str>, Option<&'a str>) {
    let mut path: Vec<&[u8]> = Vec::new();
    let (mut original, mut localized) = (None, None);
    let mut rank = languages.len();
    while let Some(&kind) = data.split_off_first() {
        if kind == 8 {
            if matches!(path.as_slice(), [b"appinfo", b"common"]) || path.pop().is_none() {
                break;
            }
            continue;
        }
        let Some(&key) = take_u32(&mut data).and_then(|i| keys.get(i as usize)) else {
            break;
        };
        match kind {
            0 if path.len() < 32 => path.push(key),
            1 => {
                let Some(raw) = take_string(&mut data) else {
                    break;
                };
                match path.as_slice() {
                    [b"appinfo", b"common"] if key == b"name" => {
                        original = valid_name(raw);
                        if languages.is_empty() {
                            break;
                        }
                    }
                    [b"appinfo", b"common", b"name_localized"] => {
                        let Some(index) =
                            languages[..rank].iter().position(|s| s.as_bytes() == key)
                        else {
                            continue;
                        };
                        if let Some(name) = valid_name(raw) {
                            localized = Some(name);
                            rank = index;
                        }
                    }
                    _ => {}
                }
            }
            2 | 3 | 4 | 6 if data.split_off(..4).is_some() => {}
            7 | 10 if data.split_off(..8).is_some() => {}
            _ => break,
        }
    }
    (original, localized)
}

fn legacy_names(bytes: &[u8], wanted: &HashSet<u32>) -> BTreeMap<u32, String> {
    let mut names = BTreeMap::new();
    let suffix_len = COMMON_NAME_SUFFIX.len();
    let pattern_len = 4 + suffix_len;
    let Some(last_offset) = bytes.len().checked_sub(pattern_len) else {
        return names;
    };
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
            if let Some(name) = read_name(bytes, offset + pattern_len) {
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

fn read_name(bytes: &[u8], start: usize) -> Option<String> {
    let relative_end = bytes[start..bytes.len().min(start + MAX_NAME_LEN)]
        .iter()
        .position(|byte| *byte == 0)?;
    valid_name(&bytes[start..start + relative_end]).map(str::to_owned)
}

fn valid_name(raw: &[u8]) -> Option<&str> {
    if raw.len() >= MAX_NAME_LEN {
        return None;
    }
    let name = std::str::from_utf8(raw).ok()?.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return None;
    }
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 刻意打乱键编号, 并在无关子树放入另一个同名字段.
    const KEYS: [&str; 8] = [
        "name_localized",
        "name",
        "schinese",
        "tchinese",
        "appinfo",
        "common",
        "other",
        "japanese",
    ];

    fn record(default: &str, translations: &[(&str, &[u8])]) -> Vec<u8> {
        let mut data = Vec::new();
        let mut field = |kind: u8, key: &str, value: &[u8]| {
            data.push(kind);
            let index = KEYS.iter().position(|k| *k == key).unwrap() as u32;
            data.extend(index.to_le_bytes());
            if kind == 1 {
                data.extend(value);
                data.push(0);
            }
        };
        field(0, "appinfo", &[]);
        field(0, "common", &[]);
        field(1, "name", default.as_bytes());
        field(0, "name_localized", &[]);
        for (key, value) in translations {
            field(1, key, value);
        }
        field(0, "other", &[]);
        field(1, "schinese", b"Wrong title");
        data.extend([8; 5]);
        data
    }

    fn cache(records: &[(u32, Vec<u8>)]) -> tempfile::TempDir {
        let mut bytes = APPINFO_V29.to_le_bytes().to_vec();
        bytes.extend(1u32.to_le_bytes());
        bytes.extend([0; 8]);
        for (id, data) in records {
            bytes.extend(id.to_le_bytes());
            bytes.extend((60 + data.len() as u32).to_le_bytes());
            bytes.extend([0; 60]);
            bytes.extend(data);
        }
        bytes.extend([0; 4]);
        let offset = bytes.len() as u64;
        bytes[8..16].copy_from_slice(&offset.to_le_bytes());
        bytes.extend((KEYS.len() as u32).to_le_bytes());
        for key in KEYS {
            bytes.extend(key.as_bytes());
            bytes.push(0);
        }
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(APPINFO_PATH);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        root
    }

    #[test]
    fn localized_titles_follow_windows_locale_and_keep_searchable_originals() {
        let variants = [
            ("tchinese", "繁體".as_bytes()),
            ("schinese", " 简体 ".as_bytes()),
            ("japanese", "日本語".as_bytes()),
        ];
        let root = cache(&[
            (1, record("Original", &variants)),
            (2, record("Default", &[])),
            (3, record("Same", &[("schinese", b"Same")])),
            (4, record("Excluded", &variants)),
        ]);
        for (tag, title) in [
            ("zh-CN", "简体"),
            ("zh-Hant", "繁體"),
            ("ja-JP", "日本語"),
            ("fr-FR", "Original"),
            ("", "Original"),
        ] {
            let names = cached_names(root.path(), &[1, 2, 3], crate::steam_languages(tag));
            assert_eq!(names.display[&1], title);
            assert_eq!(names.display[&2], "Default");
            assert_eq!(names.display[&3], "Same");
            assert!(!names.display.contains_key(&4));
            if title == "Original" {
                assert!(names.originals.is_empty());
            } else {
                assert_eq!(names.originals, BTreeMap::from([(1, "Original".into())]));
            }
        }
        assert_eq!(app_names(root.path(), &[1])[&1], "Original");
    }

    #[test]
    fn bad_translations_and_truncated_entries_do_not_leak_across_games() {
        let mut truncated = record("Partial", &[]);
        truncated.truncate(truncated.len() - 5);
        truncated.extend([1, 2, 0, 0, 0, b'x']);
        let root = cache(&[
            (
                1,
                record("One", &[("schinese", b" "), ("tchinese", b"Alt")]),
            ),
            (2, record("Two", &[("schinese", b"\xff")])),
            (3, truncated),
            (4, record("", &[("schinese", b"Local only")])),
            (5, record("Five", &[("schinese", b"bad\nname")])),
            (6, record("Six", &[("schinese", &[b'a'; MAX_NAME_LEN])])),
        ]);
        let names = cached_names(root.path(), &[1, 2, 3, 4, 5, 6], &["schinese", "tchinese"]);
        assert_eq!(
            names.display.values().collect::<Vec<_>>(),
            ["Alt", "Two", "Partial", "Local only", "Five", "Six"]
        );
        assert_eq!(names.originals, BTreeMap::from([(1, "One".into())]));
    }

    #[test]
    fn ignores_invalid_or_missing_names() {
        let mut bytes = 42u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&COMMON_NAME_SUFFIX);
        bytes.extend_from_slice(b"\xff\0");
        assert!(legacy_names(&bytes, &HashSet::from([42, 43])).is_empty());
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
