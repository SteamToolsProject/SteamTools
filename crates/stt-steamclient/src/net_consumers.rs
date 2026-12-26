//! 生态网络 consumer 分发: legacy key / cloud / stats.

use stt_metadata::PatternStore;

/// 出站帧处理结果.
pub(crate) enum SendRewrite {
    Passthrough,
    Replace(Vec<u8>),
    Suppress,
}

/// 安装通用网络 hook: 先挂 RecvPkt, 再挂发送 hook.
pub fn try_install_net_hooks(patterns: &PatternStore) -> Result<(), String> {
    let recv_result = crate::net_recv::try_install_net_consumer(patterns);
    crate::net_send::try_install_net_consumer(patterns)?;
    if let Err(error) = recv_result {
        crate::ipc::hooks::emit_log(&format!("net_consumers_recv=skipped {error}"));
    }
    Ok(())
}

pub fn is_net_hooks_attached() -> bool {
    crate::net_send::is_net_attached()
}

pub(crate) fn rewrite_send_frame(opcode: u32, packet: &[u8]) -> SendRewrite {
    match crate::legacy_key::handle_send_frame(opcode, packet) {
        SendRewrite::Passthrough => {}
        other => return other,
    }
    match crate::cloud::handle_send_frame(opcode, packet) {
        SendRewrite::Passthrough => {}
        other => return other,
    }
    crate::stats::handle_send_frame(opcode, packet)
}

pub(crate) fn rewrite_incoming_frame(packet: &[u8]) -> Option<Vec<u8>> {
    if let Some(rewritten) = crate::cloud::handle_recv_frame(packet) {
        return Some(rewritten);
    }
    crate::stats::handle_recv_frame(packet)
}
