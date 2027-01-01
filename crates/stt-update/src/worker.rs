//! 编排一次更新检查 (后台线程调用, 不阻塞启动).

use std::path::Path;
use std::time::SystemTime;

use crate::checksums::Checksums;
use crate::component::{ComponentKind, ComponentSpec, COMPONENTS};
use crate::discover::latest_tag_from_redirect;
use crate::error::UpdateError;
use crate::fetch::{fetch_following_redirects_retry, get_with_retry};
use crate::ownership::Ownership;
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

pub(crate) struct UpdateLock {
    #[cfg(windows)]
    _file: std::fs::File,
    #[cfg(not(windows))]
    path: std::path::PathBuf,
}

#[cfg(not(windows))]
impl Drop for UpdateLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub(crate) fn acquire_lock(steam_root: &Path) -> Result<UpdateLock, UpdateError> {
    let dir = stt_platform::data_dir(steam_root);
    std::fs::create_dir_all(&dir).map_err(|source| UpdateError::Io {
        path: dir.clone(),
        source,
    })?;
    let path = lock_file(steam_root);
    match open_lock(&path) {
        Ok(lock) => Ok(lock),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists || path.exists() => {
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

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // 独占到句柄关闭. 超时清理不能抢走仍在使用的锁.
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x04000000;
        options
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    let mut file = options.open(path)?;
    let _ = writeln!(file, "pid={}", std::process::id());
    Ok(UpdateLock {
        #[cfg(windows)]
        _file: file,
        #[cfg(not(windows))]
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
    crate::maintenance::check_active(steam_root)?;
    let mut ownership = Ownership::read(steam_root)?;
    let recovery = swap::recover(steam_root)?;
    ownership.recovered(steam_root, &recovery.restored)?;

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
        // 下载期间可能有其他安装器替换了同名文件.
        ownership.check(steam_root)?;
        state.upsert(spec.name, &expected);
        if let Err(error) = state::write_state(steam_root, &state) {
            state.remove(spec.name);
            skipped.push(format!("{}:{error}", spec.name));
            last_error = Some(error.to_string());
            continue;
        }
        ownership.prepare_swap(steam_root, spec.name, expected.clone())?;
        match swap::apply_staged(steam_root, spec, &staged_path, &expected) {
            Ok(()) => {
                files.push(spec.name.to_owned());
            }
            Err(error) => {
                ownership = Ownership::read(steam_root)?;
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
    use crate::pe::test_support::{loader_pe, synthetic_pe};
    use crate::{backup_path, DWMAPI_FILE_NAME, HOST_FILE_NAME, XINPUT_FILE_NAME};
    use stt_platform::HttpResponse;

    struct FakeFetcher {
        responses: HashMap<String, HttpResponse>,
    }

    impl Fetcher for FakeFetcher {
        fn get(&self, url: &str, _max: usize) -> Result<HttpResponse, stt_platform::HttpError> {
            self.responses
                .get(url)
                .cloned()
                .ok_or(stt_platform::HttpError::InvalidUrl("missing fake response"))
        }
    }

    fn redirect_response(location: &str) -> HttpResponse {
        HttpResponse {
            status: 302,
            body: vec![],
            location: Some(location.to_owned()),
        }
    }

    fn ok_response(body: &[u8]) -> HttpResponse {
        HttpResponse {
            status: 200,
            body: body.to_vec(),
            location: None,
        }
    }

    fn checksums_for(entries: &[(&str, &[u8])]) -> String {
        let mut text = String::new();
        for (name, body) in entries {
            text.push_str(&format!("{}  {name}\n", stt_platform::sha256_bytes(body)));
        }
        text
    }

    fn host_pe() -> Vec<u8> {
        synthetic_pe(&[], false)
    }

    fn loader_bytes(spec: &ComponentSpec) -> Vec<u8> {
        loader_pe(spec)
    }

    fn remote_responses(tag: &str, entries: &[(&str, Vec<u8>)]) -> HashMap<String, HttpResponse> {
        let mut responses = HashMap::new();
        responses.insert(
            latest_release_url(),
            redirect_response(&format!("/SteamToolsProject/SteamTools/releases/tag/{tag}")),
        );
        let refs: Vec<(&str, &[u8])> = entries
            .iter()
            .map(|(name, body)| (*name, body.as_slice()))
            .collect();
        let checksums = checksums_for(&refs);
        responses.insert(
            asset_url(tag, CHECKSUMS_FILE_NAME),
            ok_response(checksums.as_bytes()),
        );
        for (name, body) in entries {
            responses.insert(asset_url(tag, name), ok_response(body));
        }
        responses
    }

    #[test]
    fn full_flow_updates_host_and_loaders() {
        let root = tempfile::tempdir().unwrap();
        let host = host_pe();
        let dwmapi = loader_bytes(&COMPONENTS[1]);
        let xinput = loader_bytes(&COMPONENTS[2]);
        std::fs::write(root.path().join(HOST_FILE_NAME), b"old-host").unwrap();
        std::fs::write(root.path().join(DWMAPI_FILE_NAME), b"old-dwmapi").unwrap();
        std::fs::write(root.path().join(XINPUT_FILE_NAME), b"old-xinput").unwrap();
        Ownership::fixture(root.path());
        let fetcher = FakeFetcher {
            responses: remote_responses(
                "v9.9.9",
                &[
                    (HOST_FILE_NAME, host.clone()),
                    (DWMAPI_FILE_NAME, dwmapi.clone()),
                    (XINPUT_FILE_NAME, xinput.clone()),
                ],
            ),
        };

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
        Ownership::read(root.path()).unwrap();
    }

    #[test]
    fn follows_asset_redirects() {
        let root = tempfile::tempdir().unwrap();
        let host = host_pe();
        std::fs::write(root.path().join(HOST_FILE_NAME), b"old-host").unwrap();
        Ownership::fixture(root.path());
        let checksums = checksums_for(&[(HOST_FILE_NAME, &host)]);
        let mut responses = HashMap::new();
        responses.insert(
            latest_release_url(),
            redirect_response("/SteamToolsProject/SteamTools/releases/tag/v9.9.9"),
        );
        let checksums_url = asset_url("v9.9.9", CHECKSUMS_FILE_NAME);
        let checksums_cdn = "https://release-assets.githubusercontent.com/checksums";
        responses.insert(checksums_url, redirect_response(checksums_cdn));
        responses.insert(checksums_cdn.to_owned(), ok_response(checksums.as_bytes()));
        let host_url = asset_url("v9.9.9", HOST_FILE_NAME);
        let host_cdn = "https://objects.githubusercontent.com/stbase";
        responses.insert(host_url, redirect_response(host_cdn));
        responses.insert(host_cdn.to_owned(), ok_response(&host));
        let fetcher = FakeFetcher { responses };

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
        let dwmapi = loader_bytes(&COMPONENTS[1]);
        std::fs::write(root.path().join(HOST_FILE_NAME), &host).unwrap();
        std::fs::write(root.path().join(DWMAPI_FILE_NAME), b"old-dwmapi").unwrap();
        Ownership::fixture(root.path());
        let current_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
        let fetcher = FakeFetcher {
            responses: remote_responses(
                &current_tag,
                &[
                    (HOST_FILE_NAME, host.clone()),
                    (DWMAPI_FILE_NAME, dwmapi.clone()),
                ],
            ),
        };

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
        let dwmapi = loader_bytes(&COMPONENTS[1]);
        std::fs::write(root.path().join(HOST_FILE_NAME), b"dev-host").unwrap();
        std::fs::write(root.path().join(DWMAPI_FILE_NAME), b"old-dwmapi").unwrap();
        Ownership::fixture(root.path());
        let current_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
        let fetcher = FakeFetcher {
            responses: remote_responses(
                &current_tag,
                &[(HOST_FILE_NAME, host_pe()), (DWMAPI_FILE_NAME, dwmapi)],
            ),
        };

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
        Ownership::fixture(root.path());
        let mut responses = HashMap::new();
        responses.insert(
            latest_release_url(),
            redirect_response("/SteamToolsProject/SteamTools/releases/tag/v0.0.1"),
        );
        let fetcher = FakeFetcher { responses };
        assert_eq!(run(root.path(), &fetcher), UpdateOutcome::Latest);
    }

    #[test]
    fn bad_checksum_keeps_old_host() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(HOST_FILE_NAME), b"old-host").unwrap();
        Ownership::fixture(root.path());
        let new_host = host_pe();
        let mut responses = HashMap::new();
        responses.insert(
            latest_release_url(),
            redirect_response("/SteamToolsProject/SteamTools/releases/tag/v9.9.9"),
        );
        responses.insert(
            asset_url("v9.9.9", CHECKSUMS_FILE_NAME),
            ok_response(format!("{}  {HOST_FILE_NAME}\n", "a".repeat(64)).as_bytes()),
        );
        responses.insert(asset_url("v9.9.9", HOST_FILE_NAME), ok_response(&new_host));
        let fetcher = FakeFetcher { responses };

        let outcome = run(root.path(), &fetcher);
        assert!(matches!(outcome, UpdateOutcome::Failed(_)), "{outcome:?}");
        assert_eq!(
            std::fs::read(root.path().join(HOST_FILE_NAME)).unwrap(),
            b"old-host"
        );
        assert!(!backup_path(root.path(), HOST_FILE_NAME).exists());
    }

    #[test]
    fn loader_failure_does_not_block_host_update() {
        let root = tempfile::tempdir().unwrap();
        let host = host_pe();
        let dwmapi = loader_bytes(&COMPONENTS[1]);
        std::fs::write(root.path().join(HOST_FILE_NAME), b"old-host").unwrap();
        std::fs::write(root.path().join(DWMAPI_FILE_NAME), b"old-dwmapi").unwrap();
        Ownership::fixture(root.path());
        let mut responses = remote_responses(
            "v9.9.9",
            &[(HOST_FILE_NAME, host.clone()), (DWMAPI_FILE_NAME, dwmapi)],
        );
        // 把 loader 资产换成错误内容, 校验失败后只跳过 loader.
        responses.insert(
            asset_url("v9.9.9", DWMAPI_FILE_NAME),
            ok_response(b"tampered-loader"),
        );
        let fetcher = FakeFetcher { responses };

        let outcome = run(root.path(), &fetcher);

        assert!(
            matches!(outcome, UpdateOutcome::Applied { .. }),
            "{outcome:?}"
        );
        match outcome {
            UpdateOutcome::Applied { files, skipped, .. } => {
                assert_eq!(files, vec![HOST_FILE_NAME.to_owned()]);
                assert_eq!(skipped.len(), 1);
                assert!(skipped[0].contains(DWMAPI_FILE_NAME));
            }
            _ => unreachable!(),
        }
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
    #[cfg(windows)]
    fn unwritable_receipt_stops_before_replace_and_allows_retry() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(HOST_FILE_NAME);
        std::fs::write(&path, b"original").unwrap();
        Ownership::fixture(root.path());
        let receipt = stt_platform::data_dir(root.path()).join("installed.sha256");
        let original = std::fs::read(&receipt).unwrap();
        let permissions = receipt.metadata().unwrap().permissions();
        let mut locked = permissions.clone();
        locked.set_readonly(true);
        std::fs::set_permissions(&receipt, locked).unwrap();
        let fetcher = FakeFetcher {
            responses: remote_responses("v9.9.9", &[(HOST_FILE_NAME, host_pe())]),
        };
        let result = run(root.path(), &fetcher);
        std::fs::set_permissions(&receipt, permissions).unwrap();
        assert!(matches!(result, UpdateOutcome::Failed(_)));
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        assert_eq!(std::fs::read(&receipt).unwrap(), original);
        assert!(!receipt.with_extension("sha256.tmp").exists());
        assert!(!backup_path(root.path(), HOST_FILE_NAME).exists());
        assert!(!lock_file(root.path()).exists());
        let result = run(root.path(), &fetcher);
        assert!(matches!(result, UpdateOutcome::Applied { .. }));
        assert_eq!(std::fs::read(&path).unwrap(), host_pe());
        Ownership::read(root.path()).unwrap();
    }

    #[test]
    fn paused_files_block_recovery_even_with_a_missing_receipt() {
        let root = tempfile::tempdir().unwrap();
        let old = backup_path(root.path(), HOST_FILE_NAME);
        std::fs::write(&old, b"before").unwrap();
        let fetcher = FakeFetcher {
            responses: HashMap::new(),
        };
        for name in [DWMAPI_FILE_NAME, XINPUT_FILE_NAME] {
            let saved = root.path().join(format!("{name}.stt-paused"));
            std::fs::write(&saved, b"keep").unwrap();
            assert!(matches!(
                run_inner(root.path(), &fetcher),
                Err(UpdateError::Paused)
            ));
            assert_eq!(std::fs::read(&old).unwrap(), b"before");
            assert_eq!(std::fs::read(&saved).unwrap(), b"keep");
            assert!(!lock_file(root.path()).exists());
            std::fs::remove_file(saved).unwrap();
        }
    }

    #[test]
    fn changed_component_blocks_recovery_before_network() {
        let root = tempfile::tempdir().unwrap();
        let component = root.path().join(DWMAPI_FILE_NAME);
        std::fs::write(&component, b"own").unwrap();
        Ownership::fixture(root.path());
        std::fs::write(&component, b"ost").unwrap();
        let backup = backup_path(root.path(), XINPUT_FILE_NAME);
        std::fs::write(&backup, b"foreign").unwrap();
        let result = run(
            root.path(),
            &FakeFetcher {
                responses: HashMap::new(),
            },
        );
        assert!(matches!(result, UpdateOutcome::Failed(ref s) if s.contains(DWMAPI_FILE_NAME)));
        assert_eq!(std::fs::read(component).unwrap(), b"ost");
        assert_eq!(std::fs::read(backup).unwrap(), b"foreign");
    }

    #[test]
    fn recorded_backup_restores_ownership_after_interruption() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join(DWMAPI_FILE_NAME);
        std::fs::write(&file, b"before").unwrap();
        Ownership::fixture(root.path());
        let mut receipt = Ownership::read(root.path()).unwrap();
        receipt
            .prepare_swap(
                root.path(),
                DWMAPI_FILE_NAME,
                stt_platform::sha256_bytes(b"after"),
            )
            .unwrap();
        std::fs::rename(&file, backup_path(root.path(), DWMAPI_FILE_NAME)).unwrap();
        let fetcher = FakeFetcher {
            responses: HashMap::new(),
        };
        let _ = run(root.path(), &fetcher);
        assert_eq!(std::fs::read(&file).unwrap(), b"before");
        Ownership::read(root.path()).unwrap();
    }

    #[test]
    fn check_catches_a_same_size_change_after_preflight() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join(XINPUT_FILE_NAME);
        std::fs::write(&file, b"own").unwrap();
        Ownership::fixture(root.path());
        let receipt = Ownership::read(root.path()).unwrap();
        std::fs::write(&file, b"ost").unwrap();
        assert!(matches!(
            receipt.check(root.path()),
            Err(UpdateError::Ownership(XINPUT_FILE_NAME))
        ));
    }

    #[test]
    fn unknown_backup_or_unmanaged_loader_stops_auto_repair() {
        let root = tempfile::tempdir().unwrap();
        let loader = root.path().join(XINPUT_FILE_NAME);
        std::fs::write(&loader, b"untracked").unwrap();
        assert!(Ownership::read(root.path()).is_err());
        Ownership::fixture(root.path());
        let backup = backup_path(root.path(), XINPUT_FILE_NAME);
        std::fs::write(&backup, b"foreign").unwrap();
        assert!(Ownership::read(root.path()).is_err());
    }

    #[test]
    fn recovery_restores_host_before_network_check() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(backup_path(root.path(), HOST_FILE_NAME), b"old-host").unwrap();
        Ownership::fixture(root.path());
        let fetcher = FakeFetcher {
            responses: HashMap::new(),
        };

        let outcome = run(root.path(), &fetcher);

        assert!(matches!(outcome, UpdateOutcome::Failed(_)), "{outcome:?}");
        assert_eq!(
            std::fs::read(root.path().join(HOST_FILE_NAME)).unwrap(),
            b"old-host"
        );
    }

    #[test]
    #[cfg(windows)]
    fn process_exit_after_swap_releases_lock_and_recovers() {
        const CHILD: &str = "STT_TEST_EXIT_AFTER_SWAP";
        if std::env::var_os(CHILD).is_some() {
            let root = Path::new(".");
            assert!(root.join("fixture.txt").exists());
            let _guard = acquire_lock(root).unwrap();
            let mut record = Ownership::read(root).unwrap();
            let expected = stt_platform::sha256_bytes(b"new");
            let mut state = AppliedState::new("v9.9.9");
            state.upsert(HOST_FILE_NAME, &expected);
            state::write_state(root, &state).unwrap();
            record.prepare_swap(root, HOST_FILE_NAME, expected).unwrap();
            std::fs::rename(HOST_FILE_NAME, backup_path(root, HOST_FILE_NAME)).unwrap();
            std::fs::write(HOST_FILE_NAME, b"new").unwrap();
            // 模拟替换后突然退出, 不执行析构和更新收尾逻辑.
            std::process::exit(42);
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("fixture.txt"), b"fixture").unwrap();
        std::fs::write(root.join(HOST_FILE_NAME), b"old").unwrap();
        Ownership::fixture(root);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "worker::tests::process_exit_after_swap_releases_lock_and_recovers",
            ])
            .current_dir(root)
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(42));
        assert!(!lock_file(root).exists());
        assert!(backup_path(root, HOST_FILE_NAME).is_file());
        let mut responses = HashMap::new();
        responses.insert(
            latest_release_url(),
            redirect_response("/SteamToolsProject/SteamTools/releases/tag/v0.0.1"),
        );
        assert_eq!(run(root, &FakeFetcher { responses }), UpdateOutcome::Latest);
        assert_eq!(std::fs::read(root.join(HOST_FILE_NAME)).unwrap(), b"new");
        assert!(!backup_path(root, HOST_FILE_NAME).exists());
        assert!(!crate::state_file(root).exists());
        Ownership::read(root).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn live_lock_outlasts_stale_threshold_and_releases_on_close() {
        let root = tempfile::tempdir().unwrap();
        let guard = acquire_lock(root.path()).unwrap();
        guard
            ._file
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
            .unwrap();
        assert!(matches!(acquire_lock(root.path()), Err(UpdateError::Busy)));
        assert!(crate::lock_file(root.path()).is_file());
        drop(guard);
        assert!(!crate::lock_file(root.path()).exists());
        acquire_lock(root.path()).unwrap();
    }

    #[test]
    fn fresh_lock_blocks_second_run() {
        let root = tempfile::tempdir().unwrap();
        let data_dir = stt_platform::data_dir(root.path());
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(crate::lock_file(root.path()), b"pid=1").unwrap();
        let fetcher = FakeFetcher {
            responses: HashMap::new(),
        };

        let outcome = run(root.path(), &fetcher);

        assert!(
            matches!(outcome, UpdateOutcome::Failed(ref reason) if reason.contains("in progress")),
            "{outcome:?}"
        );
    }
}
