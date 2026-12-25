//! 手动真机/真实网络校验 (默认忽略).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use stt_platform::{HttpError, HttpResponse};
use stt_update::checksums::Checksums;
use stt_update::worker::{run, UpdateOutcome};
use stt_update::{
    Fetcher, CHECKSUMS_FILE_NAME, DWMAPI_FILE_NAME, HOST_FILE_NAME, XINPUT_FILE_NAME,
};

struct ArtifactFetcher {
    tag: String,
    responses: HashMap<String, HttpResponse>,
}

impl Fetcher for ArtifactFetcher {
    fn get(&self, url: &str, _max: usize) -> Result<HttpResponse, HttpError> {
        if url == stt_update::latest_release_url() {
            return Ok(HttpResponse {
                status: 302,
                body: Vec::new(),
                location: Some(format!(
                    "/SteamToolsProject/SteamTools/releases/tag/{}",
                    self.tag
                )),
            });
        }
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

fn artifact_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..\\..\\target\\release")
}

fn read_artifact(name: &str) -> Vec<u8> {
    let path = artifact_dir().join(name);
    std::fs::read(&path).unwrap_or_else(|e| {
        panic!(
            "missing release artifact {} ({e}); 先执行 cargo build --release",
            path.display()
        )
    })
}

fn checksums_for(files: &[(&str, &[u8])]) -> String {
    let mut text = String::new();
    for (name, body) in files {
        text.push_str(&format!("{}  {name}\n", stt_platform::sha256_bytes(body)));
    }
    text
}

#[test]
#[ignore = "needs real network access to GitHub"]
fn real_github_latest_redirect_parses() {
    let fetcher = stt_update::PlatformFetcher;
    let url = stt_update::latest_release_url();
    let response = stt_update::fetch::get_with_retry(&fetcher, &url, 64 * 1024)
        .expect("fetch latest release redirect");
    assert!(
        matches!(response.status, 301 | 302 | 303 | 307 | 308),
        "unexpected status {}",
        response.status
    );
    let tag = stt_update::discover::latest_tag_from_redirect(response.location.as_deref())
        .expect("parse tag");
    assert!(
        stt_update::version::Version::parse(&tag).is_some(),
        "not semver: {tag}"
    );
    println!("latest tag = {tag}");
}

#[test]
#[ignore = "needs real network access to GitHub"]
fn real_github_checksums_follow_redirects() {
    let fetcher = stt_update::PlatformFetcher;
    let url = stt_update::asset_url("v0.3.2", CHECKSUMS_FILE_NAME);
    let body = stt_update::fetch::fetch_following_redirects_retry(&fetcher, &url, 1024 * 1024)
        .expect("fetch checksums via redirect");
    let text = String::from_utf8(body).expect("checksums utf8");
    let checksums = Checksums::parse(&text);
    for name in [HOST_FILE_NAME, DWMAPI_FILE_NAME, XINPUT_FILE_NAME] {
        assert!(checksums.get(name).is_some(), "missing {name} in:\\n{text}");
    }
    println!("release checksums covers all 3 components");
}

#[test]
#[ignore = "requires target/release build artifacts"]
fn real_artifacts_update_while_loader_loaded() {
    let host = read_artifact(HOST_FILE_NAME);
    let dwmapi = read_artifact(DWMAPI_FILE_NAME);
    let xinput = read_artifact(XINPUT_FILE_NAME);
    let tag = "v9.9.9";
    let checksums = checksums_for(&[
        (HOST_FILE_NAME, &host),
        (DWMAPI_FILE_NAME, &dwmapi),
        (XINPUT_FILE_NAME, &xinput),
    ]);
    let mut responses = HashMap::new();
    responses.insert(
        stt_update::asset_url(tag, CHECKSUMS_FILE_NAME),
        ok_response(checksums.as_bytes()),
    );
    responses.insert(
        stt_update::asset_url(tag, HOST_FILE_NAME),
        ok_response(&host),
    );
    responses.insert(
        stt_update::asset_url(tag, DWMAPI_FILE_NAME),
        ok_response(&dwmapi),
    );
    responses.insert(
        stt_update::asset_url(tag, XINPUT_FILE_NAME),
        ok_response(&xinput),
    );
    let fetcher = ArtifactFetcher {
        tag: tag.to_owned(),
        responses,
    };

    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(HOST_FILE_NAME), &host).unwrap();
    // 旧 loader 用另一份真实 DLL 内容占位, 并真正 LoadLibrary 住, 验证已加载文件可被替换.
    std::fs::write(root.path().join(DWMAPI_FILE_NAME), &xinput).unwrap();
    std::fs::write(root.path().join(XINPUT_FILE_NAME), b"old-xinput").unwrap();
    let loaded = stt_platform::DynamicLibrary::load(&root.path().join(DWMAPI_FILE_NAME))
        .expect("load old proxy into test process");

    let outcome = run(root.path(), &fetcher);

    assert!(
        matches!(
            &outcome,
            UpdateOutcome::Applied { files, .. }
                if files.contains(&DWMAPI_FILE_NAME.to_owned())
                    && files.contains(&XINPUT_FILE_NAME.to_owned())
                    && !files.contains(&HOST_FILE_NAME.to_owned())
        ),
        "{outcome:?}"
    );
    assert!(root.path().join(DWMAPI_FILE_NAME).is_file());
    assert_eq!(
        std::fs::read(root.path().join(DWMAPI_FILE_NAME)).unwrap(),
        dwmapi
    );
    assert_eq!(
        std::fs::read(root.path().join(XINPUT_FILE_NAME)).unwrap(),
        xinput
    );
    assert!(root
        .path()
        .join(format!("{DWMAPI_FILE_NAME}.old"))
        .is_file());
    assert!(root
        .path()
        .join(format!("{XINPUT_FILE_NAME}.old"))
        .is_file());
    drop(loaded);
    // 注意: 正在加载的映射仍指向旧内容, 文件路径已指向新内容.

    let second = run(root.path(), &fetcher);
    assert_eq!(second, UpdateOutcome::Latest);
    assert!(!root.path().join(format!("{DWMAPI_FILE_NAME}.old")).exists());
    assert!(!root.path().join(format!("{XINPUT_FILE_NAME}.old")).exists());
    assert!(!root.path().join("steamtools").join("update").exists());
}
