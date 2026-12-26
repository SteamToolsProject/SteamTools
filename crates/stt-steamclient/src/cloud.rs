//! 云存档: 内置本地仓库与 Steam 760 云存储两个后端.
//!
//! 本地仓库本地应答 Cloud.* 请求并走回环 HTTP 传文件; steam760 把请求
//! 改写为 AppID 760 并经 Steam 现有连接转发, 响应按 jobid 回写.

pub mod native;
pub mod steam760;

mod http;
mod sha1;
mod store;

use std::path::Path;

use stt_core::AppId;

use crate::net_consumers::SendRewrite;
use crate::proto::{
    build_proto_frame, build_service_response_header, find_bytes_field, find_varint_field,
    parse_service_header, unpack_proto_frame, BINARY_OPCODE, EMSG_SERVICE_METHOD_REQUEST,
    EMSG_SERVICE_METHOD_RESPONSE,
};

const MAX_APPS: usize = 4096;

pub(crate) fn emit_log(line: &str) {
    crate::ipc::hooks::emit_log(line);
}

/// 按配置启用/停用后端; 重复调用幂等.
///
/// `steam760` (含旧值 `external`) 走 760 转发; 其余 (含旧值 `native`) 走本地仓库.
pub fn configure_cloud(enabled: bool, mode: &str, root: &str, steam_root: &Path) {
    let steam760 = wants_steam760(mode);
    native::configure(enabled && !steam760, root, steam_root);
    steam760::configure(enabled && steam760);
}

fn wants_steam760(mode: &str) -> bool {
    let mode = mode.trim();
    mode.eq_ignore_ascii_case("steam760") || mode.eq_ignore_ascii_case("external")
}

/// 同步重定向 app 集合; 返回生效条数.
pub fn sync_cloud_apps(app_ids: impl IntoIterator<Item = AppId>) -> usize {
    let mut apps: Vec<AppId> = app_ids.into_iter().filter(|&id| id != 0).collect();
    apps.sort_unstable();
    apps.dedup();
    apps.truncate(MAX_APPS);
    native::set_apps(&apps);
    steam760::set_apps(&apps);
    apps.len()
}

pub fn is_cloud_active() -> bool {
    native::is_active() || steam760::is_active()
}

pub fn set_cloud_account_id(account_id: u32) {
    native::set_account_id(account_id);
}

fn extract_cloud_app_id(job_name: &str, body: &[u8]) -> AppId {
    let field = if job_name == "Cloud.ClientCommitFileUpload#1" {
        2
    } else {
        1
    };
    find_varint_field(body, field)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(0)
}

/// 处理出站 151 Cloud.* 服务调用; 本地仓库本地应答, steam760 改写转发.
pub(crate) fn handle_send_frame(opcode: u32, packet: &[u8]) -> SendRewrite {
    if opcode != BINARY_OPCODE {
        return SendRewrite::Passthrough;
    }
    let Some(frame) = unpack_proto_frame(packet) else {
        return SendRewrite::Passthrough;
    };
    if frame.emsg != EMSG_SERVICE_METHOD_REQUEST {
        return SendRewrite::Passthrough;
    }
    let Some(job) = find_bytes_field(frame.header, 12) else {
        return SendRewrite::Passthrough;
    };
    let Ok(job_name) = std::str::from_utf8(job) else {
        return SendRewrite::Passthrough;
    };
    if !job_name.starts_with("Cloud.") {
        return SendRewrite::Passthrough;
    }
    if steam760::is_active() {
        return steam760::handle_send_frame(frame);
    }
    if job_name == "Cloud.SignalAppExitSyncDone#1" || job_name == "Cloud.ClientConflictResolution#1"
    {
        return SendRewrite::Passthrough;
    }
    if !native::is_active() {
        return SendRewrite::Passthrough;
    }
    let Some(hdr) = parse_service_header(frame.header) else {
        return SendRewrite::Passthrough;
    };
    let account_id = match hdr.steam_id {
        Some(steam_id) if steam_id != 0 => {
            let account_id = (steam_id & 0xFFFF_FFFF) as u32;
            native::set_account_id(account_id);
            account_id
        }
        _ => 0,
    };
    let app_id = extract_cloud_app_id(job_name, frame.body);
    if app_id == 0 || !native::is_app(app_id) {
        return SendRewrite::Passthrough;
    }
    let (resp_body, eresult) = match native::handle_rpc(job_name, app_id, account_id, frame.body) {
        Some(result) => result,
        None => return SendRewrite::Passthrough,
    };
    let resp_hdr = build_service_response_header(hdr.job_id_source, eresult, job_name);
    let Some(response) = build_proto_frame(EMSG_SERVICE_METHOD_RESPONSE, &resp_hdr, &resp_body)
    else {
        emit_log(&format!(
            "cloud_rpc_too_large method={job_name} app={app_id} bytes={}",
            resp_body.len()
        ));
        return SendRewrite::Passthrough;
    };
    if !crate::net_queue::enqueue(response, Some("cloud_rpc_delivered")) {
        return SendRewrite::Passthrough;
    }
    emit_log(&format!(
        "cloud_rpc_handled method={job_name} app={app_id} eresult={eresult}"
    ));
    SendRewrite::Suppress
}

/// 入站 Cloud.* 响应改写 (steam760 回写); 未命中返回 None.
pub(crate) fn handle_recv_frame(packet: &[u8]) -> Option<Vec<u8>> {
    steam760::handle_recv_frame(packet)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{write_bytes_field, write_fixed64_field, write_varint_field};

    fn cloud_request(job_name: &str, app_id: u32, job_source: u64) -> Vec<u8> {
        let mut header = Vec::new();
        write_fixed64_field(1, 76561198028121353, &mut header);
        write_fixed64_field(10, job_source, &mut header);
        write_bytes_field(12, job_name.as_bytes(), &mut header);
        let mut body = Vec::new();
        write_varint_field(1, u64::from(app_id), &mut body);
        build_proto_frame(EMSG_SERVICE_METHOD_REQUEST, &header, &body).unwrap()
    }

    #[test]
    fn extracts_app_id_with_commit_upload_exception() {
        let mut body = Vec::new();
        write_varint_field(1, 11, &mut body);
        write_varint_field(2, 22, &mut body);
        assert_eq!(extract_cloud_app_id("Cloud.GetQuota#1", &body), 11);
        assert_eq!(
            extract_cloud_app_id("Cloud.ClientCommitFileUpload#1", &body),
            22
        );
    }

    #[test]
    fn inactive_cloud_passes_through() {
        crate::net_queue::clear();
        let packet = cloud_request("Cloud.GetQuota#1", 42, 7);
        assert!(matches!(
            handle_send_frame(BINARY_OPCODE, &packet),
            SendRewrite::Passthrough
        ));
        assert!(crate::net_queue::drain().is_empty());
    }

    #[test]
    fn non_cloud_job_passes_through() {
        let packet = cloud_request("Player.GetUserStats#1", 42, 7);
        assert!(matches!(
            handle_send_frame(BINARY_OPCODE, &packet),
            SendRewrite::Passthrough
        ));
    }

    #[test]
    fn local_mode_passes_exit_sync_and_conflict_resolution_through() {
        let root = tempfile::tempdir().unwrap();
        configure_cloud(true, "local", "", root.path());
        assert_eq!(sync_cloud_apps([42]), 1);
        for job in [
            "Cloud.SignalAppExitSyncDone#1",
            "Cloud.ClientConflictResolution#1",
        ] {
            let packet = cloud_request(job, 42, 7);
            assert!(matches!(
                handle_send_frame(BINARY_OPCODE, &packet),
                SendRewrite::Passthrough
            ));
        }
        configure_cloud(false, "local", "", root.path());
    }

    #[test]
    fn configure_disabled_is_noop() {
        configure_cloud(false, "local", "", Path::new("C:/steam"));
        assert!(!is_cloud_active());
        assert_eq!(sync_cloud_apps([42, 42, 0, 7]), 2);
    }

    #[test]
    fn local_mode_answers_changelist_through_dispatcher() {
        let root = tempfile::tempdir().unwrap();
        crate::net_queue::clear();
        configure_cloud(true, "local", "", root.path());
        assert!(is_cloud_active());
        assert_eq!(sync_cloud_apps([321]), 1);

        let mut header = Vec::new();
        write_fixed64_field(1, 76561198028121353, &mut header);
        write_fixed64_field(10, 55, &mut header);
        write_bytes_field(12, b"Cloud.GetAppFileChangelist#1", &mut header);
        let mut body = Vec::new();
        write_varint_field(1, 321, &mut body);
        let packet = build_proto_frame(EMSG_SERVICE_METHOD_REQUEST, &header, &body).unwrap();
        assert!(matches!(
            handle_send_frame(BINARY_OPCODE, &packet),
            SendRewrite::Suppress
        ));

        let drained = crate::net_queue::drain();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].log_tag, Some("cloud_rpc_delivered"));
        let frame = unpack_proto_frame(&drained[0].packet).unwrap();
        assert_eq!(frame.emsg, EMSG_SERVICE_METHOD_RESPONSE);
        let hdr = parse_service_header(frame.header).unwrap();
        assert_eq!(hdr.job_id_target, Some(55));
        assert_eq!(hdr.eresult, Some(1));
        assert_eq!(find_varint_field(frame.body, 1), Some(0));
        assert_eq!(find_varint_field(frame.body, 3), Some(0));

        // 未配置的 app 走透传.
        let mut body = Vec::new();
        write_varint_field(1, 999, &mut body);
        let other = build_proto_frame(EMSG_SERVICE_METHOD_REQUEST, &header, &body).unwrap();
        assert!(matches!(
            handle_send_frame(BINARY_OPCODE, &other),
            SendRewrite::Passthrough
        ));

        configure_cloud(false, "local", "", root.path());
        assert!(!is_cloud_active());
        crate::net_queue::clear();
    }

    #[test]
    fn steam760_mode_rewrites_request_and_recv_response() {
        crate::net_queue::clear();
        configure_cloud(true, "steam760", "", Path::new("C:/steam"));
        assert!(is_cloud_active());
        assert_eq!(sync_cloud_apps([321]), 1);

        let mut header = Vec::new();
        write_fixed64_field(1, 76561198028121353, &mut header);
        write_fixed64_field(10, 66, &mut header);
        write_bytes_field(12, b"Cloud.GetAppFileChangelist#1", &mut header);
        let mut body = Vec::new();
        write_varint_field(1, 321, &mut body);
        write_varint_field(2, 4, &mut body);
        let packet = build_proto_frame(EMSG_SERVICE_METHOD_REQUEST, &header, &body).unwrap();
        let SendRewrite::Replace(rewritten) = handle_send_frame(BINARY_OPCODE, &packet) else {
            panic!("expected steam760 rewrite");
        };
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(find_varint_field(frame.body, 1), Some(760));
        assert_eq!(find_varint_field(frame.body, 2), Some(0));
        assert!(crate::net_queue::drain().is_empty());

        let mut resp_header = Vec::new();
        write_varint_field(3, 760, &mut resp_header);
        resp_header.extend_from_slice(&build_service_response_header(
            Some(66),
            1,
            "Cloud.GetAppFileChangelist#1",
        ));
        let mut resp_body = Vec::new();
        write_varint_field(1, 3, &mut resp_body);
        let response =
            build_proto_frame(EMSG_SERVICE_METHOD_RESPONSE, &resp_header, &resp_body).unwrap();
        let rewritten = handle_recv_frame(&response).expect("steam760 response rewritten");
        let frame = unpack_proto_frame(&rewritten).unwrap();
        assert_eq!(find_varint_field(frame.header, 3), Some(321));

        configure_cloud(false, "steam760", "", Path::new("C:/steam"));
        assert!(!is_cloud_active());
    }

    #[test]
    fn legacy_external_mode_maps_to_steam760() {
        configure_cloud(true, "external", "", Path::new("C:/steam"));
        assert!(steam760::is_active());
        configure_cloud(false, "external", "", Path::new("C:/steam"));
        assert!(!is_cloud_active());
    }
}
