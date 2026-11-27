use serde_json::{Map, Value};

use crate::util::js_trim;

/// Container fields in priority order (Zotero's own field names; the first non-empty one wins).
pub const VENUE_FIELDS: &[&str] = &[
    "publicationTitle",
    "bookTitle",
    "proceedingsTitle",
    "websiteTitle",
    "blogTitle",
    "forumTitle",
    "encyclopediaTitle",
    "dictionaryTitle",
    "programTitle",
    "university",
    "publisher",
];

#[derive(Clone, Copy)]
enum DoiRule {
    None,
    Prefix(&'static str),
    MedRxiv,
    BioRxiv,
}

struct ServerRule {
    name: &'static str,
    host: &'static str,
    allow_subdomains: bool,
    doi: DoiRule,
    id_prefix: Option<&'static str>,
}

const SERVERS: &[ServerRule] = &[
    ServerRule {
        name: "arXiv",
        host: "arxiv.org",
        allow_subdomains: true,
        doi: DoiRule::Prefix("10.48550/"),
        id_prefix: Some("arxiv:"),
    },
    ServerRule {
        name: "medRxiv",
        host: "medrxiv.org",
        allow_subdomains: true,
        doi: DoiRule::MedRxiv,
        id_prefix: None,
    },
    ServerRule {
        name: "bioRxiv",
        host: "biorxiv.org",
        allow_subdomains: true,
        doi: DoiRule::BioRxiv,
        id_prefix: None,
    },
    ServerRule {
        name: "SSRN",
        host: "ssrn.com",
        allow_subdomains: true,
        doi: DoiRule::Prefix("10.2139/ssrn"),
        id_prefix: None,
    },
    ServerRule {
        name: "Research Square",
        host: "researchsquare.com",
        allow_subdomains: true,
        doi: DoiRule::Prefix("10.21203/"),
        id_prefix: None,
    },
    ServerRule {
        name: "ChemRxiv",
        host: "chemrxiv.org",
        allow_subdomains: true,
        doi: DoiRule::Prefix("10.26434/"),
        id_prefix: None,
    },
    ServerRule {
        name: "TechRxiv",
        host: "techrxiv.org",
        allow_subdomains: true,
        doi: DoiRule::Prefix("10.36227/"),
        id_prefix: None,
    },
    ServerRule {
        name: "Preprints.org",
        host: "preprints.org",
        allow_subdomains: true,
        doi: DoiRule::Prefix("10.20944/"),
        id_prefix: None,
    },
    ServerRule {
        name: "Authorea",
        host: "authorea.com",
        allow_subdomains: true,
        doi: DoiRule::Prefix("10.22541/"),
        id_prefix: None,
    },
    ServerRule {
        name: "PsyArXiv",
        host: "psyarxiv.com",
        allow_subdomains: false,
        doi: DoiRule::Prefix("10.31234/"),
        id_prefix: None,
    },
    ServerRule {
        name: "SocArXiv",
        host: "socarxiv.org",
        allow_subdomains: false,
        doi: DoiRule::Prefix("10.31235/"),
        id_prefix: None,
    },
    ServerRule {
        name: "OSF Preprints",
        host: "osf.io",
        allow_subdomains: true,
        doi: DoiRule::Prefix("10.31219/"),
        id_prefix: None,
    },
    ServerRule {
        name: "Qeios",
        host: "qeios.com",
        allow_subdomains: true,
        doi: DoiRule::Prefix("10.32388/"),
        id_prefix: None,
    },
    ServerRule {
        name: "SciELO Preprints",
        host: "preprints.scielo.org",
        allow_subdomains: false,
        doi: DoiRule::None,
        id_prefix: None,
    },
    ServerRule {
        name: "Zenodo",
        host: "zenodo.org",
        allow_subdomains: true,
        doi: DoiRule::Prefix("10.5281/zenodo"),
        id_prefix: None,
    },
];

fn field_str<'a>(data: &'a Map<String, Value>, key: &str) -> &'a str {
    data.get(key)
        .and_then(Value::as_str)
        .map(js_trim)
        .unwrap_or("")
}

/// Extract lowercased hostname matching WHATWG `new URL(url).hostname.toLowerCase()`, or `""` on invalid URL.
fn host_of(url: &str) -> String {
    let trimmed = url.trim_matches(|c: char| c <= ' ');
    let Some(colon) = trimmed.find(':') else {
        return String::new();
    };
    let scheme = &trimmed[..colon];
    let mut scheme_chars = scheme.bytes();
    let Some(first) = scheme_chars.next() else {
        return String::new();
    };
    if !first.is_ascii_alphabetic()
        || !scheme_chars.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return String::new();
    }
    let scheme_lower = scheme.to_ascii_lowercase();
    let after_colon = &trimmed[colon + 1..];

    let is_special = matches!(scheme_lower.as_str(), "http" | "https" | "ws" | "wss" | "ftp");
    let authority_start = if is_special {
        // Special schemes treat `/` and `\` after `:` as authority delimiters; require at least one if no `//`?
        // Actually `new URL("http:arxiv.org")` parses `arxiv.org` as host.
        after_colon.trim_start_matches(['/', '\\'])
    } else if scheme_lower == "file" {
        return String::new();
    } else if let Some(rest) = after_colon.strip_prefix("//") {
        rest
    } else {
        return String::new();
    };

    let authority_end = authority_start
        .find(|c: char| {
            if is_special {
                matches!(c, '/' | '\\' | '?' | '#')
            } else {
                matches!(c, '/' | '?' | '#')
            }
        })
        .unwrap_or(authority_start.len());
    let authority = &authority_start[..authority_end];
    if authority.is_empty() {
        return String::new();
    }

    // Strip userinfo (everything up to the last `@`).
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    if hostport.is_empty() {
        return String::new();
    }

    // IPv6 literals `[...]` will never match a preprint server hostname.
    if hostport.starts_with('[') {
        return String::new();
    }

    let (host, port_opt) = match hostport.find(':') {
        Some(idx) => (&hostport[..idx], Some(&hostport[idx + 1..])),
        None => (hostport, None),
    };
    if host.is_empty() {
        return String::new();
    }
    if let Some(port) = port_opt {
        if !port.is_empty() {
            if !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().is_err() {
                return String::new();
            }
        }
    }

    // Reject forbidden host code points.
    if host.chars().any(|c| {
        matches!(
            c,
            '\0' | '\t' | '\n' | '\r' | ' ' | '#' | '/' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '^' | '|'
        )
    }) {
        return String::new();
    }

    host.to_lowercase()
}

fn host_matches(host: &str, expected: &str, allow_subdomains: bool) -> bool {
    if host == expected {
        return true;
    }
    if allow_subdomains && host.len() > expected.len() + 1 && host.ends_with(expected) {
        return host.as_bytes()[host.len() - expected.len() - 1] == b'.';
    }
    false
}

/// Strip `^(https?:\/\/)?(dx\.)?doi\.org\/` (case-insensitive) and lowercase.
fn normalize_doi_field(raw: &str) -> String {
    let lower = raw.to_lowercase();
    let mut s = lower.as_str();
    if let Some(r) = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")) {
        s = r;
    }
    if let Some(r) = s.strip_prefix("dx.") {
        s = r;
    }
    if let Some(r) = s.strip_prefix("doi.org/") {
        r.to_owned()
    } else {
        lower
    }
}

/// Match `/^10\.1101\/\d{4}\.\d{2}\.\d{2}\.\d{8}/`.
fn is_medrxiv_doi(doi: &str) -> bool {
    let Some(rest) = doi.strip_prefix("10.1101/") else {
        return false;
    };
    let b = rest.as_bytes();
    b.len() >= 19
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'.'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'.'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b'.'
        && b[11..19].iter().all(u8::is_ascii_digit)
}

/// Match `/^10\.1101\/(\d{4}\.\d{2}\.\d{2}\.)?\d{6}(v\d+)?$/`.
fn is_biorxiv_doi(doi: &str) -> bool {
    let Some(rest) = doi.strip_prefix("10.1101/") else {
        return false;
    };
    let b = rest.as_bytes();
    let after_date = if b.len() >= 11
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'.'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'.'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b'.'
    {
        &b[11..]
    } else {
        b
    };
    if after_date.len() < 6 || !after_date[0..6].iter().all(u8::is_ascii_digit) {
        return false;
    }
    let tail = &after_date[6..];
    if tail.is_empty() {
        return true;
    }
    tail.len() >= 2 && tail[0] == b'v' && tail[1..].iter().all(u8::is_ascii_digit)
}

fn doi_matches(doi: &str, rule: DoiRule) -> bool {
    match rule {
        DoiRule::None => false,
        DoiRule::Prefix(p) => doi.starts_with(p),
        DoiRule::MedRxiv => is_medrxiv_doi(doi),
        DoiRule::BioRxiv => is_biorxiv_doi(doi),
    }
}

/// The preprint server an item is on, or `None` when it cannot be told from its URL, archive ID or DOI.
pub fn preprint_server(data: &Map<String, Value>) -> Option<&'static str> {
    let url = field_str(data, "url");
    let host = host_of(url);
    let doi_raw = {
        let d = field_str(data, "DOI");
        if d.is_empty() { url } else { d }
    };
    let doi = if doi_raw.is_empty() {
        String::new()
    } else {
        normalize_doi_field(doi_raw)
    };
    let id = field_str(data, "archiveID");

    for s in SERVERS {
        let h_ok = !host.is_empty() && host_matches(&host, s.host, s.allow_subdomains);
        let id_ok = !id.is_empty()
            && s.id_prefix
                .is_some_and(|p| id.len() >= p.len() && id.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes()));
        let d_ok = !doi.is_empty() && doi_matches(&doi, s.doi);
        if h_ok || id_ok || d_ok {
            return Some(s.name);
        }
    }
    None
}

pub fn preprint_server_value(data: &Value) -> Option<&'static str> {
    data.as_object().and_then(preprint_server)
}

/// Venue text for an item's data (Web API JSON or Zotero's raw field map), or `None`.
pub fn venue_of(data: &Map<String, Value>, item_type: Option<&str>) -> Option<String> {
    let resolved_type = item_type.unwrap_or_else(|| field_str(data, "itemType"));
    if resolved_type == "preprint" {
        if let Some(s) = preprint_server(data) {
            return Some(s.to_owned());
        }
        let repo = field_str(data, "repository");
        if !repo.is_empty() {
            return Some(repo.to_owned());
        }
        let pub_field = field_str(data, "publisher");
        if !pub_field.is_empty() {
            return Some(pub_field.to_owned());
        }
        return None;
    }

    for &f in VENUE_FIELDS {
        let v = field_str(data, f);
        if !v.is_empty() {
            return Some(v.to_owned());
        }
    }
    let repo = field_str(data, "repository");
    if repo.is_empty() {
        None
    } else {
        Some(repo.to_owned())
    }
}

pub fn venue_of_value(data: &Value, item_type: Option<&str>) -> Option<String> {
    data.as_object().and_then(|m| venue_of(m, item_type))
}

/// JSON wrapper for `preprint_server`: returns JSON string (`"arXiv"`) or `"null"`.
pub fn preprint_server_json(data_json: &str) -> String {
    let val: Value = match serde_json::from_str(data_json) {
        Ok(v) => v,
        Err(_) => return "null".to_owned(),
    };
    serde_json::to_string(&preprint_server_value(&val)).unwrap_or_else(|_| "null".to_owned())
}

/// JSON wrapper for `venue_of`: returns JSON string (`"Nature"`) or `"null"`.
pub fn venue_of_json(data_json: &str, item_type: Option<&str>) -> String {
    let val: Value = match serde_json::from_str(data_json) {
        Ok(v) => v,
        Err(_) => return "null".to_owned(),
    };
    serde_json::to_string(&venue_of_value(&val, item_type)).unwrap_or_else(|_| "null".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preprints_recognized_from_url_archive_id_or_doi() {
        assert_eq!(
            venue_of_value(
                &json!({ "itemType": "preprint", "repository": "arXiv", "archiveID": "arXiv:1706.03762", "url": "http://arxiv.org/abs/1706.03762" }),
                None
            )
            .as_deref(),
            Some("arXiv")
        );
        assert_eq!(
            venue_of_value(
                &json!({ "itemType": "preprint", "archiveID": "arXiv:2311.08526", "DOI": "10.48550/arXiv.2311.08526" }),
                None
            )
            .as_deref(),
            Some("arXiv")
        );
        assert_eq!(
            venue_of_value(
                &json!({ "itemType": "preprint", "repository": "Transplantation", "url": "http://medrxiv.org/lookup/doi/10.1101/2024.11.01.24316601" }),
                None
            )
            .as_deref(),
            Some("medRxiv")
        );
        assert_eq!(
            venue_of_value(
                &json!({ "itemType": "preprint", "url": "https://doi.org/10.1101/2023.08.31.23294924", "DOI": "10.1101/2023.08.31.23294924" }),
                None
            )
            .as_deref(),
            Some("medRxiv")
        );
        assert_eq!(
            venue_of_value(
                &json!({ "itemType": "preprint", "repository": "Bioinformatics", "url": "http://biorxiv.org/lookup/doi/10.1101/2022.08.31.506101" }),
                None
            )
            .as_deref(),
            Some("bioRxiv")
        );
        assert_eq!(
            venue_of_value(&json!({ "itemType": "preprint", "DOI": "10.1101/2022.08.31.506101" }), None).as_deref(),
            Some("bioRxiv")
        );
        assert_eq!(
            venue_of_value(
                &json!({ "itemType": "preprint", "repository": "SSRN", "url": "https://www.ssrn.com/abstract=4605366" }),
                None
            )
            .as_deref(),
            Some("SSRN")
        );
        assert_eq!(
            venue_of_value(
                &json!({ "itemType": "preprint", "repository": "In Review", "DOI": "10.21203/rs.3.rs-4611820/v1" }),
                None
            )
            .as_deref(),
            Some("Research Square")
        );
    }

    #[test]
    fn unknown_server_falls_back_to_repository() {
        assert_eq!(
            venue_of_value(
                &json!({ "itemType": "preprint", "repository": "Some Archive", "url": "https://example.org/p/1" }),
                None
            )
            .as_deref(),
            Some("Some Archive")
        );
        assert_eq!(venue_of_value(&json!({ "itemType": "preprint" }), None), None);
        assert_eq!(preprint_server_value(&json!({ "url": "not a url" })), None);
    }

    #[test]
    fn other_items_keep_container_order() {
        assert_eq!(
            venue_of_value(&json!({ "itemType": "journalArticle", "publicationTitle": "Nature" }), None).as_deref(),
            Some("Nature")
        );
        assert_eq!(
            venue_of_value(&json!({ "itemType": "bookSection", "bookTitle": "Textbook" }), None).as_deref(),
            Some("Textbook")
        );
        assert_eq!(
            venue_of_value(&json!({ "itemType": "thesis", "university": "KCL" }), None).as_deref(),
            Some("KCL")
        );
        assert_eq!(
            venue_of_value(
                &json!({ "itemType": "journalArticle", "publicationTitle": "Nature", "url": "https://arxiv.org/abs/1" }),
                None
            )
            .as_deref(),
            Some("Nature")
        );
    }

    #[test]
    fn lookalike_hosts_never_match_preprint_server() {
        let hosts = ["arxiv.org", "medrxiv.org", "biorxiv.org", "ssrn.com", "zenodo.org", "osf.io"];
        let prefixes = ["evil", "x-", "-", "my"];
        let suffixes = [".evil.com", ".example", ".org.evil.org"];
        for host in hosts {
            for pre in prefixes {
                for post in suffixes {
                    for url in [
                        format!("https://{pre}{host}/a"),
                        format!("https://{host}{post}/a"),
                        format!("https://example.org/{host}/a"),
                        format!("https://example.org/?u={host}"),
                        format!("https://{host}@evil.example/a"),
                    ] {
                        assert_eq!(preprint_server_value(&json!({ "url": url })), None, "url={url}");
                    }
                }
            }
        }
        // Exact-host-only servers reject subdomains
        assert_eq!(
            preprint_server_value(&json!({ "url": "https://sub.psyarxiv.com/abc" })),
            None
        );
        assert_eq!(
            preprint_server_value(&json!({ "url": "https://psyarxiv.com/abc" })),
            Some("PsyArXiv")
        );
        assert_eq!(
            preprint_server_value(&json!({ "url": "https://sub.socarxiv.org/abc" })),
            None
        );
        assert_eq!(
            preprint_server_value(&json!({ "url": "https://preprints.scielo.org/abc" })),
            Some("SciELO Preprints")
        );
    }

    #[test]
    fn all_servers_and_fuzz_invariants() {
        assert_eq!(
            preprint_server_value(&json!({ "DOI": "10.26434/chemrxiv-2023" })),
            Some("ChemRxiv")
        );
        assert_eq!(
            preprint_server_value(&json!({ "DOI": "10.36227/techrxiv.123" })),
            Some("TechRxiv")
        );
        assert_eq!(
            preprint_server_value(&json!({ "DOI": "10.20944/preprints2023" })),
            Some("Preprints.org")
        );
        assert_eq!(
            preprint_server_value(&json!({ "DOI": "10.22541/au.123" })),
            Some("Authorea")
        );
        assert_eq!(
            preprint_server_value(&json!({ "DOI": "10.31234/osf.io/abc" })),
            Some("PsyArXiv")
        );
        assert_eq!(
            preprint_server_value(&json!({ "DOI": "10.31235/osf.io/abc" })),
            Some("SocArXiv")
        );
        assert_eq!(
            preprint_server_value(&json!({ "DOI": "10.31219/osf.io/abc" })),
            Some("OSF Preprints")
        );
        assert_eq!(
            preprint_server_value(&json!({ "DOI": "10.32388/abc" })),
            Some("Qeios")
        );
        assert_eq!(
            preprint_server_value(&json!({ "DOI": "10.5281/zenodo.12345" })),
            Some("Zenodo")
        );

        assert_eq!(
            venue_of_json(r#"{"itemType":"journalArticle","publicationTitle":"  Nature  "}"#, None),
            "\"Nature\""
        );
        assert_eq!(preprint_server_json("not json"), "null");

        // Arbitrary non-string values and junk URLs never panic
        let junk = json!({
            "itemType": 123,
            "publicationTitle": "   ",
            "bookTitle": ["x"],
            "url": "https://\0\n\r@evil.com:999999/a",
            "DOI": true,
        });
        assert_eq!(venue_of_value(&junk, None), None);
        assert_eq!(venue_of_value(&junk, Some("")), None);
    }
}
