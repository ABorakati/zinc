#[derive(Clone, Copy)]
enum Part {
    Text { start: u32, len: u32 },
    Elem(u32),
}

struct NodeData {
    name_start: u32,
    name_len: u32,
    local_offset: u16, // byte offset within name after ':', or 0 if no ':'
    attrs_start: u32,
    attrs_len: u32,
    children_start: u32,
    children_len: u32,
    parts_start: u32,
    parts_len: u32,
}

#[derive(Clone, Copy)]
struct AttrSpan {
    k_start: u32,
    k_len: u32,
    v_start: u32,
    v_len: u32,
}

pub struct XmlDoc {
    nodes: Vec<NodeData>,
    children: Vec<u32>,
    parts: Vec<Part>,
    attrs: Vec<AttrSpan>,
    strings: String,
}

// Temporary builder node while parsing, flattened into contiguous arena slices at finish.
struct BuildNode {
    name_start: u32,
    name_len: u32,
    local_offset: u16,
    attrs_start: u32,
    attrs_len: u32,
    children: Vec<u32>,
    parts: Vec<Part>,
}

#[inline]
fn is_js_ws_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

#[inline]
fn is_js_ws_char(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

#[inline]
fn is_tag_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
fn is_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'.' | b'-')
}

/// Skip JS whitespace starting at `pos` in UTF-8 string `s`. Returns new byte index.
#[inline]
fn skip_ws(s: &str, mut pos: usize) -> usize {
    let bytes = s.as_bytes();
    while pos < bytes.len() {
        let b = bytes[pos];
        if b < 0x80 {
            if is_js_ws_byte(b) {
                pos += 1;
            } else {
                break;
            }
        } else {
            let ch = s[pos..].chars().next().unwrap();
            if is_js_ws_char(ch) {
                pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    pos
}

fn push_str(buf: &mut String, s: &str) -> (u32, u32) {
    let start = buf.len() as u32;
    buf.push_str(s);
    (start, s.len() as u32)
}

/// Exact port of `decodeEntities` in `core/src/io/common.ts`.
fn push_decoded_entities(buf: &mut String, raw: &str) -> (u32, u32) {
    let start = buf.len() as u32;
    let bytes = raw.as_bytes();
    if !bytes.contains(&b'&') {
        buf.push_str(raw);
        return (start, raw.len() as u32);
    }

    let mut i = 0;
    let mut last = 0;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let replacement: Option<(char, usize)> = if j < bytes.len() && bytes[j] == b'#' {
            j += 1;
            if j < bytes.len() && (bytes[j] == b'x' || bytes[j] == b'X') {
                j += 1;
                let hex_start = j;
                while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                    j += 1;
                }
                if j > hex_start && j < bytes.len() && bytes[j] == b';' {
                    let num = u32::from_str_radix(&raw[hex_start..j], 16).ok();
                    num.and_then(|n| {
                        if n > 0 && n < 0x110000 {
                            char::from_u32(n)
                        } else {
                            None
                        }
                    })
                    .map(|c| (c, j + 1))
                } else {
                    None
                }
            } else {
                let dec_start = j;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > dec_start && j < bytes.len() && bytes[j] == b';' {
                    let num = raw[dec_start..j].parse::<u32>().ok();
                    num.and_then(|n| {
                        if n > 0 && n < 0x110000 {
                            char::from_u32(n)
                        } else {
                            None
                        }
                    })
                    .map(|c| (c, j + 1))
                } else {
                    None
                }
            }
        } else {
            let name_start = j;
            while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                j += 1;
            }
            if j > name_start && j < bytes.len() && bytes[j] == b';' {
                let name = &raw[name_start..j];
                let ch = if name.eq_ignore_ascii_case("amp") {
                    Some('&')
                } else if name.eq_ignore_ascii_case("lt") {
                    Some('<')
                } else if name.eq_ignore_ascii_case("gt") {
                    Some('>')
                } else if name.eq_ignore_ascii_case("quot") {
                    Some('"')
                } else if name.eq_ignore_ascii_case("apos") {
                    Some('\'')
                } else if name.eq_ignore_ascii_case("nbsp") {
                    Some(' ')
                } else {
                    None
                };
                ch.map(|c| (c, j + 1))
            } else {
                None
            }
        };

        if let Some((ch, end)) = replacement {
            buf.push_str(&raw[last..i]);
            buf.push(ch);
            i = end;
            last = end;
        } else {
            i += 1;
        }
    }
    buf.push_str(&raw[last..]);
    let len = buf.len() as u32 - start;
    (start, len)
}

#[inline]
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

pub fn parse_xml(xml: &str) -> XmlDoc {
    parse_xml_str(xml)
}

pub(crate) fn parse_xml_str(xml: &str) -> XmlDoc {
    let bytes = xml.as_bytes();
    let len = bytes.len();

    let mut strings = String::with_capacity(len / 2 + 64);
    let mut attrs: Vec<AttrSpan> = Vec::with_capacity(len / 64 + 16);
    let (root_ns, root_nl) = push_str(&mut strings, "#root");
    let mut build_nodes: Vec<BuildNode> = Vec::with_capacity(len / 48 + 16);
    build_nodes.push(BuildNode {
        name_start: root_ns,
        name_len: root_nl,
        local_offset: 0,
        attrs_start: 0,
        attrs_len: 0,
        children: Vec::new(),
        parts: Vec::new(),
    });
    let mut stack: Vec<u32> = Vec::with_capacity(64);
    stack.push(0);

    // Scratch buffer for candidate attributes of the current tag (only committed if tag matches completely)
    let mut tag_attrs: Vec<(&str, &str)> = Vec::with_capacity(8);

    // Once a terminator is known absent from some position it is absent from
    // every later position, so remember it and stop rescanning (avoids O(n^2)).
    let mut no_cdata_end = false;
    let mut no_comment_end = false;
    let mut no_pi_end = false;
    let mut no_doctype_end = false;

    let mut pos = 0;
    while pos < len {
        if bytes[pos] != b'<' {
            let start = pos;
            while pos < len && bytes[pos] != b'<' {
                pos += 1;
            }
            let (ts, tl) = push_decoded_entities(&mut strings, &xml[start..pos]);
            let top = *stack.last().unwrap() as usize;
            build_nodes[top]
                .parts
                .push(Part::Text { start: ts, len: tl });
            continue;
        }

        // bytes[pos] == b'<'
        let rest = &bytes[pos..];

        // 1. CDATA: <![CDATA[...]]>
        if rest.starts_with(b"<![CDATA[") {
            if !no_cdata_end {
                if let Some(end_rel) = find_bytes(&rest[9..], b"]]>") {
                    let inner = &xml[pos + 9..pos + 9 + end_rel];
                    let (ts, tl) = push_str(&mut strings, inner);
                    let top = *stack.last().unwrap() as usize;
                    build_nodes[top]
                        .parts
                        .push(Part::Text { start: ts, len: tl });
                    pos += 9 + end_rel + 3;
                    continue;
                }
                no_cdata_end = true;
            }
        }
        // 2. Comment: <!--...-->
        else if rest.starts_with(b"<!--") {
            if !no_comment_end {
                if let Some(end_rel) = find_bytes(&rest[4..], b"-->") {
                    pos += 4 + end_rel + 3;
                    continue;
                }
                no_comment_end = true;
            }
        }
        // 3. Processing instruction: <?...?>
        else if rest.starts_with(b"<?") {
            if !no_pi_end {
                if let Some(end_rel) = find_bytes(&rest[2..], b"?>") {
                    pos += 2 + end_rel + 2;
                    continue;
                }
                no_pi_end = true;
            }
        }
        // 4. DOCTYPE: <!DOCTYPE...>
        else if rest.starts_with(b"<!DOCTYPE") {
            if !no_doctype_end {
                if let Some(end_rel) = rest[9..].iter().position(|&b| b == b'>') {
                    pos += 9 + end_rel + 1;
                    continue;
                }
                no_doctype_end = true;
            }
        }

        // 5. Element tag: <(/?)([A-Za-z_][\w:.-]*)((?:\s+[\w:.-]+\s*=\s*(?:"[^"]*"|'[^']*'))*)\s*(/?)>
        let mut p = pos + 1;
        let closing = if p < len && bytes[p] == b'/' {
            p += 1;
            true
        } else {
            false
        };

        if p < len && is_tag_start(bytes[p]) {
            let name_start_in_xml = p;
            p += 1;
            while p < len && is_name_char(bytes[p]) {
                p += 1;
            }
            let name_end_in_xml = p;

            tag_attrs.clear();
            let mut valid = true;
            loop {
                let after_ws = skip_ws(&xml, p);
                if after_ws >= len {
                    valid = false;
                    break;
                }
                if bytes[after_ws] == b'>' {
                    p = after_ws;
                    break;
                }
                if bytes[after_ws] == b'/' && after_ws + 1 < len && bytes[after_ws + 1] == b'>' {
                    p = after_ws;
                    break;
                }
                // Must have had at least 1 whitespace char before an attribute
                if after_ws == p {
                    valid = false;
                    break;
                }
                let attr_k_start = after_ws;
                let mut q = attr_k_start;
                while q < len && is_name_char(bytes[q]) {
                    q += 1;
                }
                if q == attr_k_start {
                    valid = false;
                    break;
                }
                let attr_k_end = q;
                q = skip_ws(&xml, q);
                if q >= len || bytes[q] != b'=' {
                    valid = false;
                    break;
                }
                q = skip_ws(&xml, q + 1);
                if q >= len || (bytes[q] != b'"' && bytes[q] != b'\'') {
                    valid = false;
                    break;
                }
                let quote = bytes[q];
                let val_start = q + 1;
                q = val_start;
                while q < len && bytes[q] != quote {
                    q += 1;
                }
                if q >= len {
                    valid = false;
                    break;
                }
                let val_end = q;
                tag_attrs.push((&xml[attr_k_start..attr_k_end], &xml[val_start..val_end]));
                p = val_end + 1;
            }

            if valid && p < len {
                let self_closing = if bytes[p] == b'/' {
                    p += 1;
                    true
                } else {
                    false
                };
                if p < len && bytes[p] == b'>' {
                    pos = p + 1;
                    if closing {
                        if stack.len() > 1 {
                            stack.pop();
                        }
                    } else {
                        let tag_name = &xml[name_start_in_xml..name_end_in_xml];
                        let (ns, nl) = push_str(&mut strings, tag_name);
                        let local_offset = tag_name
                            .as_bytes()
                            .iter()
                            .position(|&b| b == b':')
                            .map(|idx| (idx + 1) as u16)
                            .unwrap_or(0);

                        let a_start = attrs.len() as u32;
                        for &(k, v) in &tag_attrs {
                            let (ks, kl) = push_str(&mut strings, k);
                            let (vs, vl) = push_decoded_entities(&mut strings, v);
                            attrs.push(AttrSpan {
                                k_start: ks,
                                k_len: kl,
                                v_start: vs,
                                v_len: vl,
                            });
                        }
                        let a_len = attrs.len() as u32 - a_start;

                        let id = build_nodes.len() as u32;
                        build_nodes.push(BuildNode {
                            name_start: ns,
                            name_len: nl,
                            local_offset,
                            attrs_start: a_start,
                            attrs_len: a_len,
                            children: Vec::new(),
                            parts: Vec::new(),
                        });
                        let parent = *stack.last().unwrap() as usize;
                        build_nodes[parent].children.push(id);
                        build_nodes[parent].parts.push(Part::Elem(id));
                        if !self_closing {
                            stack.push(id);
                        }
                    }
                    continue;
                }
            }
        }

        // Unmatched '<' — skip single byte (matches JS RegExp.exec advancing past '<')
        pos += 1;
    }

    // Flatten children and parts into contiguous arena Vecs
    let total_children: usize = build_nodes.iter().map(|n| n.children.len()).sum();
    let total_parts: usize = build_nodes.iter().map(|n| n.parts.len()).sum();
    let mut flat_children = Vec::with_capacity(total_children);
    let mut flat_parts = Vec::with_capacity(total_parts);
    let mut nodes = Vec::with_capacity(build_nodes.len());

    for bn in build_nodes {
        let cs = flat_children.len() as u32;
        let cl = bn.children.len() as u32;
        flat_children.extend_from_slice(&bn.children);

        let ps = flat_parts.len() as u32;
        let pl = bn.parts.len() as u32;
        flat_parts.extend_from_slice(&bn.parts);

        nodes.push(NodeData {
            name_start: bn.name_start,
            name_len: bn.name_len,
            local_offset: bn.local_offset,
            attrs_start: bn.attrs_start,
            attrs_len: bn.attrs_len,
            children_start: cs,
            children_len: cl,
            parts_start: ps,
            parts_len: pl,
        });
    }

    XmlDoc {
        nodes,
        children: flat_children,
        parts: flat_parts,
        attrs,
        strings,
    }
}

impl XmlDoc {
    #[inline]
    pub(crate) fn str_slice(&self, start: u32, len: u32) -> &str {
        let s = start as usize;
        &self.strings[s..s + len as usize]
    }

    #[inline]
    pub(crate) fn node_name_str(&self, id: u32) -> &str {
        let n = &self.nodes[id as usize];
        self.str_slice(n.name_start, n.name_len)
    }

    #[inline]
    pub(crate) fn node_attr_str(&self, id: u32, key: &str) -> Option<&str> {
        let n = &self.nodes[id as usize];
        let s = n.attrs_start as usize;
        let slice = &self.attrs[s..s + n.attrs_len as usize];
        // Last matching attribute wins (same as JS `attrs[k] = v`)
        for a in slice.iter().rev() {
            if self.str_slice(a.k_start, a.k_len) == key {
                return Some(self.str_slice(a.v_start, a.v_len));
            }
        }
        None
    }

    #[inline]
    fn node_local<'a>(&'a self, n: &NodeData) -> &'a str {
        let full = self.str_slice(n.name_start, n.name_len);
        &full[n.local_offset as usize..]
    }

    #[inline]
    pub(crate) fn node_children(&self, id: u32) -> &[u32] {
        let n = &self.nodes[id as usize];
        let s = n.children_start as usize;
        &self.children[s..s + n.children_len as usize]
    }

    pub(crate) fn path_ids_slice(&self, id: u32, names: &[&str]) -> Vec<u32> {
        let mut cur = vec![id];
        let mut next = Vec::new();
        for &name in names {
            next.clear();
            for &nid in &cur {
                for &cid in self.node_children(nid) {
                    if self.node_local(&self.nodes[cid as usize]) == name {
                        next.push(cid);
                    }
                }
            }
            std::mem::swap(&mut cur, &mut next);
            if cur.is_empty() {
                break;
            }
        }
        cur
    }

    pub(crate) fn first_path_id(&self, id: u32, names: &[&str]) -> Option<u32> {
        let mut cur = vec![id];
        let mut next = Vec::new();
        for &name in names {
            next.clear();
            for &nid in &cur {
                for &cid in self.node_children(nid) {
                    if self.node_local(&self.nodes[cid as usize]) == name {
                        next.push(cid);
                    }
                }
            }
            std::mem::swap(&mut cur, &mut next);
            if cur.is_empty() {
                return None;
            }
        }
        cur.first().copied()
    }

    pub(crate) fn text_of_id(&self, id: u32) -> String {
        let raw = self.collect_full_text(id);
        let mut out = String::with_capacity(raw.len());
        let mut in_ws = false;
        for ch in raw.chars() {
            if is_js_ws_char(ch) {
                if !out.is_empty() {
                    in_ws = true;
                }
            } else {
                if in_ws {
                    out.push(' ');
                    in_ws = false;
                }
                out.push(ch);
            }
        }
        out
    }

    pub(crate) fn node_attrs_vec(&self, id: u32) -> Vec<(&str, &str)> {
        let n = &self.nodes[id as usize];
        let s = n.attrs_start as usize;
        let slice = &self.attrs[s..s + n.attrs_len as usize];
        slice
            .iter()
            .map(|a| {
                (
                    self.str_slice(a.k_start, a.k_len),
                    self.str_slice(a.v_start, a.v_len),
                )
            })
            .collect()
    }

    pub(crate) fn full_text_id(&self, id: u32) -> String {
        self.collect_full_text(id)
    }

    #[inline]
    pub(crate) fn node_local_str(&self, id: u32) -> &str {
        self.node_local(&self.nodes[id as usize])
    }

    pub(crate) fn children_named_ids(&self, id: u32, local_name: &str) -> Vec<u32> {
        self.node_children(id)
            .iter()
            .copied()
            .filter(|&cid| self.node_local(&self.nodes[cid as usize]) == local_name)
            .collect()
    }

    pub(crate) fn descendants_named_ids(&self, id: u32, local_name: &str) -> Vec<u32> {
        let mut out = Vec::new();
        let mut stack: Vec<(u32, usize)> = vec![(id, 0)];
        while let Some((cur, idx)) = stack.last_mut() {
            let kids = self.node_children(*cur);
            if *idx >= kids.len() {
                stack.pop();
                continue;
            }
            let cid = kids[*idx];
            *idx += 1;
            if self.node_local(&self.nodes[cid as usize]) == local_name {
                out.push(cid);
            }
            if self.nodes[cid as usize].children_len > 0 {
                stack.push((cid, 0));
            }
        }
        out
    }

    pub(crate) fn own_text_id(&self, id: u32) -> String {
        let mut out = String::new();
        for &p in self.node_parts(id) {
            if let Part::Text { start, len } = p {
                out.push_str(self.str_slice(start, len));
            }
        }
        out
    }

    #[inline]
    fn node_parts(&self, id: u32) -> &[Part] {
        let n = &self.nodes[id as usize];
        let s = n.parts_start as usize;
        &self.parts[s..s + n.parts_len as usize]
    }

    fn collect_full_text(&self, id: u32) -> String {
        let mut out = String::new();
        let mut stack: Vec<(u32, usize)> = vec![(id, 0)];
        while let Some((cur, idx)) = stack.last_mut() {
            let parts = self.node_parts(*cur);
            if *idx >= parts.len() {
                stack.pop();
                continue;
            }
            let p = parts[*idx];
            *idx += 1;
            match p {
                Part::Text { start, len } => out.push_str(self.str_slice(start, len)),
                Part::Elem(child) => stack.push((child, 0)),
            }
        }
        out
    }
}

impl XmlDoc {
    pub fn text_of(&self, id: u32) -> String {
        let raw = self.collect_full_text(id);
        let mut out = String::with_capacity(raw.len());
        let mut in_ws = false;
        for ch in raw.chars() {
            if is_js_ws_char(ch) {
                if !out.is_empty() {
                    in_ws = true;
                }
            } else {
                if in_ws {
                    out.push(' ');
                    in_ws = false;
                }
                out.push(ch);
            }
        }
        out
    }

    pub fn block_text(&self, id: u32) -> String {
        let raw = self.collect_full_text(id);
        // 1. \r\n? -> \n
        // 2. [ \t]+ -> " "
        // 3. \n{3,} -> "\n\n"
        // 4. trim JS whitespace
        let mut out = String::with_capacity(raw.len());
        let mut chars = raw.chars().peekable();
        let mut nl_run: u32 = 0;
        let mut sp_run = false;

        while let Some(ch) = chars.next() {
            let c = if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                '\n'
            } else {
                ch
            };

            if c == '\n' {
                if sp_run {
                    out.push(' ');
                    sp_run = false;
                }
                nl_run += 1;
                if nl_run <= 2 {
                    out.push('\n');
                }
            } else if c == ' ' || c == '\t' {
                nl_run = 0;
                sp_run = true;
            } else {
                nl_run = 0;
                if sp_run {
                    out.push(' ');
                    sp_run = false;
                }
                out.push(c);
            }
        }
        if sp_run {
            out.push(' ');
        }
        out.trim_matches(is_js_ws_char).to_owned()
    }
}

#[cfg(test)]
mod unterminated_tests {
    use super::*;

    #[test]
    fn unterminated_constructs_do_not_hang() {
        for pat in ["<![CDATA[", "<!--", "<?x ", "<!DOCTYPE "] {
            let s = pat.repeat(20000);
            let _ = parse_xml_str(&s);
        }
    }
}

#[cfg(test)]
#[path = "xml_parity_tests.rs"]
mod parity_tests;
