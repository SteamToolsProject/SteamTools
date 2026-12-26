//! Steam 760 云存档后端: 把受管 app 的 Cloud.* 请求改写为 AppID 760 并转发.
//!
//! 游戏文件写入 760 云存储的 `fsl/<appId>/` 命名空间, 走 Steam 已有连接;
//! 响应按 jobid 回写为原 app, 共享上传与未知方法保持原生路径.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use stt_core::AppId;

use super::emit_log;
use crate::net_consumers::SendRewrite;
use crate::proto::{
    build_proto_frame, find_bytes_field, parse_service_header, unpack_proto_frame,
    write_bytes_field, write_varint_field, ProtoFrame, EMSG_SERVICE_METHOD_RESPONSE,
};
use crate::wire::{parse_field, WireField, WireValue};

const STEAM760_APP_ID: u32 = 760;
const FILE_ROOT: &str = "fsl/";
const MAX_APPS: usize = 4096;
const MAX_PENDING: usize = 1024;
const MAX_SHARED: usize = 64;
const SHARED_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy)]
struct MethodSpec {
    name: &'static str,
    app_field: u32,
    filename_field: u32,
    batch: bool,
    sharing_field: u32,
    /// 通知类方法没有 jobid/响应, 缺 jobid 也照常改写.
    notification: bool,
}

const fn method(name: &'static str, app_field: u32, filename_field: u32) -> MethodSpec {
    MethodSpec {
        name,
        app_field,
        filename_field,
        batch: false,
        sharing_field: 0,
        notification: false,
    }
}

const fn notification(name: &'static str, app_field: u32) -> MethodSpec {
    MethodSpec {
        name,
        app_field,
        filename_field: 0,
        batch: false,
        sharing_field: 0,
        notification: true,
    }
}

/// 需要改写到 760 的 Cloud.* 方法; 字段编号对照 steammessages_cloud proto.
const METHODS: &[MethodSpec] = &[
    method("Cloud.GetAppFileChangelist", 1, 0),
    method("Cloud.ClientGetAppQuotaUsage", 1, 0),
    MethodSpec {
        name: "Cloud.BeginHTTPUpload",
        app_field: 1,
        filename_field: 3,
        batch: false,
        sharing_field: 5,
        notification: false,
    },
    method("Cloud.ClientFileDownload", 1, 2),
    MethodSpec {
        name: "Cloud.ClientBeginFileUpload",
        app_field: 1,
        filename_field: 6,
        batch: false,
        sharing_field: 11,
        notification: false,
    },
    method("Cloud.GetUploadServerInfo", 1, 0),
    method("Cloud.CommitHTTPUpload", 2, 4),
    method("Cloud.ClientCommitFileUpload", 2, 4),
    method("Cloud.ClientDeleteFile", 1, 2),
    method("Cloud.Delete", 2, 1),
    MethodSpec {
        name: "Cloud.BeginAppUploadBatch",
        app_field: 1,
        filename_field: 0,
        batch: true,
        sharing_field: 0,
        notification: false,
    },
    notification("Cloud.CompleteAppUploadBatch", 1),
    method("Cloud.CompleteAppUploadBatchBlocking", 1, 0),
    method("Cloud.SignalAppLaunchIntent", 1, 0),
    method("Cloud.SuspendAppSession", 1, 0),
    method("Cloud.ResumeAppSession", 1, 0),
    notification("Cloud.SignalAppExitSyncDone", 1),
    notification("Cloud.ClientConflictResolution", 1),
];

struct PendingJob {
    method: &'static str,
    app_id: AppId,
}

struct SharedUpload {
    sha: Vec<u8>,
    at: Instant,
}

#[derive(Default)]
struct Steam760State {
    enabled: bool,
    apps: Vec<AppId>,
    pending: HashMap<u64, PendingJob>,
    shared: HashMap<(AppId, String), SharedUpload>,
}

static STATE: OnceLock<Mutex<Steam760State>> = OnceLock::new();

fn state() -> &'static Mutex<Steam760State> {
    STATE.get_or_init(|| Mutex::new(Steam760State::default()))
}

fn lock() -> std::sync::MutexGuard<'static, Steam760State> {
    state().lock().unwrap_or_else(PoisonError::into_inner)
}

/// 开启/关闭该后端; 重复调用幂等.
pub(crate) fn configure(enabled: bool) {
    let mut guard = lock();
    if guard.enabled == enabled {
        return;
    }
    guard.enabled = enabled;
    guard.pending.clear();
    guard.shared.clear();
    if enabled {
        emit_log(&format!("cloud_steam760=ready apps={}", guard.apps.len()));
    } else {
        emit_log("cloud_steam760=disabled");
    }
}

pub(crate) fn is_active() -> bool {
    lock().enabled
}

pub(crate) fn set_apps(app_ids: &[AppId]) {
    let mut guard = lock();
    guard.apps = app_ids.to_vec();
    guard.apps.truncate(MAX_APPS);
}

/// 出站 Cloud.* 请求改写; 未命中或不安全时返回 Passthrough.
pub(crate) fn handle_send_frame(frame: ProtoFrame<'_>) -> SendRewrite {
    let Some(job) = find_bytes_field(frame.header, 12) else {
        return SendRewrite::Passthrough;
    };
    let Ok(job_name) = std::str::from_utf8(job) else {
        return SendRewrite::Passthrough;
    };
    let base = base_method(job_name);
    let Some(spec) = find_method(base) else {
        return SendRewrite::Passthrough;
    };
    let job_id = parse_service_header(frame.header)
        .and_then(|hdr| hdr.job_id_source)
        .filter(|&id| id != 0);
    if job_id.is_none() && !spec.notification {
        return SendRewrite::Passthrough;
    }
    let Some(fields) = parse_fields(frame.body) else {
        return SendRewrite::Passthrough;
    };
    let Some(app_id) = last_varint(&fields, spec.app_field).and_then(|v| u32::try_from(v).ok())
    else {
        return SendRewrite::Passthrough;
    };
    if app_id == 0 || app_id == STEAM760_APP_ID {
        return SendRewrite::Passthrough;
    }

    let mut guard = lock();
    if !guard.enabled || !guard.apps.contains(&app_id) {
        return SendRewrite::Passthrough;
    }
    if spec.sharing_field != 0 {
        if !has_wire(&fields, spec.sharing_field, 0) {
            return SendRewrite::Passthrough;
        }
        if last_varint(&fields, spec.sharing_field).unwrap_or(0) != 0 {
            // 公开/共享上传走 Steam 原生 UGC, 记住它让后续 commit 也透传.
            remember_shared(&mut guard, spec, app_id, &fields);
            return SendRewrite::Passthrough;
        }
    }
    if is_commit_method(spec.name) && shared_commit_matches(&mut guard, spec, app_id, &fields) {
        return SendRewrite::Passthrough;
    }

    let Some(body) = rewrite_request_body(spec, app_id, &fields, frame.body) else {
        return SendRewrite::Passthrough;
    };
    let Some(header) = rewrite_routing_appid(frame.header, STEAM760_APP_ID) else {
        return SendRewrite::Passthrough;
    };
    let Some(packet) = build_proto_frame(frame.emsg, &header, &body) else {
        return SendRewrite::Passthrough;
    };
    if let Some(job_id) = job_id.filter(|_| !spec.notification) {
        if guard.pending.len() >= MAX_PENDING {
            guard.pending.clear();
        }
        guard.pending.insert(
            job_id,
            PendingJob {
                method: spec.name,
                app_id,
            },
        );
    }
    emit_log(&format!(
        "cloud_steam760_rewrite method={} app={app_id}",
        spec.name
    ));
    SendRewrite::Replace(packet)
}

/// 入站 147 响应改写; 未命中返回 None.
pub(crate) fn handle_recv_frame(packet: &[u8]) -> Option<Vec<u8>> {
    let frame = unpack_proto_frame(packet)?;
    if frame.emsg != EMSG_SERVICE_METHOD_RESPONSE {
        return None;
    }
    let header = parse_service_header(frame.header)?;
    let job_id = header.job_id_target?;
    let job_name = header
        .target_job_name
        .and_then(|bytes| std::str::from_utf8(bytes).ok())?;
    if !job_name.starts_with("Cloud.") {
        return None;
    }
    let base = base_method(job_name);
    let pending = {
        let mut guard = lock();
        if !guard.enabled {
            return None;
        }
        match guard.pending.get(&job_id) {
            Some(job) if job.method == base => guard.pending.remove(&job_id),
            _ => None,
        }
    }?;
    if header.eresult.is_some_and(|result| result != 1) {
        return None;
    }
    let body = match pending.method {
        "Cloud.GetAppFileChangelist" => rewrite_changelist_response(pending.app_id, frame.body)?,
        "Cloud.ClientFileDownload" => rewrite_download_response(pending.app_id, frame.body)?,
        _ => frame.body.to_vec(),
    };
    let rewritten_header = rewrite_routing_appid(frame.header, pending.app_id)?;
    let packet = build_proto_frame(frame.emsg, &rewritten_header, &body)?;
    emit_log(&format!(
        "cloud_steam760_response method={} app={}",
        pending.method, pending.app_id
    ));
    Some(packet)
}

fn base_method(job_name: &str) -> &str {
    match job_name.find('#') {
        Some(index) => &job_name[..index],
        None => job_name,
    }
}

fn find_method(base: &str) -> Option<&'static MethodSpec> {
    METHODS.iter().find(|spec| spec.name == base)
}

fn is_commit_method(name: &str) -> bool {
    matches!(
        name,
        "Cloud.CommitHTTPUpload" | "Cloud.ClientCommitFileUpload"
    )
}

fn has_wire(fields: &[WireField<'_>], number: u32, wire: u8) -> bool {
    fields
        .iter()
        .all(|field| field.number != number || field.wire_type == wire)
}

fn last_field<'a>(fields: &[WireField<'a>], number: u32) -> Option<WireField<'a>> {
    fields
        .iter()
        .rev()
        .copied()
        .find(|field| field.number == number)
}

fn last_varint(fields: &[WireField<'_>], number: u32) -> Option<u64> {
    match last_field(fields, number)?.value {
        WireValue::Varint(value) => Some(value),
        _ => None,
    }
}

fn last_bytes<'a>(fields: &[WireField<'a>], number: u32) -> Option<&'a [u8]> {
    match last_field(fields, number)?.value {
        WireValue::Bytes(value) => Some(value),
        _ => None,
    }
}

fn parse_fields(input: &[u8]) -> Option<Vec<WireField<'_>>> {
    let mut fields = Vec::new();
    let mut cursor = 0;
    while cursor < input.len() {
        fields.push(parse_field(input, &mut cursor)?);
    }
    Some(fields)
}

fn remember_shared(
    guard: &mut Steam760State,
    spec: &MethodSpec,
    app_id: AppId,
    fields: &[WireField<'_>],
) {
    let Some(name) = last_bytes(fields, spec.filename_field) else {
        return;
    };
    let Ok(name) = std::str::from_utf8(name) else {
        return;
    };
    if name.is_empty() {
        return;
    }
    let sha = last_bytes(fields, 4).unwrap_or_default().to_vec();
    let now = Instant::now();
    guard
        .shared
        .retain(|_, item| now.duration_since(item.at) < SHARED_TTL);
    if guard.shared.len() >= MAX_SHARED {
        guard.shared.clear();
    }
    guard
        .shared
        .insert((app_id, name.to_owned()), SharedUpload { sha, at: now });
    emit_log(&format!("cloud_steam760_shared_passthrough app={app_id}"));
}

fn shared_commit_matches(
    guard: &mut Steam760State,
    spec: &MethodSpec,
    app_id: AppId,
    fields: &[WireField<'_>],
) -> bool {
    let Some(name) = last_bytes(fields, spec.filename_field) else {
        return false;
    };
    let Ok(name) = std::str::from_utf8(name) else {
        return false;
    };
    let sha = last_bytes(fields, 3).unwrap_or_default();
    let now = Instant::now();
    guard
        .shared
        .retain(|_, item| now.duration_since(item.at) < SHARED_TTL);
    match guard.shared.get(&(app_id, name.to_owned())) {
        Some(item) => item.sha.is_empty() || item.sha.as_slice() == sha,
        None => false,
    }
}

fn rewrite_request_body(
    spec: &MethodSpec,
    app_id: u32,
    fields: &[WireField<'_>],
    body: &[u8],
) -> Option<Vec<u8>> {
    if !has_wire(fields, spec.app_field, 0) {
        return None;
    }
    let changelist = spec.name == "Cloud.GetAppFileChangelist";
    if changelist && !has_wire(fields, 2, 0) {
        return None;
    }
    if spec.filename_field != 0
        && (!has_wire(fields, spec.filename_field, 2)
            || last_bytes(fields, spec.filename_field).is_none_or(|name| name.is_empty()))
    {
        return None;
    }
    if spec.batch && (!has_wire(fields, 3, 2) || !has_wire(fields, 4, 2)) {
        return None;
    }

    let namespace = format!("{FILE_ROOT}{app_id}/");
    let mut out = Vec::with_capacity(body.len() + 32);
    for field in fields {
        if field.number == spec.app_field {
            write_varint_field(field.number, u64::from(STEAM760_APP_ID), &mut out);
        } else if changelist && field.number == 2 {
            // 旧 change number 属于原 app 命名空间, 760 必须全量拉取.
            write_varint_field(field.number, 0, &mut out);
        } else if field.number == spec.filename_field
            || (spec.batch && (field.number == 3 || field.number == 4))
        {
            let WireValue::Bytes(value) = field.value else {
                return None;
            };
            if value.is_empty() {
                return None;
            }
            let mut full = Vec::with_capacity(namespace.len() + value.len());
            full.extend_from_slice(namespace.as_bytes());
            full.extend_from_slice(value);
            write_bytes_field(field.number, &full, &mut out);
        } else {
            out.extend_from_slice(&body[field.start..field.end]);
        }
    }
    Some(out)
}

/// 只替换已存在的 routing_appid (field 3), 缺失时保持缺失.
fn rewrite_routing_appid(header: &[u8], app_id: u32) -> Option<Vec<u8>> {
    let fields = parse_fields(header)?;
    let mut out = Vec::with_capacity(header.len() + 8);
    for field in &fields {
        if field.number == 3 && field.wire_type == 0 {
            write_varint_field(3, u64::from(app_id), &mut out);
        } else {
            out.extend_from_slice(&header[field.start..field.end]);
        }
    }
    Some(out)
}

fn rewrite_changelist_response(app_id: u32, body: &[u8]) -> Option<Vec<u8>> {
    let fields = parse_fields(body)?;
    let mut original_prefixes: Vec<&[u8]> = Vec::new();
    for field in &fields {
        if field.number == 4 {
            let WireValue::Bytes(value) = field.value else {
                return None;
            };
            original_prefixes.push(value);
        }
    }
    let namespace = format!("{FILE_ROOT}{app_id}/");
    let mut prefixes: Vec<Vec<u8>> = Vec::new();
    let mut out = Vec::with_capacity(body.len());
    for field in &fields {
        if field.number == 4 {
            continue;
        }
        if field.number != 2 {
            out.extend_from_slice(&body[field.start..field.end]);
            continue;
        }
        let WireValue::Bytes(entry) = field.value else {
            return None;
        };
        let sub = parse_fields(entry)?;
        if !has_wire(&sub, 1, 2) || !has_wire(&sub, 7, 0) {
            return None;
        }
        let name = last_field(&sub, 1)?;
        let WireValue::Bytes(name_bytes) = name.value else {
            return None;
        };
        let index = last_field(&sub, 7);
        let prefix_index = match index {
            Some(field) => match field.value {
                WireValue::Varint(value) => usize::try_from(value).ok()?,
                _ => return None,
            },
            None => 0,
        };
        let mut full = Vec::new();
        if !original_prefixes.is_empty() {
            full.extend_from_slice(original_prefixes.get(prefix_index)?);
        } else if index.is_some() && prefix_index != 0 {
            return None;
        }
        full.extend_from_slice(name_bytes);
        let Some(relative) = full.strip_prefix(namespace.as_bytes()) else {
            continue;
        };
        if relative.is_empty() {
            return None;
        }
        let (prefix, leaf) = match relative.iter().rposition(|&byte| byte == b'/') {
            Some(position) => (&relative[..=position], &relative[position + 1..]),
            None => (&relative[..0], relative),
        };
        let new_index = match prefixes.iter().position(|item| item.as_slice() == prefix) {
            Some(index) => index,
            None => {
                prefixes.push(prefix.to_vec());
                prefixes.len() - 1
            }
        };
        let mut rewritten = Vec::with_capacity(entry.len());
        let mut has_index = false;
        for item in &sub {
            if item.number == 1 && item.wire_type == 2 {
                write_bytes_field(1, leaf, &mut rewritten);
            } else if item.number == 7 && item.wire_type == 0 {
                write_varint_field(7, new_index as u64, &mut rewritten);
                has_index = true;
            } else {
                rewritten.extend_from_slice(&entry[item.start..item.end]);
            }
        }
        if !has_index {
            write_varint_field(7, new_index as u64, &mut rewritten);
        }
        write_bytes_field(2, &rewritten, &mut out);
    }
    for prefix in &prefixes {
        write_bytes_field(4, prefix, &mut out);
    }
    Some(out)
}

fn rewrite_download_response(app_id: u32, body: &[u8]) -> Option<Vec<u8>> {
    let fields = parse_fields(body)?;
    if !has_wire(&fields, 1, 0) {
        return None;
    }
    let mut out = Vec::with_capacity(body.len() + 8);
    for field in &fields {
        if field.number == 1 {
            write_varint_field(1, u64::from(app_id), &mut out);
        } else {
            out.extend_from_slice(&body[field.start..field.end]);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{
        build_service_response_header, find_fixed64_field, find_varint_field, write_fixed64_field,
        EMSG_SERVICE_METHOD_REQUEST,
    };

    const APP: AppId = 321;

    struct TestGuard;

    impl TestGuard {
        fn new() -> Self {
            let mut guard = lock();
            guard.enabled = true;
            guard.apps = vec![APP];
            guard.pending.clear();
            guard.shared.clear();
            Self
        }
    }

    impl Drop for TestGuard {
        fn drop(&mut self) {
            let mut guard = lock();
            guard.enabled = false;
            guard.apps.clear();
            guard.pending.clear();
            guard.shared.clear();
        }
    }

    fn request_frame(method: &str, job_id: u64, body: &[u8]) -> Vec<u8> {
        let mut header = Vec::new();
        write_fixed64_field(1, 76561198028121353, &mut header);
        write_fixed64_field(10, job_id, &mut header);
        write_bytes_field(12, method.as_bytes(), &mut header);
        build_proto_frame(EMSG_SERVICE_METHOD_REQUEST, &header, body).unwrap()
    }

    fn response_frame(method: &str, job_id: u64, eresult: i32, body: &[u8]) -> Vec<u8> {
        let header = build_service_response_header(Some(job_id), eresult, method);
        build_proto_frame(EMSG_SERVICE_METHOD_RESPONSE, &header, body).unwrap()
    }

    fn send(packet: &[u8]) -> SendRewrite {
        let frame = unpack_proto_frame(packet).unwrap();
        handle_send_frame(frame)
    }

    #[test]
    fn rewrites_begin_upload_filename_and_routing_header() {
        let _guard = TestGuard::new();
        let mut body = Vec::new();
        write_varint_field(1, u64::from(APP), &mut body);
        write_varint_field(2, 64, &mut body);
        write_bytes_field(6, b"%GameInstall%/save.dat", &mut body);
        let mut header = Vec::new();
        write_fixed64_field(10, 41, &mut header);
        write_varint_field(3, u64::from(APP), &mut header);
        write_bytes_field(12, b"Cloud.ClientBeginFileUpload#1", &mut header);
        let packet = build_proto_frame(EMSG_SERVICE_METHOD_REQUEST, &header, &body).unwrap();

        let SendRewrite::Replace(rewritten) = send(&packet) else {
            panic!("expected rewrite");
        };
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(find_varint_field(frame.body, 1), Some(760));
        assert_eq!(find_varint_field(frame.body, 2), Some(64));
        assert_eq!(
            find_bytes_field(frame.body, 6),
            Some(b"fsl/321/%GameInstall%/save.dat".as_slice())
        );
        assert_eq!(find_varint_field(frame.header, 3), Some(760));
        assert_eq!(find_fixed64_field(frame.header, 10), Some(41));
    }

    #[test]
    fn absent_routing_appid_stays_absent() {
        let _guard = TestGuard::new();
        let mut body = Vec::new();
        write_varint_field(1, u64::from(APP), &mut body);
        let packet = request_frame("Cloud.ClientGetAppQuotaUsage#1", 51, &body);
        let SendRewrite::Replace(rewritten) = send(&packet) else {
            panic!("expected rewrite");
        };
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(find_varint_field(frame.header, 3), None);
    }

    #[test]
    fn changelist_request_resets_client_change_number() {
        let _guard = TestGuard::new();
        let mut body = Vec::new();
        write_varint_field(1, u64::from(APP), &mut body);
        write_varint_field(2, 13, &mut body);
        let packet = request_frame("Cloud.GetAppFileChangelist#1", 61, &body);
        let SendRewrite::Replace(rewritten) = send(&packet) else {
            panic!("expected rewrite");
        };
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(find_varint_field(frame.body, 1), Some(760));
        assert_eq!(find_varint_field(frame.body, 2), Some(0));
    }

    #[test]
    fn batch_prefixes_uploads_and_deletes() {
        let _guard = TestGuard::new();
        let mut body = Vec::new();
        write_varint_field(1, u64::from(APP), &mut body);
        write_bytes_field(3, b"a.dat", &mut body);
        write_bytes_field(3, b"sub/b.dat", &mut body);
        write_bytes_field(4, b"old.dat", &mut body);
        let packet = request_frame("Cloud.BeginAppUploadBatch#1", 71, &body);
        let SendRewrite::Replace(rewritten) = send(&packet) else {
            panic!("expected rewrite");
        };
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(find_varint_field(frame.body, 1), Some(760));
        let mut cursor = 0;
        let mut uploads = Vec::new();
        let mut deletes = Vec::new();
        while cursor < frame.body.len() {
            let field = parse_field(frame.body, &mut cursor).unwrap();
            if field.number == 3 {
                if let WireValue::Bytes(value) = field.value {
                    uploads.push(String::from_utf8(value.to_vec()).unwrap());
                }
            } else if field.number == 4 {
                if let WireValue::Bytes(value) = field.value {
                    deletes.push(String::from_utf8(value.to_vec()).unwrap());
                }
            }
        }
        assert_eq!(uploads, ["fsl/321/a.dat", "fsl/321/sub/b.dat"]);
        assert_eq!(deletes, ["fsl/321/old.dat"]);
    }

    #[test]
    fn shared_upload_begin_and_commit_pass_through() {
        let _guard = TestGuard::new();
        let mut begin = Vec::new();
        write_varint_field(1, u64::from(APP), &mut begin);
        write_bytes_field(4, b"shared-sha", &mut begin);
        write_bytes_field(6, b"shared.dat", &mut begin);
        write_varint_field(11, 1, &mut begin);
        let packet = request_frame("Cloud.ClientBeginFileUpload#1", 81, &begin);
        assert!(matches!(send(&packet), SendRewrite::Passthrough));

        let mut commit = Vec::new();
        write_varint_field(1, 1, &mut commit);
        write_varint_field(2, u64::from(APP), &mut commit);
        write_bytes_field(3, b"shared-sha", &mut commit);
        write_bytes_field(4, b"shared.dat", &mut commit);
        let packet = request_frame("Cloud.ClientCommitFileUpload#1", 82, &commit);
        assert!(matches!(send(&packet), SendRewrite::Passthrough));

        // 不同 hash 的同名私有上传仍走 760.
        let mut private = Vec::new();
        write_varint_field(1, 1, &mut private);
        write_varint_field(2, u64::from(APP), &mut private);
        write_bytes_field(3, b"other-sha", &mut private);
        write_bytes_field(4, b"shared.dat", &mut private);
        let packet = request_frame("Cloud.ClientCommitFileUpload#1", 83, &private);
        assert!(matches!(send(&packet), SendRewrite::Replace(_)));
    }

    #[test]
    fn unmanaged_unknown_and_disabled_pass_through() {
        let _guard = TestGuard::new();
        let mut body = Vec::new();
        write_varint_field(1, 999, &mut body);
        let packet = request_frame("Cloud.ClientGetAppQuotaUsage#1", 91, &body);
        assert!(matches!(send(&packet), SendRewrite::Passthrough));

        let mut body = Vec::new();
        write_varint_field(1, u64::from(APP), &mut body);
        let packet = request_frame("Cloud.EnumerateUserFiles#1", 92, &body);
        assert!(matches!(send(&packet), SendRewrite::Passthrough));

        let packet = request_frame("Cloud.SignalAppExitSyncDone#1", 93, &body);
        assert!(matches!(send(&packet), SendRewrite::Replace(_)));

        lock().enabled = false;
        assert!(matches!(send(&packet), SendRewrite::Passthrough));
    }

    #[test]
    fn changelist_response_filters_namespace_and_rebuilds_prefixes() {
        let _guard = TestGuard::new();
        let mut body = Vec::new();
        write_varint_field(1, u64::from(APP), &mut body);
        let request = request_frame("Cloud.GetAppFileChangelist#1", 101, &body);
        assert!(matches!(send(&request), SendRewrite::Replace(_)));

        let mut resp_body = Vec::new();
        write_varint_field(1, 9, &mut resp_body);
        for (leaf, index) in [("a.dat", 0u64), ("b.dat", 1), ("c.dat", 2), ("d.dat", 0)] {
            let mut entry = Vec::new();
            write_bytes_field(1, leaf.as_bytes(), &mut entry);
            write_varint_field(4, 123, &mut entry);
            write_varint_field(7, index, &mut entry);
            write_bytes_field(2, &entry, &mut resp_body);
        }
        write_bytes_field(4, b"fsl/321/%GameInstall%/", &mut resp_body);
        write_bytes_field(4, b"fsl/321/%GameInstall%/sub/", &mut resp_body);
        write_bytes_field(4, b"fsl/999/%GameInstall%/", &mut resp_body);

        let mut header = Vec::new();
        write_varint_field(3, 760, &mut header);
        header.extend_from_slice(&build_service_response_header(
            Some(101),
            1,
            "Cloud.GetAppFileChangelist#1",
        ));
        let response =
            build_proto_frame(EMSG_SERVICE_METHOD_RESPONSE, &header, &resp_body).unwrap();
        let rewritten = handle_recv_frame(&response).expect("response rewritten");
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(find_varint_field(frame.header, 3), Some(u64::from(APP)));
        assert_eq!(find_varint_field(frame.body, 1), Some(9));

        let mut prefixes: Vec<String> = Vec::new();
        let mut entries: Vec<(String, u64)> = Vec::new();
        let mut cursor = 0;
        while cursor < frame.body.len() {
            let field = parse_field(frame.body, &mut cursor).unwrap();
            if field.number == 4 {
                if let WireValue::Bytes(value) = field.value {
                    prefixes.push(String::from_utf8(value.to_vec()).unwrap());
                }
            } else if field.number == 2 {
                if let WireValue::Bytes(entry) = field.value {
                    let leaf = find_bytes_field(entry, 1).unwrap();
                    let index = find_varint_field(entry, 7).unwrap();
                    entries.push((String::from_utf8(leaf.to_vec()).unwrap(), index));
                }
            }
        }
        assert_eq!(prefixes, ["%GameInstall%/", "%GameInstall%/sub/"]);
        assert_eq!(
            entries,
            [
                ("a.dat".to_string(), 0),
                ("b.dat".to_string(), 1),
                ("d.dat".to_string(), 0)
            ]
        );
        assert_eq!(find_fixed64_field(frame.header, 11), Some(101));
    }

    #[test]
    fn download_response_restores_app_id() {
        let _guard = TestGuard::new();
        let mut body = Vec::new();
        write_varint_field(1, u64::from(APP), &mut body);
        write_bytes_field(2, b"%GameInstall%/save.dat", &mut body);
        let request = request_frame("Cloud.ClientFileDownload#1", 111, &body);
        let SendRewrite::Replace(rewritten) = send(&request) else {
            panic!("expected rewrite");
        };
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(
            find_bytes_field(frame.body, 2),
            Some(b"fsl/321/%GameInstall%/save.dat".as_slice())
        );

        let mut resp_body = Vec::new();
        write_varint_field(1, 760, &mut resp_body);
        write_varint_field(2, 64, &mut resp_body);
        write_bytes_field(8, b"/download/760", &mut resp_body);
        let response = response_frame("Cloud.ClientFileDownload#1", 111, 1, &resp_body);
        let rewritten = handle_recv_frame(&response).expect("response rewritten");
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(find_varint_field(frame.body, 1), Some(u64::from(APP)));
        assert_eq!(find_varint_field(frame.body, 2), Some(64));
        assert_eq!(
            find_bytes_field(frame.body, 8),
            Some(b"/download/760".as_slice())
        );
        // 已消费的 job 不再命中.
        assert!(handle_recv_frame(&response).is_none());
    }

    #[test]
    fn error_response_and_method_mismatch_pass_through() {
        let _guard = TestGuard::new();
        let mut body = Vec::new();
        write_varint_field(1, u64::from(APP), &mut body);
        let request = request_frame("Cloud.GetAppFileChangelist#1", 121, &body);
        assert!(matches!(send(&request), SendRewrite::Replace(_)));

        let error = response_frame("Cloud.GetAppFileChangelist#1", 121, 2, &[]);
        assert!(handle_recv_frame(&error).is_none());

        let request = request_frame("Cloud.GetAppFileChangelist#1", 122, &body);
        assert!(matches!(send(&request), SendRewrite::Replace(_)));
        let mismatch = response_frame("Cloud.ClientDeleteFile#1", 122, 1, &[]);
        assert!(handle_recv_frame(&mismatch).is_none());
    }

    #[test]
    fn notification_methods_rewrite_without_job_id() {
        let _guard = TestGuard::new();
        for method in [
            "Cloud.SignalAppExitSyncDone#1",
            "Cloud.ClientConflictResolution#1",
            "Cloud.CompleteAppUploadBatch#1",
        ] {
            let mut body = Vec::new();
            write_varint_field(1, u64::from(APP), &mut body);
            write_varint_field(2, 7, &mut body);
            let mut header = Vec::new();
            write_fixed64_field(1, 76561198028121353, &mut header);
            write_varint_field(3, u64::from(APP), &mut header);
            write_bytes_field(12, method.as_bytes(), &mut header);
            let packet = build_proto_frame(EMSG_SERVICE_METHOD_REQUEST, &header, &body).unwrap();

            let SendRewrite::Replace(rewritten) = send(&packet) else {
                panic!("expected rewrite for {method}");
            };
            let frame = unpack_proto_frame(&rewritten).unwrap();
            assert_eq!(find_varint_field(frame.body, 1), Some(760), "{method}");
            assert_eq!(find_varint_field(frame.body, 2), Some(7), "{method}");
            assert_eq!(find_varint_field(frame.header, 3), Some(760), "{method}");
            assert!(
                lock().pending.is_empty(),
                "notification must not leave pending job: {method}"
            );
        }
    }

    #[test]
    fn rpc_method_without_job_id_passes_through() {
        let _guard = TestGuard::new();
        let mut body = Vec::new();
        write_varint_field(1, u64::from(APP), &mut body);
        let mut header = Vec::new();
        write_bytes_field(12, b"Cloud.GetAppFileChangelist#1", &mut header);
        let packet = build_proto_frame(EMSG_SERVICE_METHOD_REQUEST, &header, &body).unwrap();
        assert!(matches!(send(&packet), SendRewrite::Passthrough));
    }
}
