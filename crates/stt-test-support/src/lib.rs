//! 供离线测试使用的回环 HTTP 服务, 只处理固定路径的 GET 请求.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub struct Reply {
    head: String,
    body: Vec<u8>,
    pub body_delay: Duration,
}

impl Reply {
    pub fn new(status: &str, body: impl Into<Vec<u8>>) -> Self {
        let body = body.into();
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        Self {
            head,
            body,
            body_delay: Duration::ZERO,
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.head.push_str(&format!("{name}: {value}\r\n"));
        self
    }
}

#[must_use = "keep the server alive until the request finishes"]
pub struct HttpServer {
    pub base_url: String,
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl HttpServer {
    pub fn start<const N: usize>(routes: [(String, Reply); N]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let (stop, stopped) = mpsc::channel();
        let worker = thread::spawn(move || {
            let missing = Reply::new("404 Not Found", []);
            while matches!(stopped.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if stopped.recv_timeout(Duration::from_millis(2)).is_ok() {
                            break;
                        }
                        continue;
                    }
                    Err(e) => panic!("accept: {e}"),
                };
                let timeout = Some(Duration::from_secs(2));
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(timeout).unwrap();
                stream.set_write_timeout(timeout).unwrap();
                let Ok(path) = request_path(&stream) else {
                    continue;
                };
                let reply = routes
                    .iter()
                    .find(|(route, _)| *route == path)
                    .map_or(&missing, |(_, reply)| reply);
                if write!(stream, "{}\r\n", reply.head).is_err() {
                    continue;
                }
                // 超时用例在客户端返回后即可结束, 不必等完剩余延迟.
                if !reply.body_delay.is_zero() && stopped.recv_timeout(reply.body_delay).is_ok() {
                    break;
                }
                // 限长和超时用例会主动断开.
                let _ = stream.write_all(&reply.body);
            }
        });
        Self {
            base_url,
            stop,
            worker: Some(worker),
        }
    }
}

fn request_path(stream: &TcpStream) -> io::Result<String> {
    let mut lines = BufReader::new(stream.take(16 * 1024)).lines();
    let first = lines.next().transpose()?.unwrap_or_default();
    for line in lines {
        if line?.is_empty() {
            if let Some((path, _)) = first.strip_prefix("GET ").and_then(|s| s.split_once(' ')) {
                return Ok(path.to_owned());
            }
            break;
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let result = worker.join();
            if !thread::panicking() {
                result.unwrap();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(server: &HttpServer, path: &str) -> BufReader<TcpStream> {
        let address = server.base_url.strip_prefix("http://").unwrap();
        let mut client = TcpStream::connect(address).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(client, "GET {path} HTTP/1.0\r\n\r\n").unwrap();
        BufReader::new(client)
    }

    #[test]
    fn routes_match_the_entire_path_and_can_be_reused() {
        let server = HttpServer::start([("/items/1".into(), Reply::new("200 OK", b"one"))]);
        for (path, status, body) in [
            ("/items/1", "200 OK", "one"),
            ("/items/10", "404 Not Found", ""),
            ("/items/1", "200 OK", "one"),
        ] {
            let mut response = String::new();
            get(&server, path).read_to_string(&mut response).unwrap();
            let (headers, actual) = response.split_once("\r\n\r\n").unwrap();
            assert!(
                headers.starts_with(&format!("HTTP/1.1 {status}\r\n")),
                "{path}"
            );
            assert_eq!(actual, body, "{path}");
        }
    }

    #[test]
    fn dropping_server_cancels_pending_body_and_closes_connection() {
        let mut reply = Reply::new("200 OK", b"late");
        reply.body_delay = Duration::from_secs(5);
        let server = HttpServer::start([("/slow".into(), reply)]);
        let mut reader = get(&server, "/slow");
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
        }
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(headers.contains("Content-Length: 4\r\n"));
        drop(server);
        assert!(reader.fill_buf().unwrap().is_empty());
    }
}
