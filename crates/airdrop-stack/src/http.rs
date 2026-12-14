//! AirDrop용 최소 HTTP/1.1 서버 구현 (keep-alive, `Content-Length`, `chunked`).

use std::io;
use std::ops::Range;
use std::time::Duration;

use bytes::{Buf, Bytes, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_FIELDS: usize = 100;
const MAX_LINE: usize = 1024;
const MAX_INTERIM_RESPONSES: usize = 16;
const READ_CHUNK: usize = 64 * 1024;
// Four 16 KiB TLS records, including the four hex digits and both CRLFs.
pub(crate) const UPLOAD_FRAME: usize = 64 * 1024;
pub(crate) const UPLOAD_PAYLOAD: usize = UPLOAD_FRAME - 8;
/// 프레이밍(`Content-Length`/chunked) 없는 keep-alive 응답에서 추가 본문을 기다리는 유휴 시간.
const UNFRAMED_KEEP_ALIVE_IDLE: Duration = Duration::from_millis(300);
/// `Connection: close` 응답에서 EOF를 기다리는 최대 유휴 시간.
const CLOSE_DELIMITED_IDLE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn has_transfer_encoding(&self) -> bool {
        self.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("Transfer-Encoding"))
    }

    pub fn is_chunked(&self) -> bool {
        only_chunked(&self.headers)
    }

    pub fn has_conflicting_framing(&self) -> bool {
        invalid_framing(&self.version, &self.headers)
    }

    pub fn content_length(&self) -> Option<u64> {
        self.header("Content-Length").and_then(parse_content_length)
    }

    pub fn expects_continue(&self) -> bool {
        self.header("Expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
    }

    pub fn keep_alive(&self) -> bool {
        !connection_option(&self.headers, "close")
            && (self.version == "HTTP/1.1" || connection_option(&self.headers, "keep-alive"))
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub version: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn has_transfer_encoding(&self) -> bool {
        self.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("Transfer-Encoding"))
    }

    pub fn is_chunked(&self) -> bool {
        only_chunked(&self.headers)
    }

    pub fn has_conflicting_framing(&self) -> bool {
        invalid_framing(&self.version, &self.headers)
    }

    pub fn content_length(&self) -> Option<u64> {
        self.header("Content-Length").and_then(parse_content_length)
    }

    /// RFC 9112 §6.3: `1xx`, `204`, `304` 응답은 `Content-Length`/`Transfer-Encoding` 헤더가
    /// 있어도 본문이 없다.
    pub fn is_bodyless(&self) -> bool {
        matches!(self.status, 100..=199 | 204 | 304)
    }

    /// 서버가 `Connection: close`로 응답 후 연결 종료를 예고했는지 여부.
    pub fn closes_connection(&self) -> bool {
        connection_option(&self.headers, "close")
    }
}

fn only_chunked(headers: &[(String, String)]) -> bool {
    let mut fields = headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("Transfer-Encoding"));
    fields.next().is_some_and(|(_, v)| v.trim_matches([' ', '\t']).eq_ignore_ascii_case("chunked"))
        && fields.next().is_none()
}

fn invalid_framing(version: &str, headers: &[(String, String)]) -> bool {
    let mut lengths = headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("Content-Length"));
    let length = lengths.next();
    if headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("Transfer-Encoding")) {
        return version == "HTTP/1.0" || length.is_some() || !only_chunked(headers);
    }
    length.is_some_and(|(_, v)| parse_content_length(v).is_none() || lengths.next().is_some())
}

fn parse_content_length(raw: &str) -> Option<u64> {
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

fn connection_option(headers: &[(String, String)], option: &str) -> bool {
    headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("Connection"))
        .any(|(_, v)| v.split(',').any(|t| t.trim_matches([' ', '\t']).eq_ignore_ascii_case(option)))
}

fn token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

fn token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(token_byte)
}

fn request_target(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic())
}

fn field_value(s: &str) -> bool {
    s.bytes().all(|b| !b.is_ascii_control() || b == b'\t')
}

fn parse_field(line: &str) -> io::Result<(&str, &str)> {
    let (name, value) = line.split_once(':').ok_or_else(|| bad("invalid HTTP header"))?;
    if !token(name) || !field_value(value) {
        return Err(bad("invalid HTTP header"));
    }
    Ok((name, value.trim_matches([' ', '\t'])))
}

fn parse_fields<'a>(lines: impl Iterator<Item = &'a str>) -> io::Result<Vec<(String, String)>> {
    let mut fields = Vec::new();
    for line in lines {
        if fields.len() == MAX_FIELDS {
            return Err(bad("too many HTTP fields"));
        }
        let (name, value) = parse_field(line)?;
        fields.push((name.to_owned(), value.to_owned()));
    }
    Ok(fields)
}

fn validate_request_head(
    method: &str, path: &str, host: &str, content_type: Option<&str>, extra_headers: &[(&str, &str)],
) -> io::Result<()> {
    if !token(method) || !request_target(path) || !request_target(host) || content_type.is_some_and(|v| !field_value(v)) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid HTTP request head"));
    }
    for &(name, value) in extra_headers {
        if !token(name) || !field_value(value) || ["Content-Length", "Transfer-Encoding", "Host", "Connection"]
            .iter().any(|reserved| name.eq_ignore_ascii_case(reserved))
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid extra HTTP field"));
        }
    }
    Ok(())
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_owned())
}

fn parse_chunk_size(line: &str) -> io::Result<u64> {
    let error = || bad("invalid HTTP chunk size or extension");
    let digits = line.bytes().take_while(u8::is_ascii_hexdigit).count();
    let size = u64::from_str_radix(&line[..digits], 16).map_err(|_| error())?;
    let mut rest = &line[digits..];
    while !rest.is_empty() {
        rest = rest.trim_start_matches([' ', '\t']).strip_prefix(';').ok_or_else(error)?.trim_start_matches([' ', '\t']);
        let name_len = rest.bytes().take_while(|&b| token_byte(b)).count();
        if name_len == 0 {
            return Err(error());
        }
        rest = &rest[name_len..];
        let Some(value) = rest.trim_start_matches([' ', '\t']).strip_prefix('=') else { continue };
        rest = value.trim_start_matches([' ', '\t']);
        if let Some(quoted) = rest.strip_prefix('"') {
            let mut bytes = quoted.bytes().enumerate();
            loop {
                let (i, b) = bytes.next().ok_or_else(error)?;
                if b == b'"' {
                    rest = &quoted[i + 1..];
                    break;
                }
                let b = if b == b'\\' { bytes.next().ok_or_else(error)?.1 } else { b };
                if b.is_ascii_control() && b != b'\t' {
                    return Err(error());
                }
            }
        } else {
            let len = rest.bytes().take_while(|&b| token_byte(b)).count();
            if len == 0 {
                return Err(error());
            }
            rest = &rest[len..];
        }
    }
    Ok(size)
}

/// 버퍼링된 HTTP 연결.
pub struct HttpConn<S> {
    stream: S,
    buf: BytesMut,
    pos: usize,
}

impl<S: AsyncRead + AsyncWrite + Unpin> HttpConn<S> {
    pub fn new(stream: S) -> Self {
        Self { stream, buf: BytesMut::new(), pos: 0 }
    }

    pub fn into_inner(self) -> S {
        self.stream
    }

    fn pending(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    /// 소켓에서 읽어 버퍼 뒤에 붙인다. `read_buf`는 취소 안전하므로 `select!`/`timeout`으로
    /// 중단되어도 버퍼에 쓰레기 바이트가 남지 않는다.
    async fn fill(&mut self, max: usize) -> io::Result<usize> {
        self.buf.advance(self.pos);
        self.pos = 0;
        if self.buf.capacity() == self.buf.len() {
            self.buf.reserve(max);
        }
        (&mut self.stream).take(max as u64).read_buf(&mut self.buf).await
    }

    async fn read_delimiter(&mut self, delimiter: &[u8], max: usize) -> io::Result<Option<usize>> {
        let mut start = 0;
        loop {
            let pending = self.pending();
            let limit = max + delimiter.len();
            if let Some(offset) = find(&pending[start..pending.len().min(limit)], delimiter) {
                return Ok(Some(start + offset));
            }
            if pending.len() >= limit {
                return Err(bad("HTTP field exceeds size limit"));
            }
            start = pending.len().saturating_sub(delimiter.len() - 1);
            if self.fill(limit - pending.len()).await? == 0 {
                return if self.pending().is_empty() { Ok(None) } else { Err(io::ErrorKind::UnexpectedEof.into()) };
            }
        }
    }

    /// 피어가 연결을 닫을 때(EOF 또는 오류)까지 기다린다. 그 사이 도착한 바이트는 다음 요청을
    /// 위해 버퍼에 보존한다. 취소 안전하므로 `select!`에서 다른 future와 경쟁시킬 수 있다.
    ///
    /// 피어가 닫으면 `Ok(())`. 응답을 기다리는 동안 미리 보낸(pipelined) 데이터가 16 KiB 상한을
    /// 넘으면 무한 대기하지 않고 `InvalidData` 오류를 즉시 돌려준다 (다시 호출해도 같은 오류).
    pub async fn wait_peer_closed(&mut self) -> io::Result<()> {
        loop {
            let buffered = self.pending().len();
            if buffered > MAX_HEADER_BYTES {
                return Err(bad("응답 대기 중 미리 보낸 데이터가 너무 큼"));
            }
            match self.fill(MAX_HEADER_BYTES + 1 - buffered).await {
                Ok(0) | Err(_) => return Ok(()),
                Ok(_) => {}
            }
        }
    }

    /// 다음 요청 헤더를 읽는다. 요청 사이에서 연결이 정상 종료되면 `None`.
    pub async fn read_request(&mut self) -> io::Result<Option<Request>> {
        let Some(end) = self.read_delimiter(b"\r\n\r\n", MAX_HEADER_BYTES).await? else { return Ok(None); };
        let head = std::str::from_utf8(&self.pending()[..end]).map_err(|_| bad("헤더가 UTF-8 아님"))?;
        let mut lines = head.split("\r\n");
        let mut parts = lines.next().unwrap_or_default().split(' ');
        let (Some(method), Some(path), Some(version)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(bad("잘못된 요청 줄"));
        };
        if !token(method) || !request_target(path) || parts.next().is_some() {
            return Err(bad("잘못된 요청 줄"));
        }
        if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
            return Err(bad("지원하지 않는 HTTP 버전"));
        }
        let headers = parse_fields(lines)?;
        let req = Request {
            method: method.to_owned(),
            path: path.to_owned(),
            version: version.to_owned(),
            headers,
        };
        self.pos += end + 4;
        Ok(Some(req))
    }

    pub fn body(&mut self, req: &Request) -> io::Result<BodyReader<'_, S>> {
        if req.has_conflicting_framing() {
            return Err(bad("ambiguous or unsupported Transfer-Encoding / Content-Length framing"));
        }
        let kind = if req.is_chunked() {
            BodyKind::ChunkSize
        } else {
            match req.header("Content-Length") {
                Some(_) => BodyKind::Length(req.content_length().ok_or_else(|| bad("invalid Content-Length"))?),
                None => BodyKind::Length(0),
            }
        };
        Ok(BodyReader { conn: self, kind })
    }

    pub async fn write_continue(&mut self) -> io::Result<()> {
        self.stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
        self.stream.flush().await
    }

    pub async fn write_response(
        &mut self,
        status: u16,
        content_type: Option<&str>,
        body: &[u8],
        keep_alive: bool,
    ) -> io::Result<()> {
        let bodyless = matches!(status, 100..=199 | 204 | 304);
        if !(100..=599).contains(&status) || (bodyless && !body.is_empty()) || content_type.is_some_and(|v| !field_value(v)) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid HTTP response head"));
        }
        let mut head = format!("HTTP/1.1 {status} {}\r\n", reason(status));
        if !bodyless {
            head.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        if let Some(ct) = content_type {
            head.push_str(&format!("Content-Type: {ct}\r\n"));
        }
        head.push_str(if keep_alive { "Connection: keep-alive\r\n\r\n" } else { "Connection: close\r\n\r\n" });
        self.stream.write_all(head.as_bytes()).await?;
        self.stream.write_all(body).await?;
        self.stream.flush().await
    }

    pub async fn shutdown(&mut self) -> io::Result<()> {
        self.stream.shutdown().await
    }

    /// HTTP/1.1 고정 길이 요청 전송.
    pub async fn write_request(
        &mut self,
        method: &str,
        path: &str,
        host: &str,
        content_type: Option<&str>,
        body: &[u8],
        extra_headers: &[(&str, &str)],
    ) -> io::Result<()> {
        validate_request_head(method, path, host, content_type, extra_headers)?;
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: AirDrop/1.0\r\nAccept: */*\r\nAccept-Language: en-us\r\nAccept-Encoding: identity\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(ct) = content_type {
            head.push_str(&format!("Content-Type: {ct}\r\n"));
        }
        for (k, v) in extra_headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("Connection: keep-alive\r\n\r\n");
        self.stream.write_all(head.as_bytes()).await?;
        if !body.is_empty() {
            self.stream.write_all(body).await?;
        }
        self.stream.flush().await
    }

    /// HTTP/1.1 chunked 요청 헤더만 전송한다 (`/Upload` 스트리밍용).
    pub async fn write_chunked_request_head(
        &mut self,
        method: &str,
        path: &str,
        host: &str,
        content_type: &str,
        extra_headers: &[(&str, &str)],
    ) -> io::Result<()> {
        validate_request_head(method, path, host, Some(content_type), extra_headers)?;
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: AirDrop/1.0\r\nAccept: */*\r\nAccept-Language: en-us\r\nAccept-Encoding: identity\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\n"
        );
        for (k, v) in extra_headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("Connection: keep-alive\r\n\r\n");
        self.stream.write_all(head.as_bytes()).await?;
        self.stream.flush().await
    }

    /// chunked 본문 조각을 전송한다.
    pub async fn write_chunk(&mut self, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut prefix = [0; 2 * size_of::<usize>() + 2];
        let mut cursor = io::Cursor::new(prefix.as_mut_slice());
        io::Write::write_fmt(&mut cursor, format_args!("{:x}\r\n", data.len()))?;
        let len = cursor.position() as usize;
        // Windows IoSlice 하나에 담을 수 있는 길이는 u32까지다.
        if data.len() > u32::MAX as usize {
            self.stream.write_all(&prefix[..len]).await?;
            self.stream.write_all(data).await?;
            self.stream.write_all(b"\r\n").await?;
            return self.stream.flush().await;
        }
        let mut slices = &mut [
            io::IoSlice::new(&prefix[..len]),
            io::IoSlice::new(data),
            io::IoSlice::new(b"\r\n"),
        ][..];
        while !slices.is_empty() {
            let written = self.stream.write_vectored(slices).await?;
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            io::IoSlice::advance_slices(&mut slices, written);
        }
        self.stream.flush().await
    }

    /// Drain each full batch before rustls accepts the next one into a partly full buffer.
    pub(crate) async fn write_upload_chunk(
        &mut self,
        reader: &mut (impl AsyncRead + Unpin),
        frame: &mut [u8],
        size: usize,
    ) -> io::Result<()> {
        debug_assert!((1..=UPLOAD_PAYLOAD).contains(&size));
        let mut prefix = io::Cursor::new(&mut *frame);
        io::Write::write_fmt(&mut prefix, format_args!("{size:x}\r\n"))?;
        let start = prefix.position() as usize;
        let end = start + size;
        reader.read_exact(&mut frame[start..end]).await?;
        frame[end..end + 2].copy_from_slice(b"\r\n");
        self.stream.write_all(&frame[..end + 2]).await?;
        if size == UPLOAD_PAYLOAD {
            self.stream.flush().await?;
        }
        Ok(())
    }

    /// chunked 본문을 종료한다 (`0\r\n\r\n`).
    pub async fn finish_chunked(&mut self) -> io::Result<()> {
        self.stream.write_all(b"0\r\n\r\n").await?;
        self.stream.flush().await
    }

    /// HTTP/1.1 응답 헤더를 읽는다 (`100 Continue` 포함 그대로 반환할지 선택 가능).
    pub async fn read_response_raw(&mut self) -> io::Result<Response> {
        let end = self.read_delimiter(b"\r\n\r\n", MAX_HEADER_BYTES).await?.ok_or(io::ErrorKind::UnexpectedEof)?;
        let head = std::str::from_utf8(&self.pending()[..end]).map_err(|_| bad("response headers are not UTF-8"))?;
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or_default();
        let mut parts = status_line.split(' ');
        let (Some(ver), Some(code)) = (parts.next(), parts.next()) else {
            return Err(bad("invalid HTTP response line"));
        };
        if !matches!(ver, "HTTP/1.0" | "HTTP/1.1") {
            return Err(bad("unsupported HTTP version"));
        }
        if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad("invalid HTTP status code"));
        }
        let status: u16 = code.parse().map_err(|_| bad("invalid HTTP status code"))?;
        if !(100..=599).contains(&status) || !field_value(status_line) {
            return Err(bad("invalid HTTP response line"));
        }
        let headers = parse_fields(lines)?;
        let response = Response { version: ver.to_owned(), status, headers };
        if response.has_conflicting_framing() {
            return Err(bad("ambiguous or unsupported Transfer-Encoding / Content-Length framing"));
        }
        self.pos += end + 4;
        Ok(response)
    }

    /// 프로토콜 전환을 제외한 중간 응답을 건너뛰고 최종 응답을 읽는다.
    pub async fn read_response(&mut self) -> io::Result<Response> {
        for _ in 0..=MAX_INTERIM_RESPONSES {
            let resp = self.read_response_raw().await?;
            if resp.status == 101 {
                return Err(bad("HTTP protocol upgrade is unsupported"));
            }
            if resp.status >= 200 {
                return Ok(resp);
            }
        }
        Err(bad("too many interim HTTP responses"))
    }

    /// 응답 본문 전체를 RFC 9112 §6.3 순서대로 엄격하게 읽는다 (`max` 초과 시 오류).
    ///
    /// 프레이밍(`Content-Length`/chunked)이 없는 응답은 EOF까지가 본문이며, EOF 없이 유휴 시간이
    /// 지나면 잘린 본문을 `Ok`로 돌려주지 않고 `TimedOut` 오류를 낸다.
    pub async fn read_response_body(&mut self, resp: &Response, max: usize) -> io::Result<Vec<u8>> {
        self.read_body_framed(resp, max, false).await
    }

    /// [`Self::read_response_body`]와 같되, 프레이밍 없는 keep-alive 응답(iOS `/Upload` 200 OK)은
    /// 본문 바이트가 하나도 없으면 짧은 유휴 시간 뒤에 끝낸다.
    /// `/Upload` 최종 응답 전용이며 그 밖의 요청에는 쓰지 않는다.
    pub async fn read_response_body_allow_empty_keepalive(
        &mut self,
        resp: &Response,
        max: usize,
    ) -> io::Result<Vec<u8>> {
        self.read_body_framed(resp, max, true).await
    }

    async fn read_body_framed(
        &mut self,
        resp: &Response,
        max: usize,
        allow_empty_keepalive: bool,
    ) -> io::Result<Vec<u8>> {
        if resp.has_conflicting_framing() {
            return Err(bad("ambiguous or unsupported Transfer-Encoding / Content-Length framing"));
        }
        if resp.is_bodyless() {
            return Ok(Vec::new());
        }
        if resp.is_chunked() {
            let mut reader = BodyReader { conn: self, kind: BodyKind::ChunkSize };
            return reader.read_all(max).await;
        }
        if resp.header("Content-Length").is_some() {
            let len = resp.content_length().ok_or_else(|| bad("잘못된 Content-Length"))?;
            let mut reader = BodyReader { conn: self, kind: BodyKind::Length(len) };
            return reader.read_all(max).await;
        }
        // Content-Length와 chunked가 모두 없는 응답: 연결 종료(EOF)까지가 본문이다.
        let lenient = allow_empty_keepalive && !resp.closes_connection()
            && (resp.version == "HTTP/1.1" || connection_option(&resp.headers, "keep-alive"));
        let mut out = Vec::new();
        loop {
            let pending = self.pending();
            if pending.len() > max - out.len() {
                return Err(bad("응답 본문이 너무 큼"));
            }
            out.extend_from_slice(pending);
            self.pos = self.buf.len();
            let remaining = (max - out.len()).saturating_add(1).min(READ_CHUNK);
            let idle = if lenient && out.is_empty() { UNFRAMED_KEEP_ALIVE_IDLE } else { CLOSE_DELIMITED_IDLE };
            match tokio::time::timeout(idle, self.fill(remaining)).await {
                Ok(Ok(0)) => break,
                Ok(Ok(_)) => (),
                Ok(Err(e)) => return Err(e),
                Err(_) if lenient && out.is_empty() => break,
                Err(_) => {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "응답 본문이 EOF 없이 중단됨"));
                }
            }
        }
        Ok(out)
    }

    /// 버퍼의 한 줄(CRLF 제외)을 꺼낸다.
    async fn read_line(&mut self) -> io::Result<&str> {
        let end = self.read_delimiter(b"\r\n", MAX_LINE).await?.ok_or(io::ErrorKind::UnexpectedEof)?;
        let start = self.pos;
        self.pos += end + 2;
        std::str::from_utf8(&self.buf[start..start + end]).map_err(|_| bad("invalid HTTP chunk line"))
    }
}

enum BodyKind {
    Length(u64),
    ChunkSize,
    ChunkData(u64),
    Trailers { bytes: usize, fields: usize },
    Done,
}

/// 요청 본문 스트리밍 리더.
pub struct BodyReader<'a, S> {
    conn: &'a mut HttpConn<S>,
    kind: BodyKind,
}

impl<S: AsyncRead + AsyncWrite + Unpin> BodyReader<'_, S> {
    pub(crate) fn at_chunk_boundary(&self) -> bool {
        matches!(self.kind, BodyKind::ChunkSize) && self.conn.pending().is_empty()
    }

    /// 다음 본문 조각. 본문 끝이면 `None`.
    pub async fn next_chunk(&mut self) -> io::Result<Option<Vec<u8>>> {
        Ok(self.next_range(u64::MAX).await?.map(|range| self.conn.buf[range].to_vec()))
    }

    /// Give the extraction worker ownership of the payload without copying it.
    pub(crate) async fn next_shared_chunk(&mut self) -> io::Result<Option<Bytes>> {
        let Some(range) = self.next_range(u64::MAX).await? else { return Ok(None) };
        let consumed = std::mem::take(&mut self.conn.pos);
        Ok(Some(self.conn.buf.split_to(consumed).freeze().slice(range)))
    }

    async fn next_range(&mut self, budget: u64) -> io::Result<Option<Range<usize>>> {
        let (remaining, chunked) = loop {
            match self.kind {
                BodyKind::Length(0) | BodyKind::Done => return Ok(None),
                BodyKind::Length(n) => break (n, false),
                BodyKind::ChunkData(n) => break (n, true),
                BodyKind::ChunkSize => {
                    let size = parse_chunk_size(self.conn.read_line().await?)?;
                    self.kind = if size == 0 { BodyKind::Trailers { bytes: 0, fields: 0 } } else { BodyKind::ChunkData(size) };
                }
                BodyKind::Trailers { bytes, fields } => {
                    let line = self.conn.read_line().await?;
                    let total = bytes + line.len() + 2;
                    if total > MAX_HEADER_BYTES {
                        return Err(bad("chunk trailers too large"));
                    }
                    if line.is_empty() {
                        self.kind = BodyKind::Done;
                        return Ok(None);
                    }
                    let (name, _) = parse_field(line)?;
                    if fields == MAX_FIELDS || name.eq_ignore_ascii_case("Content-Length") || name.eq_ignore_ascii_case("Transfer-Encoding") {
                        return Err(bad("too many trailer fields or forbidden framing field"));
                    }
                    self.kind = BodyKind::Trailers { bytes: total, fields: fields + 1 };
                }
            }
        };
        if remaining > budget {
            return Err(bad("본문이 너무 큼"));
        }
        let want = remaining.min(READ_CHUNK as u64) as usize;
        let trailer_len = if chunked && want as u64 == remaining { 2 } else { 0 };
        if self.conn.pending().is_empty() && self.conn.fill(want + trailer_len).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        // TLS may expose one plaintext record per read. Drain ready records without
        // waiting for the next record or reading past this HTTP body fragment.
        while self.conn.pending().len() < want {
            let left = want - self.conn.pending().len();
            tokio::select! {
                biased;
                read = self.conn.fill(left) => if read? == 0 { break },
                () = std::future::ready(()) => break,
            }
        }
        let n = want.min(self.conn.pending().len());
        let left = remaining - n as u64;
        let mut consumed = n;
        if chunked && left == 0 {
            // CRLF 확인이 중단되어도 재호출로 마지막 데이터 조각을 반환할 수 있어야 한다.
            consumed += 2;
            while self.conn.pending().len() < consumed {
                if self.conn.fill(consumed - self.conn.pending().len()).await? == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
            if &self.conn.pending()[n..consumed] != b"\r\n" {
                return Err(bad("청크 뒤 CRLF 누락"));
            }
            self.kind = BodyKind::ChunkSize;
        } else if chunked {
            self.kind = BodyKind::ChunkData(left);
        } else {
            self.kind = BodyKind::Length(left);
        }
        let start = self.conn.pos;
        self.conn.pos += consumed;
        Ok(Some(start..start + n))
    }

    /// 본문 전체를 읽는다 (`max` 초과 시 오류).
    pub async fn read_all(&mut self, max: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(range) = self.next_range((max - out.len()) as u64).await? {
            out.extend_from_slice(&self.conn.buf[range]);
        }
        Ok(out)
    }

    /// 남은 본문을 버린다 (keep-alive 유지를 위해).
    pub async fn drain(&mut self, max: u64) -> io::Result<()> {
        let mut budget = max;
        while let Some(range) = self.next_range(budget).await? {
            budget -= range.len() as u64;
        }
        Ok(())
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

pub fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        204 => "No Content",
        304 => "Not Modified",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        507 => "Insufficient Storage",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_size_checks_extensions_quotes_and_overflow() {
        assert_eq!(parse_chunk_size(r#"a ; flag ; note = "a;\"b\\c"; id=xy"#).unwrap(), 10);
        assert_eq!(parse_chunk_size("FFFFFFFFFFFFFFFF").unwrap(), u64::MAX);
        for line in ["", "+1", "10000000000000000", "1;", "1;a=", "1;a=\"", "1;a=\"x\"b", "1;a=\0", "1;a=\"\\\x7f\"", "1;a=é"] {
            assert_eq!(parse_chunk_size(line).unwrap_err().kind(), io::ErrorKind::InvalidData, "{line:?}");
        }
    }

    #[tokio::test]
    async fn request_and_response_reject_ambiguous_transfer_codings() {
        for (version, coding) in [
            ("HTTP/1.0", "chunked"), ("HTTP/1.1", "chunked,"), ("HTTP/1.1", "\u{a0}chunked"),
            ("HTTP/1.1", "chunked\r\nTransfer-Encoding: "), ("HTTP/1.1", "chunked\r\nContent-Length: 0"),
        ] {
            let fields = format!("Transfer-Encoding: {coding}\r\n\r\n");
            let (stream, mut peer) = tokio::io::duplex(512);
            peer.write_all(format!("POST / {version}\r\n{fields}").as_bytes()).await.unwrap();
            let mut conn = HttpConn::new(stream);
            let req = conn.read_request().await.unwrap().unwrap();
            assert!(req.has_conflicting_framing());
            assert!(conn.body(&req).is_err());
            for status in [103, 200, 304] {
                let (stream, mut peer) = tokio::io::duplex(512);
                peer.write_all(format!("{version} {status} Test\r\n{fields}").as_bytes()).await.unwrap();
                assert_eq!(HttpConn::new(stream).read_response_raw().await.unwrap_err().kind(), io::ErrorKind::InvalidData);
            }
        }
    }

    #[tokio::test]
    async fn field_count_limits_apply_to_requests_responses_and_trailers() {
        for count in [MAX_FIELDS, MAX_FIELDS + 1] {
            let fields = "X:\r\n".repeat(count) + "\r\n";
            let (stream, mut peer) = tokio::io::duplex(4096);
            peer.write_all(format!("GET / HTTP/1.1\r\n{fields}").as_bytes()).await.unwrap();
            assert_eq!(HttpConn::new(stream).read_request().await.is_ok(), count == MAX_FIELDS);
            let (stream, mut peer) = tokio::io::duplex(4096);
            peer.write_all(format!("HTTP/1.1 204 No Content\r\n{fields}").as_bytes()).await.unwrap();
            assert_eq!(HttpConn::new(stream).read_response().await.is_ok(), count == MAX_FIELDS);
            assert_eq!(read_trailers(&fields).await.is_ok(), count == MAX_FIELDS);
        }
        for name in ["cOnTenT-Length", "Transfer-Encoding"] {
            assert_eq!(read_trailers(&format!("{name}: x\r\n\r\n")).await.unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }

    async fn read_trailers(fields: &str) -> io::Result<Vec<u8>> {
        let (stream, mut peer) = tokio::io::duplex(4096);
        peer.write_all(format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n{fields}").as_bytes()).await?;
        let mut conn = HttpConn::new(stream);
        let resp = conn.read_response().await?;
        conn.read_response_body(&resp, 0).await
    }

    #[tokio::test]
    async fn writers_reject_invalid_heads_before_sending_bytes() {
        let (stream, mut peer) = tokio::io::duplex(4096);
        let mut conn = HttpConn::new(stream);
        for (method, path, host, ct, extra) in [
            ("P OST", "/", "pc", "text/plain", ("X", "ok")),
            ("POST", "/é", "pc", "text/plain", ("X", "ok")),
            ("POST", "/", "pc\r\nX: x", "text/plain", ("X", "ok")),
            ("POST", "/", "pc", "bad\nvalue", ("X", "ok")),
            ("POST", "/", "pc", "text/plain", ("X", "\x7f")),
            ("POST", "/", "pc", "text/plain", ("X Y", "ok")),
            ("POST", "/", "pc", "text/plain", ("content-length", "9")),
            ("POST", "/", "pc", "text/plain", ("Transfer-Encoding", "chunked")),
        ] {
            assert!(conn.write_request(method, path, host, Some(ct), b"", &[extra]).await.is_err());
            assert!(conn.write_chunked_request_head(method, path, host, ct, &[extra]).await.is_err());
        }
        assert!(conn.write_response(200, Some("text/plain\r\nX: y"), b"", true).await.is_err());
        assert!(conn.write_response(204, None, b"x", true).await.is_err());
        conn.write_response(204, None, b"", true).await.unwrap();
        conn.shutdown().await.unwrap();
        let mut wire = Vec::new();
        peer.read_to_end(&mut wire).await.unwrap();
        assert_eq!(wire, b"HTTP/1.1 204 No Content\r\nConnection: keep-alive\r\n\r\n");
    }

    #[tokio::test]
    async fn body_batches_ready_records_without_waiting_for_the_next_one() {
        let record = vec![7u8; READ_CHUNK / 4];
        let (tail, mut peer) = tokio::io::duplex(16);
        let reader = AsyncReadExt::chain(std::io::Cursor::new(record.clone()), std::io::Cursor::new(record.clone()))
            .chain(tail);
        let mut conn = HttpConn::new(tokio::io::join(reader, tokio::io::sink()));
        let mut body = BodyReader { conn: &mut conn, kind: BodyKind::Length((record.len() * 2 + 1) as u64) };
        let first = tokio::select! {
            biased;
            result = body.next_shared_chunk() => result.unwrap().unwrap(),
            () = std::future::ready(()) => panic!("waited for an unavailable record"),
        };
        assert_eq!(first.as_ref(), [record.as_slice(), record.as_slice()].concat());
        peer.write_all(b"xy").await.unwrap();
        assert_eq!(body.next_shared_chunk().await.unwrap().unwrap().as_ref(), b"x");
        assert!(body.next_shared_chunk().await.unwrap().is_none());
        assert_eq!(conn.stream.read_u8().await.unwrap(), b'y');
    }

    #[tokio::test]
    async fn upload_chunk_reads_short_inputs_and_writes_exact_wire_bytes() {
        let mut frame = vec![0; UPLOAD_FRAME];
        let data = vec![0xa5; UPLOAD_PAYLOAD];
        let (mut producer, mut source) = tokio::io::duplex(997);
        let (stream, mut wire) = tokio::io::duplex(1031);
        let send = async {
            let mut conn = HttpConn::new(stream);
            conn.write_upload_chunk(&mut source, &mut frame, UPLOAD_PAYLOAD).await.unwrap();
            conn.write_upload_chunk(&mut source, &mut frame, 1).await.unwrap();
            conn.finish_chunked().await.unwrap();
        };
        let feed = async {
            producer.write_all(&data).await.unwrap();
            producer.write_all(b"x").await.unwrap();
        };
        let mut bytes = Vec::new();
        let (_, _, received) = tokio::join!(send, feed, wire.read_to_end(&mut bytes));
        assert_eq!(received.unwrap(), UPLOAD_FRAME + 6 + 5);
        assert_eq!(&bytes[..6], b"fff8\r\n");
        assert_eq!(&bytes[6..UPLOAD_FRAME - 2], data);
        assert_eq!(&bytes[UPLOAD_FRAME - 2..], b"\r\n1\r\nx\r\n0\r\n\r\n");
    }

    #[tokio::test]
    async fn chunk_writer_preserves_framing_across_short_writes() {
        let (stream, mut peer) = tokio::io::duplex(3);
        let mut conn = HttpConn::new(stream);
        let send = async {
            conn.write_chunk(b"").await.unwrap();
            conn.write_chunk(b"abcdefghijklmnop").await.unwrap();
            conn.finish_chunked().await.unwrap();
            conn.shutdown().await.unwrap();
        };
        let mut wire = Vec::new();
        let (_, count) = tokio::join!(send, peer.read_to_end(&mut wire));
        assert_eq!(count.unwrap(), wire.len());
        assert_eq!(wire, b"10\r\nabcdefghijklmnop\r\n0\r\n\r\n");
    }

    #[tokio::test(start_paused = true)]
    async fn oversized_chunk_is_rejected_before_waiting_for_its_data() {
        for drain in [false, true] {
            let (stream, mut peer) = tokio::io::duplex(4096);
            peer.write_all(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n3\r\n").await.unwrap();
            let mut conn = HttpConn::new(stream);
            let req = conn.read_request().await.unwrap().unwrap();
            let mut body = conn.body(&req).unwrap();
            let result = tokio::time::timeout(Duration::from_secs(1), async {
                if drain { body.drain(4).await } else { body.read_all(4).await.map(drop) }
            }).await.unwrap();
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn upload_worker_shares_body_storage_and_preserves_pipelined_bytes() {
        let (stream, mut peer) = tokio::io::duplex(4096);
        peer.write_all(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\nGET /next HTTP/1.1\r\n\r\n").await.unwrap();
        let mut conn = HttpConn::new(stream);
        let req = conn.read_request().await.unwrap().unwrap();
        let payload_ptr = conn.pending()[3..].as_ptr();
        let mut body = conn.body(&req).unwrap();
        let first = body.next_shared_chunk().await.unwrap().unwrap();
        assert_eq!(first.as_ptr(), payload_ptr);
        let second = body.next_shared_chunk().await.unwrap().unwrap();
        assert!(body.next_shared_chunk().await.unwrap().is_none());
        assert_eq!(conn.read_request().await.unwrap().unwrap().path, "/next");
        drop(conn);
        assert_eq!((&first[..], &second[..]), (&b"abc"[..], &b"de"[..]));
    }

    #[tokio::test(start_paused = true)]
    async fn chunk_read_resumes_at_split_delimiter_and_trailers() {
        let (stream, mut peer) = tokio::io::duplex(4096);
        peer.write_all(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2;ext=a\r\nab\r").await.unwrap();
        let mut conn = HttpConn::new(stream);
        let req = conn.read_request().await.unwrap().unwrap();
        let mut body = conn.body(&req).unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(1), body.next_chunk()).await.is_err());
        assert!(!body.at_chunk_boundary());
        peer.write_all(b"\n").await.unwrap();
        assert_eq!(body.next_chunk().await.unwrap().unwrap(), b"ab");
        assert!(body.at_chunk_boundary());
        peer.write_all(b"0\r").await.unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(1), body.next_chunk()).await.is_err());
        assert!(!body.at_chunk_boundary());
        peer.write_all(b"\nX: one\r\n").await.unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(1), body.next_chunk()).await.is_err());
        assert!(!body.at_chunk_boundary());
        peer.write_all(b"Y: two\r\n\r\nGET /next HTTP/1.1\r\n\r\n").await.unwrap();
        assert!(body.next_chunk().await.unwrap().is_none());
        assert_eq!(conn.read_request().await.unwrap().unwrap().path, "/next");
    }

    #[tokio::test]
    async fn response_rejects_invalid_framing_before_reading_payload() {
        for fields in [
            "Transfer-Encoding: chunked\r\nContent-Length: 0",
            "Content-Length: 1\r\nContent-Length: 0",
            "Transfer-Encoding: gzip",
            "Content-Length: +1",
            "Content-Length: 4097",
        ] {
            let (client, mut server) = tokio::io::duplex(4096);
            server.write_all(format!("HTTP/1.1 200 OK\r\n{fields}\r\n\r\n").as_bytes()).await.unwrap();
            let mut conn = HttpConn::new(client);
            let err = tokio::time::timeout(Duration::from_secs(1), async {
                let resp = conn.read_response().await?;
                conn.read_response_body(&resp, 4096).await
            })
                .await.unwrap().unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{fields}");
        }
    }

    #[tokio::test]
    async fn malformed_header_lines_are_rejected_in_both_directions() {
        for field in ["Content-Length : 1", " Content-Length: 1", "MissingColon", "X: value\nignored", "X: \x7f", "Náme: x"] {
            let (client, mut peer) = tokio::io::duplex(4096);
            peer.write_all(format!("POST /Ask HTTP/1.1\r\n{field}\r\n\r\n").as_bytes()).await.unwrap();
            assert_eq!(HttpConn::new(client).read_request().await.unwrap_err().kind(), io::ErrorKind::InvalidData);
            let (client, mut peer) = tokio::io::duplex(4096);
            peer.write_all(format!("HTTP/1.1 200 OK\r\n{field}\r\n\r\n").as_bytes()).await.unwrap();
            assert_eq!(HttpConn::new(client).read_response().await.unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        for status in ["HTTP/1.1 ２００ OK", "HTTP/1.1 200 O\0K", "HTTP/1.1 200 OK\x7f"] {
            let (client, mut peer) = tokio::io::duplex(512);
            peer.write_all(format!("{status}\r\n\r\n").as_bytes()).await.unwrap();
            assert_eq!(HttpConn::new(client).read_response_raw().await.unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        let (client, mut peer) = tokio::io::duplex(512);
        peer.write_all("HTTP/1.1 200 완료\r\nX-Name: 장치\r\n\r\n".as_bytes()).await.unwrap();
        assert_eq!(HttpConn::new(client).read_response().await.unwrap().header("X-Name"), Some("장치"));
    }

    #[tokio::test]
    async fn limits_trailers_and_interim_responses() {
        for (interim, success) in [(MAX_INTERIM_RESPONSES, true), (MAX_INTERIM_RESPONSES + 1, false)] {
            let (client, mut peer) = tokio::io::duplex(4096);
            let messages = "HTTP/1.1 103 Early Hints\r\n\r\n".repeat(interim) + "HTTP/1.1 204 No Content\r\n\r\n";
            peer.write_all(messages.as_bytes()).await.unwrap();
            assert_eq!(HttpConn::new(client).read_response().await.is_ok(), success);
        }
        let (client, mut peer) = tokio::io::duplex(2 * MAX_HEADER_BYTES);
        let field = "X: ".to_owned() + &"a".repeat(995) + "\r\n";
        let wire = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n".to_owned()
            + &field.repeat(MAX_HEADER_BYTES / field.len() + 1) + "\r\n";
        peer.write_all(wire.as_bytes()).await.unwrap();
        let mut conn = HttpConn::new(client);
        let resp = conn.read_response().await.unwrap();
        assert_eq!(conn.read_response_body(&resp, 1024).await.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test(start_paused = true)]
    async fn keepalive_idle_exception_requires_an_empty_body() {
        for wire in ["HTTP/1.1 200 OK\r\n\r\npartial", "HTTP/1.0 200 OK\r\n\r\n"] {
            let (client, mut peer) = tokio::io::duplex(4096);
            peer.write_all(wire.as_bytes()).await.unwrap();
            let mut conn = HttpConn::new(client);
            let resp = conn.read_response().await.unwrap();
            let err = conn.read_response_body_allow_empty_keepalive(&resp, 1024).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn unframed_upload_with_body_waits_for_eof_after_first_byte() {
        let (client, mut peer) = tokio::io::duplex(4096);
        peer.write_all(b"HTTP/1.1 200 OK\r\n\r\nfirst").await.unwrap();
        let mut conn = HttpConn::new(client);
        let resp = conn.read_response().await.unwrap();
        let writer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            peer.write_all(b" last").await.unwrap();
        });
        assert_eq!(conn.read_response_body_allow_empty_keepalive(&resp, 1024).await.unwrap(), b"first last");
        writer.await.unwrap();
    }

    /// iOS `/Upload` 응답처럼 keep-alive인데 Content-Length·chunked가 모두 없으면 EOF를 기다리지 않는다.
    #[tokio::test(start_paused = true)]
    async fn unframed_keep_alive_response_body_does_not_wait_for_eof() {
        let (client, mut server) = tokio::io::duplex(4096);
        server.write_all(b"HTTP/1.1 200 OK\r\nConnection: keep-alive\r\n\r\n").await.unwrap();
        let mut conn = HttpConn::new(client);
        let resp = conn.read_response().await.unwrap();
        assert_eq!(resp.status, 200);
        assert!(!resp.closes_connection());
        // 서버는 연결을 닫지 않는다
        let body = tokio::time::timeout(
            Duration::from_secs(5),
            conn.read_response_body_allow_empty_keepalive(&resp, 1024),
        )
        .await
        .expect("본문 읽기가 EOF를 기다리며 멈춤")
        .unwrap();
        assert!(body.is_empty());
        drop(server);
    }

    /// 엄격한 `read_response_body`는 EOF 없이 멈춘 본문을 잘린 채 `Ok`로 돌려주지 않는다.
    #[tokio::test(start_paused = true)]
    async fn strict_body_read_errors_instead_of_returning_truncated_body() {
        for head in ["HTTP/1.1 200 OK\r\nConnection: close\r\n\r\npart", "HTTP/1.1 200 OK\r\n\r\npart"] {
            let (client, mut server) = tokio::io::duplex(4096);
            server.write_all(head.as_bytes()).await.unwrap();
            let mut conn = HttpConn::new(client);
            let resp = conn.read_response().await.unwrap();
            let err = conn.read_response_body(&resp, 1024).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{head:?}");
            drop(server);
        }
    }

    /// RFC 9112 §6.3: `304`/`204`/`1xx`는 `Content-Length`·chunked 헤더가 있어도 본문이 없으므로
    /// keep-alive 스트림의 다음 응답을 삼키지 않는다.
    #[tokio::test(start_paused = true)]
    async fn bodyless_status_with_framing_headers_keeps_next_response_intact() {
        let (client, mut server) = tokio::io::duplex(4096);
        server
            .write_all(
                b"HTTP/1.1 304 Not Modified\r\nContent-Length: 5\r\n\r\n\
                  HTTP/1.1 204 No Content\r\nTransfer-Encoding: chunked\r\n\r\n\
                  HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello",
            )
            .await
            .unwrap();
        let mut conn = HttpConn::new(client);
        for status in [304, 204] {
            let resp = conn.read_response().await.unwrap();
            assert_eq!(resp.status, status);
            assert!(resp.is_bodyless());
            assert!(conn.read_response_body(&resp, 1024).await.unwrap().is_empty());
        }
        let resp = conn.read_response().await.unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(conn.read_response_body(&resp, 1024).await.unwrap(), b"hello");

        // 잘못된 Content-Length는 close-delimited로 넘어가지 않고 즉시 오류
        server.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: abc\r\n\r\n").await.unwrap();
        assert_eq!(conn.read_response().await.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    /// 응답 대기 중 미리 보낸 데이터가 16 KiB를 넘으면 무한 대기 대신 즉시 오류를 돌려준다.
    #[tokio::test(start_paused = true)]
    async fn wait_peer_closed_is_bounded_for_pipelined_bytes() {
        let (mut peer, stream) = tokio::io::duplex(64 * 1024);
        let mut conn = HttpConn::new(stream);
        peer.write_all(&vec![b'x'; MAX_HEADER_BYTES + 1]).await.unwrap();
        let res = tokio::time::timeout(Duration::from_secs(1), conn.wait_peer_closed())
            .await
            .expect("상한 초과 시에도 대기가 끝나지 않음");
        assert_eq!(res.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(conn.wait_peer_closed().await.is_err(), "다시 호출해도 즉시 같은 오류");
    }

    #[tokio::test(start_paused = true)]
    async fn close_delimited_response_body_reads_until_eof() {
        let (client, mut server) = tokio::io::duplex(4096);
        server.write_all(b"HTTP/1.1 200 OK\r\nConnection: Close\r\n\r\nhel").await.unwrap();
        let mut conn = HttpConn::new(client);
        let resp = conn.read_response().await.unwrap();
        assert!(resp.closes_connection());
        let writer = tokio::spawn(async move {
            // keep-alive 유휴 한도(300ms)보다 늦게 도착해도 본문에 포함되어야 한다
            tokio::time::sleep(Duration::from_secs(2)).await;
            server.write_all(b"lo").await.unwrap();
        });
        assert_eq!(conn.read_response_body(&resp, 1024).await.unwrap(), b"hello");
        writer.await.unwrap();
    }

    /// 읽기 future가 중간에 취소되어도 버퍼가 오염되지 않는다 (`select!`/`timeout` 안전성).
    #[tokio::test(start_paused = true)]
    async fn cancelled_read_leaves_buffer_intact() {
        let (mut peer, stream) = tokio::io::duplex(4096);
        let mut conn = HttpConn::new(stream);
        assert!(tokio::time::timeout(Duration::from_millis(10), conn.read_request()).await.is_err());
        peer.write_all(b"POST /Ask HTTP/1.1\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        assert_eq!(conn.read_request().await.unwrap().unwrap().path, "/Ask");
    }

    #[tokio::test(start_paused = true)]
    async fn wait_peer_closed_detects_eof_and_keeps_early_bytes() {
        let (mut peer, stream) = tokio::io::duplex(4096);
        let mut conn = HttpConn::new(stream);
        peer.write_all(b"POST /Upload HTTP/1.1\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        // 피어가 살아 있는 동안에는 끝나지 않는다
        assert!(tokio::time::timeout(Duration::from_millis(50), conn.wait_peer_closed()).await.is_err());
        drop(peer);
        conn.wait_peer_closed().await.unwrap();
        assert_eq!(conn.read_request().await.unwrap().unwrap().path, "/Upload");
    }

    /// 단일 읽기에 상한을 넘는 응답 헤더나 청크 줄이 구분자와 함께 들어와도 거부된다.
    #[tokio::test(start_paused = true)]
    async fn single_read_oversized_response_header_and_chunk_line_are_rejected() {
        let (client, mut server) = tokio::io::duplex(64 * 1024);
        let mut head = b"HTTP/1.1 200 OK\r\nX-Pad: ".to_vec();
        head.resize(MAX_HEADER_BYTES + 32, b'a');
        head.extend_from_slice(b"\r\n\r\n");
        server.write_all(&head).await.unwrap();
        let mut conn = HttpConn::new(client);
        assert_eq!(conn.read_response().await.unwrap_err().kind(), io::ErrorKind::InvalidData);
        drop(server);

        let (client, mut server) = tokio::io::duplex(64 * 1024);
        let mut chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;".to_vec();
        chunked.extend(std::iter::repeat_n(b'z', MAX_LINE + 16));
        chunked.extend_from_slice(b"\r\nhello\r\n0\r\n\r\n");
        server.write_all(&chunked).await.unwrap();
        let mut conn = HttpConn::new(client);
        let resp = conn.read_response().await.unwrap();
        assert_eq!(conn.read_response_body(&resp, 1024).await.unwrap_err().kind(), io::ErrorKind::InvalidData);
        drop(server);
    }
}
