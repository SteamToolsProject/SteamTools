//! 在已有 bundle 上补缺失的 key, token 和 manifest 字节.

use stt_core::{AppId, CatalogBundle};

use crate::{CatalogTraceEntry, ManifestBlob};

/// 补全上下文, 由编排器持有.
pub struct EnrichContext<'a> {
    pub app_id: AppId,
    pub bundle: &'a mut CatalogBundle,
    pub manifest_blobs: &'a mut Vec<ManifestBlob>,
    pub trace: &'a mut Vec<CatalogTraceEntry>,
}

/// 在已有 bundle 上尽力补全, 不覆盖已有 key, 失败只记 trace 不返回错误.
pub trait CatalogEnricher: Send + Sync {
    fn id(&self) -> &str;
    fn enrich(&self, ctx: &mut EnrichContext<'_>);
}
