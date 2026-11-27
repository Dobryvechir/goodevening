//! Encoding / decoding of files with operations parsed from a key file: a
//! byte-exact port of `codec.py`. Used by `gm --e|--d|--pe|--pd` and by
//! F9 → Commands → Encoded archives.
//!
//! `--pe` / `--pd` work like `--e` / `--d`, but first ask for a password (at
//! least 1 character) and de-obfuscate the key file bytes before parsing:
//! `key[i] = key[i] ^ password[i % len(password)]`, password as UTF-8.
//!
//! Key file parsing: scan characters; on `*`, `+`, `^`, `$` or `#` collect the
//! following hex digits until a non-hex character (an odd count is padded with
//! a leading `0`). Operations with no digits are skipped; no operations is an
//! error.
//!
//! Operations (encoding applies them in key order, decoding applies the
//! inverses in reverse order):
//! - `^`  `data[i] ^= code[i % len]`
//! - `+`  `data[i] = data[i] + code[i % len]` (mod 256)
//! - `*`  code is N big-endian 2-byte numbers, a permutation of 0..N-1; each
//!   full block of N bytes becomes `new[j] = old[code[j]]`; a trailing partial
//!   block is left unchanged.
//! - `$`  inserts the code bytes at the very beginning of the file.
//! - `#`  appends the code bytes at the very end of the file.
//!
//! - `@`  checksum: at most 4 hex digits are read as a number N (more digits
//!   are skipped); N must be a power of 2 (1, 2, 4, …, 0x8000), otherwise the
//!   `@` is ignored. Only the first valid `@` counts, wherever it is in the
//!   key, and it is applied before all other operations: the original data
//!   is split into N-byte big-endian words (the last one padded with zeros)
//!   and their sum modulo 2^(8·N) is appended to the data as N bytes.
//!   Decoding removes these N bytes, computes the sum of the decoded data
//!   again and reports the file as corrupted when they differ.
//!
//! `$` and `#` are only honoured before the first or after the last of the
//! `^`, `+`, `*` operations; between them they are ignored. So encoding is
//! `trailing(core(leading(checksum(data))))`: the leading `$`/`#` bytes are wrapped
//! around the data and then transformed by the core operations together with
//! it (positions count from the new beginning), the trailing ones are added
//! around the core result as they are. Decoding checks and removes those
//! bytes; when they do not match, the file is corrupted and nothing is
//! written.
//!
//! The input is processed in chunks: `BUFFER_SIZE` without `*` operations,
//! otherwise a multiple of L = lcm of all `*` sizes (L itself if
//! L >= `BUFFER_SIZE`, else the largest multiple of L that fits), so
//! permutation blocks never straddle a chunk boundary. `^` and `+` use the
//! absolute file position.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

pub const BUFFER_SIZE: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Xor(Vec<u8>),
    Add(Vec<u8>),
    Perm(Vec<usize>),
    /// `$`: bytes inserted at the beginning of the file.
    Prefix(Vec<u8>),
    /// `#`: bytes appended at the end of the file.
    Suffix(Vec<u8>),
    /// `@`: an N-byte checksum of the original data appended to it, before
    /// all other operations (N is a power of 2). Always first in the list.
    Checksum(usize),
}

/// The most hex digits a `@` reads.
const CHECKSUM_DIGITS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Encode,
    Decode,
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Parses the key. Python decodes the key as UTF-8 with replacement; every
/// ASCII byte survives that decoding unchanged and all operators and hex
/// digits are ASCII, so scanning the raw bytes gives the same result.
pub fn parse_key(text: &[u8]) -> Result<Vec<Op>, String> {
    let mut ops = Vec::new();
    let mut checksum = None;
    let (mut i, n) = (0, text.len());
    while i < n {
        let ch = text[i];
        i += 1;
        if !matches!(ch, b'*' | b'+' | b'^' | b'$' | b'#' | b'@') {
            continue;
        }
        let start = i;
        while i < n && hex_val(text[i]).is_some() {
            i += 1;
        }
        if ch == b'@' {
            let size = text[start..i.min(start + CHECKSUM_DIGITS)].iter().fold(0usize, |v, &b| (v << 4) | hex_val(b).unwrap() as usize);
            if checksum.is_none() && size.is_power_of_two() {
                checksum = Some(size);
            }
            continue;
        }
        let mut digits: Vec<u8> = text[start..i].iter().map(|&b| hex_val(b).unwrap()).collect();
        if digits.is_empty() {
            continue;
        }
        if digits.len() % 2 == 1 {
            digits.insert(0, 0);
        }
        let code: Vec<u8> = digits.chunks(2).map(|p| (p[0] << 4) | p[1]).collect();
        ops.push((ch, code));
    }
    // `$` / `#` between the first and the last core operation are ignored.
    let is_core = |op: u8| matches!(op, b'*' | b'+' | b'^');
    let first = ops.iter().position(|(op, _)| is_core(*op));
    let last = ops.iter().rposition(|(op, _)| is_core(*op));
    if let (Some(first), Some(last)) = (first, last) {
        let mut i = 0;
        ops.retain(|(op, _)| {
            let keep = is_core(*op) || i < first || i > last;
            i += 1;
            keep
        });
    }
    if ops.is_empty() && checksum.is_none() {
        return Err("key file contains no operations".into());
    }
    checksum.map(|n| Ok(Op::Checksum(n))).into_iter().chain(ops.into_iter().map(|(op, code)| prepare(op, code))).collect()
}

fn prepare(op: u8, code: Vec<u8>) -> Result<Op, String> {
    match op {
        b'^' => Ok(Op::Xor(code)),
        b'+' => Ok(Op::Add(code)),
        b'$' => Ok(Op::Prefix(code)),
        b'#' => Ok(Op::Suffix(code)),
        _ => {
            if code.len() % 2 == 1 {
                return Err(format!("'*' code has odd byte length {}: {}", code.len(), to_hex(&code)));
            }
            let perm: Vec<usize> = code.chunks(2).map(|p| ((p[0] as usize) << 8) | p[1] as usize).collect();
            let mut sorted = perm.clone();
            sorted.sort_unstable();
            if sorted.iter().enumerate().any(|(i, &v)| i != v) {
                let list = perm.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(", ");
                return Err(format!("'*' code is not a permutation of 0..{}: [{list}]", perm.len() as i64 - 1));
            }
            Ok(Op::Perm(perm))
        }
    }
}

pub fn unmask_key(data: &mut [u8], password: &[u8]) {
    let m = password.len();
    for (i, b) in data.iter_mut().enumerate() {
        *b ^= password[i % m];
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

pub fn buffer_size(ops: &[Op]) -> Result<usize, String> {
    let mut lcm: Option<u64> = None;
    for op in ops {
        if let Op::Perm(p) = op {
            let n = p.len() as u64;
            lcm = Some(match lcm {
                None => n,
                Some(l) => (l / gcd(l, n)).checked_mul(n).ok_or("permutation block size is too large")?,
            });
        }
    }
    match lcm {
        None => Ok(BUFFER_SIZE),
        Some(l) => {
            let l = usize::try_from(l).map_err(|_| "permutation block size is too large".to_string())?;
            Ok(if l >= BUFFER_SIZE { l } else { BUFFER_SIZE / l * l })
        }
    }
}

fn apply_xor(data: &mut [u8], code: &[u8], offset: u64) {
    let m = code.len();
    let mut k = (offset % m as u64) as usize;
    for b in data.iter_mut() {
        *b ^= code[k];
        k += 1;
        if k == m {
            k = 0;
        }
    }
}

fn apply_add(data: &mut [u8], code: &[u8], decode: bool, offset: u64) {
    let m = code.len();
    let mut k = (offset % m as u64) as usize;
    for b in data.iter_mut() {
        *b = if decode { b.wrapping_sub(code[k]) } else { b.wrapping_add(code[k]) };
        k += 1;
        if k == m {
            k = 0;
        }
    }
}

fn apply_perm(data: &mut [u8], perm: &[usize], inverse: bool) {
    let n = perm.len();
    let mut old = vec![0u8; n];
    for block in data.chunks_exact_mut(n) {
        old.copy_from_slice(block);
        for (j, &src) in perm.iter().enumerate() {
            if inverse {
                block[src] = old[j];
            } else {
                block[j] = old[src];
            }
        }
    }
}

/// Applies all operations in place to `data`, which starts at file position `offset`.
pub fn apply_ops(mode: Mode, ops: &[Op], data: &mut [u8], offset: u64) {
    let decode = mode == Mode::Decode;
    let mut run = |op: &Op| match op {
        Op::Xor(c) => apply_xor(data, c, offset),
        Op::Add(c) => apply_add(data, c, decode, offset),
        Op::Perm(p) => apply_perm(data, p, decode),
        // They change the length: handled by `process`.
        Op::Prefix(_) | Op::Suffix(_) | Op::Checksum(_) => {}
    };
    if decode { ops.iter().rev().for_each(&mut run) } else { ops.iter().for_each(&mut run) }
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match r.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

/// The `@` checksum: the sum of the data as N-byte big-endian words (the last
/// one padded with zeros) modulo 2^(8·N).
struct Checksum {
    /// Sum of the bytes at each position within a word; at most
    /// 255 · (file size / N), so no overflow below 2^56 bytes.
    lanes: Vec<u64>,
    pos: usize,
}

impl Checksum {
    fn new(n: usize) -> Checksum {
        Checksum { lanes: vec![0; n], pos: 0 }
    }

    fn update(&mut self, data: &[u8]) {
        let n = self.lanes.len();
        for &b in data {
            self.lanes[self.pos] += u64::from(b);
            self.pos += 1;
            if self.pos == n {
                self.pos = 0;
            }
        }
    }

    /// The N-byte sum, most significant byte first.
    fn finish(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.lanes.len()];
        let mut carry = 0u64;
        for (o, &lane) in out.iter_mut().zip(&self.lanes).rev() {
            let total = lane + carry;
            *o = total as u8;
            carry = total >> 8;
        }
        out
    }
}

/// Passes `inner` through and then yields its `@` checksum.
struct AppendChecksum<R> {
    inner: R,
    sum: Checksum,
    /// The finished checksum and how much of it was yielded.
    tail: Option<(Vec<u8>, usize)>,
}

impl<R: Read> Read for AppendChecksum<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.tail.is_none() {
            let r = self.inner.read(buf)?;
            if r > 0 || buf.is_empty() {
                self.sum.update(&buf[..r]);
                return Ok(r);
            }
            self.tail = Some((self.sum.finish(), 0));
        }
        let (tail, done) = self.tail.as_mut().unwrap();
        let k = buf.len().min(tail.len() - *done);
        buf[..k].copy_from_slice(&tail[*done..*done + k]);
        *done += k;
        Ok(k)
    }
}

/// The bytes the `$` / `#` operations add, before (`lead_*`) and after
/// (`trail_*`) the core `^` / `+` / `*` operations, and the `@` checksum size.
#[derive(Debug, Default, PartialEq, Eq)]
struct Wrap {
    checksum: Option<usize>,
    lead_prefix: Vec<u8>,
    lead_suffix: Vec<u8>,
    trail_prefix: Vec<u8>,
    trail_suffix: Vec<u8>,
}

impl Wrap {
    fn new(ops: &[Op]) -> Wrap {
        let mut w = Wrap::default();
        let mut seen_core = false;
        for op in ops {
            let (prefix, suffix) = if seen_core { (&mut w.trail_prefix, &mut w.trail_suffix) } else { (&mut w.lead_prefix, &mut w.lead_suffix) };
            match op {
                // Each `$` goes in front of everything added before it.
                Op::Prefix(c) => {
                    prefix.splice(0..0, c.iter().copied());
                }
                Op::Suffix(c) => suffix.extend_from_slice(c),
                Op::Checksum(n) => w.checksum = Some(*n),
                Op::Xor(_) | Op::Add(_) | Op::Perm(_) => seen_core = true,
            }
        }
        w
    }

    fn is_empty(&self) -> bool {
        self.checksum.is_none()
            && self.lead_prefix.is_empty()
            && self.lead_suffix.is_empty()
            && self.trail_prefix.is_empty()
            && self.trail_suffix.is_empty()
    }
}

/// Decoding error for an encoded file whose `$` / `#` bytes or `@` checksum
/// do not match.
pub const CORRUPTED: &str = "the file is corrupted";

/// A reader that never yields the last `n` bytes of `inner`; they are left
/// in `held` once `inner` is exhausted.
struct HoldBack<R> {
    inner: R,
    n: usize,
    held: Vec<u8>,
    eof: bool,
}

impl<R: Read> Read for HoldBack<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.held.len() > self.n {
                let k = buf.len().min(self.held.len() - self.n);
                buf[..k].copy_from_slice(&self.held[..k]);
                self.held.drain(..k);
                return Ok(k);
            }
            if self.eof {
                return Ok(0);
            }
            let start = self.held.len();
            self.held.resize(start + buf.len().max(8192), 0);
            let r = self.inner.read(&mut self.held[start..]);
            self.held.truncate(start + *r.as_ref().unwrap_or(&0));
            self.eof = r? == 0;
        }
    }
}

/// A writer that checks and drops the first `prefix.len()` bytes and holds
/// back the last `suffix_len` bytes in `tail`, for checking at the end; what
/// it writes goes into the checksum `sum`, if any.
struct Strip<'a, W> {
    out: W,
    prefix: &'a [u8],
    matched: usize,
    corrupted: bool,
    suffix_len: usize,
    tail: Vec<u8>,
    sum: Option<Checksum>,
}

impl<W: Write> Strip<'_, W> {
    fn write_all(&mut self, mut data: &[u8]) -> io::Result<()> {
        if self.matched < self.prefix.len() {
            let k = data.len().min(self.prefix.len() - self.matched);
            if data[..k] != self.prefix[self.matched..self.matched + k] {
                self.corrupted = true;
            }
            self.matched += k;
            data = &data[k..];
        }
        if self.corrupted {
            return Ok(());
        }
        if self.suffix_len == 0 {
            return self.emit(data);
        }
        self.tail.extend_from_slice(data);
        if self.tail.len() > self.suffix_len {
            let excess = self.tail.len() - self.suffix_len;
            let tail = std::mem::take(&mut self.tail);
            self.emit(&tail[..excess])?;
            self.tail = tail;
            self.tail.drain(..excess);
        }
        Ok(())
    }

    fn emit(&mut self, data: &[u8]) -> io::Result<()> {
        if let Some(sum) = &mut self.sum {
            sum.update(data);
        }
        self.out.write_all(data)
    }

    /// The whole prefix arrived and matched, and the held back tail is the
    /// checksum of the written data followed by `suffix`.
    fn check(&self, suffix: &[u8]) -> bool {
        if self.corrupted || self.matched < self.prefix.len() || self.tail.len() != self.suffix_len {
            return false;
        }
        let (sum, rest) = self.tail.split_at(self.suffix_len - suffix.len());
        rest == suffix && self.sum.as_ref().is_none_or(|s| s.finish() == sum)
    }
}

/// Streams `input` through the core operations into `output`, chunk by chunk.
fn process_core(mode: Mode, ops: &[Op], input: &mut impl Read, mut output: impl FnMut(&[u8]) -> io::Result<()>) -> Result<(), String> {
    let size = buffer_size(ops)?;
    let mut buf = vec![0u8; size];
    let mut offset = 0u64;
    loop {
        let n = read_full(input, &mut buf).map_err(|e| format!("cannot read the input file: {e}"))?;
        if n == 0 {
            break;
        }
        apply_ops(mode, ops, &mut buf[..n], offset);
        output(&buf[..n]).map_err(|e| format!("cannot write the output file: {e}"))?;
        offset += n as u64;
        if n < size {
            break;
        }
    }
    Ok(())
}

/// Streams `input` through the operations into `output`. Decoding returns
/// [`CORRUPTED`] when the `$` / `#` bytes or the `@` checksum do not match; `output` may then
/// already hold a part of the data ([`transform_file`] discards it).
pub fn process(mode: Mode, ops: &[Op], input: &mut impl Read, output: &mut impl Write) -> Result<(), String> {
    let w = Wrap::new(ops);
    let werr = |e: io::Error| format!("cannot write the output file: {e}");
    match mode {
        Mode::Encode => {
            output.write_all(&w.trail_prefix).map_err(werr)?;
            let body: Box<dyn Read + '_> = match w.checksum {
                Some(n) => Box::new(AppendChecksum { inner: input, sum: Checksum::new(n), tail: None }),
                None => Box::new(input),
            };
            let mut chained = (&w.lead_prefix[..]).chain(body).chain(&w.lead_suffix[..]);
            process_core(mode, ops, &mut chained, |d| output.write_all(d))?;
            output.write_all(&w.trail_suffix).map_err(werr)?;
        }
        Mode::Decode => {
            let mut head = vec![0u8; w.trail_prefix.len()];
            let got = read_full(input, &mut head).map_err(|e| format!("cannot read the input file: {e}"))?;
            if got < head.len() || head != w.trail_prefix {
                return Err(CORRUPTED.into());
            }
            let mut body = HoldBack { inner: input, n: w.trail_suffix.len(), held: Vec::new(), eof: false };
            let mut strip = Strip {
                out: &mut *output,
                prefix: &w.lead_prefix,
                matched: 0,
                corrupted: false,
                suffix_len: w.checksum.unwrap_or(0) + w.lead_suffix.len(),
                tail: Vec::new(),
                sum: w.checksum.map(Checksum::new),
            };
            process_core(mode, ops, &mut body, |d| strip.write_all(d))?;
            if body.held != w.trail_suffix || !strip.check(&w.lead_suffix) {
                return Err(CORRUPTED.into());
            }
        }
    }
    output.flush().map_err(werr)
}

/// Reads the key file, unmasks it with `password` (`--pe`/`--pd`) and parses it.
/// Errors are `Key error: …` for a bad key and a plain message otherwise.
pub fn load_key(key_file: &Path, password: Option<&[u8]>) -> Result<Vec<Op>, String> {
    let mut key = std::fs::read(key_file).map_err(|e| format!("cannot read the key file {}: {e}", key_file.display()))?;
    if let Some(p) = password.filter(|p| !p.is_empty()) {
        unmask_key(&mut key, p);
    }
    parse_key(&key).map_err(|e| format!("Key error: {e}"))
}

/// Encodes or decodes `input_file` into `output_file` (created or truncated).
/// When decoding has `$` / `#` bytes or a `@` checksum to check, the result goes to a temporary
/// file next to `output_file` first, so a corrupted file never touches it.
pub fn transform_file(mode: Mode, ops: &[Op], input_file: &Path, output_file: &Path) -> Result<(), String> {
    let fin = File::open(input_file).map_err(|e| format!("cannot open the input file {}: {e}", input_file.display()))?;
    let checked = mode == Mode::Decode && !Wrap::new(ops).is_empty();
    let target = if checked {
        let mut name = output_file.file_name().unwrap_or_default().to_os_string();
        name.push(".gm-dec-tmp");
        output_file.with_file_name(name)
    } else {
        output_file.to_path_buf()
    };
    let fout = File::create(&target).map_err(|e| format!("cannot create the output file {}: {e}", target.display()))?;
    let r = process(mode, ops, &mut io::BufReader::new(fin), &mut io::BufWriter::new(fout));
    if !checked {
        return r;
    }
    let r =
        r.and_then(|()| std::fs::rename(&target, output_file).map_err(|e| format!("cannot create the output file {}: {e}", output_file.display())));
    if r.is_err() {
        let _ = std::fs::remove_file(&target);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn run(mode: Mode, key: &[u8], data: &[u8]) -> Vec<u8> {
        let ops = parse_key(key).unwrap();
        let mut out = Vec::new();
        process(mode, &ops, &mut &data[..], &mut out).unwrap();
        out
    }

    /// Deterministic pseudo-random bytes.
    fn bytes(n: usize, seed: u64) -> Vec<u8> {
        let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn parse_skips_empty_and_pads_odd() {
        let ops = parse_key(b"zz^ +abc *0000x^1").unwrap();
        assert_eq!(ops, vec![Op::Add(vec![0x0a, 0xbc]), Op::Perm(vec![0]), Op::Xor(vec![0x01])]);
    }

    #[test]
    fn parse_errors_match_python() {
        assert_eq!(parse_key(b"hello ^ + *").unwrap_err(), "key file contains no operations");
        assert_eq!(parse_key(b"").unwrap_err(), "key file contains no operations");
        assert_eq!(parse_key(b"*abcdef").unwrap_err(), "'*' code has odd byte length 3: abcdef");
        assert_eq!(parse_key(b"*00000000").unwrap_err(), "'*' code is not a permutation of 0..1: [0, 0]");
        assert_eq!(parse_key(b"*0002").unwrap_err(), "'*' code is not a permutation of 0..0: [2]");
    }

    #[test]
    fn non_utf8_key_bytes_are_ignored() {
        let ops = parse_key(b"\xff\xfe^0a\xc3\xa9+ff\x80").unwrap();
        assert_eq!(ops, vec![Op::Xor(vec![0x0a]), Op::Add(vec![0xff])]);
    }

    #[test]
    fn buffer_sizes() {
        assert_eq!(buffer_size(&parse_key(b"^01").unwrap()).unwrap(), BUFFER_SIZE);
        // lcm(3, 7) = 21 -> largest multiple of 21 within 512 KiB.
        let ops = parse_key(b"*000200000001 *0006000500040003000200010000").unwrap();
        assert_eq!(buffer_size(&ops).unwrap(), BUFFER_SIZE / 21 * 21);
    }

    /// Golden vectors produced by `python codec.py`.
    #[test]
    fn golden_vectors_from_python() {
        let data = b"Hello, World! 0123456789";
        let key = b"hjhiyuy798797*0003000000010002hjhljhlh jhkjjhj+abcdef45hjhjkhkhkjk$#@!%^456577979ab4jkjljk ipipp+5678adgjggjg";
        let enc = run(Mode::Encode, key, data);
        assert_eq!(enc, hex(GOLDEN_KEYTXT));
        assert_eq!(run(Mode::Decode, key, &enc), data);
        let key2 = b"^ff00+01*00010000^abcdef*000200000001";
        let enc2 = run(Mode::Encode, key2, data);
        assert_eq!(enc2, hex(GOLDEN_KEY2));
        assert_eq!(run(Mode::Decode, key2, &enc2), data);
    }

    const GOLDEN_KEYTXT: &str = "a8e8d07c1035b478250173b2ef032538f2f8bd9440ea3476";
    const GOLDEN_KEY2: &str = "82cd757e3fe09cf32d7b3aa8dd8a12217bf9d79d012761f7";

    #[test]
    fn round_trip_across_chunk_boundaries() {
        // lcm 21: chunks of 524286 bytes, so ^/+ offsets must carry over chunks.
        let key = b"^0102030405 +ff7f01 *000200000001 *0006000500040003000200010000 ^9a";
        let ops = parse_key(key).unwrap();
        for len in [0, 1, 20, 21, 22, 524_286, 524_287, BUFFER_SIZE * 2 + 13] {
            let data = bytes(len, len as u64);
            let enc = run(Mode::Encode, key, &data);
            // Chunked result equals processing the whole buffer at once.
            let mut whole = data.clone();
            apply_ops(Mode::Encode, &ops, &mut whole, 0);
            assert_eq!(enc, whole, "len {len}");
            assert_eq!(run(Mode::Decode, key, &enc), data, "len {len}");
        }
    }

    #[test]
    fn partial_permutation_block_unchanged() {
        let enc = run(Mode::Encode, b"*000200000001", b"abcdefgh");
        assert_eq!(enc, b"cabfdegh");
    }

    #[test]
    fn unmask_round_trip() {
        let mut k = b"^0a+0b".to_vec();
        let pw = "пароль".as_bytes();
        unmask_key(&mut k, pw);
        assert_ne!(k, b"^0a+0b");
        unmask_key(&mut k, pw);
        assert_eq!(k, b"^0a+0b");
    }

    // ----- `$` (prefix) and `#` (suffix) -----

    fn try_decode(key: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
        let ops = parse_key(key).unwrap();
        let mut out = Vec::new();
        process(Mode::Decode, &ops, &mut &data[..], &mut out).map(|()| out)
    }

    /// Encodes, checks the expected result, and decodes back.
    fn check(key: &[u8], data: &[u8], expected: &[u8]) {
        let enc = run(Mode::Encode, key, data);
        assert_eq!(enc, expected, "key {}", String::from_utf8_lossy(key));
        assert_eq!(try_decode(key, &enc).unwrap(), data, "key {}", String::from_utf8_lossy(key));
    }

    /// Yields one byte per `read`, to stress the held back tails.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.0[0];
            self.0 = &self.0[1..];
            Ok(1)
        }
    }

    #[test]
    fn parse_prefix_and_suffix() {
        let ops = parse_key(b"$abc #1 ^01 $ # $02#03").unwrap();
        assert_eq!(
            ops,
            vec![Op::Prefix(vec![0x0a, 0xbc]), Op::Suffix(vec![0x01]), Op::Xor(vec![0x01]), Op::Prefix(vec![0x02]), Op::Suffix(vec![0x03]),]
        );
        // Only `$` / `#` is a valid key; `$` / `#` without digits is not.
        assert_eq!(parse_key(b"$01").unwrap(), vec![Op::Prefix(vec![1])]);
        assert_eq!(parse_key(b"$ # $x #-").unwrap_err(), "key file contains no operations");
    }

    #[test]
    fn parse_ignores_prefix_and_suffix_between_core_ops() {
        let ops = parse_key(b"$01 ^02 $03 #04 +05 #06 *0000 $07 #08").unwrap();
        assert_eq!(ops, vec![Op::Prefix(vec![1]), Op::Xor(vec![2]), Op::Add(vec![5]), Op::Perm(vec![0]), Op::Prefix(vec![7]), Op::Suffix(vec![8]),]);
        // One core operation: nothing is "between".
        assert_eq!(parse_key(b"#01^02$03").unwrap(), vec![Op::Suffix(vec![1]), Op::Xor(vec![2]), Op::Prefix(vec![3])]);
        // An invalid permutation is still an error even with `$`/`#` around it.
        assert!(parse_key(b"$01*0001#02").is_err());
    }

    #[test]
    fn prefix_only() {
        check(b"$aabb", b"xyz", b"\xaa\xbbxyz");
        check(b"$aabb", b"", b"\xaa\xbb");
        // Each `$` goes in front of the previous ones.
        check(b"$01 $0203", b"x", b"\x02\x03\x01x");
    }

    #[test]
    fn suffix_only() {
        check(b"#cc", b"xyz", b"xyz\xcc");
        check(b"#cc", b"", b"\xcc");
        check(b"#01 #0203", b"x", b"x\x01\x02\x03");
    }

    #[test]
    fn prefix_and_suffix_without_core() {
        check(b"$01#02$03#04", b"ab", b"\x03\x01ab\x02\x04");
        check(b"#02$01", b"", b"\x01\x02");
    }

    #[test]
    fn trailing_prefix_suffix_are_added_untransformed() {
        // (data ^ ff) wrapped in 01 .. 02.
        check(b"^ff $01 #02", b"\x00\x0f", b"\x01\xff\xf0\x02");
        check(b"+01 #aa $bb $cc", b"\x00\x00", b"\xcc\xbb\x01\x01\xaa");
        check(b"*00010000 $41", b"BCDE", b"ACBED");
    }

    #[test]
    fn leading_prefix_suffix_are_transformed_with_the_data() {
        // The whole stream 01 x y 02 is xored.
        check(b"$01 #02 ^ff", b"\x00\x0f", b"\xfe\xff\xf0\xfd");
        // `+` positions count from the new beginning: 00 | 00 00 -> +01 02 01.
        check(b"$00 +0102", b"\x00\x00", b"\x01\x02\x01");
        // Permutation blocks start at the prefix: "A" "BC" -> "BA" "C".
        check(b"$41 *00010000", b"BC", b"BAC");
        // ... and the suffix completes the last block: "B" "C" -> "CB".
        check(b"#43 *00010000", b"B", b"CB");
    }

    #[test]
    fn leading_and_trailing_together() {
        // lead: aa x bb, core ^0f, trail: cc .. dd.
        check(b"$aa #bb ^0f $cc #dd", b"x", b"\xcc\xa5\x77\xb4\xdd");
        check(b"$aa#bb ^0f +01 $cc#dd", b"x", b"\xcc\xa6\x78\xb5\xdd");
    }

    #[test]
    fn prefix_suffix_in_the_middle_change_nothing() {
        let data = b"Hello, World! 0123456789";
        let plain_key = run(Mode::Encode, b"^ff00+01*00010000^abcdef*000200000001", data);
        let with_middle = run(Mode::Encode, b"^ff00 $1234 +01 #5678 *00010000 ^abcdef $9a #bc *000200000001", data);
        assert_eq!(with_middle, plain_key);
        // `^ff` twice is the identity, whatever is between them.
        check(b"^ff $01 #02 ^ff", b"abc", b"abc");
    }

    #[test]
    fn golden_key_with_bare_dollar_and_hash_is_unchanged() {
        // The golden key contains "$#@!%^4565..." where `$` and `#` have no digits.
        let ops = parse_key(b"x$#@!%^45").unwrap();
        assert_eq!(ops, vec![Op::Xor(vec![0x45])]);
    }

    #[test]
    fn decode_detects_corruption() {
        let key = b"$aa #bb ^0f $cc #dd";
        let enc = run(Mode::Encode, key, b"hello");
        assert_eq!(try_decode(key, &enc).unwrap(), b"hello");
        // Any changed byte of the four added ones.
        for i in [0, 1, enc.len() - 2, enc.len() - 1] {
            let mut bad = enc.clone();
            bad[i] ^= 0x10;
            assert_eq!(try_decode(key, &bad).unwrap_err(), CORRUPTED, "byte {i}");
        }
        // A changed data byte cannot be detected.
        let mut bad = enc.clone();
        bad[3] ^= 0x10;
        assert!(try_decode(key, &bad).is_ok());
        // Too short: every truncation fails.
        for n in 0..4 {
            assert_eq!(try_decode(key, &enc[..n]).unwrap_err(), CORRUPTED, "len {n}");
        }
        // Missing the last byte / an extra byte.
        assert_eq!(try_decode(key, &enc[..enc.len() - 1]).unwrap_err(), CORRUPTED);
        let mut longer = enc.clone();
        longer.push(0xdd);
        assert_eq!(try_decode(key, &longer).unwrap_err(), CORRUPTED);
    }

    #[test]
    fn decode_detects_each_kind_of_corruption() {
        let cases: [(&[u8], &[u8]); 4] =
            [(b"$a1a2 ^0f", b"\x00\x00\x00"), (b"#b1b2 ^0f", b"\x00\x00\x00"), (b"^0f $c1c2", b"\x00\x00\x00"), (b"^0f #d1d2", b"\x00\x00\x00")];
        for (key, bad) in cases {
            assert_eq!(try_decode(key, bad).unwrap_err(), CORRUPTED, "key {}", String::from_utf8_lossy(key));
        }
        // Prefix and suffix must not overlap: "\xaa" alone is not "\xaa" + "\xaa".
        assert_eq!(try_decode(b"$aa#aa", b"\xaa").unwrap_err(), CORRUPTED);
        assert_eq!(try_decode(b"$aa#aa^00", b"\xaa").unwrap_err(), CORRUPTED);
        assert_eq!(try_decode(b"$aa#aa", b"\xaa\xaa").unwrap(), b"");
        assert_eq!(try_decode(b"$aa#aa^00", b"\xaa\xaa").unwrap(), b"");
    }

    #[test]
    fn decode_with_one_byte_reads() {
        let key = b"$0102 #0304 *000200000001 +55 $0506 #0708";
        let data = bytes(100, 7);
        let enc = run(Mode::Encode, key, &data);
        let ops = parse_key(key).unwrap();
        let mut out = Vec::new();
        process(Mode::Decode, &ops, &mut Trickle(&enc), &mut out).unwrap();
        assert_eq!(out, data);
        let mut bad = enc.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(process(Mode::Decode, &ops, &mut Trickle(&bad), &mut Vec::new()).unwrap_err(), CORRUPTED);
    }

    #[test]
    fn prefix_suffix_round_trip_across_chunk_boundaries() {
        let keys: [&[u8]; 6] = [
            b"$0102 #0304",
            b"$0102 #030405 ^0102030405 +ff7f01 *000200000001 *0006000500040003000200010000 ^9a",
            b"^0102030405 +ff7f01 *000200000001 *0006000500040003000200010000 ^9a $0102 #030405",
            b"$01 #02 *000200000001 $77 #88 +ff7f01 $03 #04",
            b"$0a0b0c *00010000 #0d",
            b"*00010000 $0a0b0c #0d0e0f",
        ];
        for key in keys {
            let ops = parse_key(key).unwrap();
            let w = Wrap::new(&ops);
            for len in [0, 1, 2, 20, 21, 22, 524_283, 524_286, 524_287, BUFFER_SIZE * 2 + 13] {
                let data = bytes(len, len as u64 + 1);
                let enc = run(Mode::Encode, key, &data);
                // Same as wrapping and transforming everything at once.
                let mut whole = [&w.lead_prefix[..], &data, &w.lead_suffix].concat();
                apply_ops(Mode::Encode, &ops, &mut whole, 0);
                let whole = [&w.trail_prefix[..], &whole, &w.trail_suffix].concat();
                assert_eq!(enc, whole, "key {} len {len}", String::from_utf8_lossy(key));
                assert_eq!(try_decode(key, &enc).unwrap(), data, "key {} len {len}", String::from_utf8_lossy(key));
            }
        }
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("gm-codec-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn transform_file_round_trip_with_prefix_suffix() {
        let dir = temp_dir("ok");
        let ops = parse_key(b"$4142 #43 ^0f +01 $44 #4546").unwrap();
        let (plain, enc, dec) = (dir.join("plain"), dir.join("enc"), dir.join("dec"));
        std::fs::write(&plain, b"some data").unwrap();
        transform_file(Mode::Encode, &ops, &plain, &enc).unwrap();
        assert!(std::fs::read(&enc).unwrap().starts_with(b"D"));
        assert!(std::fs::read(&enc).unwrap().ends_with(b"EF"));
        std::fs::write(&dec, b"old content").unwrap();
        transform_file(Mode::Decode, &ops, &enc, &dec).unwrap();
        assert_eq!(std::fs::read(&dec).unwrap(), b"some data");
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 3, "temporary file left: {names:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn transform_file_does_not_write_a_corrupted_file() {
        let dir = temp_dir("bad");
        let ops = parse_key(b"$aa ^0f #bb").unwrap();
        let (bad, dec) = (dir.join("bad"), dir.join("dec"));
        std::fs::write(&bad, b"\xaa\x00\x00\xbc").unwrap();
        // No output file is created ...
        let e = transform_file(Mode::Decode, &ops, &bad, &dec).unwrap_err();
        assert_eq!(e, CORRUPTED);
        assert!(!dec.exists());
        // ... and an existing one is left as it was.
        std::fs::write(&dec, b"keep me").unwrap();
        assert!(transform_file(Mode::Decode, &ops, &bad, &dec).is_err());
        assert_eq!(std::fs::read(&dec).unwrap(), b"keep me");
        // Too short for the prefix and suffix.
        std::fs::write(&bad, b"\xaa").unwrap();
        assert_eq!(transform_file(Mode::Decode, &ops, &bad, &dec).unwrap_err(), CORRUPTED);
        assert_eq!(std::fs::read(&dec).unwrap(), b"keep me");
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 2, "temporary file left: {names:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ----- `@` (checksum) -----

    /// Straightforward reference: add the N-byte big-endian words one by one.
    fn reference_checksum(data: &[u8], n: usize) -> Vec<u8> {
        let mut sum = vec![0u8; n];
        for word in data.chunks(n) {
            let mut word = word.to_vec();
            word.resize(n, 0);
            let mut carry = 0u16;
            for i in (0..n).rev() {
                let t = u16::from(sum[i]) + u16::from(word[i]) + carry;
                sum[i] = t as u8;
                carry = t >> 8;
            }
        }
        sum
    }

    #[test]
    fn parse_checksum() {
        assert_eq!(parse_key(b"@08").unwrap(), vec![Op::Checksum(8)]);
        assert_eq!(parse_key(b"@1").unwrap(), vec![Op::Checksum(1)]);
        assert_eq!(parse_key(b"@0008").unwrap(), vec![Op::Checksum(8)]);
        assert_eq!(parse_key(b"@8000").unwrap(), vec![Op::Checksum(0x8000)]);
        // At most 4 digits: the rest are skipped, not a new operation.
        assert_eq!(parse_key(b"@10000").unwrap(), vec![Op::Checksum(0x1000)]);
        assert_eq!(parse_key(b"@80001^01").unwrap(), vec![Op::Checksum(0x8000), Op::Xor(vec![1])]);
        // Not a power of 2 (or no digits): ignored.
        for key in [&b"@0"[..], b"@", b"@3", b"@0c", b"@ffff", b"@00004", b"@123456", b"@x08"] {
            assert_eq!(parse_key(key).unwrap_err(), "key file contains no operations", "{}", String::from_utf8_lossy(key));
        }
        // Only the first valid `@` counts.
        assert_eq!(parse_key(b"@3 @0 @ @4 @8 @10").unwrap(), vec![Op::Checksum(4)]);
        // It is always applied first, wherever it is.
        assert_eq!(parse_key(b"^01 +02 @02").unwrap(), vec![Op::Checksum(2), Op::Xor(vec![1]), Op::Add(vec![2])]);
        // It is not a core operation for the `$` / `#` placement rule.
        assert_eq!(parse_key(b"$aa @01 ^0f").unwrap(), vec![Op::Checksum(1), Op::Prefix(vec![0xaa]), Op::Xor(vec![0x0f])]);
        assert_eq!(parse_key(b"^0f @01 #aa").unwrap(), vec![Op::Checksum(1), Op::Xor(vec![0x0f]), Op::Suffix(vec![0xaa])]);
        assert_eq!(parse_key(b"^0f @01 $aa ^0f").unwrap(), vec![Op::Checksum(1), Op::Xor(vec![0x0f]), Op::Xor(vec![0x0f])]);
    }

    #[test]
    fn checksum_values() {
        check(b"@01", b"\x01\x02\x03", b"\x01\x02\x03\x06");
        check(b"@01", b"\xff\x02", b"\xff\x02\x01");
        // Last word padded with zeros: 0102 + 0300.
        check(b"@02", b"\x01\x02\x03", b"\x01\x02\x03\x04\x02");
        // Carries between the bytes of a word, overflow dropped.
        check(b"@02", b"\x00\xff\x00\xff", b"\x00\xff\x00\xff\x01\xfe");
        check(b"@02", b"\xff\xff\x00\x01", b"\xff\xff\x00\x01\x00\x00");
        check(b"@04", b"", b"\x00\x00\x00\x00");
        // @08: two 64-bit words.
        let data: Vec<u8> = (1..=16).collect();
        check(b"@08", &data, &[&data[..], b"\x0a\x0c\x0e\x10\x12\x14\x16\x18"].concat());
        // A word larger than the file.
        check(b"@10", b"ab", &[&b"abab"[..], &[0; 14]].concat());
    }

    #[test]
    fn checksum_matches_reference() {
        for n in [1, 2, 4, 8, 16, 0x400, 0x8000] {
            for len in [0, 1, n - 1, n, n + 1, 3 * n + 5, 70_000] {
                let data = bytes(len, (n * 31 + len) as u64);
                let mut sum = Checksum::new(n);
                // In uneven pieces, like a stream.
                for piece in data.chunks(777) {
                    sum.update(piece);
                }
                assert_eq!(sum.finish(), reference_checksum(&data, n), "n {n} len {len}");
            }
        }
        // Many carries: all 0xff.
        let data = vec![0xff; 1000];
        let mut sum = Checksum::new(4);
        sum.update(&data);
        assert_eq!(sum.finish(), reference_checksum(&data, 4));
    }

    #[test]
    fn checksum_combined_with_other_operations() {
        // The checksum is appended first, then transformed with the data.
        check(b"@01 ^ff", b"\x01\x02\x03", b"\xfe\xfd\xfc\xf9");
        check(b"^ff @01", b"\x01\x02\x03", b"\xfe\xfd\xfc\xf9");
        check(b"@02 *00010000", b"\x01\x02\x03", b"\x02\x01\x04\x03\x02");
        check(b"+01 @01", b"\x01\x02", b"\x02\x03\x04");
        // Of the original data only: leading `$`/`#` come after it.
        check(b"$aa #bb @01 ^0f $cc #dd", b"x", b"\xcc\xa5\x77\x77\xb4\xdd");
        check(b"@01 $aa #bb", b"x", b"\xaa\x78\x78\xbb");
        check(b"^00 @01 $aa #bb", b"x", b"\xaa\x78\x78\xbb");
        // A second valid `@` changes nothing.
        let data = bytes(100, 3);
        assert_eq!(run(Mode::Encode, b"@04 ^0f @08", &data), run(Mode::Encode, b"@04 ^0f", &data));
        // The golden key is unchanged by a checksum-free "@!".
        assert_eq!(run(Mode::Encode, b"x@!^45", b"ab"), run(Mode::Encode, b"^45", b"ab"));
    }

    #[test]
    fn checksum_detects_corruption() {
        let key = b"$aa @02 ^0f #bb";
        let data = b"hello world";
        let enc = run(Mode::Encode, key, data);
        assert_eq!(enc.len(), 1 + data.len() + 2 + 1);
        // Any single changed byte: data, checksum, prefix or suffix.
        for i in 0..enc.len() {
            for bit in [0x01, 0x80] {
                let mut bad = enc.clone();
                bad[i] ^= bit;
                assert_eq!(try_decode(key, &bad).unwrap_err(), CORRUPTED, "byte {i} bit {bit}");
            }
        }
        // Truncated or longer.
        for n in 0..enc.len() {
            assert_eq!(try_decode(key, &enc[..n]).unwrap_err(), CORRUPTED, "len {n}");
        }
        let mut longer = enc.clone();
        longer.insert(5, 0x0f);
        assert_eq!(try_decode(key, &longer).unwrap_err(), CORRUPTED);
        // Only the checksum: an empty file has none.
        assert_eq!(try_decode(b"@04", b"").unwrap_err(), CORRUPTED);
        assert_eq!(try_decode(b"@04", b"\x00\x00\x00").unwrap_err(), CORRUPTED);
        assert_eq!(try_decode(b"@04", b"\x00\x00\x00\x00").unwrap(), b"");
        assert_eq!(try_decode(b"@01", b"\x05\x06").unwrap_err(), CORRUPTED);
        assert_eq!(try_decode(b"@01", b"\x05\x05").unwrap(), b"\x05");
    }

    #[test]
    fn checksum_decode_with_one_byte_reads() {
        let key = b"$0102 @08 #0304 *000200000001 +55 $0506 #0708";
        let data = bytes(100, 9);
        let enc = run(Mode::Encode, key, &data);
        let ops = parse_key(key).unwrap();
        let mut out = Vec::new();
        process(Mode::Decode, &ops, &mut Trickle(&enc), &mut out).unwrap();
        assert_eq!(out, data);
        let mut bad = enc.clone();
        bad[50] ^= 1;
        assert_eq!(process(Mode::Decode, &ops, &mut Trickle(&bad), &mut Vec::new()).unwrap_err(), CORRUPTED);
    }

    #[test]
    fn checksum_round_trip_across_chunk_boundaries() {
        let keys: [&[u8]; 7] = [
            b"@01",
            b"@08 ^0102030405 +ff7f01 *000200000001 *0006000500040003000200010000 ^9a",
            b"$0102 #030405 @8000 ^0102030405 +ff7f01 *000200000001 ^9a $0a #0b",
            b"*00010000 @0400 $0a0b0c #0d0e0f",
            b"$01 #02 *000200000001 $77 #88 +ff7f01 @10 $03 #04",
            b"@1000 $aabb",
            b"^5a @02",
        ];
        for key in keys {
            let ops = parse_key(key).unwrap();
            let w = Wrap::new(&ops);
            let n = w.checksum.unwrap();
            for len in [0, 1, 2, 21, 32_767, 32_768, 32_769, 524_283, 524_286, 524_287, BUFFER_SIZE * 2 + 13] {
                let data = bytes(len, len as u64 + 5);
                let enc = run(Mode::Encode, key, &data);
                // Same as: append the checksum, wrap, transform all at once, wrap.
                let mut whole = [&w.lead_prefix[..], &data, &reference_checksum(&data, n), &w.lead_suffix].concat();
                apply_ops(Mode::Encode, &ops, &mut whole, 0);
                let whole = [&w.trail_prefix[..], &whole, &w.trail_suffix].concat();
                assert_eq!(enc, whole, "key {} len {len}", String::from_utf8_lossy(key));
                assert_eq!(try_decode(key, &enc).unwrap(), data, "key {} len {len}", String::from_utf8_lossy(key));
            }
        }
    }

    #[test]
    fn transform_file_with_checksum() {
        let dir = temp_dir("sum");
        let ops = parse_key(b"@04 ^0f +01 *00010000").unwrap();
        let (plain, enc, dec) = (dir.join("plain"), dir.join("enc"), dir.join("dec"));
        let data = bytes(10_000, 11);
        std::fs::write(&plain, &data).unwrap();
        transform_file(Mode::Encode, &ops, &plain, &enc).unwrap();
        assert_eq!(std::fs::metadata(&enc).unwrap().len(), 10_004);
        transform_file(Mode::Decode, &ops, &enc, &dec).unwrap();
        assert_eq!(std::fs::read(&dec).unwrap(), data);
        // A changed byte in the middle: not written, the old output stays.
        let mut bad = std::fs::read(&enc).unwrap();
        bad[5000] ^= 0x40;
        std::fs::write(&enc, &bad).unwrap();
        std::fs::write(&dec, b"keep me").unwrap();
        assert_eq!(transform_file(Mode::Decode, &ops, &enc, &dec).unwrap_err(), CORRUPTED);
        assert_eq!(std::fs::read(&dec).unwrap(), b"keep me");
        std::fs::remove_file(&dec).unwrap();
        assert_eq!(transform_file(Mode::Decode, &ops, &enc, &dec).unwrap_err(), CORRUPTED);
        assert!(!dec.exists());
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 2, "temporary file left: {names:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
