use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub type HmacSha256 = Hmac<Sha256>;
pub type Response = axum::response::Response<Body>;

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}
pub fn now_sec() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64
}
pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}
pub fn file_sha256(path: &Path) -> std::io::Result<String> {
    let mut digest = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut digest)?;
    Ok(hex::encode(digest.finalize()))
}

pub fn keyed_digest(key: &[u8], value: &str) -> [u8; 16] {
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac key");
    mac.update(value.as_bytes());
    let out = mac.finalize().into_bytes();
    let mut result = [0u8; 16];
    result.copy_from_slice(&out[..16]);
    result
}
pub fn canonical_uuid(value: &str) -> Option<String> {
    let parsed = uuid::Uuid::parse_str(value).ok()?;
    (parsed.to_string() == value).then_some(value.to_string())
}
pub fn json_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}
pub fn response(status: StatusCode, body: Vec<u8>, content_type: &'static str, cache: &'static str) -> Response {
    let mut out = Response::new(Body::from(body));
    *out.status_mut() = status;
    out.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    out.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    out.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    out
}
pub fn empty(status: StatusCode) -> Response {
    let mut out = Response::new(Body::empty());
    *out.status_mut() = status;
    out.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    out
}
pub fn with_etag(mut resp: Response, body: &[u8], headers: &HeaderMap, cache: &str, vary_ua: bool) -> Response {
    let etag = format!("\"{}\"", sha256_hex(body));
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_str(cache).unwrap());
    resp.headers_mut().insert(header::ETAG, HeaderValue::from_str(&etag).unwrap());
    resp.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if vary_ua {
        resp.headers_mut().insert(header::VARY, HeaderValue::from_static("User-Agent"));
    }
    if headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(&etag) {
        *resp.status_mut() = StatusCode::NOT_MODIFIED;
        *resp.body_mut() = Body::empty();
        resp.headers_mut().remove(header::CONTENT_LENGTH);
    }
    resp
}

pub fn regular_size(path: &Path) -> std::io::Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    Ok(if meta.file_type().is_file() { meta.len() } else { 0 })
}

/// Stream a regular file directly from disk with a metadata-based ETag and single
/// byte-range support, so many concurrent clients downloading wallpapers/APKs
/// never buffer whole files in RAM.
pub fn stream_file(
    path: &Path, content_type: &'static str, cache: &'static str,
    headers: &HeaderMap, method: &Method, max_bytes: u64,
) -> Option<Response> {
    if !fs::symlink_metadata(path).ok()?.file_type().is_file() { return None; }
    stream_open_file(fs::File::open(path).ok()?, content_type, cache, headers, method, max_bytes)
}

pub fn stream_open_file(
    mut file: fs::File, content_type: &'static str, cache: &'static str,
    headers: &HeaderMap, method: &Method, max_bytes: u64,
) -> Option<Response> {
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > max_bytes { return None; }
    let size = meta.len();
    let mtime = meta.modified().ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs()).unwrap_or(0);
    let etag = format!("\"{:x}-{:x}\"", size, mtime);
    if headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(etag.as_str()) {
        let mut out = Response::new(Body::empty());
        *out.status_mut() = StatusCode::NOT_MODIFIED;
        out.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
        out.headers_mut().insert(header::ETAG, HeaderValue::from_str(&etag).unwrap());
        return Some(out);
    }
    let (status, start, length) = match headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        Some(spec) if spec.starts_with("bytes=") => match parse_byte_range(&spec[6..], size) {
            Some((start, end)) => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
            None => {
                let mut out = empty(StatusCode::RANGE_NOT_SATISFIABLE);
                if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
                    out.headers_mut().insert(header::CONTENT_RANGE, v);
                }
                return Some(out);
            }
        },
        _ => (StatusCode::OK, 0, size),
    };
    if start > 0 {
        use std::io::Seek;
        file.seek(std::io::SeekFrom::Start(start)).ok()?;
    }
    let reader = tokio::fs::File::from_std(file);
    let reader = tokio::io::AsyncReadExt::take(reader, length);
    let stream = tokio_util::io::ReaderStream::with_capacity(reader, 64 * 1024);
    let mut out = Response::new(if *method == Method::HEAD { Body::empty() } else { Body::from_stream(stream) });
    *out.status_mut() = status;
    out.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    out.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    out.headers_mut().insert(header::ETAG, HeaderValue::from_str(&etag).unwrap());
    out.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    out.headers_mut().insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    out.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from_str(&length.to_string()).unwrap());
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {}-{}/{size}", start, start + length - 1)) {
            out.headers_mut().insert(header::CONTENT_RANGE, v);
        }
    }
    Some(out)
}

/// Parse a single `bytes=start-end`, `bytes=start-` or `bytes=-suffix` range.
pub fn parse_byte_range(spec: &str, size: u64) -> Option<(u64, u64)> {
    if size == 0 { return None; }
    let spec = spec.split(',').next()?.trim();
    let (left, right) = spec.split_once('-')?;
    let (start, end) = if left.is_empty() {
        let suffix: u64 = right.parse().ok()?;
        if suffix == 0 { return None; }
        (size.saturating_sub(suffix), size - 1)
    } else {
        let start: u64 = left.parse().ok()?;
        let end: u64 = if right.is_empty() { size - 1 } else { right.parse::<u64>().ok()?.min(size - 1) };
        (start, end)
    };
    (start < size && start <= end).then_some((start, end))
}

pub fn atomic_write(path: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".tmp-{}", uuid::Uuid::new_v4()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    // Only clean up a file we created. Concurrent writers use independent names.
    let mut f = opts.open(&tmp)?;
    let result = (|| {
        f.write_all(data)?;
        f.flush()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() { let _ = fs::remove_file(&tmp); }
    result
}

pub fn url_quote(name: &str) -> String {
    // RFC 3986 unreserved characters stay literal, matching urllib.parse.quote's default safe set.
    const SAFE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'.')
        .remove(b'-')
        .remove(b'_')
        .remove(b'~');
    percent_encoding::utf8_percent_encode(name, SAFE).to_string()
}

pub fn decode_path(raw: &str) -> String {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex_str, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

pub fn join_url(base: &str, part: &str) -> String {
    format!("{}/{}", base.trim_end_matches('/'), part)
}

pub fn sqlite_conn(path: &Path) -> rusqlite::Result<rusqlite::Connection> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

pub fn path_safe_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('/') && !name.contains('\\') && !name.contains('\0')
}
