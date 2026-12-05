use std::collections::{HashMap, HashSet};

use super::common::{
    creator_type_for, get_schema, is_issn, is_valid_doi_start, parse_name,
    replace_hyphen_runs_with_endash, text_to_note_html, write_json_str,
    write_parsed_item_full_json, AttachmentEntry, CreatorEntry, FieldVal, ItemFields,
    ItemTypeSchema,
};
use super::xml::{parse_xml_str, XmlDoc};

fn ns_key_for(uri: &str) -> String {
    if uri.is_empty() {
        return String::new();
    }
    if uri.ends_with("rdf-syntax-ns#") {
        return "rdf".to_owned();
    }
    if uri.ends_with("purl.org/net/biblio#") {
        return "bib".to_owned();
    }
    if uri.ends_with("purl.org/ontology/bibo/") {
        return "bibo".to_owned();
    }
    if uri.ends_with("purl.org/dc/elements/1.0/") {
        return "dc10".to_owned();
    }
    if uri.ends_with("purl.org/dc/elements/1.1/") {
        return "dc".to_owned();
    }
    if uri.ends_with("purl.org/dc/terms/") {
        return "dcterms".to_owned();
    }
    if uri.ends_with("prismstandard.org/namespaces/1.2/basic/")
        || uri.ends_with("prismstandard.org/namespaces/basic/2.0/")
        || uri.ends_with("prismstandard.org/namespaces/basic/2.1/")
    {
        return "prism".to_owned();
    }
    if uri.ends_with("xmlns.com/foaf/0.1/") {
        return "foaf".to_owned();
    }
    if uri.ends_with("nwalsh.com/rdf/vCard#") {
        return "vcard".to_owned();
    }
    if uri.ends_with("w3.org/2006/vcard/ns#") {
        return "vcard2".to_owned();
    }
    if uri.ends_with("zotero.org/namespaces/export#") {
        return "z".to_owned();
    }
    if uri.ends_with("purl.org/rss/1.0/modules/link/") {
        return "link".to_owned();
    }
    if uri.ends_with("purl.org/eprint/terms/") {
        return "eprints".to_owned();
    }
    if uri.ends_with("ogp.me/ns#") {
        return "og".to_owned();
    }
    if uri.ends_with("schema.org/") || uri.ends_with("schema.org") {
        return "so".to_owned();
    }
    uri.to_owned()
}

struct RdfProp {
    pred: String,
    lit: Option<String>,
    res_id: Option<String>,
}

struct RdfResource {
    id: String,
    node: u32,
    res_type: String,
    props: Vec<RdfProp>,
}

struct RdfGraph<'a> {
    doc: &'a XmlDoc,
    resources: Vec<RdfResource>,
    by_node: HashMap<u32, usize>,
    by_id: HashMap<String, usize>,
    by_id_order: Vec<usize>,
    prefix: HashMap<String, String>,
    default_ns: String,
    anonymous: u32,
}

impl<'a> RdfGraph<'a> {
    fn new(xml: &str, doc: &'a XmlDoc) -> Self {
        let mut prefix = HashMap::new();
        let mut default_ns = String::new();

        // Scan xmlns:prefix="uri" and \sxmlns="uri" across the XML text (exact match to TS regexes)
        let b = xml.as_bytes();
        let mut i = 0;
        let mut found_default = false;
        while i + 6 < b.len() {
            if &b[i..i + 5] == b"xmlns" {
                if b[i + 5] == b':' {
                    let p_start = i + 6;
                    let mut p = p_start;
                    while p < b.len() && (b[p].is_ascii_alphanumeric() || matches!(b[p], b'_' | b'.' | b'-')) {
                        p += 1;
                    }
                    if p > p_start {
                        let pfx = &xml[p_start..p];
                        while p < b.len() && b[p].is_ascii_whitespace() {
                            p += 1;
                        }
                        if p < b.len() && b[p] == b'=' {
                            p += 1;
                            while p < b.len() && b[p].is_ascii_whitespace() {
                                p += 1;
                            }
                            if p < b.len() && (b[p] == b'"' || b[p] == b'\'') {
                                let v_start = p + 1;
                                p = v_start;
                                while p < b.len() && b[p] != b'"' && b[p] != b'\'' {
                                    p += 1;
                                }
                                if p < b.len() && p > v_start {
                                    prefix.insert(pfx.to_owned(), ns_key_for(&xml[v_start..p]));
                                    i = p + 1;
                                    continue;
                                }
                            }
                        }
                    }
                } else if !found_default && i > 0 && b[i - 1].is_ascii_whitespace() {
                    let mut p = i + 5;
                    while p < b.len() && b[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    if p < b.len() && b[p] == b'=' {
                        p += 1;
                        while p < b.len() && b[p].is_ascii_whitespace() {
                            p += 1;
                        }
                        if p < b.len() && (b[p] == b'"' || b[p] == b'\'') {
                            let v_start = p + 1;
                            p = v_start;
                            while p < b.len() && b[p] != b'"' && b[p] != b'\'' {
                                p += 1;
                            }
                            if p < b.len() && p > v_start {
                                default_ns = ns_key_for(&xml[v_start..p]);
                                found_default = true;
                            }
                        }
                    }
                }
            }
            i += 1;
        }

        let mut g = RdfGraph {
            doc,
            resources: Vec::new(),
            by_node: HashMap::new(),
            by_id: HashMap::new(),
            by_id_order: Vec::new(),
            prefix,
            default_ns,
            anonymous: 0,
        };

        // Pass 1: iterative pre-order walk of entire tree
        let mut stack: Vec<(u32, usize)> = vec![(0, 0)];
        // Check root first (matches walk(root))
        if g.attr(0, "rdf", "about").is_some() || g.attr(0, "rdf", "nodeID").is_some() {
            g.ensure(0);
        }
        while let Some((cur, idx)) = stack.last_mut() {
            let kids = g.doc.node_children(*cur);
            if *idx >= kids.len() {
                stack.pop();
                continue;
            }
            let cid = kids[*idx];
            *idx += 1;
            if g.attr(cid, "rdf", "about").is_some() || g.attr(cid, "rdf", "nodeID").is_some() {
                g.ensure(cid);
            }
            stack.push((cid, 0));
        }

        g
    }

    fn ns<'b>(&'b self, pfx: &'b str) -> &'b str {
        if pfx.is_empty() {
            &self.default_ns
        } else {
            self.prefix.get(pfx).map(|s| s.as_str()).unwrap_or(pfx)
        }
    }

    fn key(&self, node: u32) -> String {
        let name = self.doc.node_name_str(node);
        let (p, l) = match name.find(':') {
            Some(i) => (&name[..i], &name[i + 1..]),
            None => ("", name),
        };
        format!("{}:{}", self.ns(p), l)
    }

    fn attr(&self, node: u32, want_ns: &str, name: &str) -> Option<String> {
        // Match TS Object.entries order (last value per key wins, first key in insertion order matching wins)
        let raw = self.doc.node_attrs_vec(node);
        // Deduplicate preserving first-seen key order with last value
        let mut dedup: Vec<(&str, &str)> = Vec::with_capacity(raw.len());
        for (k, v) in raw {
            if let Some(pos) = dedup.iter().position(|(ek, _)| *ek == k) {
                dedup[pos].1 = v;
            } else {
                dedup.push((k, v));
            }
        }
        for (k, v) in dedup {
            let (p, l) = match k.find(':') {
                Some(i) => (&k[..i], &k[i + 1..]),
                None => ("", k),
            };
            if l == name && self.ns(p) == want_ns {
                return Some(v.to_owned());
            }
        }
        None
    }

    fn uri_key(uri: &str) -> String {
        let cut = uri.rfind('#').into_iter().chain(uri.rfind('/')).max();
        let Some(c) = cut else {
            return uri.to_owned();
        };
        format!("{}:{}", ns_key_for(&uri[..c + 1]), &uri[c + 1..])
    }

    /// Creates the resource for `node` (allocating its id) without reading its properties.
    fn register(&mut self, node: u32) -> usize {
        let about = self
            .attr(node, "rdf", "about")
            .or_else(|| self.attr(node, "rdf", "ID"));
        let id = if let Some(a) = about {
            a
        } else if let Some(nid) = self.attr(node, "rdf", "nodeID") {
            format!("_:{}", nid)
        } else {
            self.anonymous += 1;
            format!("_:anon{}", self.anonymous)
        };
        let res_type = if self.doc.node_local_str(node) == "Description" {
            String::new()
        } else {
            self.key(node)
        };
        let idx = self.resources.len();
        self.resources.push(RdfResource {
            id: id.clone(),
            node,
            res_type,
            props: Vec::new(),
        });
        self.by_node.insert(node, idx);
        if !self.by_id.contains_key(&id) {
            self.by_id.insert(id, idx);
            self.by_id_order.push(idx);
        }
        idx
    }

    /// The resource for `node`, with its properties and, depth-first, the resources nested in
    /// them. Iterative: a hostile file can nest thousands of levels, which must not overflow the
    /// stack.
    fn ensure(&mut self, node: u32) -> usize {
        if let Some(&idx) = self.by_node.get(&node) {
            return idx;
        }
        let root = self.register(node);
        // One frame per resource being filled: the resource, the children of its node, the next
        // child to read, and the predicate that waits for the nested resource just pushed.
        let mut stack: Vec<(usize, Vec<u32>, usize, Option<String>)> =
            vec![(root, self.doc.node_children(node).to_vec(), 0, None)];
        while let Some(frame) = stack.last_mut() {
            let r_idx = frame.0;
            let next = frame.1.get(frame.2).copied();
            let Some(c) = next else {
                stack.pop();
                if let Some((parent, _, _, pending)) = stack.last_mut() {
                    if let Some(pred) = pending.take() {
                        let target_id = self.resources[r_idx].id.clone();
                        self.resources[*parent].props.push(RdfProp {
                            pred,
                            lit: None,
                            res_id: Some(target_id),
                        });
                    }
                }
                continue;
            };
            frame.2 += 1;
            let pred = self.key(c);
            if pred == "rdf:type" {
                if let Some(target) = self.attr(c, "rdf", "resource") {
                    if !target.is_empty() {
                        self.resources[r_idx].res_type = Self::uri_key(&target);
                    }
                }
                continue;
            }
            if let Some(res_attr) = self.attr(c, "rdf", "resource") {
                self.resources[r_idx].props.push(RdfProp {
                    pred,
                    lit: None,
                    res_id: Some(res_attr),
                });
            } else if let Some(&first_child) = self.doc.node_children(c).first() {
                if let Some(&target_idx) = self.by_node.get(&first_child) {
                    let target_id = self.resources[target_idx].id.clone();
                    self.resources[r_idx].props.push(RdfProp {
                        pred,
                        lit: None,
                        res_id: Some(target_id),
                    });
                } else {
                    let target_idx = self.register(first_child);
                    let kids = self.doc.node_children(first_child).to_vec();
                    frame.3 = Some(pred);
                    stack.push((target_idx, kids, 0, None));
                }
            } else {
                let full = self.doc.full_text_id(c);
                let t = full.trim();
                if !t.is_empty() {
                    self.resources[r_idx].props.push(RdfProp {
                        pred,
                        lit: Some(t.to_owned()),
                        res_id: None,
                    });
                }
            }
        }
        root
    }

    fn lit(&self, r_idx: Option<usize>, preds: &[&str]) -> String {
        let Some(idx) = r_idx else {
            return String::new();
        };
        let r = &self.resources[idx];
        for &p in preds {
            if let Some(prop) = r.props.iter().find(|x| x.pred == p && x.lit.is_some()) {
                if let Some(l) = &prop.lit {
                    if !l.is_empty() {
                        return l.clone();
                    }
                }
            }
        }
        String::new()
    }

    fn ref_one(&self, r_idx: Option<usize>, preds: &[&str]) -> Option<usize> {
        let idx = r_idx?;
        let r = &self.resources[idx];
        for &p in preds {
            if let Some(prop) = r.props.iter().find(|x| x.pred == p && x.res_id.as_deref().is_some_and(|s| !s.is_empty())) {
                return prop.res_id.as_deref().and_then(|id| self.by_id.get(id).copied());
            }
        }
        None
    }

    fn refs(&self, r_idx: Option<usize>, preds: &[&str]) -> Vec<usize> {
        let Some(idx) = r_idx else {
            return Vec::new();
        };
        self.resources[idx]
            .props
            .iter()
            .filter(|x| preds.contains(&x.pred.as_str()))
            .filter_map(|x| x.res_id.as_deref().filter(|s| !s.is_empty()))
            .filter_map(|id| self.by_id.get(id).copied())
            .collect()
    }

    fn lits(&self, r_idx: Option<usize>, preds: &[&str]) -> Vec<String> {
        let Some(idx) = r_idx else {
            return Vec::new();
        };
        self.resources[idx]
            .props
            .iter()
            .filter(|x| preds.contains(&x.pred.as_str()))
            .filter_map(|x| {
                x.lit
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_owned())
            })
            .collect()
    }

    fn ref_ids(&self, r_idx: Option<usize>, preds: &[&str]) -> Vec<String> {
        let Some(idx) = r_idx else {
            return Vec::new();
        };
        self.resources[idx]
            .props
            .iter()
            .filter(|x| preds.contains(&x.pred.as_str()))
            .filter_map(|x| {
                x.res_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_owned())
            })
            .collect()
    }

    fn container(&self, r_idx: usize, preds: &[String]) -> Vec<ContainerVal> {
        let mut out = Vec::new();
        let r = &self.resources[r_idx];
        for p in preds {
            for v in r.props.iter().filter(|x| &x.pred == p) {
                if let Some(l) = v.lit.as_deref().filter(|s| !s.is_empty()) {
                    out.push(ContainerVal::Lit(l.to_owned()));
                    continue;
                }
                let Some(res_idx) = v.res_id.as_deref().and_then(|id| self.by_id.get(id).copied()) else {
                    continue;
                };
                let res = &self.resources[res_idx];
                if matches!(res.res_type.as_str(), "rdf:Seq" | "rdf:Bag" | "rdf:Alt") {
                    for item in res.props.iter().filter(|x| x.pred == "rdf:li") {
                        if let Some(l) = item.lit.as_deref().filter(|s| !s.is_empty()) {
                            out.push(ContainerVal::Lit(l.to_owned()));
                        } else if let Some(tid) = item.res_id.as_deref().and_then(|id| self.by_id.get(id).copied()) {
                            out.push(ContainerVal::Res(tid));
                        }
                    }
                } else {
                    out.push(ContainerVal::Res(res_idx));
                }
            }
        }
        out
    }
}

enum ContainerVal {
    Lit(String),
    Res(usize),
}

fn bib_type(name: &str) -> Option<&'static str> {
    match name {
        "book" => Some("book"),
        "booksection" | "part" => Some("bookSection"),
        "thesis" => Some("thesis"),
        "letter" => Some("letter"),
        "manuscript" => Some("manuscript"),
        "interview" => Some("interview"),
        "report" => Some("report"),
        "patent" => Some("patent"),
        "map" => Some("map"),
        "motionpicture" => Some("film"),
        "illustration" | "image" => Some("artwork"),
        "legislation" => Some("statute"),
        "recording" => Some("audioRecording"),
        "memo" => Some("note"),
        "conferenceproceedings" => Some("presentation"),
        "data" => Some("computerProgram"),
        _ => None,
    }
}

fn dc_type(name: &str) -> Option<&'static str> {
    match name {
        "book" | "authoredbook" | "electronicbook" => Some("book"),
        "patent" => Some("patent"),
        "report" | "workingpaper" => Some("report"),
        "thesis" | "bachelorthesis" | "masterthesis" | "doctoralthesis" => Some("thesis"),
        "bookitem" | "booksection" | "bookchapter" => Some("bookSection"),
        "conferenceitem" | "conferencepaper" => Some("conferencePaper"),
        "dataset" => Some("dataset"),
        "article" | "journalitem" | "journalarticle" | "scholarlytext" | "text" => {
            Some("journalArticle")
        }
        "newsitem" => Some("newspaperArticle"),
        "homepage" | "webpage" => Some("webpage"),
        "illustration" | "stillimage" | "image" => Some("artwork"),
        "map" => Some("map"),
        "software" => Some("computerProgram"),
        "movingimage" => Some("videoRecording"),
        "sound" => Some("audioRecording"),
        _ => None,
    }
}

fn schema_type(name: &str) -> Option<&'static str> {
    match name {
        "scholarlyarticle" | "medicalscholarlyarticle" => Some("journalArticle"),
        "newsarticle" => Some("newspaperArticle"),
        "chapter" => Some("bookSection"),
        "book" => Some("book"),
        "blogposting" | "blogpost" => Some("blogPost"),
        "discussionforumposting" => Some("forumPost"),
        "techarticle" | "apireference" | "report" => Some("report"),
        "dataset" | "datacatalog" => Some("dataset"),
        "movie" => Some("film"),
        "musicrecording" | "musicalbum" | "audiobook" | "audioobject" => Some("audioRecording"),
        "softwareapplication"
        | "mobileapplication"
        | "videogame"
        | "webapplication"
        | "softwaresourcecode" => Some("computerProgram"),
        "painting" | "photograph" | "visualartwork" | "sculpture" => Some("artwork"),
        "message" | "emailmessage" => Some("email"),
        "thesis" => Some("thesis"),
        "presentationdigitaldocument" => Some("presentation"),
        "tvclip" | "tvepisode" => Some("tvBroadcast"),
        _ => None,
    }
}

fn is_container_type(ty: &str) -> bool {
    matches!(
        ty,
        "bib:Journal"
            | "bibo:Journal"
            | "bib:Periodical"
            | "bibo:Periodical"
            | "bib:Newspaper"
            | "bibo:Newspaper"
            | "bib:Book"
            | "bibo:Book"
            | "bib:CourtReporter"
            | "bibo:CourtReporter"
            | "z:Website"
            | "z:Blog"
            | "z:Forum"
            | "so:Periodical"
            | "so:PublicationIssue"
            | "so:PublicationVolume"
            | "so:Book"
    )
}

fn type_from_key(key: &str) -> Option<&'static str> {
    let name = key.find(':').map(|i| &key[i + 1..]).unwrap_or(key).to_ascii_lowercase();
    if key.starts_with("bib:") || key.starts_with("bibo:") {
        bib_type(&name)
    } else if key.starts_with("dc") {
        dc_type(&name)
    } else if key.starts_with("so:") {
        schema_type(&name)
    } else {
        None
    }
}

fn creator_of(val: &ContainerVal, g: &RdfGraph, ct: &str) -> Option<CreatorEntry> {
    match val {
        ContainerVal::Lit(s) => parse_name(s, ct),
        ContainerVal::Res(idx) => {
            let last = g.lit(
                Some(*idx),
                &[
                    "foaf:familyName",
                    "foaf:lastName",
                    "foaf:surname",
                    "foaf:family_name",
                    "so:familyName",
                ],
            );
            let first = g.lit(
                Some(*idx),
                &[
                    "foaf:givenName",
                    "foaf:firstName",
                    "foaf:givenname",
                    "so:givenName",
                ],
            );
            if !last.is_empty() || !first.is_empty() {
                if !first.is_empty() {
                    return Some(CreatorEntry::Split {
                        creator_type: ct.to_owned(),
                        last_name: last,
                        first_name: Some(first),
                    });
                } else {
                    return Some(CreatorEntry::Single {
                        creator_type: ct.to_owned(),
                        name: last,
                    });
                }
            }
            let name = {
                let l = g.lit(Some(*idx), &["so:name", "foaf:name"]);
                if !l.is_empty() {
                    l
                } else {
                    g.doc.text_of_id(g.resources[*idx].node)
                }
            };
            if !name.is_empty() {
                parse_name(&name, ct)
            } else {
                None
            }
        }
    }
}

fn creator_preds(ct: &str) -> Vec<String> {
    let mut out = vec![format!("z:{}s", ct)];
    if ct == "author" {
        for p in [
            "bib:authors",
            "dc:creator",
            "dcterms:creator",
            "so:author",
            "so:creator",
            "eprints:creators_name",
            "dc:contributor",
        ] {
            out.push(p.to_owned());
        }
    } else if ct == "editor" || ct == "contributor" {
        out.push(format!("bib:{}s", ct));
        out.push(format!("eprints:{}s_name", ct));
        out.push(format!("so:{}", ct));
    }
    out
}

fn parse_prefixed_id(s: &str) -> Option<(&'static str, &str)> {
    // ^(ISSN|ISBN|DOI)\s+(.+)$/i
    let b = s.as_bytes();
    let (field, len) = if b.len() >= 5 && b[..4].eq_ignore_ascii_case(b"ISSN") {
        ("ISSN", 4)
    } else if b.len() >= 5 && b[..4].eq_ignore_ascii_case(b"ISBN") {
        ("ISBN", 4)
    } else if b.len() >= 4 && b[..3].eq_ignore_ascii_case(b"DOI") {
        ("DOI", 3)
    } else {
        return None;
    };
    let mut p = len;
    while p < b.len() && b[p].is_ascii_whitespace() {
        p += 1;
    }
    if p > len && p < b.len() {
        Some((field, s[p..].trim()))
    } else {
        None
    }
}

fn is_isbn_digits(s: &str) -> bool {
    let compact: String = s.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    let b = compact.as_bytes();
    if b.len() == 10 {
        b[..9].iter().all(|c| c.is_ascii_digit()) && (b[9].is_ascii_digit() || b[9] == b'X' || b[9] == b'x')
    } else if b.len() == 13 {
        (&b[..3] == b"978" || &b[..3] == b"979")
            && b[3..12].iter().all(|c| c.is_ascii_digit())
            && (b[12].is_ascii_digit() || b[12] == b'X' || b[12] == b'x')
    } else {
        false
    }
}

fn assign_identifier(data: &mut ItemFields, raw: &str) {
    let s = raw.trim();
    if let Some((field, val)) = parse_prefixed_id(s) {
        data.set_raw_str(field, val.to_owned());
        return;
    }
    let sb = s.as_bytes();
    if is_valid_doi_start(s) {
        data.set_raw_str("DOI", s.to_owned());
    } else if sb.len() >= 7 && (sb[..7].eq_ignore_ascii_case(b"http://") || (sb.len() >= 8 && sb[..8].eq_ignore_ascii_case(b"https://"))) {
        data.set_raw_str("url", s.to_owned());
    } else if is_issn(s) {
        data.set_raw_str("ISSN", s.to_owned());
    } else if is_isbn_digits(s) {
        data.set_raw_str("ISBN", s.to_owned());
    }
}

fn is_http_or_file(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    l.starts_with("http:") || l.starts_with("https:") || l.starts_with("file:")
}

fn is_relation_id(id: &str) -> bool {
    if id.starts_with("http:") || id.starts_with("https:") {
        return true;
    }
    let s = id.strip_prefix('#').unwrap_or(id);
    if let Some(rest) = s.strip_prefix("item_") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn has_page_tag_pattern(t: &str) -> bool {
    // \b(page|pages|p\.)\s*\d/i
    let l = t.to_ascii_lowercase();
    let b = l.as_bytes();
    let is_word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    for i in 0..b.len() {
        if i == 0 || !is_word(b[i - 1]) {
            let mut p = i;
            let matched = if b[p..].starts_with(b"pages") {
                p += 5;
                true
            } else if b[p..].starts_with(b"page") {
                p += 4;
                true
            } else if b[p..].starts_with(b"p.") {
                p += 2;
                true
            } else {
                false
            };
            if matched {
                while p < b.len() && b[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p < b.len() && b[p].is_ascii_digit() {
                    return true;
                }
            }
        }
    }
    false
}

fn item_from_resource(
    res_idx: usize,
    g: &RdfGraph,
    container: Option<usize>,
    schema: &HashMap<String, ItemTypeSchema>,
) -> Option<(ItemFields, Vec<String>, Vec<AttachmentEntry>)> {
    let res = &g.resources[res_idx];
    let z_type = g.lit(Some(res_idx), &["z:itemType", "z:type"]);
    let mut item_type = if !z_type.is_empty() && !z_type.bytes().all(|b| b.is_ascii_digit()) && schema.contains_key(&z_type) {
        z_type
    } else {
        String::new()
    };
    if item_type.is_empty() {
        let dc_t = g.lit(Some(res_idx), &["dc:type", "dc10:type", "dcterms:type"]);
        if !dc_t.is_empty() && schema.contains_key(&dc_t) {
            item_type = dc_t;
        } else if !dc_t.is_empty() {
            let compact: String = dc_t.to_ascii_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
            if let Some(m) = dc_type(&compact) {
                item_type = m.to_owned();
            }
        }
        if item_type.is_empty() {
            if let Some(m) = type_from_key(&res.res_type) {
                item_type = m.to_owned();
            }
        }
        if item_type.is_empty() && res.res_type == "bib:Article" {
            item_type = "journalArticle".to_owned();
        }
        if item_type.is_empty() && res.res_type == "bib:Document" {
            item_type = "webpage".to_owned();
        }
        if item_type.is_empty() {
            item_type = "journalArticle".to_owned();
        }
    }

    let mut data = ItemFields::new(&item_type);
    let mut notes: Vec<String> = Vec::new();
    let mut attachments: Vec<AttachmentEntry> = Vec::new();

    data.set_base(
        schema,
        "title",
        &g.lit(
            Some(res_idx),
            &[
                "dc:title",
                "dc10:title",
                "dcterms:title",
                "eprints:title",
                "og:title",
                "so:headline",
                "so:name",
            ],
        ),
        false,
    );
    data.set_base(
        schema,
        "shortTitle",
        &g.lit(Some(res_idx), &["bibo:shortTitle", "z:shortTitle"]),
        false,
    );

    const CREATOR_TYPES: [&str; 25] = [
        "author",
        "editor",
        "contributor",
        "translator",
        "seriesEditor",
        "presenter",
        "composer",
        "wordsBy",
        "performer",
        "programmer",
        "director",
        "interviewee",
        "interviewer",
        "recipient",
        "reviewedAuthor",
        "bookAuthor",
        "castMember",
        "scriptwriter",
        "producer",
        "counsel",
        "commenter",
        "guest",
        "host",
        "narrator",
        "podcaster",
    ];
    let mut creators: Vec<CreatorEntry> = Vec::new();
    for ct in CREATOR_TYPES {
        let preds = creator_preds(ct);
        for v in g.container(res_idx, &preds) {
            let mapped_ct = creator_type_for(schema, &item_type, ct, &["author", "contributor", "editor"]);
            if let Some(c) = creator_of(&v, g, mapped_ct) {
                creators.push(c);
            }
        }
    }
    let direct_creator = g.lit(
        Some(res_idx),
        &["dc:creator", "dc10:creator", "dcterms:creator"],
    );
    if !direct_creator.is_empty() && creators.is_empty() {
        for name in direct_creator.split(';').map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let ct = creator_type_for(schema, &item_type, "author", &["contributor"]);
            if let Some(c) = parse_name(name, ct) {
                creators.push(c);
            }
        }
    }
    let has_creators = !creators.is_empty();
    if has_creators {
        data.entries.push(("creators".to_owned(), FieldVal::Creators(creators)));
    }

    let c_title = g.lit(container, &["dc:title", "dcterms:title", "so:name"]);
    if !data.set_base(schema, "publicationTitle", &c_title, false) {
        data.set_base(
            schema,
            "publicationTitle",
            &g.lit(
                Some(res_idx),
                &[
                    "prism:publicationName",
                    "dc:source",
                    "dcterms:source",
                    "eprints:publication",
                ],
            ),
            false,
        );
    }
    data.set_base(
        schema,
        "journalAbbreviation",
        &g.lit(container, &["dcterms:alternative"]),
        false,
    );

    let vol = {
        let cv = g.lit(container, &["prism:volume", "bibo:volume"]);
        if !cv.is_empty() {
            cv
        } else {
            g.lit(Some(res_idx), &["prism:volume", "bibo:volume"])
        }
    };
    data.set_first(schema, &["volume", "seriesNumber"], &vol);

    let iss = {
        let ci = g.lit(container, &["prism:number", "bibo:issue"]);
        if !ci.is_empty() {
            ci
        } else {
            g.lit(Some(res_idx), &["prism:number", "bibo:issue"])
        }
    };
    data.set_first(schema, &["issue", "number"], &iss);

    let page_start = g.lit(Some(res_idx), &["prism:startingPage", "bibo:pageStart"]);
    let page_end = g.lit(Some(res_idx), &["prism:endingPage", "bibo:pageEnd"]);
    let pages = {
        let p = g.lit(
            Some(res_idx),
            &[
                "bib:pages",
                "bibo:pages",
                "prism:pageRange",
                "so:pagination",
            ],
        );
        if !p.is_empty() {
            p
        } else if !page_start.is_empty() {
            if !page_end.is_empty() {
                format!("{}\u{2013}{}", page_start, page_end)
            } else {
                page_start
            }
        } else {
            String::new()
        }
    };
    let pages_dash = replace_hyphen_runs_with_endash(&pages);
    if !data.set_base(schema, "pages", &pages_dash, false) {
        data.set_base(schema, "numPages", &pages, false);
    }
    data.set_base(
        schema,
        "numPages",
        &g.lit(Some(res_idx), &["bibo:numPages", "so:numberOfPages"]),
        false,
    );
    data.set_base(
        schema,
        "numberOfVolumes",
        &g.lit(Some(res_idx), &["bibo:numVolumes"]),
        false,
    );
    data.set_base(
        schema,
        "edition",
        &g.lit(
            Some(res_idx),
            &["prism:edition", "bibo:edition", "so:bookEdition"],
        ),
        false,
    );

    data.set_base(
        schema,
        "date",
        &g.lit(
            Some(res_idx),
            &[
                "dc:date",
                "dc10:date",
                "dcterms:date",
                "dcterms:issued",
                "prism:publicationDate",
                "eprints:date",
                "so:datePublished",
                "og:published_time",
            ],
        ),
        false,
    );
    let acc_date: String = g
        .lit(
            Some(res_idx),
            &["dcterms:dateSubmitted", "dcterms:dateCaptured"],
        )
        .chars()
        .take(10)
        .collect();
    data.set_base(schema, "accessDate", &acc_date, false);

    data.set_base(
        schema,
        "abstractNote",
        &g.lit(Some(res_idx), &["dcterms:abstract", "so:description"]),
        false,
    );
    let desc = g.lit(
        Some(res_idx),
        &["dc:description", "dc10:description", "dcterms:description"],
    );
    if !desc.is_empty() && !data.has_nonempty_str("abstractNote") {
        data.set_base(schema, "abstractNote", &desc, false);
    } else if !desc.is_empty() {
        data.set_raw_str("extra", desc);
    }
    data.set_base(
        schema,
        "rights",
        &g.lit(
            Some(res_idx),
            &["dc:rights", "dcterms:rights", "so:license"],
        ),
        false,
    );
    data.set_base(
        schema,
        "archiveLocation",
        &g.lit(Some(res_idx), &["dc:coverage"]),
        false,
    );
    data.set_base(
        schema,
        "language",
        &g.lit(Some(res_idx), &["dc:language", "dcterms:language"]),
        false,
    );
    data.set_base(
        schema,
        "medium",
        &g.lit(Some(res_idx), &["dcterms:medium"]),
        false,
    );
    data.set_base(
        schema,
        "programmingLanguage",
        &g.lit(Some(res_idx), &["so:programmingLanguage"]),
        false,
    );
    data.set_base(
        schema,
        "system",
        &g.lit(Some(res_idx), &["so:operatingSystem"]),
        false,
    );

    let part = g
        .refs(Some(res_idx), &["dcterms:isPartOf", "so:isPartOf"])
        .into_iter()
        .find(|&r| g.resources[r].res_type == "bib:Part");
    let section = {
        let pt = g.lit(part, &["dc:title"]);
        if !pt.is_empty() {
            pt
        } else {
            g.lit(Some(res_idx), &["so:genre"])
        }
    };
    data.set_base(schema, "section", &section, false);

    let pub_res = g.ref_one(
        Some(res_idx),
        &[
            "dc:publisher",
            "dc10:publisher",
            "dcterms:publisher",
            "so:publisher",
            "so:publishedBy",
        ],
    );
    let publisher = if let Some(pr) = pub_res {
        let l = g.lit(
            Some(pr),
            &["foaf:name", "so:name", "vcard2:organization-name"],
        );
        if !l.is_empty() {
            l
        } else {
            let t = g.doc.text_of_id(g.resources[pr].node);
            if !t.is_empty() {
                t
            } else {
                g.lit(Some(res_idx), &["dc:publisher"])
            }
        }
    } else {
        g.lit(Some(res_idx), &["dc:publisher"])
    };
    data.set_base(schema, "publisher", &publisher, false);

    let org = pub_res.and_then(|pr| g.ref_one(Some(pr), &["vcard:adr", "vcard2:adr"]));
    let place = {
        let l = g.lit(org, &["vcard:locality", "vcard2:label"]);
        if !l.is_empty() {
            l
        } else {
            g.lit(pub_res, &["so:location"])
        }
    };
    data.set_base(schema, "place", &place, false);

    for id in g.lits(
        Some(res_idx),
        &[
            "dc:identifier",
            "dc10:identifier",
            "dcterms:identifier",
            "bibo:doi",
            "bibo:isbn",
            "bibo:issn",
        ],
    ) {
        assign_identifier(&mut data, &id);
    }
    for cid in g.lits(
        container,
        &["dc:identifier", "dc10:identifier", "dcterms:identifier"],
    ) {
        if let Some((field, val)) = parse_prefixed_id(&cid) {
            if !data.has_nonempty_str(field) {
                data.set_raw_str(field, val.to_owned());
            }
        }
    }
    for id_res in g.refs(Some(res_idx), &["dc:identifier", "dcterms:identifier"]) {
        if g.resources[id_res].res_type == "dcterms:URI" {
            let v = {
                let l = g.lit(Some(id_res), &["rdf:value"]);
                if !l.is_empty() {
                    l
                } else {
                    g.doc.text_of_id(g.resources[id_res].node)
                }
            };
            data.set_base(schema, "url", &v, false);
        }
    }
    data.set_base(
        schema,
        "url",
        &g.lit(Some(res_idx), &["bibo:uri", "so:url"]),
        false,
    );
    let idb = res.id.as_bytes();
    if idb.len() >= 7 && (idb[..7].eq_ignore_ascii_case(b"http://") || (idb.len() >= 8 && idb[..8].eq_ignore_ascii_case(b"https://"))) {
        data.set_base(schema, "url", &res.id, false);
    }

    for subj in g.refs(Some(res_idx), &["dc:subject", "dcterms:subject"]) {
        if matches!(
            g.resources[subj].res_type.as_str(),
            "dcterms:LCC" | "dcterms:DDC" | "dcterms:UDC"
        ) {
            data.set_base(
                schema,
                "callNumber",
                &g.lit(Some(subj), &["rdf:value"]),
                false,
            );
        }
    }

    if let Some(pa) = g.ref_one(Some(res_idx), &["bib:presentedAt"]) {
        data.set_base(
            schema,
            "conferenceName",
            &g.lit(Some(pa), &["dc:title"]),
            false,
        );
    }

    let series_owner = container.unwrap_or(res_idx);
    if let Some(series) = g
        .refs(Some(series_owner), &["dcterms:isPartOf"])
        .into_iter()
        .find(|&r| g.resources[r].res_type.ends_with(":Series"))
    {
        data.set_first(
            schema,
            &["series", "seriesTitle"],
            &g.lit(Some(series), &["dc:title"]),
        );
        data.set_base(
            schema,
            "seriesNumber",
            &g.lit(Some(series), &["dc:identifier"]),
            false,
        );
    }

    let mut tags: Vec<(String, Option<u32>)> = Vec::new();
    for t in g.lits(
        Some(res_idx),
        &["dc:subject", "dc10:subject", "dcterms:subject"],
    ) {
        if has_page_tag_pattern(&t)
            && tags.iter().any(|(x, _)| {
                x.starts_with("LCC:") || x.starts_with("DDC:") || x.starts_with("UDC:")
            })
        {
            continue;
        }
        tags.push((t, None));
    }
    for subj in g.refs(Some(res_idx), &["dc:subject", "dcterms:subject"]) {
        if g.resources[subj].res_type == "z:AutomaticTag" {
            let v = g.lit(Some(subj), &["rdf:value", "dc:title"]);
            if !v.is_empty() {
                tags.push((v, Some(1)));
            }
        }
    }
    if !tags.is_empty() {
        data.entries.push(("tags".to_owned(), FieldVal::TypedTags(tags)));
    }

    for note_res in g.refs(
        Some(res_idx),
        &["dcterms:isReferencedBy", "dcterms:references"],
    ) {
        let html = {
            let l = g.lit(Some(note_res), &["rdf:value", "dc:description"]);
            if !l.is_empty() {
                l
            } else {
                g.doc.text_of_id(g.resources[note_res].node)
            }
        };
        if !html.is_empty() {
            notes.push(html);
        }
    }

    let mut att_ids = g.ref_ids(Some(res_idx), &["link:link"]);
    att_ids.extend(g.ref_ids(Some(res_idx), &["dcterms:hasPart"]));
    for id in att_ids {
        let att = g.by_id.get(&id).copied();
        if let Some(ai) = att {
            if g.resources[ai].res_type != "z:Attachment" && g.lit(Some(ai), &["z:path"]).is_empty() {
                continue;
            }
        }
        let path = att
            .map(|ai| g.lit(Some(ai), &["z:path"]))
            .filter(|s| !s.is_empty())
            .unwrap_or(id);
        if path.is_empty() {
            continue;
        }
        let title = att
            .map(|ai| g.lit(Some(ai), &["dc:title", "z:title"]))
            .filter(|s| !s.is_empty());
        let content_type = att
            .map(|ai| g.lit(Some(ai), &["link:type"]))
            .filter(|s| !s.is_empty());
        if is_http_or_file(&path) {
            attachments.push(AttachmentEntry {
                title,
                path: None,
                url: Some(path),
                content_type,
            });
        } else {
            attachments.push(AttachmentEntry {
                title,
                path: Some(path),
                url: None,
                content_type,
            });
        }
    }

    let related: Vec<String> = g
        .ref_ids(
            Some(res_idx),
            &["dc:relation", "dc10:relation", "dcterms:relation"],
        )
        .into_iter()
        .filter(|id| is_relation_id(id))
        .collect();
    if !related.is_empty() {
        data.entries.push(("relations".to_owned(), FieldVal::Relations(related)));
    }

    let z_note = g.lit(Some(res_idx), &["z:note"]);
    if !z_note.is_empty() {
        notes.push(text_to_note_html(&z_note));
    }

    if !data.has_nonempty_str("title") && !has_creators && !data.has_nonempty_str("date") {
        return None;
    }
    Some((data, notes, attachments))
}

fn is_collection(r: &RdfResource) -> bool {
    matches!(r.res_type.as_str(), "z:Collection" | "bib:Collection" | "bibo:Collection")
}

/// Records, for every item below the root collection `root`, the collection paths that hold it, in
/// tree order (a collection's own items first, then its sub-collections). Iterative: a hostile file
/// can chain thousands of collections, which must not overflow the stack. A collection already on
/// the current path is skipped, so cycles end.
fn collect_collection_paths(
    root: usize,
    g: &RdfGraph,
    paths: &mut HashMap<String, Vec<Vec<String>>>,
) {
    // Enter one collection: mark it as an ancestor, extend the path, record its direct items and
    // return its sub-collections.
    fn enter(
        r_idx: usize,
        g: &RdfGraph,
        here: &mut HashSet<String>,
        path: &mut Vec<String>,
        paths: &mut HashMap<String, Vec<Vec<String>>>,
    ) -> Vec<usize> {
        let r = &g.resources[r_idx];
        here.insert(r.id.clone());
        let title = {
            let l = g.lit(Some(r_idx), &["dc:title", "dcterms:title"]);
            if !l.is_empty() {
                l
            } else {
                g.doc.text_of_id(r.node)
            }
        };
        path.push(if title.is_empty() {
            "Collection".to_owned()
        } else {
            title
        });
        let mut subs = Vec::new();
        for part in g.refs(
            Some(r_idx),
            &["dcterms:hasPart", "dc:hasPart", "bib:hasPart"],
        ) {
            if is_collection(&g.resources[part]) {
                subs.push(part);
            } else {
                paths
                    .entry(g.resources[part].id.clone())
                    .or_default()
                    .push(path.clone());
            }
        }
        subs
    }

    let mut here: HashSet<String> = HashSet::new();
    let mut path: Vec<String> = Vec::new();
    let subs = enter(root, g, &mut here, &mut path, paths);
    let mut stack: Vec<(usize, Vec<usize>, usize)> = vec![(root, subs, 0)];
    while let Some((r_idx, subs, next)) = stack.last_mut() {
        if let Some(&part) = subs.get(*next) {
            *next += 1;
            if !here.contains(&g.resources[part].id) {
                let sub_subs = enter(part, g, &mut here, &mut path, paths);
                stack.push((part, sub_subs, 0));
            }
        } else {
            here.remove(&g.resources[*r_idx].id);
            path.pop();
            stack.pop();
        }
    }
}

pub fn parse_zotero_rdf_json(xml: &str) -> String {
    let schema = get_schema();
    let stripped = xml.strip_prefix('\u{FEFF}').unwrap_or(&xml);
    let doc = parse_xml_str(stripped);

    let Some(&rdf_node) = doc.node_children(0).iter().find(|&&c| doc.node_local_str(c) == "RDF") else {
        return "{\"items\":[],\"errors\":[\"no rdf:RDF element\"]}".to_owned();
    };

    let mut graph = RdfGraph::new(&xml, &doc);
    let top_nodes: Vec<u32> = doc
        .node_children(rdf_node)
        .iter()
        .copied()
        .filter(|&c| doc.node_local_str(c) != "#text")
        .collect();
    let resources: Vec<usize> = top_nodes.into_iter().map(|n| graph.ensure(n)).collect();

    const NESTED_PREDS: [&str; 9] = [
        "dcterms:isPartOf",
        "so:isPartOf",
        "bib:presentedAt",
        "link:link",
        "dcterms:creator",
        "dcterms:isReferencedBy",
        "dc:publisher",
        "dcterms:publisher",
        "bibo:authorList",
    ];
    let mut nested: HashSet<String> = HashSet::new();
    for &idx in &graph.by_id_order {
        for p in &graph.resources[idx].props {
            if let Some(rid) = p.res_id.as_deref().filter(|s| !s.is_empty()) {
                if NESTED_PREDS.contains(&p.pred.as_str()) {
                    nested.insert(rid.to_owned());
                }
            }
        }
    }

    let mut child_coll_ids: HashSet<String> = HashSet::new();
    for &idx in &graph.by_id_order {
        for part in graph.refs(Some(idx), &["dcterms:hasPart", "bib:hasPart"]) {
            if is_collection(&graph.resources[part]) {
                child_coll_ids.insert(graph.resources[part].id.clone());
            }
        }
    }
    let mut paths: HashMap<String, Vec<Vec<String>>> = HashMap::new();
    for &idx in &graph.by_id_order {
        if is_collection(&graph.resources[idx])
            && !child_coll_ids.contains(&graph.resources[idx].id)
        {
            collect_collection_paths(idx, &graph, &mut paths);
        }
    }

    let mut containers: HashMap<String, usize> = HashMap::new();
    for &idx in &graph.by_id_order {
        let rid = graph.resources[idx].id.clone();
        for part in graph.refs(Some(idx), &["dcterms:isPartOf", "so:isPartOf"]) {
            if is_container_type(&graph.resources[part].res_type) && !containers.contains_key(&rid) {
                containers.insert(rid.clone(), part);
            }
        }
    }

    let mut out = String::with_capacity(xml.len() / 2 + 128);
    out.push_str("{\"items\":[");
    let mut first_item = true;
    let mut errors: Vec<String> = Vec::new();

    for r_idx in resources {
        let r = &graph.resources[r_idx];
        if is_collection(r) || nested.contains(&r.id) || r.res_type == "z:Attachment" {
            continue;
        }
        let container = containers.get(&r.id).copied();
        if let Some((data, notes, attachments)) = item_from_resource(r_idx, &graph, container, schema) {
            if !first_item {
                out.push(',');
            }
            first_item = false;
            let colls = paths.get(&r.id).map(|v| v.as_slice()).unwrap_or(&[]);
            write_parsed_item_full_json(&mut out, &data, &notes, &attachments, colls);
        } else {
            errors.push(format!("{} has no title, author or date", r.id));
        }
    }

    out.push_str("],\"errors\":[");
    for (ei, e) in errors.iter().enumerate() {
        if ei > 0 {
            out.push(',');
        }
        write_json_str(&mut out, e);
    }
    out.push_str("]}");
    out
}

#[cfg(test)]
mod utf8_safety_tests {
    use super::*;

    #[test]
    fn page_tag_pattern_non_ascii_does_not_panic() {
        assert!(!has_page_tag_pattern("Zürich"));
        assert!(!has_page_tag_pattern("医学"));
        assert!(has_page_tag_pattern("医学 p. 12"));
    }
}

#[cfg(test)]
mod hostile_depth_tests {
    use super::*;

    const HEAD: &str = "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" \
        xmlns:bib=\"http://purl.org/net/biblio#\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
        xmlns:dcterms=\"http://purl.org/dc/terms/\" \
        xmlns:z=\"http://www.zotero.org/namespaces/export#\">";

    #[test]
    fn deeply_nested_resources_do_not_overflow_the_stack() {
        let n = 50_000;
        let xml = format!(
            "{HEAD}{}<dc:title>T</dc:title>{}</rdf:RDF>",
            "<bib:Book><dcterms:isPartOf>".repeat(n),
            "</dcterms:isPartOf></bib:Book>".repeat(n)
        );
        let out = parse_zotero_rdf_json(&xml);
        serde_json::from_str::<serde_json::Value>(&out).expect("valid JSON");
    }

    #[test]
    fn long_collection_chain_does_not_overflow_the_stack() {
        let n = 3_000;
        let mut xml = String::from(HEAD);
        for i in 0..n {
            let part = if i + 1 < n {
                format!("#c{}", i + 1)
            } else {
                "#item".to_owned()
            };
            xml.push_str(&format!(
                "<z:Collection rdf:about=\"#c{i}\"><dc:title>C{i}</dc:title>\
                 <dcterms:hasPart rdf:resource=\"{part}\"/></z:Collection>"
            ));
        }
        xml.push_str(
            "<bib:Book rdf:about=\"#item\"><dc:title>The item</dc:title></bib:Book></rdf:RDF>",
        );
        let out = parse_zotero_rdf_json(&xml);
        let v: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
        assert_eq!(v["items"].as_array().map(Vec::len), Some(1), "{out:.200}");
    }
}
