//! 编排一次更新检查 (后台线程调用, 不阻塞启动).

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::checksums::Checksums;
use crate::component::{ComponentKind, ComponentSpec, COMPONENTS};
use crate::discover::latest_tag_from_redirect;
use crate::error::UpdateError;
use crate::fetch::{fetch_following_redirects_retry, get_with_retry};
use crate::stage::stage_component;
use crate::state::{self, AppliedState};
use crate::swap::{self, current_version, hash_if_exists};
use crate::version::Version;
use crate::{
    asset_url, component_path, latest_release_url, lock_file, Fetcher, CHECKSUMS_FILE_NAME,
};

const STALE_LOCK_SECS: u64 = 600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    Applied {
        tag: String,
        files: Vec<String>,
        skipped: Vec<String>,
    },
    Latest,
    Failed(String),
}

impl UpdateOutcome {
    pub fn summary(&self) -> String {
        match self {
            UpdateOutcome::Applied {
                tag,
                files,
                skipped,
            } => {
                let mut line = if files.is_empty() {
                    format!("update=applied tag={tag} files=none")
                } else {
                    format!("update=applied tag={tag} files={}", files.join(","))
                };
                if !skipped.is_empty() {
                    line.push_str(&format!(" skipped={}", skipped.join("; ")));
                }
                line.push_str(" restart_to_use=1");
                line
            }
            UpdateOutcome::Latest => "update=latest".to_owned(),
            UpdateOutcome::Failed(reason) => format!("update=failed reason={reason}"),
        }
    }
}

struct UpdateLock {
    path: PathBuf,
}

impl Drop for UpdateLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn acquire_lock(steam_root: &Path) -> Result<UpdateLock, UpdateError> {
    let dir = stt_platform::data_dir(steam_root);
    std::fs::create_dir_all(&dir).map_err(|source| UpdateError::Io {
        path: dir.clone(),
        source,
    })?;
    let path = lock_file(steam_root);
    match open_lock(&path) {
        Ok(lock) => Ok(lock),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let stale = std::fs::metadata(&path)
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                .is_some_and(|elapsed| elapsed.as_secs() > STALE_LOCK_SECS);
            if stale {
                let _ = std::fs::remove_file(&path);
                open_lock(&path).map_err(|_| UpdateError::Busy)
            } else {
                Err(UpdateError::Busy)
            }
        }
        Err(source) => Err(UpdateError::Io { path, source }),
    }
}

fn open_lock(path: &Path) -> std::io::Result<UpdateLock> {
    use std::io::Write;

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let _ = writeln!(file, "pid={}", std::process::id());
    Ok(UpdateLock {
        path: path.to_path_buf(),
    })
}

/// 出错收敛为 Failed, 不 panic.
pub fn run(steam_root: &Path, fetcher: &dyn Fetcher) -> UpdateOutcome {
    match run_inner(steam_root, fetcher) {
        Ok(outcome) => outcome,
        Err(error) => UpdateOutcome::Failed(error.to_string()),
    }
}

fn run_inner(steam_root: &Path, fetcher: &dyn Fetcher) -> Result<UpdateOutcome, UpdateError> {
    let _lock = acquire_lock(steam_root)?;
    let _recovery = swap::recover(steam_root)?;

    let current = current_version();
    let tag = discover_latest(fetcher)?;
    let remote = Version::parse(&tag).ok_or_else(|| UpdateError::InvalidTag(tag.clone()))?;
    if remote < current {
        return Ok(UpdateOutcome::Latest);
    }

    let checksums = fetch_checksums(fetcher, &tag)?;
    if checksums.is_empty() {
        return Err(UpdateError::NoChecksums);
    }

    let host_spec = &COMPONENTS[0];
    let host_expected = checksums
        .get(host_spec.name)
        .ok_or_else(|| UpdateError::MissingEntry(host_spec.name.to_owned()))?;
    let host_hash = hash_if_exists(&component_path(steam_root, host_spec.name))?;
    let host_is_official = host_hash.as_deref() == Some(host_expected);
    if remote == current && !host_is_official {
        return Ok(UpdateOutcome::Latest);
    }

    let mut planned: Vec<(&'static ComponentSpec, String)> = Vec::new();
    if !host_is_official {
        planned.push((host_spec, host_expected.to_owned()));
    }
    for spec in &COMPONENTS {
        if spec.kind != ComponentKind::Loader {
            continue;
        }
        let path = component_path(steam_root, spec.name);
        if !path.is_file() {
            continue;
        }
        let Some(expected) = checksums.get(spec.name) else {
            continue;
        };
        if hash_if_exists(&path)?.as_deref() != Some(expected) {
            planned.push((spec, expected.to_owned()));
        }
    }
    if planned.is_empty() {
        return Ok(UpdateOutcome::Latest);
    }

    let mut staged = Vec::new();
    let mut skipped = Vec::new();
    for (spec, expected) in &planned {
        match stage_component(steam_root, fetcher, &tag, spec, expected) {
            Ok(path) => staged.push((*spec, expected.clone(), path)),
            Err(error) => skipped.push(format!("{}:{error}", spec.name)),
        }
    }
    if staged.is_empty() {
        swap::clear_staging(steam_root);
        swap::cleanup_update_dir(steam_root);
        return Ok(UpdateOutcome::Failed(format!(
            "stage failed: {}",
            skipped.join("; ")
        )));
    }

    let mut state = AppliedState::new(&tag);
    let mut files = Vec::new();
    let mut last_error = None;
    for (spec, expected, staged_path) in staged {
        state.upsert(spec.name, &expected);
        if let Err(error) = state::write_state(steam_root, &state) {
            state.remove(spec.name);
            skipped.push(format!("{}:{error}", spec.name));
            last_error = Some(error.to_string());
            continue;
        }
        match swap::apply_staged(steam_root, spec, &staged_path, &expected) {
            Ok(()) => files.push(spec.name.to_owned()),
            Err(error) => {
                state.remove(spec.name);
                let _ = state::write_state(steam_root, &state);
                skipped.push(format!("{}:{error}", spec.name));
                last_error = Some(error.to_string());
            }
        }
    }

    if files.is_empty() {
        let _ = state::remove_state(steam_root);
        swap::clear_staging(steam_root);
        swap::cleanup_update_dir(steam_root);
        let reason = last_error.unwrap_or_else(|| skipped.join("; "));
        return Ok(UpdateOutcome::Failed(if reason.is_empty() {
            "no component applied".to_owned()
        } else {
            reason
        }));
    }
    swap::clear_staging(steam_root);
    Ok(UpdateOutcome::Applied {
        tag,
        files,
        skipped,
    })
}

fn discover_latest(fetcher: &dyn Fetcher) -> Result<String, UpdateError> {
    let url = latest_release_url();
    let response = get_with_retry(fetcher, &url, 64 * 1024)?;
    if !matches!(response.status, 301 | 302 | 303 | 307 | 308) {
        return Err(UpdateError::BadStatus {
            url,
            status: response.status,
        });
    }
    latest_tag_from_redirect(response.location.as_deref())
}

fn fetch_checksums(fetcher: &dyn Fetcher, tag: &str) -> Result<Checksums, UpdateError> {
    let url = asset_url(tag, CHECKSUMS_FILE_NAME);
    let body = fetch_following_redirects_retry(fetcher, &url, 1024 * 1024)?;
    let text = String::from_utf8(body).map_err(|_| UpdateError::NoChecksums)?;
    Ok(Checksums::parse(&text))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::pe::test_support::{host_pe, loader_pe};
    use crate::test_support::{ok, redirect, FakeFetcher};
    use crate::{backup_path, DWMAPI_FILE_NAME, HOST_FILE_NAME, XINPUT_FILE_NAME};
    use stt_platform::HttpResponse;

    fn tag_redirect(tag: &str) -> HttpResponse {
        redirect(&format!("/SteamToolsProject/SteamTools/releases/tag/{tag}"))
    }

    fn checksums_for(entries: &[(&str, &[u8])]) -> String {
        let mut text = String::new();
        for (name, body) in entries {
            text.push_str(&format!("{}  {name}\n", stt_platform::sha256_bytes(body)));
        }
        text
    }

    fn remote_responses(tag: &str, entries: &[(&str, &[u8])]) -> HashMap<String, HttpResponse> {
        let checksums = checksums_for(entries);
        let mut responses = HashMap::from([
            (latest_release_url(), tag_redirect(tag)),
            (
                asset_url(tag, CHECKSUMS_FILE_NAME),
                ok(checksums.as_bytes()),
            ),
        ]);
        for (name, body) in entries {
            responses.insert(asset_url(tag, name), ok(body));
        }
        responses
    }

    #[test]
    fn full_flow_updates_host_and_loaders() {
        let root = tempfile::tempdir().unwrap();
        let host = host_pe();
        let dwmapi = loader_pe(&COMPONENTS[1]);
        let xinput = loader_pe(&COMPONENTS[2]);
        std::fs::write(root.path().join(HOST_FILE_NAME), b"old-host").unwrap();
        std::fs::write(root.path().join(DWMAPI_FILE_NAME), b"old-dwmapi").unwrap();
        std::fs::write(root.path().join(XINPUT_FILE_NAME), b"old-xinput").unwrap();
        let fetcher = FakeFetcher::new(remote_responses(
            "v9.9.9",
            &[
                (HOST_FILE_NAME, &host),
                (DWMAPI_FILE_NAME, &dwmapi),
                (XINPUT_FILE_NAME, &xinput),
            ],
        ));

        let outcome = run(root.path(), &fetcher);

        assert_eq!(
            outcome,
            UpdateOutcome::Applied {
                tag: "v9.9.9".to_owned(),
                files: vec![
                    HOST_FILE_NAME.to_owned(),
                    DWMAPI_FILE_NAME.to_owned(),
                    XINPUT_FILE_NAME.to_owned()
                ],
                skipped: vec![],
            }
        );
        assert_eq!(
            std::fs::read(root.path().join(HOST_FILE_NAME)).unwrap(),
            host
        );
        assert_eq!(
            std::fs::read(root.path().join(DWMAPI_FILE_NAME)).unwrap(),
            dwmapi
        );
        assert_eq!(
            std::fs::read(root.path().join(XINPUT_FILE_NAME)).unwrap(),
            xinput
        );
        assert_eq!(
            std::fs::read(backup_path(root.path(), HOST_FILE_NAME)).unwrap(),
            b"old-host"
        );
        assert!(crate::state_file(root.path()).is_file());
    }

    #[test]
    fn follows_asset_redirects() {
        let root = tempfile::tempdir().unwrap();
        let host = host_pe();
        std::fs::write(root.path().join(HOST_FILE_NAME), b"old-host").unwrap();
        let checksums = checksums_for(&[(HOST_FILE_NAME, &host)]);
        let checksums_cdn = "https://release-assets.githubusercontent.com/checksums";
        let host_cdn = "https://objects.githubusercontent.com/stbase";
        let fetcher = FakeFetcher::new([
            (latest_release_url(), tag_redirect("v9.9.9")),
            (
                asset_url("v9.9.9", CHECKSUMS_FILE_NAME),
                redirect(checksums_cdn),
            ),
            (checksums_cdn.to_owned(), ok(checksums.as_bytes())),
            (asset_url("v9.9.9", HOST_FILE_NAME), redirect(host_cdn)),
            (host_cdn.to_owned(), ok(&host)),
        ]);

        let outcome = run(root.path(), &fetcher);

        assert!(
            matches!(outcome, UpdateOutcome::Applied { .. }),
            "{outcome:?}"
        );
        assert_eq!(
            std::fs::read(root.path().join(HOST_FILE_NAME)).unwrap(),
            host
        );
    }

    #[test]
    fn same_version_repairs_loader_drift_only() {
        let root = tempfile::tempdir().unwrap();
        let host = host_pe();
        let dwmapi = loader_pe(&COMPONENTS[1]);
        std::fs::write(root.path().join(HOST_FILE_NAME), &host).unwrap();
        std::fs::write(root.path().join(DWMAPI_FILE_NAME), b"old-dwmapi").unwrap();
        let current_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
        let fetcher = FakeFetcher::new(remote_responses(
            &current_tag,
            &[(HOST_FILE_NAME, &host), (DWMAPI_FILE_NAME, &dwmapi)],
        ));

        let outcome = run(root.path(), &fetcher);

        assert_eq!(
            outcome,
            UpdateOutcome::Applied {
                tag: current_tag,
                files: vec![DWMAPI_FILE_NAME.to_owned()],
                skipped: vec![],
            }
        );
        assert_eq!(
            std::fs::read(root.path().join(HOST_FILE_NAME)).unwrap(),
            host
        );
        assert_eq!(
            std::fs::read(root.path().join(DWMAPI_FILE_NAME)).unwrap(),
            dwmapi
        );
    }

    #[test]
    fn same_version_skips_modified_host() {
        let root = tempfile::tempdir().unwrap();
        let dwmapi = loader_pe(&COMPONENTS[1]);
        std::fs::write(root.path().join(HOST_FILE_NAME), b"dev-host").unwrap();
        std::fs::write(root.path().join(DWMAPI_FILE_NAME), b"old-dwmapi").unwrap();
        let current_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
        let fetcher = FakeFetcher::new(remote_responses(
            &current_tag,
            &[(HOST_FILE_NAME, &host_pe()), (DWMAPI_FILE_NAME, &dwmapi)],
        ));

        assert_eq!(run(root.path(), &fetcher), UpdateOutcome::Latest);
        assert_eq!(
            std::fs::read(root.path().join(HOST_FILE_NAME)).unwrap(),
            b"dev-host"
        );
        assert_eq!(
            std::fs::read(root.path().join(DWMAPI_FILE_NAME)).unwrap(),
            b"old-dwmapi"
        );
    }

    #[test]
    fn older_remote_is_latest() {
        let root = tempfile::tempdir().unwrap();
        let fetcher = FakeFetcher::new([(latest_release_url(), tag_redirect("v0.0.1"))]);
        assert_eq!(run(root.path(), &fetcher), UpdateOutcome::Latest);
    }

    #[test]
    fn loader_failure_does_not_block_host_update() {
        let root = tempfile::tempdir().unwrap();
        let host = host_pe();
        let dwmapi = loader_pe(&COMPONENTS[1]);
        std::fs::write(root.path().join(HOST_FILE_NAME), b"old-host").unwrap();
        std::fs::write(root.path().join(DWMAPI_FILE_NAME), b"old-dwmapi").unwrap();
        let mut responses = remote_responses(
            "v9.9.9",
            &[(HOST_FILE_NAME, &host), (DWMAPI_FILE_NAME, &dwmapi)],
        );
        // 把 loader 资产换成错误内容, 校验失败后只跳过 loader.
        responses.insert(
            asset_url("v9.9.9", DWMAPI_FILE_NAME),
            ok(b"tampered-loader"),
        );
        let fetcher = FakeFetcher::new(responses);

        let outcome = run(root.path(), &fetcher);

        let UpdateOutcome::Applied { files, skipped, .. } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(files, [HOST_FILE_NAME]);
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].contains(DWMAPI_FILE_NAME));
        assert_eq!(
            std::fs::read(root.path().join(HOST_FILE_NAME)).unwrap(),
            host
        );
        assert_eq!(
            std::fs::read(root.path().join(DWMAPI_FILE_NAME)).unwrap(),
            b"old-dwmapi"
        );
    }

    #[test]
    fn recovery_restores_host_before_network_check() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(backup_path(root.path(), HOST_FILE_NAME), b"old-host").unwrap();
        let outcome = run(root.path(), &FakeFetcher::default());

        assert!(matches!(outcome, UpdateOutcome::Failed(_)), "{outcome:?}");
        assert_eq!(
            std::fs::read(root.path().join(HOST_FILE_NAME)).unwrap(),
            b"old-host"
        );
    }

    #[test]
    fn fresh_lock_blocks_second_run() {
        let root = tempfile::tempdir().unwrap();
        let data_dir = stt_platform::data_dir(root.path());
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(crate::lock_file(root.path()), b"pid=1").unwrap();
        let outcome = run(root.path(), &FakeFetcher::default());

        assert!(
            matches!(outcome, UpdateOutcome::Failed(ref reason) if reason.contains("in progress")),
            "{outcome:?}"
        );
    }
}
