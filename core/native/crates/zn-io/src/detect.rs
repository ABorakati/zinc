/// Detect the import format of bibliographic text (`bibtex`, `ris`, `csljson`, `pubmed-nbib`, `endnote-xml`, `rdf`, `mods`, `enw`, `csv`).
/// Exact port of `detectFormat` in `core/src/io/import.ts` extended with Refer/EndNote Tagged (`enw`) and CSV (`csv`).
pub fn detect_format(text: &str) -> Option<&'static str> {
    let t = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    if t.is_empty() {
        return None;
    }

    if t.starts_with('<') {
        let head = slice_chars(t, 5000);
        if has_ns_tag(head, "mods", Some("Collection")) || head.contains("loc.gov/mods") {
            return Some("mods");
        }
        if has_ns_tag(head, "RDF", None) || head.contains("rdf-syntax-ns#") {
            return Some("rdf");
        }
        if has_endnote_xml_tag(head) {
            return Some("endnote-xml");
        }
        return None;
    }

    if t.starts_with('[') || t.starts_with('{') {
        if serde_json::from_str::<serde_json::Value>(t).is_ok() {
            return Some("csljson");
        }
        // maybe BibTeX with a leading brace comment; fall through
    }

    if is_ris(t) {
        return Some("ris");
    }
    if is_pubmed_nbib(t) {
        return Some("pubmed-nbib");
    }
    if is_bibtex(t) {
        return Some("bibtex");
    }
    if is_enw(t) {
        return Some("enw");
    }
    if is_csv(t) {
        return Some("csv");
    }
    None
}

fn slice_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Matches `/<(?:\w+:)?<name>(?:<opt_suffix>)?[\s>]/`.
fn has_ns_tag(head: &str, name: &str, opt_suffix: Option<&str>) -> bool {
    let bytes = head.as_bytes();
    let mut i = 0;
    while let Some(rel) = head[i..].find('<') {
        let pos = i + rel + 1;
        let mut p = pos;
        // Optional `\w+:`
        let prefix_start = p;
        while p < bytes.len() && is_word_byte(bytes[p]) {
            p += 1;
        }
        let after_lt = if p > prefix_start && p < bytes.len() && bytes[p] == b':' {
            p + 1
        } else {
            pos
        };
        if head[after_lt..].starts_with(name) {
            let mut end = after_lt + name.len();
            if let Some(sfx) = opt_suffix {
                if head[end..].starts_with(sfx) {
                    end += sfx.len();
                }
            }
            if end < bytes.len() {
                if bytes[end] == b'>' {
                    return true;
                }
                if let Some(ch) = head[end..].chars().next() {
                    if ch.is_whitespace() || ch == '\u{FEFF}' {
                        return true;
                    }
                }
            }
        }
        i = pos;
    }
    false
}

/// Matches `/<records?\b|<xml\b|<ref-type\b/i`.
fn has_endnote_xml_tag(head: &str) -> bool {
    let bytes = head.as_bytes();
    let mut i = 0;
    while let Some(rel) = head[i..].find('<') {
        let pos = i + rel + 1;
        let rest_bytes = &bytes[pos..];
        for kw in [b"records".as_slice(), b"record", b"xml", b"ref-type"] {
            if rest_bytes.len() >= kw.len() && rest_bytes[..kw.len()].eq_ignore_ascii_case(kw) {
                let end = pos + kw.len();
                if end >= bytes.len() || !is_word_byte(bytes[end]) {
                    return true;
                }
            }
        }
        i = pos;
    }
    false
}

/// Matches `/^TY {1,2}- ?\S/m`.
fn is_ris(t: &str) -> bool {
    for line in t.split('\n') {
        let b = line.as_bytes();
        if !b.starts_with(b"TY") {
            continue;
        }
        let mut p = 2;
        if p < b.len() && b[p] == b' ' {
            p += 1;
        } else {
            continue;
        }
        if p < b.len() && b[p] == b' ' {
            p += 1;
        }
        if p >= b.len() || b[p] != b'-' {
            continue;
        }
        p += 1;
        if p < b.len() && b[p] == b' ' {
            p += 1;
        }
        if let Some(ch) = line[p..].chars().next() {
            if !ch.is_whitespace() && ch != '\u{FEFF}' {
                return true;
            }
        }
    }
    false
}

/// Matches `/^PMID- ?\d+/m` or (`/^TI {2}- /m` and `/^(FAU|JT|DP|AU) {1,2}- /m`).
fn is_pubmed_nbib(t: &str) -> bool {
    let mut has_ti = false;
    let mut has_pub_tag = false;
    for line in t.split('\n') {
        let b = line.as_bytes();
        if b.starts_with(b"PMID-") {
            let mut p = 5;
            if p < b.len() && b[p] == b' ' {
                p += 1;
            }
            if p < b.len() && b[p].is_ascii_digit() {
                return true;
            }
        }
        if b.starts_with(b"TI  - ") {
            has_ti = true;
            if has_pub_tag {
                return true;
            }
        }
        for tag in ["FAU", "JT", "DP", "AU"] {
            if line.starts_with(tag) {
                let mut p = tag.len();
                if p < b.len() && b[p] == b' ' {
                    p += 1;
                } else {
                    continue;
                }
                if p < b.len() && b[p] == b' ' {
                    p += 1;
                }
                if p + 1 < b.len() && b[p] == b'-' && b[p + 1] == b' ' {
                    has_pub_tag = true;
                    if has_ti {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Matches `/(^|\n)\s*@[A-Za-z]+\s*[{(]/`.
fn is_bibtex(t: &str) -> bool {
    let bytes = t.as_bytes();
    let mut pos = 0;
    loop {
        // Check from line start `pos`
        let mut p = pos;
        while p < bytes.len() {
            let ch = t[p..].chars().next().unwrap();
            if ch.is_whitespace() || ch == '\u{FEFF}' {
                p += ch.len_utf8();
            } else {
                break;
            }
        }
        if p < bytes.len() && bytes[p] == b'@' {
            let mut q = p + 1;
            let name_start = q;
            while q < bytes.len() && bytes[q].is_ascii_alphabetic() {
                q += 1;
            }
            if q > name_start {
                while q < bytes.len() {
                    let ch = t[q..].chars().next().unwrap();
                    if ch.is_whitespace() || ch == '\u{FEFF}' {
                        q += ch.len_utf8();
                    } else {
                        break;
                    }
                }
                if q < bytes.len() && (bytes[q] == b'{' || bytes[q] == b'(') {
                    return true;
                }
            }
        }
        match t[pos..].find('\n') {
            Some(rel) => pos += rel + 1,
            None => break,
        }
    }
    false
}

/// Detect Refer / EndNote Tagged (`.enw`) text: requires a `%0 ` or `%T ` tag line plus at least
/// one additional known Refer/EndNote tag line to avoid false positives on LaTeX comments.
fn is_enw(t: &str) -> bool {
    let mut has_anchor = false;
    let mut tag_lines = 0usize;
    for raw_line in t.split('\n').take(120) {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let b = line.as_bytes();
        if b.len() >= 4 && b[0] == b'%' && (b[2] == b' ' || b[2] == b'\t') {
            let tag = b[1];
            let known = matches!(
                tag,
                b'0' | b'T'
                    | b'A'
                    | b'E'
                    | b'D'
                    | b'J'
                    | b'B'
                    | b'V'
                    | b'N'
                    | b'P'
                    | b'I'
                    | b'C'
                    | b'R'
                    | b'@'
                    | b'U'
                    | b'X'
                    | b'K'
                    | b'Z'
                    | b'O'
                    | b'>'
                    | b'S'
                    | b'F'
                    | b'L'
                    | b'M'
                    | b'G'
                    | b'Y'
                    | b'?'
                    | b'7'
                    | b'8'
                    | b'9'
            );
            if known && line[3..].chars().any(|c| !c.is_whitespace() && c != '\u{FEFF}') {
                if tag == b'0' || tag == b'T' {
                    has_anchor = true;
                }
                tag_lines += 1;
                if has_anchor && tag_lines >= 2 {
                    return true;
                }
            }
        }
    }
    false
}

fn parse_first_csv_header_row(t: &str) -> Vec<String> {
    let mut cols = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = t.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(ch);
            }
        } else {
            match ch {
                '"' if cur.is_empty() => in_quotes = true,
                ',' => cols.push(std::mem::take(&mut cur)),
                '\r' | '\n' => break,
                _ => cur.push(ch),
            }
        }
    }
    cols.push(cur);
    cols
}

fn is_known_bib_csv_header(raw: &str) -> bool {
    let mut norm = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() || ch == '_' || ch == '-' {
            if !norm.is_empty() && !prev_space {
                norm.push(' ');
                prev_space = true;
            }
        } else {
            prev_space = false;
            for lc in ch.to_lowercase() {
                norm.push(lc);
            }
        }
    }
    matches!(
        norm.trim_end(),
        "key"
            | "item type"
            | "reference type"
            | "publication type"
            | "publication year"
            | "year"
            | "author"
            | "authors"
            | "author(s)"
            | "title"
            | "article title"
            | "document title"
            | "publication title"
            | "journal"
            | "journal name"
            | "journal title"
            | "book title"
            | "isbn"
            | "issn"
            | "doi"
            | "url"
            | "abstract note"
            | "abstract"
            | "date"
            | "pages"
            | "issue"
            | "volume"
            | "publisher"
            | "tags"
            | "manual tags"
            | "automatic tags"
            | "keywords"
            | "file attachments"
            | "link attachments"
            | "notes"
            | "collections"
    )
}

/// Detect bibliographic CSV text by requiring a comma-separated header row with at least two
/// recognized bibliographic column names and at least one non-empty data row.
fn is_csv(t: &str) -> bool {
    let head = slice_chars(t, 4096);
    if !head.contains(',') {
        return false;
    }
    let headers = parse_first_csv_header_row(head);
    if headers.len() < 2 {
        return false;
    }
    let known_count = headers.iter().filter(|h| is_known_bib_csv_header(h)).count();
    if known_count < 2 {
        return false;
    }
    // Require a title or item-type or author or doi column among the known headers
    let has_core = headers.iter().any(|h| {
        let low = h.trim().to_ascii_lowercase();
        matches!(
            low.as_str(),
            "title"
                | "article title"
                | "document title"
                | "item type"
                | "reference type"
                | "author"
                | "authors"
                | "doi"
        )
    });
    if !has_core {
        return false;
    }
    // Ensure there is at least one non-empty line after the header row.
    t.split('\n').skip(1).any(|l| !l.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_formats_from_io_tests() {
        assert_eq!(detect_format("@book{a, title={x}}"), Some("bibtex"));
        assert_eq!(detect_format("  \n@misc{a,\n"), Some("bibtex"));
        assert_eq!(detect_format("TY  - GEN\nTI  - x\nER  - "), Some("ris"));
        assert_eq!(detect_format("[{\"id\":\"a\",\"type\":\"book\"}]"), Some("csljson"));
        assert_eq!(
            detect_format("<?xml version='1.0'?><xml><records></records></xml>"),
            Some("endnote-xml")
        );
        assert_eq!(detect_format("hello world"), None);
        assert_eq!(detect_format(""), None);
        assert_eq!(detect_format("   \u{FEFF}  "), None);
    }

    #[test]
    fn detects_pubmed_mods_rdf_and_bom() {
        assert_eq!(
            detect_format("\u{FEFF}PMID- 31452104\nTI  - Title\n"),
            Some("pubmed-nbib")
        );
        assert_eq!(detect_format("TI  - Title\nFAU - Smith, J\n"), Some("pubmed-nbib"));
        assert_eq!(
            detect_format("<?xml version=\"1.0\"?><modsCollection xmlns=\"http://www.loc.gov/mods/v3\"></modsCollection>"),
            Some("mods")
        );
        assert_eq!(detect_format("<mods><titleInfo><title>A</title></titleInfo></mods>"), Some("mods"));
        assert_eq!(
            detect_format("<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"></rdf:RDF>"),
            Some("rdf")
        );
    }

    #[test]
    fn bibtex_with_leading_brace_comment_falls_through() {
        assert_eq!(detect_format("{leading comment}\n@article{k, title={T}}"), Some("bibtex"));
    }

    #[test]
    fn fuzz_utf8_no_panic() {
        for s in ["\0\u{FEFF}", "<", "{", "[", "TY  - \r\n", "<mods\u{1F600}>", "🦀\n@a{"] {
            let _ = detect_format(s);
        }
    }
}
