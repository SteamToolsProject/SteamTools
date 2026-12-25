//! 云存档回环 HTTP 传输: Steam 客户端向 127.0.0.1 上传/下载存档文件.
//!
//! 只监听回环地址, 不校验来源; 路由与 Steam `CloudRedirect` 的回环传输一致:
//! PUT `/upload/<account>/<app>/<encoded name>`, GET `/download/<account>/<app>/<encoded name>`.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::store;

pub(crate) const MAX_UPLOAD_BYTES: usize = 256 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_WORKERS: usize = 32;
const READ_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct HttpServer {
    port: u16,
    running: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl HttpServer {
    pub(crate) fn start(root: PathBuf) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let running = Arc::new(AtomicBool::new(true));
        let thread_running = Arc::clone(&running);
        let workers = Arc::new(AtomicUsize::new(0));
        let join = thread::Builder::new()
            .name("stt-cloud-http".into())
            .spawn(move || accept_loop(listener, root, thread_running, workers))?;
        Ok(Self {
            port,
            running,
            join: Some(join),
        })
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn accept_loop(
    listener: TcpListener,
    root: PathBuf,
    running: Arc<AtomicBool>,
    workers: Arc<AtomicUsize>,
) {
    while running.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if workers.fetch_add(1, Ordering::SeqCst) >= MAX_WORKERS {
                    workers.fetch_sub(1, Ordering::SeqCst);
                    let mut stream = stream;
                    write_status(&mut stream, "503 Service Unavailable");
                    continue;
                }
                let worker_root = root.clone();
                let worker_count = Arc::clone(&workers);
                let spawned = thread::Builder::new()
                    .name("stt-cloud-http-conn".into())
                    .spawn(move || {
                        handle_connection(stream, &worker_root);
                        worker_count.fetch_sub(1, Ordering::SeqCst);
                    });
                if spawned.is_err() {
                    workers.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

enum RequestBody {
    /// PUT 已读到的完整 body.
    Upload(Vec<u8>),
    /// 长度超限或未收全.
    Rejected,
}

struct RequestHead {
    method: String,
    target: String,
    header_end: usize,
    buffer: Vec<u8>,
    content_length: Option<usize>,
}

fn handle_connection(mut stream: TcpStream, root: &Path) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));

    let Some(head) = read_request_head(&mut stream) else {
        return;
    };
    let already_read = head.buffer[head.header_end..].to_vec();
    let body = match head.method.as_str() {
        "PUT" => match read_upload_body(&mut stream, head.content_length, already_read) {
            RequestBody::Upload(body) => body,
            RequestBody::Rejected => {
                let status = if head
                    .content_length
                    .is_some_and(|len| len > MAX_UPLOAD_BYTES)
                {
                    "413 Payload Too Large"
                } else {
                    "400 Bad Request"
                };
                write_status(&mut stream, status);
                return;
            }
        },
        _ => Vec::new(),
    };

    let route = parse_route(&head.target);
    match (head.method.as_str(), route) {
        ("PUT", Some(Route::Upload { account, app, name })) => {
            let payload = match store::maybe_decompress_cloud_zip(&body) {
                Some(decompressed) => decompressed,
                None => body,
            };
            match store::write_staging(root, account, app, &name, &payload) {
                Ok(()) => {
                    crate::cloud::emit_log(&format!(
                        "cloud_native_upload app={app} bytes={}",
                        payload.len()
                    ));
                    write_status(&mut stream, "200 OK");
                }
                Err(_) => write_status(&mut stream, "500 Internal Server Error"),
            }
        }
        ("GET", Some(Route::Download { account, app, name })) => {
            let blob = store::load_manifest(root, account, app)
                .files
                .get(&name)
                .and_then(|meta| store::read_blob(root, account, app, &meta.sha))
                .or_else(|| store::read_staging(root, account, app, &name));
            match blob {
                Some(data) => {
                    crate::cloud::emit_log(&format!(
                        "cloud_native_download app={app} bytes={}",
                        data.len()
                    ));
                    write_ok(&mut stream, &data);
                }
                None => write_status(&mut stream, "404 Not Found"),
            }
        }
        ("PUT", _) | ("GET", _) => write_status(&mut stream, "404 Not Found"),
        _ => write_status(&mut stream, "405 Method Not Allowed"),
    }
}

fn read_request_head(stream: &mut TcpStream) -> Option<RequestHead> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_header_end(&buffer) {
            break position;
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_ascii_uppercase();
    let target = parts.next()?.to_owned();
    let mut content_length = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse::<usize>().ok();
        }
    }
    Some(RequestHead {
        method,
        target,
        header_end,
        buffer,
        content_length,
    })
}

fn read_upload_body(
    stream: &mut TcpStream,
    declared: Option<usize>,
    mut body: Vec<u8>,
) -> RequestBody {
    let declared = declared.unwrap_or(0);
    if declared > MAX_UPLOAD_BYTES {
        return RequestBody::Rejected;
    }
    if body.len() > declared {
        body.truncate(declared);
    }
    let mut remaining = declared.saturating_sub(body.len());
    let mut chunk = [0u8; 32 * 1024];
    while remaining > 0 {
        let want = remaining.min(chunk.len());
        let read = match stream.read(&mut chunk[..want]) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        body.extend_from_slice(&chunk[..read]);
        remaining -= read;
    }
    if remaining > 0 {
        return RequestBody::Rejected;
    }
    RequestBody::Upload(body)
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
}

enum Route {
    Upload {
        account: u32,
        app: u32,
        name: String,
    },
    Download {
        account: u32,
        app: u32,
        name: String,
    },
}

fn parse_route(target: &str) -> Option<Route> {
    let path = target.split('?').next()?;
    let (kind, rest) = if let Some(rest) = path.strip_prefix("/upload/") {
        (0u8, rest)
    } else {
        let rest = path.strip_prefix("/download/")?;
        (1u8, rest)
    };
    let mut parts = rest.splitn(3, '/');
    let account = parts.next()?.parse::<u32>().ok()?;
    let app = parts.next()?.parse::<u32>().ok()?;
    let raw_name = parts.next()?;
    let name = store::decode_segment(raw_name)?;
    if !store::is_valid_clean_name(&name) {
        return None;
    }
    Some(if kind == 0 {
        Route::Upload { account, app, name }
    } else {
        Route::Download { account, app, name }
    })
}

fn write_status(stream: &mut TcpStream, status: &str) {
    let header = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

fn write_ok(stream: &mut TcpStream, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::sha1::sha1;
    use crate::cloud::store::{save_manifest, write_blob, FileMeta, Manifest};

    fn send(port: u16, method: &str, target: &str, body: &[u8]) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut request = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.extend_from_slice(body);
        stream.write_all(&request).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    #[test]
    fn parses_routes_and_rejects_traversal() {
        match parse_route("/upload/7/42/Game%2Fslot.sav") {
            Some(Route::Upload { account, app, name }) => {
                assert_eq!((account, app, name.as_str()), (7, 42, "Game/slot.sav"));
            }
            _ => panic!("expected upload route"),
        }
        assert!(parse_route("/download/7/42/a%2F..%2Fb").is_none());
        assert!(parse_route("/upload/7/42/..%2Fevil").is_none());
        assert!(parse_route("/other/7/42/x").is_none());
        assert!(parse_route("/upload/x/42/a").is_none());
    }

    #[test]
    fn put_then_commit_and_get_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let server = HttpServer::start(root.path().to_path_buf()).unwrap();
        let put = send(
            server.port(),
            "PUT",
            "/upload/9/123/Game%2Fslot.dat",
            b"hello save",
        );
        assert!(put.starts_with("HTTP/1.1 200 OK"));
        let staged = store::read_staging(root.path(), 9, 123, "Game/slot.dat").unwrap();
        assert_eq!(staged, b"hello save");

        let data = b"hello save";
        let sha = sha1(data);
        write_blob(root.path(), 9, 123, &sha, data).unwrap();
        let mut manifest = Manifest {
            change_number: 1,
            ..Manifest::default()
        };
        manifest.files.insert(
            "Game/slot.dat".into(),
            FileMeta {
                sha,
                size: data.len() as u64,
                timestamp: 1,
                platforms: u32::MAX,
                token: "%GameInstall%".into(),
            },
        );
        save_manifest(root.path(), 9, 123, &manifest).unwrap();
        let get = send(server.port(), "GET", "/download/9/123/Game%2Fslot.dat", b"");
        assert!(get.starts_with("HTTP/1.1 200 OK"));
        assert!(get.ends_with("hello save"));
    }

    #[test]
    fn rejects_oversized_and_unknown_routes() {
        let root = tempfile::tempdir().unwrap();
        let server = HttpServer::start(root.path().to_path_buf()).unwrap();
        let missing = send(server.port(), "GET", "/download/9/123/none.dat", b"");
        assert!(missing.starts_with("HTTP/1.1 404"));
        let unknown = send(server.port(), "POST", "/upload/9/123/a.dat", b"");
        assert!(unknown.starts_with("HTTP/1.1 405"));
        let bad = send(server.port(), "PUT", "/upload/9/123/..%2Fevil", b"x");
        assert!(bad.starts_with("HTTP/1.1 404"));
    }
}
