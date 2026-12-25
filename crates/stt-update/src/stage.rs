//! 下载组件到 staging, 校验哈希与 PE 后原子落盘.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::component::ComponentSpec;
use crate::error::UpdateError;
use crate::fetch::fetch_following_redirects_retry;
use crate::{asset_url, pe, staging_dir, Fetcher};

/// 先写临时文件 + fsync, 校验通过后改名, 避免半截文件.
pub fn stage_component(
    steam_root: &Path,
    fetcher: &dyn Fetcher,
    tag: &str,
    spec: &ComponentSpec,
    expected: &str,
) -> Result<PathBuf, UpdateError> {
    let url = asset_url(tag, spec.name);
    let body = fetch_following_redirects_retry(fetcher, &url, spec.max_bytes)?;
    let actual = stt_platform::sha256_bytes(&body);
    if actual != expected {
        return Err(UpdateError::ChecksumMismatch {
            name: spec.name.to_owned(),
            expected: expected.to_owned(),
            actual,
        });
    }
    pe::validate_component(spec, &body)?;
    write_staged(steam_root, spec.name, &body, expected)
}

fn write_staged(
    steam_root: &Path,
    name: &str,
    bytes: &[u8],
    expected: &str,
) -> Result<PathBuf, UpdateError> {
    let dir = staging_dir(steam_root);
    std::fs::create_dir_all(&dir).map_err(|source| UpdateError::Io {
        path: dir.clone(),
        source,
    })?;
    let tmp = dir.join(format!("{name}.tmp"));
    let target = dir.join(name);
    let mut file = std::fs::File::create(&tmp).map_err(|source| UpdateError::Io {
        path: tmp.clone(),
        source,
    })?;
    file.write_all(bytes)
        .map_err(|source| UpdateError::Io {
            path: tmp.clone(),
            source,
        })
        .and_then(|()| {
            file.sync_all().map_err(|source| UpdateError::Io {
                path: tmp.clone(),
                source,
            })
        })?;
    drop(file);
    std::fs::rename(&tmp, &target).map_err(|source| UpdateError::Io {
        path: target.clone(),
        source,
    })?;
    let on_disk = stt_platform::sha256_file(&target).map_err(|source| UpdateError::Io {
        path: target.clone(),
        source,
    })?;
    if on_disk != expected {
        let _ = std::fs::remove_file(&target);
        return Err(UpdateError::ChecksumMismatch {
            name: name.to_owned(),
            expected: expected.to_owned(),
            actual: on_disk,
        });
    }
    Ok(target)
}

pub fn clear_staging(steam_root: &Path) {
    let dir = staging_dir(steam_root);
    if dir.is_dir() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::component::COMPONENTS;
    use crate::Fetcher;
    use stt_platform::{HttpError, HttpResponse};

    struct FakeFetcher {
        responses: HashMap<String, HttpResponse>,
    }

    impl Fetcher for FakeFetcher {
        fn get(&self, url: &str, _max: usize) -> Result<HttpResponse, HttpError> {
            self.responses
                .get(url)
                .cloned()
                .ok_or(HttpError::InvalidUrl("missing fake response"))
        }
    }

    fn ok_response(body: &[u8]) -> HttpResponse {
        HttpResponse {
            status: 200,
            body: body.to_vec(),
            location: None,
        }
    }

    fn minimal_host_pe() -> Vec<u8> {
        let mut data = vec![0u8; 0x200];
        data[..2].copy_from_slice(b"MZ");
        data[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        data[0x80..0x84].copy_from_slice(b"PE\0\0");
        data[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        data[0x84 + 16..0x84 + 18].copy_from_slice(&240u16.to_le_bytes());
        data[0x84 + 18..0x84 + 20].copy_from_slice(&0x2000u16.to_le_bytes());
        data[0x84 + 20..0x84 + 22].copy_from_slice(&0x20bu16.to_le_bytes());
        data
    }

    #[test]
    fn stages_and_verifies_good_host() {
        let root = tempfile::tempdir().unwrap();
        let spec = &COMPONENTS[0];
        let body = minimal_host_pe();
        let url = asset_url("v0.2.0", spec.name);
        let fetcher = FakeFetcher {
            responses: HashMap::from([(url, ok_response(&body))]),
        };
        let expected = stt_platform::sha256_bytes(&body);

        let path = stage_component(root.path(), &fetcher, "v0.2.0", spec, &expected).unwrap();
        assert!(path.is_file());
        assert_eq!(std::fs::read(&path).unwrap(), body);
    }

    #[test]
    fn rejects_checksum_mismatch() {
        let root = tempfile::tempdir().unwrap();
        let spec = &COMPONENTS[0];
        let body = minimal_host_pe();
        let url = asset_url("v0.2.0", spec.name);
        let fetcher = FakeFetcher {
            responses: HashMap::from([(url, ok_response(&body))]),
        };
        let expected = stt_platform::sha256_bytes(b"other");

        assert!(matches!(
            stage_component(root.path(), &fetcher, "v0.2.0", spec, &expected),
            Err(UpdateError::ChecksumMismatch { .. })
        ));
        assert!(!staging_dir(root.path()).join(spec.name).exists());
    }

    #[test]
    fn rejects_invalid_host_pe() {
        let root = tempfile::tempdir().unwrap();
        let spec = &COMPONENTS[0];
        let body = b"not a pe".to_vec();
        let url = asset_url("v0.2.0", spec.name);
        let fetcher = FakeFetcher {
            responses: HashMap::from([(url, ok_response(&body))]),
        };
        let expected = stt_platform::sha256_bytes(&body);

        assert!(matches!(
            stage_component(root.path(), &fetcher, "v0.2.0", spec, &expected),
            Err(UpdateError::InvalidPe { .. })
        ));
    }

    #[test]
    fn rejects_non_200() {
        let root = tempfile::tempdir().unwrap();
        let spec = &COMPONENTS[0];
        let url = asset_url("v0.2.0", spec.name);
        let fetcher = FakeFetcher {
            responses: HashMap::from([(
                url,
                HttpResponse {
                    status: 404,
                    body: vec![],
                    location: None,
                },
            )]),
        };
        assert!(matches!(
            stage_component(root.path(), &fetcher, "v0.2.0", spec, &"a".repeat(64)),
            Err(UpdateError::BadStatus { status: 404, .. })
        ));
    }
}
