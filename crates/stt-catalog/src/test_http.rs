use stt_platform::{WinHttpGetOptions, WinHttpTimeouts};
use stt_test_support::{HttpServer, Reply};

pub(super) const LUA: &str = "/lua/{app_id}.lua";

pub(super) fn guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn options(max_body_bytes: usize) -> WinHttpGetOptions {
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

pub(super) struct CatalogServer(HttpServer);

impl CatalogServer {
    pub(super) fn start<const N: usize>(routes: [(&str, Vec<u8>); N]) -> Self {
        let routes =
            routes.map(|(path, body)| (path.replace("{app_id}", "42"), Reply::new("200 OK", body)));
        Self(HttpServer::start(routes))
    }

    pub(super) fn template(&self, path: &str) -> &'static str {
        // 内置源要求静态模板, 只保留测试 URL, 监听和响应随用例释放.
        format!("{}{path}", self.0.base_url).leak()
    }
}
