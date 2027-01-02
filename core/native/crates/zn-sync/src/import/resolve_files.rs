//! Attachment file resolution shared by importers (`core/src/import/resolve-files.ts`).

use std::collections::{HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use zn_db::files::storage::{join_rel, path_basename, path_dirname, path_extname};
use zn_base::util::platform_dirs::join_path;

// ---------------------------------------------------------------- pure MD5 (RFC 1321)

/// Incremental RFC 1321 MD5 hasher for streaming files without buffering them in memory.
pub struct Md5 {
    state: [u32; 4],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Md5 {
    fn default() -> Self {
        Self::new()
    }
}

impl Md5 {
    pub fn new() -> Self {
        Self {
            state: [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    #[inline]
    fn compress_block(state: &mut [u32; 4], block: &[u8]) {
        const S: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20,
            5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
            6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];
        const K: [u32; 64] = [
            0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
            0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
            0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
            0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
            0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
            0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
            0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
            0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
            0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
            0xeb86d391,
        ];

        let mut m = [0u32; 16];
        for (slot, word) in m.iter_mut().zip(block.chunks_exact(4)) {
            *slot = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (state[0], state[1], state[2], state[3]);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
    }

    pub fn update(&mut self, mut input: &[u8]) {
        self.total_len = self.total_len.wrapping_add(input.len() as u64);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if input.len() < need {
                self.buf[self.buf_len..self.buf_len + input.len()].copy_from_slice(input);
                self.buf_len += input.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&input[..need]);
            Self::compress_block(&mut self.state, &self.buf);
            self.buf_len = 0;
            input = &input[need..];
        }
        let mut chunks = input.chunks_exact(64);
        for chunk in &mut chunks {
            Self::compress_block(&mut self.state, chunk);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    pub fn finish(mut self) -> String {
        let mut tail = [0u8; 128];
        tail[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
        tail[self.buf_len] = 0x80;
        let tail_len = if self.buf_len < 56 { 64 } else { 128 };
        let bit_len = self.total_len.wrapping_mul(8);
        tail[tail_len - 8..tail_len].copy_from_slice(&bit_len.to_le_bytes());
        for block in tail[..tail_len].chunks_exact(64) {
            Self::compress_block(&mut self.state, block);
        }

        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(32);
        for w in self.state {
            for b in w.to_le_bytes() {
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
        out
    }
}

pub fn md5_bytes(input: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(input);
    hasher.finish()
}

/// Streams `reader` through MD5 in 64 KiB chunks, returning `(lowercase_hex, bytes_read)`.
pub fn md5_reader(reader: &mut dyn std::io::Read) -> std::io::Result<(String, u64)> {
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; 65_536];
    let mut total = 0u64;
    loop {
        let n = std::io::Read::read(reader, &mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((hasher.finish(), total))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MatchHow {
    Canonical,
    StorageDir,
    Exact,
    Normalized,
    Title,
    Md5,
}

impl MatchHow {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Canonical => "canonical",
            Self::StorageDir => "storage-dir",
            Self::Exact => "exact",
            Self::Normalized => "normalized",
            Self::Title => "title",
            Self::Md5 => "md5",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FileSpec {
    pub key: String,
    pub filename: Option<String>,
    pub md5: Option<String>,
    pub parent_title: Option<String>,
    pub parent_author: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMatch {
    pub path: String,
    pub how: MatchHow,
}

#[derive(Debug, Clone)]
pub struct IndexedFile {
    pub path: String,
    pub norm: String,
}

#[derive(Debug, Clone, Default)]
pub struct FileIndex {
    pub by_name: HashMap<String, Vec<String>>,
    pub by_norm: HashMap<String, Vec<String>>,
    pub files: Vec<IndexedFile>,
}

#[cfg(not(target_arch = "wasm32"))]
const IGNORED_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "$recycle.bin",
    "system volume information",
];

fn strip_short_ext(s: &str) -> &str {
    if let Some(dot) = s.rfind('.') {
        let ext = &s[dot + 1..];
        if (1..=5).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return &s[..dot];
        }
    }
    s
}

pub fn norm_name(name: &str) -> String {
    let base = path_basename(name).to_lowercase();
    let stem = strip_short_ext(&base);
    stem.nfkd()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

pub fn new_file_index() -> FileIndex {
    FileIndex::default()
}

pub fn add_to_index(idx: &mut FileIndex, path: &str) {
    let name = path_basename(path);
    let lk = name.to_lowercase();
    let norm = norm_name(name);
    idx.by_name.entry(lk).or_default().push(path.to_owned());
    idx.by_norm
        .entry(norm.clone())
        .or_default()
        .push(path.to_owned());
    idx.files.push(IndexedFile {
        path: path.to_owned(),
        norm,
    });
}

#[cfg(not(target_arch = "wasm32"))]
pub fn build_file_index(
    roots: &[String],
    extensions: Option<&[&str]>,
    max_depth: Option<usize>,
) -> FileIndex {
    let exts: HashSet<String> = extensions
        .unwrap_or(&[".pdf", ".epub"])
        .iter()
        .map(|e| e.to_ascii_lowercase())
        .collect();
    let max_depth = max_depth.unwrap_or(12);
    let mut idx = new_file_index();
    let mut seen = HashSet::new();

    fn walk(
        dir: &str,
        depth: usize,
        max_depth: usize,
        exts: &HashSet<String>,
        seen: &mut HashSet<String>,
        idx: &mut FileIndex,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let p = format!("{dir}/{name}");
            if ft.is_dir() {
                if depth < max_depth && !IGNORED_DIRS.contains(&name.to_lowercase().as_str()) {
                    walk(&p, depth + 1, max_depth, exts, seen, idx);
                }
            } else if exts.contains(&path_extname(&name).to_ascii_lowercase()) {
                let k = p.to_lowercase();
                if seen.insert(k) {
                    add_to_index(idx, &p);
                }
            }
        }
    }

    for r in roots {
        if Path::new(r).exists() {
            let clean = r.replace('\\', "/").trim_end_matches('/').to_owned();
            walk(&clean, 0, max_depth, &exts, &mut seen, &mut idx);
        }
    }
    idx
}

#[cfg(not(target_arch = "wasm32"))]
pub fn default_search_roots(
    zotero_dir: Option<&str>,
    base_attachment_path: Option<&str>,
    home: Option<&str>,
) -> Vec<String> {
    let home_val = home.map(str::to_owned).unwrap_or_else(|| {
        std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_default()
    });
    let mut candidates = Vec::new();
    if let Some(b) = base_attachment_path.filter(|s| !s.is_empty()) {
        candidates.push(b.to_owned());
    }
    if let Some(zd) = zotero_dir.filter(|s| !s.is_empty()) {
        candidates.push(join_path(zd, &["storage"]));
    }
    if !home_val.is_empty() {
        candidates.push(join_path(&home_val, &["OneDrive", "Documents"]));
        candidates.push(join_path(&home_val, &["Documents"]));
        candidates.push(join_path(&home_val, &["Downloads"]));
    }
    let roots: Vec<String> = candidates
        .into_iter()
        .filter(|r| Path::new(r).exists())
        .collect();
    let norm = |p: &str| {
        zn_db::files::storage::normalize_slash_resolved(p, None)
            .to_lowercase()
            .trim_end_matches('/')
            .to_owned()
    };
    let normed: Vec<String> = roots.iter().map(|r| norm(r)).collect();
    roots
        .into_iter()
        .enumerate()
        .filter(|(i, _)| {
            let ri = &normed[*i];
            !normed.iter().enumerate().any(|(j, rj)| {
                j != *i && (if ri == rj { j < *i } else { ri.starts_with(&format!("{rj}/")) })
            })
        })
        .map(|(_, r)| r)
        .collect()
}

pub fn zotero_raw_path_filename(raw_path: Option<&str>) -> Option<String> {
    let raw = raw_path.filter(|s| !s.is_empty())?;
    if let Some(rest) = raw.strip_prefix("storage:") {
        return Some(rest.to_owned());
    }
    if let Some(rest) = raw.strip_prefix("attachments:") {
        return Some(path_basename(&rest.replace('\\', "/")).to_owned());
    }
    Some(path_basename(&raw.replace('\\', "/")).to_owned())
}

#[inline]
fn is_safe_storage_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[inline]
fn is_safe_storage_subpath(rel: &str) -> bool {
    let bytes = rel.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut seg_start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\\' | b'\0' | b':' => return false,
            b'/' => {
                let seg = &bytes[seg_start..i];
                if seg.is_empty() || seg == b"." || seg == b".." {
                    return false;
                }
                seg_start = i + 1;
            }
            _ => {}
        }
    }
    let tail = &bytes[seg_start..];
    !tail.is_empty() && tail != b"." && tail != b".."
}

pub fn canonical_path(
    raw_path: Option<&str>,
    key: &str,
    storage_dir: &str,
    base_attach: Option<&str>,
) -> Option<String> {
    let raw = raw_path.filter(|s| !s.is_empty())?;
    if let Some(rest) = raw.strip_prefix("storage:") {
        if !is_safe_storage_key(key) || !is_safe_storage_subpath(rest) {
            return None;
        }
        let joined = join_path(storage_dir, &[key, rest]);
        if !storage_dir.is_empty() {
            let norm_storage = storage_dir.trim_end_matches(['/', '\\']);
            if !joined.starts_with(norm_storage) {
                return None;
            }
            let next = joined.as_bytes().get(norm_storage.len()).copied();
            if !norm_storage.is_empty() && !matches!(next, Some(b'/' | b'\\')) {
                return None;
            }
        }
        return Some(joined);
    }
    if let Some(rest) = raw.strip_prefix("attachments:") {
        return base_attach
            .filter(|b| !b.is_empty())
            .map(|b| join_rel(b, &rest.replace('\\', "/")));
    }
    Some(raw.to_owned())
}

pub fn resolve_in_storage_dir_with(
    storage_dir: &str,
    key: &str,
    filename: Option<&str>,
    list_dir: &dyn Fn(&str) -> Option<Vec<String>>,
) -> Option<String> {
    let dir = join_path(storage_dir, &[key]);
    let names: Vec<String> = list_dir(&dir)?
        .into_iter()
        .filter(|n| !n.starts_with('.'))
        .collect();
    let filename = filename?;
    if let Some(ci) = names
        .iter()
        .find(|n| n.to_lowercase() == filename.to_lowercase())
    {
        return Some(join_path(&dir, &[ci]));
    }
    let ext = path_extname(filename).to_lowercase();
    let same: Vec<&String> = names
        .iter()
        .filter(|n| path_extname(n).to_lowercase() == ext)
        .collect();
    if same.len() == 1 {
        return Some(join_path(&dir, &[same[0]]));
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
pub fn resolve_in_storage_dir(
    storage_dir: &str,
    key: &str,
    filename: Option<&str>,
) -> Option<String> {
    resolve_in_storage_dir_with(storage_dir, key, filename, &|d| {
        std::fs::read_dir(d).ok().map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn md5_file(path: &str) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    md5_reader(&mut file).ok().map(|(hex, _)| hex)
}

fn path_rank(path: &str) -> u8 {
    let p = path.replace('\\', "/").to_lowercase();
    if p.contains("/zotero/storage/") {
        0
    } else if p.contains("/zotero library/") {
        1
    } else if p.contains("/mendeley desktop/") {
        3
    } else {
        2
    }
}

fn extract_first_surname(parent_author: &str) -> String {
    let lower = parent_author.to_lowercase();
    let mut split_at = parent_author.len();
    for needle in [" and ", " et al"] {
        if let Some(idx) = lower.find(needle) {
            split_at = split_at.min(idx);
        }
    }
    parent_author[..split_at].trim().to_lowercase()
}

fn pick_one(
    cands: &[String],
    spec: &FileSpec,
    file_size: &dyn Fn(&str) -> Option<u64>,
    file_md5: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let mut uniq = Vec::new();
    let mut seen = HashSet::new();
    for c in cands {
        if seen.insert(c.clone()) {
            uniq.push(c.clone());
        }
    }
    if uniq.len() == 1 {
        return Some(uniq.into_iter().next().unwrap());
    }
    if uniq.is_empty() {
        return None;
    }

    if let Some(pa) = spec.parent_author.as_deref() {
        let surname = extract_first_surname(pa);
        if surname.chars().count() >= 3 {
            let hit: Vec<&String> = uniq
                .iter()
                .filter(|c| path_dirname(c).to_lowercase().contains(&surname))
                .collect();
            if hit.len() == 1 {
                return Some(hit[0].clone());
            }
        }
    }

    let mut sizes = HashSet::new();
    for c in &uniq {
        let Some(sz) = file_size(c) else {
            return None;
        };
        sizes.insert(sz);
    }
    if sizes.len() == 1 {
        let mut hashes = HashSet::new();
        for c in &uniq {
            let Some(h) = file_md5(c) else {
                return None;
            };
            hashes.insert(h);
        }
        if hashes.len() == 1 {
            uniq.sort_by_key(|p| path_rank(p));
            return Some(uniq.into_iter().next().unwrap());
        }
    }
    None
}

/// Title part of `"Smith et al. - 2020 - The title.pdf"` or `"Smith-The title.pdf"`, normalised.
pub fn file_title_norm(path: &str) -> String {
    let base = path_basename(path);
    let stem = strip_short_ext(base);

    // Match /^.*? - (?:\d{4}|n\.d\.) - ([\s\S]*)$/
    if let Some(first_sep) = stem.find(" - ") {
        let after_first = &stem[first_sep + 3..];
        if let Some(second_sep) = after_first.find(" - ") {
            let mid = &after_first[..second_sep];
            let is_year_or_nd =
                (mid.len() == 4 && mid.bytes().all(|b| b.is_ascii_digit())) || mid == "n.d.";
            if is_year_or_nd {
                let rest = &after_first[second_sep + 3..];
                return norm_name(&format!("{rest}.x"));
            }
        }
    }

    // Match /^[^-]+-([\s\S]*)$/
    if let Some(dash) = stem.find('-') {
        let rest = &stem[dash + 1..];
        return norm_name(&format!("{rest}.x"));
    }

    norm_name(&format!("{stem}.x"))
}

fn title_candidates(idx: &FileIndex, title: &str, ext: &str) -> Vec<String> {
    let t = norm_name(&format!("{title}.x"));
    if t.len() < 25 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for f in &idx.files {
        if path_extname(&f.path).to_lowercase() != ext {
            continue;
        }
        let ft = file_title_norm(&f.path);
        if ft.len() < 25 {
            continue;
        }
        if t.starts_with(&ft) || (ft.starts_with(&t) && ft.len() <= t.len() + 12) {
            out.push(f.path.clone());
        }
    }
    out
}

pub fn find_file_with(
    spec: &FileSpec,
    idx: &FileIndex,
    fuzzy: bool,
    verify_md5: bool,
    file_size: &dyn Fn(&str) -> Option<u64>,
    file_md5: &dyn Fn(&str) -> Option<String>,
) -> Option<FileMatch> {
    let filename = spec.filename.as_deref();
    let ext = filename
        .map(|f| path_extname(f).to_lowercase())
        .unwrap_or_default();

    let verify = |cands: &[String]| -> Vec<String> {
        let Some(expected_md5) = spec.md5.as_deref().filter(|m| !m.is_empty()) else {
            return cands.to_vec();
        };
        if !verify_md5 || cands.is_empty() || cands.len() > 6 {
            return cands.to_vec();
        }
        let ok: Vec<String> = cands
            .iter()
            .filter(|c| file_md5(c).as_deref() == Some(expected_md5))
            .cloned()
            .collect();
        if ok.is_empty() { cands.to_vec() } else { ok }
    };

    if let Some(fname) = filename {
        if let Some(exact) = idx.by_name.get(&fname.to_lowercase())
            && !exact.is_empty()
        {
            let verified = verify(exact);
            if let Some(c) = pick_one(&verified, spec, file_size, file_md5) {
                let how = if spec
                    .md5
                    .as_deref()
                    .is_some_and(|m| file_md5(&c).as_deref() == Some(m))
                {
                    MatchHow::Md5
                } else {
                    MatchHow::Exact
                };
                return Some(FileMatch { path: c, how });
            }
            return None;
        }
        if let Some(norm) = idx.by_norm.get(&norm_name(fname))
            && !norm.is_empty()
        {
            return pick_one(norm, spec, file_size, file_md5).map(|c| FileMatch {
                path: c,
                how: MatchHow::Normalized,
            });
        }
    }

    if fuzzy
        && let Some(title) = spec.parent_title.as_deref()
        && !ext.is_empty()
    {
        let cands = title_candidates(idx, title, &ext);
        if let Some(c) = pick_one(&cands, spec, file_size, file_md5) {
            return Some(FileMatch {
                path: c,
                how: MatchHow::Title,
            });
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
pub fn find_file(
    spec: &FileSpec,
    idx: &FileIndex,
    fuzzy: bool,
    verify_md5: bool,
) -> Option<FileMatch> {
    find_file_with(
        spec,
        idx,
        fuzzy,
        verify_md5,
        &|p| std::fs::metadata(p).ok().map(|m| m.len()),
        &md5_file,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn resolve_attachment_file_with(
    spec: &FileSpec,
    raw_path: Option<&str>,
    storage_dir: &str,
    base_attach: Option<&str>,
    fuzzy: bool,
    exists: &dyn Fn(&str) -> bool,
    list_dir: &dyn Fn(&str) -> Option<Vec<String>>,
    index: Option<&FileIndex>,
    file_size: &dyn Fn(&str) -> Option<u64>,
    file_md5: &dyn Fn(&str) -> Option<String>,
    resolve: &dyn Fn(&str) -> String,
) -> Option<FileMatch> {
    if let Some(canon) = canonical_path(raw_path, &spec.key, storage_dir, base_attach)
        && exists(&canon)
    {
        return Some(FileMatch {
            path: resolve(&canon),
            how: MatchHow::Canonical,
        });
    }
    if raw_path.is_none_or(|r| r.starts_with("storage:"))
        && let Some(in_dir) =
            resolve_in_storage_dir_with(storage_dir, &spec.key, spec.filename.as_deref(), list_dir)
    {
        return Some(FileMatch {
            path: resolve(&in_dir),
            how: MatchHow::StorageDir,
        });
    }
    let idx = index?;
    find_file_with(spec, idx, fuzzy, true, file_size, file_md5).map(|m| FileMatch {
        path: resolve(&m.path),
        how: m.how,
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn resolve_attachment_file(
    spec: &FileSpec,
    raw_path: Option<&str>,
    storage_dir: &str,
    base_attach: Option<&str>,
    fuzzy: bool,
    index: Option<&FileIndex>,
) -> Option<FileMatch> {
    resolve_attachment_file_with(
        spec,
        raw_path,
        storage_dir,
        base_attach,
        fuzzy,
        &|p| Path::new(p).exists(),
        &|d| {
            std::fs::read_dir(d).ok().map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
        },
        index,
        &|p| std::fs::metadata(p).ok().map(|m| m.len()),
        &md5_file,
        &zn_db::files::storage::resolve_path_native,
    )
}

/// Native resolver shared by the importers and the relink pass. It tries the canonical Zotero location first and builds
/// the fallback file index only on the first miss (directory listings only, so cloud-only placeholders are never hydrated).
#[cfg(not(target_arch = "wasm32"))]
pub struct NativeFileResolver {
    storage_dir: String,
    base_attach: Option<String>,
    fuzzy: bool,
    /// Fallback search roots. `None` disables the fallback search.
    roots: Option<Vec<String>>,
    index: Option<FileIndex>,
}

#[cfg(not(target_arch = "wasm32"))]
impl NativeFileResolver {
    pub fn new(
        storage_dir: &str,
        base_attach: Option<&str>,
        fuzzy: bool,
        roots: Option<Vec<String>>,
    ) -> Self {
        Self {
            storage_dir: storage_dir.to_owned(),
            base_attach: base_attach.map(str::to_owned),
            fuzzy,
            roots,
            index: None,
        }
    }

    /// `on_index` runs once, right before the fallback index is built.
    pub fn resolve(
        &mut self,
        spec: &FileSpec,
        raw_path: Option<&str>,
        on_index: &dyn Fn(),
    ) -> Option<FileMatch> {
        if let Some(m) = resolve_attachment_file(
            spec,
            raw_path,
            &self.storage_dir,
            self.base_attach.as_deref(),
            self.fuzzy,
            None,
        ) {
            return Some(m);
        }
        let roots = self.roots.as_ref()?;
        if self.index.is_none() {
            on_index();
            self.index = Some(build_file_index(roots, None, None));
        }
        resolve_attachment_file(
            spec,
            raw_path,
            &self.storage_dir,
            self.base_attach.as_deref(),
            self.fuzzy,
            self.index.as_ref(),
        )
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let id = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("zn-resolve-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn put(p: &Path, body: &[u8]) {
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn md5_known_vector() {
        assert_eq!(md5_bytes(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_bytes(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_bytes(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_bytes(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            md5_bytes(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
        // 62 bytes: exercises the 2-block tail padding path (rem.len() >= 56).
        assert_eq!(
            md5_bytes(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"),
            "d174ab98d277d9f5a5611c2c9f419d9f"
        );
        // 80 bytes: exercises full 64-byte chunk streaming + single-block tail padding.
        assert_eq!(
            md5_bytes(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }

    #[test]
    fn md5_streaming_matches_single_shot_across_chunk_boundaries() {
        let data: Vec<u8> = (0..131_200u32)
            .map(|i| (i.wrapping_mul(31) & 0xff) as u8)
            .collect();
        let expected = md5_bytes(&data);
        for chunk_size in [1, 7, 55, 56, 63, 64, 65, 128, 4096] {
            let mut hasher = Md5::new();
            for chunk in data.chunks(chunk_size) {
                hasher.update(chunk);
            }
            assert_eq!(hasher.finish(), expected, "chunk_size={chunk_size}");
        }
        let mut cursor = std::io::Cursor::new(&data);
        let (streamed, len) = md5_reader(&mut cursor).unwrap();
        assert_eq!(streamed, expected);
        assert_eq!(len, data.len() as u64);
    }

    #[test]
    fn name_helpers() {
        assert_eq!(norm_name("Foo, Bar - 2020 (x).PDF"), "foobar2020x");
        assert_eq!(
            zotero_raw_path_filename(Some("storage:a.pdf")).as_deref(),
            Some("a.pdf")
        );
        assert_eq!(
            zotero_raw_path_filename(Some("attachments:dir\\sub/a.pdf")).as_deref(),
            Some("a.pdf")
        );
        assert_eq!(
            zotero_raw_path_filename(Some("C:\\x\\y\\a.pdf")).as_deref(),
            Some("a.pdf")
        );
        assert_eq!(zotero_raw_path_filename(None), None);
        assert_eq!(
            file_title_norm("Smith et al. - 2021 - A study.pdf"),
            "astudy"
        );
        assert_eq!(
            file_title_norm("Wu-Trends in the Incidence.pdf"),
            "trendsintheincidence"
        );
    }

    #[test]
    fn resolve_and_fuzzy_matching() {
        let tmp = TempDir::new();
        let storage = tmp.0.join("Zotero").join("storage");
        let base = tmp.0.join("Library");
        let other = tmp.0.join("Mendeley");

        put(&storage.join("AAAAAAAA").join("canon.pdf"), b"%PDF-1.4");
        put(&storage.join("BBBBBBBB").join("renamed-on-disk.pdf"), b"%PDF-1.4");
        put(
            &storage.join("ZZZZZZZZ").join("Moved - 2020 - Orphan folder file.pdf"),
            b"%PDF-1.4",
        );
        put(
            &base
                .join("Sub")
                .join("Smith et al. - 2021 - A study of surgical outcomes in elderly patients.pdf"),
            b"%PDF-1.4",
        );
        put(
            &other.join("Kleeff et al").join("BJC").join("kleeff2016.pdf"),
            b"%PDF-kleeff",
        );
        put(
            &other.join("Falconi et al").join("RPM").join("kleeff2016.pdf"),
            b"%PDF-falconi-different",
        );
        put(
            &other
                .join("Zhang et al")
                .join("J")
                .join("Zhang et al. - 2020 - Primary tumor location affects recurrence-free survival for patients.pdf"),
            b"%PDF-1.4",
        );
        put(
            &other
                .join("Papers")
                .join("Wu-Trends in the Incidence Treatment and Outcomes of Pa.pdf"),
            b"%PDF-1.4",
        );

        let idx = build_file_index(
            &[
                base.to_string_lossy().into_owned(),
                storage.to_string_lossy().into_owned(),
                other.to_string_lossy().into_owned(),
            ],
            None,
            None,
        );
        let storage_s = storage.to_string_lossy().into_owned();
        let base_s = base.to_string_lossy().into_owned();

        let m1 = resolve_attachment_file(
            &FileSpec {
                key: "AAAAAAAA".into(),
                filename: Some("canon.pdf".into()),
                ..Default::default()
            },
            Some("storage:canon.pdf"),
            &storage_s,
            Some(&base_s),
            true,
            Some(&idx),
        )
        .unwrap();
        assert_eq!(m1.how, MatchHow::Canonical);

        let m2 = resolve_attachment_file(
            &FileSpec {
                key: "BBBBBBBB".into(),
                filename: Some("original-name.pdf".into()),
                ..Default::default()
            },
            Some("storage:original-name.pdf"),
            &storage_s,
            Some(&base_s),
            true,
            Some(&idx),
        )
        .unwrap();
        assert_eq!(m2.how, MatchHow::StorageDir);
        assert!(m2.path.replace('\\', "/").contains("BBBBBBBB/renamed-on-disk.pdf"));

        let m3 = resolve_attachment_file(
            &FileSpec {
                key: "NOFOLDER".into(),
                filename: Some("moved - 2020 - orphan folder file.PDF".into()),
                ..Default::default()
            },
            Some("storage:moved - 2020 - orphan folder file.PDF"),
            &storage_s,
            Some(&base_s),
            true,
            Some(&idx),
        )
        .unwrap();
        assert_eq!(m3.how, MatchHow::Exact);
        assert!(m3.path.contains("ZZZZZZZZ"));

        let m_kleeff = find_file(
            &FileSpec {
                key: "K1".into(),
                filename: Some("kleeff2016.pdf".into()),
                parent_author: Some("Kleeff et al.".into()),
                ..Default::default()
            },
            &idx,
            true,
            true,
        )
        .unwrap();
        assert!(m_kleeff.path.contains("Kleeff et al"));

        assert!(
            find_file(
                &FileSpec {
                    key: "K2".into(),
                    filename: Some("kleeff2016.pdf".into()),
                    ..Default::default()
                },
                &idx,
                true,
                true
            )
            .is_none()
        );

        let m_title = find_file(
            &FileSpec {
                key: "T1".into(),
                filename: Some("gone.pdf".into()),
                parent_title: Some(
                    "Primary tumor location affects recurrence-free survival for patients".into(),
                ),
                ..Default::default()
            },
            &idx,
            true,
            true,
        )
        .unwrap();
        assert_eq!(m_title.how, MatchHow::Title);
        assert!(m_title.path.contains("Zhang et al"));

        let m_trunc = find_file(
            &FileSpec {
                key: "T2".into(),
                filename: Some("gone.pdf".into()),
                parent_title: Some(
                    "Trends in the Incidence, Treatment and Outcomes of Patients with Intrahepatic Cholangiocarcinoma"
                        .into(),
                ),
                ..Default::default()
            },
            &idx,
            true,
            true,
        )
        .unwrap();
        assert!(m_trunc.path.contains("Wu-Trends"));

        assert!(
            find_file(
                &FileSpec {
                    key: "T3".into(),
                    filename: Some("gone.pdf".into()),
                    parent_title: Some("Machine perfusion in liver transplantation".into()),
                    ..Default::default()
                },
                &idx,
                true,
                true
            )
            .is_none()
        );

        assert!(
            find_file(
                &FileSpec {
                    key: "T1".into(),
                    filename: Some("gone.pdf".into()),
                    parent_title: Some(
                        "Primary tumor location affects recurrence-free survival for patients".into(),
                    ),
                    ..Default::default()
                },
                &idx,
                false,
                true
            )
            .is_none()
        );
    }

    #[test]
    fn canonical_path_rejects_traversal_and_bad_keys() {
        let storage = "/tmp/zinc/storage";

        // Valid flat and nested relative storage paths stay inside storage/<key>.
        let ok = canonical_path(Some("storage:paper.pdf"), "ABCD1234", storage, None)
            .expect("valid storage:paper.pdf must resolve");
        assert!(ok.replace('\\', "/").ends_with("/tmp/zinc/storage/ABCD1234/paper.pdf"));

        let ok_trailing = canonical_path(Some("storage:paper.pdf"), "key_1-a", "/tmp/zinc/storage/", None)
            .expect("trailing slash on storage_dir must resolve");
        assert!(ok_trailing.replace('\\', "/").ends_with("/tmp/zinc/storage/key_1-a/paper.pdf"));

        let ok_nested = canonical_path(Some("storage:sub/index.html"), "ABCD1234", storage, None)
            .expect("valid nested relative snapshot path must resolve");
        assert!(ok_nested.replace('\\', "/").ends_with("/tmp/zinc/storage/ABCD1234/sub/index.html"));

        let ok_double_dot_in_name = canonical_path(Some("storage:a..b.pdf"), "ABCD1234", storage, None)
            .expect("filename containing '..' substring (not a segment) is valid");
        assert!(ok_double_dot_in_name.replace('\\', "/").ends_with("/tmp/zinc/storage/ABCD1234/a..b.pdf"));

        // Traversal, absolute, UNC, drive-letter, ADS, backslash, and NUL paths must be rejected.
        for bad_rest in [
            "../evil.pdf",
            "..\\evil.pdf",
            "/etc/passwd",
            r"C:\Windows\win.ini",
            "C:/Windows/win.ini",
            "C:evil.pdf",
            r"\\server\share\a.pdf",
            r"foo\..\bar.pdf",
            "sub/../evil.pdf",
            "./evil.pdf",
            "sub/./evil.pdf",
            ".",
            "..",
            "",
            "sub/",
            "a//b.pdf",
            "evil\0.pdf",
            "paper.pdf:stream",
        ] {
            let raw = format!("storage:{bad_rest}");
            assert_eq!(
                canonical_path(Some(&raw), "ABCD1234", storage, None),
                None,
                "expected canonical_path to reject {raw:?}"
            );
        }

        // Unsafe item keys must be rejected.
        for bad_key in ["../X", "..", ".", "A/B", r"A\B", "A:B", "A\0B", "", "AB CD"] {
            assert_eq!(
                canonical_path(Some("storage:paper.pdf"), bad_key, storage, None),
                None,
                "expected canonical_path to reject key {bad_key:?}"
            );
        }
    }

    include!("resolve_files_parity_tests.rs");
}
