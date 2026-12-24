//! IPC 消息解析: 从 pRead 字节流提取 command / interfaceID / funcHash,
//! 解析请求体, 提供响应改写入口.
//!
//! wire 格式 (OST steamd):
//!   IPCRequest:        u8 command (1=InterfaceCall, 9=Handshake)
//!   IPCInterfaceCall:  u8 interfaceID, u32 hSteamUser, u32 funcHash,
//!                      <body>, u32 fencepost
//! 响应:                u8 result (0x0B=OK), <body>

use crate::ipc::ipc_buffer::{ReadView, WriteView};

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
/// 响应体布局 (OST 语义推得, S3-d 真机取证后定稿):
///   u32 returnValue (totalSize)
///   <pTicket 字节>
///   u32 piAppId, u32 piSteamId, u32 piSignature, u32 pcbSignature
///
/// `body_offset` 是 pWrite 里响应体起始 (result 字节之后). 只改票区与偏移字段,
/// 不动 buffer 总长.
pub fn write_ownership_ticket_response(
    view: &mut WriteView,
    body_offset: usize,
    ticket: &[u8],
    app_id_offset: u32,
    steam_id_offset: u32,
    signature_offset: u32,
    signature_size: u32,
) -> ResponseRewrite {
    let mut cur = body_offset;
    if !view.patch_u32(cur, ticket.len() as u32) {
        return ResponseRewrite::Passthrough;
    }
    cur += 4;
    let ticket_offset = cur;
    if !view.patch_bytes(cur, ticket) {
        return ResponseRewrite::Passthrough;
    }
    cur += ticket.len();
    if !view.patch_u32(cur, app_id_offset) {
        return ResponseRewrite::Passthrough;
    }
    cur += 4;
    if !view.patch_u32(cur, steam_id_offset) {
        return ResponseRewrite::Passthrough;
    }
    cur += 4;
    if !view.patch_u32(cur, signature_offset) {
        return ResponseRewrite::Passthrough;
    }
    cur += 4;
    if !view.patch_u32(cur, signature_size) {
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
        let mut buf = FakeBuffer::new(512);
        let base = buf.base();
        let mut view = unsafe { WriteView::from_buffer(base, 512) }.unwrap();
        let ticket = [0xAAu8; 200];
        let result = write_ownership_ticket_response(
            &mut view,
            0, // body 从偏移 0 起
            &ticket,
            16,       // app_id_offset
            8,        // steam_id_offset
            16 + 200, // signature_offset
            128,      // signature_size
        );
        match result {
            ResponseRewrite::RewrittenTicket {
                ticket_len,
                ticket_offset,
            } => {
                assert_eq!(ticket_len, 200);
                assert_eq!(ticket_offset, 4);
            }
            ResponseRewrite::Passthrough => panic!("expected rewritten"),
        }
        // 校验写入的字节.
        assert_eq!(buf.read_u32_at(0), 200); // returnValue = ticket len
        assert_eq!(buf.read_u32_at(4 + 200), 16); // piAppId
        assert_eq!(buf.read_u32_at(4 + 200 + 4), 8); // piSteamId
        assert_eq!(buf.read_u32_at(4 + 200 + 8), 16 + 200); // piSignature
        assert_eq!(buf.read_u32_at(4 + 200 + 12), 128); // pcbSignature
    }
}
