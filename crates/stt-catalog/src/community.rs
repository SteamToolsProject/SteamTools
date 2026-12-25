//! Community Catalog 的内置多源聚合.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde_json::Value;
use stt_core::{AppId, CatalogBundle, DepotId, ManifestOverride};
use stt_platform::{
    winhttp_get, winhttp_request, HttpError, HttpMethod, WinHttpGetOptions, WinHttpRequestOptions,
};
use zip::ZipArchive;

use crate::{
    caigamer::CaigamerCatalogProvider, catmisteam::CatmisteamCatalogProvider, keys_parse,
    validate_bundle, CatalogEnricher, CatalogError, CatalogFetchOutcome, CatalogLimits,
    CatalogProvider, CatalogResult, CatalogTraceEntry, CatalogTraceOutcome, EnrichContext,
    ProviderErrorKind,
};

const APP_ID_PLACEHOLDER: &str = "{app_id}";
const MAX_SNAPSHOT_BYTES: usize = 32 * 1024 * 1024;
const DEPOT_KEYS_FILE: &str = "depotkeys.json";
const APP_TOKENS_FILE: &str = "appaccesstokens.json";
const MAX_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 4096;
const MAX_ARCHIVE_ENTRY_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ARCHIVE_EXTRACTED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ARCHIVE_NAME_BYTES: usize = 4096;

#[derive(Debug, Clone)]
struct HttpMetadataSource {
    id: &'static str,
    url_template: &'static str,
    headers: Vec<(String, String)>,
    timeout_cap_ms: Option<u32>,
}

#[derive(Debug, Clone)]
struct ArchiveSource {
    id: &'static str,
    url_template: &'static str,
}

impl ArchiveSource {
    fn url_for(&self, app_id: AppId) -> String {
        self.url_template
            .replacen(APP_ID_PLACEHOLDER, &app_id.to_string(), 1)
    }
}

#[derive(Debug, Default)]
struct ArchiveCatalogData {
    depot_keys: HashMap<DepotId, String>,
    manifests: HashMap<DepotId, ManifestOverride>,
    /// 原始 manifest 字节, 按 (depot, gid) 索引.
    manifest_blobs: HashMap<(DepotId, u64), Vec<u8>>,
    /// ZIP 里 lua 的 ticket 数据.
    tickets: keys_parse::LuaTicketSet,
}

#[derive(Debug, Clone, Copy)]
struct ArchiveLimits {
    max_entries: usize,
    max_entry_bytes: u64,
    max_extracted_bytes: u64,
    max_name_bytes: usize,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_entries: MAX_ARCHIVE_ENTRIES,
            max_entry_bytes: MAX_ARCHIVE_ENTRY_BYTES,
            max_extracted_bytes: MAX_ARCHIVE_EXTRACTED_BYTES,
            max_name_bytes: MAX_ARCHIVE_NAME_BYTES,
        }
    }
}

impl HttpMetadataSource {
    fn url_for(&self, app_id: AppId) -> String {
        self.url_template
            .replacen(APP_ID_PLACEHOLDER, &app_id.to_string(), 1)
    }
}

/// 内置社区源, 分别获取元数据, key 和 token 后统一校验.
pub struct CommunityCatalogProvider {
    cache_dir: PathBuf,
    options: WinHttpGetOptions,
    metadata_sources: Vec<HttpMetadataSource>,
    archive_sources: Vec<ArchiveSource>,
    /// 元数据成功后按序执行的补全器.
    enrichers: Vec<Box<dyn CatalogEnricher>>,
    max_snapshot_bytes: usize,
    max_archive_bytes: usize,
}

impl CommunityCatalogProvider {
    /// 创建社区源, cache_dir 下可放 key 和 token 快照.
    pub fn new(cache_dir: impl Into<PathBuf>, options: WinHttpGetOptions) -> Self {
        Self {
            cache_dir: cache_dir.into(),
            options,
            metadata_sources: built_in_metadata_sources(),
            archive_sources: built_in_archive_sources(),
            // 默认先试 CatMisteam, 再试 CaiGamer.
            enrichers: vec![
                Box::new(CatmisteamCatalogProvider::new(options)),
                Box::new(CaigamerCatalogProvider::new(options)),
            ],
            max_snapshot_bytes: MAX_SNAPSHOT_BYTES,
            max_archive_bytes: MAX_ARCHIVE_BYTES,
        }
    }

    /// 追加补全器, 排在默认列表之后.
    pub fn push_enricher(&mut self, enricher: Box<dyn CatalogEnricher>) {
        self.enrichers.push(enricher);
    }

    fn fetch_outcome(&self, app_id: AppId) -> CatalogResult<CatalogFetchOutcome> {
        let mut trace =
            Vec::with_capacity(self.metadata_sources.len() + self.archive_sources.len() + 4);
        let mut manifest_blobs = Vec::new();
        // 先试 metadata, 失败再试 archive.
        let (mut bundle, source, related_dlc_ids, mut evidence) =
            if let Some((bundle, source, dlc_ids, evidence)) =
                self.fetch_metadata(app_id, &mut trace)
            {
                (bundle, source, dlc_ids, evidence)
            } else if let Some((bundle, source)) =
                self.fetch_archive_metadata(app_id, &mut trace, &mut manifest_blobs)
            {
                (
                    bundle,
                    source,
                    Vec::new(),
                    crate::CatalogEvidence::SingleSource,
                )
            } else {
                return Err(CatalogError::ChainExhausted { trace });
            };

        match self.enrich_depot_keys(&mut bundle) {
            Ok(_) => trace.push(hit_trace("community:key_snapshot")),
            Err(error) => trace.push(failed_trace("community:key_snapshot", &error)),
        }
        // 缺 key 或缺 ticket 时再拉 archive 补.
        if !missing_depot_keys(&bundle).is_empty() || tickets_empty(&bundle) {
            self.enrich_archive_keys(app_id, &mut bundle, &mut trace, &mut manifest_blobs);
        }
        // 还没有 manifest 字节时, 再拉 archive 补.
        if manifest_blobs.is_empty() && !bundle.manifests.is_empty() {
            self.enrich_manifest_blobs(app_id, &bundle, &mut trace, &mut manifest_blobs);
        }
        match self.enrich_access_token(app_id, &mut bundle) {
            Ok(true) => trace.push(hit_trace("community:token_snapshot")),
            Ok(false) => {
                trace.push(CatalogTraceEntry {
                    provider: "community:token_snapshot".to_owned(),
                    outcome: CatalogTraceOutcome::Failed(ProviderErrorKind::NotFound),
                });
            }
            Err(error) => trace.push(failed_trace("community:token_snapshot", &error)),
        }
        // 再跑一遍补全器.
        {
            let mut ctx = EnrichContext {
                app_id,
                bundle: &mut bundle,
                manifest_blobs: &mut manifest_blobs,
                trace: &mut trace,
            };
            for enricher in &self.enrichers {
                enricher.enrich(&mut ctx);
            }
        }

        // 有 blob 时用 depot key 真验证 gid/key/size, 并以 blob 的压缩大小为准.
        let verified_depots = verify_manifest_blobs(&mut bundle, &mut manifest_blobs, &mut trace);
        if !verified_depots.is_empty()
            && bundle
                .manifests
                .keys()
                .all(|depot| verified_depots.contains(depot))
        {
            evidence = crate::CatalogEvidence::Verified;
        }

        let bundle = validate_bundle(app_id, bundle)?;
        Ok(CatalogFetchOutcome {
            bundle,
            source: source.to_owned(),
            trace,
            manifest_blobs,
            related_dlc_ids,
            evidence,
            verified_depots,
        })
    }

    fn fetch_metadata(
        &self,
        app_id: AppId,
        trace: &mut Vec<CatalogTraceEntry>,
    ) -> Option<(
        CatalogBundle,
        &'static str,
        Vec<AppId>,
        crate::CatalogEvidence,
    )> {
        // 全源拉取后对账, 不再首个成功即停.
        let mut successes: Vec<(&'static str, CatalogBundle, Vec<AppId>)> = Vec::new();
        for source in &self.metadata_sources {
            match fetch_http_metadata(source, app_id, self.options) {
                Ok((bundle, dlc_ids)) => {
                    trace.push(hit_trace(source.id));
                    successes.push((source.id, bundle, dlc_ids));
                }
                Err(error) => trace.push(failed_trace(source.id, &error)),
            }
        }
        match successes.len() {
            0 => None,
            1 => {
                let (id, bundle, dlc_ids) = successes.pop().unwrap();
                Some((bundle, id, dlc_ids, crate::CatalogEvidence::SingleSource))
            }
            _ => {
                let source_id = successes[0].0;
                let mut dlc_union: Vec<AppId> = Vec::new();
                for (_, _, dlc_ids) in &successes {
                    for id in dlc_ids {
                        if !dlc_union.contains(id) {
                            dlc_union.push(*id);
                        }
                    }
                }
                let bundles: Vec<CatalogBundle> =
                    successes.into_iter().map(|(_, bundle, _)| bundle).collect();
                let (bundle, conflicted) = reconcile_metadata_bundles(app_id, bundles);
                trace.push(CatalogTraceEntry {
                    provider: "community:consensus".to_owned(),
                    outcome: if conflicted {
                        CatalogTraceOutcome::Failed(ProviderErrorKind::Rejected)
                    } else {
                        CatalogTraceOutcome::Hit
                    },
                });
                let evidence = if conflicted {
                    crate::CatalogEvidence::Conflicted
                } else {
                    crate::CatalogEvidence::Consensus
                };
                Some((bundle, source_id, dlc_union, evidence))
            }
        }
    }

    fn fetch_archive_metadata(
        &self,
        app_id: AppId,
        trace: &mut Vec<CatalogTraceEntry>,
        manifest_blobs: &mut Vec<crate::ManifestBlob>,
    ) -> Option<(CatalogBundle, &'static str)> {
        for source in &self.archive_sources {
            match self.fetch_archive(source, app_id) {
                Ok(data) if !data.manifests.is_empty() => {
                    let depot_ids = data.manifests.keys().copied().collect::<Vec<_>>();
                    let mut bundle = CatalogBundle {
                        apps: vec![app_id],
                        app_depots: HashMap::from([(app_id, depot_ids)]),
                        depot_keys: data.depot_keys,
                        manifests: data.manifests,
                        ..CatalogBundle::default()
                    };
                    // ticket 的 app 可能不在 apps 里, 校验前补进去.
                    data.tickets.merge_into_bundle(&mut bundle);
                    ensure_ticket_apps_declared(&mut bundle);
                    match validate_bundle(app_id, bundle) {
                        Ok(bundle) => {
                            append_manifest_blobs(manifest_blobs, data.manifest_blobs);
                            trace.push(hit_trace(source.id));
                            return Some((bundle, source.id));
                        }
                        Err(error) => trace.push(failed_trace(source.id, &error)),
                    }
                }
                Ok(_) => trace.push(CatalogTraceEntry {
                    provider: source.id.to_owned(),
                    outcome: CatalogTraceOutcome::Failed(ProviderErrorKind::NotFound),
                }),
                Err(error) => trace.push(failed_trace(source.id, &error)),
            }
        }
        None
    }

    fn enrich_depot_keys(&self, bundle: &mut CatalogBundle) -> CatalogResult<usize> {
        let depot_ids = declared_depot_ids(bundle);
        let path = self.cache_dir.join(DEPOT_KEYS_FILE);
        let keys = read_selected_strings(
            &path,
            &depot_ids,
            self.max_snapshot_bytes,
            "community:key_snapshot",
        )?;

        let mut inserted = 0;
        for (depot_id, key) in keys {
            bundle.depot_keys.insert(depot_id, key);
            inserted += 1;
        }
        Ok(inserted)
    }

    fn enrich_archive_keys(
        &self,
        app_id: AppId,
        bundle: &mut CatalogBundle,
        trace: &mut Vec<CatalogTraceEntry>,
        manifest_blobs: &mut Vec<crate::ManifestBlob>,
    ) {
        for source in &self.archive_sources {
            let data = match self.fetch_archive(source, app_id) {
                Ok(data) => data,
                Err(error) => {
                    trace.push(failed_trace(source.id, &error));
                    continue;
                }
            };
            // 同一次下载里顺手收 manifest 字节.
            merge_matching_manifest_blobs(bundle, &data.manifest_blobs, manifest_blobs);
            // ticket 缺失时才合并, 不覆盖已有.
            if !data.tickets.is_empty() {
                data.tickets.merge_into_bundle(bundle);
                ensure_ticket_apps_declared(bundle);
            }
            match merge_archive_keys(bundle, data.depot_keys) {
                Ok(0) => {
                    if data.tickets.is_empty() {
                        trace.push(CatalogTraceEntry {
                            provider: source.id.to_owned(),
                            outcome: CatalogTraceOutcome::Failed(ProviderErrorKind::NotFound),
                        });
                    } else {
                        trace.push(hit_trace(source.id));
                    }
                }
                Ok(_) => trace.push(hit_trace(source.id)),
                Err(error) => {
                    trace.push(failed_trace(source.id, &error));
                    continue;
                }
            }
            // key 和 ticket 都齐了才停.
            if missing_depot_keys(bundle).is_empty() && !tickets_empty(bundle) {
                return;
            }
        }
    }

    /// 只为补 manifest 字节拉 archive.
    fn enrich_manifest_blobs(
        &self,
        app_id: AppId,
        bundle: &CatalogBundle,
        trace: &mut Vec<CatalogTraceEntry>,
        manifest_blobs: &mut Vec<crate::ManifestBlob>,
    ) {
        let needed = declared_depot_ids(bundle);
        if needed.is_empty() {
            return;
        }
        for source in &self.archive_sources {
            let data = match self.fetch_archive(source, app_id) {
                Ok(data) => data,
                Err(error) => {
                    trace.push(failed_trace(
                        &format!("{}:manifest_blob", source.id),
                        &error,
                    ));
                    continue;
                }
            };
            let before = manifest_blobs.len();
            merge_matching_manifest_blobs(bundle, &data.manifest_blobs, manifest_blobs);
            if manifest_blobs.len() > before {
                trace.push(hit_trace(&format!("{}:manifest_blob", source.id)));
            } else {
                trace.push(CatalogTraceEntry {
                    provider: format!("{}:manifest_blob", source.id),
                    outcome: CatalogTraceOutcome::Failed(ProviderErrorKind::NotFound),
                });
            }
            // 已声明的 depot 都有 blob 就停.
            if needed.iter().all(|depot| {
                bundle.manifests.get(depot).is_some_and(|over| {
                    manifest_blobs.iter().any(|blob| {
                        blob.depot_id == *depot && blob.manifest_gid == over.manifest_gid
                    })
                })
            }) {
                return;
            }
        }
    }

    fn fetch_archive(
        &self,
        source: &ArchiveSource,
        app_id: AppId,
    ) -> CatalogResult<ArchiveCatalogData> {
        let options = WinHttpGetOptions {
            timeouts: self.options.timeouts,
            max_body_bytes: self.max_archive_bytes,
        };
        let response = winhttp_get(&source.url_for(app_id), options)
            .map_err(|error| map_http_error(source.id, error))?;
        if !(200..300).contains(&response.status) {
            let kind = if response.status == 404 {
                ProviderErrorKind::NotFound
            } else {
                ProviderErrorKind::Rejected
            };
            return Err(provider_error(
                source.id,
                kind,
                format!("HTTP status {}", response.status),
            ));
        }
        parse_archive(source.id, &response.body, ArchiveLimits::default())
    }

    fn enrich_access_token(
        &self,
        app_id: AppId,
        bundle: &mut CatalogBundle,
    ) -> CatalogResult<bool> {
        let path = self.cache_dir.join(APP_TOKENS_FILE);
        let selected = read_selected_strings(
            &path,
            &HashSet::from([app_id]),
            self.max_snapshot_bytes,
            "community:token_snapshot",
        )?;
        let Some(value) = selected.get(&app_id) else {
            return Ok(false);
        };
        let token = parse_u64(value, format!("apps[{app_id}].access_token"))?;
        if token == 0 {
            return Ok(false);
        }
        bundle.access_tokens.insert(app_id, token);
        Ok(true)
    }

    #[cfg(test)]
    fn with_test_sources(
        cache_dir: PathBuf,
        options: WinHttpGetOptions,
        metadata_sources: Vec<HttpMetadataSource>,
        archive_sources: Vec<ArchiveSource>,
        max_snapshot_bytes: usize,
        max_archive_bytes: usize,
    ) -> Self {
        Self {
            cache_dir,
            options,
            metadata_sources,
            archive_sources,
            enrichers: Vec::new(),
            max_snapshot_bytes,
            max_archive_bytes,
        }
    }

    #[cfg(test)]
    fn with_caigamer(mut self, caigamer: CaigamerCatalogProvider) -> Self {
        self.enrichers.push(Box::new(caigamer));
        self
    }

    #[cfg(test)]
    fn with_catmisteam(mut self, catmisteam: CatmisteamCatalogProvider) -> Self {
        self.enrichers.push(Box::new(catmisteam));
        self
    }
}

impl CatalogProvider for CommunityCatalogProvider {
    fn id(&self) -> &str {
        "community"
    }

    fn fetch(&self, app_id: AppId) -> CatalogResult<CatalogBundle> {
        self.fetch_outcome(app_id).map(|outcome| outcome.bundle)
    }

    fn fetch_with_trace(&self, app_id: AppId) -> CatalogResult<CatalogFetchOutcome> {
        self.fetch_outcome(app_id)
    }
}

fn built_in_metadata_sources() -> Vec<HttpMetadataSource> {
    vec![
        HttpMetadataSource {
            id: "community:steamcmd",
            url_template: "https://api.steamcmd.net/v1/info/{app_id}",
            headers: Vec::new(),
            timeout_cap_ms: None,
        },
        HttpMetadataSource {
            id: "community:ddxnb",
            url_template: "https://steam.ddxnb.cn/v1/info/{app_id}",
            headers: Vec::new(),
            timeout_cap_ms: Some(1_500),
        },
        HttpMetadataSource {
            id: "community:caigames",
            url_template: "https://api.9178666.xyz/cmd/{app_id}",
            headers: vec![
                ("X-Client-Auth".to_owned(), "CaiGames-pvzcxw".to_owned()),
                ("Accept".to_owned(), "application/json".to_owned()),
            ],
            timeout_cap_ms: Some(1_500),
        },
    ]
}

fn built_in_archive_sources() -> Vec<ArchiveSource> {
    vec![
        ArchiveSource {
            id: "community:satisl",
            url_template: "https://codeload.github.com/Satisl/MAU/zip/refs/heads/{app_id}",
        },
        ArchiveSource {
            id: "community:tymolu",
            url_template:
                "https://codeload.github.com/tymolu233/ManifestAutoUpdate/zip/refs/heads/{app_id}",
        },
        ArchiveSource {
            id: "community:auiowu",
            url_template:
                "https://codeload.github.com/Auiowu/ManifestAutoUpdate/zip/refs/heads/{app_id}",
        },
    ]
}

fn fetch_http_metadata(
    source: &HttpMetadataSource,
    app_id: AppId,
    options: WinHttpGetOptions,
) -> CatalogResult<(CatalogBundle, Vec<AppId>)> {
    let mut timeouts = options.timeouts;
    if let Some(cap) = source.timeout_cap_ms {
        timeouts.resolve_ms = timeouts.resolve_ms.min(cap);
        timeouts.connect_ms = timeouts.connect_ms.min(cap);
        timeouts.send_ms = timeouts.send_ms.min(cap);
        timeouts.receive_ms = timeouts.receive_ms.min(cap);
    }
    let request_options = WinHttpRequestOptions {
        timeouts,
        max_request_body_bytes: 0,
        max_response_body_bytes: options.max_body_bytes,
    };
    let response = winhttp_request(
        HttpMethod::Get,
        &source.url_for(app_id),
        &source.headers,
        &[],
        request_options,
    )
    .map_err(|error| map_http_error(source.id, error))?;
    if !(200..300).contains(&response.status) {
        let kind = if response.status == 404 {
            ProviderErrorKind::NotFound
        } else {
            ProviderErrorKind::Rejected
        };
        return Err(provider_error(
            source.id,
            kind,
            format!("HTTP status {}", response.status),
        ));
    }
    parse_steamcmd_style_response(app_id, &response.body)
}

fn parse_steamcmd_style_response(
    app_id: AppId,
    body: &[u8],
) -> CatalogResult<(CatalogBundle, Vec<AppId>)> {
    let limit = CatalogLimits::default().max_wire_bytes;
    if body.len() > limit {
        return Err(CatalogError::PayloadTooLarge {
            actual: body.len(),
            limit,
        });
    }

    let root: Value = serde_json::from_slice(body)?;
    let related_dlc_ids = crate::extract_dlc_ids(app_id, &root);
    let app_key = app_id.to_string();
    let app_data = root
        .get("data")
        .and_then(|data| data.get(&app_key))
        .or_else(|| root.get(&app_key))
        .or_else(|| root.get("depots").is_some().then_some(&root))
        .ok_or(CatalogError::RequestedAppMissing(app_id))?;
    let depots = app_data
        .get("depots")
        .and_then(Value::as_object)
        .ok_or(CatalogError::RequestedAppMissing(app_id))?;

    let mut bundle = CatalogBundle {
        apps: vec![app_id],
        ..CatalogBundle::default()
    };
    // _missing_token 为 false 表示不需要 token.
    bundle.requires_token = app_data.get("_missing_token").and_then(Value::as_bool);
    let mut depot_ids = Vec::new();
    for (depot_text, depot_value) in depots {
        if !depot_text.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let depot_id =
            depot_text
                .parse::<DepotId>()
                .map_err(|_| CatalogError::InvalidDecimalU64 {
                    field: format!("depots[{depot_text}].depot_id"),
                })?;
        if depot_id == 0 {
            return Err(CatalogError::ZeroDepotId);
        }
        // 共享 depot 的 manifest 和 key 属于源 app, 跳过.
        if depot_value.get("depotfromapp").is_some() {
            continue;
        }
        let Some(public) = depot_value
            .get("manifests")
            .and_then(|manifests| manifests.get("public"))
        else {
            continue;
        };
        let (gid_value, size_value) = match public {
            Value::Object(public) => (public.get("gid"), public.get("download")),
            Value::String(_) | Value::Number(_) => (Some(public), None),
            _ => continue,
        };
        let Some(gid_value) = gid_value else {
            continue;
        };
        let gid = parse_json_nonzero_u64(gid_value, format!("depots[{depot_id}].manifest.gid"))?;
        let size = size_value.map_or(Ok(0), |value| {
            parse_json_u64(value, format!("depots[{depot_id}].manifest.size"))
        })?;
        depot_ids.push(depot_id);
        bundle.manifests.insert(
            depot_id,
            ManifestOverride {
                manifest_gid: gid,
                size,
            },
        );
    }
    if depot_ids.is_empty() {
        return Err(provider_error(
            "community:metadata",
            ProviderErrorKind::NotFound,
            "no public depot manifests",
        ));
    }
    bundle.app_depots.insert(app_id, depot_ids);
    let bundle = validate_bundle(app_id, bundle)?;
    Ok((bundle, related_dlc_ids))
}

fn parse_json_nonzero_u64(value: &Value, field: String) -> CatalogResult<u64> {
    let parsed = parse_json_u64(value, field.clone())?;
    if parsed == 0 {
        return Err(CatalogError::InvalidDecimalU64 { field });
    }
    Ok(parsed)
}

fn parse_json_u64(value: &Value, field: String) -> CatalogResult<u64> {
    match value {
        Value::String(value) => parse_u64(value, field),
        Value::Number(value) => value
            .as_u64()
            .ok_or(CatalogError::InvalidDecimalU64 { field }),
        _ => Err(CatalogError::InvalidDecimalU64 { field }),
    }
}

fn parse_nonzero_u64(value: &str, field: String) -> CatalogResult<u64> {
    let parsed = parse_u64(value, field.clone())?;
    if parsed == 0 {
        return Err(CatalogError::InvalidDecimalU64 { field });
    }
    Ok(parsed)
}

fn parse_u64(value: &str, field: String) -> CatalogResult<u64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(CatalogError::InvalidDecimalU64 { field });
    }
    value
        .parse()
        .map_err(|_| CatalogError::InvalidDecimalU64 { field })
}

/// 多源 metadata 对账: gid 多数票 (平票取首源), size 不一致降级为 0.
fn reconcile_metadata_bundles(app_id: AppId, bundles: Vec<CatalogBundle>) -> (CatalogBundle, bool) {
    let mut conflicted = false;
    let mut depot_order: Vec<DepotId> = Vec::new();
    // depot -> 按源顺序的 (gid, size).
    let mut votes: HashMap<DepotId, Vec<(u64, u64)>> = HashMap::new();
    for bundle in &bundles {
        for (&depot_id, over) in &bundle.manifests {
            if !depot_order.contains(&depot_id) {
                depot_order.push(depot_id);
            }
            votes
                .entry(depot_id)
                .or_default()
                .push((over.manifest_gid, over.size));
        }
    }

    let mut merged = CatalogBundle {
        apps: vec![app_id],
        ..CatalogBundle::default()
    };
    let mut depot_ids: Vec<DepotId> = Vec::new();
    for depot_id in depot_order {
        let depot_votes = &votes[&depot_id];
        let gid = majority_gid(depot_votes);
        if depot_votes.iter().any(|(g, _)| *g != gid) {
            conflicted = true;
        }
        let mut sizes: Vec<u64> = depot_votes
            .iter()
            .map(|(_, size)| *size)
            .filter(|size| *size != 0)
            .collect();
        sizes.sort_unstable();
        sizes.dedup();
        let size = match sizes.len() {
            0 => 0,
            1 => sizes[0],
            _ => {
                conflicted = true;
                0
            }
        };
        depot_ids.push(depot_id);
        merged.manifests.insert(
            depot_id,
            ManifestOverride {
                manifest_gid: gid,
                size,
            },
        );
    }
    merged.app_depots.insert(app_id, depot_ids);

    // 其余字段首源优先补缺; requires_token 有冲突时按需要处理.
    let mut token_flags: Vec<bool> = Vec::new();
    for bundle in &bundles {
        for (k, v) in &bundle.depot_keys {
            merged.depot_keys.entry(*k).or_insert_with(|| v.clone());
        }
        for (k, v) in &bundle.access_tokens {
            merged.access_tokens.entry(*k).or_insert(*v);
        }
        for (k, v) in &bundle.purchase_times {
            merged.purchase_times.entry(*k).or_insert(*v);
        }
        for (k, v) in &bundle.app_tickets {
            merged.app_tickets.entry(*k).or_insert_with(|| v.clone());
        }
        for (k, v) in &bundle.etickets {
            merged.etickets.entry(*k).or_insert_with(|| v.clone());
        }
        for (k, v) in &bundle.steam_ids {
            merged.steam_ids.entry(*k).or_insert_with(|| v.clone());
        }
        merged
            .forced_denuvo
            .extend(bundle.forced_denuvo.iter().copied());
        if let Some(flag) = bundle.requires_token {
            token_flags.push(flag);
        }
    }
    if token_flags.contains(&true) && token_flags.contains(&false) {
        conflicted = true;
    } else {
        merged.requires_token = token_flags.first().copied();
    }
    (merged, conflicted)
}

fn majority_gid(votes: &[(u64, u64)]) -> u64 {
    let mut best_gid = votes[0].0;
    let mut best_count = 0usize;
    for (gid, _) in votes {
        let count = votes.iter().filter(|(g, _)| g == gid).count();
        if count > best_count {
            best_count = count;
            best_gid = *gid;
        }
    }
    best_gid
}

/// 逐个验证 blob: 元数据对不上就丢弃, key 解密通过记为已验证, size 以 blob 为准.
fn verify_manifest_blobs(
    bundle: &mut CatalogBundle,
    manifest_blobs: &mut Vec<crate::ManifestBlob>,
    trace: &mut Vec<CatalogTraceEntry>,
) -> Vec<DepotId> {
    let mut verified_depots: Vec<DepotId> = Vec::new();
    let mut kept: Vec<crate::ManifestBlob> = Vec::with_capacity(manifest_blobs.len());
    let mut any_failed = false;
    for blob in manifest_blobs.drain(..) {
        let key = bundle.depot_keys.get(&blob.depot_id).map(String::as_str);
        match crate::verify_manifest_blob(blob.depot_id, blob.manifest_gid, key, &blob.bytes) {
            Ok(info) => {
                if info.cb_disk_compressed != 0 {
                    if let Some(over) = bundle.manifests.get_mut(&blob.depot_id) {
                        over.size = info.cb_disk_compressed;
                    }
                }
                if info.key_verified && !verified_depots.contains(&blob.depot_id) {
                    verified_depots.push(blob.depot_id);
                }
                kept.push(blob);
            }
            Err(_) => {
                any_failed = true;
            }
        }
    }
    *manifest_blobs = kept;
    if !verified_depots.is_empty() {
        trace.push(hit_trace("community:blob_verify"));
    }
    if any_failed {
        trace.push(CatalogTraceEntry {
            provider: "community:blob_verify".to_owned(),
            outcome: CatalogTraceOutcome::Failed(ProviderErrorKind::Rejected),
        });
    }
    verified_depots.sort_unstable();
    verified_depots
}

fn declared_depot_ids(bundle: &CatalogBundle) -> HashSet<DepotId> {
    bundle.app_depots.values().flatten().copied().collect()
}

fn missing_depot_keys(bundle: &CatalogBundle) -> Vec<DepotId> {
    let mut missing = declared_depot_ids(bundle)
        .into_iter()
        .filter(|depot_id| !bundle.depot_keys.contains_key(depot_id))
        .collect::<Vec<_>>();
    missing.sort_unstable();
    missing
}

fn tickets_empty(bundle: &CatalogBundle) -> bool {
    bundle.app_tickets.is_empty() && bundle.etickets.is_empty() && bundle.steam_ids.is_empty()
}

fn merge_archive_keys(
    bundle: &mut CatalogBundle,
    keys: HashMap<DepotId, String>,
) -> CatalogResult<usize> {
    let declared = declared_depot_ids(bundle);
    for (&depot_id, key) in &keys {
        if !declared.contains(&depot_id) {
            continue;
        }
        if let Some(existing) = bundle.depot_keys.get(&depot_id) {
            if !existing.eq_ignore_ascii_case(key) {
                return Err(CatalogError::ConflictingDepot(depot_id));
            }
        }
    }

    let mut inserted = 0;
    for (depot_id, key) in keys {
        if declared.contains(&depot_id) && !bundle.depot_keys.contains_key(&depot_id) {
            bundle.depot_keys.insert(depot_id, key);
            inserted += 1;
        }
    }
    Ok(inserted)
}

fn parse_archive(
    provider: &'static str,
    body: &[u8],
    limits: ArchiveLimits,
) -> CatalogResult<ArchiveCatalogData> {
    let cursor = Cursor::new(body);
    let mut archive = ZipArchive::new(cursor).map_err(|_| {
        provider_error(provider, ProviderErrorKind::Rejected, "invalid ZIP archive")
    })?;
    if archive.len() > limits.max_entries {
        return Err(CatalogError::TooManyEntries {
            field: "archive_entries",
            actual: archive.len(),
            limit: limits.max_entries,
        });
    }

    let mut result = ArchiveCatalogData::default();
    let mut total_size = 0u64;
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).map_err(|_| {
            provider_error(provider, ProviderErrorKind::Rejected, "invalid ZIP entry")
        })?;
        total_size = total_size.checked_add(file.size()).ok_or_else(|| {
            provider_error(
                provider,
                ProviderErrorKind::Rejected,
                "ZIP extracted size overflow",
            )
        })?;
        if total_size > limits.max_extracted_bytes {
            return Err(CatalogError::PayloadTooLarge {
                actual: usize::try_from(total_size).unwrap_or(usize::MAX),
                limit: usize::try_from(limits.max_extracted_bytes).unwrap_or(usize::MAX),
            });
        }
        let name = file.name().to_owned();
        if name.len() > limits.max_name_bytes {
            return Err(provider_error(
                provider,
                ProviderErrorKind::Rejected,
                "ZIP entry name is too long",
            ));
        }
        let file_name = name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(name.as_str())
            .to_owned();
        let lower_name = file_name.to_ascii_lowercase();
        let is_manifest = lower_name.ends_with(".manifest");
        let key_kind = if matches!(lower_name.as_str(), "key.vdf" | "config.vdf") {
            Some("vdf")
        } else if lower_name.ends_with(".lua") {
            Some("lua")
        } else {
            None
        };
        // 只读关心的条目, 不把整个 ZIP 解进内存.
        if !is_manifest && key_kind.is_none() {
            continue;
        }
        if file.size() > limits.max_entry_bytes {
            return Err(CatalogError::PayloadTooLarge {
                actual: usize::try_from(file.size()).unwrap_or(usize::MAX),
                limit: usize::try_from(limits.max_entry_bytes).unwrap_or(usize::MAX),
            });
        }
        let mut content = Vec::with_capacity(
            usize::try_from(file.size()).unwrap_or(limits.max_entry_bytes as usize),
        );
        file.by_ref()
            .take(limits.max_entry_bytes.saturating_add(1))
            .read_to_end(&mut content)
            .map_err(|_| {
                provider_error(
                    provider,
                    ProviderErrorKind::Rejected,
                    "ZIP entry could not be read",
                )
            })?;
        if content.len() as u64 > limits.max_entry_bytes {
            return Err(CatalogError::PayloadTooLarge {
                actual: content.len(),
                limit: usize::try_from(limits.max_entry_bytes).unwrap_or(usize::MAX),
            });
        }

        if is_manifest {
            if let Some((depot_id, manifest)) = parse_manifest_file_name(&file_name)? {
                if let Some(existing) = result.manifests.get(&depot_id) {
                    if existing != &manifest {
                        return Err(CatalogError::ConflictingDepot(depot_id));
                    }
                } else {
                    result.manifests.insert(depot_id, manifest.clone());
                }
                // 空文件跳过, 非空字节按 (depot, gid) 去重.
                if !content.is_empty() {
                    result
                        .manifest_blobs
                        .entry((depot_id, manifest.manifest_gid))
                        .or_insert(content);
                }
            }
            continue;
        }

        let text = std::str::from_utf8(&content).map_err(|_| {
            provider_error(
                provider,
                ProviderErrorKind::Rejected,
                "key metadata is not UTF-8",
            )
        })?;
        if key_kind == Some("vdf") {
            keys_parse::collect_vdf_keys(provider, text, &mut result.depot_keys)?;
        } else {
            keys_parse::collect_lua_keys(text, &mut result.depot_keys)?;
            keys_parse::collect_lua_tickets(text, &mut result.tickets)?;
        }
    }
    Ok(result)
}

/// 把 ticket 涉及的 app 补进 apps.
fn ensure_ticket_apps_declared(bundle: &mut CatalogBundle) {
    for &app_id in bundle
        .app_tickets
        .keys()
        .chain(bundle.etickets.keys())
        .chain(bundle.steam_ids.keys())
        .chain(bundle.forced_denuvo.iter())
    {
        if app_id != 0 && !bundle.apps.contains(&app_id) {
            bundle.apps.push(app_id);
        }
    }
}

fn append_manifest_blobs(
    out: &mut Vec<crate::ManifestBlob>,
    blobs: HashMap<(DepotId, u64), Vec<u8>>,
) {
    for ((depot_id, manifest_gid), bytes) in blobs {
        if bytes.is_empty() {
            continue;
        }
        if out
            .iter()
            .any(|b| b.depot_id == depot_id && b.manifest_gid == manifest_gid)
        {
            continue;
        }
        out.push(crate::ManifestBlob {
            depot_id,
            manifest_gid,
            bytes,
        });
    }
}

/// 只收 bundle 已声明的 manifest 字节.
fn merge_matching_manifest_blobs(
    bundle: &CatalogBundle,
    blobs: &HashMap<(DepotId, u64), Vec<u8>>,
    out: &mut Vec<crate::ManifestBlob>,
) {
    for ((depot_id, manifest_gid), bytes) in blobs {
        if bytes.is_empty() {
            continue;
        }
        let Some(over) = bundle.manifests.get(depot_id) else {
            continue;
        };
        // 只收 gid 和当前 bundle 一致的字节.
        if over.manifest_gid != *manifest_gid {
            continue;
        }
        if out
            .iter()
            .any(|b| b.depot_id == *depot_id && b.manifest_gid == *manifest_gid)
        {
            continue;
        }
        out.push(crate::ManifestBlob {
            depot_id: *depot_id,
            manifest_gid: *manifest_gid,
            bytes: bytes.clone(),
        });
    }
}

fn parse_manifest_file_name(file_name: &str) -> CatalogResult<Option<(DepotId, ManifestOverride)>> {
    let Some(stem) = file_name.strip_suffix(".manifest") else {
        return Ok(None);
    };
    let Some((depot, gid)) = stem.split_once('_') else {
        return Ok(None);
    };
    if depot.is_empty()
        || gid.is_empty()
        || gid.contains('_')
        || !depot.bytes().all(|byte| byte.is_ascii_digit())
        || !gid.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Ok(None);
    }
    let depot_id = depot
        .parse::<DepotId>()
        .map_err(|_| CatalogError::InvalidDecimalU64 {
            field: "archive.manifest.depot_id".to_owned(),
        })?;
    if depot_id == 0 {
        return Err(CatalogError::ZeroDepotId);
    }
    let manifest_gid = parse_nonzero_u64(gid, format!("depots[{depot_id}].manifest.gid"))?;
    Ok(Some((
        depot_id,
        ManifestOverride {
            manifest_gid,
            size: 0,
        },
    )))
}

fn read_selected_strings(
    path: &Path,
    wanted: &HashSet<u32>,
    limit: usize,
    provider: &'static str,
) -> CatalogResult<HashMap<u32, String>> {
    let file = File::open(path).map_err(|_| {
        provider_error(
            provider,
            ProviderErrorKind::Unavailable,
            "snapshot file is unavailable",
        )
    })?;
    let read_limit = limit.saturating_add(1) as u64;
    let mut body = Vec::new();
    file.take(read_limit).read_to_end(&mut body).map_err(|_| {
        provider_error(
            provider,
            ProviderErrorKind::Unavailable,
            "snapshot file could not be read",
        )
    })?;
    if body.len() > limit {
        return Err(CatalogError::PayloadTooLarge {
            actual: body.len(),
            limit,
        });
    }

    let mut deserializer = serde_json::Deserializer::from_slice(&body);
    let selected = SelectedStringsSeed { wanted }.deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(selected)
}

struct SelectedStringsSeed<'a> {
    wanted: &'a HashSet<u32>,
}

impl<'de> DeserializeSeed<'de> for SelectedStringsSeed<'_> {
    type Value = HashMap<u32, String>;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_map(SelectedStringsVisitor {
            wanted: self.wanted,
        })
    }
}

struct SelectedStringsVisitor<'a> {
    wanted: &'a HashSet<u32>,
}

impl<'de> Visitor<'de> for SelectedStringsVisitor<'_> {
    type Value = HashMap<u32, String>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a snapshot object keyed by decimal Steam IDs")
    }

    fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
    where
        M: MapAccess<'de>,
    {
        let mut selected = HashMap::with_capacity(self.wanted.len());
        while let Some(key) = map.next_key::<String>()? {
            let id = key.parse::<u32>().ok();
            if let Some(id) = id.filter(|id| self.wanted.contains(id)) {
                let value = map.next_value::<String>()?;
                if selected.insert(id, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate selected Steam ID"));
                }
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(selected)
    }
}

fn map_http_error(provider: &'static str, error: HttpError) -> CatalogError {
    match error {
        HttpError::Timeout { .. } => {
            provider_error(provider, ProviderErrorKind::Timeout, error.to_string())
        }
        HttpError::ResponseTooLarge { actual, limit } => {
            CatalogError::PayloadTooLarge { actual, limit }
        }
        HttpError::RequestTooLarge { .. }
        | HttpError::InvalidUrl(_)
        | HttpError::InvalidOptions(_)
        | HttpError::Windows { .. } => {
            provider_error(provider, ProviderErrorKind::Unavailable, error.to_string())
        }
    }
}

fn provider_error(
    provider: &'static str,
    kind: ProviderErrorKind,
    detail: impl Into<String>,
) -> CatalogError {
    CatalogError::Provider {
        provider: provider.to_owned(),
        kind,
        detail: detail.into(),
    }
}

fn failed_trace(provider: &str, error: &CatalogError) -> CatalogTraceEntry {
    CatalogTraceEntry {
        provider: provider.to_owned(),
        outcome: CatalogTraceOutcome::Failed(crate::chain::classify_error(error)),
    }
}

fn hit_trace(provider: &str) -> CatalogTraceEntry {
    CatalogTraceEntry {
        provider: provider.to_owned(),
        outcome: CatalogTraceOutcome::Hit,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use stt_platform::WinHttpTimeouts;
    use zip::write::SimpleFileOptions;

    use super::*;

    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "steamtools-community-test-{}-{sequence}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct FakeHttpServer {
        template: &'static str,
        thread: Option<JoinHandle<()>>,
    }

    impl FakeHttpServer {
        fn spawn(body: Vec<u8>) -> Self {
            Self::spawn_with(&[("info", body)])
        }

        /// 按路径段分发响应的假服务器.
        fn spawn_with(routes: &[(&str, Vec<u8>)]) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let template =
                Box::leak(format!("http://127.0.0.1:{port}/info/{{app_id}}").into_boxed_str());
            let routes: Vec<(String, Vec<u8>)> = routes
                .iter()
                .map(|(path, body)| (path.to_string(), body.clone()))
                .collect();
            let thread = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut served = 0;
                while served < routes.len() && Instant::now() < deadline {
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(_) => return,
                    };
                    let mut request = [0u8; 4096];
                    let Ok(read) = stream.read(&mut request) else {
                        continue;
                    };
                    let request = String::from_utf8_lossy(&request[..read]);
                    // 取路径第一段匹配路由.
                    let path = request
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .trim_start_matches('/')
                        .split('/')
                        .next()
                        .unwrap_or("");
                    let body = routes
                        .iter()
                        .find(|(name, _)| name == path)
                        .map(|(_, body)| body.clone())
                        .unwrap_or_else(|| b"not found".to_vec());
                    let headers = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    if stream.write_all(headers.as_bytes()).is_ok()
                        && stream.write_all(&body).is_ok()
                    {
                        let _ = stream.shutdown(Shutdown::Both);
                        served += 1;
                    }
                }
            });
            Self {
                template,
                thread: Some(thread),
            }
        }

        fn source(&self) -> HttpMetadataSource {
            HttpMetadataSource {
                id: "community:test",
                url_template: self.template,
                headers: Vec::new(),
                timeout_cap_ms: None,
            }
        }

        fn archive_source(&self) -> ArchiveSource {
            ArchiveSource {
                id: "community:test_archive",
                url_template: self.template,
            }
        }

        fn caigamer_source(&self) -> CaigamerCatalogProvider {
            // 用 /GetAppinfo/ 路径让假服务器返回 caigamer 的响应.
            let url = self
                .template
                .replace("/info/{app_id}", "/GetAppinfo/{app_id}");
            let url: &'static str = Box::leak(url.into_boxed_str());
            CaigamerCatalogProvider::with_url(options(1024), url)
        }
    }

    impl Drop for FakeHttpServer {
        fn drop(&mut self) {
            if let Some(thread) = self.thread.take() {
                thread.join().unwrap();
            }
        }
    }

    fn valid_body() -> Vec<u8> {
        br#"{"status":"success","data":{"42":{"depots":{"43":{"manifests":{"public":{"gid":"99","download":"100"}}}}}}}"#
            .to_vec()
    }

    fn options(max_body_bytes: usize) -> WinHttpGetOptions {
        WinHttpGetOptions {
            timeouts: WinHttpTimeouts {
                resolve_ms: 1_000,
                connect_ms: 1_000,
                send_ms: 1_000,
                receive_ms: 1_000,
            },
            max_body_bytes,
        }
    }

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let cursor = Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        for (name, body) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn steamcmd_parser_extracts_public_manifest() {
        let (bundle, dlc) = parse_steamcmd_style_response(42, &valid_body()).unwrap();

        assert_eq!(bundle.app_depots[&42], vec![43]);
        assert_eq!(bundle.manifests[&43].manifest_gid, 99);
        assert_eq!(bundle.manifests[&43].size, 100);
        assert!(dlc.is_empty());
    }

    #[test]
    fn built_in_sources_follow_measured_hit_order() {
        let metadata = built_in_metadata_sources();
        let archives = built_in_archive_sources();

        assert_eq!(
            metadata.iter().map(|source| source.id).collect::<Vec<_>>(),
            [
                "community:steamcmd",
                "community:ddxnb",
                "community:caigames"
            ]
        );
        assert_eq!(
            archives.iter().map(|source| source.id).collect::<Vec<_>>(),
            ["community:satisl", "community:tymolu", "community:auiowu"]
        );
    }

    #[test]
    fn steamcmd_parser_rejects_missing_requested_app() {
        let body = br#"{"data":{"7":{"depots":{}}}}"#;

        let error = parse_steamcmd_style_response(42, body).unwrap_err();

        assert!(matches!(error, CatalogError::RequestedAppMissing(42)));
    }

    #[test]
    fn steamcmd_parser_rejects_zero_depot_id() {
        let body = br#"{"data":{"42":{"depots":{"0":{"manifests":{"public":{"gid":"99"}}}}}}}"#;

        let error = parse_steamcmd_style_response(42, body).unwrap_err();

        assert!(matches!(error, CatalogError::ZeroDepotId));
    }

    #[test]
    fn steamcmd_parser_skips_depotfromapp_shared_depot() {
        // 共享 depot 不应要求自己的 key 和 manifest.
        let body = br#"{"status":"success","data":{"42":{"depots":{"43":{"manifests":{"public":{"gid":"99","download":"100"}}},"44":{"depotfromapp":"1523210","manifests":{"public":{"gid":"88","download":"90"}}}}}}}"#;

        let (bundle, _) = parse_steamcmd_style_response(42, body).unwrap();

        assert_eq!(bundle.app_depots[&42], vec![43]);
        assert!(!bundle.manifests.contains_key(&44));
    }

    #[test]
    fn steamcmd_parser_records_missing_token_flag() {
        let body = br#"{"status":"success","data":{"42":{"_missing_token":false,"depots":{"43":{"manifests":{"public":{"gid":"99","download":"100"}}}}}}}"#;
        let (bundle, _) = parse_steamcmd_style_response(42, body).unwrap();
        assert_eq!(bundle.requires_token, Some(false));

        let body = br#"{"status":"success","data":{"42":{"_missing_token":true,"depots":{"43":{"manifests":{"public":{"gid":"99","download":"100"}}}}}}}"#;
        let (bundle, _) = parse_steamcmd_style_response(42, body).unwrap();
        assert_eq!(bundle.requires_token, Some(true));

        // 缺字段时为 None.
        let (bundle, _) = parse_steamcmd_style_response(42, &valid_body()).unwrap();
        assert_eq!(bundle.requires_token, None);
    }

    #[test]
    fn steamcmd_parser_extracts_related_dlc_ids() {
        let body = br#"{"status":"success","data":{"42":{"common":{"listofdlc":"100,101"},"depots":{"43":{"manifests":{"public":{"gid":"99","download":"100"}}},"dlc":{"102":{}}}}}}"#;
        let (bundle, dlc) = parse_steamcmd_style_response(42, body).unwrap();
        assert_eq!(bundle.apps, vec![42]);
        assert_eq!(dlc, vec![100, 101, 102]);
    }

    #[test]
    fn steamcmd_parser_rejects_invalid_gid() {
        let body = br#"{"data":{"42":{"depots":{"43":{"manifests":{"public":{"gid":"bad"}}}}}}}"#;
        let error = parse_steamcmd_style_response(42, body).unwrap_err();

        assert!(matches!(error, CatalogError::InvalidDecimalU64 { .. }));
    }

    #[test]
    fn steamcmd_parser_rejects_invalid_download_size() {
        let body = br#"{"data":{"42":{"depots":{"43":{"manifests":{"public":{"gid":"99","download":"bad"}}}}}}}"#;

        let error = parse_steamcmd_style_response(42, body).unwrap_err();

        assert!(matches!(error, CatalogError::InvalidDecimalU64 { .. }));
    }

    #[test]
    fn archive_parser_extracts_vdf_key_and_manifest_name() {
        let key = "ab".repeat(32);
        let vdf = format!("\"depots\"\n{{\n\"43\"\n{{\n\"DecryptionKey\" \"{key}\"\n}}\n}}");
        let archive = zip_bytes(&[
            ("nested/config.vdf", vdf.as_bytes()),
            ("nested/43_99.manifest", b"manifest"),
        ]);

        let data = parse_archive("community:test", &archive, ArchiveLimits::default()).unwrap();

        assert_eq!(data.depot_keys[&43], key);
        assert_eq!(data.manifests[&43].manifest_gid, 99);
        // 原始字节要落盘到 depotcache.
        assert_eq!(
            data.manifest_blobs.get(&(43, 99)).map(Vec::as_slice),
            Some(b"manifest".as_slice())
        );
    }

    #[test]
    fn archive_parser_keeps_manifest_blob_bytes() {
        let archive = zip_bytes(&[("nested/43_99.manifest", b"raw-manifest-bytes")]);

        let data = parse_archive("community:test", &archive, ArchiveLimits::default()).unwrap();

        assert_eq!(data.manifests[&43].manifest_gid, 99);
        assert_eq!(
            data.manifest_blobs[&(43, 99)].as_slice(),
            b"raw-manifest-bytes"
        );
    }

    #[test]
    fn archive_parser_keeps_manifest_when_key_is_overlong() {
        let vdf = format!(
            "\"depots\"\n{{\n\"43\"\n{{\n\"DecryptionKey\" \"{}\"\n}}\n}}",
            "ab".repeat(64)
        );
        let archive = zip_bytes(&[
            ("nested/config.vdf", vdf.as_bytes()),
            ("nested/43_99.manifest", b"manifest"),
        ]);

        let data = parse_archive("community:test", &archive, ArchiveLimits::default()).unwrap();

        assert!(data.depot_keys.is_empty());
        assert_eq!(data.manifests[&43].manifest_gid, 99);
    }

    #[test]
    fn archive_parser_extracts_lua_key_without_executing_script() {
        let key = "cd".repeat(32);
        let lua = format!("-- ignored\naddappid(43, 1, \"{key}\")\nerror('not executed')");
        let archive = zip_bytes(&[("42.lua", lua.as_bytes())]);

        let data = parse_archive("community:test", &archive, ArchiveLimits::default()).unwrap();

        assert_eq!(data.depot_keys[&43], key);
    }

    #[test]
    fn archive_parser_rejects_entry_over_limit() {
        let archive = zip_bytes(&[("42.lua", b"12345")]);
        let limits = ArchiveLimits {
            max_entry_bytes: 4,
            ..ArchiveLimits::default()
        };

        let error = parse_archive("community:test", &archive, limits).unwrap_err();

        assert!(matches!(
            error,
            CatalogError::PayloadTooLarge { limit: 4, .. }
        ));
    }

    #[test]
    fn archive_parser_rejects_conflicting_manifest_ids() {
        let archive = zip_bytes(&[
            ("first/43_99.manifest", b"one"),
            ("second/43_100.manifest", b"two"),
        ]);

        let error =
            parse_archive("community:test", &archive, ArchiveLimits::default()).unwrap_err();

        assert!(matches!(error, CatalogError::ConflictingDepot(43)));
    }

    #[test]
    fn selected_snapshot_reader_ignores_unrequested_bad_values() {
        let dir = TestDir::new();
        let path = dir.0.join(DEPOT_KEYS_FILE);
        std::fs::write(&path, br#"{"43":"abab","44":{"bad":true}}"#).unwrap();

        let selected =
            read_selected_strings(&path, &HashSet::from([43]), 1024, "community:test").unwrap();

        assert_eq!(selected.get(&43).map(String::as_str), Some("abab"));
    }

    #[test]
    fn selected_snapshot_reader_rejects_oversized_file() {
        let dir = TestDir::new();
        let path = dir.0.join(DEPOT_KEYS_FILE);
        std::fs::write(&path, br#"{"43":"abab"}"#).unwrap();

        let error =
            read_selected_strings(&path, &HashSet::from([43]), 4, "community:test").unwrap_err();

        assert!(matches!(
            error,
            CatalogError::PayloadTooLarge { limit: 4, .. }
        ));
    }

    #[test]
    fn zero_token_is_treated_as_missing() {
        let dir = TestDir::new();
        std::fs::write(dir.0.join(APP_TOKENS_FILE), r#"{"42":"0"}"#).unwrap();
        let provider = CommunityCatalogProvider::with_test_sources(
            dir.0.clone(),
            options(1024),
            Vec::new(),
            Vec::new(),
            1024,
            1024,
        );
        let mut bundle = CatalogBundle::default();

        let found = provider.enrich_access_token(42, &mut bundle).unwrap();

        assert!(!found);
        assert!(bundle.access_tokens.is_empty());
    }

    #[test]
    fn community_fetch_merges_metadata_key_and_token_snapshots() {
        let _guard = crate::http_test_guard();
        let dir = TestDir::new();
        std::fs::write(
            dir.0.join(DEPOT_KEYS_FILE),
            format!(r#"{{"43":"{}"}}"#, "ab".repeat(32)),
        )
        .unwrap();
        std::fs::write(dir.0.join(APP_TOKENS_FILE), r#"{"42":"123"}"#).unwrap();
        let server = FakeHttpServer::spawn(valid_body());
        let provider = CommunityCatalogProvider::with_test_sources(
            dir.0.clone(),
            options(1024),
            vec![server.source()],
            Vec::new(),
            1024,
            1024,
        );

        let outcome = provider.fetch_with_trace(42).unwrap();

        assert_eq!(outcome.bundle.depot_keys[&43], "ab".repeat(32));
        assert_eq!(outcome.bundle.access_tokens[&42], 123);
        assert_eq!(outcome.source, "community:test");
    }

    #[test]
    fn community_fetch_returns_manifest_when_required_key_is_missing() {
        let _guard = crate::http_test_guard();
        let dir = TestDir::new();
        std::fs::write(dir.0.join(DEPOT_KEYS_FILE), "{}").unwrap();
        std::fs::write(dir.0.join(APP_TOKENS_FILE), "{}").unwrap();
        let server = FakeHttpServer::spawn(valid_body());
        let provider = CommunityCatalogProvider::with_test_sources(
            dir.0.clone(),
            options(1024),
            vec![server.source()],
            Vec::new(),
            1024,
            1024,
        );

        let outcome = provider.fetch_with_trace(42).unwrap();

        assert!(outcome.bundle.manifests.contains_key(&43));
        assert!(outcome.bundle.depot_keys.is_empty());
    }

    #[test]
    fn community_fetch_uses_archive_when_metadata_sources_miss() {
        let _guard = crate::http_test_guard();
        let dir = TestDir::new();
        std::fs::write(dir.0.join(DEPOT_KEYS_FILE), "{}").unwrap();
        std::fs::write(dir.0.join(APP_TOKENS_FILE), "{}").unwrap();
        let key = "ef".repeat(32);
        let vdf = format!("\"depots\"\n{{\n\"43\"\n{{\n\"DecryptionKey\" \"{key}\"\n}}\n}}");
        let archive = zip_bytes(&[
            ("config.vdf", vdf.as_bytes()),
            ("43_99.manifest", b"manifest"),
        ]);
        let server = FakeHttpServer::spawn(archive);
        let provider = CommunityCatalogProvider::with_test_sources(
            dir.0.clone(),
            options(1024),
            Vec::new(),
            vec![server.archive_source()],
            1024,
            1024 * 1024,
        );

        let outcome = provider.fetch_with_trace(42).unwrap();

        assert_eq!(outcome.bundle.depot_keys[&43], key);
        assert_eq!(outcome.bundle.manifests[&43].manifest_gid, 99);
        assert_eq!(outcome.source, "community:test_archive");
    }

    #[test]
    fn community_fetch_consensus_when_sources_agree() {
        let _guard = crate::http_test_guard();
        let dir = TestDir::new();
        std::fs::write(dir.0.join(DEPOT_KEYS_FILE), "{}").unwrap();
        std::fs::write(dir.0.join(APP_TOKENS_FILE), "{}").unwrap();
        let first = FakeHttpServer::spawn(valid_body());
        let second = FakeHttpServer::spawn(valid_body());
        let provider = CommunityCatalogProvider::with_test_sources(
            dir.0.clone(),
            options(1024),
            vec![first.source(), second.source()],
            Vec::new(),
            1024,
            1024,
        );

        let outcome = provider.fetch_with_trace(42).unwrap();

        assert_eq!(outcome.evidence, crate::CatalogEvidence::Consensus);
        assert_eq!(outcome.bundle.manifests[&43].manifest_gid, 99);
        assert_eq!(outcome.bundle.manifests[&43].size, 100);
    }

    #[test]
    fn community_fetch_conflict_when_sources_disagree() {
        let _guard = crate::http_test_guard();
        let dir = TestDir::new();
        std::fs::write(dir.0.join(DEPOT_KEYS_FILE), "{}").unwrap();
        std::fs::write(dir.0.join(APP_TOKENS_FILE), "{}").unwrap();
        let first = FakeHttpServer::spawn(valid_body());
        let other_body: Vec<u8> = br#"{"status":"success","data":{"42":{"depots":{"43":{"manifests":{"public":{"gid":"100","download":"200"}}}}}}}"#.to_vec();
        let second = FakeHttpServer::spawn(other_body);
        let provider = CommunityCatalogProvider::with_test_sources(
            dir.0.clone(),
            options(1024),
            vec![first.source(), second.source()],
            Vec::new(),
            1024,
            1024,
        );

        let outcome = provider.fetch_with_trace(42).unwrap();

        assert_eq!(outcome.evidence, crate::CatalogEvidence::Conflicted);
        // 平票取首源 gid; size 不一致降级为 0.
        assert_eq!(outcome.bundle.manifests[&43].manifest_gid, 99);
        assert_eq!(outcome.bundle.manifests[&43].size, 0);
    }

    #[test]
    fn community_fetch_verifies_key_against_archive_blob() {
        let _guard = crate::http_test_guard();
        let dir = TestDir::new();
        std::fs::write(dir.0.join(DEPOT_KEYS_FILE), "{}").unwrap();
        std::fs::write(dir.0.join(APP_TOKENS_FILE), "{}").unwrap();
        let key_bytes = [0x2au8; 32];
        let key_hex: String = key_bytes.iter().map(|b| format!("{b:02x}")).collect();
        let blob = crate::manifest_verify::tests::build_manifest(&key_bytes, 43, 99, true);
        let vdf = format!("\"depots\"\n{{\n\"43\"\n{{\n\"DecryptionKey\" \"{key_hex}\"\n}}\n}}");
        let archive = zip_bytes(&[("config.vdf", vdf.as_bytes()), ("43_99.manifest", &blob)]);
        let server = FakeHttpServer::spawn(archive);
        let provider = CommunityCatalogProvider::with_test_sources(
            dir.0.clone(),
            options(1024),
            Vec::new(),
            vec![server.archive_source()],
            1024,
            1024 * 1024,
        );

        let outcome = provider.fetch_with_trace(42).unwrap();

        assert_eq!(outcome.evidence, crate::CatalogEvidence::Verified);
        assert_eq!(outcome.verified_depots, vec![43]);
        // size 以 blob 元数据为准 (合成 blob 写死 999).
        assert_eq!(outcome.bundle.manifests[&43].size, 999);
    }

    /// 快照缺 token 时从 caigamer 补.
    #[test]
    fn community_fills_missing_token_from_caigamer() {
        let _guard = crate::http_test_guard();
        let dir = TestDir::new();
        // 只写 key 快照, token 快照为空.
        std::fs::write(
            dir.0.join(DEPOT_KEYS_FILE),
            format!(r#"{{"43":"{}"}}"#, "ab".repeat(32)),
        )
        .unwrap();
        std::fs::write(dir.0.join(APP_TOKENS_FILE), "{}").unwrap();

        // /info/ 返回元数据, /GetAppinfo/ 返回 caigamer 数据. Key 是 VDF 不是裸 hex.
        let appinfo_vdf = r#""appinfo" { "depots" { "43" { "manifests" { "public" { "gid" "99" "size" "100" } } } } }"#;
        let key_vdf = format!(
            "\"depots\"\n{{\n\"43\"\n{{\n\"DecryptionKey\" \"{}\"\n}}\n}}",
            "cd".repeat(32)
        );
        let plain = format!(
            "{{'Key': '{}', 'appinfo': '{}', 'config': '{{\"appid\": 42, \"app_token\": \"777\"}}'}}",
            key_vdf, appinfo_vdf
        );
        let encrypted = crate::caigamer::rc4(crate::caigamer::RC4_KEY, plain.as_bytes());
        let server =
            FakeHttpServer::spawn_with(&[("info", valid_body()), ("GetAppinfo", encrypted)]);

        let provider = CommunityCatalogProvider::with_test_sources(
            dir.0.clone(),
            options(1024),
            vec![server.source()],
            Vec::new(),
            1024,
            1024,
        )
        .with_caigamer(server.caigamer_source());

        let outcome = provider.fetch_with_trace(42).unwrap();

        assert_eq!(outcome.bundle.access_tokens[&42], 777);
        assert!(
            outcome
                .trace
                .iter()
                .any(|entry| entry.provider == "community:caigamer_token"),
            "{:?}",
            outcome.trace
        );
    }

    /// 没有 token 时不阻塞, trace 记 NotFound.
    #[test]
    fn community_keeps_going_when_caigamer_has_no_token() {
        let _guard = crate::http_test_guard();
        let dir = TestDir::new();
        std::fs::write(
            dir.0.join(DEPOT_KEYS_FILE),
            format!(r#"{{"43":"{}"}}"#, "ab".repeat(32)),
        )
        .unwrap();
        std::fs::write(dir.0.join(APP_TOKENS_FILE), "{}").unwrap();

        // config 里故意不放 app_token.
        let appinfo_vdf = r#""appinfo" { "depots" { "43" { "manifests" { "public" { "gid" "99" "size" "100" } } } } }"#;
        let key_vdf = format!(
            "\"depots\"\n{{\n\"43\"\n{{\n\"DecryptionKey\" \"{}\"\n}}\n}}",
            "cd".repeat(32)
        );
        let plain = format!(
            "{{'Key': '{}', 'appinfo': '{}', 'config': '{{\"appid\": 42}}'}}",
            key_vdf, appinfo_vdf
        );
        let encrypted = crate::caigamer::rc4(crate::caigamer::RC4_KEY, plain.as_bytes());
        let server =
            FakeHttpServer::spawn_with(&[("info", valid_body()), ("GetAppinfo", encrypted)]);

        let provider = CommunityCatalogProvider::with_test_sources(
            dir.0.clone(),
            options(1024),
            vec![server.source()],
            Vec::new(),
            1024,
            1024,
        )
        .with_caigamer(server.caigamer_source());

        let outcome = provider.fetch_with_trace(42).unwrap();

        assert!(outcome.bundle.access_tokens.is_empty());
        assert!(
            outcome
                .trace
                .iter()
                .any(|entry| entry.provider == "community:caigamer_token"
                    && entry.outcome == CatalogTraceOutcome::Failed(ProviderErrorKind::NotFound)),
            "{:?}",
            outcome.trace
        );
    }

    /// 快照缺 key 时从 CatMisteam 的 lua 补.
    #[test]
    fn community_fills_missing_depot_key_from_catmisteam() {
        let _guard = crate::http_test_guard();
        let dir = TestDir::new();
        let body = br#"{"status":"success","data":{"42":{"depots":{"43":{"manifests":{"public":{"gid":"99","download":"100"}}},"44":{"manifests":{"public":{"gid":"88","download":"90"}}}}}}}"#;
        std::fs::write(
            dir.0.join(DEPOT_KEYS_FILE),
            format!(r#"{{"43":"{}"}}"#, "ab".repeat(32)),
        )
        .unwrap();
        std::fs::write(dir.0.join(APP_TOKENS_FILE), "{}").unwrap();

        let key44 = "ef".repeat(32);
        let lua = format!(
            "addappid(42)\naddappid(43,0,\"{}\")\naddappid(44,0,\"{key44}\")\n",
            "cd".repeat(32)
        );
        // /info/ 返回元数据, /lua/ 返回 lua.
        let server =
            FakeHttpServer::spawn_with(&[("info", body.to_vec()), ("lua", lua.into_bytes())]);
        let catmisteam_url = server
            .template
            .replace("/info/{app_id}", "/lua/{app_id}.lua");
        let catmisteam_url: &'static str = Box::leak(catmisteam_url.into_boxed_str());

        let provider = CommunityCatalogProvider::with_test_sources(
            dir.0.clone(),
            options(1024),
            vec![server.source()],
            Vec::new(),
            1024,
            1024,
        )
        .with_catmisteam(CatmisteamCatalogProvider::with_url(
            options(1024),
            catmisteam_url,
        ));

        let outcome = provider.fetch_with_trace(42).unwrap();

        assert_eq!(outcome.bundle.depot_keys[&44], key44);
        assert_eq!(outcome.bundle.depot_keys[&43], "ab".repeat(32));
        assert!(
            outcome
                .trace
                .iter()
                .any(|entry| entry.provider == "community:catmisteam_key"),
            "{:?}",
            outcome.trace
        );
    }

    /// 快照缺 key 时从 caigamer 补, 不覆盖已有.
    #[test]
    fn community_fills_missing_depot_key_from_caigamer() {
        let _guard = crate::http_test_guard();
        let dir = TestDir::new();
        // 元数据声明了 43 和 44, 快照只有 43 的 key.
        let body = br#"{"status":"success","data":{"42":{"depots":{"43":{"manifests":{"public":{"gid":"99","download":"100"}}},"44":{"manifests":{"public":{"gid":"88","download":"90"}}}}}}}"#;
        std::fs::write(
            dir.0.join(DEPOT_KEYS_FILE),
            format!(r#"{{"43":"{}"}}"#, "ab".repeat(32)),
        )
        .unwrap();
        std::fs::write(dir.0.join(APP_TOKENS_FILE), "{}").unwrap();

        // caigamer 里两个 key 都有, 43 是旧值不应覆盖.
        let appinfo_vdf = r#""appinfo" { "depots" { "43" { "manifests" { "public" { "gid" "99" "size" "100" } } } "44" { "manifests" { "public" { "gid" "88" "size" "90" } } } } }"#;
        let key_vdf = format!(
            "\"depots\"\n{{\n\"43\"\n{{\n\"DecryptionKey\" \"{}\"\n}}\n\"44\"\n{{\n\"DecryptionKey\" \"{}\"\n}}\n}}",
            "cd".repeat(32),
            "ef".repeat(32)
        );
        let plain = format!(
            "{{'Key': '{}', 'appinfo': '{}', 'config': '{{\"appid\": 42, \"app_token\": 0}}'}}",
            key_vdf, appinfo_vdf
        );
        let encrypted = crate::caigamer::rc4(crate::caigamer::RC4_KEY, plain.as_bytes());
        let server =
            FakeHttpServer::spawn_with(&[("info", body.to_vec()), ("GetAppinfo", encrypted)]);

        let provider = CommunityCatalogProvider::with_test_sources(
            dir.0.clone(),
            options(1024),
            vec![server.source()],
            Vec::new(),
            1024,
            1024,
        )
        .with_caigamer(server.caigamer_source());

        let outcome = provider.fetch_with_trace(42).unwrap();

        assert_eq!(outcome.bundle.depot_keys[&44], "ef".repeat(32));
        assert_eq!(outcome.bundle.depot_keys[&43], "ab".repeat(32));
        assert!(
            outcome
                .trace
                .iter()
                .any(|entry| entry.provider == "community:caigamer_key"),
            "{:?}",
            outcome.trace
        );
    }

    #[test]
    fn archive_parser_extracts_set_appticket_from_lua() {
        let key = "ab".repeat(32);
        let lua = format!(
            "addappid(43,0,\"{key}\")\nsetAppticket(42, \"DEAD\")\nsetETicket(42, \"BEEF\")\nsetStat(42, \"76561198000000000\")\n"
        );
        let archive = zip_bytes(&[
            ("42_99.manifest", b"manifest-bytes"),
            ("42.lua", lua.as_bytes()),
        ]);
        let data = parse_archive("community:test", &archive, ArchiveLimits::default()).unwrap();
        assert_eq!(
            data.depot_keys.get(&43).map(String::as_str),
            Some(key.as_str())
        );
        assert_eq!(
            data.tickets.app_tickets.get(&42).map(String::as_str),
            Some("dead")
        );
        assert_eq!(
            data.tickets.etickets.get(&42).map(String::as_str),
            Some("beef")
        );
        assert_eq!(
            data.tickets.steam_ids.get(&42).map(String::as_str),
            Some("76561198000000000")
        );
    }
}
