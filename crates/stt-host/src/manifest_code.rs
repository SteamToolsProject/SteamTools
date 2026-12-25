//! request code 解析与有界后台 worker.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use stt_config::{
    ConfigState, LuaHttpClient, LuaHttpErrorKind, LuaHttpMethod, LuaHttpRequest, LuaHttpResponse,
    LuaManifestCodeErrorKind, LuaManifestCodeExecutor, ManifestSection,
};
use stt_steamclient::{
    ManifestCodeFailureKind, ManifestCodeProvider, ManifestCodeProviderResult, ManifestCodeRequest,
    ManifestCodeResolution, ManifestCodeResolverChain, ManifestCodeStage, ManifestCodeTraceEntry,
    ManifestCodeTraceOutcome, ManifestCodeUnresolved,
};

const QUEUE_CAPACITY: usize = 16;
const MAX_HTTP_RESPONSE_BYTES: usize = 16 * 1024;
const MAX_LUA_HTTP_RESPONSE_BYTES: usize = 1024 * 1024;
/// 一次取码 (含全部回退) 的总时间预算.
const RESOLVE_BUDGET_MS: u64 = 15_000;
/// 失败上游的冷却时间.
const PROVIDER_COOLDOWN_MS: u64 = 60_000;

pub(super) fn spawn_resolver_worker(steam_root: &Path, state: &ConfigState) {
    let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
    if !stt_steamclient::register_manifest_code_worker(sender) {
        super::append_host_log(steam_root, "request_code_worker=already_registered");
        return;
    }

    let root = steam_root.to_path_buf();
    let state = state.clone();
    let spawn = std::thread::Builder::new()
        .name("manifest-code-worker".into())
        .spawn(move || {
            while let Ok(work) = receiver.recv() {
                match resolve_once(&root, &state, work.request) {
                    Ok(resolution) => {
                        let source = resolution.source.clone();
                        let trace = trace_text(&resolution.trace);
                        let outcome = stt_steamclient::complete_manifest_code_work(
                            work,
                            resolution.request_code,
                        );
                        super::append_host_log(
                            &root,
                            &format!(
                                "request_code=resolved source={source} trace={trace} state={outcome:?}"
                            ),
                        );
                    }
                    Err(error) => {
                        stt_steamclient::cancel_manifest_code_work(work);
                        super::append_host_log(
                            &root,
                            &format!("request_code=unresolved trace={}", trace_text(&error.trace)),
                        );
                    }
                }
            }
        });
    match spawn {
        Ok(_) => super::append_host_log(
            steam_root,
            &format!("request_code_worker=ready queue_capacity={QUEUE_CAPACITY}"),
        ),
        Err(error) => super::append_host_log(
            steam_root,
            &format!("request_code_worker=spawn_err {error}"),
        ),
    }
}

fn resolve_once(
    steam_root: &Path,
    state: &ConfigState,
    request: ManifestCodeRequest,
) -> Result<ManifestCodeResolution, ManifestCodeUnresolved> {
    let config = state.host().manifest;
    let lua = load_lua_executor(steam_root, &config);
    let lua_extended = lua.as_ref().map(|executor| LuaManifestProvider {
        executor: Arc::clone(executor),
        stage: ManifestCodeStage::LuaExtended,
    });
    let lua_basic = lua.as_ref().map(|executor| LuaManifestProvider {
        executor: Arc::clone(executor),
        stage: ManifestCodeStage::LuaBasic,
    });
    // 配置源优先, 其余内置源回退.
    let http = HttpManifestChain::for_config(&config);
    ManifestCodeResolverChain::new(
        lua_extended
            .as_ref()
            .map(|provider| provider as &dyn ManifestCodeProvider),
        lua_basic
            .as_ref()
            .map(|provider| provider as &dyn ManifestCodeProvider),
        Some(&http),
    )
    .resolve(request)
}

/// 入库后预检: 逐个解析 request code, 返回 (成功数, 失败数). 最多查 32 个 depot.
pub(super) fn preflight_request_codes(
    steam_root: &Path,
    state: &ConfigState,
    app_id: stt_core::AppId,
    targets: &[(stt_core::DepotId, u64)],
) -> (usize, usize) {
    let mut ok = 0usize;
    let mut fail = 0usize;
    for &(depot_id, manifest_gid) in targets.iter().take(32) {
        let request = ManifestCodeRequest {
            app_id: Some(app_id),
            depot_id: Some(depot_id),
            manifest_gid,
        };
        match resolve_once(steam_root, state, request) {
            Ok(_) => ok += 1,
            Err(_) => fail += 1,
        }
    }
    (ok, fail)
}

fn load_lua_executor(
    steam_root: &Path,
    config: &ManifestSection,
) -> Option<Arc<LuaManifestCodeExecutor>> {
    let source =
        std::fs::read_to_string(ConfigState::default_lua_dir(steam_root).join("manifest.lua"))
            .ok()?;
    let client: Arc<dyn LuaHttpClient> = Arc::new(ManifestLuaHttpClient {
        options: request_options(config, MAX_LUA_HTTP_RESPONSE_BYTES),
    });
    LuaManifestCodeExecutor::new(source, Some(client))
        .ok()
        .map(Arc::new)
}

struct LuaManifestProvider {
    executor: Arc<LuaManifestCodeExecutor>,
    stage: ManifestCodeStage,
}

impl ManifestCodeProvider for LuaManifestProvider {
    fn id(&self) -> &str {
        match self.stage {
            ManifestCodeStage::LuaExtended => "lua_ex",
            ManifestCodeStage::LuaBasic => "lua",
            ManifestCodeStage::Http => unreachable!("HTTP has a separate provider"),
        }
    }

    fn resolve(&self, request: ManifestCodeRequest) -> ManifestCodeProviderResult {
        let result = match self.stage {
            ManifestCodeStage::LuaExtended => {
                let (Some(app_id), Some(depot_id)) = (request.app_id, request.depot_id) else {
                    return Ok(None);
                };
                self.executor
                    .resolve_extended(app_id, depot_id, request.manifest_gid)
            }
            ManifestCodeStage::LuaBasic => self.executor.resolve_basic(request.manifest_gid),
            ManifestCodeStage::Http => unreachable!("HTTP has a separate provider"),
        };
        result.map_err(map_lua_error)
    }
}

fn map_lua_error(error: LuaManifestCodeErrorKind) -> ManifestCodeFailureKind {
    match error {
        LuaManifestCodeErrorKind::Unavailable => ManifestCodeFailureKind::Unavailable,
        LuaManifestCodeErrorKind::Rejected => ManifestCodeFailureKind::Rejected,
        LuaManifestCodeErrorKind::InvalidResponse => ManifestCodeFailureKind::InvalidResponse,
        LuaManifestCodeErrorKind::Internal => ManifestCodeFailureKind::Internal,
    }
}

#[derive(Debug, Clone, Copy)]
enum HttpResponseFormat {
    PlainDecimal,
    SteamRunJson,
}

/// 内置源, 顺序即回退顺位, 缺 user_agent 会 403.
struct HttpSource {
    name: &'static str,
    url_template: &'static str,
    format: HttpResponseFormat,
    user_agent: Option<&'static str>,
}

const HTTP_SOURCES: &[HttpSource] = &[
    HttpSource {
        name: "20770407",
        url_template: "https://20770407.xyz/manifest/{depot_id}/{manifest_gid}",
        format: HttpResponseFormat::PlainDecimal,
        user_agent: None,
    },
    HttpSource {
        name: "manifestdex",
        url_template: "https://manifest.manifestdex.com/{manifest_gid}",
        format: HttpResponseFormat::PlainDecimal,
        user_agent: Some("ManifestDeX/1.0"),
    },
    HttpSource {
        name: "wudrm",
        url_template: "http://gmrc.wudrm.com/manifest/{manifest_gid}",
        format: HttpResponseFormat::PlainDecimal,
        user_agent: None,
    },
    HttpSource {
        name: "steamrun",
        url_template: "https://manifest.steam.run/api/manifest/{manifest_gid}",
        format: HttpResponseFormat::SteamRunJson,
        user_agent: None,
    },
    HttpSource {
        name: "opensteamtool",
        url_template: "https://manifest.opensteamtool.com/{manifest_gid}",
        format: HttpResponseFormat::PlainDecimal,
        user_agent: None,
    },
];

struct HttpManifestProvider {
    id: String,
    /// 冷却表键, 非内置源为空.
    health_key: &'static str,
    url_template: String,
    format: HttpResponseFormat,
    user_agent: Option<String>,
    needs_depot: bool,
    options: stt_platform::WinHttpGetOptions,
}

impl HttpManifestProvider {
    fn from_named(id: &str, config: &ManifestSection) -> Option<Self> {
        let source = HTTP_SOURCES.iter().find(|source| source.name == id)?;
        Some(Self {
            id: source.name.to_owned(),
            health_key: source.name,
            url_template: source.url_template.to_owned(),
            format: source.format,
            user_agent: source.user_agent.map(str::to_owned),
            needs_depot: source.url_template.contains("{depot_id}"),
            options: stt_platform::WinHttpGetOptions {
                timeouts: timeouts(config),
                max_body_bytes: MAX_HTTP_RESPONSE_BYTES,
            },
        })
    }

    #[cfg(test)]
    fn new_for_test(
        id: &str,
        url_template: String,
        format: HttpResponseFormat,
        user_agent: Option<&str>,
        options: stt_platform::WinHttpGetOptions,
    ) -> Self {
        let health_key = HTTP_SOURCES
            .iter()
            .find(|source| source.name == id)
            .map_or("", |source| source.name);
        Self {
            id: id.to_owned(),
            health_key,
            needs_depot: url_template.contains("{depot_id}"),
            url_template,
            format,
            user_agent: user_agent.map(str::to_owned),
            options,
        }
    }

    fn build_url(&self, request: ManifestCodeRequest) -> Option<String> {
        if self.needs_depot && request.depot_id.is_none() {
            return None;
        }
        if self.url_template.is_empty() {
            return None;
        }
        let mut url = self
            .url_template
            .replace("{manifest_gid}", &request.manifest_gid.to_string());
        if let Some(depot_id) = request.depot_id {
            url = url.replace("{depot_id}", &depot_id.to_string());
        }
        Some(url)
    }

    #[cfg(test)]
    fn try_fetch(&self, request: ManifestCodeRequest) -> ManifestCodeProviderResult {
        self.try_fetch_with_timeouts(request, self.options.timeouts)
    }

    fn try_fetch_with_timeouts(
        &self,
        request: ManifestCodeRequest,
        timeouts: stt_platform::WinHttpTimeouts,
    ) -> ManifestCodeProviderResult {
        let Some(url) = self.build_url(request) else {
            return Ok(None);
        };
        let mut headers = Vec::with_capacity(usize::from(self.user_agent.is_some()));
        if let Some(user_agent) = &self.user_agent {
            headers.push(("User-Agent".to_owned(), user_agent.clone()));
        }
        let options = stt_platform::WinHttpRequestOptions {
            timeouts,
            max_request_body_bytes: 0,
            max_response_body_bytes: self.options.max_body_bytes,
        };
        let response = stt_platform::winhttp_request(
            stt_platform::HttpMethod::Get,
            &url,
            &headers,
            &[],
            options,
        )
        .map_err(map_http_error)?;
        if response.status != 200 {
            return Err(ManifestCodeFailureKind::Rejected);
        }
        parse_http_response(self.format, &response.body).map(Some)
    }
}

#[derive(Default)]
struct ProviderHealth {
    dead_until: Option<Instant>,
    ok_seq: u64,
}

/// 跨请求共享的失败冷却表, 键是内置源名.
#[derive(Default)]
struct HealthTracker {
    entries: HashMap<&'static str, ProviderHealth>,
    last_preferred: Option<&'static str>,
    last_failover: Option<bool>,
}

impl HealthTracker {
    /// 配置变更时清掉不再可信的冷却结论.
    fn sync(&mut self, preferred: Option<&'static str>, failover: bool) {
        if self.last_failover != Some(failover) {
            self.last_failover = Some(failover);
            for entry in self.entries.values_mut() {
                entry.dead_until = None;
            }
        }
        if self.last_preferred != preferred {
            self.last_preferred = preferred;
            if let Some(name) = preferred {
                let entry = self.entries.entry(name).or_default();
                entry.dead_until = None;
                entry.ok_seq += 1;
            }
        }
    }

    fn is_cooling_down(&self, name: &str, now: Instant) -> bool {
        self.entries
            .get(name)
            .and_then(|entry| entry.dead_until)
            .is_some_and(|dead| dead > now)
    }

    fn ok_seq(&self, name: &str) -> u64 {
        self.entries.get(name).map_or(0, |entry| entry.ok_seq)
    }

    fn mark_failed(&mut self, name: &'static str, seq: u64, now: Instant) {
        let entry = self.entries.entry(name).or_default();
        // 采样后已有成功到达, 这次失败描述的是过期状态.
        if entry.ok_seq != seq {
            return;
        }
        entry.dead_until = Some(now + Duration::from_millis(PROVIDER_COOLDOWN_MS));
    }

    fn record_success(&mut self, name: &'static str) {
        let entry = self.entries.entry(name).or_default();
        entry.ok_seq += 1;
        entry.dead_until = None;
    }
}

fn global_health() -> Arc<Mutex<HealthTracker>> {
    static HEALTH: OnceLock<Arc<Mutex<HealthTracker>>> = OnceLock::new();
    Arc::clone(HEALTH.get_or_init(|| Arc::new(Mutex::new(HealthTracker::default()))))
}

fn lock_health(health: &Mutex<HealthTracker>) -> std::sync::MutexGuard<'_, HealthTracker> {
    health
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn clamp_timeouts(
    base: stt_platform::WinHttpTimeouts,
    budget_ms: u128,
) -> stt_platform::WinHttpTimeouts {
    let cap = |value: u32| -> u32 {
        let budget = u32::try_from(budget_ms).unwrap_or(u32::MAX);
        value.min(budget).max(1)
    };
    stt_platform::WinHttpTimeouts {
        resolve_ms: cap(base.resolve_ms),
        connect_ms: cap(base.connect_ms),
        send_ms: cap(base.send_ms),
        receive_ms: cap(base.receive_ms),
    }
}

/// 配置源优先, 失败按顺位回退; 冷却中的源跳过, 全程共享时间预算.
struct HttpManifestChain {
    providers: Vec<HttpManifestProvider>,
    hit_index: AtomicUsize,
    health: Arc<Mutex<HealthTracker>>,
}

impl HttpManifestChain {
    fn for_config(config: &ManifestSection) -> Self {
        Self::for_config_with_health(config, global_health())
    }

    fn for_config_with_health(config: &ManifestSection, health: Arc<Mutex<HealthTracker>>) -> Self {
        let preferred = HTTP_SOURCES
            .iter()
            .find(|source| source.name == config.url)
            .map(|source| source.name);
        let mut providers = Vec::with_capacity(HTTP_SOURCES.len());
        if let Some(source) =
            preferred.and_then(|name| HttpManifestProvider::from_named(name, config))
        {
            providers.push(source);
        }
        if config.failover {
            for source in HTTP_SOURCES {
                if Some(source.name) == preferred {
                    continue;
                }
                if let Some(provider) = HttpManifestProvider::from_named(source.name, config) {
                    providers.push(provider);
                }
            }
        }
        lock_health(&health).sync(preferred, config.failover);
        Self {
            providers,
            hit_index: AtomicUsize::new(0),
            health,
        }
    }

    #[cfg(test)]
    fn provider_ids(&self) -> Vec<&str> {
        self.providers
            .iter()
            .map(|provider| provider.id.as_str())
            .collect()
    }

    #[cfg(test)]
    fn from_providers_for_test(
        providers: Vec<HttpManifestProvider>,
        health: Arc<Mutex<HealthTracker>>,
    ) -> Self {
        Self {
            providers,
            hit_index: AtomicUsize::new(0),
            health,
        }
    }
}

impl ManifestCodeProvider for HttpManifestChain {
    fn id(&self) -> &str {
        let index = self
            .hit_index
            .load(Ordering::Relaxed)
            .min(self.providers.len().saturating_sub(1));
        self.providers
            .get(index)
            .map(|provider| provider.id.as_str())
            .unwrap_or("http")
    }

    fn resolve(&self, request: ManifestCodeRequest) -> ManifestCodeProviderResult {
        if self.providers.is_empty() {
            return Ok(None);
        }
        let deadline = Instant::now() + Duration::from_millis(RESOLVE_BUDGET_MS);
        let mut last_error = ManifestCodeFailureKind::Unavailable;
        for (index, provider) in self.providers.iter().enumerate() {
            if provider.needs_depot && request.depot_id.is_none() {
                continue;
            }
            let now = Instant::now();
            if lock_health(&self.health).is_cooling_down(provider.id.as_str(), now) {
                continue;
            }
            let remaining_ms = deadline.saturating_duration_since(now).as_millis();
            if remaining_ms == 0 {
                break;
            }
            let seq = lock_health(&self.health).ok_seq(provider.health_key);
            let timeouts = clamp_timeouts(provider.options.timeouts, remaining_ms);
            match provider.try_fetch_with_timeouts(request, timeouts) {
                Ok(Some(code)) => {
                    lock_health(&self.health).record_success(provider.health_key);
                    self.hit_index.store(index, Ordering::Relaxed);
                    return Ok(Some(code));
                }
                Ok(None) => {}
                Err(error) => {
                    if !provider.health_key.is_empty() {
                        lock_health(&self.health).mark_failed(
                            provider.health_key,
                            seq,
                            Instant::now(),
                        );
                    }
                    last_error = error;
                }
            }
        }
        Err(last_error)
    }
}

fn parse_http_response(
    format: HttpResponseFormat,
    body: &[u8],
) -> Result<u64, ManifestCodeFailureKind> {
    match format {
        HttpResponseFormat::PlainDecimal => parse_decimal(body),
        HttpResponseFormat::SteamRunJson => {
            let value: serde_json::Value = serde_json::from_slice(body)
                .map_err(|_| ManifestCodeFailureKind::InvalidResponse)?;
            let content = value
                .get("content")
                .and_then(serde_json::Value::as_str)
                .ok_or(ManifestCodeFailureKind::InvalidResponse)?;
            parse_decimal(content.as_bytes())
        }
    }
}

fn parse_decimal(body: &[u8]) -> Result<u64, ManifestCodeFailureKind> {
    // 部分源带首尾空白.
    let body = trim_ascii(body);
    if body.is_empty() || !body.iter().all(u8::is_ascii_digit) {
        return Err(ManifestCodeFailureKind::InvalidResponse);
    }
    let text = std::str::from_utf8(body).map_err(|_| ManifestCodeFailureKind::InvalidResponse)?;
    text.parse::<u64>()
        .ok()
        .filter(|code| *code != 0)
        .ok_or(ManifestCodeFailureKind::InvalidResponse)
}

fn trim_ascii(body: &[u8]) -> &[u8] {
    let start = body
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(body.len());
    let end = body
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |index| index + 1);
    &body[start..end]
}

fn map_http_error(error: stt_platform::HttpError) -> ManifestCodeFailureKind {
    match error {
        stt_platform::HttpError::Timeout { .. } => ManifestCodeFailureKind::Timeout,
        stt_platform::HttpError::ResponseTooLarge { .. } => {
            ManifestCodeFailureKind::InvalidResponse
        }
        stt_platform::HttpError::Windows { .. } => ManifestCodeFailureKind::Unavailable,
        stt_platform::HttpError::InvalidUrl(_)
        | stt_platform::HttpError::InvalidOptions(_)
        | stt_platform::HttpError::RequestTooLarge { .. } => ManifestCodeFailureKind::Internal,
    }
}

struct ManifestLuaHttpClient {
    options: stt_platform::WinHttpRequestOptions,
}

impl LuaHttpClient for ManifestLuaHttpClient {
    fn execute(&self, request: LuaHttpRequest) -> Result<LuaHttpResponse, LuaHttpErrorKind> {
        let method = match request.method {
            LuaHttpMethod::Get => stt_platform::HttpMethod::Get,
            LuaHttpMethod::Post => stt_platform::HttpMethod::Post,
        };
        let response = stt_platform::winhttp_request(
            method,
            &request.url,
            &request.headers,
            &request.body,
            self.options,
        )
        .map_err(map_lua_http_error)?;
        Ok(LuaHttpResponse {
            status: response.status,
            body: response.body,
        })
    }
}

fn map_lua_http_error(error: stt_platform::HttpError) -> LuaHttpErrorKind {
    match error {
        stt_platform::HttpError::Timeout { .. } => LuaHttpErrorKind::Timeout,
        stt_platform::HttpError::RequestTooLarge { .. } => LuaHttpErrorKind::RequestTooLarge,
        stt_platform::HttpError::ResponseTooLarge { .. } => LuaHttpErrorKind::ResponseTooLarge,
        stt_platform::HttpError::InvalidUrl(_) | stt_platform::HttpError::InvalidOptions(_) => {
            LuaHttpErrorKind::InvalidRequest
        }
        stt_platform::HttpError::Windows { .. } => LuaHttpErrorKind::Unavailable,
    }
}

fn request_options(
    config: &ManifestSection,
    max_response_body_bytes: usize,
) -> stt_platform::WinHttpRequestOptions {
    stt_platform::WinHttpRequestOptions {
        timeouts: timeouts(config),
        max_request_body_bytes: 256 * 1024,
        max_response_body_bytes,
    }
}

fn timeouts(config: &ManifestSection) -> stt_platform::WinHttpTimeouts {
    stt_platform::WinHttpTimeouts {
        resolve_ms: config.timeout_resolve_ms,
        connect_ms: config.timeout_connect_ms,
        send_ms: config.timeout_send_ms,
        receive_ms: config.timeout_recv_ms,
    }
}

fn trace_text(trace: &[ManifestCodeTraceEntry]) -> String {
    trace
        .iter()
        .map(|entry| {
            let outcome = match entry.outcome {
                ManifestCodeTraceOutcome::Hit => "hit".to_owned(),
                ManifestCodeTraceOutcome::Miss => "miss".to_owned(),
                ManifestCodeTraceOutcome::Failed(kind) => format!("failed:{kind:?}"),
            };
            format!("{}:{:?}:{outcome}", entry.provider, entry.stage)
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    fn request() -> ManifestCodeRequest {
        ManifestCodeRequest {
            app_id: Some(10),
            depot_id: Some(20),
            manifest_gid: 30,
        }
    }

    #[test]
    fn provider_formats_are_strict() {
        assert_eq!(
            parse_http_response(HttpResponseFormat::PlainDecimal, b"123"),
            Ok(123)
        );
        assert_eq!(
            parse_http_response(HttpResponseFormat::SteamRunJson, br#"{"content":"456"}"#),
            Ok(456)
        );
        // 带尾部换行也应解析成功.
        assert_eq!(
            parse_http_response(HttpResponseFormat::PlainDecimal, b"123\n"),
            Ok(123)
        );
        assert!(
            parse_http_response(HttpResponseFormat::SteamRunJson, br#"{"content":456}"#).is_err()
        );
        assert!(parse_http_response(HttpResponseFormat::PlainDecimal, b"0").is_err());
    }

    #[test]
    fn http_provider_uses_bounded_transport() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let read = stream.read(&mut request).unwrap();
            assert!(String::from_utf8_lossy(&request[..read]).contains("GET /30 "));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n123")
                .unwrap();
        });
        let provider = HttpManifestProvider::new_for_test(
            "test",
            format!("http://127.0.0.1:{port}/{{manifest_gid}}"),
            HttpResponseFormat::PlainDecimal,
            None,
            stt_platform::WinHttpGetOptions {
                timeouts: stt_platform::WinHttpTimeouts::default(),
                max_body_bytes: 16,
            },
        );

        assert_eq!(provider.try_fetch(request()), Ok(Some(123)));
        server.join().unwrap();
    }

    #[test]
    fn manifestdex_sends_required_user_agent() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let read = stream.read(&mut request).unwrap();
            let text = String::from_utf8_lossy(&request[..read]).into_owned();
            assert!(
                text.contains("User-Agent: ManifestDeX/1.0"),
                "missing required user agent: {text}"
            );
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n456")
                .unwrap();
        });
        let provider = HttpManifestProvider::new_for_test(
            "manifestdex",
            format!("http://127.0.0.1:{port}/{{manifest_gid}}"),
            HttpResponseFormat::PlainDecimal,
            Some("ManifestDeX/1.0"),
            stt_platform::WinHttpGetOptions {
                timeouts: stt_platform::WinHttpTimeouts::default(),
                max_body_bytes: 16,
            },
        );

        assert_eq!(provider.try_fetch(request()), Ok(Some(456)));
        server.join().unwrap();
        assert_eq!(HTTP_SOURCES[0].name, "20770407");
    }

    #[test]
    fn lua_extended_then_basic_precedes_http() {
        let root = tempfile::tempdir().unwrap();
        let lua_dir = ConfigState::default_lua_dir(root.path());
        std::fs::create_dir_all(&lua_dir).unwrap();
        std::fs::write(
            lua_dir.join("manifest.lua"),
            r#"
function fetch_manifest_code_ex(app_id, depot_id, gid) return nil end
function fetch_manifest_code(gid) return "789" end
"#,
        )
        .unwrap();
        let state = ConfigState::new();

        let resolution = resolve_once(root.path(), &state, request()).unwrap();

        assert_eq!(resolution.request_code, 789);
        assert_eq!(resolution.source, "lua");
        assert_eq!(resolution.trace.len(), 2);
        assert_eq!(resolution.trace[0].stage, ManifestCodeStage::LuaExtended);
        assert_eq!(resolution.trace[1].stage, ManifestCodeStage::LuaBasic);
    }

    #[test]
    fn builtin_sources_match_failover_order() {
        let names: Vec<_> = HTTP_SOURCES.iter().map(|source| source.name).collect();
        assert_eq!(
            names,
            [
                "20770407",
                "manifestdex",
                "wudrm",
                "steamrun",
                "opensteamtool"
            ]
        );
    }

    #[test]
    fn depot_source_builds_path_and_skips_without_depot() {
        let provider = HttpManifestProvider::from_named("20770407", &ManifestSection::default())
            .expect("20770407 source");
        let with_depot = ManifestCodeRequest {
            app_id: Some(10),
            depot_id: Some(20),
            manifest_gid: 30,
        };
        assert_eq!(
            provider.build_url(with_depot).as_deref(),
            Some("https://20770407.xyz/manifest/20/30")
        );
        let without_depot = ManifestCodeRequest {
            app_id: Some(10),
            depot_id: None,
            manifest_gid: 30,
        };
        assert_eq!(provider.build_url(without_depot), None);
    }

    #[test]
    fn failover_disabled_keeps_only_preferred_source() {
        let config = ManifestSection {
            url: "wudrm".into(),
            failover: false,
            ..ManifestSection::default()
        };
        let health = Arc::new(Mutex::new(HealthTracker::default()));
        let chain = HttpManifestChain::for_config_with_health(&config, health);
        assert_eq!(chain.provider_ids(), ["wudrm"]);
    }

    #[test]
    fn failover_order_starts_at_preferred_then_table_order() {
        let config = ManifestSection {
            url: "wudrm".into(),
            ..ManifestSection::default()
        };
        let health = Arc::new(Mutex::new(HealthTracker::default()));
        let chain = HttpManifestChain::for_config_with_health(&config, health);
        assert_eq!(
            chain.provider_ids(),
            [
                "wudrm",
                "20770407",
                "manifestdex",
                "steamrun",
                "opensteamtool"
            ]
        );
    }

    #[test]
    fn failed_provider_cools_down_and_success_clears_it() {
        let mut tracker = HealthTracker::default();
        let now = Instant::now();
        let seq = tracker.ok_seq("20770407");
        tracker.mark_failed("20770407", seq, now);
        assert!(tracker.is_cooling_down("20770407", now + Duration::from_secs(59)));
        assert!(!tracker.is_cooling_down("20770407", now + Duration::from_secs(61)));
        // 采样后已有成功, 过期失败不再写入冷却.
        tracker.record_success("20770407");
        tracker.mark_failed("20770407", seq, now);
        assert!(!tracker.is_cooling_down("20770407", now));
    }

    #[test]
    fn toggle_and_preferred_switch_clear_cooldown() {
        let mut tracker = HealthTracker::default();
        let now = Instant::now();
        tracker.sync(Some("manifestdex"), true);
        let seq = tracker.ok_seq("manifestdex");
        tracker.mark_failed("manifestdex", seq, now);
        assert!(tracker.is_cooling_down("manifestdex", now));
        tracker.sync(Some("manifestdex"), false);
        assert!(!tracker.is_cooling_down("manifestdex", now));

        let seq = tracker.ok_seq("wudrm");
        tracker.mark_failed("wudrm", seq, now);
        tracker.sync(Some("wudrm"), false);
        assert!(!tracker.is_cooling_down("wudrm", now));
    }

    #[test]
    fn timeout_budget_is_clamped_to_remaining_ms() {
        let base = stt_platform::WinHttpTimeouts::default();
        let clamped = clamp_timeouts(base, 120);
        assert_eq!(clamped.resolve_ms, 120);
        assert_eq!(clamped.connect_ms, 120);
        assert_eq!(clamped.send_ms, 120);
        assert_eq!(clamped.receive_ms, 120);
        let floor = clamp_timeouts(base, 0);
        assert_eq!(floor.send_ms, 1);
    }

    #[test]
    fn chain_fails_over_to_next_source_and_cools_failed_one() {
        let first = TcpListener::bind("127.0.0.1:0").unwrap();
        let first_port = first.local_addr().unwrap().port();
        let first_server = std::thread::spawn(move || {
            let (mut stream, _) = first.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            stream
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });
        let second = TcpListener::bind("127.0.0.1:0").unwrap();
        let second_port = second.local_addr().unwrap().port();
        let second_server = std::thread::spawn(move || {
            let (mut stream, _) = second.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n456")
                .unwrap();
        });
        let options = stt_platform::WinHttpGetOptions {
            timeouts: stt_platform::WinHttpTimeouts::default(),
            max_body_bytes: 16,
        };
        let providers = vec![
            HttpManifestProvider::new_for_test(
                "20770407",
                format!("http://127.0.0.1:{first_port}/{{manifest_gid}}"),
                HttpResponseFormat::PlainDecimal,
                None,
                options,
            ),
            HttpManifestProvider::new_for_test(
                "manifestdex",
                format!("http://127.0.0.1:{second_port}/{{manifest_gid}}"),
                HttpResponseFormat::PlainDecimal,
                None,
                options,
            ),
        ];
        let health = Arc::new(Mutex::new(HealthTracker::default()));
        let chain = HttpManifestChain::from_providers_for_test(providers, Arc::clone(&health));

        assert_eq!(chain.resolve(request()), Ok(Some(456)));
        assert_eq!(chain.id(), "manifestdex");
        assert!(lock_health(&health).is_cooling_down("20770407", Instant::now()));
        first_server.join().unwrap();
        second_server.join().unwrap();
    }
}
