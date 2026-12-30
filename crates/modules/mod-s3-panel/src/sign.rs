//! AWS Signature Version 4 (the `Authorization` header).

use ring::{digest, hmac};
use std::fmt::Write;

pub const ALGORITHM: &str = "AWS4-HMAC-SHA256";

fn hex(data: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(data)
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, data).as_ref())
}

fn hmac(key: &[u8], text: &str) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), text.as_bytes())
}

/// Percent-encodes everything but the unreserved characters (and `/` in paths).
pub fn uri_encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) || (keep_slash && b == b'/') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Decodes `%XX`, and `+` as a space (`encoding-type=url` listings).
pub fn uri_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let code = if b[i] == b'%' { b.get(i + 1..i + 3).and_then(|h| data_encoding::HEXUPPER_PERMISSIVE.decode(h).ok()) } else { None };
        match code {
            Some(c) => {
                out.push(c[0]);
                i += 3;
            }
            None => {
                out.push(if b[i] == b'+' { b' ' } else { b[i] });
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The query string: encoded and sorted, as it is signed and sent.
pub fn query_string(query: &[(&str, &str)]) -> String {
    let mut v: Vec<(String, String)> = query.iter().map(|(k, v)| (uri_encode(k, false), uri_encode(v, false))).collect();
    v.sort();
    v.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")
}

pub struct Keys<'a> {
    pub access: &'a str,
    pub secret: &'a str,
    pub region: &'a str,
}

/// The value of the `Authorization` header. `path` and `query` are already
/// encoded; `headers` (lower-case names) are all signed and must include
/// `host` and `x-amz-date`; `date` is `YYYYMMDDTHHMMSSZ`.
pub fn authorization(keys: &Keys, method: &str, path: &str, query: &str, headers: &[(String, String)], date: &str, payload_hash: &str) -> String {
    let mut h: Vec<(&str, String)> = headers.iter().map(|(k, v)| (k.as_str(), v.split_whitespace().collect::<Vec<_>>().join(" "))).collect();
    h.sort();
    let names = h.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(";");
    let lines: String = h.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let canonical = format!("{method}\n{path}\n{query}\n{lines}\n{names}\n{payload_hash}");
    let day = &date[..8];
    let scope = format!("{day}/{}/s3/aws4_request", keys.region);
    let to_sign = format!("{ALGORITHM}\n{date}\n{scope}\n{}", sha256_hex(canonical.as_bytes()));
    let mut key = hmac(format!("AWS4{}", keys.secret).as_bytes(), day);
    for part in [keys.region, "s3", "aws4_request"] {
        key = hmac(key.as_ref(), part);
    }
    let signature = hex(hmac(key.as_ref(), &to_sign).as_ref());
    format!("{ALGORITHM} Credential={}/{scope},SignedHeaders={names},Signature={signature}", keys.access)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example "GET Object" of the AWS documentation.
    #[test]
    fn aws_example() {
        let keys = Keys { access: "AKIAIOSFODNN7EXAMPLE", secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", region: "us-east-1" };
        let empty = sha256_hex(b"");
        let headers = [
            ("host", "examplebucket.s3.amazonaws.com"),
            ("range", "bytes=0-9"),
            ("x-amz-content-sha256", &empty),
            ("x-amz-date", "20130524T000000Z"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let a = authorization(&keys, "GET", "/test.txt", "", &headers, "20130524T000000Z", &empty);
        assert!(a.ends_with("Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"), "{a}");
    }

    #[test]
    fn encoding() {
        assert_eq!(uri_encode("a b/ü+~", true), "a%20b/%C3%BC%2B~");
        assert_eq!(uri_encode("a/b", false), "a%2Fb");
        assert_eq!(uri_decode("a+b%20c%2B%C3%BC%zz%"), "a b c+ü%zz%");
        assert_eq!(query_string(&[("prefix", "a b/"), ("delimiter", "/"), ("uploads", "")]), "delimiter=%2F&prefix=a%20b%2F&uploads=");
    }
}
