//! Localhost HTTP/1.1 client (one connection per request, `Connection: close`) used by the
//! JSON-RPC HTTP client transport, in-repo tests and the mixed-testnet fuzzer. No TLS.

use std::fmt;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::http::{body_allowed_for_status, header, HeaderMap, StatusCode};
use super::url::{parse_url, Scheme};

/// Client-side transport error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientError(pub String);

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ClientError {}

/// A received HTTP response.
#[derive(Debug, Clone)]
pub struct ClientResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

/// Reads an HTTP response head (`status`, headers, bytes read past the head).
pub(crate) async fn read_response_head<R: AsyncRead + Unpin>(
    io: &mut R,
    max: usize,
) -> Result<(u16, HeaderMap, Vec<u8>), String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4) {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let rest = buf[end..].to_vec();
            let mut lines = head.split("\r\n");
            let status_line = lines.next().unwrap_or("");
            let mut parts = status_line.splitn(3, ' ');
            let proto = parts.next().unwrap_or("");
            if !proto.starts_with("HTTP/1.") {
                return Err(format!("malformed HTTP response {status_line:?}"));
            }
            let code: u16 = parts
                .next()
                .and_then(|c| c.parse().ok())
                .ok_or_else(|| format!("malformed HTTP status code {status_line:?}"))?;
            let mut headers = HeaderMap::new();
            for line in lines.filter(|l| !l.is_empty()) {
                if let Some((k, v)) = line.split_once(':') {
                    headers.append(k.trim(), v.trim());
                }
            }
            return Ok((code, headers, rest));
        }
        if buf.len() > max {
            return Err("HTTP response header too large".to_owned());
        }
        let n = io.read(&mut chunk).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("unexpected EOF".to_owned());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

struct BodyReader<'a> {
    io: &'a mut TcpStream,
    buf: Vec<u8>,
}

impl BodyReader<'_> {
    async fn fill(&mut self) -> Result<usize, String> {
        let mut chunk = [0u8; 16 * 1024];
        let n = self.io.read(&mut chunk).await.map_err(|e| e.to_string())?;
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(n)
    }

    async fn take(&mut self, n: usize) -> Result<Vec<u8>, String> {
        while self.buf.len() < n {
            if self.fill().await? == 0 {
                return Err("unexpected EOF".to_owned());
            }
        }
        Ok(self.buf.drain(..n).collect())
    }

    async fn line(&mut self) -> Result<String, String> {
        loop {
            if let Some(p) = self.buf.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = self.buf.drain(..=p).collect();
                return Ok(String::from_utf8_lossy(&raw).trim_end().to_owned());
            }
            if self.fill().await? == 0 {
                return Err("unexpected EOF".to_owned());
            }
        }
    }

    async fn read_until_eof(&mut self, max: usize) -> Result<Vec<u8>, String> {
        while self.buf.len() < max && self.fill().await? > 0 {}
        self.buf.truncate(max);
        Ok(std::mem::take(&mut self.buf))
    }

    async fn chunked(&mut self, max: usize) -> Result<Vec<u8>, String> {
        let mut body = Vec::new();
        loop {
            let line = self.line().await?;
            let size_str = line.split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(size_str, 16)
                .map_err(|_| format!("invalid chunk size {size_str:?}"))?;
            if size == 0 {
                while !self.line().await?.is_empty() {}
                return Ok(body);
            }
            let data = self.take(size).await?;
            let room = max.saturating_sub(body.len());
            body.extend_from_slice(&data[..data.len().min(room)]);
            self.line().await?;
            if body.len() >= max {
                return Ok(body);
            }
        }
    }
}

/// Sends one HTTP/1.1 request and reads the whole response. Successful (`2xx`) bodies longer
/// than `max_body` and other bodies longer than `max_error_body` are truncated. `timeout`
/// bounds the entire exchange.
pub async fn request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    timeout: Option<Duration>,
    max_body: usize,
    max_error_body: usize,
) -> Result<ClientResponse, ClientError> {
    let fut = request_inner(method, url, headers, body, max_body, max_error_body);
    match timeout {
        Some(t) => tokio::time::timeout(t, fut)
            .await
            .map_err(|_| ClientError("context deadline exceeded".to_owned()))?,
        None => fut.await,
    }
}

/// `POST` shorthand for [`request`] with an unbounded response body.
pub async fn post(
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    timeout: Option<Duration>,
) -> Result<ClientResponse, ClientError> {
    request("POST", url, headers, body, timeout, usize::MAX, usize::MAX).await
}

async fn request_inner(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    max_body: usize,
    max_error_body: usize,
) -> Result<ClientResponse, ClientError> {
    let parsed = parse_url(url).map_err(|e| ClientError(e.to_string()))?;
    if !matches!(parsed.scheme, Scheme::Http) {
        return Err(ClientError(format!(
            "unsupported protocol scheme {:?}",
            parsed.scheme.as_str()
        )));
    }
    let mut stream = TcpStream::connect(parsed.dial_addr())
        .await
        .map_err(|e| ClientError(format!("dial tcp {}: {e}", parsed.dial_addr())))?;
    let _ = stream.set_nodelay(true);

    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
        parsed.path_and_query,
        parsed.host_header()
    );
    let mut has_len = false;
    for (k, v) in headers {
        if k.is_empty() || k.contains([':', '\r', '\n']) || v.contains(['\r', '\n']) {
            continue;
        }
        if k.eq_ignore_ascii_case(header::CONTENT_LENGTH) {
            has_len = true;
        }
        if k.eq_ignore_ascii_case(header::HOST) || k.eq_ignore_ascii_case(header::CONNECTION) {
            continue;
        }
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    if !has_len && (!body.is_empty() || method == "POST" || method == "PUT") {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    stream
        .write_all(&out)
        .await
        .map_err(|e| ClientError(e.to_string()))?;

    let (code, resp_headers, rest) = read_response_head(&mut stream, 1 << 20)
        .await
        .map_err(ClientError)?;
    let status = StatusCode::from_u16(code).map_err(|e| ClientError(e.to_string()))?;
    let max_body = if status.is_success() {
        max_body
    } else {
        max_error_body
    };
    let mut reader = BodyReader {
        io: &mut stream,
        buf: rest,
    };
    let body = if method == "HEAD" || !body_allowed_for_status(status) {
        Vec::new()
    } else if resp_headers.has_token(header::TRANSFER_ENCODING, "chunked") {
        reader.chunked(max_body).await.map_err(ClientError)?
    } else if let Some(len) = resp_headers
        .get_str(header::CONTENT_LENGTH)
        .and_then(|s| s.parse::<usize>().ok())
    {
        let mut b = reader.take(len.min(max_body)).await.map_err(ClientError)?;
        b.truncate(max_body);
        b
    } else {
        reader.read_until_eof(max_body).await.map_err(ClientError)?
    };
    Ok(ClientResponse {
        status,
        headers: resp_headers,
        body,
    })
}
