//! Mendeley Desktop SQLite discovery, decryption, and import (`core/src/import/mendeley.ts`).

use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_base::error::{CoreError, CoreResult};
use zn_base::schema::has_field;
use zn_base::traits::{FsBackend, SqlBackend, SqlRow, SqlValue};
use zn_base::util::platform_dirs::join_path;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::platform_dirs::{DirInput, mendeley_data_dirs};
use zn_base::util::venue::venue_of;
use zn_db::files::storage::{
    FilesConfig, StorageView, generate_key, guess_content_type, now_iso_utc, path_basename,
    safe_filename, secs_to_iso_utc, storage_target_for_with, stored_form_for_new_link,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::files::storage::{own_storage_dir, storage_view};

// ---------------------------------------------------------------- pure AES-256-OFB (FIPS 197)

const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const RCON: [u8; 8] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80];

fn aes256_expand_key(key: &[u8; 32]) -> [[u8; 16]; 15] {
    let mut w = [[0u8; 4]; 60];
    for i in 0..8 {
        w[i] = [key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]];
    }
    for i in 8..60 {
        let mut temp = w[i - 1];
        if i % 8 == 0 {
            temp = [
                SBOX[temp[1] as usize] ^ RCON[(i / 8) - 1],
                SBOX[temp[2] as usize],
                SBOX[temp[3] as usize],
                SBOX[temp[0] as usize],
            ];
        } else if i % 8 == 4 {
            temp = [
                SBOX[temp[0] as usize],
                SBOX[temp[1] as usize],
                SBOX[temp[2] as usize],
                SBOX[temp[3] as usize],
            ];
        }
        for j in 0..4 {
            w[i][j] = w[i - 8][j] ^ temp[j];
        }
    }
    let mut rk = [[0u8; 16]; 15];
    for r in 0..15 {
        for c in 0..4 {
            rk[r][c * 4..c * 4 + 4].copy_from_slice(&w[r * 4 + c]);
        }
    }
    rk
}

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ (if (x & 0x80) != 0 { 0x1b } else { 0 })
}

fn aes256_encrypt_block(rk: &[[u8; 16]; 15], input: &[u8; 16]) -> [u8; 16] {
    let mut s = *input;
    for i in 0..16 {
        s[i] ^= rk[0][i];
    }
    for round in 1..=14 {
        for b in &mut s {
            *b = SBOX[*b as usize];
        }
        // ShiftRows (column-major layout)
        let t1 = s[1];
        s[1] = s[5];
        s[5] = s[9];
        s[9] = s[13];
        s[13] = t1;

        s.swap(2, 10);
        s.swap(6, 14);

        let t3 = s[15];
        s[15] = s[11];
        s[11] = s[7];
        s[7] = s[3];
        s[3] = t3;

        if round < 14 {
            for col in 0..4 {
                let i = col * 4;
                let a = s[i];
                let b = s[i + 1];
                let c = s[i + 2];
                let d = s[i + 3];
                let t = a ^ b ^ c ^ d;
                s[i] ^= t ^ xtime(a ^ b);
                s[i + 1] ^= t ^ xtime(b ^ c);
                s[i + 2] ^= t ^ xtime(c ^ d);
                s[i + 3] ^= t ^ xtime(d ^ a);
            }
        }
        for i in 0..16 {
            s[i] ^= rk[round][i];
        }
    }
    s
}

// ---------------------------------------------------------------- discovery & decryption

// Node's Buffer.from(hex, "hex") ignores the trailing odd nibble of the 65-char constant in mendeley.ts, yielding 32 bytes.
const OBFUSCATED_KEY: &str = "e5431aeb503dcf0ab92d3e936c0bbb40fc7e0a9448699a77dacd9cb6276d288b";
const RESERVED_SIZE: usize = 12;

fn decode_hex(hex: &str) -> CoreResult<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return Err(CoreError::InvalidInput("odd hex length".to_owned()));
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().chunks_exact(2) {
        let s = std::str::from_utf8(pair)
            .map_err(|_| CoreError::InvalidInput("invalid hex".to_owned()))?;
        let b = u8::from_str_radix(s, 16)
            .map_err(|_| CoreError::InvalidInput("invalid hex".to_owned()))?;
        out.push(b);
    }
    Ok(out)
}

fn base_key() -> [u8; 32] {
    let obf = decode_hex(OBFUSCATED_KEY).expect("valid constant hex");
    let mut key = [0u8; 32];
    for i in 0..32 {
        let byte = obf[i] ^ 0x62;
        key[i] = (byte << 4) | (byte >> 4);
    }
    key
}

fn uuid_bytes(uuid: &str) -> CoreResult<[u8; 16]> {
    let parts: Vec<&str> = uuid.split('-').collect();
    if parts.len() != 5
        || parts[0].len() != 8
        || parts[1].len() != 4
        || parts[2].len() != 4
        || parts[3].len() != 4
        || parts[4].len() != 12
        || !parts
            .iter()
            .all(|p| p.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(CoreError::InvalidInput(format!(
            "invalid Mendeley profile UUID: {uuid}"
        )));
    }
    let mut out = [0u8; 16];
    let mut p0 = decode_hex(parts[0])?;
    p0.reverse();
    let mut p1 = decode_hex(parts[1])?;
    p1.reverse();
    let mut p2 = decode_hex(parts[2])?;
    p2.reverse();
    let p3 = decode_hex(parts[3])?;
    let p4 = decode_hex(parts[4])?;
    out[0..4].copy_from_slice(&p0);
    out[4..6].copy_from_slice(&p1);
    out[6..8].copy_from_slice(&p2);
    out[8..10].copy_from_slice(&p3);
    out[10..16].copy_from_slice(&p4);
    Ok(out)
}

/// The database key: the base key XOR-folded with the profile UUID.
pub fn library_key(profile_uuid: &str) -> CoreResult<[u8; 32]> {
    let mut key = base_key();
    let uuid = uuid_bytes(profile_uuid)?;
    for i in 0..16 {
        key[i] ^= uuid[i];
        key[31 - i] ^= uuid[i];
    }
    Ok(key)
}

fn decrypt_page(rk: &[[u8; 16]; 15], page_number: u32, page: &mut [u8]) {
    let encrypted_size = page.len() - RESERVED_SIZE;
    let mut iv = [0u8; 16];
    iv[0..4].copy_from_slice(&page_number.to_le_bytes());
    iv[4..16].copy_from_slice(&page[encrypted_size..encrypted_size + 12]);
    let clear_header = if page_number == 1 {
        Some(page[16..24].to_vec())
    } else {
        None
    };

    let mut feedback = iv;
    let mut off = 0;
    while off < encrypted_size {
        feedback = aes256_encrypt_block(rk, &feedback);
        let take = (encrypted_size - off).min(16);
        for i in 0..take {
            page[off + i] ^= feedback[i];
        }
        off += take;
    }
    if let Some(ch) = clear_header {
        page[16..24].copy_from_slice(&ch);
    }
}

pub fn is_encrypted_mendeley_header(header: &[u8]) -> bool {
    if header.len() < 24 {
        return false;
    }
    if &header[0..16] == b"SQLite format 3\0" {
        return false;
    }
    let raw_ps = u16::from_be_bytes([header[16], header[17]]) as usize;
    let page_size = if raw_ps == 1 { 65536 } else { raw_ps };
    header[20] == 12 && (512..=65536).contains(&page_size) && (page_size & (page_size - 1)) == 0
}

#[cfg(not(target_arch = "wasm32"))]
pub fn is_encrypted_mendeley_db(path: &str) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 24];
    if f.read_exact(&mut header).is_err() {
        return false;
    }
    is_encrypted_mendeley_header(&header)
}

fn profile_uuid_of(path: &str) -> Option<String> {
    let name = path_basename(path);
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix("@www.mendeley.com.sqlite")?;
    if stem.len() == 36 && uuid_bytes(stem).is_ok() {
        Some(name[..36].to_owned())
    } else {
        None
    }
}

/// Pure-Rust in-memory decryption of an encrypted Mendeley SQLite database.
pub fn decrypt_mendeley_bytes(data: &mut [u8], original_name: &str) -> CoreResult<()> {
    if data.len() < 24 {
        return Err(CoreError::InvalidInput(
            "unsupported Mendeley database encryption".to_owned(),
        ));
    }
    let raw_ps = u16::from_be_bytes([data[16], data[17]]) as usize;
    let page_size = if raw_ps == 1 { 65536 } else { raw_ps };
    if data[20] as usize != RESERVED_SIZE
        || page_size < 512
        || !data.len().is_multiple_of(page_size)
    {
        return Err(CoreError::InvalidInput(
            "unsupported Mendeley database encryption".to_owned(),
        ));
    }

    let mut candidates = Vec::new();
    if let Some(uuid) = profile_uuid_of(original_name) {
        candidates.push(library_key(&uuid)?);
    }
    candidates.push(base_key());

    let winning_rk = candidates.into_iter().find_map(|cand| {
        let rk = aes256_expand_key(&cand);
        let mut first = data[..page_size].to_vec();
        decrypt_page(&rk, 1, &mut first);
        if &first[0..16] == b"SQLite format 3\0" {
            Some(rk)
        } else {
            None
        }
    });

    let Some(rk) = winning_rk else {
        return Err(CoreError::InvalidInput(
            "cannot derive the Mendeley database key".to_owned(),
        ));
    };
    let page_count = data.len() / page_size;
    for page_idx in 0..page_count {
        let start = page_idx * page_size;
        let end = start + page_size;
        decrypt_page(&rk, (page_idx + 1) as u32, &mut data[start..end]);
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn decrypt_mendeley_db(
    source: &str,
    target: &str,
    original_name: Option<&str>,
) -> CoreResult<()> {
    let mut data = std::fs::read(source).map_err(|e| CoreError::Io(e.to_string()))?;
    decrypt_mendeley_bytes(&mut data, original_name.unwrap_or(source))?;
    std::fs::write(target, &data).map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MendeleyDatabase {
    pub path: String,
    pub account: String,
    pub size_bytes: u64,
    pub modified: String,
    pub encrypted: bool,
    pub in_use: bool,
}

#[cfg(not(target_arch = "wasm32"))]
pub fn discover_mendeley_databases_in(dirs: &[String]) -> Vec<MendeleyDatabase> {
    let mut out = Vec::new();
    for dir in dirs {
        if !Path::new(dir).exists() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.to_ascii_lowercase().ends_with(".sqlite") {
                continue;
            }
            let path = join_path(dir, &[&name]);
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let size_bytes = meta.len();
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| zn_db::files::storage::ms_to_iso_utc(d.as_millis() as i64))
                .unwrap_or_default();
            let account = profile_uuid_of(&name).unwrap_or_else(|| {
                let len = name.len();
                name[..len.saturating_sub(7)].to_owned()
            });
            let in_use = Path::new(&format!("{path}-shm")).exists()
                || Path::new(&format!("{path}-wal")).exists();
            out.push(MendeleyDatabase {
                encrypted: is_encrypted_mendeley_db(&path),
                path,
                account,
                size_bytes,
                modified,
                in_use,
            });
        }
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified));
    out
}

#[cfg(not(target_arch = "wasm32"))]
pub fn discover_mendeley_databases() -> Vec<MendeleyDatabase> {
    let dirs = mendeley_data_dirs(&DirInput::default());
    discover_mendeley_databases_in(&dirs)
}

// ---------------------------------------------------------------- schema mapping

fn map_item_type(t: &str) -> Option<&'static str> {
    Some(match t {
        "Bill" => "bill",
        "Book" => "book",
        "BookSection" => "bookSection",
        "Case" => "case",
        "ComputerProgram" => "computerProgram",
        "ConferenceProceedings" => "conferencePaper",
        "EncyclopediaArticle" => "encyclopediaArticle",
        "Film" => "film",
        "Generic" => "document",
        "Hearing" => "hearing",
        "JournalArticle" => "journalArticle",
        "MagazineArticle" => "magazineArticle",
        "NewspaperArticle" => "newspaperArticle",
        "Patent" => "patent",
        "Report" => "report",
        "Statute" => "statute",
        "TelevisionBroadcast" => "tvBroadcast",
        "Thesis" => "thesis",
        "WebPage" => "webpage",
        "WorkingPaper" => "report",
        _ => return None,
    })
}

fn map_creator_type(c: &str) -> &'static str {
    match c {
        "DocumentAuthor" => "author",
        "DocumentEditor" => "editor",
        "DocumentTranslator" => "translator",
        _ => "author",
    }
}

const FIELD_MAP: &[(&str, &str)] = &[
    ("publisher", "publisher"),
    ("series", "seriesTitle"),
    ("seriesNumber", "seriesNumber"),
    ("sections", "section"),
    ("pages", "pages"),
    ("publication", "publicationTitle"),
    ("publicLawNumber", "publicLawNumber"),
    ("shortTitle", "shortTitle"),
    ("volume", "volume"),
    ("userType", "type"),
    ("dateAccessed", "accessDate"),
    ("committee", "committee"),
    ("doi", "DOI"),
    ("edition", "edition"),
    ("codeSection", "section"),
    ("codeVolume", "codeVolume"),
    ("code", "code"),
    ("codeNumber", "codeNumber"),
    ("issue", "issue"),
    ("language", "language"),
    ("isbn", "ISBN"),
    ("issn", "ISSN"),
    ("medium", "medium"),
    ("legalStatus", "legalStatus"),
    ("institution", "publisher"),
    ("genre", "genre"),
    ("applicationNumber", "applicationNumber"),
    ("abstract", "abstractNote"),
    ("title", "title"),
    ("pmid", "PMID"),
    ("citationKey", "Citation Key"),
    ("arxivId", "arXiv"),
    ("country", "place"),
    ("city", "place"),
    ("session", "session"),
];

fn is_extra_field(field: &str) -> bool {
    matches!(field, "PMID" | "Citation Key" | "arXiv")
}

pub fn convert_note(note: &str) -> String {
    let s = replace_br_tags(note);
    s.replace("<m:linebreak></m:linebreak>", "<br/>")
        .replace("<m:bold>", "<b>")
        .replace("</m:bold>", "</b>")
        .replace("<m:italic>", "<i>")
        .replace("</m:italic>", "</i>")
        .replace("<m:center>", "<p style=\"text-align: center;\">")
        .replace("</m:center>", "</p>")
        .replace(
            "<m:underline>",
            "<span style=\"text-decoration: underline;\">",
        )
        .replace("</m:underline>", "</span>")
}

fn replace_br_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while let Some(rel) = input[i..].find("<br") {
        let pos = i + rel;
        let rest = &input[pos + 3..];
        let mut ws = 0;
        while ws < rest.len() && rest.as_bytes()[ws].is_ascii_whitespace() {
            ws += 1;
        }
        if rest[ws..].starts_with("/>") {
            out.push_str(&input[i..pos]);
            out.push_str("<br/>\n");
            i = pos + 3 + ws + 2;
        } else {
            out.push_str(&input[i..pos + 3]);
            i = pos + 3;
        }
    }
    out.push_str(&input[i..]);
    out
}

fn sql_val_string(v: &SqlValue) -> String {
    match v {
        SqlValue::Null => String::new(),
        SqlValue::Integer(i) => i.to_string(),
        SqlValue::Real(f) => {
            if f.fract() == 0.0 && *f >= i64::MIN as f64 && *f <= i64::MAX as f64 {
                (*f as i64).to_string()
            } else {
                f.to_string()
            }
        }
        SqlValue::Text(s) => s.clone(),
        SqlValue::Blob(b) => String::from_utf8_lossy(b).into_owned(),
    }
}

fn row_str(r: &SqlRow, col: &str) -> String {
    r.get(col).map(sql_val_string).unwrap_or_default()
}

fn row_f64(r: &SqlRow, col: &str) -> Option<f64> {
    match r.get(col)? {
        SqlValue::Real(f) if f.is_finite() => Some(*f),
        SqlValue::Integer(i) => Some(*i as f64),
        SqlValue::Text(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn is_truthy_flag(r: &SqlRow, col: &str) -> bool {
    if r.get_i64(col) == Some(1) {
        return true;
    }
    let s = row_str(r, col);
    let t = s.trim();
    t.eq_ignore_ascii_case("true") || t == "1"
}

fn normalize_mendeley_color(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return "#ffd400".to_owned();
    }
    if let Some(hex) = t.strip_prefix('#') {
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return format!("#{}", hex.to_ascii_lowercase());
        }
        if hex.len() == 8 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            // Qt/Mendeley occasionally stores #AARRGGBB; strip the leading alpha byte.
            return format!("#{}", hex[2..].to_ascii_lowercase());
        }
        if hex.len() == 3 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let b = hex.as_bytes();
            let expanded = format!(
                "#{}{}{}{}{}{}",
                b[0] as char,
                b[0] as char,
                b[1] as char,
                b[1] as char,
                b[2] as char,
                b[2] as char,
            );
            return expanded.to_ascii_lowercase();
        }
    }
    if t.len() == 6 && t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return format!("#{}", t.to_ascii_lowercase());
    }
    match t.to_ascii_lowercase().as_str() {
        "yellow" => "#ffd400".to_owned(),
        "green" => "#5fb236".to_owned(),
        "blue" => "#2ea8e5".to_owned(),
        "pink" | "magenta" => "#e56eee".to_owned(),
        "purple" | "violet" => "#a28ae5".to_owned(),
        "red" => "#ff6666".to_owned(),
        "orange" => "#f19837".to_owned(),
        "gray" | "grey" => "#aaaaaa".to_owned(),
        _ => "#ffd400".to_owned(),
    }
}

fn parse_mendeley_timestamp(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return now_iso_utc();
    }
    // ISO-8601 date/time strings such as "2020-05-01T14:22:00Z" or "2020-05-01 14:22:00"
    let b = t.as_bytes();
    if b.len() >= 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
    {
        let mut iso = t.replace(' ', "T");
        if iso.len() == 10 {
            iso.push_str("T00:00:00Z");
        } else if !iso.ends_with('Z') && !iso.ends_with('z') {
            let after_t = iso.split_once('T').map(|(_, rest)| rest).unwrap_or("");
            if !after_t.contains('+') && !after_t.contains('-') {
                iso.push('Z');
            }
        }
        return iso;
    }
    if let Ok(n) = t.parse::<f64>()
        && n.is_finite()
        && n > 0.0
    {
        if n > 1e12 {
            return zn_db::files::storage::ms_to_iso_utc(n as i64);
        }
        return secs_to_iso_utc(n as i64);
    }
    now_iso_utc()
}

fn unix_date(v: &str) -> String {
    let Ok(n) = v.trim().parse::<f64>() else {
        return String::new();
    };
    if !n.is_finite() || n <= 0.0 {
        return String::new();
    }
    secs_to_iso_utc(n as i64)
}

fn guess_item_type(doc: &SqlRow) -> String {
    let raw_type = row_str(doc, "type");
    let mapped = map_item_type(&raw_type);
    if let Some(t) = mapped
        && t != "document"
    {
        return t.to_owned();
    }
    if !row_str(doc, "issn").is_empty() || !row_str(doc, "issue").is_empty() {
        return "journalArticle".to_owned();
    }
    if !row_str(doc, "isbn").is_empty() {
        return "book".to_owned();
    }
    mapped.unwrap_or("document").to_owned()
}

fn zotero_label(field: &str) -> String {
    let mut out = String::with_capacity(field.len() + 4);
    let mut prev_lower = false;
    for (idx, ch) in field.chars().enumerate() {
        if idx == 0 {
            for uc in ch.to_uppercase() {
                out.push(uc);
            }
            prev_lower = ch.is_lowercase();
        } else if ch.is_uppercase() && prev_lower {
            out.push(' ');
            out.push(ch);
            prev_lower = false;
        } else {
            out.push(ch);
            prev_lower = ch.is_lowercase();
        }
    }
    out
}

fn append_extra_map(data: &mut Map<String, Value>, line: &str) {
    let cur = data
        .get("extra")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if cur.split('\n').any(|l| l == line) {
        return;
    }
    let next = if cur.is_empty() {
        line.to_owned()
    } else {
        format!("{cur}\n{line}")
    };
    data.insert("extra".to_owned(), Value::String(next));
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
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

pub fn file_url_to_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file:")?;
    // `file:///C:/x` and `file:/C:/x` have no host. `file://host/share/x` names one.
    let (host, path_part) = match rest.strip_prefix("//") {
        Some(after) => match after.find('/') {
            Some(i) => (&after[..i], &after[i..]),
            None => (after, ""),
        },
        None => ("", rest),
    };
    let decoded = percent_decode(path_part);
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        // A network share: `\\host\share\x` on Windows, not addressable elsewhere.
        #[cfg(windows)]
        {
            return Some(format!("\\\\{host}{}", decoded.replace('/', "\\")));
        }
        #[cfg(not(windows))]
        {
            return None;
        }
    }
    // Windows `file:///C:/...` -> `C:\...` or `C:/...`
    let b = decoded.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        let stripped = &decoded[1..];
        #[cfg(windows)]
        {
            Some(stripped.replace('/', "\\"))
        }
        #[cfg(not(windows))]
        {
            Some(stripped.to_owned())
        }
    } else {
        Some(decoded)
    }
}

fn query_rows_optional(src: &dyn SqlBackend, sql: &str) -> Vec<SqlRow> {
    src.query_rows(sql, &[]).unwrap_or_default()
}

// ---------------------------------------------------------------- import

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MendeleyImportOptions {
    pub path: String,
    #[serde(default)]
    pub collection_name: Option<Option<String>>,
    #[serde(default)]
    pub collection_key: Option<String>,
    #[serde(default)]
    pub link_files: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MendeleyImportResult {
    pub created: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
    pub collection_key: Option<String>,
    pub format: String,
    pub collections: usize,
    pub attachments: usize,
    #[serde(default)]
    pub annotations: usize,
    pub missing_files: usize,
}

struct DocExtra {
    contributors: Vec<(String, String, String)>,
    tags: Vec<(String, i64)>,
    urls: Vec<String>,
    files: Vec<(String, String, String)>,
    collections: Vec<String>,
    uuid: String,
}

fn create_collection_sql(
    db: &dyn SqlBackend,
    name: &str,
    parent_key: Option<&str>,
) -> CoreResult<String> {
    let mut key = generate_key();
    while !db
        .query_rows(
            "SELECT 1 FROM collections WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?
        .is_empty()
    {
        key = generate_key();
    }
    let parent_val = parent_key
        .map(|s| SqlValue::Text(s.to_owned()))
        .unwrap_or(SqlValue::Null);
    db.execute(
        "INSERT INTO collections(key, name, parent_key, library_id) VALUES(?, ?, ?, 1)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(name.trim().to_owned()),
            parent_val,
        ],
    )?;
    Ok(key)
}

fn derive_creators_summary(creators: &[Value]) -> String {
    let authors: Vec<&Value> = creators
        .iter()
        .filter(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"))
        .collect();
    let pool = if authors.is_empty() {
        creators.iter().collect::<Vec<_>>()
    } else {
        authors
    };
    let names: Vec<String> = pool
        .into_iter()
        .filter_map(|c| {
            let s = c
                .get("lastName")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    c.get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| {
                    c.get("firstName")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                })
                .map(str::trim)
                .unwrap_or("");
            if s.is_empty() {
                None
            } else {
                Some(s.to_owned())
            }
        })
        .collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        2 => format!("{} and {}", names[0], names[1]),
        _ => format!("{} et al.", names[0]),
    }
}

fn parse_year_4(date: Option<&str>) -> Option<i64> {
    let s = date?;
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_digit()) {
            let mut d = 0;
            while i + d < b.len() && b[i + d].is_ascii_digit() {
                d += 1;
            }
            if d == 4 {
                return s[i..i + 4].parse().ok();
            }
            i += d;
        } else {
            i += 1;
        }
    }
    None
}

fn insert_item_sql(
    db: &dyn SqlBackend,
    mut data: Map<String, Value>,
    parent_key: Option<&str>,
    collections: &[String],
) -> CoreResult<String> {
    let mut key = generate_key();
    while !db
        .query_rows(
            "SELECT 1 FROM items WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?
        .is_empty()
    {
        key = generate_key();
    }
    let now = now_iso_utc();
    let item_type = data
        .get("itemType")
        .and_then(Value::as_str)
        .unwrap_or("document")
        .to_owned();

    let mut clean_tags: Vec<(String, i64)> = Vec::new();
    let mut seen_tags = HashSet::new();
    if let Some(Value::Array(arr)) = data.get("tags") {
        for t in arr {
            let name = t
                .get("tag")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if name.is_empty() || !seen_tags.insert(name.to_owned()) {
                continue;
            }
            let ty = t.get("type").and_then(Value::as_i64).unwrap_or(0);
            clean_tags.push((name.to_owned(), ty));
        }
    }
    let tag_values: Vec<Value> = clean_tags
        .iter()
        .map(|(t, ty)| {
            let mut m = Map::new();
            m.insert("tag".to_owned(), Value::String(t.clone()));
            if *ty != 0 {
                m.insert("type".to_owned(), Value::from(*ty));
            }
            Value::Object(m)
        })
        .collect();

    let uniq_colls: Vec<String> = if parent_key.is_some() {
        Vec::new()
    } else {
        let mut seen = HashSet::new();
        collections
            .iter()
            .filter(|c| seen.insert((*c).clone()))
            .cloned()
            .collect()
    };

    data.insert("key".to_owned(), Value::String(key.clone()));
    data.insert("dateAdded".to_owned(), Value::String(now.clone()));
    data.insert("dateModified".to_owned(), Value::String(now.clone()));
    if let Some(pk) = parent_key {
        data.insert("parentItem".to_owned(), Value::String(pk.to_owned()));
    }
    data.insert("tags".to_owned(), Value::Array(tag_values));
    data.insert(
        "collections".to_owned(),
        Value::Array(uniq_colls.iter().cloned().map(Value::String).collect()),
    );
    if !data.get("relations").is_some_and(Value::is_object) {
        data.insert("relations".to_owned(), Value::Object(Map::new()));
    }
    if item_type == "attachment" && !data.contains_key("linkMode") {
        data.insert(
            "linkMode".to_owned(),
            Value::String("linked_url".to_owned()),
        );
    }

    let mut title = data
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if title.is_empty()
        && item_type == "note"
        && let Some(note_html) = data.get("note").and_then(Value::as_str)
    {
        title = zn_search::extract::html::strip_html(note_html)
            .chars()
            .take(120)
            .collect();
    }
    let creators_summary = data
        .get("creators")
        .and_then(Value::as_array)
        .map(|cs| derive_creators_summary(cs))
        .unwrap_or_default();
    let year = parse_year_4(data.get("date").and_then(Value::as_str));
    let publication = venue_of(&data, Some(&item_type));
    let data_json = Value::Object(data.clone()).to_string();

    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 1)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(item_type.clone()),
            parent_key
                .map(|s| SqlValue::Text(s.to_owned()))
                .unwrap_or(SqlValue::Null),
            SqlValue::Text(title),
            SqlValue::Text(creators_summary),
            year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
            publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
            SqlValue::Text(data_json),
            SqlValue::Text(now.clone()),
            SqlValue::Text(now),
        ],
    )?;

    for (t, ty) in clean_tags {
        db.execute(
            "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(t),
                SqlValue::Integer(ty),
            ],
        )?;
    }
    for ck in uniq_colls {
        db.execute(
            "INSERT INTO collection_items(collection_key, item_key) VALUES(?, ?)",
            &[SqlValue::Text(ck), SqlValue::Text(key.clone())],
        )?;
    }
    if item_type == "attachment" {
        let link_mode = data
            .get("linkMode")
            .and_then(Value::as_str)
            .unwrap_or("linked_url");
        let ct = data
            .get("contentType")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let url = data
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, NULL, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(link_mode.to_owned()),
                ct.map(|s| SqlValue::Text(s.to_owned()))
                    .unwrap_or(SqlValue::Null),
                url.map(|s| SqlValue::Text(s.to_owned()))
                    .unwrap_or(SqlValue::Null),
            ],
        )?;
    }
    Ok(key)
}

#[allow(clippy::too_many_arguments)]
fn add_mendeley_file_sql(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    storage_v: &StorageView,
    own_dir: Option<&str>,
    zotero_base: Option<&str>,
    link_files: bool,
    src_path: &str,
    parent_key: &str,
    orig_name: &str,
    fs: &dyn FsBackend,
    copy_verified: &dyn Fn(&str, &str) -> CoreResult<()>,
) -> CoreResult<String> {
    let mode = if link_files {
        "linked_file"
    } else {
        "imported_file"
    };
    let name = safe_filename(if orig_name.is_empty() {
        path_basename(src_path)
    } else {
        orig_name
    });
    let content_type = guess_content_type(&name);
    let mut key = generate_key();
    while !db
        .query_rows(
            "SELECT 1 FROM items WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?
        .is_empty()
    {
        key = generate_key();
    }
    let now = now_iso_utc();
    let stored: String;
    let db_path: String;
    let final_mode: String;
    let mut title = name.clone();
    let mut tag: Option<String> = None;

    if mode == "imported_file" {
        let t = storage_target_for_with(
            db,
            storage_v,
            own_dir,
            &zn_db::files::storage::TargetRequest {
                key: key.clone(),
                name: name.clone(),
                parent_key: Some(parent_key.to_owned()),
                collection_key: None,
                force: false,
                keep_name: false,
            },
            &|p| fs.exists(p),
        )?;
        final_mode = t.mode;
        stored = t.path;
        if let Some(ti) = t.title {
            title = ti;
        }
        tag = t.tag;
        fs.create_dir_all(&t.dir)?;
        copy_verified(src_path, &stored)?;
        if let Some(copy_to) = t.copy_to {
            let _ = fs.create_dir_all(&copy_to.dir);
            let _ = copy_verified(&stored, &copy_to.path);
        }
        db_path = if final_mode == "linked_file" {
            stored_form_for_new_link(cfg, zotero_base, &stored)
        } else {
            stored.clone()
        };
    } else {
        final_mode = "linked_file".to_owned();
        stored = src_path.to_owned();
        db_path = stored.clone();
    }

    let file_name = path_basename(&stored).to_owned();
    let mut data = Map::new();
    data.insert("key".to_owned(), Value::String(key.clone()));
    data.insert(
        "itemType".to_owned(),
        Value::String("attachment".to_owned()),
    );
    data.insert("linkMode".to_owned(), Value::String(final_mode.clone()));
    data.insert("title".to_owned(), Value::String(title.clone()));
    data.insert(
        "contentType".to_owned(),
        Value::String(content_type.clone()),
    );
    data.insert("filename".to_owned(), Value::String(file_name));
    data.insert("tags".to_owned(), Value::Array(Vec::new()));
    data.insert("relations".to_owned(), Value::Object(Map::new()));
    data.insert("collections".to_owned(), Value::Array(Vec::new()));
    data.insert("dateAdded".to_owned(), Value::String(now.clone()));
    data.insert("dateModified".to_owned(), Value::String(now.clone()));
    data.insert(
        "parentItem".to_owned(),
        Value::String(parent_key.to_owned()),
    );
    if final_mode == "linked_file" {
        data.insert("path".to_owned(), Value::String(stored));
    }

    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, 'attachment', ?, ?, '', NULL, NULL, ?, ?, ?, 0, 1)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(parent_key.to_owned()),
            SqlValue::Text(title),
            SqlValue::Text(Value::Object(data).to_string()),
            SqlValue::Text(now.clone()),
            SqlValue::Text(now),
        ],
    )?;
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, ?, NULL)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(final_mode),
            SqlValue::Text(content_type),
            SqlValue::Text(db_path),
        ],
    )?;
    if let Some(t) = tag {
        let _ = zn_db::files::storage::add_tags(db, &key, &[t]);
    }
    Ok(key)
}

#[allow(clippy::too_many_arguments)]
fn insert_annotation_sql(
    db: &dyn SqlBackend,
    attachment_key: &str,
    ann_type: &str,
    page_index: usize,
    mut rects: Vec<[f64; 4]>,
    color: &str,
    text: Option<&str>,
    comment: Option<&str>,
    author_name: Option<&str>,
    date_modified: &str,
) -> CoreResult<String> {
    let mut key = generate_key();
    while !db
        .query_rows(
            "SELECT 1 FROM annotations WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?
        .is_empty()
    {
        key = generate_key();
    }

    // Sort top-to-bottom, left-to-right in PDF user space (larger y = higher on page).
    rects.sort_by(|a, b| {
        b[1].total_cmp(&a[1])
            .then_with(|| a[0].total_cmp(&b[0]))
    });

    let top_y = rects.first().map(|r| r[3]).unwrap_or(0.0);
    let sort_offset = ((1000.0 - top_y).clamp(0.0, 9999.0) * 10.0) as u32;
    let sort_index = format!("{page_index:05}|000000|{sort_offset:05}");
    let page_label = (page_index + 1).to_string();

    let mut pos = Map::new();
    pos.insert("pageIndex".to_owned(), Value::from(page_index as u64));
    pos.insert(
        "rects".to_owned(),
        Value::Array(
            rects
                .into_iter()
                .map(|r| Value::Array(r.into_iter().map(Value::from).collect()))
                .collect(),
        ),
    );

    let mut ann = Map::new();
    ann.insert("id".to_owned(), Value::String(key.clone()));
    ann.insert("type".to_owned(), Value::String(ann_type.to_owned()));
    ann.insert("color".to_owned(), Value::String(color.to_owned()));
    ann.insert("sortIndex".to_owned(), Value::String(sort_index));
    ann.insert("position".to_owned(), Value::Object(pos));
    if let Some(t) = text.map(str::trim).filter(|s| !s.is_empty()) {
        ann.insert("text".to_owned(), Value::String(t.to_owned()));
    }
    if let Some(c) = comment.map(str::trim).filter(|s| !s.is_empty()) {
        ann.insert("comment".to_owned(), Value::String(c.to_owned()));
    }
    ann.insert("tags".to_owned(), Value::Array(Vec::new()));
    ann.insert("pageLabel".to_owned(), Value::String(page_label));
    ann.insert(
        "dateModified".to_owned(),
        Value::String(date_modified.to_owned()),
    );
    if let Some(author) = author_name.map(str::trim).filter(|s| !s.is_empty()) {
        ann.insert("authorName".to_owned(), Value::String(author.to_owned()));
    }

    db.execute(
        "INSERT INTO annotations(key, attachment_key, data, date_modified) VALUES(?, ?, ?, ?)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(attachment_key.to_owned()),
            SqlValue::Text(Value::Object(ann).to_string()),
            SqlValue::Text(date_modified.to_owned()),
        ],
    )?;
    Ok(key)
}

fn is_valid_http_like_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some(colon) = trimmed.find(':') else {
        return false;
    };
    let scheme = &trimmed[..colon];
    if scheme.is_empty()
        || !scheme.as_bytes()[0].is_ascii_alphabetic()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return false;
    }
    let lower = scheme.to_ascii_lowercase();
    if lower == "javascript" || lower == "data" {
        return false;
    }
    true
}

fn add_link_sql(
    db: &dyn SqlBackend,
    parent_key: &str,
    raw_url: &str,
    title: &str,
) -> CoreResult<()> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || !is_valid_http_like_url(trimmed) {
        return Err(CoreError::http(400, "invalid url"));
    }
    let mut data = Map::new();
    data.insert(
        "itemType".to_owned(),
        Value::String("attachment".to_owned()),
    );
    data.insert(
        "linkMode".to_owned(),
        Value::String("linked_url".to_owned()),
    );
    data.insert("title".to_owned(), Value::String(title.to_owned()));
    data.insert("url".to_owned(), Value::String(trimmed.to_owned()));
    data.insert("accessDate".to_owned(), Value::String(now_iso_utc()));
    data.insert("contentType".to_owned(), Value::String(String::new()));
    insert_item_sql(db, data, Some(parent_key), &[])?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn create_document(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    storage_v: &StorageView,
    own_dir: Option<&str>,
    zotero_base: Option<&str>,
    doc: &SqlRow,
    extra: DocExtra,
    opts: &MendeleyImportOptions,
    root: Option<&str>,
    result: &mut MendeleyImportResult,
    fs: &dyn FsBackend,
    copy_verified: &dyn Fn(&str, &str) -> CoreResult<()>,
) -> CoreResult<(String, Vec<(String, String)>)> {
    let item_type = guess_item_type(doc);
    let mut data = Map::new();
    data.insert("itemType".to_owned(), Value::String(item_type.clone()));

    for &(column, field) in FIELD_MAP {
        let text = row_str(doc, column);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        if field == "place" {
            let current = data
                .get("place")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let combined = if column == "city" {
                if current.is_empty() {
                    text.to_owned()
                } else {
                    format!("{text}, {current}")
                }
            } else if current.is_empty() {
                text.to_owned()
            } else {
                format!("{current}, {text}")
            };
            data.insert("place".to_owned(), Value::String(combined));
            continue;
        }
        if is_extra_field(field) {
            append_extra_map(&mut data, &format!("{field}: {text}"));
            continue;
        }
        if has_field(&item_type, field) {
            data.insert(field.to_owned(), Value::String(text.to_owned()));
        } else {
            append_extra_map(&mut data, &format!("{}: {text}", zotero_label(field)));
        }
    }

    let year = row_str(doc, "year").trim().to_owned();
    if !year.is_empty() {
        let mut date: String = year.chars().take(4).collect();
        let month = row_str(doc, "month").trim().to_owned();
        if !month.is_empty() && month != "0" {
            let mo_pad = format!("{month:0>2}");
            let mo2: String = mo_pad.chars().take(2).collect();
            date.push('-');
            date.push_str(&mo2);
            let day = row_str(doc, "day").trim().to_owned();
            if !day.is_empty() && day != "0" {
                let day_pad = format!("{day:0>2}");
                let d2: String = day_pad.chars().take(2).collect();
                date.push('-');
                date.push_str(&d2);
            }
        }
        data.insert("date".to_owned(), Value::String(date));
    }
    let added = unix_date(&row_str(doc, "added"));
    if !added.is_empty() {
        data.insert("dateAdded".to_owned(), Value::String(added));
    }

    let creators: Vec<Value> = extra
        .contributors
        .into_iter()
        .filter(|(_, first, last)| !last.is_empty() || !first.is_empty())
        .map(|(ct, first, last)| {
            let mut c = Map::new();
            c.insert("creatorType".to_owned(), Value::String(ct));
            if first.is_empty() {
                c.insert("name".to_owned(), Value::String(last));
            } else {
                c.insert("firstName".to_owned(), Value::String(first));
                c.insert("lastName".to_owned(), Value::String(last));
            }
            Value::Object(c)
        })
        .collect();
    let has_creators = !creators.is_empty();
    if has_creators {
        data.insert("creators".to_owned(), Value::Array(creators));
    }

    let mut tag_list: Vec<Value> = extra
        .tags
        .into_iter()
        .map(|(tag, ty)| {
            let mut t = Map::new();
            t.insert("tag".to_owned(), Value::String(tag));
            if ty != 0 {
                t.insert("type".to_owned(), Value::from(ty));
            }
            Value::Object(t)
        })
        .collect();
    let fav = row_str(doc, "favourite");
    if fav == "true" || doc.get_i64("favourite") == Some(1) {
        let mut star = Map::new();
        star.insert("tag".to_owned(), Value::String("\u{2605}".to_owned()));
        tag_list.push(Value::Object(star));
    }
    if !tag_list.is_empty() {
        data.insert("tags".to_owned(), Value::Array(tag_list));
    }

    let mut rels = Map::new();
    if !extra.uuid.is_empty() {
        rels.insert(
            "mendeleyDB:documentUUID".to_owned(),
            Value::String(extra.uuid),
        );
    }
    let remote_uuid = row_str(doc, "remoteUuid");
    if !remote_uuid.is_empty() {
        rels.insert(
            "mendeleyDB:remoteDocumentUUID".to_owned(),
            Value::String(remote_uuid),
        );
    }
    if !rels.is_empty() {
        data.insert("relations".to_owned(), Value::Object(rels));
    }

    let pdf_urls: Vec<String> = extra
        .urls
        .iter()
        .filter(|u| u.contains("pdf"))
        .cloned()
        .collect();
    if let Some(plain_url) = extra.urls.iter().find(|u| !u.contains("pdf")) {
        data.insert("url".to_owned(), Value::String(plain_url.clone()));
    }

    let mut collections = Vec::new();
    if let Some(r) = root {
        collections.push(r.to_owned());
    }
    collections.extend(extra.collections);

    let has_title = data
        .get("title")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let has_date = data
        .get("date")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if !has_title && !has_creators && !has_date {
        return Err(CoreError::InvalidInput(
            "no title, author or date".to_owned(),
        ));
    }

    let parent_key = insert_item_sql(db, data, None, &collections)?;

    let note = row_str(doc, "note").trim().to_owned();
    if !note.is_empty() {
        let mut ndata = Map::new();
        ndata.insert("itemType".to_owned(), Value::String("note".to_owned()));
        ndata.insert("note".to_owned(), Value::String(convert_note(&note)));
        insert_item_sql(db, ndata, Some(&parent_key), &[])?;
    }

    let mut imported_files: Vec<(String, String)> = Vec::new();
    for (fhash, fpath, fname) in extra.files {
        match add_mendeley_file_sql(
            db,
            cfg,
            storage_v,
            own_dir,
            zotero_base,
            opts.link_files,
            &fpath,
            &parent_key,
            &fname,
            fs,
            copy_verified,
        ) {
            Ok(att_key) => {
                result.attachments += 1;
                if !fhash.is_empty() {
                    imported_files.push((fhash, att_key));
                }
            }
            Err(e) => result.errors.push(format!("file {fname}: {e}")),
        }
    }
    for url in pdf_urls {
        if add_link_sql(db, &parent_key, &url, "PDF").is_ok() {
            result.attachments += 1;
        }
    }
    Ok((parent_key, imported_files))
}

/// Read an already-open Mendeley SQLite database into `db`.
#[allow(clippy::too_many_arguments)]
pub fn read_mendeley_library_with(
    db: &dyn SqlBackend,
    src: &dyn SqlBackend,
    cfg: &FilesConfig,
    storage_v: &StorageView,
    own_dir: Option<&str>,
    zotero_base: Option<&str>,
    opts: &MendeleyImportOptions,
    root: Option<&str>,
    result: &mut MendeleyImportResult,
    data_dir: &str,
    fs: &dyn FsBackend,
    copy_verified: &dyn Fn(&str, &str) -> CoreResult<()>,
) -> CoreResult<()> {
    if query_rows_optional(
        src,
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'Documents'",
    )
    .is_empty()
    {
        return Err(CoreError::InvalidInput(
            "the file is not a Mendeley Desktop library (no Documents table)".to_owned(),
        ));
    }

    let documents: Vec<SqlRow> = query_rows_optional(src, "SELECT * FROM Documents")
        .into_iter()
        .filter(|d| {
            let trashed = row_str(d, "inTrash");
            !(trashed == "true" || trashed == "1")
        })
        .collect();

    let mut contributors: HashMap<i64, Vec<(String, String, String)>> = HashMap::new();
    for r in query_rows_optional(
        src,
        "SELECT documentId, contribution, firstNames, lastName FROM DocumentContributors",
    ) {
        if let Some(doc_id) = r.get_i64("documentId") {
            let ct = map_creator_type(&row_str(&r, "contribution")).to_owned();
            contributors.entry(doc_id).or_default().push((
                ct,
                row_str(&r, "firstNames"),
                row_str(&r, "lastName"),
            ));
        }
    }

    let mut tags: HashMap<i64, Vec<(String, i64)>> = HashMap::new();
    for r in query_rows_optional(
        src,
        "SELECT documentId, tag AS tag, 0 AS type FROM DocumentTags",
    )
    .into_iter()
    .chain(query_rows_optional(
        src,
        "SELECT documentId, keyword AS tag, 1 AS type FROM DocumentKeywords",
    )) {
        if let Some(doc_id) = r.get_i64("documentId") {
            let name = row_str(&r, "tag").trim().to_owned();
            if name.is_empty() {
                continue;
            }
            let ty = if r.get_i64("type") == Some(1) { 1 } else { 0 };
            tags.entry(doc_id).or_default().push((name, ty));
        }
    }

    let mut urls: HashMap<i64, Vec<String>> = HashMap::new();
    for r in query_rows_optional(
        src,
        "SELECT documentId, CAST(url AS TEXT) AS url FROM DocumentUrls ORDER BY position",
    ) {
        if let Some(doc_id) = r.get_i64("documentId") {
            let u = row_str(&r, "url");
            if !u.is_empty() {
                urls.entry(doc_id).or_default().push(u);
            }
        }
    }

    let mut files: HashMap<i64, Vec<(String, String, String)>> = HashMap::new();
    for r in query_rows_optional(
        src,
        "SELECT DF.documentId AS documentId, DF.hash AS hash, F.localUrl AS localUrl FROM DocumentFiles DF JOIN Files F ON F.hash = DF.hash",
    ) {
        let Some(doc_id) = r.get_i64("documentId") else {
            continue;
        };
        let Some(local_url) = r.get_str("localUrl") else {
            continue;
        };
        let file_hash = row_str(&r, "hash");
        let mut path = if local_url.starts_with("file:") {
            let Some(p) = file_url_to_path(local_url) else {
                continue;
            };
            p
        } else {
            local_url.to_owned()
        };
        if !fs.exists(&path) {
            let alt = join_path(data_dir, &["Downloaded", path_basename(&path)]);
            if fs.exists(&alt) {
                path = alt;
            } else {
                result.missing_files += 1;
                continue;
            }
        }
        let name = path_basename(&path).to_owned();
        files.entry(doc_id).or_default().push((file_hash, path, name));
    }

    // PDF highlights, highlight rectangles, and sticky notes (absent in older Mendeley DBs).
    let mut highlight_rects: HashMap<i64, Vec<(usize, [f64; 4])>> = HashMap::new();
    for r in query_rows_optional(src, "SELECT * FROM FileHighlightRects") {
        let Some(hl_id) = r.get_i64("highlightId") else {
            continue;
        };
        let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
            row_f64(&r, "x1"),
            row_f64(&r, "y1"),
            row_f64(&r, "x2"),
            row_f64(&r, "y2"),
        ) else {
            continue;
        };
        let page_1 = r.get_i64("page").unwrap_or(1).max(1) as usize;
        let page_index = page_1 - 1;
        let rect = [x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)];
        highlight_rects.entry(hl_id).or_default().push((page_index, rect));
    }

    let file_highlights = query_rows_optional(src, "SELECT * FROM FileHighlights");
    let file_notes = query_rows_optional(src, "SELECT * FROM FileNotes");

    let folders = query_rows_optional(
        src,
        "SELECT F.id AS id, F.name AS name, CASE WHEN F.parentId = 0 THEN -1 ELSE F.parentId END AS parentId FROM Folders F",
    );
    let mut folder_by_id: HashMap<i64, (String, i64)> = HashMap::new();
    for f in folders {
        if let Some(id) = f.get_i64("id") {
            let name = row_str(&f, "name");
            let parent_id = f.get_i64("parentId").unwrap_or(-1);
            folder_by_id.insert(
                id,
                (
                    if name.is_empty() {
                        "Folder".to_owned()
                    } else {
                        name
                    },
                    parent_id,
                ),
            );
        }
    }

    let mut document_folders: HashMap<i64, Vec<i64>> = HashMap::new();
    for r in query_rows_optional(src, "SELECT documentId, folderId FROM DocumentFolders") {
        if let (Some(doc_id), Some(fid)) = (r.get_i64("documentId"), r.get_i64("folderId")) {
            document_folders.entry(doc_id).or_default().push(fid);
        }
    }

    let mut folder_keys: HashMap<i64, String> = HashMap::new();
    fn ensure_folder(
        db: &dyn SqlBackend,
        id: i64,
        depth: usize,
        root: Option<&str>,
        folder_by_id: &HashMap<i64, (String, i64)>,
        folder_keys: &mut HashMap<i64, String>,
        result: &mut MendeleyImportResult,
    ) -> CoreResult<Option<String>> {
        if let Some(k) = folder_keys.get(&id) {
            return Ok(Some(k.clone()));
        }
        if depth > 50 {
            return Ok(None);
        }
        let Some((name, parent_id)) = folder_by_id.get(&id) else {
            return Ok(None);
        };
        let parent_key = if *parent_id > 0 {
            ensure_folder(
                db,
                *parent_id,
                depth + 1,
                root,
                folder_by_id,
                folder_keys,
                result,
            )?
        } else {
            root.map(str::to_owned)
        };
        let key = create_collection_sql(db, name, parent_key.as_deref())?;
        result.collections += 1;
        folder_keys.insert(id, key.clone());
        Ok(Some(key))
    }

    let mut existing = HashSet::new();
    for r in query_rows_optional(
        db,
        "SELECT json_extract(data, '$.relations.\"mendeleyDB:documentUUID\"') AS uuid FROM items WHERE data LIKE '%mendeleyDB:documentUUID%'",
    ) {
        let u = row_str(&r, "uuid");
        if !u.is_empty() {
            existing.insert(u);
        }
    }

    let mut created_keys: Vec<String> = Vec::new();
    let mut att_by_doc_hash: HashMap<(i64, String), String> = HashMap::new();
    let mut att_by_hash: HashMap<String, String> = HashMap::new();
    db.begin_transaction()?;
    let tx_res = (|| -> CoreResult<()> {
        for doc in &documents {
            let doc_id = doc.get_i64("id").unwrap_or(0);
            let raw_uuid = row_str(doc, "uuid");
            let uuid = raw_uuid
                .strip_prefix('{')
                .unwrap_or(&raw_uuid)
                .strip_suffix('}')
                .unwrap_or(raw_uuid.strip_prefix('{').unwrap_or(&raw_uuid))
                .to_owned();
            if !uuid.is_empty() && existing.contains(&uuid) {
                result.skipped += 1;
                continue;
            }
            let mut colls = Vec::new();
            if let Some(fids) = document_folders.get(&doc_id) {
                for &fid in fids {
                    if let Some(ck) = ensure_folder(
                        db,
                        fid,
                        0,
                        root,
                        &folder_by_id,
                        &mut folder_keys,
                        result,
                    )? {
                        colls.push(ck);
                    }
                }
            }
            let extra = DocExtra {
                contributors: contributors.remove(&doc_id).unwrap_or_default(),
                tags: tags.remove(&doc_id).unwrap_or_default(),
                urls: urls.remove(&doc_id).unwrap_or_default(),
                files: files.remove(&doc_id).unwrap_or_default(),
                collections: colls,
                uuid: uuid.clone(),
            };
            match create_document(
                db,
                cfg,
                storage_v,
                own_dir,
                zotero_base,
                doc,
                extra,
                opts,
                root,
                result,
                fs,
                copy_verified,
            ) {
                Ok((key, imported_files)) => {
                    if !uuid.is_empty() {
                        existing.insert(uuid);
                    }
                    for (fhash, att_key) in imported_files {
                        att_by_doc_hash.insert((doc_id, fhash.clone()), att_key.clone());
                        att_by_hash.entry(fhash).or_insert(att_key);
                    }
                    result.created += 1;
                    created_keys.push(key);
                }
                Err(e) => {
                    let title = row_str(doc, "title");
                    let snippet: String = title.chars().take(60).collect();
                    let label = if snippet.is_empty() {
                        String::new()
                    } else {
                        format!(" ({snippet})")
                    };
                    result
                        .errors
                        .push(format!("document {doc_id}{label}: {e}"));
                }
            }
        }

        // Import Mendeley PDF highlights onto the corresponding imported attachments.
        for hl in &file_highlights {
            if is_truthy_flag(hl, "unlinked") {
                continue;
            }
            let Some(hl_id) = hl.get_i64("id") else {
                continue;
            };
            let file_hash = row_str(hl, "fileHash");
            if file_hash.is_empty() {
                continue;
            }
            let att_key = hl
                .get_i64("documentId")
                .and_then(|did| att_by_doc_hash.get(&(did, file_hash.clone())))
                .or_else(|| att_by_hash.get(&file_hash));
            let Some(att_key) = att_key else {
                continue;
            };
            let Some(raw_rects) = highlight_rects.get(&hl_id) else {
                continue;
            };
            if raw_rects.is_empty() {
                continue;
            }
            let color = normalize_mendeley_color(&row_str(hl, "color"));
            let author = row_str(hl, "author");
            let text = row_str(hl, "text");
            let comment = {
                let n = row_str(hl, "note");
                if !n.trim().is_empty() {
                    n
                } else {
                    row_str(hl, "comment")
                }
            };
            let date_modified = parse_mendeley_timestamp(&row_str(hl, "createdTime"));

            let mut by_page: BTreeMap<usize, Vec<[f64; 4]>> = BTreeMap::new();
            for &(page_index, rect) in raw_rects {
                by_page.entry(page_index).or_default().push(rect);
            }
            for (page_index, rects) in by_page {
                insert_annotation_sql(
                    db,
                    att_key,
                    "highlight",
                    page_index,
                    rects,
                    &color,
                    Some(&text),
                    Some(&comment),
                    Some(&author),
                    &date_modified,
                )?;
                result.annotations += 1;
            }
        }

        // Import Mendeley PDF sticky notes onto the corresponding imported attachments.
        for fn_row in &file_notes {
            if is_truthy_flag(fn_row, "unlinked") {
                continue;
            }
            let file_hash = row_str(fn_row, "fileHash");
            if file_hash.is_empty() {
                continue;
            }
            let att_key = fn_row
                .get_i64("documentId")
                .and_then(|did| att_by_doc_hash.get(&(did, file_hash.clone())))
                .or_else(|| att_by_hash.get(&file_hash));
            let Some(att_key) = att_key else {
                continue;
            };
            let raw_note = row_str(fn_row, "note").replace("<m:linebreak></m:linebreak>", "\n");
            let note_text = raw_note.trim();
            if note_text.is_empty() {
                continue;
            }
            let page_1 = fn_row.get_i64("page").unwrap_or(1).max(1) as usize;
            let page_index = page_1 - 1;
            let x = row_f64(fn_row, "x").unwrap_or(0.0);
            let y = row_f64(fn_row, "y").unwrap_or(0.0);
            let rect = [x, y, x + 20.0, y + 20.0];
            let color = normalize_mendeley_color(&row_str(fn_row, "color"));
            let author = row_str(fn_row, "author");
            let ts_raw = {
                let m = row_str(fn_row, "modifiedTime");
                if !m.trim().is_empty() {
                    m
                } else {
                    row_str(fn_row, "createdTime")
                }
            };
            let date_modified = parse_mendeley_timestamp(&ts_raw);

            insert_annotation_sql(
                db,
                att_key,
                "note",
                page_index,
                vec![rect],
                &color,
                None,
                Some(note_text),
                Some(&author),
                &date_modified,
            )?;
            result.annotations += 1;
        }
        Ok(())
    })();
    if let Err(e) = tx_res {
        let _ = db.rollback();
        return Err(e);
    }
    db.commit()?;
    // Items are written with plain SQL, so make them searchable now. A failure here must not undo the import.
    let keys: Vec<&str> = created_keys.iter().map(String::as_str).collect();
    if let Err(e) = zn_search::search::fts::index_items(db, &keys) {
        result
            .errors
            .push(format!("the search index could not be updated: {e}"));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn import_mendeley(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    opts: &MendeleyImportOptions,
) -> CoreResult<MendeleyImportResult> {
    if opts.path.is_empty() || !Path::new(&opts.path).exists() {
        return Err(CoreError::http(404, "Mendeley database not found"));
    }
    if let Some(ck) = &opts.collection_key {
        let rows = db.query_rows(
            "SELECT 1 FROM collections WHERE key = ?",
            &[SqlValue::Text(ck.clone())],
        )?;
        if rows.is_empty() {
            return Err(CoreError::http(404, "collection not found"));
        }
    }

    let mut result = MendeleyImportResult {
        created: 0,
        skipped: 0,
        errors: Vec::new(),
        collection_key: None,
        format: "mendeley".to_owned(),
        collections: 0,
        attachments: 0,
        annotations: 0,
        missing_files: 0,
    };

    let mut root: Option<String> = opts.collection_key.clone();
    if root.is_none() {
        let skip_root = matches!(&opts.collection_name, Some(None));
        if !skip_root {
            let custom = opts
                .collection_name
                .as_ref()
                .and_then(|o| o.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let name = custom.unwrap_or_else(|| format!("Imported {}", &now_iso_utc()[..10]));
            root = Some(create_collection_sql(db, &name, None)?);
        }
    }
    result.collection_key = root.clone();

    let drop_empty_root = |res: &mut MendeleyImportResult, root_opt: &mut Option<String>| {
        if opts.collection_key.is_some() {
            return;
        }
        let Some(rk) = root_opt.as_deref() else {
            return;
        };
        let used = db
            .query_rows(
                "SELECT (SELECT count(*) FROM collection_items WHERE collection_key = ?1)
                      + (SELECT count(*) FROM collections WHERE parent_key = ?1) AS n",
                &[SqlValue::Text(rk.to_owned())],
            )
            .ok()
            .and_then(|rows| rows.first().and_then(|r| r.get_i64("n")))
            .unwrap_or(0);
        if used > 0 {
            return;
        }
        let _ = db.execute(
            "DELETE FROM collections WHERE key = ?",
            &[SqlValue::Text(rk.to_owned())],
        );
        res.collection_key = None;
        *root_opt = None;
    };

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let work = std::env::temp_dir().join(format!("zn-mendeley-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&work).map_err(|e| CoreError::Io(e.to_string()))?;

    let outcome = (|| -> CoreResult<()> {
        let source = work.join("mendeley.sqlite");
        for ext in ["", "-wal", "-shm"] {
            let from = format!("{}{ext}", opts.path);
            if Path::new(&from).exists() {
                let to = format!("{}{ext}", source.to_string_lossy());
                std::fs::copy(&from, &to).map_err(|e| CoreError::Io(e.to_string()))?;
            }
        }
        let source_str = source.to_string_lossy().into_owned();
        let encrypted = is_encrypted_mendeley_db(&source_str);
        let open_path = if encrypted {
            let dec = work.join("decrypted.sqlite");
            let dec_str = dec.to_string_lossy().into_owned();
            decrypt_mendeley_db(&source_str, &dec_str, Some(&opts.path))?;
            dec_str
        } else {
            source_str
        };
        let src = zn_db::db::rusqlite_backend::RusqliteBackend::open_file(&open_path)?;
        let cfg = zn_db::files::storage::read_config(db_file);
        let sv = storage_view(&cfg, db_file, profiles_dir);
        let own = own_storage_dir(db_file);
        let z_base = zn_db::files::storage::zotero_base_pref(profiles_dir);
        let data_dir = zn_db::files::storage::path_dirname(&opts.path);
        let fs = zn_db::files::storage::NativeFs;
        read_mendeley_library_with(
            db,
            &src,
            &cfg,
            &sv,
            own.as_deref(),
            z_base.as_deref(),
            opts,
            root.as_deref(),
            &mut result,
            &data_dir,
            &fs,
            &zn_db::files::storage::copy_verified_sync,
        )?;
        Ok(())
    })();

    let _ = std::fs::remove_dir_all(&work);
    match outcome {
        Ok(()) => {
            drop_empty_root(&mut result, &mut root);
            Ok(result)
        }
        Err(e) => {
            drop_empty_root(&mut result, &mut root);
            match e {
                CoreError::Http { .. } => Err(e),
                other => Err(CoreError::http(
                    400,
                    format!("could not read the Mendeley database: {other}"),
                )),
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let id = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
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

    #[test]
    fn aes256_fips_197_test_vector() {
        let key: [u8; 32] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b,
            0x1c, 0x1d, 0x1e, 0x1f,
        ];
        let pt: [u8; 16] = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ];
        let expected: [u8; 16] = [
            0x8e, 0xa2, 0xb7, 0xca, 0x51, 0x67, 0x45, 0xbf, 0xea, 0xfc, 0x49, 0x90, 0x4b, 0x49,
            0x60, 0x89,
        ];
        let rk = aes256_expand_key(&key);
        assert_eq!(aes256_encrypt_block(&rk, &pt), expected);
    }

    #[test]
    fn encrypted_mendeley_db_roundtrip_with_profile_key() {
        let profile = "11111111-2222-3333-4444-555555555555";
        let key = library_key(profile).unwrap();
        let rk = aes256_expand_key(&key);
        let size = 4096usize;
        let mut plain = vec![0u8; size * 3];
        plain[..16].copy_from_slice(b"SQLite format 3\0");
        plain[16..18].copy_from_slice(&(size as u16).to_be_bytes());
        plain[20] = 12;
        for i in 24..plain.len() {
            if i % size < size - 12 {
                plain[i] = ((i * 31) & 0xff) as u8;
            }
        }
        let mut encrypted = plain.clone();
        for n in 1..=3usize {
            let page = &mut encrypted[(n - 1) * size..n * size];
            let size12 = size - 12;
            for i in 0..12 {
                page[size12 + i] = ((n * 7 + i) & 0xff) as u8;
            }
            let mut iv = [0u8; 16];
            iv[0..4].copy_from_slice(&(n as u32).to_le_bytes());
            iv[4..16].copy_from_slice(&page[size12..size12 + 12]);
            let clear = page[16..24].to_vec();
            let mut fb = iv;
            let mut off = 0;
            while off < size12 {
                fb = aes256_encrypt_block(&rk, &fb);
                let take = (size12 - off).min(16);
                for i in 0..take {
                    page[off + i] ^= fb[i];
                }
                off += take;
            }
            if n == 1 {
                page[16..24].copy_from_slice(&clear);
            }
        }

        let tmp = TempDir::new("zn-menc");
        let named = tmp
            .0
            .join(format!("{profile}@www.mendeley.com.sqlite"))
            .to_string_lossy()
            .into_owned();
        let copy = tmp.0.join("mendeley.sqlite").to_string_lossy().into_owned();
        let out = tmp.0.join("out.sqlite").to_string_lossy().into_owned();
        std::fs::write(&named, &encrypted).unwrap();
        std::fs::write(&copy, &encrypted).unwrap();
        assert!(is_encrypted_mendeley_db(&copy));
        decrypt_mendeley_db(&copy, &out, Some(&named)).unwrap();
        let got = std::fs::read(&out).unwrap();
        assert_eq!(&got[..16], b"SQLite format 3\0");
        for n in 0..3 {
            assert_eq!(
                &got[n * size..n * size + 4084],
                &plain[n * size..n * size + 4084]
            );
        }
        assert!(
            decrypt_mendeley_db(&copy, &tmp.0.join("out2.sqlite").to_string_lossy(), None)
                .is_err()
        );
    }

    fn build_mendeley_fixture(dir: &Path) -> String {
        let path = dir
            .join("11111111-2222-3333-4444-555555555555@www.mendeley.com.sqlite")
            .to_string_lossy()
            .into_owned();
        let dl_dir = dir.join("Downloaded");
        std::fs::create_dir_all(&dl_dir).unwrap();
        let pdf = dl_dir.join("paper.pdf");
        std::fs::write(&pdf, b"%PDF-1.4 mendeley").unwrap();

        let m = RusqliteBackend::open_file(&path).unwrap();
        m.execute_batch("PRAGMA synchronous = OFF; BEGIN;").unwrap();
        m.execute_batch(
            "CREATE TABLE Documents (
                id INTEGER PRIMARY KEY, uuid TEXT, type TEXT, title TEXT, abstract TEXT,
                year TEXT, month TEXT, day TEXT, publication TEXT, volume TEXT, issue TEXT, pages TEXT,
                doi TEXT, isbn TEXT, issn TEXT, publisher TEXT, city TEXT, country TEXT, note TEXT,
                added TEXT, modified TEXT, inTrash TEXT, favourite TEXT, citationKey TEXT, pmid TEXT
            );
            CREATE TABLE DocumentContributors (documentId INTEGER, contribution TEXT, firstNames TEXT, lastName TEXT);
            CREATE TABLE DocumentTags (documentId INTEGER, tag TEXT);
            CREATE TABLE DocumentKeywords (documentId INTEGER, keyword TEXT);
            CREATE TABLE DocumentFolders (documentId INTEGER, folderId INTEGER);
            CREATE TABLE Folders (id INTEGER PRIMARY KEY, name TEXT, parentId INTEGER, groupId INTEGER);
            CREATE TABLE DocumentFiles (documentId INTEGER, hash TEXT);
            CREATE TABLE Files (hash TEXT, localUrl TEXT);
            CREATE TABLE DocumentUrls (documentId INTEGER, url BLOB, position INTEGER);",
        )
        .unwrap();
        m.execute(
            "INSERT INTO Documents VALUES (1, '{AAAAAAAA-1111-2222-3333-444444444444}', 'JournalArticle', 'Mendeley paper', 'An abstract', '2019', '3', '7', 'The Lancet', '12', '4', '77-88', '10.1000/men.1', NULL, '0140-6736', 'Elsevier', 'London', 'UK', '<p>Mendeley <m:italic>note</m:italic></p>', '1560000000', '1560000000', 'false', 'true', 'men2019paper', '31452104')",
            &[],
        ).unwrap();
        m.execute(
            "INSERT INTO Documents VALUES (2, '{BBBBBBBB-1111-2222-3333-444444444444}', 'Book', 'A Mendeley book', '', '2001', '', '', '', '', '', '', '', '9780198000000', NULL, 'OUP', '', '', '', '1560000000', '1560000000', 'false', 'false', '', '')",
            &[],
        ).unwrap();
        m.execute(
            "INSERT INTO Documents VALUES (3, '{CCCCCCCC-1111-2222-3333-444444444444}', 'JournalArticle', 'Deleted paper', '', '2001', '', '', '', '', '', '', '', NULL, NULL, '', '', '', '', '1560000000', '1560000000', 'true', 'false', '', '')",
            &[],
        ).unwrap();
        m.execute_batch(
            "INSERT INTO DocumentContributors VALUES (1, 'DocumentAuthor', 'Jane', 'Smith'), (1, 'DocumentEditor', '', 'Patel'), (2, 'DocumentAuthor', 'Cara', 'Brown');
             INSERT INTO DocumentTags VALUES (1, 'manual tag');
             INSERT INTO DocumentKeywords VALUES (1, 'auto tag');
             INSERT INTO Folders VALUES (10, 'Parent', -1, 0), (11, 'Child', 10, 0);
             INSERT INTO DocumentFolders VALUES (1, 11);",
        )
        .unwrap();
        let file_url = format!("file:///{}", pdf.to_string_lossy().replace('\\', "/"));
        m.execute(
            "INSERT INTO Files VALUES ('hash1', ?)",
            &[SqlValue::Text(file_url)],
        )
        .unwrap();
        m.execute("INSERT INTO DocumentFiles VALUES (1, 'hash1')", &[])
            .unwrap();
        m.execute(
            "INSERT INTO DocumentUrls VALUES (1, ?, 0), (1, 'https://example.org/paper.pdf', 1)",
            &[SqlValue::Text("https://example.org/paper".to_owned())],
        )
        .unwrap();
        m.execute_batch("COMMIT;").unwrap();
        path
    }

    #[test]
    fn import_mendeley_full_library_and_idempotency() {
        let tmp = TempDir::new("zn-mimp");
        let m_path = build_mendeley_fixture(&tmp.0);
        let db_file = tmp.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();

        let res = import_mendeley(
            &db,
            Some(&db_file),
            None,
            &MendeleyImportOptions {
                path: m_path.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(res.created, 2);
        assert_eq!(res.skipped, 0);
        assert!(res.errors.is_empty());
        assert_eq!(res.collections, 2);
        assert_eq!(res.attachments, 2);
        assert_eq!(res.annotations, 0);
        assert_eq!(res.format, "mendeley");

        let rows = db
            .query_rows(
                "SELECT key, data FROM items WHERE title = 'Mendeley paper'",
                &[],
            )
            .unwrap();
        let paper_key = rows[0].get_str("key").unwrap().to_owned();
        let paper: Value = serde_json::from_str(rows[0].get_str("data").unwrap()).unwrap();
        assert_eq!(paper["itemType"], "journalArticle");
        assert_eq!(paper["publicationTitle"], "The Lancet");
        assert_eq!(paper["place"], "London, UK");
        assert_eq!(paper["date"], "2019-03-07");
        assert!(
            paper["extra"]
                .as_str()
                .unwrap()
                .contains("PMID: 31452104")
        );
        assert!(
            paper["extra"]
                .as_str()
                .unwrap()
                .contains("Citation Key: men2019paper")
        );
        assert_eq!(
            paper["relations"]["mendeleyDB:documentUUID"],
            "AAAAAAAA-1111-2222-3333-444444444444"
        );

        let notes = db
            .query_rows(
                "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note'",
                &[SqlValue::Text(paper_key.clone())],
            )
            .unwrap();
        let note_data: Value = serde_json::from_str(notes[0].get_str("data").unwrap()).unwrap();
        assert_eq!(note_data["note"], "<p>Mendeley <i>note</i></p>");

        let atts = db
            .query_rows(
                "SELECT a.link_mode, a.path FROM items i JOIN attachments a ON a.item_key = i.key WHERE i.parent_key = ?",
                &[SqlValue::Text(paper_key)],
            )
            .unwrap();
        assert_eq!(atts.len(), 2);
        let imported_path = atts
            .iter()
            .find(|r| r.get_str("link_mode") == Some("imported_file"))
            .unwrap()
            .get_str("path")
            .unwrap();
        assert!(Path::new(imported_path).exists());

        // Deleted paper excluded
        assert!(
            db.query_rows("SELECT 1 FROM items WHERE title = 'Deleted paper'", &[])
                .unwrap()
                .is_empty()
        );

        // The new items are searchable right away.
        let hits = db
            .query_rows(
                "SELECT count(*) AS c FROM search WHERE search MATCH 'Lancet'",
                &[],
            )
            .unwrap()[0]
            .get_i64("c")
            .unwrap();
        assert_eq!(hits, 1);

        // Second import skips existing UUIDs
        let res2 = import_mendeley(
            &db,
            Some(&db_file),
            None,
            &MendeleyImportOptions {
                path: m_path,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(res2.created, 0);
        assert_eq!(res2.skipped, 2);
    }

    #[test]
    fn import_mendeley_60_folders_and_error_cases() {
        let tmp = TempDir::new("zn-m60");
        let db_file = tmp.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();

        let err404 = import_mendeley(
            &db,
            Some(&db_file),
            None,
            &MendeleyImportOptions {
                path: tmp.0.join("nope.sqlite").to_string_lossy().into_owned(),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err404, CoreError::Http { status: 404, .. }));

        let m_path = tmp.0.join("lib60.sqlite").to_string_lossy().into_owned();
        {
            let m = RusqliteBackend::open_file(&m_path).unwrap();
            m.execute_batch("PRAGMA synchronous = OFF; BEGIN;").unwrap();
            m.execute_batch(
                "CREATE TABLE Documents (id INTEGER PRIMARY KEY, uuid TEXT, type TEXT, title TEXT, abstract TEXT, year TEXT, month TEXT, day TEXT,
                    publication TEXT, volume TEXT, issue TEXT, pages TEXT, doi TEXT, isbn TEXT, issn TEXT, publisher TEXT, city TEXT, country TEXT,
                    note TEXT, added TEXT, modified TEXT, inTrash TEXT, favourite TEXT, citationKey TEXT, pmid TEXT);
                 CREATE TABLE DocumentFolders (documentId INTEGER, folderId INTEGER);
                 CREATE TABLE Folders (id INTEGER PRIMARY KEY, name TEXT, parentId INTEGER, groupId INTEGER);",
            ).unwrap();
            m.execute(
                "INSERT INTO Documents VALUES (1, '{AAAAAAAA-1111-2222-3333-444444444444}', 'Book', 'Many folders', '', '2001', '', '', '', '', '', '', '', NULL, NULL, '', '', '', '', '1', '1', 'false', 'false', '', '')",
                &[],
            ).unwrap();
            for i in 1..=60 {
                m.execute(
                    "INSERT INTO Folders VALUES (?, ?, -1, 0)",
                    &[
                        SqlValue::Integer(100 + i),
                        SqlValue::Text(format!("Folder {i}")),
                    ],
                )
                .unwrap();
                m.execute(
                    "INSERT INTO DocumentFolders VALUES (1, ?)",
                    &[SqlValue::Integer(100 + i)],
                )
                .unwrap();
            }
            m.execute_batch("COMMIT;").unwrap();
        }
        let res = import_mendeley(
            &db,
            Some(&db_file),
            None,
            &MendeleyImportOptions {
                path: m_path,
                collection_name: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(res.created, 1);
        assert!(res.errors.is_empty());
        let cnt = db
            .query_rows("SELECT count(*) AS n FROM collection_items", &[])
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(cnt, 60);
    }

    #[test]
    fn note_markup_and_file_urls_convert_like_the_old_importer() {
        assert_eq!(
            convert_note("a<br  />b<m:bold>c</m:bold><m:linebreak></m:linebreak>"),
            "a<br/>\nb<b>c</b><br/>"
        );
        let drive = if cfg!(windows) {
            "C:\\Mendeley\\My Paper.pdf"
        } else {
            "C:/Mendeley/My Paper.pdf"
        };
        assert_eq!(
            file_url_to_path("file:///C:/Mendeley/My%20Paper.pdf").as_deref(),
            Some(drive)
        );
        assert_eq!(
            file_url_to_path("file:/C:/Mendeley/My%20Paper.pdf").as_deref(),
            Some(drive)
        );
        assert_eq!(
            file_url_to_path("file://localhost/home/u/a.pdf").as_deref(),
            Some("/home/u/a.pdf")
        );
        let share = file_url_to_path("file://server/share/a.pdf");
        if cfg!(windows) {
            assert_eq!(share.as_deref(), Some("\\\\server\\share\\a.pdf"));
        } else {
            assert_eq!(share, None);
        }
        assert_eq!(file_url_to_path("/plain/path"), None);
    }

    #[test]
    fn import_mendeley_pdf_highlights_rects_and_sticky_notes() {
        let tmp = TempDir::new("zn-mann");
        let m_path = build_mendeley_fixture(&tmp.0);
        {
            let m = RusqliteBackend::open_file(&m_path).unwrap();
            m.execute_batch(
                "BEGIN;
                 CREATE TABLE FileHighlights (
                     id INTEGER PRIMARY KEY,
                     author TEXT,
                     uuid TEXT,
                     documentId INTEGER,
                     fileHash TEXT,
                     createdTime TEXT,
                     unlinked TEXT,
                     color TEXT
                 );
                 CREATE TABLE FileHighlightRects (
                     id INTEGER PRIMARY KEY,
                     highlightId INTEGER,
                     page INTEGER,
                     x1 REAL,
                     y1 REAL,
                     x2 REAL,
                     y2 REAL
                 );
                 CREATE TABLE FileNotes (
                     id INTEGER PRIMARY KEY,
                     author TEXT,
                     uuid TEXT,
                     documentId INTEGER,
                     fileHash TEXT,
                     page INTEGER,
                     x REAL,
                     y REAL,
                     note TEXT,
                     createdTime TEXT,
                     modifiedTime TEXT,
                     color TEXT,
                     unlinked TEXT
                 );
                 -- Multi-rect highlight on page 2 with Qt #AARRGGBB color
                 INSERT INTO FileHighlights VALUES
                     (101, 'Jane Smith', 'hl-1', 1, 'hash1', '2021-04-12T09:30:00Z', 'false', '#fffff59d'),
                     (102, 'Jane Smith', 'hl-2', 1, 'hash1', '2021-04-12T09:31:00Z', 'true', '#ffd400'),
                     (103, 'Jane Smith', 'hl-3', 1, 'missing-hash', '2021-04-12T09:32:00Z', 'false', 'blue');
                 INSERT INTO FileHighlightRects VALUES
                     (1, 101, 2, 72.0, 620.0, 240.0, 634.0),
                     (2, 101, 2, 260.0, 600.0, 72.0, 612.0),
                     (3, 102, 1, 10.0, 10.0, 50.0, 20.0),
                     (4, 103, 1, 10.0, 10.0, 50.0, 20.0);
                 -- Sticky note on page 3 + unlinked sticky note (must be skipped)
                 INSERT INTO FileNotes VALUES
                     (201, 'Jane Smith', 'fn-1', 1, 'hash1', 3, 120.5, 450.25, 'Check statistical power<m:linebreak></m:linebreak>in Table 2', '2021-04-12 10:00:00', '2021-04-12 10:15:00', 'blue', 'false'),
                     (202, 'Jane Smith', 'fn-2', 1, 'hash1', 1, 10.0, 20.0, 'Deleted sticky note', '2021-04-12 10:00:00', NULL, NULL, 'true');
                 COMMIT;",
            )
            .unwrap();
        }

        let db_file = tmp.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();

        let res = import_mendeley(
            &db,
            Some(&db_file),
            None,
            &MendeleyImportOptions {
                path: m_path,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(res.created, 2);
        assert_eq!(res.attachments, 2);
        assert_eq!(res.annotations, 2, "expected 1 highlight + 1 sticky note");
        assert!(res.errors.is_empty(), "unexpected errors: {:?}", res.errors);

        // Locate the imported PDF attachment key
        let att_rows = db
            .query_rows(
                "SELECT item_key FROM attachments WHERE link_mode = 'imported_file'",
                &[],
            )
            .unwrap();
        assert_eq!(att_rows.len(), 1);
        let att_key = att_rows[0].get_str("item_key").unwrap().to_owned();

        let anns = zn_db::db::annotations::get_annotations(&db, &att_key).unwrap();
        assert_eq!(anns.len(), 2);

        let hl = anns
            .iter()
            .find(|a| a.get("type").and_then(Value::as_str) == Some("highlight"))
            .expect("highlight annotation");
        assert_eq!(hl["color"], "#fff59d");
        assert_eq!(hl["authorName"], "Jane Smith");
        assert_eq!(hl["pageLabel"], "2");
        assert_eq!(hl["dateModified"], "2021-04-12T09:30:00Z");
        assert_eq!(hl["position"]["pageIndex"], 1);
        let hl_rects = hl["position"]["rects"].as_array().unwrap();
        assert_eq!(hl_rects.len(), 2);
        // Sorted top-to-bottom: y=620..634 first, then normalized [72, 600, 260, 612]
        assert_eq!(hl_rects[0], serde_json::json!([72.0, 620.0, 240.0, 634.0]));
        assert_eq!(hl_rects[1], serde_json::json!([72.0, 600.0, 260.0, 612.0]));

        let note = anns
            .iter()
            .find(|a| a.get("type").and_then(Value::as_str) == Some("note"))
            .expect("sticky note annotation");
        assert_eq!(note["color"], "#2ea8e5");
        assert_eq!(note["authorName"], "Jane Smith");
        assert_eq!(note["pageLabel"], "3");
        assert_eq!(note["dateModified"], "2021-04-12T10:15:00Z");
        assert_eq!(note["comment"], "Check statistical power\nin Table 2");
        assert_eq!(note["position"]["pageIndex"], 2);
        assert_eq!(
            note["position"]["rects"],
            serde_json::json!([[120.5, 450.25, 140.5, 470.25]])
        );
    }
}
