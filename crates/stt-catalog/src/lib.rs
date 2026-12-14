//! Catalog provider 契约和 wire schema 校验.

mod caigamer;
mod catmisteam;
mod chain;
mod community;
mod dlc;
mod enrich;
mod error;
mod http;
mod keys_parse;
mod manifest_verify;
mod mock;
mod snapshot;
mod validate;
mod wire;

pub use caigamer::CaigamerCatalogProvider;
pub use catmisteam::CatmisteamCatalogProvider;
pub use chain::CatalogProviderChain;
pub use community::CommunityCatalogProvider;
pub use dlc::{extract_dlc_ids, extract_dlc_ids_from_bytes, fetch_dlc_ids_store};
pub use enrich::{CatalogEnricher, EnrichContext};
pub use error::{
    CatalogError, CatalogResult, CatalogTraceEntry, CatalogTraceOutcome, ProviderErrorKind,
};
pub use http::{validate_url_template, validate_url_template_remote, CustomHttpCatalogProvider};
pub use manifest_verify::{verify_manifest_blob, ManifestInfo, ManifestVerifyError};
pub use mock::MockCatalogProvider;
pub use snapshot::{ensure_community_snapshots, CommunitySnapshotReport, CommunitySnapshotState};
pub use validate::{validate_bundle, CatalogLimits};
pub use wire::{
    parse_catalog_wire_v1, CatalogAppV1, CatalogDepotV1, CatalogManifestV1, CatalogWireV1,
};

use stt_core::{AppId, CatalogBundle};

#[cfg(test)]
pub(crate) fn http_test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 原始 manifest 字节, 按 (depot, gid) 写到 depotcache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestBlob {
    pub depot_id: stt_core::DepotId,
    pub manifest_gid: u64,
    pub bytes: Vec<u8>,
}

/// 数据可信度等级.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CatalogEvidence {
    /// 单个源给出的数据, 未交叉核对.
    #[default]
    SingleSource,
    /// 多个源一致.
    Consensus,
    /// 多源不一致, 已按规则取舍并记 trace.
    Conflicted,
    /// manifest blob 已用 depot key 解密验证, gid/key/size 以 blob 为准.
    Verified,
}

impl CatalogEvidence {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SingleSource => "single_source",
            Self::Consensus => "consensus",
            Self::Conflicted => "conflicted",
            Self::Verified => "verified",
        }
    }
}

/// Catalog 获取结果及 provider chain 诊断.
#[derive(Debug, Clone)]
pub struct CatalogFetchOutcome {
    pub bundle: CatalogBundle,
    pub source: String,
    pub trace: Vec<CatalogTraceEntry>,
    /// 原始 manifest 字节, 没有时为空.
    pub manifest_blobs: Vec<ManifestBlob>,
    /// 候选 DLC AppId, 未验证可下载性.
    pub related_dlc_ids: Vec<AppId>,
    /// 数据可信度等级.
    pub evidence: CatalogEvidence,
    /// blob 验证通过的 depot.
    pub verified_depots: Vec<stt_core::DepotId>,
}

/// 按 AppId 获取入库元数据. request code 走另一套 resolver, 不实现此 trait.
pub trait CatalogProvider: Send + Sync {
    /// 稳定的 provider 标识.
    fn id(&self) -> &str;

    /// 获取并校验包含 app_id 的目录结果.
    fn fetch(&self, app_id: AppId) -> CatalogResult<CatalogBundle>;

    /// 获取 Catalog 并报告来源.
    fn fetch_with_trace(&self, app_id: AppId) -> CatalogResult<CatalogFetchOutcome> {
        Ok(CatalogFetchOutcome {
            bundle: self.fetch(app_id)?,
            source: self.id().to_owned(),
            trace: vec![CatalogTraceEntry {
                provider: self.id().to_owned(),
                outcome: CatalogTraceOutcome::Hit,
            }],
            manifest_blobs: Vec::new(),
            related_dlc_ids: Vec::new(),
            evidence: CatalogEvidence::SingleSource,
            verified_depots: Vec::new(),
        })
    }
}
