//! IPC 消息解析: 从 pRead 字节流提取 command / interfaceID / funcHash,
//! 解析请求体, 提供响应改写入口.
//!
//! wire 格式 (OST steamd):
//!   IPCRequest:        u8 command (1=InterfaceCall, 9=Handshake)
//!   IPCInterfaceCall:  u8 interfaceID, u32 hSteamUser, u32 funcHash,
//!                      <body>, u32 fencepost
//! 响应:                u8 result (0x0B=OK), <body>

use crate::ipc::ipc_buffer::{ReadView, WriteView};
use crate::ipc::ipc_table::{INTERFACE_CLIENT_USER, M_GET_APP_OWNERSHIP_TICKET};

pub const COMMAND_INTERFACE_CALL: u8 = 1;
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
    if interface == INTERFACE_CLIENT_USER && func_hash == M_GET_APP_OWNERSHIP_TICKET.func_hash {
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
        bytes.extend_from_slice(&M_GET_APP_OWNERSHIP_TICKET.func_hash.to_le_bytes());
        bytes.extend_from_slice(&1903340u32.to_le_bytes());
        bytes.extend_from_slice(&(-1i32).to_le_bytes());
        let line = summarize_record_request(&bytes);
        assert!(line.contains("len=18"));
        assert!(line.contains("iface=1"));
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
