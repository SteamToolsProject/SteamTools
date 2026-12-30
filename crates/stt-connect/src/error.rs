//! 联机核心错误.

/// 连接层与协议层共用错误.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectError {
    #[error("报文头不完整")]
    TruncatedHeader,
    #[error("报文内容不完整")]
    TruncatedPayload,
    #[error("报文长度超出上限")]
    PayloadTooLarge,
    #[error("报文类型未知")]
    UnknownMessageType,
    #[error("报文长度与固定布局不符")]
    InvalidPayloadSize,
    #[error("连接 ID 不合法")]
    InvalidConnectionId,
    #[error("多路复用帧不完整")]
    TruncatedFrame,
    #[error("多路复用帧缺少 ID 结束符")]
    MissingIdTerminator,
    #[error("多路复用帧类型未知")]
    UnknownPacketType,
    #[error("Disconnect 帧不应带负载")]
    UnexpectedDisconnectPayload,
}

pub type Result<T> = std::result::Result<T, ConnectError>;
