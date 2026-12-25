//! IPC 消息解析: 从 pRead 字节流提取 command / interfaceID / funcHash,
//! 解析请求体, 提供响应改写入口.
//!
//! wire 格式 (OST steamd):
//!   IPCRequest:        u8 command (1=InterfaceCall, 9=Handshake)
//!   IPCInterfaceCall:  u8 interfaceID, u32 hSteamUser, u32 funcHash,
//!                      <body>, u32 fencepost
//! 响应:                u8 result (0x0B=OK), <body>

use crate::ipc::ipc_buffer::{ReadView, WriteView};
use crate::ipc::ipc_table::{self, IpcMethodKind, INTERFACE_CLIENT_USER};

pub const COMMAND_INTERFACE_CALL: u8 = 1;
/// 流销毁 (EIPCCommand::Destroy); 用于清理 pipe 绑定.
pub const COMMAND_DESTROY: u8 = 5;
pub const COMMAND_HANDSHAKE: u8 = 9;
pub const RESULT_OK: u8 = 0x0B;

/// 解析出的 IPC 请求头.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpcRequestHeader {
    pub command: u8,
    /// InterfaceCall 时才有意义.
    pub interface: u8,
    pub h_steam_user: u32,
    pub func_hash: u32,
}

/// GetAppOwnershipTicketExtendedData 请求体.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnershipTicketRequest {
    pub app_id: u32,
    pub cb_max_ticket: i32,
}

/// 解析请求头. 从 pRead 的当前偏移读.
pub fn parse_request_header(view: &mut ReadView<'_>) -> Option<IpcRequestHeader> {
    let command = view.read_u8()?;
    if command != COMMAND_INTERFACE_CALL {
        // 非 InterfaceCall (Handshake/Heartbeat 等) 不处理, 返回 command 供调用方判断.
        return Some(IpcRequestHeader {
            command,
            interface: 0,
            h_steam_user: 0,
            func_hash: 0,
        });
    }
    let interface = view.read_u8()?;
    let h_steam_user = view.read_u32()?;
    let func_hash = view.read_u32()?;
    Some(IpcRequestHeader {
        command,
        interface,
        h_steam_user,
        func_hash,
    })
}

/// 解析 GetAppOwnershipTicketExtendedData 请求体 (unAppID + cbMaxTicket).
pub fn parse_ownership_ticket_request(view: &mut ReadView<'_>) -> Option<OwnershipTicketRequest> {
    let app_id = view.read_u32()?;
    let cb_max_ticket = view.read_i32()?;
    Some(OwnershipTicketRequest {
        app_id,
        cb_max_ticket,
    })
}

/// record 模式请求摘要: 只输出长度与协议头字段, 不输出票字节.
pub fn summarize_record_request(bytes: &[u8]) -> String {
    let mut line = format!("record_req len={}", bytes.len());
    let Some(&command) = bytes.first() else {
        return line;
    };
    line.push_str(&format!(" cmd={command}"));
    if command != COMMAND_INTERFACE_CALL || bytes.len() < 10 {
        return line;
    }
    let interface = bytes[1];
    let Some(func_hash) = le_u32(bytes, 6) else {
        return line;
    };
    line.push_str(&format!(" iface={interface} func=0x{func_hash:08x}"));
    if interface == INTERFACE_CLIENT_USER
        && ipc_table::find_known_method(interface, func_hash)
            .is_some_and(|m| m.kind == IpcMethodKind::GetAppOwnershipTicket)
    {
        if let (Some(app_id), Some(cb_max)) = (le_u32(bytes, 10), le_i32(bytes, 14)) {
            line.push_str(&format!(" app={app_id} cbmax={cb_max}"));
        }
    }
    line
}

/// record 模式响应摘要: 只输出长度/结果/尾部偏移候选, 不输出票字节.
///
/// `ret_cand` 取偏移 1 的 u32; `cap_hint` = `len - 21` (result 1 + ret 4 +
/// pTicket 定长 + 尾部 16); `tail_off` 取末尾 16 字节四个 u32.
/// 真机空票响应的 `cap_hint` 应等于请求的 cbMaxTicket.
pub fn summarize_record_response(bytes: &[u8]) -> String {
    let mut line = format!("record_resp len={}", bytes.len());
    let Some(&result) = bytes.first() else {
        return line;
    };
    line.push_str(&format!(" result=0x{result:02x}"));
    let Some(ret) = le_u32(bytes, 1) else {
        return line;
    };
    line.push_str(&format!(" ret_cand={ret}"));
    if bytes.len() >= 21 {
        let tail = bytes.len() - 16;
        let app_off = le_u32(bytes, tail).unwrap_or(0);
        let steam_off = le_u32(bytes, tail + 4).unwrap_or(0);
        let sig_off = le_u32(bytes, tail + 8).unwrap_or(0);
        let sig_size = le_u32(bytes, tail + 12).unwrap_or(0);
        line.push_str(&format!(
            " cap_hint={} tail_off=app:{app_off},steam:{steam_off},sig:{sig_off},sigsize:{sig_size}",
            bytes.len() - 21
        ));
    }
    line
}

/// EncryptedAppTicketResponse_t::k_iCallback (ISteamUser base 100 + 54).
pub const ENCRYPTED_APP_TICKET_RESPONSE_CALLBACK: u32 = 154;
/// EResult 成功值.
pub const ERESULT_OK: u32 = 1;
/// GetEncryptedAppTicket 响应头长度 (result + returnValue + pcbTicket).
pub const ETICKET_RESPONSE_HEADER_LEN: usize = 6;
/// 单张加密票上限, 与 capture 侧一致.
pub const MAX_ETICKET_BYTES: usize = 4096;

/// GetAPICallResult 请求体.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApiCallResultRequest {
    pub api_call: u64,
    pub callback_capacity: u32,
    pub callback_id: u32,
}

/// 解析 GetAPICallResult 请求体 (hSteamAPICall u64 + cubCallback u32 + iCallbackExpected u32).
pub fn parse_api_call_result_request(view: &mut ReadView<'_>) -> Option<ApiCallResultRequest> {
    let api_call = view.read_u64()?;
    let callback_capacity = view.read_u32()?;
    let callback_id = view.read_u32()?;
    Some(ApiCallResultRequest {
        api_call,
        callback_capacity,
        callback_id,
    })
}

/// 解析 GetAppID 响应里的 returnValue (AppId_t).
///
/// 响应布局: result u8 + returnValue u32.
pub fn parse_get_app_id_response(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 5 || bytes[0] != RESULT_OK {
        return None;
    }
    le_u32(bytes, 1)
}

/// 把 GetAppID 响应的 returnValue 改写为指定 AppID.
pub fn apply_get_app_id_response(response: &mut [u8], app_id: u32) -> bool {
    if response.len() < 5 || response[0] != RESULT_OK {
        return false;
    }
    response[1..5].copy_from_slice(&app_id.to_le_bytes());
    true
}

/// 解析 RequestEncryptedAppTicket 响应里的 hAsyncCall (result u8 + returnValue u64).
pub fn parse_request_encrypted_ticket_response(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < 9 || bytes[0] != RESULT_OK {
        return None;
    }
    let call = u64::from_le_bytes(bytes[1..9].try_into().ok()?);
    (call != 0).then_some(call)
}

/// 把 GetAPICallResult 响应改写成 EncryptedAppTicketResponse_t (EResultOK).
///
/// 响应布局: result u8 + returnValue u8 + pCallback[cubCallback] + pbFailed u8.
pub fn apply_api_call_result_ok(response: &mut [u8], callback_capacity: usize) -> bool {
    const MIN_CALLBACK_BYTES: usize = 4;
    let Some(need) = 3usize.checked_add(callback_capacity) else {
        return false;
    };
    if callback_capacity < MIN_CALLBACK_BYTES || response.len() < need {
        return false;
    }
    response[1] = 1;
    response[2..2 + callback_capacity].fill(0);
    response[2..6].copy_from_slice(&ERESULT_OK.to_le_bytes());
    response[2 + callback_capacity] = 0;
    true
}

/// 把缓存的 ETicket 写进 GetEncryptedAppTicket 响应布局.
///
/// 响应布局: result u8 + returnValue u8 + pcbTicket u32 + pTicket[pcbTicket].
pub fn apply_encrypted_ticket_replay(response: &mut [u8], ticket: &[u8]) -> bool {
    if ticket.is_empty() || ticket.len() > MAX_ETICKET_BYTES {
        return false;
    }
    let Some(need) = ETICKET_RESPONSE_HEADER_LEN.checked_add(ticket.len()) else {
        return false;
    };
    if response.len() < need {
        return false;
    }
    let Ok(size) = u32::try_from(ticket.len()) else {
        return false;
    };
    response[1] = 1;
    response[2..6].copy_from_slice(&size.to_le_bytes());
    response[6..6 + ticket.len()].copy_from_slice(ticket);
    true
}

/// 解析 GetEncryptedAppTicket 响应里的原生加密票.
///
/// 响应布局: result u8 + returnValue bool u8 + pcbTicket u32 + pTicket[pcbTicket].
/// 返回原生签发的票字节; 空票/超长/越界返回 None.
pub fn parse_encrypted_ticket_response(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() < 6 || bytes[0] != RESULT_OK || bytes[1] == 0 {
        return None;
    }
    let size = le_u32(bytes, 2)? as usize;
    const MAX_ETICKET_BYTES: usize = 4096;
    if size == 0 || size > MAX_ETICKET_BYTES {
        return None;
    }
    let end = 6usize.checked_add(size)?;
    bytes.get(6..end)
}

fn le_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

fn le_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    le_u32(bytes, offset).map(|v| v as i32)
}

/// 响应改写结果.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseRewrite {
    /// 未命中或降级, 不改.
    Passthrough,
    /// 已改写所有权票响应.
    RewrittenTicket {
        /// 写入的票字节数.
        ticket_len: usize,
        /// 票在响应体里的起始偏移 (相对响应体起).
        ticket_offset: usize,
    },
}

/// 把 forge 好的票写进所有权票响应.
///
/// 真机 record 实测 (1903340, cbMaxTicket=1024):
///   resp len = 1 (result) + 4 (returnValue) + cbMaxTicket (pTicket 定长) + 16 (4 个偏移)
///   即 1 + 4 + 1024 + 16 = 1045.
/// 所以 pTicket 在 body 偏移 4 处占 `cb_max_ticket` 字节, 四个偏移字段在
/// `body_offset + 4 + cb_max_ticket` 的固定尾部, 不是紧跟实际票长.
///
/// `return_value` 是方法返回值 (OST totalSize), forge 票为 `bytes.len() - 4`.
/// 只改已分配字节, 不增长 buffer.
#[allow(clippy::too_many_arguments)]
pub fn write_ownership_ticket_response(
    view: &mut WriteView,
    body_offset: usize,
    cb_max_ticket: usize,
    return_value: u32,
    ticket: &[u8],
    app_id_offset: u32,
    steam_id_offset: u32,
    signature_offset: u32,
    signature_size: u32,
) -> ResponseRewrite {
    if ticket.len() > cb_max_ticket {
        return ResponseRewrite::Passthrough;
    }
    let ticket_offset = body_offset + 4;
    let tail = ticket_offset + cb_max_ticket;
    if tail + 16 > view.buffer_end() {
        return ResponseRewrite::Passthrough;
    }
    if !view.patch_u32(body_offset, return_value) {
        return ResponseRewrite::Passthrough;
    }
    if !ticket.is_empty() && !view.patch_bytes(ticket_offset, ticket) {
        return ResponseRewrite::Passthrough;
    }
    if !view.patch_u32(tail, app_id_offset) {
        return ResponseRewrite::Passthrough;
    }
    if !view.patch_u32(tail + 4, steam_id_offset) {
        return ResponseRewrite::Passthrough;
    }
    if !view.patch_u32(tail + 8, signature_offset) {
        return ResponseRewrite::Passthrough;
    }
    if !view.patch_u32(tail + 12, signature_size) {
        return ResponseRewrite::Passthrough;
    }
    ResponseRewrite::RewrittenTicket {
        ticket_len: ticket.len(),
        ticket_offset,
    }
}

impl WriteView {
    /// 在偏移处原地写字节块 (不推进 put).
    pub fn patch_bytes(&self, offset: usize, bytes: &[u8]) -> bool {
        if self.buffer_end().saturating_sub(offset) < bytes.len() {
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data_ptr().add(offset), bytes.len());
        }
        true
    }

    /// 数据区指针 (供 patch 用).
    pub fn data_ptr(&self) -> *mut u8 {
        unsafe { self.raw_data() }
    }

    /// buffer 数据区总长.
    pub fn buffer_end(&self) -> usize {
        unsafe { self.raw_end() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::ipc_buffer::ipc_buffer_test_helpers::FakeBuffer;

    #[test]
    fn api_call_result_request_parses_fields() {
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        bytes[8..12].copy_from_slice(&16u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&154u32.to_le_bytes());
        let mut fake = FakeBuffer::new(16);
        fake.write_bytes_at(0, &bytes);
        let mut view = unsafe { ReadView::from_buffer(fake.base(), 16) }.unwrap();
        let req = parse_api_call_result_request(&mut view).unwrap();
        assert_eq!(req.api_call, 0x1122_3344_5566_7788);
        assert_eq!(req.callback_capacity, 16);
        assert_eq!(req.callback_id, 154);
    }

    #[test]
    fn request_encrypted_ticket_response_parses_call() {
        let mut bytes = vec![RESULT_OK];
        bytes.extend_from_slice(&0xABCDu64.to_le_bytes());
        assert_eq!(
            parse_request_encrypted_ticket_response(&bytes),
            Some(0xABCD)
        );
        bytes[0] = 0x0C;
        assert_eq!(parse_request_encrypted_ticket_response(&bytes), None);
        assert_eq!(parse_request_encrypted_ticket_response(&bytes[..8]), None);
    }

    #[test]
    fn get_app_id_response_roundtrip() {
        let mut bytes = vec![RESULT_OK, 0, 0, 0, 0];
        bytes[1..5].copy_from_slice(&480u32.to_le_bytes());
        assert_eq!(parse_get_app_id_response(&bytes), Some(480));
        assert!(apply_get_app_id_response(&mut bytes, 1_903_340));
        assert_eq!(parse_get_app_id_response(&bytes), Some(1_903_340));
        assert_eq!(parse_get_app_id_response(&bytes[..4]), None);
        let mut failed = vec![0x0C, 0, 0, 0, 0];
        assert_eq!(parse_get_app_id_response(&failed), None);
        assert!(!apply_get_app_id_response(&mut failed, 1));
    }

    #[test]
    fn api_call_result_ok_rewrites_callback_fields() {
        let mut response = vec![0u8; 3 + 8];
        response[0] = RESULT_OK;
        assert!(apply_api_call_result_ok(&mut response, 8));
        assert_eq!(response[1], 1);
        assert_eq!(&response[2..6], &ERESULT_OK.to_le_bytes());
        assert_eq!(&response[6..10], &[0u8; 4]);
        assert_eq!(response[10], 0);
        assert!(!apply_api_call_result_ok(&mut response, 3));
        assert!(!apply_api_call_result_ok(&mut response[..10], 8));
    }

    #[test]
    fn encrypted_ticket_replay_writes_header_and_bytes() {
        let ticket = vec![0x5Au8; 32];
        let mut response = vec![0u8; ETICKET_RESPONSE_HEADER_LEN + ticket.len()];
        response[0] = RESULT_OK;
        assert!(apply_encrypted_ticket_replay(&mut response, &ticket));
        assert_eq!(response[1], 1);
        assert_eq!(&response[2..6], &32u32.to_le_bytes());
        assert_eq!(&response[6..], ticket.as_slice());
        assert!(!apply_encrypted_ticket_replay(&mut response[..6], &ticket));
        assert!(!apply_encrypted_ticket_replay(&mut response, &[]));
    }

    #[test]
    fn encrypted_ticket_response_is_extracted() {
        let mut bytes = vec![RESULT_OK, 1];
        bytes.extend_from_slice(&5u32.to_le_bytes());
        bytes.extend_from_slice(b"tick!");
        bytes.extend_from_slice(&[0xEE; 8]);
        assert_eq!(parse_encrypted_ticket_response(&bytes), Some(&b"tick!"[..]));
    }

    #[test]
    fn encrypted_ticket_response_rejects_bad_input() {
        assert!(parse_encrypted_ticket_response(&[]).is_none());
        assert!(parse_encrypted_ticket_response(&[RESULT_OK, 1, 5, 0, 0, 0]).is_none());
        assert!(parse_encrypted_ticket_response(&[0x0C, 1, 1, 0, 0, 0, 0xAA]).is_none());
        assert!(parse_encrypted_ticket_response(&[RESULT_OK, 0, 1, 0, 0, 0, 0xAA]).is_none());
        let mut too_large = vec![RESULT_OK, 1];
        too_large.extend_from_slice(&4097u32.to_le_bytes());
        too_large.extend_from_slice(&[0; 4097]);
        assert!(parse_encrypted_ticket_response(&too_large).is_none());
    }

    #[test]
    fn parse_request_header_extracts_interface_call() {
        let mut buf = FakeBuffer::new(64);
        buf.write_bytes_at(0, &[COMMAND_INTERFACE_CALL, 1]);
        buf.write_bytes_at(2, &0xAABBCCDDu32.to_le_bytes());
        buf.write_bytes_at(6, &0x11223344u32.to_le_bytes());

        let base = buf.base();
        let mut view = unsafe { ReadView::from_buffer(base, 64) }.unwrap();
        let header = parse_request_header(&mut view).unwrap();
        assert_eq!(header.command, COMMAND_INTERFACE_CALL);
        assert_eq!(header.interface, 1);
        assert_eq!(header.h_steam_user, 0xAABBCCDD);
        assert_eq!(header.func_hash, 0x11223344);
        assert_eq!(view.get(), 10);
    }

    #[test]
    fn parse_request_header_handshake_is_flagged() {
        let mut buf = FakeBuffer::new(64);
        buf.write_bytes_at(0, &[COMMAND_HANDSHAKE]);
        let base = buf.base();
        let mut view = unsafe { ReadView::from_buffer(base, 64) }.unwrap();
        let header = parse_request_header(&mut view).unwrap();
        assert_eq!(header.command, COMMAND_HANDSHAKE);
        assert_eq!(header.interface, 0);
    }

    #[test]
    fn parse_ownership_ticket_request_reads_app_and_max() {
        let mut buf = FakeBuffer::new(64);
        buf.write_bytes_at(0, &1903340u32.to_le_bytes());
        buf.write_bytes_at(4, &(-1i32).to_le_bytes());
        let base = buf.base();
        let mut view = unsafe { ReadView::from_buffer(base, 64) }.unwrap();
        let req = parse_ownership_ticket_request(&mut view).unwrap();
        assert_eq!(req.app_id, 1903340);
        assert_eq!(req.cb_max_ticket, -1);
    }

    #[test]
    fn truncated_header_returns_none() {
        // buffer 只给 3 字节: command + interface + 1 字节, 读 u32 必越界.
        let mut buf = FakeBuffer::new(3);
        buf.write_bytes_at(0, &[COMMAND_INTERFACE_CALL, 1, 0xFF]);
        let base = buf.base();
        let mut view = unsafe { ReadView::from_buffer(base, 3) }.unwrap();
        assert!(parse_request_header(&mut view).is_none());
    }

    #[test]
    fn write_ownership_ticket_response_patches_fields() {
        // 真机布局: result(1) + ret(4) + pTicket(cbMax=64) + 4 个偏移(16).
        let mut buf = FakeBuffer::new(128);
        let base = buf.base();
        let mut view = unsafe { WriteView::from_buffer(base, 128) }.unwrap();
        let ticket = [0xAAu8; 40];
        let result = write_ownership_ticket_response(
            &mut view,
            0,  // body 从偏移 0 起
            64, // cbMaxTicket
            44, // returnValue = totalSize (forge 语义 = bytes.len() - 4)
            &ticket,
            16,      // app_id_offset
            8,       // steam_id_offset
            16 + 40, // signature_offset
            128,     // signature_size
        );
        match result {
            ResponseRewrite::RewrittenTicket {
                ticket_len,
                ticket_offset,
            } => {
                assert_eq!(ticket_len, 40);
                assert_eq!(ticket_offset, 4);
            }
            ResponseRewrite::Passthrough => panic!("expected rewritten"),
        }
        assert_eq!(buf.read_u32_at(0), 44);
        // ticket 区从偏移 4 起只写前 40 字节; 固定尾部偏移在 4 + cbMax.
        assert_eq!(buf.read_u32_at(4), 0xAAAA_AAAA);
        assert_eq!(buf.read_u32_at(4 + 40), 0);
        assert_eq!(buf.read_u32_at(4 + 64), 16);
        assert_eq!(buf.read_u32_at(4 + 64 + 4), 8);
        assert_eq!(buf.read_u32_at(4 + 64 + 8), 16 + 40);
        assert_eq!(buf.read_u32_at(4 + 64 + 12), 128);
        // 票长超过 cbMaxTicket 拒绝.
        let big = [0u8; 65];
        assert_eq!(
            write_ownership_ticket_response(&mut view, 0, 64, 1, &big, 1, 2, 3, 4),
            ResponseRewrite::Passthrough
        );
    }

    #[test]
    fn summarize_record_request_reports_ownership_fields() {
        let mut bytes = vec![COMMAND_INTERFACE_CALL, INTERFACE_CLIENT_USER];
        bytes.extend_from_slice(&0x11223344u32.to_le_bytes());
        bytes.extend_from_slice(
            &ipc_table::M_GET_APP_OWNERSHIP_TICKET
                .func_hash
                .to_le_bytes(),
        );
        bytes.extend_from_slice(&1903340u32.to_le_bytes());
        bytes.extend_from_slice(&(-1i32).to_le_bytes());
        let line = summarize_record_request(&bytes);
        assert!(line.contains("len=18"));
        assert!(line.contains("iface=1"));
        assert!(line.contains("app=1903340"));
        assert!(line.contains("cbmax=-1"));
    }

    #[test]
    fn summarize_record_request_recognizes_new_stable_ticket_hash() {
        let mut bytes = vec![COMMAND_INTERFACE_CALL, INTERFACE_CLIENT_USER];
        bytes.extend_from_slice(&0x11223344u32.to_le_bytes());
        bytes.extend_from_slice(&0xC7E71244u32.to_le_bytes());
        bytes.extend_from_slice(&1903340u32.to_le_bytes());
        bytes.extend_from_slice(&(-1i32).to_le_bytes());
        let line = summarize_record_request(&bytes);
        assert!(line.contains("app=1903340"));
        assert!(line.contains("cbmax=-1"));
    }

    #[test]
    fn summarize_record_response_masks_ticket_bytes() {
        let ticket = vec![0xAAu8; 32];
        let mut bytes = vec![0x0Bu8];
        bytes.extend_from_slice(&(ticket.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&ticket);
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&8u32.to_le_bytes());
        bytes.extend_from_slice(&36u32.to_le_bytes());
        bytes.extend_from_slice(&128u32.to_le_bytes());

        let line = summarize_record_response(&bytes);
        assert!(line.contains("len=53"));
        assert!(line.contains("ret_cand=32"));
        assert!(line.contains("cap_hint=32"));
        // 票体全是 0xAA, 摘要里不能出现其 hex.
        assert!(!line.to_ascii_lowercase().contains("aaaa"));
        assert!(summarize_record_response(&[]).contains("len=0"));
        assert!(summarize_record_response(&[0x0B]).contains("len=1"));
    }

    #[test]
    fn empty_ticket_response_summary_matches_real_layout() {
        // 真机空票响应: len = 1 + 4 + cbMax(64) + 16, result=0x0b, 其余全 0.
        let mut bytes = vec![0u8; 1 + 4 + 64 + 16];
        bytes[0] = RESULT_OK;
        let line = summarize_record_response(&bytes);
        assert!(line.contains("len=85"));
        assert!(line.contains("result=0x0b"));
        assert!(line.contains("ret_cand=0"));
        assert!(line.contains("cap_hint=64"));
        assert!(line.contains("tail_off=app:0,steam:0,sig:0,sigsize:0"));
    }
}
