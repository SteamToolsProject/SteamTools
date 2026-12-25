//! 原生内置云存档: Cloud.* RPC 本地应答 + 本地文件夹仓库.
//!
//! 仅在 `[cloud] mode = "native"` 且启用时激活; 存档存放在本地 root 下,
//! 文件传输走回环 HTTP, 不依赖外部 DLL.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use stt_core::AppId;

use super::http::{HttpServer, MAX_UPLOAD_BYTES};
use super::sha1::sha1;
use super::store::{self, FileMeta, Manifest};
use crate::proto::{find_bytes_field, find_varint_field, write_bytes_field, write_varint_field};
use crate::wire::{parse_field, WireValue};

const ERESULT_OK: i32 = 1;
const ERESULT_FAIL: i32 = 2;
const FALLBACK_MAX_FILES: u64 = 10_000;
const FALLBACK_MAX_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_APPS: usize = 4096;
const MAX_TOKEN_CHARS: usize = 64;

#[derive(Debug, Clone)]
struct PendingUpload {
    platforms: u32,
    timestamp: u64,
    token: String,
}

#[derive(Debug, Default)]
struct Batch {
    id: u64,
    assigned_cn: u64,
    declared_deletes: Vec<String>,
    staged: HashMap<String, FileMeta>,
    deleted: BTreeSet<String>,
    pending: HashMap<String, PendingUpload>,
}

struct NativeState {
    enabled: bool,
    root: Option<PathBuf>,
    port: Option<u16>,
    server: Option<HttpServer>,
    apps: Vec<AppId>,
    account_id: u32,
    machine_name: String,
    batches: HashMap<(u32, u32), Batch>,
    next_batch_id: u64,
}

impl NativeState {
    fn new() -> Self {
        Self {
            enabled: false,
            root: None,
            port: None,
            server: None,
            apps: Vec::new(),
            account_id: 0,
            machine_name: machine_name(),
            batches: HashMap::new(),
            next_batch_id: 1,
        }
    }

    fn store_context(&self, account_id: u32) -> Option<(&Path, u32)> {
        let account = if account_id != 0 {
            account_id
        } else {
            self.account_id
        };
        if account == 0 {
            return None;
        }
        self.root.as_deref().map(|root| (root, account))
    }

    fn host(&self) -> Option<String> {
        self.port.map(|port| format!("127.0.0.1:{port}"))
    }

    fn next_batch_id(&mut self) -> u64 {
        let id = self.next_batch_id;
        self.next_batch_id = self.next_batch_id.wrapping_add(1).max(1);
        id
    }

    fn drop_batch(&mut self, root: &Path, account: u32, app_id: u32) -> Option<Batch> {
        let batch = self.batches.remove(&(account, app_id))?;
        for name in batch.pending.keys().chain(batch.staged.keys()) {
            store::remove_staging(root, account, app_id, name);
        }
        Some(batch)
    }
}

static NATIVE: OnceLock<Mutex<NativeState>> = OnceLock::new();

fn native_state() -> &'static Mutex<NativeState> {
    NATIVE.get_or_init(|| Mutex::new(NativeState::new()))
}

fn emit_log(line: &str) {
    crate::cloud::emit_log(line);
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn machine_name() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    let cleaned: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        .take(MAX_TOKEN_CHARS)
        .collect();
    if cleaned.is_empty() {
        "UNKNOWN".into()
    } else {
        cleaned
    }
}

fn sanitize_token(raw: &str) -> String {
    let token = raw.trim();
    if token.len() < 3 || token.len() > MAX_TOKEN_CHARS {
        return String::new();
    }
    if !token.starts_with('%') || !token.ends_with('%') {
        return String::new();
    }
    let inner = &token[1..token.len() - 1];
    if inner
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        token.to_owned()
    } else {
        String::new()
    }
}

fn bytes_to_str(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes).ok()
}

fn bytes_fields(body: &[u8], number: u32) -> Vec<&[u8]> {
    let mut found = Vec::new();
    let mut cursor = 0;
    while cursor < body.len() {
        let Some(field) = parse_field(body, &mut cursor) else {
            break;
        };
        if field.number == number {
            if let WireValue::Bytes(value) = field.value {
                found.push(value);
            }
        }
    }
    found
}

/// 开启/关闭原生云存档; 重复调用幂等.
pub(crate) fn configure(enabled: bool, root: &str, steam_root: &Path) {
    let mut state = native_state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !enabled {
        if state.enabled {
            state.server = None;
            state.root = None;
            state.port = None;
            state.enabled = false;
            state.batches.clear();
            emit_log("cloud_native=disabled");
        }
        return;
    }
    let configured = root.trim();
    let path = if configured.is_empty() {
        steam_root.join("steamtools").join("cloud")
    } else {
        let candidate = Path::new(configured);
        if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            steam_root.join(candidate)
        }
    };
    if state.enabled && state.server.is_some() && state.root.as_deref() == Some(path.as_path()) {
        return;
    }
    state.server = None;
    state.enabled = false;
    state.root = None;
    state.port = None;
    state.batches.clear();
    if std::fs::create_dir_all(&path).is_err() {
        emit_log("cloud_native=root_failed");
        return;
    }
    match HttpServer::start(path.clone()) {
        Ok(server) => {
            state.port = Some(server.port());
            state.server = Some(server);
            state.root = Some(path);
            state.enabled = true;
            emit_log(&format!(
                "cloud_native=ready port={} apps={}",
                state.port.unwrap_or(0),
                state.apps.len()
            ));
        }
        Err(_) => emit_log("cloud_native=http_failed"),
    }
}

pub(crate) fn is_active() -> bool {
    native_state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .enabled
}

pub(crate) fn set_apps(app_ids: &[AppId]) {
    let mut state = native_state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    state.apps = app_ids.to_vec();
    state.apps.truncate(MAX_APPS);
}

pub(crate) fn is_app(app_id: AppId) -> bool {
    native_state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .apps
        .contains(&app_id)
}

pub(crate) fn set_account_id(account_id: u32) {
    let mut state = native_state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    state.account_id = account_id;
}

/// 处理 Cloud.* 请求; 未实现的 method 返回 None 交给原路径.
pub(crate) fn handle_rpc(
    method: &str,
    app_id: AppId,
    account_id: u32,
    body: &[u8],
) -> Option<(Vec<u8>, i32)> {
    let mut state = native_state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !state.enabled {
        return None;
    }
    if account_id != 0 {
        state.account_id = account_id;
    }
    let result = match method {
        "Cloud.GetAppFileChangelist#1" => handle_changelist(&state, app_id, account_id, body),
        "Cloud.BeginAppUploadBatch#1" => handle_begin_batch(&mut state, app_id, account_id, body),
        "Cloud.ClientBeginFileUpload#1" => {
            handle_begin_upload(&mut state, app_id, account_id, body)
        }
        "Cloud.ClientCommitFileUpload#1" => {
            handle_commit_upload(&mut state, app_id, account_id, body)
        }
        "Cloud.CompleteAppUploadBatchBlocking#1" => {
            handle_complete_batch(&mut state, app_id, account_id, body)
        }
        "Cloud.ClientFileDownload#1" => handle_download(&state, app_id, account_id, body),
        "Cloud.ClientDeleteFile#1" => handle_delete(&mut state, app_id, account_id, body),
        "Cloud.ClientGetAppQuotaUsage#1" => handle_quota(&state, app_id, account_id),
        "Cloud.SignalAppLaunchIntent#1"
        | "Cloud.SuspendAppSession#1"
        | "Cloud.ResumeAppSession#1"
        | "Cloud.ExternalStorageTransferReport#1"
        | "ClientMetrics.ClientCloudAppSyncStats#1" => (Vec::new(), ERESULT_OK),
        _ => return None,
    };
    Some(result)
}

fn handle_changelist(
    state: &NativeState,
    app_id: AppId,
    account_id: u32,
    body: &[u8],
) -> (Vec<u8>, i32) {
    let client_cn = find_varint_field(body, 2).unwrap_or(0);
    let mut out = Vec::new();
    let Some((root, account)) = state.store_context(account_id) else {
        // 未拿到账号时返回空 delta, 防止 Steam 误判云端权威为空.
        write_varint_field(1, 0, &mut out);
        write_varint_field(3, 1, &mut out);
        write_bytes_field(5, state.machine_name.as_bytes(), &mut out);
        write_varint_field(6, 0, &mut out);
        return (out, ERESULT_OK);
    };
    let manifest = store::load_manifest(root, account, app_id);
    let server_cn = manifest.change_number;
    let empty_cloud = manifest.files.is_empty() && server_cn == 0;
    let send_inventory = !empty_cloud && client_cn < server_cn;
    if !send_inventory {
        write_varint_field(1, server_cn, &mut out);
        write_varint_field(3, u64::from(!empty_cloud), &mut out);
        write_bytes_field(5, state.machine_name.as_bytes(), &mut out);
        write_varint_field(6, 0, &mut out);
        emit_log(&format!(
            "cloud_native_changelist app={app_id} client_cn={client_cn} server_cn={server_cn} mode={}",
            if empty_cloud { "empty" } else { "delta" }
        ));
        return (out, ERESULT_OK);
    }

    let mut prefix_map: HashMap<String, u32> = HashMap::new();
    let mut prefixes: Vec<String> = Vec::new();
    let mut entries: Vec<(String, FileMeta, u32)> = Vec::new();
    for (name, meta) in &manifest.files {
        let (dir, leaf) = match name.rfind('/') {
            Some(index) => (&name[..=index], &name[index + 1..]),
            None => ("", name.as_str()),
        };
        let prefix = prefix_string(meta.token_or_default(), dir);
        let prefix_index = match prefix_map.get(&prefix) {
            Some(index) => *index,
            None => {
                let index = prefixes.len() as u32;
                prefix_map.insert(prefix.clone(), index);
                prefixes.push(prefix);
                index
            }
        };
        entries.push((leaf.to_owned(), meta.clone(), prefix_index));
    }

    write_varint_field(1, server_cn, &mut out);
    for (leaf, meta, prefix_index) in &entries {
        let mut sub = Vec::new();
        write_bytes_field(1, leaf.as_bytes(), &mut sub);
        write_bytes_field(2, &meta.sha, &mut sub);
        write_varint_field(3, meta.timestamp, &mut sub);
        write_varint_field(4, meta.size.min(u64::from(u32::MAX)), &mut sub);
        write_varint_field(5, 0, &mut sub);
        write_varint_field(6, u64::from(meta.platforms), &mut sub);
        write_varint_field(7, u64::from(*prefix_index), &mut sub);
        write_varint_field(8, 0, &mut sub);
        write_bytes_field(2, &sub, &mut out);
    }
    write_varint_field(3, 0, &mut out);
    for prefix in &prefixes {
        write_bytes_field(4, prefix.as_bytes(), &mut out);
    }
    write_bytes_field(5, state.machine_name.as_bytes(), &mut out);
    write_varint_field(6, 0, &mut out);
    emit_log(&format!(
        "cloud_native_changelist app={app_id} client_cn={client_cn} server_cn={server_cn} mode=full files={}",
        entries.len()
    ));
    (out, ERESULT_OK)
}

fn prefix_string(token: &str, dir: &str) -> String {
    let token = token.trim();
    if token.is_empty() {
        return dir.to_owned();
    }
    if dir.is_empty() {
        format!("{token}/")
    } else {
        format!("{token}/{dir}")
    }
}

fn handle_begin_batch(
    state: &mut NativeState,
    app_id: AppId,
    account_id: u32,
    body: &[u8],
) -> (Vec<u8>, i32) {
    let Some((root, account)) = state.store_context(account_id) else {
        return (Vec::new(), ERESULT_FAIL);
    };
    let root = root.to_path_buf();
    let manifest = store::load_manifest(&root, account, app_id);
    let assigned_cn = manifest.change_number + 1;
    let transfer_deletes: BTreeSet<String> = bytes_fields(body, 4)
        .into_iter()
        .filter_map(bytes_to_str)
        .filter_map(store::clean_name)
        .collect();
    let upload_count = bytes_fields(body, 3)
        .into_iter()
        .filter_map(bytes_to_str)
        .filter(|name| store::clean_name(name).is_some())
        .count();
    if let Some(previous) = state.drop_batch(&root, account, app_id) {
        emit_log(&format!(
            "cloud_native_batch_replaced app={app_id} batch={}",
            previous.id
        ));
    }
    let batch_id = state.next_batch_id();
    let batch = Batch {
        id: batch_id,
        assigned_cn,
        declared_deletes: transfer_deletes.iter().cloned().collect(),
        ..Batch::default()
    };
    state.batches.insert((account, app_id), batch);
    let mut out = Vec::new();
    write_varint_field(1, batch_id, &mut out);
    write_varint_field(4, assigned_cn, &mut out);
    emit_log(&format!(
        "cloud_native_batch_begin app={app_id} batch={batch_id} cn={assigned_cn} uploads={upload_count} deletes={}",
        transfer_deletes.len()
    ));
    (out, ERESULT_OK)
}

fn handle_begin_upload(
    state: &mut NativeState,
    app_id: AppId,
    account_id: u32,
    body: &[u8],
) -> (Vec<u8>, i32) {
    let file_size = find_varint_field(body, 2).unwrap_or(0);
    let raw_size = find_varint_field(body, 3).unwrap_or(0);
    let timestamp = find_varint_field(body, 5).unwrap_or(0);
    let platforms = find_varint_field(body, 7)
        .map(|value| value as u32)
        .unwrap_or(u32::MAX);
    let Some(raw_name) = find_bytes_field(body, 6).and_then(bytes_to_str) else {
        return (Vec::new(), ERESULT_FAIL);
    };
    let Some(clean) = store::clean_name(raw_name) else {
        emit_log(&format!("cloud_native_begin_upload_rejected app={app_id}"));
        return (Vec::new(), ERESULT_FAIL);
    };
    let Some(host) = state.host() else {
        return (Vec::new(), ERESULT_FAIL);
    };
    let Some((_root, account)) = state.store_context(account_id) else {
        return (Vec::new(), ERESULT_FAIL);
    };
    let Some(batch) = state.batches.get_mut(&(account, app_id)) else {
        emit_log(&format!("cloud_native_begin_upload_no_batch app={app_id}"));
        return (Vec::new(), ERESULT_FAIL);
    };
    let block_len = if file_size > 0 { file_size } else { raw_size };
    if block_len > MAX_UPLOAD_BYTES as u64 {
        emit_log(&format!(
            "cloud_native_begin_upload_too_large app={app_id} bytes={block_len}"
        ));
        return (Vec::new(), ERESULT_FAIL);
    }
    let token = sanitize_token(&store::extract_root_token(raw_name));
    batch.pending.insert(
        clean.clone(),
        PendingUpload {
            platforms,
            timestamp: if timestamp != 0 {
                timestamp
            } else {
                unix_now()
            },
            token,
        },
    );
    let url_path = format!(
        "/upload/{account}/{app_id}/{}",
        store::encode_segment(&clean)
    );
    let mut block = Vec::new();
    write_bytes_field(1, host.as_bytes(), &mut block);
    write_bytes_field(2, url_path.as_bytes(), &mut block);
    write_varint_field(3, 0, &mut block);
    write_varint_field(4, 4, &mut block);
    write_varint_field(6, 0, &mut block);
    write_varint_field(7, block_len, &mut block);
    let mut out = Vec::new();
    write_varint_field(1, 0, &mut out);
    write_bytes_field(2, &block, &mut out);
    emit_log(&format!(
        "cloud_native_begin_upload app={app_id} bytes={block_len}"
    ));
    (out, ERESULT_OK)
}

fn handle_commit_upload(
    state: &mut NativeState,
    app_id: AppId,
    account_id: u32,
    body: &[u8],
) -> (Vec<u8>, i32) {
    let transfer_ok = find_varint_field(body, 1).unwrap_or(0) != 0;
    let Some(raw_name) = find_bytes_field(body, 4).and_then(bytes_to_str) else {
        return (commit_response(false), ERESULT_OK);
    };
    let Some(clean) = store::clean_name(raw_name) else {
        return (commit_response(false), ERESULT_OK);
    };
    if !transfer_ok {
        emit_log(&format!(
            "cloud_native_commit app={app_id} ok=0 reason=transfer_failed"
        ));
        return (commit_response(false), ERESULT_OK);
    }
    let Some((root, account)) = state.store_context(account_id) else {
        return (commit_response(false), ERESULT_OK);
    };
    let root = root.to_path_buf();
    let Some(data) = store::read_staging(&root, account, app_id, &clean) else {
        emit_log(&format!(
            "cloud_native_commit app={app_id} ok=0 reason=missing_blob"
        ));
        return (commit_response(false), ERESULT_OK);
    };
    let sha = sha1(&data);
    if store::write_blob(&root, account, app_id, &sha, &data).is_err() {
        emit_log(&format!(
            "cloud_native_commit app={app_id} ok=0 reason=store_failed"
        ));
        return (commit_response(false), ERESULT_OK);
    }
    let size = data.len() as u64;
    let key = (account, app_id);
    let meta = match state.batches.get_mut(&key) {
        Some(batch) => {
            let pending = batch.pending.remove(&clean);
            let token = pending
                .as_ref()
                .map(|item| item.token.clone())
                .filter(|token| !token.is_empty())
                .unwrap_or_else(|| sanitize_token(&store::extract_root_token(raw_name)));
            let meta = FileMeta {
                sha,
                size,
                timestamp: pending
                    .as_ref()
                    .map(|item| item.timestamp)
                    .filter(|&value| value != 0)
                    .unwrap_or_else(unix_now),
                platforms: pending
                    .as_ref()
                    .map(|item| item.platforms)
                    .unwrap_or(u32::MAX),
                token,
            };
            batch.staged.insert(clean.clone(), meta.clone());
            meta
        }
        None => {
            // 无活跃批次时直接落 manifest, 对齐 CloudRedirect 的非批次路径.
            let meta = FileMeta {
                sha,
                size,
                timestamp: unix_now(),
                platforms: u32::MAX,
                token: sanitize_token(&store::extract_root_token(raw_name)),
            };
            let mut manifest = store::load_manifest(&root, account, app_id);
            manifest.files.insert(clean.clone(), meta.clone());
            manifest.change_number += 1;
            if store::save_manifest(&root, account, app_id, &manifest).is_err() {
                emit_log(&format!(
                    "cloud_native_commit app={app_id} ok=0 reason=manifest_failed"
                ));
                return (commit_response(false), ERESULT_OK);
            }
            meta
        }
    };
    store::remove_staging(&root, account, app_id, &clean);
    emit_log(&format!(
        "cloud_native_commit app={app_id} bytes={} sha={}",
        meta.size,
        super::sha1::hex_encode(&meta.sha)
    ));
    (commit_response(true), ERESULT_OK)
}

fn commit_response(committed: bool) -> Vec<u8> {
    let mut out = Vec::new();
    write_varint_field(1, u64::from(committed), &mut out);
    out
}

fn handle_complete_batch(
    state: &mut NativeState,
    app_id: AppId,
    account_id: u32,
    body: &[u8],
) -> (Vec<u8>, i32) {
    let requested_id = find_varint_field(body, 2).unwrap_or(0);
    let result = find_varint_field(body, 3);
    let result_ok = result.is_none_or(|value| value == 1);
    let Some((root, account)) = state.store_context(account_id) else {
        return (Vec::new(), ERESULT_OK);
    };
    let root = root.to_path_buf();
    let key = (account, app_id);
    let Some(batch) = state.batches.remove(&key) else {
        emit_log(&format!(
            "cloud_native_batch_missing app={app_id} batch={requested_id}"
        ));
        return (Vec::new(), ERESULT_OK);
    };
    if !result_ok || (requested_id != 0 && requested_id != batch.id) {
        for name in batch.pending.keys().chain(batch.staged.keys()) {
            store::remove_staging(&root, account, app_id, name);
        }
        emit_log(&format!(
            "cloud_native_batch_failed app={app_id} batch={} result={}",
            batch.id,
            result.unwrap_or(0)
        ));
        return (Vec::new(), ERESULT_OK);
    }
    let mut manifest = store::load_manifest(&root, account, app_id);
    let mut deleted: BTreeSet<String> = batch.deleted;
    deleted.extend(batch.declared_deletes);
    let mut removed_shas: Vec<[u8; 20]> = Vec::new();
    for name in &deleted {
        if let Some(meta) = manifest.files.remove(name) {
            removed_shas.push(meta.sha);
        }
    }
    for sha in removed_shas {
        let still_used = manifest.files.values().any(|meta| meta.sha == sha);
        if !still_used {
            store::remove_blob(&root, account, app_id, &sha);
        }
    }
    let uploaded = batch.staged.len();
    for name in batch.pending.keys() {
        store::remove_staging(&root, account, app_id, name);
    }
    for (name, meta) in batch.staged {
        store::remove_staging(&root, account, app_id, &name);
        manifest.files.insert(name, meta);
    }
    manifest.change_number = batch.assigned_cn.max(manifest.change_number + 1);
    if store::save_manifest(&root, account, app_id, &manifest).is_err() {
        emit_log(&format!(
            "cloud_native_batch_failed app={app_id} batch={} reason=manifest",
            batch.id
        ));
        return (Vec::new(), ERESULT_OK);
    }
    emit_log(&format!(
        "cloud_native_batch_committed app={app_id} batch={} cn={} uploads={uploaded} deletes={}",
        batch.id,
        manifest.change_number,
        deleted.len()
    ));
    (Vec::new(), ERESULT_OK)
}

fn handle_download(
    state: &NativeState,
    app_id: AppId,
    account_id: u32,
    body: &[u8],
) -> (Vec<u8>, i32) {
    let Some(raw_name) = find_bytes_field(body, 2).and_then(bytes_to_str) else {
        return (Vec::new(), ERESULT_FAIL);
    };
    let Some(clean) = store::clean_name(raw_name) else {
        return (Vec::new(), ERESULT_FAIL);
    };
    let Some(host) = state.host() else {
        return (Vec::new(), ERESULT_FAIL);
    };
    let Some((root, account)) = state.store_context(account_id) else {
        return (Vec::new(), ERESULT_FAIL);
    };
    let manifest = store::load_manifest(root, account, app_id);
    let Some(meta) = manifest.files.get(&clean) else {
        emit_log(&format!(
            "cloud_native_download_missing app={app_id} reason=manifest"
        ));
        return (Vec::new(), ERESULT_FAIL);
    };
    if !store::blob_exists(root, account, app_id, &meta.sha) {
        emit_log(&format!(
            "cloud_native_download_missing app={app_id} reason=blob"
        ));
        return (Vec::new(), ERESULT_FAIL);
    }
    let url_path = format!(
        "/download/{account}/{app_id}/{}",
        store::encode_segment(&clean)
    );
    let mut out = Vec::new();
    write_varint_field(1, u64::from(app_id), &mut out);
    write_varint_field(2, meta.size.min(u64::from(u32::MAX)), &mut out);
    write_varint_field(3, meta.size.min(u64::from(u32::MAX)), &mut out);
    write_bytes_field(4, &meta.sha, &mut out);
    write_varint_field(5, meta.timestamp, &mut out);
    write_varint_field(6, 0, &mut out);
    write_bytes_field(7, host.as_bytes(), &mut out);
    write_bytes_field(8, url_path.as_bytes(), &mut out);
    write_varint_field(9, 0, &mut out);
    write_varint_field(11, 0, &mut out);
    emit_log(&format!(
        "cloud_native_download_ready app={app_id} bytes={}",
        meta.size
    ));
    (out, ERESULT_OK)
}

fn handle_delete(
    state: &mut NativeState,
    app_id: AppId,
    account_id: u32,
    body: &[u8],
) -> (Vec<u8>, i32) {
    let Some(raw_name) = find_bytes_field(body, 2).and_then(bytes_to_str) else {
        return (Vec::new(), ERESULT_OK);
    };
    let Some(clean) = store::clean_name(raw_name) else {
        return (Vec::new(), ERESULT_OK);
    };
    let Some((root, account)) = state.store_context(account_id) else {
        return (Vec::new(), ERESULT_OK);
    };
    let root = root.to_path_buf();
    if let Some(batch) = state.batches.get_mut(&(account, app_id)) {
        batch.deleted.insert(clean.clone());
        store::remove_staging(&root, account, app_id, &clean);
        emit_log(&format!("cloud_native_delete app={app_id} staged=1"));
        return (Vec::new(), ERESULT_OK);
    }
    let mut manifest = store::load_manifest(&root, account, app_id);
    if let Some(meta) = manifest.files.remove(&clean) {
        let still_used = manifest.files.values().any(|other| other.sha == meta.sha);
        if !still_used {
            store::remove_blob(&root, account, app_id, &meta.sha);
        }
        if store::save_manifest(&root, account, app_id, &manifest).is_ok() {
            emit_log(&format!("cloud_native_delete app={app_id} staged=0"));
        }
    }
    (Vec::new(), ERESULT_OK)
}

fn handle_quota(state: &NativeState, app_id: AppId, account_id: u32) -> (Vec<u8>, i32) {
    let mut out = Vec::new();
    let Some((root, account)) = state.store_context(account_id) else {
        write_varint_field(1, 0, &mut out);
        write_varint_field(2, 0, &mut out);
        write_varint_field(3, FALLBACK_MAX_FILES, &mut out);
        write_varint_field(4, FALLBACK_MAX_BYTES, &mut out);
        return (out, ERESULT_OK);
    };
    let manifest: Manifest = store::load_manifest(root, account, app_id);
    let file_count = manifest.files.len() as u64;
    let total_bytes: u64 = manifest.files.values().map(|meta| meta.size).sum();
    write_varint_field(1, file_count, &mut out);
    write_varint_field(2, total_bytes, &mut out);
    write_varint_field(3, FALLBACK_MAX_FILES, &mut out);
    write_varint_field(4, FALLBACK_MAX_BYTES, &mut out);
    emit_log(&format!(
        "cloud_native_quota app={app_id} files={file_count} bytes={total_bytes}"
    ));
    (out, ERESULT_OK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{build_proto_frame, parse_service_header, unpack_proto_frame};

    struct TestGuard;

    impl TestGuard {
        fn new(root: &Path) -> Self {
            let mut state = native_state().lock().unwrap();
            state.enabled = true;
            state.root = Some(root.to_path_buf());
            state.port = Some(1234);
            state.apps = vec![123];
            state.account_id = 77;
            state.machine_name = "UNKNOWN".into();
            state.batches.clear();
            state.next_batch_id = 1;
            Self
        }
    }

    impl Drop for TestGuard {
        fn drop(&mut self) {
            let mut state = native_state().lock().unwrap();
            state.enabled = false;
            state.root = None;
            state.port = None;
            state.apps.clear();
            state.batches.clear();
        }
    }

    fn call(method: &str, app_id: u32, account: u32, body: &[u8]) -> (Vec<u8>, i32) {
        handle_rpc(method, app_id, account, body).expect("method handled")
    }

    #[test]
    fn inactive_returns_none() {
        let mut state = native_state().lock().unwrap();
        state.enabled = false;
        drop(state);
        assert!(handle_rpc("Cloud.GetAppFileChangelist#1", 1, 2, &[]).is_none());
    }

    #[test]
    fn upload_batch_round_trip_updates_manifest() {
        let root = tempfile::tempdir().unwrap();
        let _guard = TestGuard::new(root.path());
        let app = 123;
        let account = 77;

        // 1. 空云端: changelist 返回权威空.
        let (resp, eresult) = call("Cloud.GetAppFileChangelist#1", app, account, &[]);
        assert_eq!(eresult, ERESULT_OK);
        assert_eq!(find_varint_field(&resp, 1), Some(0));
        assert_eq!(find_varint_field(&resp, 3), Some(0));
        assert!(bytes_fields(&resp, 2).is_empty());

        // 2. 开始批次.
        let mut begin = Vec::new();
        write_bytes_field(3, b"%GameInstall%/save/slot.dat", &mut begin);
        let (resp, _) = call("Cloud.BeginAppUploadBatch#1", app, account, &begin);
        let batch_id = find_varint_field(&resp, 1).unwrap();
        let assigned_cn = find_varint_field(&resp, 4).unwrap();
        assert!(batch_id >= 1);
        assert_eq!(assigned_cn, 1);

        // 3. BeginFileUpload 返回回环 PUT 命令.
        let mut upload_begin = Vec::new();
        write_varint_field(2, 5, &mut upload_begin);
        write_varint_field(3, 5, &mut upload_begin);
        write_bytes_field(6, b"%GameInstall%/save/slot.dat", &mut upload_begin);
        write_varint_field(7, 0xFFFF_FFFF, &mut upload_begin);
        let (resp, eresult) = call("Cloud.ClientBeginFileUpload#1", app, account, &upload_begin);
        assert_eq!(eresult, ERESULT_OK);
        let block = find_bytes_field(&resp, 2).unwrap();
        assert_eq!(
            find_bytes_field(block, 1),
            Some(b"127.0.0.1:1234".as_slice())
        );
        let path = find_bytes_field(block, 2).unwrap();
        assert_eq!(
            path,
            b"/upload/77/123/save%2Fslot.dat".as_slice(),
            "path must be url-encoded"
        );
        assert_eq!(find_varint_field(block, 4), Some(4));
        assert_eq!(find_varint_field(block, 7), Some(5));

        // 4. 模拟 HTTP PUT 落到 staging.
        store::write_staging(root.path(), account, app, "save/slot.dat", b"hello").unwrap();

        // 5. Commit.
        let mut commit = Vec::new();
        write_varint_field(1, 1, &mut commit);
        write_varint_field(2, u64::from(app), &mut commit);
        write_bytes_field(4, b"%GameInstall%/save/slot.dat", &mut commit);
        let (resp, _) = call("Cloud.ClientCommitFileUpload#1", app, account, &commit);
        assert_eq!(find_varint_field(&resp, 1), Some(1));

        // 6. Complete.
        let mut complete = Vec::new();
        write_varint_field(1, u64::from(app), &mut complete);
        write_varint_field(2, batch_id, &mut complete);
        write_varint_field(3, 1, &mut complete);
        call(
            "Cloud.CompleteAppUploadBatchBlocking#1",
            app,
            account,
            &complete,
        );

        let manifest = store::load_manifest(root.path(), account, app);
        assert_eq!(manifest.change_number, 1);
        let meta = manifest.files.get("save/slot.dat").unwrap();
        assert_eq!(meta.size, 5);
        assert_eq!(meta.token, "%GameInstall%");
        assert_eq!(meta.sha, sha1(b"hello"));
        assert!(store::blob_exists(root.path(), account, app, &meta.sha));

        // 7. 后续 changelist(相同 CN) 返回空 delta.
        let mut probe = Vec::new();
        write_varint_field(2, 1, &mut probe);
        let (resp, _) = call("Cloud.GetAppFileChangelist#1", app, account, &probe);
        assert_eq!(find_varint_field(&resp, 1), Some(1));
        assert_eq!(find_varint_field(&resp, 3), Some(1));
        assert!(bytes_fields(&resp, 2).is_empty());

        // 8. 新客户端(clientCN=0) 拿到完整清单与路径前缀.
        let (resp, _) = call("Cloud.GetAppFileChangelist#1", app, account, &[]);
        assert_eq!(find_varint_field(&resp, 1), Some(1));
        assert_eq!(find_varint_field(&resp, 3), Some(0));
        let entries = bytes_fields(&resp, 2);
        assert_eq!(entries.len(), 1);
        assert_eq!(
            find_bytes_field(entries[0], 1),
            Some(b"slot.dat".as_slice())
        );
        assert_eq!(
            find_bytes_field(entries[0], 2),
            Some(sha1(b"hello").as_slice())
        );
        assert_eq!(find_varint_field(entries[0], 4), Some(5));
        assert_eq!(find_varint_field(entries[0], 7), Some(0));
        let prefixes = bytes_fields(&resp, 4);
        assert_eq!(prefixes, vec![b"%GameInstall%/save/".as_slice()]);
        assert_eq!(bytes_fields(&resp, 5), vec![b"UNKNOWN".as_slice()]);

        // 9. 下载应答指向回环 GET.
        let mut dl = Vec::new();
        write_bytes_field(2, b"%GameInstall%/save/slot.dat", &mut dl);
        let (resp, eresult) = call("Cloud.ClientFileDownload#1", app, account, &dl);
        assert_eq!(eresult, ERESULT_OK);
        assert_eq!(find_varint_field(&resp, 1), Some(u64::from(app)));
        assert_eq!(find_varint_field(&resp, 2), Some(5));
        assert_eq!(
            find_bytes_field(&resp, 7),
            Some(b"127.0.0.1:1234".as_slice())
        );
        assert_eq!(
            find_bytes_field(&resp, 8),
            Some(b"/download/77/123/save%2Fslot.dat".as_slice())
        );

        // 10. 配额统计来自 manifest.
        let (resp, _) = call("Cloud.ClientGetAppQuotaUsage#1", app, account, &[]);
        assert_eq!(find_varint_field(&resp, 1), Some(1));
        assert_eq!(find_varint_field(&resp, 2), Some(5));
        assert_eq!(find_varint_field(&resp, 3), Some(FALLBACK_MAX_FILES));
        assert_eq!(find_varint_field(&resp, 4), Some(FALLBACK_MAX_BYTES));
    }

    #[test]
    fn failed_batch_leaves_manifest_untouched() {
        let root = tempfile::tempdir().unwrap();
        let _guard = TestGuard::new(root.path());
        let app = 123;
        let account = 77;
        let (resp, _) = call("Cloud.BeginAppUploadBatch#1", app, account, &[]);
        let batch_id = find_varint_field(&resp, 1).unwrap();
        let mut complete = Vec::new();
        write_varint_field(2, batch_id, &mut complete);
        write_varint_field(3, 2, &mut complete);
        call(
            "Cloud.CompleteAppUploadBatchBlocking#1",
            app,
            account,
            &complete,
        );
        let manifest = store::load_manifest(root.path(), account, app);
        assert_eq!(manifest.change_number, 0);
        assert!(manifest.files.is_empty());
        // 失败批次被清理, 后续 commit 不应再命中批次.
        let mut commit = Vec::new();
        write_varint_field(1, 1, &mut commit);
        write_varint_field(2, u64::from(app), &mut commit);
        write_bytes_field(4, b"%GameInstall%/x.dat", &mut commit);
        let (resp, _) = call("Cloud.ClientCommitFileUpload#1", app, account, &commit);
        assert_eq!(find_varint_field(&resp, 1), Some(0));
    }

    #[test]
    fn commit_without_transfer_or_blob_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let _guard = TestGuard::new(root.path());
        let app = 123;
        let account = 77;
        call("Cloud.BeginAppUploadBatch#1", app, account, &[]);
        let mut commit = Vec::new();
        write_varint_field(1, 0, &mut commit);
        write_bytes_field(4, b"%GameInstall%/x.dat", &mut commit);
        let (resp, _) = call("Cloud.ClientCommitFileUpload#1", app, account, &commit);
        assert_eq!(find_varint_field(&resp, 1), Some(0));

        let mut commit = Vec::new();
        write_varint_field(1, 1, &mut commit);
        write_bytes_field(4, b"%GameInstall%/x.dat", &mut commit);
        let (resp, _) = call("Cloud.ClientCommitFileUpload#1", app, account, &commit);
        assert_eq!(find_varint_field(&resp, 1), Some(0));
    }

    #[test]
    fn delete_inside_and_outside_batch() {
        let root = tempfile::tempdir().unwrap();
        let _guard = TestGuard::new(root.path());
        let app = 123;
        let account = 77;
        // 预置一个已提交文件.
        let data = b"keep";
        let sha = sha1(data);
        store::write_blob(root.path(), account, app, &sha, data).unwrap();
        let mut manifest = Manifest {
            change_number: 4,
            ..Manifest::default()
        };
        manifest.files.insert(
            "a.dat".into(),
            FileMeta {
                sha,
                size: 4,
                timestamp: 10,
                platforms: u32::MAX,
                token: "%GameInstall%".into(),
            },
        );
        store::save_manifest(root.path(), account, app, &manifest).unwrap();

        // 批次内删除: manifest 不变.
        let (resp, _) = call("Cloud.BeginAppUploadBatch#1", app, account, &[]);
        let batch_id = find_varint_field(&resp, 1).unwrap();
        let mut del = Vec::new();
        write_bytes_field(2, b"%GameInstall%/a.dat", &mut del);
        call("Cloud.ClientDeleteFile#1", app, account, &del);
        assert_eq!(
            store::load_manifest(root.path(), account, app).files.len(),
            1
        );
        let mut complete = Vec::new();
        write_varint_field(2, batch_id, &mut complete);
        call(
            "Cloud.CompleteAppUploadBatchBlocking#1",
            app,
            account,
            &complete,
        );
        let after_batch = store::load_manifest(root.path(), account, app);
        assert_eq!(after_batch.change_number, 5);
        assert!(after_batch.files.is_empty());
        assert!(!store::blob_exists(root.path(), account, app, &sha));

        // 无批次删除: 立即生效.
        let sha2 = sha1(b"two");
        store::write_blob(root.path(), account, app, &sha2, b"two").unwrap();
        manifest.files.insert(
            "b.dat".into(),
            FileMeta {
                sha: sha2,
                size: 3,
                timestamp: 11,
                platforms: u32::MAX,
                token: String::new(),
            },
        );
        store::save_manifest(root.path(), account, app, &manifest).unwrap();
        call("Cloud.ClientDeleteFile#1", app, account, &del);
        let after_delete = store::load_manifest(root.path(), account, app);
        assert_eq!(after_delete.files.len(), 1);
        assert!(after_delete.files.contains_key("b.dat"));
    }

    #[test]
    fn prefix_format_and_token_fallback() {
        assert_eq!(
            prefix_string("%GameInstall%", "save/"),
            "%GameInstall%/save/"
        );
        assert_eq!(prefix_string("%GameInstall%", ""), "%GameInstall%/");
        assert_eq!(prefix_string("", "save/"), "save/");
        assert_eq!(prefix_string("", ""), "");
        assert_eq!(sanitize_token("%WinAppDataLocal%"), "%WinAppDataLocal%");
        assert_eq!(sanitize_token("%Bad Token%"), "");
        assert_eq!(sanitize_token("no"), "");
    }

    #[test]
    fn unknown_method_and_wrong_account_are_safe() {
        let root = tempfile::tempdir().unwrap();
        let _guard = TestGuard::new(root.path());
        // 未知方法返回 None.
        assert!(handle_rpc("Cloud.Unknown#1", 123, 77, &[]).is_none());
        // account 全 0 且未记住任何账号: changelist 返回空 delta 而不是权威空.
        native_state().lock().unwrap().account_id = 0;
        let (resp, _) = call("Cloud.GetAppFileChangelist#1", 123, 0, &[]);
        assert_eq!(find_varint_field(&resp, 3), Some(1));
        let (resp, eresult) = call("Cloud.BeginAppUploadBatch#1", 123, 0, &[]);
        assert_eq!(eresult, ERESULT_FAIL);
        assert!(resp.is_empty());
    }

    #[test]
    fn frame_round_trip_via_proto_helpers() {
        // 校验 native 应答可装入 147 帧并被 header 解析.
        let root = tempfile::tempdir().unwrap();
        let _guard = TestGuard::new(root.path());
        let (body, eresult) = call("Cloud.ClientGetAppQuotaUsage#1", 123, 77, &[]);
        let header = crate::proto::build_service_response_header(
            Some(9),
            eresult,
            "Cloud.ClientGetAppQuotaUsage#1",
        );
        let frame = build_proto_frame(147, &header, &body).unwrap();
        let parsed = unpack_proto_frame(&frame).unwrap();
        let hdr = parse_service_header(parsed.header).unwrap();
        assert_eq!(hdr.job_id_target, Some(9));
        assert_eq!(hdr.eresult, Some(1));
    }
}
