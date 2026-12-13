//! Catalog 失败分类.

use stt_core::{AppId, DepotId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogTraceEntry {
    pub provider: String,
    pub outcome: CatalogTraceOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogTraceOutcome {
    Hit,
    Failed(ProviderErrorKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderErrorKind {
    Unavailable,
    Timeout,
    NotFound,
    Rejected,
}

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("catalog provider {provider} failed ({kind:?}): {detail}")]
    Provider {
        provider: String,
        kind: ProviderErrorKind,
        // detail 只放脱敏诊断, 不含 key/token 正文.
        detail: String,
    },
    #[error("catalog provider chain exhausted")]
    ChainExhausted { trace: Vec<CatalogTraceEntry> },
    #[error("catalog payload too large: {actual} bytes, limit {limit}")]
    PayloadTooLarge {
        actual: usize,
        limit: usize,
    },
    #[error("invalid catalog JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported catalog schema version {found}, expected {expected}")]
    UnsupportedSchema {
        found: u32,
        expected: u32,
    },
    #[error("catalog bundle has no apps")]
    EmptyBundle,
    #[error("catalog bundle does not contain requested app {0}")]
    RequestedAppMissing(AppId),
    #[error("catalog contains zero app id")]
    ZeroAppId,
    #[error("catalog contains zero depot id")]
    ZeroDepotId,
    #[error("catalog contains duplicate app {0}")]
    DuplicateApp(AppId),
    #[error("catalog app {app_id} contains duplicate depot {depot_id}")]
    DuplicateDepot {
        app_id: AppId,
        depot_id: DepotId,
    },
    #[error("catalog metadata references undeclared app {0}")]
    UndeclaredApp(AppId),
    #[error("catalog metadata references undeclared depot {0}")]
    UndeclaredDepot(DepotId),
    #[error("catalog has conflicting metadata for depot {0}")]
    ConflictingDepot(DepotId),
    #[error("catalog depot {depot_id} has invalid key")]
    InvalidDepotKey {
        depot_id: DepotId,
    },
    #[error("catalog field {field} has invalid decimal u64")]
    InvalidDecimalU64 {
        // 只记字段路径, 不记原始值.
        field: String,
    },
    #[error("catalog {field} count {actual} exceeds limit {limit}")]
    TooManyEntries {
        field: &'static str,
        actual: usize,
        limit: usize,
    },
}

pub type CatalogResult<T> = std::result::Result<T, CatalogError>;
