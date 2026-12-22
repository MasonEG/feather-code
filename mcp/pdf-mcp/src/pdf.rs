//! Minimal lazy PDF object reader (xref tables/streams, object streams,
//! Flate + predictors, standard security handler) used to reproduce the
//! server-side pdf.js form probing of server-pdf (`probeFormFields`).
//! Objects are fetched on demand through a 64 KiB chunk cache, like pdf.js
//! with `disableAutoFetch` + range transport.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

// Limits for hostile files (the process aborts on a failed allocation or stack overflow).
/// One decoded stream.
const MAX_STREAM: usize = 64 << 20;
/// All streams decoded for one document.
const MAX_DECODED: usize = 256 << 20;
/// Largest file the recovery scan reads whole.
const MAX_SCAN: u64 = 256 << 20;
/// Objects whose loading needs another object (/Length, /Filter, object streams).
const MAX_FETCH_DEPTH: u32 = 32;
/// One predictor row.
const MAX_ROW: usize = 1 << 20;

pub trait ReadAt {
    fn size(&self) -> u64;
    fn read(&mut self, off: u64, len: usize) -> Result<Vec<u8>, String>;
}

#[derive(Clone, Debug)]
pub enum Obj {
    Null,
    Bool(bool),
    Num(f64),
    Str(Vec<u8>),
    Name(Vec<u8>),
    Arr(Rc<Vec<Obj>>),
    Dict(Rc<Dict>),
    Stream(Rc<Stream>),
    Ref(u32, u32),
    #[allow(dead_code)]
    Kw(Vec<u8>),
}

#[derive(Clone, Debug, Default)]
pub struct Dict {
    pub entries: Vec<(Vec<u8>, Obj)>,
}

impl Dict {
    pub fn get_raw(&self, k: &str) -> Option<&Obj> {
        self.entries
            .iter()
            .rev()
            .find(|(kk, _)| kk == k.as_bytes())
            .map(|(_, v)| v)
    }
    pub fn has(&self, k: &str) -> bool {
        self.get_raw(k).is_some()
    }
    pub fn set(&mut self, k: &str, v: Obj) {
        if let Some(e) = self.entries.iter_mut().find(|(kk, _)| kk == k.as_bytes()) {
            e.1 = v;
        } else {
            self.entries.push((k.as_bytes().to_vec(), v));
        }
    }
    /// Keys in JS object enumeration order (pdf.js `Dict._map` is a plain object).
    pub fn keys_js(&self) -> Vec<Vec<u8>> {
        let mut seen: Vec<Vec<u8>> = Vec::new();
        for (k, _) in &self.entries {
            if !seen.contains(k) {
                seen.push(k.clone());
            }
        }
        let mut idx: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut rest = Vec::new();
        for k in seen {
            match std::str::from_utf8(&k)
                .ok()
                .and_then(crate::json::is_array_index)
            {
                Some(n) => idx.push((n, k)),
                None => rest.push(k),
            }
        }
        idx.sort_by_key(|x| x.0);
        let mut out: Vec<Vec<u8>> = idx.into_iter().map(|x| x.1).collect();
        out.extend(rest);
        out
    }
}

#[derive(Debug)]
pub struct Stream {
    pub dict: Rc<Dict>,
    pub start: u64,
    pub len: u64,
    pub objref: Option<(u32, u32)>,
}

impl Obj {
    pub fn as_dict(&self) -> Option<&Rc<Dict>> {
        match self {
            Obj::Dict(d) => Some(d),
            Obj::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }
    pub fn is_dict(&self) -> bool {
        matches!(self, Obj::Dict(_))
    }
    pub fn num(&self) -> Option<f64> {
        match self {
            Obj::Num(n) => Some(*n),
            _ => None,
        }
    }
    pub fn int(&self) -> Option<i64> {
        match self {
            Obj::Num(n) if n.fract() == 0.0 => Some(*n as i64),
            _ => None,
        }
    }
    pub fn is_name(&self, n: &str) -> bool {
        matches!(self, Obj::Name(x) if x == n.as_bytes())
    }
}

// ------------------------------------------------------------------ lexer

pub trait Bytes {
    fn at(&mut self, i: u64) -> Option<u8>;
}

pub struct Mem<'a>(pub &'a [u8]);
impl Bytes for Mem<'_> {
    fn at(&mut self, i: u64) -> Option<u8> {
        self.0.get(i as usize).copied()
    }
}

const CHUNK: u64 = 64 * 1024;

pub struct Chunks {
    src: Box<dyn ReadAt>,
    chunks: HashMap<u64, Vec<u8>>,
    pub size: u64,
    pub error: Option<String>,
}

impl Chunks {
    fn new(src: Box<dyn ReadAt>) -> Chunks {
        let size = src.size();
        Chunks {
            src,
            chunks: HashMap::new(),
            size,
            error: None,
        }
    }
    fn chunk(&mut self, idx: u64) -> Option<&Vec<u8>> {
        if !self.chunks.contains_key(&idx) {
            let off = idx * CHUNK;
            if off >= self.size {
                return None;
            }
            // a remote size is only a claim: stop before fetching without end
            if self.chunks.len() as u64 >= MAX_SCAN / CHUNK {
                self.error = Some("too much of the file needed".into());
                return None;
            }
            let len = CHUNK.min(self.size - off) as usize;
            match self.src.read(off, len) {
                Ok(d) => {
                    self.chunks.insert(idx, d);
                }
                Err(e) => {
                    self.error = Some(e);
                    return None;
                }
            }
        }
        self.chunks.get(&idx)
    }
    pub fn slice(&mut self, off: u64, len: u64) -> Vec<u8> {
        let end = off.saturating_add(len).min(self.size);
        // the size may be only what a server claims, so do not reserve it all up front
        let mut out = Vec::with_capacity(end.saturating_sub(off).min(1 << 20) as usize);
        let mut p = off;
        while p < end {
            let idx = p / CHUNK;
            let c = match self.chunk(idx) {
                Some(c) => c,
                None => break,
            };
            let s = (p - idx * CHUNK) as usize;
            if s >= c.len() {
                break;
            }
            let e = ((end - idx * CHUNK) as usize).min(c.len());
            out.extend_from_slice(&c[s..e]);
            p = idx * CHUNK + e as u64;
        }
        out
    }
}

impl Bytes for Chunks {
    fn at(&mut self, i: u64) -> Option<u8> {
        let idx = i / CHUNK;
        let c = self.chunk(idx)?;
        c.get((i - idx * CHUNK) as usize).copied()
    }
}

fn is_ws(c: u8) -> bool {
    matches!(c, 0 | 9 | 10 | 12 | 13 | 32)
}
fn is_delim(c: u8) -> bool {
    matches!(
        c,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

#[derive(Debug, Clone)]
enum Tok {
    Num(f64),
    Str(Vec<u8>),
    Name(Vec<u8>),
    Kw(Vec<u8>),
    ArrOpen,
    ArrClose,
    DictOpen,
    DictClose,
}

struct Lexer<'a> {
    b: &'a mut dyn Bytes,
    pos: u64,
    /// pdf.js' Lexer throws `FormatError: Illegal character: 41` on a bare `)`.
    illegal: bool,
    /// ParserEOFException (end of file inside an array / dictionary).
    eof: bool,
}

impl<'a> Lexer<'a> {
    fn peek(&mut self) -> Option<u8> {
        self.b.at(self.pos)
    }
    fn skip_ws(&mut self) {
        loop {
            match self.peek() {
                Some(c) if is_ws(c) => self.pos += 1,
                Some(b'%') => {
                    while let Some(c) = self.peek() {
                        if c == b'\n' || c == b'\r' {
                            break;
                        }
                        self.pos += 1;
                    }
                }
                _ => break,
            }
        }
    }
    fn next(&mut self) -> Option<Tok> {
        self.skip_ws();
        let c = self.peek()?;
        match c {
            b'[' => {
                self.pos += 1;
                Some(Tok::ArrOpen)
            }
            b']' => {
                self.pos += 1;
                Some(Tok::ArrClose)
            }
            b'<' => {
                if self.b.at(self.pos + 1) == Some(b'<') {
                    self.pos += 2;
                    Some(Tok::DictOpen)
                } else {
                    self.pos += 1;
                    Some(Tok::Str(self.hex_string()))
                }
            }
            b'>' => {
                self.pos += 1;
                if self.peek() == Some(b'>') {
                    self.pos += 1;
                    Some(Tok::DictClose)
                } else {
                    // pdf.js: a lone '>' is Cmd(">"), not the end of a dictionary
                    Some(Tok::Kw(vec![b'>']))
                }
            }
            b'(' => {
                self.pos += 1;
                Some(Tok::Str(self.lit_string()))
            }
            b'/' => {
                self.pos += 1;
                Some(Tok::Name(self.name()))
            }
            b'+' | b'-' | b'.' | b'0'..=b'9' => Some(Tok::Num(self.number())),
            b'{' | b'}' | b')' => {
                self.pos += 1;
                if c == b')' {
                    self.illegal = true;
                }
                Some(Tok::Kw(vec![c]))
            }
            _ => {
                let mut kw = Vec::new();
                while let Some(c) = self.peek() {
                    if is_ws(c) || is_delim(c) {
                        break;
                    }
                    kw.push(c);
                    self.pos += 1;
                    if kw.len() > 128 {
                        break;
                    }
                }
                Some(Tok::Kw(kw))
            }
        }
    }
    fn number(&mut self) -> f64 {
        let mut s = String::new();
        let mut c = self.peek();
        let mut neg = false;
        if c == Some(b'-') {
            neg = true;
            self.pos += 1;
            c = self.peek();
            if c == Some(b'-') {
                self.pos += 1;
                c = self.peek();
            }
        } else if c == Some(b'+') {
            self.pos += 1;
            c = self.peek();
        }
        while c == Some(b'\n') || c == Some(b'\r') {
            self.pos += 1;
            c = self.peek();
        }
        {
            // pdf.js getNumber: "Invalid number" unless followed by ws, '(', '<' or EOF
            let d = if c == Some(b'.') {
                self.b.at(self.pos + 1)
            } else {
                c
            };
            match d {
                Some(b'0'..=b'9') | None | Some(b'(') | Some(b'<') => {}
                Some(x) if is_ws(x) => {}
                Some(_) => self.illegal = true,
            }
        }
        let mut seen_dot = false;
        let mut seen_e = false;
        while let Some(ch) = c {
            if ch.is_ascii_digit() {
                s.push(ch as char);
            } else if ch == b'.' && !seen_dot && !seen_e {
                seen_dot = true;
                s.push('.');
            } else if (ch == b'e' || ch == b'E') && !seen_e && !s.is_empty() {
                let n1 = self.b.at(self.pos + 1);
                let ok = matches!(n1, Some(b'0'..=b'9'))
                    || (matches!(n1, Some(b'+') | Some(b'-'))
                        && matches!(self.b.at(self.pos + 2), Some(b'0'..=b'9')));
                if !ok {
                    break;
                }
                seen_e = true;
                s.push('e');
                self.pos += 1;
                if let Some(sg) = self.peek() {
                    if sg == b'+' || sg == b'-' {
                        s.push(sg as char);
                        self.pos += 1;
                    }
                }
                c = self.peek();
                continue;
            } else if ch == b'-' && !s.is_empty() {
                // pdf.js ignores minus signs in the middle of numbers
            } else {
                break;
            }
            self.pos += 1;
            c = self.peek();
        }
        let v: f64 = if s.is_empty() || s == "." {
            0.0
        } else {
            s.parse().unwrap_or(0.0)
        };
        if neg {
            -v
        } else {
            v
        }
    }
    fn name(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(c) = self.peek() {
            if is_ws(c) || is_delim(c) {
                break;
            }
            self.pos += 1;
            if c == b'#' {
                let h = self.peek().and_then(|x| (x as char).to_digit(16));
                let l = self
                    .b
                    .at(self.pos + 1)
                    .and_then(|x| (x as char).to_digit(16));
                if let (Some(h), Some(l)) = (h, l) {
                    out.push((h * 16 + l) as u8);
                    self.pos += 2;
                    continue;
                }
            }
            out.push(c);
            if out.len() > 4096 {
                break;
            }
        }
        out
    }
    fn hex_string(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut hi: Option<u32> = None;
        while let Some(c) = self.peek() {
            self.pos += 1;
            if c == b'>' {
                break;
            }
            if let Some(d) = (c as char).to_digit(16) {
                match hi {
                    None => hi = Some(d),
                    Some(h) => {
                        out.push((h * 16 + d) as u8);
                        hi = None;
                    }
                }
            }
        }
        if let Some(h) = hi {
            out.push((h * 16) as u8);
        }
        out
    }
    fn lit_string(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut depth = 1;
        while let Some(c) = self.peek() {
            self.pos += 1;
            match c {
                b'(' => {
                    depth += 1;
                    out.push(c);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(c);
                }
                b'\\' => {
                    let e = match self.peek() {
                        Some(e) => e,
                        None => break,
                    };
                    self.pos += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'0'..=b'7' => {
                            let mut v = (e - b'0') as u32;
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(d @ b'0'..=b'7') => {
                                        v = v * 8 + (d - b'0') as u32;
                                        self.pos += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push((v & 0xff) as u8);
                        }
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        other => out.push(other),
                    }
                }
                _ => out.push(c),
            }
        }
        out
    }
}

fn parse_obj(lx: &mut Lexer, first: Option<Tok>, depth: u32) -> Obj {
    let t = match first.or_else(|| lx.next()) {
        Some(t) => t,
        None => return Obj::Null,
    };
    if depth > 100 {
        return Obj::Null;
    }
    match t {
        Tok::Num(n) => {
            if n.fract() == 0.0 && n >= 0.0 {
                let save = lx.pos;
                if let Some(Tok::Num(g)) = lx.next() {
                    if g.fract() == 0.0 && g >= 0.0 {
                        let save2 = lx.pos;
                        if let Some(Tok::Kw(k)) = lx.next() {
                            if k == b"R" {
                                return Obj::Ref(n as u32, g as u32);
                            }
                        }
                        let _ = save2;
                    }
                }
                lx.pos = save;
            }
            Obj::Num(n)
        }
        Tok::Str(s) => Obj::Str(s),
        Tok::Name(n) => Obj::Name(n),
        Tok::ArrOpen => {
            let mut v = Vec::new();
            loop {
                match lx.next() {
                    None => {
                        lx.illegal = true; // End of file inside array
                        lx.eof = true;
                        break;
                    }
                    Some(Tok::ArrClose) => break,
                    Some(t) => v.push(parse_obj(lx, Some(t), depth + 1)),
                }
            }
            Obj::Arr(Rc::new(v))
        }
        Tok::DictOpen => {
            let mut d = Dict::default();
            loop {
                match lx.next() {
                    None => {
                        lx.illegal = true; // End of file inside dictionary
                        lx.eof = true;
                        break;
                    }
                    Some(Tok::DictClose) => break,
                    Some(Tok::Name(k)) => {
                        let vt = lx.next();
                        match vt {
                            None => {
                                lx.illegal = true;
                                lx.eof = true;
                                break;
                            }
                            Some(Tok::DictClose) => {
                                break;
                            }
                            Some(t) => {
                                let v = parse_obj(lx, Some(t), depth + 1);
                                d.entries.push((k, v));
                            }
                        }
                    }
                    Some(_) => {}
                }
            }
            Obj::Dict(Rc::new(d))
        }
        Tok::Kw(k) => match k.as_slice() {
            b"true" => Obj::Bool(true),
            b"false" => Obj::Bool(false),
            b"null" => Obj::Null,
            _ => Obj::Kw(k),
        },
        Tok::ArrClose | Tok::DictClose => Obj::Null,
    }
}

// ------------------------------------------------------------------ filters

fn inflate(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    if data.len() < 2 {
        return Err("Invalid header in flate stream".into());
    }
    let cmf = data[0];
    let flg = data[1];
    if cmf & 0x0f != 8 || !((cmf as u32) << 8 | flg as u32).is_multiple_of(31) || flg & 0x20 != 0 {
        return Err("Invalid header in flate stream".into());
    }
    use miniz_oxide::inflate::{decompress_to_vec_with_limit, TINFLStatus};
    match decompress_to_vec_with_limit(&data[2..], limit) {
        Ok(v) => Ok(v),
        Err(e) if e.status == TINFLStatus::HasMoreOutput => {
            Err("FormatError: stream too large".into())
        }
        Err(e) => Ok(e.output),
    }
}

/// Bytes in one row and in one pixel, or an error for absurd parameters.
fn row_size(colors: usize, bpc: usize, columns: usize) -> Result<(usize, usize), String> {
    let pixel_bits = colors.checked_mul(bpc);
    let row_bits = pixel_bits.and_then(|b| b.checked_mul(columns));
    match (pixel_bits, row_bits) {
        (Some(p), Some(r)) if colors <= 64 && bpc <= 16 && r <= MAX_ROW * 8 => {
            Ok((r.div_ceil(8), p.div_ceil(8).max(1)))
        }
        _ => Err("FormatError: bad predictor parameters".into()),
    }
}

fn png_predict(data: &[u8], colors: usize, bpc: usize, columns: usize) -> Result<Vec<u8>, String> {
    let (row_len, bpp) = row_size(colors, bpc, columns)?;
    let mut out = Vec::with_capacity(data.len());
    let mut prev = vec![0u8; row_len];
    let mut i = 0;
    while i < data.len() {
        let ft = data[i];
        i += 1;
        let end = (i + row_len).min(data.len());
        let mut row = data[i..end].to_vec();
        row.resize(row_len, 0);
        i = end;
        for j in 0..row_len {
            let left = if j >= bpp { row[j - bpp] } else { 0 };
            let up = prev[j];
            let ul = if j >= bpp { prev[j - bpp] } else { 0 };
            row[j] = match ft {
                1 => row[j].wrapping_add(left),
                2 => row[j].wrapping_add(up),
                3 => row[j].wrapping_add(((left as u16 + up as u16) / 2) as u8),
                4 => {
                    let p = left as i16 + up as i16 - ul as i16;
                    let pa = (p - left as i16).abs();
                    let pb = (p - up as i16).abs();
                    let pc = (p - ul as i16).abs();
                    let pred = if pa <= pb && pa <= pc {
                        left
                    } else if pb <= pc {
                        up
                    } else {
                        ul
                    };
                    row[j].wrapping_add(pred)
                }
                _ => row[j],
            };
        }
        out.extend_from_slice(&row);
        prev = row;
    }
    Ok(out)
}

fn tiff_predict(data: &[u8], colors: usize, bpc: usize, columns: usize) -> Result<Vec<u8>, String> {
    if bpc != 8 {
        return Ok(data.to_vec());
    }
    let (row_len, _) = row_size(colors, bpc, columns)?;
    let mut out = data.to_vec();
    if row_len == 0 {
        return Ok(out);
    }
    for row in out.chunks_mut(row_len) {
        for j in colors..row.len() {
            row[j] = row[j].wrapping_add(row[j - colors]);
        }
    }
    Ok(out)
}

fn ascii_hex(data: &[u8]) -> Vec<u8> {
    let mut m = Mem(data);
    let mut lx = Lexer {
        b: &mut m,
        pos: 0,
        illegal: false,
        eof: false,
    };
    lx.hex_string()
}

fn ascii85(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut group: Vec<u32> = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let c = data[i];
        i += 1;
        if c == b'~' {
            break;
        }
        if is_ws(c) {
            continue;
        }
        if c == b'z' && group.is_empty() {
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&c) {
            continue;
        }
        group.push((c - b'!') as u32);
        if group.len() == 5 {
            let v = group.iter().fold(0u64, |a, &d| a * 85 + d as u64) as u32;
            out.extend_from_slice(&v.to_be_bytes());
            group.clear();
        }
    }
    if !group.is_empty() {
        let n = group.len();
        while group.len() < 5 {
            group.push(84);
        }
        let v = group.iter().fold(0u64, |a, &d| a * 85 + d as u64) as u32;
        out.extend_from_slice(&v.to_be_bytes()[..n - 1]);
    }
    out
}

// ------------------------------------------------------------------ crypto

fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut s: Vec<u8> = (0..=255u8).collect();
    let mut j: u8 = 0;
    if key.is_empty() {
        return data.to_vec();
    }
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    data.iter()
        .map(|&b| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            b ^ s[(s[i as usize].wrapping_add(s[j as usize])) as usize]
        })
        .collect()
}

fn aes_cbc_decrypt(key: &[u8], iv: &[u8], data: &[u8], unpad: bool) -> Vec<u8> {
    use aes::cipher::{generic_array::GenericArray, BlockDecrypt, KeyInit};
    let mut out = Vec::with_capacity(data.len());
    let mut prev: [u8; 16] = [0; 16];
    prev.copy_from_slice(&iv[..16]);
    macro_rules! run {
        ($c:expr) => {{
            let c = $c;
            for blk in data.chunks_exact(16) {
                let mut b = GenericArray::clone_from_slice(blk);
                c.decrypt_block(&mut b);
                for k in 0..16 {
                    out.push(b[k] ^ prev[k]);
                }
                prev.copy_from_slice(blk);
            }
        }};
    }
    match key.len() {
        16 => run!(aes::Aes128::new(GenericArray::from_slice(key))),
        32 => run!(aes::Aes256::new(GenericArray::from_slice(key))),
        _ => return Vec::new(),
    }
    if unpad {
        if let Some(&p) = out.last() {
            if (1..=16).contains(&p) && out.len() >= p as usize {
                out.truncate(out.len() - p as usize);
            }
        }
    }
    out
}

fn aes128_cbc_encrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Vec<u8> {
    use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
    let c = aes::Aes128::new(GenericArray::from_slice(key));
    let mut out = Vec::with_capacity(data.len());
    let mut prev: [u8; 16] = [0; 16];
    prev.copy_from_slice(&iv[..16]);
    for blk in data.as_chunks::<16>().0 {
        let mut b = GenericArray::clone_from_slice(blk);
        for k in 0..16 {
            b[k] ^= prev[k];
        }
        c.encrypt_block(&mut b);
        prev.copy_from_slice(&b);
        out.extend_from_slice(&b);
    }
    out
}

const PAD: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08,
    0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

#[derive(Clone, Copy, PartialEq)]
enum Cfm {
    None,
    Rc4,
    AesV2,
    AesV3,
}

struct Crypt {
    key: Vec<u8>,
    str_f: Cfm,
    stm_f: Cfm,
}

impl Crypt {
    fn obj_key(&self, num: u32, gen: u32, aes: bool) -> Vec<u8> {
        use md5::{Digest, Md5};
        let mut h = Md5::new();
        h.update(&self.key);
        h.update(&num.to_le_bytes()[..3]);
        h.update(&gen.to_le_bytes()[..2]);
        if aes {
            h.update(b"sAlT");
        }
        let d = h.finalize();
        let n = (self.key.len() + 5).min(16);
        d[..n].to_vec()
    }
    fn decrypt(&self, cfm: Cfm, num: u32, gen: u32, data: &[u8]) -> Vec<u8> {
        match cfm {
            Cfm::None => data.to_vec(),
            Cfm::Rc4 => rc4(&self.obj_key(num, gen, false), data),
            Cfm::AesV2 | Cfm::AesV3 => {
                if data.len() < 16 {
                    return Vec::new();
                }
                let key = if cfm == Cfm::AesV2 {
                    self.obj_key(num, gen, true)
                } else {
                    self.key.clone()
                };
                let body = &data[16..];
                let body = &body[..body.len() - body.len() % 16];
                aes_cbc_decrypt(&key, &data[..16], body, true)
            }
        }
    }
}

fn sha_r6(password: &[u8], salt: &[u8], udata: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256, Sha384, Sha512};
    let mut k: Vec<u8> = {
        let mut h = Sha256::new();
        h.update(password);
        h.update(salt);
        h.update(udata);
        h.finalize().to_vec()
    };
    let mut i = 0u32;
    loop {
        let mut k1 = Vec::new();
        for _ in 0..64 {
            k1.extend_from_slice(password);
            k1.extend_from_slice(&k);
            k1.extend_from_slice(udata);
        }
        let e = aes128_cbc_encrypt(&k[..16], &k[16..32], &k1);
        let m: u32 = e[..16].iter().map(|&b| b as u32).sum::<u32>() % 3;
        k = match m {
            0 => Sha256::digest(&e).to_vec(),
            1 => Sha384::digest(&e).to_vec(),
            _ => Sha512::digest(&e).to_vec(),
        };
        i += 1;
        if i >= 64 && (*e.last().unwrap_or(&0) as u32) <= i - 32 {
            break;
        }
        if i > 2000 {
            break;
        }
    }
    k[..32].to_vec()
}

// ------------------------------------------------------------------ document

#[derive(Clone, Copy, Debug)]
enum XE {
    Free,
    Off(u64, u32),
    InStm(u32, u32),
}

pub struct Doc {
    c: Chunks,
    xref: HashMap<u32, XE>,
    trailer: Rc<Dict>,
    cache: HashMap<u32, Obj>,
    objstms: HashMap<u32, Rc<HashMap<u32, Obj>>>,
    crypt: Option<Crypt>,
    reconstructed: bool,
    /// bytes decoded so far, against MAX_DECODED
    decoded: usize,
    fetch_depth: u32,
    encrypt_ref: Option<u32>,
    last_illegal: bool,
    /// Set once the document is "loaded" (pdf.js getDocument resolved).
    pub loaded: bool,
    /// Number of fetch failures after loading (pdf.js would have thrown).
    pub rt_errors: u32,
    failed: std::collections::HashSet<u32>,
    /// Loading failed for good (pdf.js would have rejected getDocument).
    pub broken: bool,
    /// XRef.topDict: first xref section dictionary successfully read.
    top_dict: Option<Rc<Dict>>,
}

pub type R<T> = Result<T, String>;

impl Doc {
    pub fn open(src: Box<dyn ReadAt>) -> R<Doc> {
        let mut d = Doc {
            c: Chunks::new(src),
            xref: HashMap::new(),
            trailer: Rc::new(Dict::default()),
            cache: HashMap::new(),
            objstms: HashMap::new(),
            last_illegal: false,
            loaded: false,
            rt_errors: 0,
            failed: Default::default(),
            broken: false,
            top_dict: None,
            crypt: None,
            reconstructed: false,
            decoded: 0,
            fetch_depth: 0,
            encrypt_ref: None,
        };
        if d.c.size == 0 {
            return Err("empty".into());
        }
        let ok = d.read_xref().is_ok() && d.root_ok();
        if !ok {
            d.reconstruct()?;
            if !d.root_ok() {
                return Err("Invalid root reference".into());
            }
        }
        if let Some(e) = &d.c.error {
            return Err(e.clone());
        }
        d.setup_crypt()?;
        Ok(d)
    }

    fn root_ok(&mut self) -> bool {
        let t = self.trailer.clone();
        matches!(self.get(&t, "Root"), Some(Obj::Dict(_)))
    }

    fn lexer_at(&mut self, pos: u64) -> Lexer<'_> {
        Lexer {
            b: &mut self.c,
            pos,
            illegal: false,
            eof: false,
        }
    }

    fn find_startxref(&mut self) -> Option<u64> {
        let size = self.c.size;
        let from = size.saturating_sub(1024);
        let tail = self.c.slice(from, size - from);
        let idx = tail.windows(9).rposition(|w| w == b"startxref")?;
        let mut lx = self.lexer_at(from + idx as u64 + 9);
        match lx.next()? {
            Tok::Num(n) if n >= 0.0 => Some(n as u64),
            _ => None,
        }
    }

    fn read_xref(&mut self) -> R<()> {
        let mut off = self.find_startxref().ok_or("no startxref")?;
        let mut seen = HashSet::new();
        let mut first_trailer: Option<Rc<Dict>> = None;
        loop {
            if !seen.insert(off) || off >= self.c.size {
                break;
            }
            let trailer = self.read_xref_section(off)?;
            if let Some(Obj::Num(x)) = trailer.get_raw("XRefStm") {
                let x = *x as u64;
                if seen.insert(x) {
                    let _ = self.read_xref_section(x);
                }
            }
            if first_trailer.is_none() {
                first_trailer = Some(trailer.clone());
            }
            if self.top_dict.is_none() {
                self.top_dict = Some(trailer.clone());
            }
            match trailer.get_raw("Prev") {
                Some(Obj::Num(p)) if *p >= 0.0 => off = *p as u64,
                _ => break,
            }
        }
        self.trailer = first_trailer.ok_or("no trailer")?;
        Ok(())
    }

    fn read_xref_section(&mut self, off: u64) -> R<Rc<Dict>> {
        let mut lx = self.lexer_at(off);
        lx.skip_ws();
        let start = lx.pos;
        let first = lx.next();
        match first {
            Some(Tok::Kw(k)) if k == b"xref" => {
                let mut entries: Vec<(u32, XE)> = Vec::new();
                let trailer;
                loop {
                    match lx.next() {
                        Some(Tok::Kw(k)) if k == b"trailer" => {
                            trailer = parse_obj(&mut lx, None, 0);
                            break;
                        }
                        Some(Tok::Num(s)) => {
                            let cnt = match lx.next() {
                                Some(Tok::Num(c)) => c as u64,
                                _ => return Err("bad xref".into()),
                            };
                            for i in 0..cnt {
                                let o = match lx.next() {
                                    Some(Tok::Num(o)) => o,
                                    _ => return Err("bad xref entry".into()),
                                };
                                let g = match lx.next() {
                                    Some(Tok::Num(g)) => g,
                                    _ => return Err("bad xref entry".into()),
                                };
                                let t = match lx.next() {
                                    Some(Tok::Kw(t)) => t,
                                    _ => return Err("bad xref entry".into()),
                                };
                                let num = (s as u64).saturating_add(i) as u32;
                                let e = if t == b"n" {
                                    XE::Off(o as u64, g as u32)
                                } else {
                                    XE::Free
                                };
                                entries.push((num, e));
                            }
                        }
                        _ => return Err("bad xref".into()),
                    }
                }
                // pdf.js quirk: a first subsection starting at 1 that should start at 0.
                for (n, e) in entries {
                    self.xref.entry(n).or_insert(e);
                }
                match trailer {
                    Obj::Dict(d) => Ok(d),
                    _ => Err("bad trailer".into()),
                }
            }
            Some(Tok::Num(_)) => {
                let (_, _, obj, data_pos) = self.parse_indirect_at(start)?;
                let d = obj.as_dict().cloned().ok_or("xref stream not a dict")?;
                let dp = data_pos.ok_or("xref stream without data")?;
                let s = self.make_stream(d.clone(), dp, None)?;
                let data = self.decode_stream(&s, true)?;
                let w: Vec<usize> = match d.get_raw("W") {
                    Some(Obj::Arr(a)) => {
                        a.iter().map(|x| x.num().unwrap_or(0.0) as usize).collect()
                    }
                    _ => return Err("no W".into()),
                };
                if w.len() < 3 || w.iter().any(|&x| x > 8) {
                    return Err("bad W".into());
                }
                let size = d.get_raw("Size").and_then(|x| x.num()).unwrap_or(0.0) as u64;
                let index: Vec<u64> = match d.get_raw("Index") {
                    Some(Obj::Arr(a)) => a.iter().map(|x| x.num().unwrap_or(0.0) as u64).collect(),
                    _ => vec![0, size],
                };
                let rec = w[0] + w[1] + w[2];
                let mut p = 0usize;
                let rd = |data: &[u8], p: usize, n: usize| -> u64 {
                    let mut v = 0u64;
                    for k in 0..n {
                        v = (v << 8) | *data.get(p + k).unwrap_or(&0) as u64;
                    }
                    v
                };
                for pair in index.chunks(2) {
                    if pair.len() < 2 {
                        break;
                    }
                    for i in 0..pair[1] {
                        if rec == 0 || p + rec > data.len() {
                            break;
                        }
                        let t = if w[0] == 0 { 1 } else { rd(&data, p, w[0]) };
                        let f2 = rd(&data, p + w[0], w[1]);
                        let f3 = rd(&data, p + w[0] + w[1], w[2]);
                        p += rec;
                        let num = pair[0].wrapping_add(i) as u32;
                        let e = match t {
                            0 => XE::Free,
                            1 => XE::Off(f2, f3 as u32),
                            2 => XE::InStm(f2 as u32, f3 as u32),
                            _ => continue,
                        };
                        self.xref.entry(num).or_insert(e);
                    }
                }
                Ok(d)
            }
            _ => Err("bad xref start".into()),
        }
    }

    /// Parse `num gen obj <object>`; returns (num, gen, obj, stream-data-start).
    fn parse_indirect_at(&mut self, off: u64) -> R<(u32, u32, Obj, Option<u64>)> {
        let mut lx = self.lexer_at(off);
        let num = match lx.next() {
            Some(Tok::Num(n)) => n as u32,
            _ => return Err("bad object header".into()),
        };
        let gen = match lx.next() {
            Some(Tok::Num(n)) => n as u32,
            _ => return Err("bad object header".into()),
        };
        match lx.next() {
            Some(Tok::Kw(k)) if k == b"obj" => {}
            _ => return Err("bad object header".into()),
        }
        let obj = parse_obj(&mut lx, None, 0);
        let illegal = lx.illegal;
        let mut data_pos = None;
        if obj.is_dict() {
            lx.skip_ws();
            let p = lx.pos;
            let kw: Vec<u8> = (0..6).filter_map(|i| lx.b.at(p + i)).collect();
            if kw == b"stream" {
                let mut q = p + 6;
                match lx.b.at(q) {
                    Some(b'\r') => {
                        q += 1;
                        if lx.b.at(q) == Some(b'\n') {
                            q += 1;
                        }
                    }
                    Some(b'\n') => q += 1,
                    _ => {}
                }
                data_pos = Some(q);
            }
        }
        self.last_illegal = illegal;
        Ok((num, gen, obj, data_pos))
    }

    fn make_stream(
        &mut self,
        dict: Rc<Dict>,
        start: u64,
        objref: Option<(u32, u32)>,
    ) -> R<Rc<Stream>> {
        let mut len: Option<u64> = match dict.get_raw("Length") {
            Some(Obj::Num(n)) if *n >= 0.0 => Some(*n as u64),
            Some(Obj::Ref(n, g)) => {
                let (n, g) = (*n, *g);
                match self.fetch(n, g) {
                    Obj::Num(x) if x >= 0.0 => Some(x as u64),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(l) = len.filter(|&l| start.saturating_add(l) <= self.c.size) {
            // verify endstream
            let mut p = start + l;
            let mut ok = false;
            for _ in 0..8 {
                match self.c.at(p) {
                    Some(c) if is_ws(c) => p += 1,
                    _ => break,
                }
            }
            if self.c.slice(p, 9) == b"endstream" {
                ok = true;
            }
            if !ok {
                len = None;
            }
        } else {
            len = None;
        }
        let len = match len {
            Some(l) => l,
            None => {
                // scan for endstream
                let mut p = start;
                let size = self.c.size;
                let mut found = None;
                while p < size {
                    let blk = self.c.slice(p, CHUNK + 9);
                    if blk.is_empty() {
                        break;
                    }
                    if let Some(i) = blk.windows(9).position(|w| w == b"endstream") {
                        found = Some(p + i as u64);
                        break;
                    }
                    if blk.len() <= 9 {
                        break;
                    }
                    p += (blk.len() - 8) as u64;
                }
                if found.is_none() {
                    // pdf.js also accepts "endstrea" followed by whitespace
                    let mut p = start;
                    while p < size {
                        let blk = self.c.slice(p, CHUNK + 9);
                        if blk.is_empty() {
                            break;
                        }
                        if let Some(i) = blk.windows(8).position(|w| w == b"endstrea") {
                            let at = p + i as u64;
                            if self.c.at(at + 8).map(is_ws).unwrap_or(false) {
                                found = Some(at);
                            }
                            break;
                        }
                        if blk.len() <= 8 {
                            break;
                        }
                        p += (blk.len() - 7) as u64;
                    }
                }
                let mut end = match found {
                    Some(e) => e,
                    None => return Err("FormatError: Missing endstream command.".into()),
                };
                // strip one EOL before endstream
                if end > start && self.c.at(end - 1) == Some(b'\n') {
                    end -= 1;
                    if end > start && self.c.at(end - 1) == Some(b'\r') {
                        end -= 1;
                    }
                } else if end > start && self.c.at(end - 1) == Some(b'\r') {
                    end -= 1;
                }
                end - start
            }
        };
        Ok(Rc::new(Stream {
            dict,
            start,
            len,
            objref,
        }))
    }

    pub fn decode_stream(&mut self, s: &Stream, is_xref: bool) -> R<Vec<u8>> {
        let mut data = self.c.slice(s.start, s.len);
        if let Some(e) = &self.c.error {
            return Err(e.clone());
        }
        if !is_xref {
            if let (Some(cr), Some((n, g))) = (&self.crypt, s.objref) {
                let is_xref_type =
                    matches!(s.dict.get_raw("Type"), Some(Obj::Name(t)) if t == b"XRef");
                if !is_xref_type {
                    data = cr.decrypt(cr.stm_f, n, g, &data);
                }
            }
        }
        let filters: Vec<Vec<u8>> = match self.get(&s.dict, "Filter") {
            Some(Obj::Name(n)) => vec![n],
            Some(Obj::Arr(a)) => a
                .iter()
                .filter_map(|x| match x {
                    Obj::Name(n) => Some(n.clone()),
                    _ => None,
                })
                .collect(),
            _ => vec![],
        };
        let parms: Vec<Option<Rc<Dict>>> = match self.get(&s.dict, "DecodeParms") {
            Some(Obj::Dict(d)) => vec![Some(d)],
            Some(Obj::Arr(a)) => a
                .iter()
                .map(|x| match x {
                    Obj::Dict(d) => Some(d.clone()),
                    _ => None,
                })
                .collect(),
            _ => vec![],
        };
        if filters.len() > 8 {
            return Err("FormatError: too many filters".into());
        }
        for (i, f) in filters.iter().enumerate() {
            let limit = MAX_STREAM.min(MAX_DECODED.saturating_sub(self.decoded));
            if limit == 0 {
                return Err("FormatError: document decodes to too much data".into());
            }
            data = match f.as_slice() {
                b"FlateDecode" | b"Fl" => {
                    let raw = inflate(&data, limit)?;
                    match parms.get(i).cloned().flatten() {
                        Some(p) => {
                            let pred =
                                p.get_raw("Predictor").and_then(|x| x.num()).unwrap_or(1.0) as u32;
                            let colors =
                                p.get_raw("Colors").and_then(|x| x.num()).unwrap_or(1.0) as usize;
                            let bpc = p
                                .get_raw("BitsPerComponent")
                                .and_then(|x| x.num())
                                .unwrap_or(8.0) as usize;
                            let cols =
                                p.get_raw("Columns").and_then(|x| x.num()).unwrap_or(1.0) as usize;
                            if pred >= 10 {
                                png_predict(&raw, colors, bpc, cols)?
                            } else if pred == 2 {
                                tiff_predict(&raw, colors, bpc, cols)?
                            } else {
                                raw
                            }
                        }
                        None => raw,
                    }
                }
                b"ASCIIHexDecode" | b"AHx" => ascii_hex(&data),
                b"ASCII85Decode" | b"A85" => ascii85(&data),
                b"Crypt" => data,
                other => {
                    return Err(format!(
                        "unsupported filter {}",
                        String::from_utf8_lossy(other)
                    ))
                }
            };
            if data.len() > limit {
                return Err("FormatError: stream too large".into());
            }
            self.decoded += data.len();
        }
        Ok(data)
    }

    fn reconstruct(&mut self) -> R<()> {
        if self.reconstructed {
            return Err("already reconstructed".into());
        }
        self.reconstructed = true;
        self.xref.clear();
        self.cache.clear();
        self.objstms.clear();
        let size = self.c.size;
        if size > MAX_SCAN {
            return Err("file too large to recover".into());
        }
        let all = self.c.slice(0, size);
        if let Some(e) = &self.c.error {
            return Err(e.clone());
        }
        // Port of XRef.indexObjects' scanning loop.
        let (trailers, objs, xref_stms) = index_scan(&all, |start| {
            // `new Parser({lexer}).getObj()` at startPos: did it hit EOF?
            let mut m = Mem(&all[start..]);
            let mut lx = Lexer {
                b: &mut m,
                pos: 0,
                illegal: false,
                eof: false,
            };
            parse_obj(&mut lx, None, 0);
            lx.eof
        });
        drop(all);
        for &(num, gen, off) in &objs {
            self.xref.insert(num, XE::Off(off, gen));
        }
        // readXRef(true) for every xref stream found (compressed entries only
        // become reachable this way; entries already present are kept).
        let mut xref_dicts: Vec<Rc<Dict>> = Vec::new();
        let mut seen = HashSet::new(); // shared, so chains are not walked again
        for off in xref_stms {
            let mut queue = vec![off];
            while let Some(q) = queue.first().copied() {
                queue.remove(0);
                if !seen.insert(q) {
                    continue;
                }
                if let Ok(d) = self.read_xref_section(q) {
                    xref_dicts.push(d.clone());
                    if let Some(Obj::Num(p)) = d.get_raw("XRefStm") {
                        queue.push(*p as u64);
                    }
                    match d.get_raw("Prev") {
                        Some(Obj::Num(p)) if *p >= 0.0 => queue.push(*p as u64),
                        Some(Obj::Ref(n, _)) => queue.push(*n as u64),
                        _ => {}
                    }
                }
            }
        }
        if self.top_dict.is_none() {
            self.top_dict = xref_dicts.first().cloned();
        }
        self.cache.clear();
        // XRef.indexObjects' trailer selection.
        let mut cands: Vec<Rc<Dict>> = Vec::new();
        for t in trailers {
            let mut lx = self.lexer_at(t);
            match lx.next() {
                Some(Tok::Kw(k)) if k == b"trailer" => {}
                _ => continue,
            }
            if let Obj::Dict(d) = parse_obj(&mut lx, None, 0) {
                cands.push(d);
            }
        }
        let encrypted = cands.iter().any(|d| d.has("Encrypt"));
        let mut chosen: Option<Rc<Dict>> = None;
        for d in &cands {
            self.trailer = d.clone();
            let t = self.trailer.clone();
            let root = match self.get(&t, "Root") {
                Some(Obj::Dict(r)) => r,
                _ => continue,
            };
            let pages = match self.get(&root, "Pages") {
                Some(Obj::Dict(p)) => p,
                _ => continue,
            };
            let valid = matches!(self.get(&pages, "Count"), Some(Obj::Num(c)) if c.fract() == 0.0);
            if valid && (!encrypted || d.has("Encrypt")) && d.has("ID") {
                return Ok(());
            }
            chosen = Some(d.clone());
        }
        if let Some(d) = chosen {
            self.trailer = d;
            return Ok(());
        }
        if let Some(d) = self.top_dict.clone() {
            self.trailer = d;
            return Ok(());
        }
        if cands.is_empty() {
            let mut nums: Vec<(u32, u32)> = self
                .xref
                .iter()
                .filter_map(|(n, e)| match e {
                    XE::Off(o, g) if *o != 0 => Some((*n, *g)),
                    XE::InStm(_, i) => Some((*n, *i)),
                    _ => None,
                })
                .collect();
            nums.sort();
            for (num, gen) in nums {
                let d = match self.fetch(num, gen) {
                    Obj::Dict(d) => d,
                    Obj::Stream(s) => s.dict.clone(),
                    _ => continue,
                };
                if d.has("Root") {
                    self.trailer = d;
                    return Ok(());
                }
            }
        }
        Err("Invalid PDF structure".into())
    }

    fn setup_crypt(&mut self) -> R<()> {
        let enc = match self.trailer.get_raw("Encrypt") {
            None | Some(Obj::Null) => return Ok(()),
            Some(Obj::Ref(n, g)) => {
                let (n, g) = (*n, *g);
                self.encrypt_ref = Some(n);
                self.fetch(n, g)
            }
            Some(o) => o.clone(),
        };
        self.setup_crypt_from(enc)
    }

    /// pdf.js re-parses in recovery mode on the same XRef whose `encrypt` is
    /// still set, so the Encrypt dictionary's strings get decrypted with the
    /// old key and the password check then fails ("No password given").
    fn recrypt_after_recovery(&mut self) -> R<()> {
        let (n, g) = match self.trailer.get_raw("Encrypt") {
            Some(Obj::Ref(n, g)) => (*n, *g),
            _ => {
                self.crypt = None;
                return self.setup_crypt();
            }
        };
        self.encrypt_ref = None;
        self.cache.remove(&n);
        let enc = self.fetch(n, g);
        self.cache.remove(&n);
        self.crypt = None;
        self.encrypt_ref = Some(n);
        self.setup_crypt_from(enc)
    }

    fn setup_crypt_from(&mut self, enc: Obj) -> R<()> {
        let d = match enc.as_dict() {
            Some(d) => d.clone(),
            None => return Ok(()),
        };
        if !d
            .get_raw("Filter")
            .map(|f| f.is_name("Standard"))
            .unwrap_or(false)
        {
            return Err("unsupported security handler".into());
        }
        let num = |k: &str| d.get_raw(k).and_then(|x| x.num());
        let s = |k: &str| match d.get_raw(k) {
            Some(Obj::Str(s)) => s.clone(),
            _ => Vec::new(),
        };
        let v = num("V").unwrap_or(0.0) as u32;
        let r = num("R").unwrap_or(0.0) as u32;
        let p = num("P").unwrap_or(0.0) as i64 as i32;
        let o = s("O");
        let u = s("U");
        let length_bits = num("Length").unwrap_or(40.0) as usize;
        let encrypt_md = !matches!(d.get_raw("EncryptMetadata"), Some(Obj::Bool(false)));
        // `const fileId = ids?.length ? ids[0] : ""` then stringToBytes(fileId),
        // which throws for a non-string.
        let ids = match self.trailer.get_raw("ID").cloned() {
            Some(Obj::Ref(n, g)) => self.fetch(n, g),
            Some(o) => o,
            None => Obj::Null,
        };
        let id0 = match ids {
            Obj::Arr(a) => match a.first() {
                None => Vec::new(),
                Some(Obj::Str(s)) => s.clone(),
                Some(_) => return Err("Invalid argument for stringToBytes".into()),
            },
            Obj::Str(s) => s.first().map(|c| vec![*c]).unwrap_or_default(),
            _ => Vec::new(),
        };
        let cfm_of = |name: Option<&Obj>| -> Cfm {
            let n = match name {
                Some(Obj::Name(n)) => n.clone(),
                _ => return if v >= 4 { Cfm::None } else { Cfm::Rc4 },
            };
            if n == b"Identity" {
                return Cfm::None;
            }
            let cf = match d.get_raw("CF") {
                Some(Obj::Dict(cf)) => cf.clone(),
                _ => return Cfm::Rc4,
            };
            match cf.get_raw(std::str::from_utf8(&n).unwrap_or("")) {
                Some(Obj::Dict(f)) => match f.get_raw("CFM") {
                    Some(Obj::Name(m)) if m == b"AESV2" => Cfm::AesV2,
                    Some(Obj::Name(m)) if m == b"AESV3" => Cfm::AesV3,
                    Some(Obj::Name(m)) if m == b"V2" => Cfm::Rc4,
                    Some(Obj::Name(m)) if m == b"None" => Cfm::None,
                    _ => Cfm::Rc4,
                },
                _ => Cfm::Rc4,
            }
        };
        let (str_f, stm_f) = if v >= 4 {
            (cfm_of(d.get_raw("StrF")), cfm_of(d.get_raw("StmF")))
        } else {
            (Cfm::Rc4, Cfm::Rc4)
        };

        let key: Vec<u8> = if r >= 5 {
            use sha2::{Digest, Sha256};
            if u.len() < 48 {
                return Err("bad U".into());
            }
            let ue = s("UE");
            let check = if r == 5 {
                let mut h = Sha256::new();
                h.update(&u[32..40]);
                h.finalize().to_vec()
            } else {
                sha_r6(b"", &u[32..40], b"")
            };
            if check[..32] != u[..32] {
                return Err("No password given".into());
            }
            let ik = if r == 5 {
                let mut h = Sha256::new();
                h.update(&u[40..48]);
                h.finalize().to_vec()
            } else {
                sha_r6(b"", &u[40..48], b"")
            };
            if ue.len() < 32 {
                return Err("bad UE".into());
            }
            aes_cbc_decrypt(&ik[..32], &[0u8; 16], &ue[..32], false)
        } else {
            use md5::{Digest, Md5};
            let n = if r == 2 {
                5
            } else {
                (length_bits / 8).clamp(5, 16)
            };
            let mut h = Md5::new();
            h.update(PAD);
            h.update(&o);
            h.update(p.to_le_bytes());
            h.update(&id0);
            if r >= 4 && !encrypt_md {
                h.update([0xff, 0xff, 0xff, 0xff]);
            }
            let mut k = h.finalize().to_vec();
            if r >= 3 {
                for _ in 0..50 {
                    k = Md5::digest(&k[..n]).to_vec();
                }
            }
            k.truncate(n);
            // verify user password
            let ok = if r == 2 {
                rc4(&k, &PAD) == u
            } else {
                let mut h = Md5::new();
                h.update(PAD);
                h.update(&id0);
                let mut x = rc4(&k, &h.finalize());
                for i in 1..=19u8 {
                    let kk: Vec<u8> = k.iter().map(|b| b ^ i).collect();
                    x = rc4(&kk, &x);
                }
                u.len() >= 16 && x[..16] == u[..16]
            };
            if !ok {
                return Err("No password given".into());
            }
            k
        };
        self.crypt = Some(Crypt { key, str_f, stm_f });
        self.cache.clear();
        self.objstms.clear();
        Ok(())
    }

    fn decrypt_strings(&self, o: Obj, num: u32, gen: u32) -> Obj {
        let cr = match &self.crypt {
            Some(c) => c,
            None => return o,
        };
        match o {
            Obj::Str(s) => Obj::Str(cr.decrypt(cr.str_f, num, gen, &s)),
            Obj::Arr(a) => Obj::Arr(Rc::new(
                a.iter()
                    .map(|x| self.decrypt_strings(x.clone(), num, gen))
                    .collect(),
            )),
            Obj::Dict(d) => Obj::Dict(Rc::new(Dict {
                entries: d
                    .entries
                    .iter()
                    .map(|(k, v)| (k.clone(), self.decrypt_strings(v.clone(), num, gen)))
                    .collect(),
            })),
            other => other,
        }
    }

    fn load_objstm(&mut self, stm: u32) -> R<Rc<HashMap<u32, Obj>>> {
        if let Some(m) = self.objstms.get(&stm) {
            return Ok(m.clone());
        }
        let gen = match self.xref.get(&stm) {
            Some(XE::Off(_, g)) => *g,
            _ => 0,
        };
        let s = match self.fetch(stm, gen) {
            Obj::Stream(s) => s,
            _ => return Err("object stream missing".into()),
        };
        let n = s.dict.get_raw("N").and_then(|x| x.num()).unwrap_or(0.0) as usize;
        let first = s.dict.get_raw("First").and_then(|x| x.num()).unwrap_or(0.0) as u64;
        let data = self.decode_stream(&s, false)?;
        let mut m = Mem(&data);
        let mut lx = Lexer {
            b: &mut m,
            pos: 0,
            illegal: false,
            eof: false,
        };
        let mut hdr = Vec::new();
        for _ in 0..n {
            let a = match lx.next() {
                Some(Tok::Num(a)) => a as u32,
                _ => break,
            };
            let b = match lx.next() {
                Some(Tok::Num(b)) => b as u64,
                _ => break,
            };
            hdr.push((a, b));
        }
        let mut map = HashMap::new();
        // Entries may not overlap much, or one large object could be copied for each.
        let mut parsed = 0u64;
        for (num, off) in hdr {
            let start = first.saturating_add(off);
            let mut m2 = Mem(&data);
            let mut lx2 = Lexer {
                b: &mut m2,
                pos: start,
                illegal: false,
                eof: false,
            };
            let o = parse_obj(&mut lx2, None, 0);
            parsed += lx2.pos.saturating_sub(start);
            if parsed > 2 * data.len() as u64 + 4096 {
                return Err("FormatError: overlapping objects in object stream".into());
            }
            if lx2.illegal {
                return Err("FormatError: parse error in object stream".into());
            }
            map.entry(num).or_insert(o);
        }
        let rc = Rc::new(map);
        self.objstms.insert(stm, rc.clone());
        Ok(rc)
    }

    pub fn fetch(&mut self, num: u32, gen: u32) -> Obj {
        if self.loaded && self.failed.contains(&num) {
            self.rt_errors += 1;
            return Obj::Null;
        }
        if let Some(o) = self.cache.get(&num) {
            return o.clone();
        }
        // guard against recursion through Length refs: cycles find the Null, long
        // chains (and cycles that survive a reconstruct) hit the depth limit
        if self.fetch_depth >= MAX_FETCH_DEPTH {
            return Obj::Null;
        }
        self.fetch_depth += 1;
        self.cache.insert(num, Obj::Null);
        let o = match self.fetch_uncached(num, gen) {
            Ok(o) => o,
            Err(_) if self.loaded => {
                // after loading, pdf.js never re-indexes: the fetch just throws
                self.rt_errors += 1;
                self.failed.insert(num);
                Obj::Null
            }
            Err(e) if e.starts_with("FormatError:") => Obj::Null,
            Err(_) => {
                let had_crypt = self.crypt.is_some();
                if !self.reconstructed && self.reconstruct().is_ok() {
                    let ok = if had_crypt {
                        self.recrypt_after_recovery()
                    } else {
                        self.setup_crypt_quiet()
                    };
                    if had_crypt && ok.is_err() {
                        self.broken = true;
                    }
                    self.cache.insert(num, Obj::Null);
                    self.fetch_uncached(num, gen).unwrap_or(Obj::Null)
                } else {
                    Obj::Null
                }
            }
        };
        self.cache.insert(num, o.clone());
        self.fetch_depth -= 1;
        o
    }

    fn setup_crypt_quiet(&mut self) -> R<()> {
        self.crypt = None;
        self.setup_crypt()
    }

    fn fetch_uncached(&mut self, num: u32, gen: u32) -> R<Obj> {
        let e = match self.xref.get(&num) {
            Some(e) => *e,
            None => return Ok(Obj::Null),
        };
        match e {
            XE::Free => Ok(Obj::Null),
            XE::Off(off, xg) => {
                if xg != gen {
                    return Err(format!("Inconsistent generation in XRef: {}R", num));
                }
                if off == 0 {
                    // getEntry() treats offset 0 as a missing entry
                    return Ok(Obj::Null);
                }
                let (n, g, obj, data_pos) = self.parse_indirect_at(off)?;
                if n != num || g != gen {
                    return Err(format!("Bad (uncompressed) XRef entry: {}R", num));
                }
                if self.last_illegal {
                    // FormatError in pdf.js: the object is unusable, no recovery.
                    return Err("FormatError: parse error".into());
                }
                let decrypt = self.crypt.is_some() && Some(num) != self.encrypt_ref;
                let obj = if decrypt {
                    self.decrypt_strings(obj, n, g)
                } else {
                    obj
                };
                match (obj, data_pos) {
                    (Obj::Dict(d), Some(dp)) => {
                        let s = self.make_stream(d, dp, Some((n, g)))?;
                        Ok(Obj::Stream(s))
                    }
                    (o, _) => Ok(o),
                }
            }
            XE::InStm(stm, _) => {
                let m = self.load_objstm(stm)?;
                let _ = gen;
                Ok(m.get(&num).cloned().unwrap_or(Obj::Null))
            }
        }
    }

    pub fn resolve(&mut self, o: &Obj) -> Obj {
        match o {
            Obj::Ref(n, g) => self.fetch(*n, *g),
            other => other.clone(),
        }
    }

    /// pdf.js `Dict.get`: resolves one level of reference.
    pub fn get(&mut self, d: &Dict, k: &str) -> Option<Obj> {
        let raw = d.get_raw(k)?.clone();
        Some(self.resolve(&raw))
    }

    /// pdf.js `Dict.getArray`: resolves the value and the array's elements.
    pub fn get_array(&mut self, d: &Dict, k: &str) -> Option<Obj> {
        let v = self.get(d, k)?;
        match v {
            Obj::Arr(a) => {
                let items: Vec<Obj> = a.iter().map(|x| self.resolve(x)).collect();
                Some(Obj::Arr(Rc::new(items)))
            }
            other => Some(other),
        }
    }

    pub fn trailer(&self) -> Rc<Dict> {
        self.trailer.clone()
    }
}

// ------------------------------------------------------------------ pdf.js helpers

/// pdf.js `stringToPDFString` on a byte string.
pub fn pdf_string(b: &[u8]) -> String {
    if !b.is_empty() && b[0] >= 0xEF {
        if b.len() >= 2 && b[0] == 0xFE && b[1] == 0xFF {
            let body = &b[2..b.len() - (b.len() % 2)];
            let units: Vec<u16> = body
                .chunks(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            if let Ok(s) = String::from_utf16(&units) {
                return strip_esc(s);
            }
        } else if b.len() >= 2 && b[0] == 0xFF && b[1] == 0xFE {
            let body = &b[2..b.len() - (b.len() % 2)];
            let units: Vec<u16> = body
                .chunks(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            if let Ok(s) = String::from_utf16(&units) {
                return strip_esc(s);
            }
        } else if b.len() >= 3 && b[0] == 0xEF && b[1] == 0xBB && b[2] == 0xBF {
            if let Ok(s) = std::str::from_utf8(&b[3..]) {
                return strip_esc(s.to_string());
            }
        }
    }
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == 0x1b {
            i += 1;
            while i < b.len() && b[i] != 0x1b {
                i += 1;
            }
            i += 1;
            continue;
        }
        out.push(pdfdoc_char(c));
        i += 1;
    }
    out
}

fn strip_esc(s: String) -> String {
    if !s.contains('\x1b') {
        return s;
    }
    let mut out = String::new();
    let mut in_esc = false;
    for ch in s.chars() {
        if ch == '\x1b' {
            in_esc = !in_esc;
            continue;
        }
        if !in_esc {
            out.push(ch);
        }
    }
    out
}

fn pdfdoc_char(c: u8) -> char {
    let code: u32 = match c {
        24 => 0x2d8,
        25 => 0x2c7,
        26 => 0x2c6,
        27 => 0x2d9,
        28 => 0x2dd,
        29 => 0x2db,
        30 => 0x2da,
        31 => 0x2dc,
        128 => 0x2022,
        129 => 0x2020,
        130 => 0x2021,
        131 => 0x2026,
        132 => 0x2014,
        133 => 0x2013,
        134 => 0x192,
        135 => 0x2044,
        136 => 0x2039,
        137 => 0x203a,
        138 => 0x2212,
        139 => 0x2030,
        140 => 0x201e,
        141 => 0x201c,
        142 => 0x201d,
        143 => 0x2018,
        144 => 0x2019,
        145 => 0x201a,
        146 => 0x2122,
        147 => 0xfb01,
        148 => 0xfb02,
        149 => 0x141,
        150 => 0x152,
        151 => 0x160,
        152 => 0x178,
        153 => 0x17d,
        154 => 0x131,
        155 => 0x142,
        156 => 0x153,
        157 => 0x161,
        158 => 0x17e,
        160 => 0x20ac,
        other => other as u32,
    };
    char::from_u32(code).unwrap_or('\u{fffd}')
}

// ------------------------------------------------------------------ indexObjects scan

fn js_ws(c: u8) -> bool {
    // JS \s over latin1 code units
    matches!(c, 0x09..=0x0d | 0x20 | 0xa0)
}
fn js_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Match `\d+\s+\d+\s+obj` at `p` (regex semantics incl. backtracking of the
/// greedy runs, which cannot change the outcome here). Returns end.
fn match_obj_hdr(b: &[u8], p: usize) -> Option<usize> {
    let mut i = p;
    let n = b.len();
    let d0 = i;
    while i < n && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == d0 {
        return None;
    }
    let s0 = i;
    while i < n && js_ws(b[i]) {
        i += 1;
    }
    if i == s0 {
        return None;
    }
    let d1 = i;
    while i < n && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == d1 {
        return None;
    }
    let s1 = i;
    while i < n && js_ws(b[i]) {
        i += 1;
    }
    if i == s1 {
        return None;
    }
    if b[i..].starts_with(b"obj") {
        Some(i + 3)
    } else {
        None
    }
}

/// Global regex search for /\b(alt1|alt2|...)\b/ from `from`; returns
/// (match start, match end, alternative index).
fn regex_search(
    b: &[u8],
    from: usize,
    alts: &[&dyn Fn(&[u8], usize) -> Option<usize>],
) -> Option<(usize, usize, usize)> {
    let n = b.len();
    let boundary = |i: usize| -> bool {
        let l = i > 0 && js_word(b[i - 1]);
        let r = i < n && js_word(b[i]);
        l != r
    };
    let mut p = from;
    while p < n {
        if boundary(p) {
            for (k, f) in alts.iter().enumerate() {
                if let Some(e) = f(b, p) {
                    if boundary(e) {
                        return Some((p, e, k));
                    }
                }
            }
        }
        p += 1;
    }
    None
}

fn lit<'a>(w: &'a [u8]) -> impl Fn(&[u8], usize) -> Option<usize> + 'a {
    move |b: &[u8], p: usize| {
        if b[p..].starts_with(w) {
            Some(p + w.len())
        } else {
            None
        }
    }
}

fn skip_until(b: &[u8], mut off: usize, what: &[u8]) -> usize {
    let mut skipped = 0;
    while off < b.len() {
        if b[off..].starts_with(what) {
            break;
        }
        off += 1;
        skipped += 1;
    }
    skipped
}

/// Returns (trailer positions, objects (num, gen, offset), xref stream offsets).
fn index_scan(
    b: &[u8],
    eof_at: impl Fn(usize) -> bool,
) -> (Vec<u64>, Vec<(u32, u32, u64)>, Vec<u64>) {
    let n = b.len();
    let mut trailers = Vec::new();
    let mut xref_stms = Vec::new();
    let mut entries: HashMap<u32, (u32, u64)> = HashMap::new();
    let mut order: Vec<u32> = Vec::new();
    let read_token = |mut off: usize| -> &[u8] {
        let start = off;
        while off < n && b[off] != b'\n' && b[off] != b'\r' && b[off] != b'<' {
            if off + 1 >= n {
                break;
            }
            off += 1;
        }
        &b[start..off]
    };
    let trailer_lt = |b: &[u8], p: usize| -> Option<usize> {
        if !b[p..].starts_with(b"trailer") {
            return None;
        }
        let mut i = p + 7;
        while i < b.len() && js_ws(b[i]) {
            i += 1;
        }
        if b[i..].starts_with(b"<<") {
            Some(i + 2)
        } else {
            None
        }
    };
    let endobj_alts: [&dyn Fn(&[u8], usize) -> Option<usize>; 4] =
        [&lit(b"endobj"), &match_obj_hdr, &lit(b"xref"), &trailer_lt];
    let startxref_alts: [&dyn Fn(&[u8], usize) -> Option<usize>; 2] =
        [&lit(b"startxref"), &match_obj_hdr];
    let mut pos = 0usize;
    while pos < n {
        let ch = b[pos];
        if ch == b'\t' || ch == b'\n' || ch == b'\r' || ch == b' ' {
            pos += 1;
            continue;
        }
        if ch == b'%' {
            loop {
                pos += 1;
                if pos >= n {
                    break;
                }
                if b[pos] == b'\n' || b[pos] == b'\r' {
                    break;
                }
            }
            continue;
        }
        let token = read_token(pos);
        let ws_at = |t: &[u8], i: usize| t.len() == i || (t.len() > i && js_ws(t[i]));
        if token.starts_with(b"xref") && ws_at(token, 4) {
            pos += skip_until(b, pos, b"trailer");
            trailers.push(pos as u64);
            pos += skip_until(b, pos, b"startxref");
        } else if let Some(hdr_end) =
            match_obj_hdr(token, 0).filter(|&e| e == token.len() || !js_word(token[e]))
        {
            let _ = hdr_end;
            // parse the two numbers
            let mut i = 0;
            let mut num: u64 = 0;
            while token[i].is_ascii_digit() {
                num = (num * 10 + (token[i] - b'0') as u64) & 0xffff_ffff_ffff;
                i += 1;
            }
            while js_ws(token[i]) {
                i += 1;
            }
            let mut gen: u64 = 0;
            while token[i].is_ascii_digit() {
                gen = (gen * 10 + (token[i] - b'0') as u64) & 0xffff_ffff_ffff;
                i += 1;
            }
            // `m[1] | 0`
            let num = num as u32;
            let gen = gen as u32;
            let start_pos = pos + token.len();
            let update = match entries.get(&num) {
                None => true,
                Some(&(g, _)) if g == gen => !eof_at(start_pos),
                Some(_) => false,
            };
            if update {
                if !entries.contains_key(&num) {
                    order.push(num);
                }
                entries.insert(num, (gen, pos as u64));
            }
            let content_len = match regex_search(b, start_pos, &endobj_alts) {
                Some((ms, me, k)) => {
                    let mut l = (me + 1) - pos;
                    if k != 0 {
                        l -= (me - ms) + 1;
                    }
                    l
                }
                None => n - pos,
            };
            let content_end = (pos + content_len).min(n);
            let content = &b[pos..content_end];
            let xo = skip_until(content, 0, b"/XRef");
            if xo < content_len && content.get(xo + 5).map(|&c| c < 64).unwrap_or(false) {
                xref_stms.push(pos as u64);
            }
            pos += content_len.max(1);
        } else if token.starts_with(b"trailer") && ws_at(token, 7) {
            trailers.push(pos as u64);
            let start_pos = pos + token.len();
            let content_len = match regex_search(b, start_pos, &startxref_alts) {
                Some((ms, me, k)) => {
                    let mut l = (me + 1) - pos;
                    if k != 0 {
                        l -= (me - ms) + 1;
                    }
                    l
                }
                None => n - pos,
            };
            pos += content_len.max(1);
        } else {
            pos += token.len() + 1;
        }
    }
    let objs = order
        .iter()
        .map(|k| (*k, entries[k].0, entries[k].1))
        .collect();
    (trailers, objs, xref_stms)
}
