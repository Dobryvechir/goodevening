//! The S3 protocol over HTTP: signed requests, listings, transfers in
//! parts, and the `/_exec` extension that runs commands on the server.

use crate::config::{DEFAULT_REGION, Endpoint, SavedS3};
use crate::sign;
use gm_core::gm_vfs::{CancelToken, Progress};
use md5::Digest;
use std::fmt;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};
use ureq::http::{Request, Response, StatusCode};
use ureq::{Agent, Body, SendBody};

/// Files up to this size are sent in one request, larger ones in such parts.
const PART: u64 = 16 << 20;
const MAX_PARTS: u64 = 10_000;
/// The largest object that one copy request may copy.
const MAX_COPY: u64 = 5 << 30;
const COPY_PART: u64 = 1 << 30;
const ATTEMPTS: u32 = 4;
const MAX_REPLY: u64 = 64 << 20;

/// An error answer of the server.
#[derive(Debug)]
pub struct ServerError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match (self.message.is_empty(), self.code.is_empty()) {
            (false, false) => write!(f, "{} ({})", self.message, self.code),
            (false, true) => write!(f, "{}", self.message),
            _ => write!(f, "The server answered {} {}", self.status, self.code),
        }
    }
}

impl std::error::Error for ServerError {}

/// The answer of the server behind `e`, if it is one.
pub fn server_error(e: &io::Error) -> Option<&ServerError> {
    e.get_ref().and_then(|e| e.downcast_ref())
}

pub fn other(m: impl Into<String>) -> io::Error {
    io::Error::other(m.into())
}

pub fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Cancelled")
}

/// Adds the item to an error message.
pub fn with_path(path: impl fmt::Display) -> impl FnOnce(io::Error) -> io::Error {
    move |e| io::Error::new(e.kind(), format!("{path}: {e}"))
}

/// Errors after which the next file would fail too: cancelled, no connection.
pub fn is_fatal(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(e.kind(), Interrupted | NotConnected | TimedOut)
}

/// Parses an XML answer; `Err` if it is not one or if it reports an error
/// (some operations do that after the status 200).
macro_rules! parse_xml {
    ($text:expr) => {{
        let doc = roxmltree::Document::parse($text).map_err(|e| other(format!("Unexpected answer of the server: {e}")))?;
        if doc.root_element().tag_name().name() == "Error" {
            return Err(io::Error::other(xml_error(200, doc.root_element())));
        }
        doc
    }};
}

fn child<'a>(n: roxmltree::Node<'a, '_>, name: &str) -> &'a str {
    n.children().find(|c| c.tag_name().name() == name).and_then(|c| c.text()).unwrap_or("")
}

fn xml_error(status: u16, n: roxmltree::Node) -> ServerError {
    ServerError { status, code: child(n, "Code").into(), message: child(n, "Message").into() }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            _ => out.push(c),
        }
    }
    out
}

/// One object of a listing.
#[derive(Clone, Debug)]
pub struct Object {
    pub key: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Default)]
pub struct Listing {
    pub objects: Vec<Object>,
    /// "Folders": key prefixes up to the next `/`, with it.
    pub prefixes: Vec<String>,
}

/// What a command has written since the last answer.
pub struct ExecOutput {
    pub status: String,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i64>,
    pub session: Option<String>,
    pub pid: Option<i64>,
}

struct Req<'a> {
    method: &'a str,
    bucket: &'a str,
    key: &'a str,
    query: &'a [(&'a str, &'a str)],
    headers: Vec<(&'a str, String)>,
    body: &'a [u8],
    /// Safe to send again after a failure.
    retry: bool,
    /// The server may work on it for minutes.
    slow: bool,
}

impl<'a> Req<'a> {
    fn new(method: &'a str, bucket: &'a str, key: &'a str) -> Req<'a> {
        Req { method, bucket, key, query: &[], headers: Vec::new(), body: b"", retry: true, slow: false }
    }
}

/// A request body that reports how much of it was sent.
struct Upload<'a, 'p> {
    data: &'a [u8],
    pos: usize,
    sent: &'a mut (dyn FnMut(u64) -> bool + 'p),
    cancelled: bool,
}

impl Read for Upload<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.data.len() - self.pos);
        if n > 0 && !(self.sent)(self.pos as u64) {
            self.cancelled = true;
            return Err(other("Cancelled"));
        }
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// (error, is it worth trying again?)
fn transport_error(e: ureq::Error) -> (io::Error, bool) {
    use ureq::Timeout;
    match e {
        ureq::Error::Io(e) => {
            let again = e.kind() != io::ErrorKind::ConnectionRefused;
            (io::Error::new(io::ErrorKind::NotConnected, e.to_string()), again)
        }
        ureq::Error::Timeout(t) => {
            let again = !matches!(t, Timeout::Resolve | Timeout::Connect);
            (io::Error::new(io::ErrorKind::TimedOut, "The server does not answer"), again)
        }
        ureq::Error::HostNotFound => (io::Error::new(io::ErrorKind::NotConnected, "The host was not found"), false),
        e => (io::Error::new(io::ErrorKind::NotConnected, e.to_string()), false),
    }
}

fn header<'a>(r: &'a Response<Body>, name: &str) -> &'a str {
    r.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

fn iso_time(s: &str) -> Option<SystemTime> {
    s.parse::<jiff::Timestamp>().ok().map(SystemTime::from)
}

fn http_time(s: &str) -> Option<SystemTime> {
    jiff::fmt::rfc2822::parse(s).ok().map(|z| SystemTime::from(z.timestamp()))
}

fn read_text(r: Response<Body>) -> io::Result<String> {
    let v = r.into_body().into_with_config().limit(MAX_REPLY).read_to_vec().map_err(|e| transport_error(e).0)?;
    Ok(String::from_utf8_lossy(&v).into_owned())
}

/// Reads until `n` bytes or the end of the file.
fn read_part(f: &mut std::fs::File, n: u64) -> io::Result<Vec<u8>> {
    let mut v = Vec::new();
    f.take(n).read_to_end(&mut v)?;
    Ok(v)
}

pub struct Client {
    agent: Agent,
    pub endpoint: Endpoint,
    pub region: String,
    pub access_key: String,
    secret_key: String,
    exec_token: String,
    pub label: String,
    windows: OnceLock<bool>,
}

impl Client {
    pub fn new(c: &SavedS3) -> Result<Client, String> {
        use ureq::tls::{RootCerts, TlsConfig};
        // Deprecated only for its lack of post-quantum key exchange; the
        // alternative (aws-lc) needs CMake and NASM to build.
        #[allow(deprecated)]
        let crypto = rustls::crypto::ring::default_provider();
        let tls = TlsConfig::builder()
            // The certificates the system trusts, private authorities included.
            .root_certs(RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(std::sync::Arc::new(crypto))
            .build();
        let agent = Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            // A redirected request would need another signature.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .user_agent("gm")
            .timeout_resolve(Some(Duration::from_secs(15)))
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_send_body(Some(Duration::from_secs(600)))
            .build()
            .new_agent();
        Ok(Client {
            agent,
            endpoint: Endpoint::parse(&c.endpoint)?,
            region: if c.region.is_empty() { DEFAULT_REGION.into() } else { c.region.clone() },
            access_key: c.access_key.clone(),
            secret_key: c.secret_key.clone(),
            exec_token: c.exec_token.clone(),
            label: c.label(),
            windows: OnceLock::new(),
        })
    }

    // ------------------------------------------------------------ requests

    fn send(&self, req: Req) -> io::Result<Response<Body>> {
        self.send_reporting(req, &mut |_| true)
    }

    /// Sends a request, several times if necessary. `sent` gets the number
    /// of body bytes sent so far and answers whether to go on.
    fn send_reporting(&self, req: Req, sent: &mut dyn FnMut(u64) -> bool) -> io::Result<Response<Body>> {
        let mut attempt = 1;
        loop {
            let again = match self.send_once(&req, sent) {
                Ok(r) if r.status().is_success() => return Ok(r),
                Ok(r) => {
                    let again = matches!(r.status().as_u16(), 429 | 500 | 502 | 503 | 504);
                    (Self::error_answer(r), again)
                }
                Err(e) => e,
            };
            if !again.1 || !req.retry || attempt == ATTEMPTS {
                return Err(again.0);
            }
            std::thread::sleep(Duration::from_millis(200 << attempt));
            attempt += 1;
        }
    }

    fn send_once(&self, req: &Req, sent: &mut dyn FnMut(u64) -> bool) -> Result<Response<Body>, (io::Error, bool)> {
        let mut path = self.endpoint.route.clone();
        path.push('/');
        if !req.bucket.is_empty() {
            path.push_str(&sign::uri_encode(req.bucket, false));
            if !req.key.is_empty() {
                path.push('/');
                path.push_str(&sign::uri_encode(req.key, true));
            }
        }
        let query = sign::query_string(req.query);
        let date = jiff::Timestamp::now().strftime("%Y%m%dT%H%M%SZ").to_string();
        let payload = sign::sha256_hex(req.body);
        let mut headers: Vec<(String, String)> = req.headers.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        headers.push(("host".into(), self.endpoint.host.clone()));
        headers.push(("x-amz-date".into(), date.clone()));
        headers.push(("x-amz-content-sha256".into(), payload.clone()));
        let keys = sign::Keys { access: &self.access_key, secret: &self.secret_key, region: &self.region };
        let auth = sign::authorization(&keys, req.method, &path, &query, &headers, &date, &payload);

        let mut url = format!("{}://{}{path}", self.endpoint.scheme, self.endpoint.host);
        if !query.is_empty() {
            url = format!("{url}?{query}");
        }
        let mut b = Request::builder().method(req.method).uri(url).header("authorization", auth);
        for (k, v) in &headers {
            b = b.header(k, v);
        }
        let bad = |e: ureq::http::Error| (other(format!("Invalid request: {e}")), false);
        let answer_time = Duration::from_secs(if req.slow { 1800 } else { 60 });
        macro_rules! run {
            ($request:expr) => {{
                let r = self.agent.configure_request($request);
                self.agent.run(r.timeout_recv_response(Some(answer_time)).timeout_recv_body(Some(answer_time)).build())
            }};
        }
        if !matches!(req.method, "PUT" | "POST") {
            return run!(b.body(()).map_err(bad)?).map_err(transport_error);
        }
        let mut body = Upload { data: req.body, pos: 0, sent, cancelled: false };
        let request = b.header("content-length", req.body.len().to_string()).body(SendBody::from_reader(&mut body)).map_err(bad)?;
        let r = run!(request);
        if body.cancelled {
            return Err((cancelled(), false));
        }
        r.map_err(transport_error)
    }

    fn error_answer(r: Response<Body>) -> io::Error {
        let status = r.status();
        let text = read_text(r).unwrap_or_default();
        let e = roxmltree::Document::parse(&text).ok().filter(|d| d.root_element().tag_name().name() == "Error");
        io::Error::other(match e {
            Some(d) => xml_error(status.as_u16(), d.root_element()),
            None => ServerError { status: status.as_u16(), code: status.canonical_reason().unwrap_or("").into(), message: String::new() },
        })
    }

    // ------------------------------------------------------------ listings

    /// (name, creation time) of the buckets.
    pub fn buckets(&self) -> io::Result<Vec<(String, Option<SystemTime>)>> {
        let text = read_text(self.send(Req::new("GET", "", ""))?)?;
        let doc = parse_xml!(&text);
        Ok(doc
            .descendants()
            .filter(|n| n.tag_name().name() == "Bucket")
            .map(|b| (child(b, "Name").to_string(), iso_time(child(b, "CreationDate"))))
            .collect())
    }

    /// The objects whose keys start with `prefix`; with `folders`, only
    /// those directly there, and the folders. Stops after `limit` items.
    pub fn list(&self, bucket: &str, prefix: &str, folders: bool, limit: Option<usize>, cancel: &CancelToken) -> io::Result<Listing> {
        let mut all = Listing::default();
        let mut token = String::new();
        let max = limit.unwrap_or(1000).min(1000).to_string();
        loop {
            let mut query = vec![("list-type", "2"), ("encoding-type", "url"), ("prefix", prefix), ("max-keys", max.as_str())];
            if folders {
                query.push(("delimiter", "/"));
            }
            if !token.is_empty() {
                query.push(("continuation-token", &token));
            }
            let mut req = Req::new("GET", bucket, "");
            req.query = &query;
            let text = read_text(self.send(req)?)?;
            let doc = parse_xml!(&text);
            let root = doc.root_element();
            let encoded = child(root, "EncodingType") == "url";
            let name = |s: &str| if encoded { sign::uri_decode(s) } else { s.to_string() };
            for n in root.children() {
                match n.tag_name().name() {
                    "Contents" => all.objects.push(Object {
                        key: name(child(n, "Key")),
                        size: child(n, "Size").parse().unwrap_or(0),
                        modified: iso_time(child(n, "LastModified")),
                    }),
                    "CommonPrefixes" => all.prefixes.push(name(child(n, "Prefix"))),
                    _ => {}
                }
            }
            let next = child(root, "NextContinuationToken");
            let done = child(root, "IsTruncated") != "true" || next.is_empty() || next == token;
            if done || limit.is_some_and(|l| all.objects.len() + all.prefixes.len() >= l) {
                return Ok(all);
            }
            if cancel.is_cancelled() {
                return Err(cancelled());
            }
            token = next.to_string();
        }
    }

    /// Is there anything whose key starts with `prefix`? (Always true for an
    /// existing bucket with an empty prefix.)
    pub fn folder_exists(&self, bucket: &str, prefix: &str) -> io::Result<bool> {
        let l = self.list(bucket, prefix, false, Some(1), &CancelToken::new())?;
        Ok(prefix.is_empty() || !l.objects.is_empty())
    }

    /// The size of an object; `None` if there is no such object.
    pub fn size(&self, bucket: &str, key: &str) -> io::Result<Option<u64>> {
        match self.send(Req::new("HEAD", bucket, key)) {
            Ok(r) => Ok(Some(header(&r, "content-length").parse().unwrap_or(0))),
            Err(e) if server_error(&e).is_some_and(|e| e.status == 404) => Ok(None),
            Err(e) => Err(e),
        }
    }

    // ------------------------------------------------------------- objects

    /// The first `max` bytes of an object.
    pub fn read_start(&self, bucket: &str, key: &str, max: u64) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        let r = self.send(Req::new("GET", bucket, key))?;
        r.into_body().into_reader().take(max).read_to_end(&mut v)?;
        Ok(v)
    }

    /// Copies an object to a local file. The file appears when it is
    /// complete. An interrupted transfer goes on where it stopped.
    pub fn download(&self, bucket: &str, key: &str, local: &Path, label: &str, progress: Progress) -> io::Result<()> {
        let mut tmp = local.as_os_str().to_owned();
        tmp.push(".gm-part");
        let tmp = Path::new(&tmp);
        let mut out = std::fs::File::create(tmp).map_err(with_path(local.display()))?;
        let r = self.download_to(bucket, key, &mut out, label, progress);
        if let Ok(Some(t)) = r {
            let _ = out.set_modified(t);
        }
        drop(out);
        let r = r.and_then(|_| std::fs::rename(tmp, local).map_err(with_path(local.display())));
        if r.is_err() {
            let _ = std::fs::remove_file(tmp);
        }
        r
    }

    /// Returns the modification time of the object.
    fn download_to(&self, bucket: &str, key: &str, out: &mut std::fs::File, label: &str, progress: Progress) -> io::Result<Option<SystemTime>> {
        let (mut done, mut total, mut etag, mut modified) = (0u64, 0u64, String::new(), None);
        let mut buf = vec![0u8; 256 * 1024];
        let mut failures = 0;
        if !progress(label, 0) {
            return Err(cancelled());
        }
        loop {
            let mut req = Req::new("GET", bucket, key);
            if done > 0 {
                req.headers = vec![("range", format!("bytes={done}-")), ("if-match", etag.clone())];
            }
            let r = self.send(req)?;
            if done == 0 {
                total = header(&r, "content-length").parse().map_err(|_| other("The server did not send the size"))?;
                etag = header(&r, "etag").to_string();
                modified = http_time(header(&r, "last-modified"));
            } else if r.status() != StatusCode::PARTIAL_CONTENT {
                return Err(other("The server cannot continue an interrupted transfer"));
            }
            let before = done;
            let mut body = r.into_body().into_reader();
            let failed = loop {
                match body.read(&mut buf) {
                    Ok(0) if done == total => return Ok(modified),
                    Ok(0) => break other("The connection was interrupted"),
                    Ok(n) => {
                        out.write_all(&buf[..n])?;
                        done += n as u64;
                        if !progress(label, done) {
                            return Err(cancelled());
                        }
                    }
                    Err(e) => break e,
                }
            };
            failures = if done > before { 1 } else { failures + 1 };
            if failures >= ATTEMPTS {
                return Err(io::Error::new(io::ErrorKind::NotConnected, failed.to_string()));
            }
        }
    }

    pub fn put(&self, bucket: &str, key: &str, body: &[u8], kind: &str, sent: &mut dyn FnMut(u64) -> bool) -> io::Result<()> {
        let mut req = Req::new("PUT", bucket, key);
        req.headers = vec![("content-type", kind.to_string())];
        req.body = body;
        self.send_reporting(req, sent).map(drop)
    }

    /// Copies a local file to an object.
    pub fn upload(&self, local: &Path, bucket: &str, key: &str, label: &str, progress: Progress) -> io::Result<()> {
        let kind = mime_guess::from_path(local).first_raw().unwrap_or("application/octet-stream");
        let mut f = std::fs::File::open(local)?;
        let size = f.metadata()?.len();
        if !progress(label, 0) {
            return Err(cancelled());
        }
        if size <= PART {
            let data = read_part(&mut f, PART + 1)?;
            if data.len() as u64 != size {
                return Err(other("The file changed while it was being read"));
            }
            return self.put(bucket, key, &data, kind, &mut |n| progress(label, n));
        }
        let part = PART.max(size.div_ceil(MAX_PARTS));
        self.multipart(bucket, key, Some(kind), |id| {
            let (mut parts, mut done) = (Vec::new(), 0u64);
            while done < size {
                let data = read_part(&mut f, part.min(size - done))?;
                if data.is_empty() {
                    return Err(other("The file changed while it was being read"));
                }
                let number = (parts.len() + 1).to_string();
                let query = [("partNumber", number.as_str()), ("uploadId", id)];
                let mut req = Req::new("PUT", bucket, key);
                req.query = &query;
                req.body = &data;
                let r = self.send_reporting(req, &mut |n| progress(label, done + n))?;
                parts.push(header(&r, "etag").to_string());
                done += data.len() as u64;
            }
            Ok(parts)
        })
    }

    /// An upload in parts: `send` gets its id and returns the parts' ETags.
    fn multipart(&self, bucket: &str, key: &str, kind: Option<&str>, send: impl FnOnce(&str) -> io::Result<Vec<String>>) -> io::Result<()> {
        let mut req = Req::new("POST", bucket, key);
        req.query = &[("uploads", "")];
        req.headers = kind.iter().map(|k| ("content-type", k.to_string())).collect();
        let text = read_text(self.send(req)?)?;
        let doc = parse_xml!(&text);
        let id = child(doc.root_element(), "UploadId");
        if id.is_empty() {
            return Err(other("Unexpected answer of the server: no UploadId"));
        }
        let query = [("uploadId", id)];
        let finish = || {
            let parts = send(id)?;
            let list: String = parts
                .iter()
                .enumerate()
                .map(|(i, e)| format!("<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>", i + 1, xml_escape(e)))
                .collect();
            let body = format!("<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{list}</CompleteMultipartUpload>");
            let mut req = Req::new("POST", bucket, key);
            req.query = &query;
            req.body = body.as_bytes();
            req.retry = false;
            req.slow = true;
            let text = read_text(self.send(req)?)?;
            parse_xml!(&text);
            Ok(())
        };
        let r = finish();
        if r.is_err() {
            // Otherwise the server keeps the parts for ever.
            let mut req = Req::new("DELETE", bucket, key);
            req.query = &query;
            let _ = self.send(req);
        }
        r
    }

    /// Copies an object on the server.
    pub fn copy(&self, from: (&str, &str), to: (&str, &str), size: u64) -> io::Result<()> {
        let source = format!("/{}/{}", sign::uri_encode(from.0, false), sign::uri_encode(from.1, true));
        if size <= MAX_COPY {
            let mut req = Req::new("PUT", to.0, to.1);
            req.headers = vec![("x-amz-copy-source", source)];
            req.slow = true;
            let text = read_text(self.send(req)?)?;
            parse_xml!(&text);
            return Ok(());
        }
        self.multipart(to.0, to.1, mime_guess::from_path(to.1).first_raw(), |id| {
            let mut parts = Vec::new();
            for start in (0..size).step_by(COPY_PART as usize) {
                let number = (parts.len() + 1).to_string();
                let query = [("partNumber", number.as_str()), ("uploadId", id)];
                let mut req = Req::new("PUT", to.0, to.1);
                req.query = &query;
                let range = format!("bytes={start}-{}", (start + COPY_PART).min(size) - 1);
                req.headers = vec![("x-amz-copy-source", source.clone()), ("x-amz-copy-source-range", range)];
                req.slow = true;
                let text = read_text(self.send(req)?)?;
                let doc = parse_xml!(&text);
                parts.push(child(doc.root_element(), "ETag").to_string());
            }
            Ok(parts)
        })
    }

    pub fn delete(&self, bucket: &str, key: &str) -> io::Result<()> {
        self.send(Req::new("DELETE", bucket, key)).map(drop)
    }

    /// Deletes any number of objects.
    pub fn delete_all(&self, bucket: &str, keys: &[String]) -> io::Result<()> {
        // XML cannot represent control characters.
        let (single, many): (Vec<&String>, Vec<&String>) = keys.iter().partition(|k| k.chars().any(|c| c < ' ' || "\u{fffe}\u{ffff}".contains(c)));
        for k in single {
            self.delete(bucket, k).map_err(with_path(k))?;
        }
        for group in many.chunks(1000) {
            let list: String = group.iter().map(|k| format!("<Object><Key>{}</Key></Object>", xml_escape(k))).collect();
            let body = format!("<Delete xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Quiet>true</Quiet>{list}</Delete>");
            let mut req = Req::new("POST", bucket, "");
            req.query = &[("delete", "")];
            req.headers =
                vec![("content-md5", data_encoding::BASE64.encode(&md5::Md5::digest(body.as_bytes()))), ("content-type", "application/xml".into())];
            req.body = body.as_bytes();
            req.slow = true;
            let text = read_text(self.send(req)?)?;
            let doc = parse_xml!(&text);
            let errors: Vec<_> = doc.root_element().children().filter(|n| n.tag_name().name() == "Error").collect();
            if let Some(e) = errors.first() {
                let more = if errors.len() > 1 { format!("\nand {} more", errors.len() - 1) } else { String::new() };
                return Err(other(format!("{}: {}{more}", child(*e, "Key"), xml_error(200, *e))));
            }
        }
        Ok(())
    }

    pub fn create_bucket(&self, bucket: &str) -> io::Result<()> {
        let body = if self.region == DEFAULT_REGION {
            String::new()
        } else {
            format!(
                "<CreateBucketConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><LocationConstraint>{}</LocationConstraint></CreateBucketConfiguration>",
                xml_escape(&self.region)
            )
        };
        let mut req = Req::new("PUT", bucket, "");
        req.body = body.as_bytes();
        self.send(req).map(drop)
    }

    /// Creates the bucket unless it exists.
    pub fn ensure_bucket(&self, bucket: &str) -> io::Result<()> {
        match self.send(Req::new("HEAD", bucket, "")) {
            Err(e) if server_error(&e).is_some_and(|e| e.status == 404) => self.create_bucket(bucket),
            r => r.map(drop),
        }
    }

    pub fn delete_bucket(&self, bucket: &str) -> io::Result<()> {
        self.send(Req::new("DELETE", bucket, "")).map(drop)
    }

    // ------------------------------------------------------------ commands

    pub fn can_execute(&self) -> bool {
        !self.exec_token.is_empty()
    }

    fn exec(&self, operation: &str, values: serde_json::Value) -> io::Result<serde_json::Value> {
        let request = Request::post(format!("{}/_exec{operation}", self.endpoint.url()))
            .header("content-type", "application/json")
            .body(values.to_string())
            .map_err(|e| other(e.to_string()))?;
        let t = Some(Duration::from_secs(60));
        let request = self.agent.configure_request(request).timeout_recv_response(t).timeout_recv_body(t).build();
        let r = self.agent.run(request).map_err(|e| transport_error(e).0)?;
        let status = r.status();
        let v = serde_json::from_str::<serde_json::Value>(&read_text(r)?).unwrap_or_default();
        let text = |name: &str| v[name].as_str().map(String::from);
        match (status.is_success(), text("error")) {
            (true, _) if v.is_object() => Ok(v),
            (false, Some(code)) => Err(io::Error::other(ServerError { status: status.as_u16(), code, message: text("message").unwrap_or_default() })),
            _ => Err(other(format!("The server does not support executing commands (it answered {status})"))),
        }
    }

    fn exec_output_of(v: serde_json::Value) -> ExecOutput {
        let text = |name: &str| v[name].as_str().unwrap_or("").to_string();
        ExecOutput {
            status: text("status"),
            stdout: text("stdout"),
            stderr: text("stderr"),
            exit_code: v["exit_code"].as_i64(),
            session: v["session"].as_str().map(String::from),
            pid: v["pid"].as_i64(),
        }
    }

    /// Starts `command` in the folder `cwd` (relative to the server's root).
    pub fn exec_start(&self, cwd: &str, command: &str, wait: u32) -> io::Result<ExecOutput> {
        if !self.can_execute() {
            return Err(other("No command token is set for this storage.\nSet it in the list of storages (F4): it is S3_EXEC_TOKEN of the server."));
        }
        let v = serde_json::json!({"token": self.exec_token, "cwd": cwd, "command": command, "wait": wait});
        self.exec("", v).map(Self::exec_output_of)
    }

    pub fn exec_output(&self, session: &str, wait: u32) -> io::Result<ExecOutput> {
        self.exec("/output", serde_json::json!({"session": session, "wait": wait})).map(Self::exec_output_of)
    }

    /// Sends input to a program; `None` closes its input.
    pub fn exec_input(&self, session: &str, text: Option<&str>) -> io::Result<()> {
        let v = match text {
            Some(t) => serde_json::json!({"session": session, "input": t}),
            None => serde_json::json!({"session": session, "eof": true}),
        };
        self.exec("/input", v).map(drop)
    }

    pub fn exec_kill(&self, session: &str) -> io::Result<()> {
        self.exec("/kill", serde_json::json!({"session": session})).map(drop)
    }

    /// Does the server run on Windows (whose shell is cmd)? Asked once.
    pub fn is_windows(&self) -> io::Result<bool> {
        if let Some(w) = self.windows.get() {
            return Ok(*w);
        }
        let o = self.exec_start(".", "echo %OS%", 10)?;
        Ok(*self.windows.get_or_init(|| o.stdout.trim_start().starts_with("Windows")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_369_353_600);
        assert_eq!(iso_time("2013-05-24T00:00:00.000Z"), Some(t));
        assert_eq!(http_time("Fri, 24 May 2013 00:00:00 GMT"), Some(t));
        assert_eq!(iso_time(""), None);
    }

    #[test]
    fn errors() {
        let parse = |s: &str| -> io::Result<()> {
            parse_xml!(s);
            Ok(())
        };
        assert!(parse("<Ok/>").is_ok());
        assert!(parse("nonsense").is_err());
        let e = parse("<Error><Code>NoSuchKey</Code><Message>Not there</Message></Error>").unwrap_err();
        assert_eq!(server_error(&e).unwrap().code, "NoSuchKey");
        assert_eq!(e.to_string(), "Not there (NoSuchKey)");
        assert_eq!(xml_escape("a<b>&\"c\"\r"), "a&lt;b&gt;&amp;&quot;c&quot;&#13;");
    }
}
