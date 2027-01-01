//! 跟随 GitHub 资产重定向: 只允许 HTTPS 与白名单主机.

use std::time::Duration;

use crate::error::UpdateError;
use crate::Fetcher;
use stt_platform::{HttpError, HttpResponse};

pub const MAX_REDIRECT_HOPS: usize = 5;
const FETCH_ATTEMPTS: usize = 3;

pub fn get_with_retry(
    fetcher: &dyn Fetcher,
    url: &str,
    max_bytes: usize,
) -> Result<HttpResponse, UpdateError> {
    let mut last_error = None;
    for attempt in 0..FETCH_ATTEMPTS {
        match fetcher.get(url, max_bytes) {
            Ok(response) => return Ok(response),
            Err(source) => {
                let error = UpdateError::Http {
                    url: url.to_owned(),
                    source,
                };
                if attempt + 1 < FETCH_ATTEMPTS && is_retryable(&error) {
                    last_error = Some(error);
                    std::thread::sleep(Duration::from_millis(150 * (attempt as u64 + 1)));
                } else {
                    return Err(error);
                }
            }
        }
    }
    Err(last_error.unwrap_or(UpdateError::Redirect {
        url: url.to_owned(),
        reason: "request retries exhausted".to_owned(),
    }))
}

pub fn fetch_following_redirects_retry(
    fetcher: &dyn Fetcher,
    start_url: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, UpdateError> {
    let mut last_error = None;
    for attempt in 0..FETCH_ATTEMPTS {
        match fetch_following_redirects(fetcher, start_url, max_bytes) {
            Ok(body) => return Ok(body),
            Err(error) if attempt + 1 < FETCH_ATTEMPTS && is_retryable(&error) => {
                last_error = Some(error);
                std::thread::sleep(Duration::from_millis(150 * (attempt as u64 + 1)));
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or(UpdateError::Redirect {
        url: start_url.to_owned(),
        reason: "fetch retries exhausted".to_owned(),
    }))
}

fn is_retryable(error: &UpdateError) -> bool {
    match error {
        UpdateError::Http { source, .. } => {
            matches!(
                source,
                HttpError::Timeout { .. } | HttpError::Windows { .. }
            )
        }
        UpdateError::BadStatus { status, .. } => (500..600).contains(status),
        _ => false,
    }
}

pub fn fetch_following_redirects(
    fetcher: &dyn Fetcher,
    start_url: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, UpdateError> {
    let mut current = start_url.to_owned();
    for hop in 0..=MAX_REDIRECT_HOPS {
        let response = fetcher
            .get(&current, max_bytes)
            .map_err(|source| UpdateError::Http {
                url: current.clone(),
                source,
            })?;
        match response.status {
            200..=299 => {
                if response.body.len() > max_bytes {
                    return Err(UpdateError::Redirect {
                        url: current,
                        reason: "response body exceeds limit".to_owned(),
                    });
                }
                return Ok(response.body);
            }
            301 | 302 | 303 | 307 | 308 => {
                if hop == MAX_REDIRECT_HOPS {
                    return Err(UpdateError::Redirect {
                        url: current,
                        reason: "too many redirects".to_owned(),
                    });
                }
                let location = response.location.ok_or_else(|| UpdateError::Redirect {
                    url: current.clone(),
                    reason: "missing Location header".to_owned(),
                })?;
                current = resolve_location(&current, &location)?;
            }
            status => {
                return Err(UpdateError::BadStatus {
                    url: current,
                    status,
                })
            }
        }
    }
    Err(UpdateError::Redirect {
        url: start_url.to_owned(),
        reason: "too many redirects".to_owned(),
    })
}

fn resolve_location(current: &str, location: &str) -> Result<String, UpdateError> {
    let location = location.trim();
    if location.is_empty() {
        return Err(UpdateError::Redirect {
            url: current.to_owned(),
            reason: "empty Location".to_owned(),
        });
    }
    if location.starts_with("https://") {
        validate_allowed_url(location)?;
        return Ok(location.to_owned());
    }
    if location.starts_with("http://") {
        return Err(UpdateError::Redirect {
            url: location.to_owned(),
            reason: "redirect must use https".to_owned(),
        });
    }
    if let Some(rest) = location.strip_prefix("//") {
        let url = format!("https://{rest}");
        validate_allowed_url(&url)?;
        return Ok(url);
    }
    if location.starts_with('/') {
        let scheme_end = current.find("://").ok_or_else(|| UpdateError::Redirect {
            url: current.to_owned(),
            reason: "current URL has no scheme".to_owned(),
        })?;
        let host_start = scheme_end + 3;
        let host_end = current[host_start..]
            .find('/')
            .map_or(current.len(), |offset| host_start + offset);
        let url = format!("https://{}{}", &current[host_start..host_end], location);
        validate_allowed_url(&url)?;
        return Ok(url);
    }
    Err(UpdateError::Redirect {
        url: location.to_owned(),
        reason: "redirect Location must be absolute or root-relative".to_owned(),
    })
}

fn validate_allowed_url(url: &str) -> Result<(), UpdateError> {
    let reject = |reason: &str| UpdateError::Redirect {
        url: url.to_owned(),
        reason: reason.to_owned(),
    };
    if !url.starts_with("https://") {
        return Err(reject("redirect must use https"));
    }
    if url.bytes().any(|b| b <= b' ' || b == b'\\' || b == 0x7f) {
        return Err(reject("redirect URL contains control or whitespace"));
    }
    let rest = &url["https://".len()..];
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    if authority.contains('@') {
        return Err(reject("userinfo is not allowed"));
    }
    let host = match authority.rsplit_once(':') {
        Some((host, port)) => {
            if port != "443" || host.contains(':') {
                return Err(reject("non-default port is not allowed"));
            }
            host
        }
        None => authority,
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return Err(reject("empty host"));
    }
    if host == "github.com" {
        if !path.starts_with("/SteamToolsProject/SteamTools/releases/") {
            return Err(reject("unexpected github.com path"));
        }
        return Ok(());
    }
    if host.ends_with(".githubusercontent.com") {
        return Ok(());
    }
    Err(reject("host not in allowlist"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{ok, redirect, FakeFetcher};

    fn start() -> String {
        crate::asset_url("v0.3.3", crate::CHECKSUMS_FILE_NAME)
    }

    #[test]
    fn follows_absolute_and_root_relative_redirects() {
        let start = start();
        let cdn =
            "https://release-assets.githubusercontent.com/github-production-release-asset/1/abc";
        let relative = "/SteamToolsProject/SteamTools/releases/download/v0.3.3/other.txt";
        let resolved = format!("https://github.com{relative}");
        for (location, target) in [(cdn, cdn), (relative, resolved.as_str())] {
            let fetcher = FakeFetcher::new([
                (start.clone(), redirect(location)),
                (target.to_owned(), ok(b"ok")),
            ]);
            let body = fetch_following_redirects(&fetcher, &start, 1024)
                .unwrap_or_else(|error| panic!("{location}: {error}"));
            assert_eq!(body, b"ok", "{location}");
        }
    }

    #[test]
    fn rejects_untrusted_host_and_plain_http() {
        let start = start();
        for location in [
            "https://evil.example/checksums.sha256",
            "http://github.com/SteamToolsProject/SteamTools/releases/download/v1/checksums.sha256",
        ] {
            let fetcher = FakeFetcher::new([(start.clone(), redirect(location))]);
            let result = fetch_following_redirects(&fetcher, &start, 1024);
            assert!(
                matches!(result, Err(UpdateError::Redirect { .. })),
                "{location}: {result:?}"
            );
        }
    }

    #[test]
    fn caps_redirect_hops() {
        let url = |i: usize| format!("https://objects.githubusercontent.com/asset/{i}");
        let mut responses = std::collections::HashMap::new();
        for i in 0..=MAX_REDIRECT_HOPS {
            responses.insert(url(i), redirect(&url(i + 1)));
        }
        responses.insert(url(MAX_REDIRECT_HOPS + 1), ok(b"ok"));
        let fetcher = FakeFetcher::new(responses);
        // 同一条链从第二站出发恰好到达上限, 从第一站出发则多跳一次.
        assert_eq!(
            fetch_following_redirects(&fetcher, &url(1), 1024).unwrap(),
            b"ok"
        );
        assert!(matches!(
            fetch_following_redirects(&fetcher, &url(0), 1024),
            Err(UpdateError::Redirect { url: rejected, .. }) if rejected == url(MAX_REDIRECT_HOPS)
        ));
    }
}
