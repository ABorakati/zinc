//! Pure-Rust HTML -> GitHub Flavored Markdown (GFM) converter.
//!
//! Replaces `turndown` + `turndown-plugin-gfm` + `linkedom` with a zero-unsafe,
//! single-pass HTML tokenizer and direct GFM renderer matching Zinc's
//! `noteHtml.ts` options (`atx` headings, `-` bullets, fenced code blocks,
//! `*`/`**` emphasis, `---` horizontal rules, GFM tables, strikethrough, and
//! task lists).

use crate::sanitize::{
    decode_html_entities, find_bytes, find_tag_end, is_safe_href, is_safe_img_src,
    is_void_tag_ascii, parse_raw_attributes, skip_raw_block,
};

const MAX_NESTING_DEPTH: usize = 128;

#[derive(Debug)]
enum HtmlNode {
    Text(String),
    Element(Element),
}

#[derive(Debug)]
struct Element {
    tag: String,
    attrs: Vec<(String, String)>,
    children: Vec<HtmlNode>,
}

impl Element {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn has_attr(&self, name: &str) -> bool {
        self.attrs.iter().any(|(k, _)| k == name)
    }

    fn has_class(&self, class_name: &str) -> bool {
        self.attr("class")
            .is_some_and(|c| c.split_ascii_whitespace().any(|tok| tok == class_name))
    }
}

/// Convert note HTML to GitHub Flavored Markdown (GFM).
pub fn html_to_markdown(html: &str) -> String {
    if html.trim().is_empty() {
        return String::new();
    }
    let root = parse_html_tree(html);
    let mut ctx = RenderCtx::default();
    let raw = render_children(&root.children, true, &mut ctx);
    normalize_markdown(&raw)
}

fn parse_html_tree(html: &str) -> Element {
    let mut stack: Vec<Element> = vec![Element {
        tag: "#root".to_owned(),
        attrs: Vec::new(),
        children: Vec::new(),
    }];

    let bytes = html.as_bytes();
    let mut i = 0usize;
    let mut text_start = 0usize;

    let flush_text = |stack: &mut Vec<Element>, text: &str| {
        if text.is_empty() {
            return;
        }
        let cleaned = if text.contains('\0') {
            decode_html_entities(&text.replace('\0', ""))
        } else {
            decode_html_entities(text)
        };
        if !cleaned.is_empty() {
            if let Some(top) = stack.last_mut() {
                if let Some(HtmlNode::Text(prev)) = top.children.last_mut() {
                    prev.push_str(&cleaned);
                } else {
                    top.children.push(HtmlNode::Text(cleaned));
                }
            }
        }
    };

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }

        // HTML comment <!-- ... -->
        if bytes[i..].starts_with(b"<!--") {
            flush_text(&mut stack, &html[text_start..i]);
            if let Some(end) = find_bytes(&bytes[i + 4..], b"-->") {
                i = i + 4 + end + 3;
            } else {
                i = bytes.len();
            }
            text_start = i;
            continue;
        }

        // Skip <script>, <style>, <noscript>, <template> blocks completely
        if let Some(skip_end) = skip_raw_block(bytes, i) {
            flush_text(&mut stack, &html[text_start..i]);
            i = skip_end;
            text_start = i;
            continue;
        }

        // Check if this '<' starts a plausible tag (`</letter`, `<letter`, `<!`, `<?`)
        if i + 1 >= bytes.len() {
            i += 1;
            continue;
        }
        let next_b = bytes[i + 1];
        if !(next_b.is_ascii_alphabetic() || matches!(next_b, b'/' | b'!' | b'?')) {
            i += 1;
            continue;
        }

        let Some(gt_rel) = find_tag_end(&bytes[i + 1..]) else {
            i += 1;
            continue;
        };

        let tag_end = i + 1 + gt_rel;
        let inner = html[i + 1..tag_end].trim();

        // Skip doctype / processing instructions
        if inner.starts_with('!') || inner.starts_with('?') {
            flush_text(&mut stack, &html[text_start..i]);
            i = tag_end + 1;
            text_start = i;
            continue;
        }

        // Closing tag
        if let Some(close_rest) = inner.strip_prefix('/') {
            let name_end = close_rest
                .find(|c: char| c.is_ascii_whitespace() || c == '/')
                .unwrap_or(close_rest.len());
            let close_tag = close_rest[..name_end].to_ascii_lowercase();
            if close_tag.is_empty() || !close_tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                i += 1;
                continue;
            }
            flush_text(&mut stack, &html[text_start..i]);
            close_to_tag(&mut stack, &close_tag);
            i = tag_end + 1;
            text_start = i;
            continue;
        }

        // Opening tag
        let self_closing = inner.ends_with('/');
        let inner_trimmed = inner.trim_end_matches('/').trim_end();
        let name_end = inner_trimmed
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(inner_trimmed.len());
        let tag_name = inner_trimmed[..name_end].to_ascii_lowercase();
        if tag_name.is_empty()
            || !tag_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b':')
        {
            i += 1;
            continue;
        }

        flush_text(&mut stack, &html[text_start..i]);
        let attr_str = inner_trimmed[name_end..].trim();
        let attrs = parse_raw_attributes(attr_str);

        // Implicitly close sibling tags for forgiving HTML parsing
        auto_close_for_open(&mut stack, &tag_name);

        let el = Element {
            tag: tag_name.clone(),
            attrs,
            children: Vec::new(),
        };

        if self_closing || is_void_tag_ascii(&tag_name) || stack.len() >= MAX_NESTING_DEPTH {
            if let Some(top) = stack.last_mut() {
                top.children.push(HtmlNode::Element(el));
            }
        } else {
            stack.push(el);
        }

        i = tag_end + 1;
        text_start = i;
    }

    flush_text(&mut stack, &html[text_start..]);

    while stack.len() > 1 {
        let child = stack.pop().unwrap();
        if let Some(parent) = stack.last_mut() {
            parent.children.push(HtmlNode::Element(child));
        }
    }

    stack.pop().unwrap()
}

fn close_to_tag(stack: &mut Vec<Element>, target: &str) {
    if let Some(pos) = stack.iter().rposition(|el| el.tag == target) {
        if pos > 0 {
            while stack.len() > pos {
                let child = stack.pop().unwrap();
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(HtmlNode::Element(child));
                }
            }
        }
    }
}

fn auto_close_for_open(stack: &mut Vec<Element>, opening: &str) {
    // Implicitly close <p> when another block element opens
    if is_block_tag(opening) && stack.last().is_some_and(|el| el.tag == "p") {
        let p = stack.pop().unwrap();
        if let Some(parent) = stack.last_mut() {
            parent.children.push(HtmlNode::Element(p));
        }
    }
    // Implicitly close <li> when a sibling <li> opens directly inside the same list
    if opening == "li" && stack.last().is_some_and(|el| el.tag == "li") {
        let li = stack.pop().unwrap();
        if let Some(parent) = stack.last_mut() {
            parent.children.push(HtmlNode::Element(li));
        }
    }
    // Implicitly close <td>/<th> when another <td>/<th>/<tr> opens
    if matches!(opening, "td" | "th" | "tr") {
        while stack
            .last()
            .is_some_and(|el| matches!(el.tag.as_str(), "td" | "th"))
        {
            let cell = stack.pop().unwrap();
            if let Some(parent) = stack.last_mut() {
                parent.children.push(HtmlNode::Element(cell));
            }
        }
        if opening == "tr" && stack.last().is_some_and(|el| el.tag == "tr") {
            let row = stack.pop().unwrap();
            if let Some(parent) = stack.last_mut() {
                parent.children.push(HtmlNode::Element(row));
            }
        }
    }
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "blockquote"
            | "pre"
            | "hr"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "aside"
            | "nav"
            | "details"
            | "summary"
            | "figure"
            | "figcaption"
            | "dl"
            | "dt"
            | "dd"
    )
}

#[derive(Default, Clone)]
struct RenderCtx {
    in_table_cell: bool,
    in_math: bool,
    list_depth: usize,
}

fn is_block_node(node: &HtmlNode) -> bool {
    matches!(node, HtmlNode::Element(el) if is_block_tag(&el.tag))
}

fn render_children(nodes: &[HtmlNode], parent_is_block: bool, ctx: &mut RenderCtx) -> String {
    let mut out = String::new();
    for (idx, node) in nodes.iter().enumerate() {
        if let HtmlNode::Text(t) = node {
            if t.bytes().all(|b| b.is_ascii_whitespace()) {
                let prev_block = if idx == 0 {
                    parent_is_block
                } else {
                    is_block_node(&nodes[idx - 1])
                };
                let next_block = if idx + 1 == nodes.len() {
                    parent_is_block
                } else {
                    is_block_node(&nodes[idx + 1])
                };
                if prev_block || next_block {
                    continue;
                }
            }
        }
        out.push_str(&render_node(node, ctx));
    }
    out
}

fn collect_plain_text(nodes: &[HtmlNode], out: &mut String) {
    for node in nodes {
        match node {
            HtmlNode::Text(t) => out.push_str(t),
            HtmlNode::Element(el) => {
                if el.tag == "br" {
                    out.push('\n');
                } else {
                    collect_plain_text(&el.children, out);
                }
            }
        }
    }
}

fn render_node(node: &HtmlNode, ctx: &mut RenderCtx) -> String {
    match node {
        HtmlNode::Text(text) => render_text(text, ctx),
        HtmlNode::Element(el) => render_element(el, ctx),
    }
}

fn render_text(text: &str, ctx: &RenderCtx) -> String {
    let collapsed = collapse_html_whitespace(text);
    if ctx.in_math {
        return collapsed;
    }
    if ctx.in_table_cell {
        return collapsed.replace('|', "\\|");
    }
    collapsed
}

fn collapse_html_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn render_element(el: &Element, ctx: &mut RenderCtx) -> String {
    match el.tag.as_str() {
        "#root" | "html" | "body" | "main" | "section" | "article" | "header" | "footer"
        | "aside" | "nav" | "figure" | "figcaption" | "details" | "address" | "dl" => {
            let inner = render_children(&el.children, true, ctx);
            if inner.trim().is_empty() {
                String::new()
            } else {
                format!("\n\n{}\n\n", inner.trim_matches('\n'))
            }
        }
        "div" => {
            let inner = render_children(&el.children, true, ctx);
            if inner.trim().is_empty() {
                String::new()
            } else {
                format!("\n\n{}\n\n", trim_blank_edges(&inner))
            }
        }
        "summary" | "dt" | "dd" => {
            let inner = render_children(&el.children, true, ctx);
            let trimmed = inner.trim();
            if trimmed.is_empty() {
                String::new()
            } else {
                format!("\n\n{trimmed}\n\n")
            }
        }
        "p" => {
            let inner = render_children(&el.children, true, ctx);
            let trimmed = trim_inline_paragraph(&inner);
            if trimmed.is_empty() {
                String::new()
            } else if ctx.in_table_cell {
                format!("{trimmed} ")
            } else {
                format!("\n\n{trimmed}\n\n")
            }
        }
        "br" => {
            if ctx.in_table_cell {
                "<br>".to_owned()
            } else {
                "  \n".to_owned()
            }
        }
        "hr" => "\n\n---\n\n".to_owned(),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = (el.tag.as_bytes()[1] - b'0') as usize;
            let inner = render_children(&el.children, true, ctx);
            let text = inner.trim().replace('\n', " ");
            if text.is_empty() {
                String::new()
            } else {
                let hashes = "#".repeat(level);
                format!("\n\n{hashes} {text}\n\n")
            }
        }
        "strong" | "b" => wrap_inline_mark(el, ctx, "**"),
        "em" | "i" => wrap_inline_mark(el, ctx, "*"),
        "s" | "del" | "strike" => wrap_inline_mark(el, ctx, "~~"),
        "sup" => wrap_inline_html_tag(el, ctx, "sup"),
        "sub" => wrap_inline_html_tag(el, ctx, "sub"),
        "code" => {
            let mut raw = String::new();
            collect_plain_text(&el.children, &mut raw);
            format_inline_code(&raw)
        }
        "pre" => render_pre(el),
        "blockquote" => render_blockquote(el, ctx),
        "ul" => render_list(el, ctx, false),
        "ol" => render_list(el, ctx, true),
        "li" => render_list_item(el, ctx, "- "),
        "a" => render_link(el, ctx),
        "img" => render_image(el),
        "table" => render_table(el, ctx),
        "input" => String::new(), // checkboxes are handled in render_list_item
        "span" => {
            let is_math = el.has_class("math");
            let prev_math = ctx.in_math;
            if is_math {
                ctx.in_math = true;
            }
            let inner = render_children(&el.children, false, ctx);
            ctx.in_math = prev_math;
            inner
        }
        // Harmless inline/unknown elements preserve their children
        _ => render_children(&el.children, false, ctx),
    }
}

fn wrap_inline_mark(el: &Element, ctx: &mut RenderCtx, delim: &str) -> String {
    let inner = render_children(&el.children, false, ctx);
    if inner.trim().is_empty() {
        return String::new();
    }
    // Preserve leading/trailing spaces outside the delimiter (CommonMark-friendly)
    let lead_len = inner.len() - inner.trim_start_matches(' ').len();
    let trail_len = inner.len() - inner.trim_end_matches(' ').len();
    let core_end = inner.len().saturating_sub(trail_len);
    if lead_len >= core_end {
        return String::new();
    }
    let lead = &inner[..lead_len];
    let core = &inner[lead_len..core_end];
    let trail = &inner[core_end..];
    format!("{lead}{delim}{core}{delim}{trail}")
}

fn wrap_inline_html_tag(el: &Element, ctx: &mut RenderCtx, tag: &str) -> String {
    let inner = render_children(&el.children, false, ctx);
    if inner.is_empty() {
        return String::new();
    }
    format!("<{tag}>{inner}</{tag}>")
}

fn format_inline_code(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let max_run = max_char_run(raw, '`');
    let fence = "`".repeat(max_run + 1);
    let needs_pad = raw.starts_with('`')
        || raw.ends_with('`')
        || (raw.starts_with(' ') && raw.ends_with(' ') && raw.bytes().any(|b| b != b' '));
    if needs_pad {
        format!("{fence} {raw} {fence}")
    } else {
        format!("{fence}{raw}{fence}")
    }
}

fn render_pre(el: &Element) -> String {
    // Detect optional language from <pre class="language-..."> or single <code class="language-...">
    let mut lang = extract_code_lang(el);
    let mut raw = String::new();

    // Check if there is a single meaningful <code> child
    let code_child = find_single_code_child(&el.children);
    if let Some(code_el) = code_child {
        if lang.is_none() {
            lang = extract_code_lang(code_el);
        }
        collect_plain_text(&code_el.children, &mut raw);
    } else {
        collect_plain_text(&el.children, &mut raw);
    }

    // Normalize CRLF -> LF
    if raw.contains('\r') {
        raw = raw.replace("\r\n", "\n").replace('\r', "\n");
    }
    // HTML spec strips one leading newline directly after <pre>
    if let Some(stripped) = raw.strip_prefix('\n') {
        raw = stripped.to_owned();
    }
    // Remove single trailing newline before closing fence
    if raw.ends_with('\n') {
        raw.pop();
    }

    let fence_len = (max_char_run(&raw, '`') + 1).max(3);
    let fence = "`".repeat(fence_len);
    let info = lang.unwrap_or_default();
    if raw.is_empty() {
        format!("\n\n{fence}{info}\n{fence}\n\n")
    } else {
        format!("\n\n{fence}{info}\n{raw}\n{fence}\n\n")
    }
}

fn find_single_code_child(children: &[HtmlNode]) -> Option<&Element> {
    let mut found = None;
    for child in children {
        match child {
            HtmlNode::Text(t) if t.trim().is_empty() => continue,
            HtmlNode::Element(el) if el.tag == "code" => {
                if found.is_some() {
                    return None;
                }
                found = Some(el);
            }
            _ => return None,
        }
    }
    found
}

fn extract_code_lang(el: &Element) -> Option<String> {
    let class = el.attr("class")?;
    for tok in class.split_ascii_whitespace() {
        if let Some(lang) = tok
            .strip_prefix("language-")
            .or_else(|| tok.strip_prefix("lang-"))
        {
            if !lang.is_empty() {
                return Some(lang.to_owned());
            }
        }
    }
    None
}

fn render_blockquote(el: &Element, ctx: &mut RenderCtx) -> String {
    let inner = normalize_markdown(&render_children(&el.children, true, ctx));
    if inner.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\n");
    for (idx, line) in inner.lines().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if line.is_empty() {
            out.push('>');
        } else {
            out.push_str("> ");
            out.push_str(line);
        }
    }
    out.push_str("\n\n");
    out
}

fn render_list(el: &Element, ctx: &mut RenderCtx, ordered: bool) -> String {
    let start_num: i64 = if ordered {
        el.attr("start")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&n| n >= 0)
            .unwrap_or(1)
    } else {
        1
    };

    ctx.list_depth += 1;
    let mut items: Vec<String> = Vec::new();
    let mut index = start_num;

    for child in &el.children {
        if let HtmlNode::Element(item) = child {
            if item.tag == "li" {
                let marker = if ordered {
                    let m = format!("{index}. ");
                    index += 1;
                    m
                } else {
                    "- ".to_owned()
                };
                let rendered = render_list_item(item, ctx, &marker);
                if !rendered.is_empty() {
                    items.push(rendered);
                }
            }
        }
    }
    ctx.list_depth -= 1;

    if items.is_empty() {
        return String::new();
    }

    let joined = items.join("\n");
    if ctx.list_depth == 0 {
        format!("\n\n{joined}\n\n")
    } else {
        format!("\n{joined}")
    }
}

fn render_list_item(el: &Element, ctx: &mut RenderCtx, marker: &str) -> String {
    // Detect GFM task-list checkbox (<input type="checkbox" ...>)
    let checkbox = detect_task_checkbox(&el.children);
    let prefix = match checkbox {
        Some(true) => format!("{marker}[x] "),
        Some(false) => format!("{marker}[ ] "),
        None => marker.to_owned(),
    };

    // Unwrap tight single-paragraph list items (like Zotero's <li><p>text</p><ul>...</ul></li>)
    let indent = " ".repeat(marker.len());
    let mut blocks: Vec<(bool, String)> = Vec::new(); // (is_nested_list, content)
    let mut inline_buf = String::new();

    let flush_inline = |buf: &mut String, blocks: &mut Vec<(bool, String)>| {
        let trimmed = trim_inline_paragraph(buf);
        buf.clear();
        if !trimmed.is_empty() {
            blocks.push((false, trimmed));
        }
    };

    for child in &el.children {
        match child {
            HtmlNode::Element(c) if c.tag == "ul" || c.tag == "ol" => {
                flush_inline(&mut inline_buf, &mut blocks);
                let nested = render_element(c, ctx);
                let trimmed = nested.trim_matches('\n');
                if !trimmed.is_empty() {
                    blocks.push((true, trimmed.to_owned()));
                }
            }
            HtmlNode::Element(c) if c.tag == "p" => {
                flush_inline(&mut inline_buf, &mut blocks);
                let rendered = render_children(&c.children, true, ctx);
                let trimmed = trim_inline_paragraph(&rendered);
                if !trimmed.is_empty() {
                    blocks.push((false, trimmed));
                }
            }
            HtmlNode::Element(c) if is_block_tag(&c.tag) => {
                flush_inline(&mut inline_buf, &mut blocks);
                let rendered = normalize_markdown(&render_element(c, ctx));
                if !rendered.is_empty() {
                    blocks.push((false, rendered));
                }
            }
            _ => {
                inline_buf.push_str(&render_node(child, ctx));
            }
        }
    }
    flush_inline(&mut inline_buf, &mut blocks);

    if blocks.is_empty() {
        return if checkbox.is_some() {
            prefix.trim_end().to_owned()
        } else {
            String::new()
        };
    }

    let mut out = String::new();
    for (idx, (is_nested_list, block)) in blocks.iter().enumerate() {
        if idx == 0 {
            if *is_nested_list {
                out.push_str(prefix.trim_end());
                for line in block.lines() {
                    out.push('\n');
                    if !line.is_empty() {
                        out.push_str(&indent);
                        out.push_str(line);
                    }
                }
            } else {
                let mut lines = block.lines();
                if let Some(first) = lines.next() {
                    out.push_str(&prefix);
                    out.push_str(first);
                }
                for line in lines {
                    out.push('\n');
                    if !line.is_empty() {
                        out.push_str(&indent);
                        out.push_str(line);
                    }
                }
            }
        } else if *is_nested_list {
            for line in block.lines() {
                out.push('\n');
                if !line.is_empty() {
                    out.push_str(&indent);
                    out.push_str(line);
                }
            }
        } else {
            // Continuation block inside <li> (second paragraph or blockquote)
            out.push_str("\n\n");
            for (l_idx, line) in block.lines().enumerate() {
                if l_idx > 0 {
                    out.push('\n');
                }
                if !line.is_empty() {
                    out.push_str(&indent);
                    out.push_str(line);
                }
            }
        }
    }
    out
}

fn detect_task_checkbox(children: &[HtmlNode]) -> Option<bool> {
    for child in children {
        match child {
            HtmlNode::Text(t) if t.trim().is_empty() => continue,
            HtmlNode::Element(el)
                if el.tag == "input"
                    && el
                        .attr("type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("checkbox")) =>
            {
                return Some(el.has_attr("checked"));
            }
            HtmlNode::Element(el) if el.tag == "p" => {
                return detect_task_checkbox(&el.children);
            }
            _ => return None,
        }
    }
    None
}

fn render_link(el: &Element, ctx: &mut RenderCtx) -> String {
    let label = render_children(&el.children, false, ctx);
    let label_trimmed = label.trim();
    let Some(href) = el.attr("href") else {
        return label;
    };
    let href = href.trim();
    if !is_safe_href(href) {
        return label;
    }
    let display = if label_trimmed.is_empty() {
        href
    } else {
        label_trimmed
    };
    let safe_dest = format_md_url(href);
    let title_part = match el.attr("title").map(str::trim).filter(|t| !t.is_empty()) {
        Some(title) => format!(" \"{}\"", title.replace('\\', "\\\\").replace('"', "\\\"")),
        None => String::new(),
    };
    format!("[{display}]({safe_dest}{title_part})")
}

fn render_image(el: &Element) -> String {
    let alt = el
        .attr("alt")
        .unwrap_or("")
        .replace('[', "\\[")
        .replace(']', "\\]");
    let Some(src) = el.attr("src").map(str::trim) else {
        return alt;
    };
    if !is_safe_img_src(src) {
        return alt;
    }
    let safe_dest = format_md_url(src);
    let title_part = match el.attr("title").map(str::trim).filter(|t| !t.is_empty()) {
        Some(title) => format!(" \"{}\"", title.replace('\\', "\\\\").replace('"', "\\\"")),
        None => String::new(),
    };
    format!("![{alt}]({safe_dest}{title_part})")
}

fn format_md_url(url: &str) -> String {
    if url.contains(' ') || url.contains('\t') {
        format!("<{url}>")
    } else if url.contains('(') || url.contains(')') {
        url.replace('(', "%28").replace(')', "%29")
    } else {
        url.to_owned()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ColAlign {
    None,
    Left,
    Center,
    Right,
}

fn render_table(el: &Element, ctx: &mut RenderCtx) -> String {
    let mut raw_rows: Vec<&Element> = Vec::new();
    collect_table_rows(el, &mut raw_rows);
    if raw_rows.is_empty() {
        return String::new();
    }

    // Build grid honoring colspan and rowspan
    let mut grid: Vec<Vec<Option<String>>> = Vec::with_capacity(raw_rows.len());
    let mut alignments: Vec<ColAlign> = Vec::new();

    let prev_in_cell = ctx.in_table_cell;
    ctx.in_table_cell = true;

    for (r_idx, tr) in raw_rows.iter().enumerate() {
        while grid.len() <= r_idx {
            grid.push(Vec::new());
        }
        let mut col = 0usize;
        for child in &tr.children {
            let HtmlNode::Element(cell) = child else {
                continue;
            };
            if cell.tag != "td" && cell.tag != "th" {
                continue;
            }
            // Advance past cells already occupied by a previous rowspan
            while col < grid[r_idx].len() && grid[r_idx][col].is_some() {
                col += 1;
            }

            let colspan = cell
                .attr("colspan")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 32);
            let rowspan = cell
                .attr("rowspan")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 32);

            let rendered = render_children(&cell.children, true, ctx);
            let cell_text = collapse_table_cell(&rendered);

            if r_idx == 0 {
                let align = detect_cell_align(cell);
                if alignments.len() < col + colspan {
                    alignments.resize(col + colspan, ColAlign::None);
                }
                for dc in 0..colspan {
                    alignments[col + dc] = align;
                }
            }

            for dr in 0..rowspan {
                let target_r = r_idx + dr;
                while grid.len() <= target_r {
                    grid.push(Vec::new());
                }
                if grid[target_r].len() < col + colspan {
                    grid[target_r].resize(col + colspan, None);
                }
                for dc in 0..colspan {
                    if dr == 0 && dc == 0 {
                        grid[target_r][col + dc] = Some(cell_text.clone());
                    } else if grid[target_r][col + dc].is_none() {
                        grid[target_r][col + dc] = Some(String::new());
                    }
                }
            }
            col += colspan;
        }
    }

    ctx.in_table_cell = prev_in_cell;

    let col_count = grid.iter().map(Vec::len).max().unwrap_or(0);
    if col_count == 0 {
        return String::new();
    }
    alignments.resize(col_count, ColAlign::None);

    let mut out = String::from("\n\n");
    for (r_idx, row) in grid.iter().enumerate() {
        out.push('|');
        for c in 0..col_count {
            let val = row.get(c).and_then(|opt| opt.as_deref()).unwrap_or("");
            out.push(' ');
            out.push_str(val);
            out.push_str(" |");
        }
        out.push('\n');

        if r_idx == 0 {
            out.push('|');
            for &align in &alignments {
                let sep = match align {
                    ColAlign::None => "---",
                    ColAlign::Left => ":---",
                    ColAlign::Center => ":---:",
                    ColAlign::Right => "---:",
                };
                out.push(' ');
                out.push_str(sep);
                out.push_str(" |");
            }
            out.push('\n');
        }
    }
    out.push('\n');
    out
}

fn collect_table_rows<'a>(el: &'a Element, rows: &mut Vec<&'a Element>) {
    for child in &el.children {
        if let HtmlNode::Element(c) = child {
            match c.tag.as_str() {
                "tr" => rows.push(c),
                "thead" | "tbody" | "tfoot" => collect_table_rows(c, rows),
                _ => {}
            }
        }
    }
}

fn detect_cell_align(cell: &Element) -> ColAlign {
    if let Some(align) = cell.attr("align") {
        let lower = align.trim().to_ascii_lowercase();
        return match lower.as_str() {
            "left" => ColAlign::Left,
            "center" => ColAlign::Center,
            "right" => ColAlign::Right,
            _ => ColAlign::None,
        };
    }
    if let Some(style) = cell.attr("style") {
        for decl in style.split(';') {
            if let Some((k, v)) = decl.split_once(':') {
                if k.trim().eq_ignore_ascii_case("text-align") {
                    let lower = v.trim().to_ascii_lowercase();
                    return match lower.as_str() {
                        "left" => ColAlign::Left,
                        "center" => ColAlign::Center,
                        "right" => ColAlign::Right,
                        _ => ColAlign::None,
                    };
                }
            }
        }
    }
    ColAlign::None
}

fn collapse_table_cell(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.trim().chars() {
        if ch == '\n' || ch == '\r' || ch == '\t' || ch == ' ' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

fn trim_inline_paragraph(s: &str) -> String {
    // Trim leading/trailing spaces on the whole paragraph while preserving
    // intentional hard breaks (`  \n`) inside the paragraph.
    let trimmed_start = s.trim_start_matches([' ', '\t', '\n', '\r']);
    trimmed_start.trim_end_matches([' ', '\t', '\n', '\r']).to_owned()
}

fn trim_blank_edges(s: &str) -> &str {
    s.trim_matches('\n')
}

fn max_char_run(s: &str, target: char) -> usize {
    let mut max = 0usize;
    let mut cur = 0usize;
    for ch in s.chars() {
        if ch == target {
            cur += 1;
            if cur > max {
                max = cur;
            }
        } else {
            cur = 0;
        }
    }
    max
}

fn normalize_markdown(raw: &str) -> String {
    // Collapse 3+ consecutive newlines to 2, trim leading/trailing blank lines.
    let mut out = String::with_capacity(raw.len());
    let mut nl_run = 0usize;
    let mut started = false;

    for ch in raw.chars() {
        if ch == '\n' {
            if !started {
                continue;
            }
            nl_run += 1;
            if nl_run <= 2 {
                out.push('\n');
            }
        } else {
            started = true;
            nl_run = 0;
            out.push(ch);
        }
    }

    while out.ends_with('\n') || out.ends_with('\r') {
        out.pop();
    }
    out
}
