use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("http error on {url}: {source}")]
    Http {
        url: String,
        #[source]
        source: stt_platform::HttpError,
    },
    #[error("unexpected HTTP status {status} on {url}")]
    BadStatus { url: String, status: u16 },
    #[error("latest redirect has no tag: {0}")]
    InvalidTag(String),
    #[error("release tag missing from Location header")]
    MissingTag,
    #[error("release has no usable checksums.sha256")]
    NoChecksums,
    #[error("checksums.sha256 has no entry for {0}")]
    MissingEntry(String),
    #[error("checksum mismatch for {name}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        name: String,
        expected: String,
        actual: String,
    },
    #[error("invalid redirect from {url}: {reason}")]
    Redirect { url: String, reason: String },
    #[error("invalid PE for {name}: {reason}")]
    InvalidPe { name: String, reason: String },
    #[error("another update is already in progress")]
    Busy,
    #[error("{0} 未通过重启校验, 已保留当前文件与 .old 备份, 请核对后再更新")]
    UnconfirmedBackup(String),
    #[error("SteamTools 已暂停或文件尚未恢复, 请重新打开安装器检查")]
    Paused,
    #[error("文件归属无法确认, 已暂停自动更新: {0}")]
    Ownership(&'static str),
    #[error("io error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}
