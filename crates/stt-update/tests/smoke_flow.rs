//! 本地 mock 服务器走完整更新链路, 不依赖外网.

use std::path::Path;

use stt_test_support::{HttpServer, Reply};
use stt_update::worker::{run, UpdateOutcome};
use stt_update::Fetcher;

/// 把 GitHub release URL 重写到本地 mock 服务器 (其余字段原样走 WinHTTP).
struct RewritingFetcher(HttpServer);

impl Fetcher for RewritingFetcher {
    fn get(
        &self,
        url: &str,
        max_body_bytes: usize,
    ) -> Result<stt_platform::HttpResponse, stt_platform::HttpError> {
        let path = url
            .strip_prefix("https://github.com/SteamToolsProject/SteamTools/")
            .expect("unexpected update URL");
        let rewritten = format!("{}/{path}", self.0.base_url);
        stt_update::PlatformFetcher.get(&rewritten, max_body_bytes)
    }
}

/// 按 GitHub releases 布局回假响应.
fn spawn_mock(host_bytes: &[u8], checksums: String, tag: &str) -> RewritingFetcher {
    let location = format!("/SteamToolsProject/SteamTools/releases/tag/{tag}");
    RewritingFetcher(HttpServer::start([
        (
            "/releases/latest".into(),
            Reply::new("302 Found", []).header("Location", &location),
        ),
        (
            format!("/releases/download/{tag}/checksums.sha256"),
            Reply::new("200 OK", checksums).header("Content-Type", "text/plain"),
        ),
        (
            format!("/releases/download/{tag}/stbase.dll"),
            Reply::new("200 OK", host_bytes).header("Content-Type", "application/octet-stream"),
        ),
    ]))
}

fn checksums_for(body: &[u8]) -> String {
    format!("{}  stbase.dll\n", stt_platform::sha256_bytes(body))
}

fn fake_root() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn write_receipt(root: &Path, host: Option<&[u8]>, backup: Option<&[u8]>) {
    let data = stt_platform::data_dir(root);
    std::fs::create_dir_all(&data).unwrap();
    let missing = "0".repeat(64);
    let primary = host
        .map(stt_platform::sha256_bytes)
        .unwrap_or_else(|| missing.clone());
    let old = backup
        .map(stt_platform::sha256_bytes)
        .unwrap_or_else(|| "-".to_owned());
    let text = format!("{primary}\n{missing}\n{missing}\n{old}\n-\n-\n");
    std::fs::write(data.join("installed.sha256"), text).unwrap();
}

/// 最小合法 x64 DLL 头, 满足宿主 PE 预检.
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

fn install_old_host(root: &Path) {
    let old = b"old-host-bytes";
    std::fs::write(root.join("stbase.dll"), old).unwrap();
    write_receipt(root, Some(old), None);
}

#[test]
fn full_flow_applies_then_latest_and_cleanup() {
    let new_host = minimal_host_pe();
    let fetcher = spawn_mock(&new_host, checksums_for(&new_host), "v9.9.9");
    let root = fake_root();
    install_old_host(root.path());
    assert_eq!(
        run(root.path(), &fetcher),
        UpdateOutcome::Applied {
            tag: "v9.9.9".to_owned(),
            files: vec!["stbase.dll".to_owned()],
            skipped: vec![],
        }
    );
    assert_eq!(
        std::fs::read(root.path().join("stbase.dll")).unwrap(),
        new_host
    );
    assert!(root.path().join("stbase.dll.old").is_file());
    assert!(root.path().join("steamtools").join("update").is_dir());

    // 下次启动: 确认新宿主生效, 清理备份与状态, 不重复下载.
    assert_eq!(run(root.path(), &fetcher), UpdateOutcome::Latest);
    assert!(!root.path().join("stbase.dll.old").exists());
    assert!(!root.path().join("steamtools").join("update").exists());
    assert_eq!(
        std::fs::read(root.path().join("stbase.dll")).unwrap(),
        new_host
    );
}

#[test]
fn legacy_applied_tag_is_cleaned_on_startup() {
    let new_host = minimal_host_pe();
    let current_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let fetcher = spawn_mock(&new_host, checksums_for(&new_host), &current_tag);

    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("stbase.dll"), &new_host).unwrap();
    std::fs::write(root.path().join("stbase.dll.old"), b"old").unwrap();
    write_receipt(root.path(), Some(&new_host), Some(b"old"));
    let update_dir = root.path().join("steamtools").join("update");
    std::fs::create_dir_all(&update_dir).unwrap();
    std::fs::write(update_dir.join("applied_tag.txt"), &current_tag).unwrap();
    let staging = update_dir.join("staging");
    std::fs::create_dir_all(&staging).unwrap();

    assert_eq!(run(root.path(), &fetcher), UpdateOutcome::Latest);
    assert!(!root.path().join("stbase.dll.old").exists());
    assert!(!update_dir.exists());
    assert_eq!(
        std::fs::read(root.path().join("stbase.dll")).unwrap(),
        new_host
    );
}

#[test]
fn bad_checksum_keeps_old_host_and_aborts() {
    // 只让校验和不匹配, 排除无效 PE 和网络故障.
    let fetcher = spawn_mock(&minimal_host_pe(), checksums_for(b"other-bytes"), "v9.9.9");
    let root = fake_root();
    install_old_host(root.path());
    let outcome = run(root.path(), &fetcher);
    assert!(
        matches!(&outcome, UpdateOutcome::Failed(reason) if reason.contains("checksum mismatch for stbase.dll")),
        "{outcome:?}"
    );
    assert_eq!(
        std::fs::read(root.path().join("stbase.dll")).unwrap(),
        b"old-host-bytes"
    );
    assert!(!root.path().join("stbase.dll.old").exists());
    assert!(!root.path().join("steamtools").join("update").exists());
}

#[test]
fn broken_swap_recovers_from_old() {
    // 只有 .old, 模拟 swap 中断.
    let new_host = minimal_host_pe();
    let fetcher = spawn_mock(&new_host, checksums_for(&new_host), "v9.9.9");
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("stbase.dll.old"), b"old-host-bytes").unwrap();
    write_receipt(root.path(), None, Some(b"old-host-bytes"));

    assert_eq!(
        run(root.path(), &fetcher),
        UpdateOutcome::Applied {
            tag: "v9.9.9".to_owned(),
            files: vec!["stbase.dll".to_owned()],
            skipped: vec![],
        }
    );
    assert_eq!(
        std::fs::read(root.path().join("stbase.dll")).unwrap(),
        new_host
    );
    assert_eq!(
        std::fs::read(root.path().join("stbase.dll.old")).unwrap(),
        b"old-host-bytes"
    );
}
