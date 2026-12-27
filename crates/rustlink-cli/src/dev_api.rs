use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rustlink_bluetooth::BtAddress;
use rustlink_ipc::{IpcClient, IpcRequest, IpcResponse};
use rustlink_protocol::{MediaControlAction, SmsSendRequest};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PLAYGROUND_HTML: &str = include_str!("dev_api.html");
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 256 * 1024;

#[derive(Debug, PartialEq, Eq)]
struct HttpRequest {
    method: String,
    path: String,
    body: Vec<u8>,
}

struct HttpResponse {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(status: u16, value: &Value) -> Self {
        let body = serde_json::to_vec_pretty(value).unwrap_or_else(|_| b"{}".to_vec());
        Self {
            status,
            reason: status_reason(status),
            content_type: "application/json; charset=utf-8",
            body,
        }
    }

    fn html(html: &str) -> Self {
        Self {
            status: 200,
            reason: "OK",
            content_type: "text/html; charset=utf-8",
            body: html.as_bytes().to_vec(),
        }
    }

    fn error(status: u16, message: impl Into<String>) -> Self {
        Self::json(status, &json!({ "error": message.into() }))
    }

    const fn no_content() -> Self {
        Self {
            status: 204,
            reason: "No Content",
            content_type: "text/plain; charset=utf-8",
            body: Vec::new(),
        }
    }
}

const fn status_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        502 => "Bad Gateway",
        _ => "Internal Server Error",
    }
}

/// Runs a strict-loopback (`127.0.0.1`) HTTP + SSE developer API and web
/// playground backed by the local `rustlinkd` Unix IPC socket.
pub(crate) async fn serve(socket_path: &Path, port: u16) -> Result<(), String> {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|err| format!("failed to bind dev API on http://{bind_addr}: {err}"))?;

    let actual = listener
        .local_addr()
        .map_err(|err| format!("failed to inspect bound address: {err}"))?;
    let url = format!("http://{actual}");

    {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "RustLink Dev API & Web Playground running at {url}");
        let _ = writeln!(out, "Daemon IPC socket: {}", socket_path.display());
        let _ = writeln!(
            out,
            "Bound strictly to 127.0.0.1 (localhost only). Press Ctrl+C to stop."
        );
    }

    let socket = Arc::new(socket_path.to_path_buf());
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                let _ = writeln!(io::stdout().lock(), "\nStopping RustLink Dev API.");
                return Ok(());
            }
            accepted = listener.accept() => {
                let (stream, _) = match accepted {
                    Ok(pair) => pair,
                    Err(err) => {
                        let _ = writeln!(io::stderr().lock(), "dev-api accept error: {err}");
                        continue;
                    }
                };
                let sock = Arc::clone(&socket);
                tokio::spawn(async move {
                    handle_connection(stream, sock).await;
                });
            }
        }
    }
}

async fn handle_connection(mut stream: TcpStream, socket_path: Arc<PathBuf>) {
    let req = match read_http_request(&mut stream).await {
        Ok(Some(r)) => r,
        Ok(None) => return,
        Err((status, msg)) => {
            let _ = write_http_response(&mut stream, &HttpResponse::error(status, msg)).await;
            return;
        }
    };

    if req.method == "OPTIONS" {
        let _ = write_http_response(&mut stream, &HttpResponse::no_content()).await;
        return;
    }

    if req.method == "GET" && req.path == "/api/events" {
        handle_sse_events(&mut stream, &socket_path).await;
        return;
    }

    let resp = dispatch_route(&req, &socket_path).await;
    let _ = write_http_response(&mut stream, &resp).await;
}

async fn read_http_request(stream: &mut TcpStream) -> Result<Option<HttpRequest>, (u16, String)> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0_u8; 2048];

    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err((413, "HTTP headers exceed 16 KiB limit".to_owned()));
        }
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
            .await
            .map_err(|_| (400, "request read timed out".to_owned()))?
            .map_err(|err| (400, format!("socket read failed: {err}")))?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let header_text = std::str::from_utf8(&buf[..header_end])
        .map_err(|_| (400, "invalid UTF-8 in HTTP headers".to_owned()))?;
    let (method, path, content_length) = parse_request_head(header_text)?;

    if content_length > MAX_BODY_BYTES {
        return Err((413, "request body exceeds 256 KiB limit".to_owned()));
    }

    let body_start = header_end + 4;
    let mut body = buf[body_start..].to_vec();
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let to_read = remaining.min(chunk.len());
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk[..to_read]))
            .await
            .map_err(|_| (400, "request body read timed out".to_owned()))?
            .map_err(|err| (400, format!("body read failed: {err}")))?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_length);

    Ok(Some(HttpRequest { method, path, body }))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_request_head(header_text: &str) -> Result<(String, String, usize), (u16, String)> {
    let mut lines = header_text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| (400, "empty HTTP request".to_owned()))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| (400, "missing HTTP method".to_owned()))?
        .to_owned();
    let raw_target = parts
        .next()
        .ok_or_else(|| (400, "missing request path".to_owned()))?;
    let path = raw_target
        .split('?')
        .next()
        .unwrap_or(raw_target)
        .to_owned();

    let mut content_length = 0_usize;
    for line in lines {
        if let Some((name, val)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = val
                .trim()
                .parse::<usize>()
                .map_err(|_| (400, "invalid Content-Length header".to_owned()))?;
        }
    }

    Ok((method, path, content_length))
}

async fn write_http_response(stream: &mut TcpStream, resp: &HttpResponse) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type\r\nConnection: close\r\n\r\n",
        resp.status,
        resp.reason,
        resp.content_type,
        resp.body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&resp.body).await?;
    stream.flush().await
}

async fn dispatch_route(req: &HttpRequest, socket_path: &Path) -> HttpResponse {
    if req.method == "GET" && (req.path == "/" || req.path == "/index.html") {
        return HttpResponse::html(PLAYGROUND_HTML);
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/snapshot") => handle_snapshot(socket_path).await,
        ("GET", "/api/status") => proxy_ipc(socket_path, &IpcRequest::Status).await,
        ("GET", "/api/devices") => proxy_ipc(socket_path, &IpcRequest::ListDevices).await,
        ("GET", "/api/bt/status") => proxy_ipc(socket_path, &IpcRequest::BtStatus).await,
        ("GET", "/api/bt/devices") => proxy_ipc(socket_path, &IpcRequest::BtDevices).await,
        ("GET", "/api/bt/linked") => proxy_ipc(socket_path, &IpcRequest::BtGetLinkedPhone).await,
        ("GET", "/api/telemetry/host") => {
            proxy_ipc(socket_path, &IpcRequest::GetHostTelemetry).await
        }
        ("GET", "/api/telemetry/phone") => {
            proxy_ipc(socket_path, &IpcRequest::GetPeerTelemetry).await
        }
        ("GET", "/api/media") => proxy_ipc(socket_path, &IpcRequest::GetPeerMedia).await,
        ("GET", "/api/media/artwork") => handle_media_artwork(socket_path).await,
        ("GET", "/api/notifications") => {
            proxy_ipc(socket_path, &IpcRequest::ListNotifications).await
        }
        ("GET", "/api/calls") => proxy_ipc(socket_path, &IpcRequest::ListCalls).await,
        ("GET", "/api/messages") => proxy_ipc(socket_path, &IpcRequest::ListMessages).await,
        ("GET", "/api/messages/meta") => proxy_ipc(socket_path, &IpcRequest::GetSmsMeta).await,
        ("GET", p) if p.starts_with("/api/messages/thread/") => {
            let raw = p.trim_start_matches("/api/messages/thread/");
            let thread_id = percent_decode(raw).trim().to_owned();
            if thread_id.is_empty() {
                HttpResponse::error(400, "missing thread_id")
            } else {
                proxy_ipc(
                    socket_path,
                    &IpcRequest::GetSmsThread {
                        thread_id,
                        fetch_from_phone: true,
                    },
                )
                .await
            }
        }
        ("GET", p) if p.starts_with("/api/bt/device/") => {
            let raw = p.trim_start_matches("/api/bt/device/");
            let decoded = percent_decode(raw);
            match BtAddress::from_str(decoded.trim()) {
                Ok(address) => proxy_ipc(socket_path, &IpcRequest::BtInspect { address }).await,
                Err(err) => HttpResponse::error(400, format!("invalid Bluetooth MAC: {err}")),
            }
        }
        ("POST", p) => dispatch_post(p, &req.body, socket_path).await,
        _ => HttpResponse::error(404, format!("unknown route: {} {}", req.method, req.path)),
    }
}

async fn dispatch_post(path: &str, body: &[u8], socket_path: &Path) -> HttpResponse {
    match build_post_ipc_request(path, body) {
        Ok(req) => proxy_ipc(socket_path, &req).await,
        Err(resp) => resp,
    }
}

fn build_post_ipc_request(path: &str, body: &[u8]) -> Result<IpcRequest, HttpResponse> {
    let json_body: Value = if body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(body)
            .map_err(|err| HttpResponse::error(400, format!("invalid JSON body: {err}")))?
    };

    match path {
        "/api/bt/scan" => {
            let enabled = json_body
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            Ok(IpcRequest::BtScan { enabled })
        }
        "/api/bt/connect" => Ok(IpcRequest::BtConnect {
            address: parse_mac_field(&json_body)?,
        }),
        "/api/bt/disconnect" => Ok(IpcRequest::BtDisconnect {
            address: parse_mac_field(&json_body)?,
        }),
        "/api/bt/pair" => Ok(IpcRequest::BtPair {
            address: parse_mac_field(&json_body)?,
        }),
        "/api/bt/link" => Ok(IpcRequest::BtLinkPhone {
            address: parse_mac_field(&json_body)?,
        }),
        "/api/bt/unlink" => Ok(IpcRequest::BtUnlinkPhone),
        "/api/media/control" => serde_json::from_value::<MediaControlAction>(json_body)
            .map(|action| IpcRequest::MediaControl { action })
            .map_err(|err| {
                HttpResponse::error(400, format!("invalid MediaControlAction JSON: {err}"))
            }),
        "/api/notifications/dismiss" => {
            let id = json_body
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| HttpResponse::error(400, "missing non-empty \"id\" field"))?;
            Ok(IpcRequest::DismissNotification { id: id.to_owned() })
        }
        "/api/notifications/reply" => {
            let id = json_body
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| HttpResponse::error(400, "missing non-empty \"id\" field"))?;
            let text = json_body
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| HttpResponse::error(400, "missing non-empty \"text\" field"))?;
            Ok(IpcRequest::ReplyNotification {
                id: id.to_owned(),
                text: text.to_owned(),
            })
        }
        "/api/notifications/mark-read" => {
            let id = json_body
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| HttpResponse::error(400, "missing non-empty \"id\" field"))?;
            Ok(IpcRequest::MarkNotificationRead { id: id.to_owned() })
        }
        "/api/notifications/clear" => Ok(IpcRequest::ClearNotifications),
        "/api/messages/send" => serde_json::from_value::<SmsSendRequest>(json_body)
            .map(|request| IpcRequest::SendSms { request })
            .map_err(|err| HttpResponse::error(400, format!("invalid SmsSendRequest JSON: {err}"))),
        "/api/messages/read" => {
            let thread_id = json_body
                .get("thread_id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| HttpResponse::error(400, "missing non-empty \"thread_id\" field"))?;
            Ok(IpcRequest::MarkSmsThreadRead {
                thread_id: thread_id.to_owned(),
            })
        }
        "/api/ipc" => serde_json::from_value::<IpcRequest>(json_body)
            .map_err(|err| HttpResponse::error(400, format!("invalid raw IpcRequest JSON: {err}"))),
        _ => Err(HttpResponse::error(
            404,
            format!("unknown POST route: {path}"),
        )),
    }
}

fn parse_mac_field(body: &Value) -> Result<BtAddress, HttpResponse> {
    let raw = body
        .get("address")
        .and_then(Value::as_str)
        .ok_or_else(|| HttpResponse::error(400, "missing \"address\" Bluetooth MAC field"))?;
    BtAddress::from_str(raw.trim())
        .map_err(|err| HttpResponse::error(400, format!("invalid Bluetooth MAC: {err}")))
}

async fn connect_daemon(socket_path: &Path) -> Result<IpcClient, HttpResponse> {
    IpcClient::connect(socket_path).await.map_err(|err| {
        HttpResponse::error(
            502,
            format!(
                "cannot reach rustlinkd at {}: {err} (is rustlink-ui or rustlinkd running?)",
                socket_path.display()
            ),
        )
    })
}

async fn proxy_ipc(socket_path: &Path, req: &IpcRequest) -> HttpResponse {
    let mut client = match connect_daemon(socket_path).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };

    match client.request(req).await {
        Ok(IpcResponse::Error { code, message }) => {
            HttpResponse::json(400, &json!({ "error": message, "code": code }))
        }
        Ok(resp) => match serde_json::to_value(&resp) {
            Ok(val) => HttpResponse::json(200, &val),
            Err(err) => HttpResponse::error(500, format!("response serialization failed: {err}")),
        },
        Err(err) => HttpResponse::error(502, format!("daemon IPC error: {err}")),
    }
}

async fn handle_media_artwork(socket_path: &Path) -> HttpResponse {
    let mut client = match connect_daemon(socket_path).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };

    let media = match client.request(&IpcRequest::GetPeerMedia).await {
        Ok(IpcResponse::PeerMedia(Some(m))) => m,
        Ok(IpcResponse::PeerMedia(None)) => {
            return HttpResponse::error(404, "no active media session");
        }
        Ok(IpcResponse::Error { message, .. }) => return HttpResponse::error(400, message),
        Ok(_) => return HttpResponse::error(500, "unexpected IPC response"),
        Err(err) => return HttpResponse::error(502, format!("daemon IPC error: {err}")),
    };

    let Some(b64) = media.artwork_png.as_deref() else {
        return HttpResponse::error(404, "active media session has no artwork");
    };
    let Ok(bytes) = STANDARD.decode(b64.as_bytes()) else {
        return HttpResponse::error(500, "stored artwork base64 is invalid");
    };

    let content_type =
        if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
            "image/jpeg"
        } else {
            "image/png"
        };

    HttpResponse {
        status: 200,
        reason: "OK",
        content_type,
        body: bytes,
    }
}

async fn handle_snapshot(socket_path: &Path) -> HttpResponse {
    let mut client = match connect_daemon(socket_path).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };

    let status = unwrap_ipc_data(client.request(&IpcRequest::Status).await);
    let devices = unwrap_ipc_data(client.request(&IpcRequest::ListDevices).await);
    let bt_status = unwrap_ipc_data(client.request(&IpcRequest::BtStatus).await);
    let bt_devices = unwrap_ipc_data(client.request(&IpcRequest::BtDevices).await);
    let linked_phone = unwrap_ipc_data(client.request(&IpcRequest::BtGetLinkedPhone).await);
    let host_telemetry = unwrap_ipc_data(client.request(&IpcRequest::GetHostTelemetry).await);
    let peer_telemetry = unwrap_ipc_data(client.request(&IpcRequest::GetPeerTelemetry).await);
    let peer_media = unwrap_ipc_data(client.request(&IpcRequest::GetPeerMedia).await);
    let notifications = unwrap_ipc_data(client.request(&IpcRequest::ListNotifications).await);
    let calls = unwrap_ipc_data(client.request(&IpcRequest::ListCalls).await);
    let messages = unwrap_ipc_data(client.request(&IpcRequest::ListMessages).await);

    HttpResponse::json(
        200,
        &json!({
            "status": status,
            "devices": devices,
            "bt_status": bt_status,
            "bt_devices": bt_devices,
            "linked_phone": linked_phone,
            "host_telemetry": host_telemetry,
            "peer_telemetry": peer_telemetry,
            "peer_media": peer_media,
            "notifications": notifications,
            "calls": calls,
            "messages": messages,
        }),
    )
}

fn unwrap_ipc_data(res: Result<IpcResponse, rustlink_ipc::IpcError>) -> Value {
    match res {
        Ok(IpcResponse::Error { code, message }) => json!({ "error": message, "code": code }),
        Ok(resp) => serde_json::to_value(resp)
            .ok()
            .and_then(|mut v| v.as_object_mut().and_then(|o| o.remove("data")))
            .unwrap_or(Value::Null),
        Err(err) => json!({ "error": err.to_string() }),
    }
}

async fn handle_sse_events(stream: &mut TcpStream, socket_path: &Path) {
    let mut client = match IpcClient::connect(socket_path).await {
        Ok(c) => c,
        Err(err) => {
            let _ = write_http_response(
                stream,
                &HttpResponse::error(502, format!("cannot connect to rustlinkd: {err}")),
            )
            .await;
            return;
        }
    };

    if !matches!(client.subscribe_events().await, Ok(IpcResponse::Subscribed)) {
        let _ = write_http_response(
            stream,
            &HttpResponse::error(502, "failed to subscribe to daemon events"),
        )
        .await;
        return;
    }

    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\nAccess-Control-Allow-Origin: *\r\n\r\n: connected\n\n";
    if stream.write_all(head.as_bytes()).await.is_err() || stream.flush().await.is_err() {
        return;
    }

    let mut keepalive = tokio::time::interval(Duration::from_secs(15));
    keepalive.tick().await;

    loop {
        tokio::select! {
            _ = keepalive.tick() => {
                if stream.write_all(b": keepalive\n\n").await.is_err() || stream.flush().await.is_err() {
                    break;
                }
            }
            next = client.next_event() => {
                match next {
                    Ok(Some(IpcResponse::Event(ev))) => {
                        if let Ok(line) = serde_json::to_string(&ev) {
                            let frame = format!("data: {line}\n\n");
                            if stream.write_all(frame.as_bytes()).await.is_err()
                                || stream.flush().await.is_err()
                            {
                                break;
                            }
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
        }
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_request_head_and_content_length() {
        let raw = "POST /api/media/control?pretty=1 HTTP/1.1\r\nHost: 127.0.0.1:8765\r\nContent-Length: 18\r\n";
        let parsed = parse_request_head(raw);
        assert_eq!(
            parsed,
            Ok(("POST".to_owned(), "/api/media/control".to_owned(), 18_usize))
        );
    }

    #[test]
    fn decodes_percent_encoded_bluetooth_mac() {
        assert_eq!(
            percent_decode("B8%3AEA%3A98%3A06%3A47%3A19"),
            "B8:EA:98:06:47:19"
        );
    }
}
