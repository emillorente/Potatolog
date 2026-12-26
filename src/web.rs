use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Buf;
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;
use warp::Filter;
use warp::http::header::{self, HeaderValue};
use warp::http::{HeaderMap, StatusCode};
use warp::reply::Reply;

use crate::query::{self, AppState, QueryError};
use crate::storage::{MAX_UPLOAD_BYTES, UploadError, sanitize_display_name};

const FRONTEND_HTML: &str = include_str!("../static/index.html");
const API_JS: &str = include_str!("../static/api.js");
const APP_JS: &str = include_str!("../static/app.js");

const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; object-src 'none'; frame-ancestors 'none'; form-action 'none'";
const UPLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const UPLOAD_TOTAL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(30);

pub use query::{log_message, set_exe_dir_as_cwd};

#[derive(Debug)]
struct Forbidden;
impl warp::reject::Reject for Forbidden {}

struct ServerPolicy {
    allowed_hosts: Vec<String>,
    allowed_origins: Vec<String>,
}

impl ServerPolicy {
    fn new(addr: SocketAddr) -> ServerPolicy {
        let port = addr.port();
        let ip = addr.ip();
        let mut names = vec![host_name(ip)];
        if ip.is_loopback() {
            names.push("localhost".to_owned());
            if ip.is_ipv4() {
                names.push("127.0.0.1".to_owned());
            } else {
                names.push("[::1]".to_owned());
            }
        }
        names.sort();
        names.dedup();

        let mut allowed_hosts = Vec::new();
        let mut allowed_origins = Vec::new();
        for name in names {
            let name = name.to_ascii_lowercase();
            if port == 80 {
                allowed_hosts.push(name.clone());
                allowed_hosts.push(format!("{name}:80"));
                allowed_origins.push(format!("http://{name}"));
                allowed_origins.push(format!("http://{name}:80"));
            } else {
                let host = format!("{name}:{port}");
                allowed_origins.push(format!("http://{host}"));
                allowed_hosts.push(host);
            }
        }
        ServerPolicy {
            allowed_hosts,
            allowed_origins,
        }
    }

    fn validate(&self, headers: &HeaderMap) -> bool {
        let host = match headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
            Some(h) => h.trim().to_ascii_lowercase(),
            None => return false,
        };
        if !self.allowed_hosts.iter().any(|h| h == &host) {
            return false;
        }
        if let Some(origin) = headers.get(header::ORIGIN) {
            let Ok(origin) = origin.to_str() else {
                return false;
            };
            let origin = origin.trim();
            if !self
                .allowed_origins
                .iter()
                .any(|o| o.eq_ignore_ascii_case(origin))
            {
                return false;
            }
        }
        if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
            if site.eq_ignore_ascii_case("cross-site") {
                return false;
            }
        }
        true
    }
}

fn host_name(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    }
}

fn url_host(ip: IpAddr, port: u16) -> String {
    let host = host_name(ip);
    if port == 80 {
        host
    } else {
        format!("{host}:{port}")
    }
}

pub fn bind_listener(host: IpAddr, port: u16) -> std::io::Result<std::net::TcpListener> {
    std::net::TcpListener::bind(SocketAddr::new(host, port))
}

pub async fn serve(host: IpAddr, port: u16, default_file: Option<String>, open_browser: bool) {
    let listener = match bind_listener(host, port) {
        Ok(l) => l,
        Err(_) => {
            log_message(&format!("Unable to bind server on {host}:{port}"));
            return;
        }
    };
    if let Err(_e) = serve_listener(listener, default_file, open_browser).await {
        log_message("Server stopped with an I/O error");
    }
}

/// Serve on an already-bound listener. The caller owns the bind step so it can
/// fail closed before navigating a browser or window to the port.
pub async fn serve_listener(
    listener: std::net::TcpListener,
    default_file: Option<String>,
    open_browser: bool,
) -> std::io::Result<()> {
    let local_addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;

    let state = Arc::new(AppState::new(default_file));
    let cleanup_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(CLEANUP_INTERVAL);
        loop {
            interval.tick().await;
            let st = cleanup_state.clone();
            let _ = tokio::task::spawn_blocking(move || st.cleanup_expired()).await;
        }
    });

    let policy = Arc::new(ServerPolicy::new(local_addr));
    let state_filter = warp::any().map(move || state.clone());

    let frontend = warp::path::end()
        .and(warp::get())
        .map(|| html_response(FRONTEND_HTML));

    let api_js = warp::path("api.js")
        .and(warp::path::end())
        .and(warp::get())
        .map(|| js_response(API_JS));

    let app_js = warp::path("app.js")
        .and(warp::path::end())
        .and(warp::get())
        .map(|| js_response(APP_JS));

    let query_route = warp::path("api")
        .and(warp::path("query"))
        .and(warp::path::end())
        .and(warp::get())
        .and(warp::query::<HashMap<String, String>>())
        .and(state_filter.clone())
        .and_then(handle_query)
        .boxed();

    let upload = warp::path("api")
        .and(warp::path("upload"))
        .and(warp::path::end())
        .and(warp::post())
        .and(warp::query::<HashMap<String, String>>())
        .and(warp::header::headers_cloned())
        .and(warp::body::stream())
        .and(state_filter)
        .and_then(handle_upload)
        .boxed();

    let guard = request_guard(policy);
    let routes = guard
        .and(frontend.or(api_js).or(app_js).or(query_route).or(upload))
        .recover(handle_rejection);

    log_message(&format!(
        "Starting server on {}",
        url_host(local_addr.ip(), local_addr.port())
    ));
    if open_browser {
        let url = format!("http://{}", url_host(local_addr.ip(), local_addr.port()));
        std::thread::spawn(move || {
            open_browser_tab(&url);
        });
    }

    let listener = tokio::net::TcpListener::from_std(listener)?;
    loop {
        let (stream, _peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(_) => break,
        };
        let routes = routes.clone();
        tokio::spawn(async move {
            let io = hyper_util::rt::TokioIo::new(stream);
            let service = hyper_util::service::TowerToHyperService::new(warp::service(routes));
            let mut builder = warp::hyper::server::conn::http1::Builder::new();
            // Accept clients that half-close their write side after sending the
            // request; all responses still carry explicit framing.
            builder.half_close(true);
            let _ = builder.serve_connection(io, service).await;
        });
    }
    Ok(())
}

fn request_guard(
    policy: Arc<ServerPolicy>,
) -> impl Filter<Extract = (), Error = warp::Rejection> + Clone {
    warp::header::headers_cloned()
        .and(warp::any().map(move || policy.clone()))
        .and_then(|headers: HeaderMap, policy: Arc<ServerPolicy>| async move {
            if policy.validate(&headers) {
                Ok(())
            } else {
                Err(warp::reject::custom(Forbidden))
            }
        })
        .untuple_one()
}

fn add_common_headers(res: &mut warp::reply::Response) {
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
}

fn html_response(body: &'static str) -> warp::reply::Response {
    let mut res = warp::reply::html(body).into_response();
    add_common_headers(&mut res);
    res
}

fn js_response(body: &'static str) -> warp::reply::Response {
    let mut res = warp::reply::with_header(
        body,
        "content-type",
        "application/javascript; charset=utf-8",
    )
    .into_response();
    add_common_headers(&mut res);
    res
}

fn api_json<T: serde::Serialize>(status: StatusCode, value: &T) -> warp::reply::Response {
    let mut res = warp::reply::json(value).into_response();
    *res.status_mut() = status;
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    add_common_headers(&mut res);
    res
}

fn json_error(status: StatusCode, message: &str) -> warp::reply::Response {
    api_json(status, &serde_json::json!({ "error": message }))
}

fn upload_store_error(err: UploadError) -> warp::reply::Response {
    match err {
        UploadError::TooManyUploads => json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "demasiadas cargas simultáneas",
        ),
        UploadError::TooManyFiles => json_error(
            StatusCode::INSUFFICIENT_STORAGE,
            "límite de archivos alcanzado",
        ),
        UploadError::QuotaExceeded => json_error(
            StatusCode::INSUFFICIENT_STORAGE,
            "cuota de almacenamiento excedida",
        ),
        UploadError::Io => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "no se pudo preparar la carga",
        ),
    }
}

async fn handle_query(
    params: HashMap<String, String>,
    state: Arc<AppState>,
) -> Result<warp::reply::Response, warp::Rejection> {
    let result = tokio::task::spawn_blocking(move || query::query_records(&state, &params)).await;
    match result {
        Ok(Ok(response)) => Ok(api_json(StatusCode::OK, &response)),
        Ok(Err(QueryError::BadRequest)) => Ok(json_error(
            StatusCode::BAD_REQUEST,
            "parámetro userJson inválido",
        )),
        Ok(Err(QueryError::TooLarge)) => Ok(json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "archivo demasiado grande",
        )),
        Ok(Err(QueryError::NotFound)) => {
            Ok(json_error(StatusCode::NOT_FOUND, "archivo no encontrado"))
        }
        Ok(Err(QueryError::Failed)) | Err(_) => Ok(json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "error interno",
        )),
    }
}

async fn handle_upload<S, B>(
    params: HashMap<String, String>,
    headers: HeaderMap,
    stream: S,
    state: Arc<AppState>,
) -> Result<warp::reply::Response, warp::Rejection>
where
    S: futures_util::Stream<Item = Result<B, warp::Error>> + Send + 'static,
    B: Buf + Send + 'static,
{
    if headers
        .get("x-potatolog-upload")
        .and_then(|v| v.to_str().ok())
        != Some("1")
    {
        return Ok(json_error(
            StatusCode::FORBIDDEN,
            "cabecera X-Potatolog-Upload requerida",
        ));
    }

    let declared_len = match headers.get(header::CONTENT_LENGTH) {
        Some(value) => match value
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
        {
            Some(n) => Some(n),
            None => return Ok(json_error(StatusCode::BAD_REQUEST, "solicitud inválida")),
        },
        None => None,
    };
    if let Some(len) = declared_len {
        if len > MAX_UPLOAD_BYTES {
            return Ok(json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "archivo demasiado grande",
            ));
        }
    }

    let display_name = sanitize_display_name(params.get("name").map(String::as_str));
    let mut session = match state.uploads.begin_upload(display_name) {
        Ok(s) => s,
        Err(e) => return Ok(upload_store_error(e)),
    };
    let std_file = match session.take_file() {
        Some(f) => f,
        None => {
            return Ok(json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "no se pudo preparar la carga",
            ));
        }
    };
    let mut file = tokio::fs::File::from_std(std_file);

    let deadline = tokio::time::Instant::now() + UPLOAD_TOTAL_TIMEOUT;
    let mut total: u64 = 0;
    futures_util::pin_mut!(stream);

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok(json_error(
                StatusCode::REQUEST_TIMEOUT,
                "tiempo de carga agotado",
            ));
        }
        let wait = UPLOAD_IDLE_TIMEOUT.min(remaining);
        let next = match tokio::time::timeout(wait, stream.next()).await {
            Ok(Some(Ok(chunk))) => chunk,
            Ok(Some(Err(_))) => return Ok(json_error(StatusCode::BAD_REQUEST, "carga inválida")),
            Ok(None) => break,
            Err(_) => {
                return Ok(json_error(
                    StatusCode::REQUEST_TIMEOUT,
                    "tiempo de carga agotado",
                ));
            }
        };

        let mut chunk = next;
        while chunk.has_remaining() {
            let data = chunk.chunk();
            if data.is_empty() {
                break;
            }
            let len = data.len() as u64;
            let next_total = match total.checked_add(len) {
                Some(n) => n,
                None => {
                    return Ok(json_error(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "archivo demasiado grande",
                    ));
                }
            };
            if next_total > MAX_UPLOAD_BYTES {
                return Ok(json_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "archivo demasiado grande",
                ));
            }
            if let Err(e) = session.reserve(len) {
                return Ok(upload_store_error(e));
            }
            if file.write_all(data).await.is_err() {
                return Ok(json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "no se pudo guardar la carga",
                ));
            }
            chunk.advance(data.len());
            total = next_total;
        }
    }

    if let Some(expected) = declared_len {
        if expected != total {
            return Ok(json_error(StatusCode::BAD_REQUEST, "carga incompleta"));
        }
    }
    if file.flush().await.is_err() {
        return Ok(json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "no se pudo guardar la carga",
        ));
    }
    drop(file);

    let id = match session.finalize() {
        Ok(id) => id,
        Err(e) => return Ok(upload_store_error(e)),
    };
    Ok(api_json(StatusCode::OK, &serde_json::json!({ "path": id })))
}

async fn handle_rejection(err: warp::Rejection) -> Result<warp::reply::Response, Infallible> {
    if err.is_not_found() {
        return Ok(json_error(StatusCode::NOT_FOUND, "no encontrado"));
    }
    if err.find::<Forbidden>().is_some() {
        return Ok(json_error(StatusCode::FORBIDDEN, "origen no permitido"));
    }
    if err.find::<warp::reject::MethodNotAllowed>().is_some() {
        return Ok(json_error(
            StatusCode::METHOD_NOT_ALLOWED,
            "método no permitido",
        ));
    }
    if err.find::<warp::reject::PayloadTooLarge>().is_some() {
        return Ok(json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "archivo demasiado grande",
        ));
    }
    if err.find::<warp::reject::InvalidQuery>().is_some()
        || err.find::<warp::reject::InvalidHeader>().is_some()
        || err.find::<warp::reject::MissingHeader>().is_some()
        || err.find::<warp::reject::LengthRequired>().is_some()
        || err.find::<warp::reject::UnsupportedMediaType>().is_some()
    {
        return Ok(json_error(StatusCode::BAD_REQUEST, "solicitud inválida"));
    }
    Ok(json_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "error interno",
    ))
}

fn open_browser_tab(url: &str) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
        // Bring browser to front so the user sees the tab
        let script = r#"tell application "System Events" to set frontmost of first process whose name contains "Safari" or name contains "Chrome" or name contains "Firefox" or name contains "Edge" or name contains "Arc" to true"#;
        std::thread::sleep(std::time::Duration::from_millis(300));
        let _ = std::process::Command::new("osascript")
            .args(["-e", script])
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .ok();
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open").arg(url).spawn().ok();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = url;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpStream};
    use std::time::Instant;

    struct HttpResponse {
        status: u16,
        headers: HashMap<String, String>,
        body: String,
    }

    fn start_server(default_file: Option<String>) -> SocketAddr {
        let listener = bind_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 0).unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            let _ = rt.block_on(serve_listener(listener, default_file, false));
        });
        addr
    }

    fn request(
        addr: SocketAddr,
        method: &str,
        path: &str,
        host: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> HttpResponse {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut raw = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
        for (k, v) in headers {
            raw.push_str(&format!("{k}: {v}\r\n"));
        }
        if method == "POST" || !body.is_empty() {
            raw.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        raw.push_str("\r\n");
        let mut bytes = raw.into_bytes();
        bytes.extend_from_slice(body);
        stream.write_all(&bytes).unwrap();
        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).unwrap();
        let sep = resp
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("http separator");
        let head = String::from_utf8_lossy(&resp[..sep]).into_owned();
        let body = String::from_utf8_lossy(&resp[sep + 4..]).into_owned();
        let mut lines = head.lines();
        let status_line = lines.next().unwrap_or("");
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let mut hdrs = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                hdrs.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
            }
        }
        HttpResponse {
            status,
            headers: hdrs,
            body,
        }
    }

    fn core_record(level: &str, component: &str, ts: &str, user: &str, msg: &str) -> String {
        format!("~{level}~{component}~PROC~THR~{ts}~{user}~{msg}~src~x~10~s~20~@_~")
    }

    fn core_file() -> Vec<u8> {
        let mut data = String::new();
        data.push_str(&core_record(
            "INFO",
            "APP",
            "01/07/26 10:00:00,000",
            "Alice",
            "SELECT * FROM old",
        ));
        data.push('\n');
        data.push_str(&core_record(
            "WARN",
            "APP",
            "",
            "Bob",
            "INSERT INTO undated",
        ));
        data.push('\n');
        data.push_str(&core_record(
            "INFO",
            "TRIGGER_X",
            "02/07/26 10:00:00,000",
            "Carol",
            "UPDATE new",
        ));
        data.push('\n');
        data.push_str(&core_record(
            "INFO",
            "APP",
            "02/07/26 11:00:00,000",
            "alice",
            "DELETE newer",
        ));
        data.into_bytes()
    }

    fn upload(addr: SocketAddr, host: &str, name: &str, data: &[u8]) -> HttpResponse {
        request(
            addr,
            "POST",
            &format!("/api/upload?name={name}"),
            host,
            &[("X-Potatolog-Upload", "1")],
            data,
        )
    }

    fn upload_id(body: &str) -> String {
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        v.get("path").and_then(|p| p.as_str()).unwrap().to_owned()
    }

    #[test]
    fn upload_query_users_dates_and_security_contract() {
        let addr = start_server(None);
        let host = format!("127.0.0.1:{}", addr.port());
        let origin = format!("http://{host}");

        // Missing upload header is rejected with safe JSON.
        let no_header = request(
            addr,
            "POST",
            "/api/upload?name=CORE.OUT",
            &host,
            &[],
            b"data",
        );
        assert_eq!(no_header.status, 403);
        let err_json: serde_json::Value = serde_json::from_str(&no_header.body).unwrap();
        assert!(err_json.get("error").and_then(|e| e.as_str()).is_some());

        // Upload works and returns an opaque ID, not a path.
        let up = upload(addr, &host, "CORE.OUT", &core_file());
        assert_eq!(up.status, 200, "{}", up.body);
        let id = upload_id(&up.body);
        assert_eq!(id.len(), 32);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(!id.contains('/'));

        // Query default ordering: dated newest-first, undated at the end.
        let q = request(
            addr,
            "GET",
            &format!("/api/query?file={id}&showTriggers=true"),
            &host,
            &[("Origin", &origin)],
            &[],
        );
        assert_eq!(q.status, 200, "{}", q.body);
        let v: serde_json::Value = serde_json::from_str(&q.body).unwrap();
        assert_eq!(v["active"], true);
        assert_eq!(v["t"], 4);
        let msgs: Vec<&str> = v["r"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["v"]["message"].as_str().unwrap())
            .collect();
        assert_eq!(
            msgs,
            vec![
                "DELETE newer",
                "UPDATE new",
                "SELECT * FROM old",
                "INSERT INTO undated"
            ]
        );
        assert!(v.get("u").is_none());

        // Default trigger hiding removes TRIGGER_X but keeps undated.
        let q = request(
            addr,
            "GET",
            &format!("/api/query?file={id}&limit=1&skip=1"),
            &host,
            &[],
            &[],
        );
        let v: serde_json::Value = serde_json::from_str(&q.body).unwrap();
        assert_eq!(v["t"], 3);
        assert_eq!(v["r"].as_array().unwrap().len(), 1);
        assert_eq!(v["r"][0]["v"]["message"], "SELECT * FROM old");

        // showTriggers restores all 4.
        let q = request(
            addr,
            "GET",
            &format!("/api/query?file={id}&showTriggers=true"),
            &host,
            &[],
            &[],
        );
        let v: serde_json::Value = serde_json::from_str(&q.body).unwrap();
        assert_eq!(v["t"], 4);

        // Date range excludes undated records and checks both bounds.
        let q = request(
            addr,
            "GET",
            &format!(
                "/api/query?file={id}&showTriggers=true&dateFrom=2026-07-01T00:00&dateTo=2026-07-01T23:59"
            ),
            &host,
            &[],
            &[],
        );
        let v: serde_json::Value = serde_json::from_str(&q.body).unwrap();
        assert_eq!(v["t"], 1);
        assert_eq!(v["r"][0]["v"]["message"], "SELECT * FROM old");

        let q = request(
            addr,
            "GET",
            &format!("/api/query?file={id}&showTriggers=true&dateFrom=2026-07-02T10:30"),
            &host,
            &[],
            &[],
        );
        let v: serde_json::Value = serde_json::from_str(&q.body).unwrap();
        assert_eq!(v["t"], 1);
        assert_eq!(v["r"][0]["v"]["message"], "DELETE newer");

        // Distinct users from the whole file, paginated and filter independent.
        let q = request(
            addr,
            "GET",
            &format!("/api/query?file={id}&users=true&level=NOPE&skip=1&limit=2"),
            &host,
            &[],
            &[],
        );
        let v: serde_json::Value = serde_json::from_str(&q.body).unwrap();
        assert_eq!(v["r"].as_array().unwrap().len(), 0);
        assert_eq!(v["t"], 0);
        assert_eq!(v["active"], true);
        assert_eq!(v["ut"], 4);
        let users: Vec<&str> = v["u"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        assert_eq!(users, vec!["Bob", "Carol"]);

        // CSV user compat (case-insensitive) and userJson priority (exact).
        let q = request(
            addr,
            "GET",
            &format!("/api/query?file={id}&showTriggers=true&user=alice"),
            &host,
            &[],
            &[],
        );
        let v: serde_json::Value = serde_json::from_str(&q.body).unwrap();
        assert_eq!(v["t"], 2);

        let q = request(
            addr,
            "GET",
            &format!("/api/query?file={id}&showTriggers=true&user=Bob&userJson=%5B%22Alice%22%5D"),
            &host,
            &[],
            &[],
        );
        let v: serde_json::Value = serde_json::from_str(&q.body).unwrap();
        assert_eq!(v["t"], 1);
        assert_eq!(v["r"][0]["v"]["user"], "Alice");

        // Invalid userJson is a typed 400 error.
        let q = request(
            addr,
            "GET",
            &format!("/api/query?file={id}&userJson=%5B1%2C2%5D"),
            &host,
            &[],
            &[],
        );
        assert_eq!(q.status, 400);

        // Path-like file parameter never grants filesystem access.
        let q = request(
            addr,
            "GET",
            "/api/query?file=../../etc/passwd",
            &host,
            &[],
            &[],
        );
        let v: serde_json::Value = serde_json::from_str(&q.body).unwrap();
        assert_eq!(v["active"], false);
        assert_eq!(v["t"], 0);

        // DNS rebinding Host and cross-origin Origin are rejected.
        let bad_host = request(addr, "GET", "/api/query", "evil.example", &[], &[]);
        assert_eq!(bad_host.status, 403);
        let bad_origin = request(
            addr,
            "GET",
            "/api/query",
            &host,
            &[("Origin", "http://evil.example")],
            &[],
        );
        assert_eq!(bad_origin.status, 403);
        let bad_post = request(
            addr,
            "POST",
            "/api/upload?name=x",
            &host,
            &[
                ("X-Potatolog-Upload", "1"),
                ("Origin", "http://evil.example"),
            ],
            b"x",
        );
        assert_eq!(bad_post.status, 403);

        // CSP and static assets.
        let html = request(addr, "GET", "/", &host, &[], &[]);
        assert_eq!(html.status, 200);
        assert_eq!(
            html.headers
                .get("content-security-policy")
                .map(String::as_str),
            Some(CONTENT_SECURITY_POLICY)
        );
        let api_js = request(addr, "GET", "/api.js", &host, &[], &[]);
        assert_eq!(api_js.status, 200);
        assert!(
            api_js
                .headers
                .get("content-type")
                .unwrap()
                .contains("javascript")
        );
        let api_js_subpath = request(addr, "GET", "/api.js/extra", &host, &[], &[]);
        assert_eq!(api_js_subpath.status, 404);
        let app_js = request(addr, "GET", "/app.js", &host, &[], &[]);
        assert_eq!(app_js.status, 200);
        assert!(app_js.headers["content-type"].contains("javascript"));
    }

    #[test]
    fn concurrent_refresh_is_single_flight() {
        // Use a larger synthetic file so concurrent refresh requests overlap.
        let mut data = String::new();
        for i in 0..3000 {
            data.push_str(&core_record(
                "INFO",
                "APP",
                &format!("01/07/26 10:{:02}:{:02},000", (i / 60) % 60, i % 60),
                "Alice",
                &format!("SELECT {i}"),
            ));
            data.push('\n');
        }
        let addr = start_server(None);
        let host = format!("127.0.0.1:{}", addr.port());
        let up = upload(addr, &host, "CORE.OUT", data.as_bytes());
        let id = upload_id(&up.body);
        let start = Instant::now();
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let host = host.clone();
                let id = id.clone();
                std::thread::spawn(move || {
                    let r = request(
                        addr,
                        "GET",
                        &format!("/api/query?file={id}&refresh=true&limit=1"),
                        &host,
                        &[],
                        &[],
                    );
                    assert_eq!(r.status, 200);
                    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
                    assert_eq!(v["t"], 3000);
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}
