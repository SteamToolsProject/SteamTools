//! IPC 票据 forge 域: 消息解析 / CUtlBuffer / 方法表 / forge.
//!
//! S3-b 只含纯逻辑 (buffer / message / table); hook 安装在 S3-e.

pub mod hooks;
pub mod ipc_buffer;
pub mod ipc_message;
pub mod ipc_table;
pub mod ticket_forge;
