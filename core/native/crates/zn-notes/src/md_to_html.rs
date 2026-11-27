//! Pure-Rust GitHub Flavored Markdown (GFM) -> HTML converter.
//!
//! Replaces `marked` (`{ gfm: true, breaks: true }`) with a zero-unsafe,
//! pure-Rust block + inline Markdown parser that produces safe HTML matching
//! Zotero/Zinc note conventions (literal quotes in text nodes, safe URL
//! filtering, GFM tables, strikethrough, task lists, autolinks, and safe
//! inline `<sup>`/`<sub>`/`<br>` passthrough).

use crate::sanitize::{
    decode_entity_body, is_safe_href, is_safe_img_src, push_escaped_html_attr,
    push_escaped_html_text,
};

const MAX_BLOCK_DEPTH: usize = 64;
const MAX_INLINE_DEPTH: usize = 32;

/// Convert GitHub Flavored Markdown (GFM) to sanitized HTML.
pub fn markdown_to_html(md: &str) -> String {
    if md.trim().is_empty() {
        return String::new();
    }
    let normalized;
    let src = if md.contains('\r') {
        normalized = md.replace("\r\n", "\n").replace('\r', "\n");
        normalized.as_str()
    } else {
        md
    };
    let lines: Vec<&str> = src.split('\n').collect();
    let mut out = String::with_capacity(md.len() + md.len() / 4);
    parse_blocks(&lines, 0, &mut out);
    while out.ends_with('\n') {
        out.pop();
    }
    out
}

fn parse_blocks(lines: &[&str], depth: usize, out: &mut String) {
    let mut i = 0usize;
    let n = lines.len();

    while i < n {
        let line = lines[i];

        // 1. Blank line
        if line.trim().is_empty() {
            i += 1;
            continue;
        }

        // 2. Fenced code block (``` or ~~~)
        if let Some((fence_char, fence_len, indent, info)) = parse_code_fence_open(line) {
            i += 1;
            let mut code = String::new();
            while i < n {
                if is_code_fence_close(lines[i], fence_char, fence_len) {
                    i += 1;
                    break;
                }
                let body_line = strip_up_to_spaces(lines[i], indent);
                code.push_str(body_line);
                code.push('\n');
                i += 1;
            }
            let lang = info.split_ascii_whitespace().next().unwrap_or("");
            if lang.is_empty() {
                out.push_str("<pre><code>");
            } else {
                out.push_str("<pre><code class=\"language-");
                push_escaped_html_attr(out, &unescape_md_str(lang));
                out.push_str("\">");
            }
            push_escaped_html_text(out, &code);
            out.push_str("</code></pre>\n");
            continue;
        }

        // 3. Horizontal rule (---, ***, ___) — must precede unordered list
        if is_horizontal_rule(line) {
            out.push_str("<hr>\n");
            i += 1;
            continue;
        }

        // 4. ATX heading (# - ######)
        if let Some((level, content)) = parse_atx_heading(line) {
            out.push_str("<h");
            out.push((b'0' + level) as char);
            out.push('>');
            parse_inline(content, 0, false, out);
            out.push_str("</h");
            out.push((b'0' + level) as char);
            out.push_str(">\n");
            i += 1;
            continue;
        }

        // 5. Blockquote (>)
        if depth < MAX_BLOCK_DEPTH && is_blockquote_line(line) {
            let mut bq_lines: Vec<&str> = Vec::new();
            while i < n && is_blockquote_line(lines[i]) {
                bq_lines.push(strip_blockquote_prefix(lines[i]));
                i += 1;
            }
            out.push_str("<blockquote>\n");
            parse_blocks(&bq_lines, depth + 1, out);
            out.push_str("</blockquote>\n");
            continue;
        }

        // 6. GFM Pipe Table
        if i + 1 < n {
            if let Some((header_cells, aligns)) = parse_gfm_table_header(lines[i], lines[i + 1]) {
                i += 2;
                let mut body_rows: Vec<Vec<String>> = Vec::new();
                while i < n {
                    let row_line = lines[i];
                    if row_line.trim().is_empty()
                        || !row_line.contains('|')
                        || parse_code_fence_open(row_line).is_some()
                        || is_horizontal_rule(row_line)
                        || parse_atx_heading(row_line).is_some()
                        || is_blockquote_line(row_line)
                        || parse_list_marker(row_line).is_some()
                    {
                        break;
                    }
                    body_rows.push(split_table_row(row_line));
                    i += 1;
                }
                render_gfm_table(&header_cells, &aligns, &body_rows, out);
                continue;
            }
        }

        // 7. Unordered / Ordered List
        if depth < MAX_BLOCK_DEPTH {
            if let Some(first_marker) = parse_list_marker(line) {
                i = parse_list(lines, i, first_marker, depth, out);
                continue;
            }
        }

        // 8. Paragraph
        let mut para_lines: Vec<&str> = Vec::new();
        while i < n {
            let cur = lines[i];
            if cur.trim().is_empty() {
                break;
            }
            if !para_lines.is_empty() {
                if parse_code_fence_open(cur).is_some()
                    || is_horizontal_rule(cur)
                    || parse_atx_heading(cur).is_some()
                    || is_blockquote_line(cur)
                    || parse_list_marker(cur).is_some()
                {
                    break;
                }
                if i + 1 < n && parse_gfm_table_header(cur, lines[i + 1]).is_some() {
                    break;
                }
            }
            para_lines.push(cur);
            i += 1;
        }

        out.push_str("<p>");
        render_paragraph_lines(&para_lines, out);
        out.push_str("</p>\n");
    }
}

fn render_paragraph_lines(para_lines: &[&str], out: &mut String) {
    for (idx, &raw_line) in para_lines.iter().enumerate() {
        let mut line = raw_line.trim_start();
        let is_last = idx + 1 == para_lines.len();
        if !is_last {
            // Strip CommonMark hard-break trailing spaces or trailing backslash
            if line.ends_with("  ") {
                line = line.trim_end_matches(' ');
            } else if let Some(stripped) = line.strip_suffix('\\') {
                line = stripped;
            } else {
                line = line.trim_end();
            }
        } else {
            line = line.trim_end();
        }
        parse_inline(line, 0, false, out);
        if !is_last {
            out.push_str("<br>");
        }
    }
}

fn count_leading_spaces(line: &str) -> usize {
    let mut count = 0usize;
    for b in line.bytes() {
        if b == b' ' {
            count += 1;
        } else if b == b'\t' {
            count += 4 - (count % 4);
        } else {
            break;
        }
    }
    count
}

fn strip_up_to_spaces(line: &str, max_spaces: usize) -> &str {
    let mut removed = 0usize;
    let mut byte_idx = 0usize;
    for b in line.bytes() {
        if removed >= max_spaces {
            break;
        }
        if b == b' ' {
            removed += 1;
            byte_idx += 1;
        } else if b == b'\t' {
            let step = 4 - (removed % 4);
            if removed + step <= max_spaces {
                removed += step;
                byte_idx += 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    &line[byte_idx..]
}

fn parse_code_fence_open(line: &str) -> Option<(u8, usize, usize, &str)> {
    let indent = count_leading_spaces(line);
    if indent > 3 {
        return None;
    }
    let rest = line.trim_start_matches(' ');
    let bytes = rest.as_bytes();
    let first = *bytes.first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let len = bytes.iter().take_while(|&&b| b == first).count();
    if len < 3 {
        return None;
    }
    let info = rest[len..].trim();
    if first == b'`' && info.contains('`') {
        return None;
    }
    Some((first, len, indent, info))
}

fn is_code_fence_close(line: &str, fence_char: u8, min_len: usize) -> bool {
    let indent = count_leading_spaces(line);
    if indent > 3 {
        return false;
    }
    let rest = line.trim_start_matches(' ');
    let bytes = rest.as_bytes();
    let len = bytes.iter().take_while(|&&b| b == fence_char).count();
    len >= min_len && rest[len..].trim().is_empty()
}

fn is_horizontal_rule(line: &str) -> bool {
    let indent = count_leading_spaces(line);
    if indent > 3 {
        return false;
    }
    let trimmed = line.trim();
    let mut marker: Option<u8> = None;
    let mut count = 0usize;
    for b in trimmed.bytes() {
        if b == b' ' || b == b'\t' {
            continue;
        }
        if matches!(b, b'-' | b'*' | b'_') {
            match marker {
                None => {
                    marker = Some(b);
                    count = 1;
                }
                Some(m) if m == b => count += 1,
                _ => return false,
            }
        } else {
            return false;
        }
    }
    count >= 3
}

fn parse_atx_heading(line: &str) -> Option<(u8, &str)> {
    let indent = count_leading_spaces(line);
    if indent > 3 {
        return None;
    }
    let rest = line.trim_start_matches(' ');
    let bytes = rest.as_bytes();
    let level = bytes.iter().take_while(|&&b| b == b'#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let after = &rest[level..];
    if !after.is_empty() && !after.starts_with(' ') && !after.starts_with('\t') {
        return None;
    }
    let mut content = after.trim();
    // Strip optional closing hashes preceded by space/tab
    let without_end_hashes = content.trim_end_matches('#');
    if without_end_hashes.is_empty() {
        content = "";
    } else if without_end_hashes.len() < content.len()
        && without_end_hashes.ends_with([' ', '\t'])
    {
        content = without_end_hashes.trim_end();
    }
    Some((level as u8, content))
}

fn is_blockquote_line(line: &str) -> bool {
    let indent = count_leading_spaces(line);
    if indent > 3 {
        return false;
    }
    line.trim_start_matches(' ').starts_with('>')
}

fn strip_blockquote_prefix(line: &str) -> &str {
    let rest = line.trim_start_matches(' ');
    let after = rest.strip_prefix('>').unwrap_or(rest);
    after.strip_prefix(' ').unwrap_or(after)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TableAlign {
    None,
    Left,
    Center,
    Right,
}

fn parse_gfm_table_header(
    header_line: &str,
    delim_line: &str,
) -> Option<(Vec<String>, Vec<TableAlign>)> {
    if !header_line.contains('|') || !delim_line.contains('|') {
        return None;
    }
    let aligns = parse_table_delimiter_row(delim_line)?;
    let headers = split_table_row(header_line);
    if headers.is_empty() || headers.len() != aligns.len() {
        return None;
    }
    Some((headers, aligns))
}

fn parse_table_delimiter_row(line: &str) -> Option<Vec<TableAlign>> {
    let raw_cells = split_table_row(line);
    if raw_cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(raw_cells.len());
    for cell in raw_cells {
        let t = cell.trim();
        if t.is_empty() {
            return None;
        }
        let left = t.starts_with(':');
        let right = t.ends_with(':');
        let after_left = t.strip_prefix(':').unwrap_or(t);
        let mid = after_left.strip_suffix(':').unwrap_or(after_left);
        if mid.is_empty() || !mid.bytes().all(|b| b == b'-') {
            return None;
        }
        aligns.push(match (left, right) {
            (true, true) => TableAlign::Center,
            (true, false) => TableAlign::Left,
            (false, true) => TableAlign::Right,
            (false, false) => TableAlign::None,
        });
    }
    Some(aligns)
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let trimmed = trimmed.strip_prefix('|').unwrap_or(trimmed);
    // Only strip trailing unescaped '|'
    let trimmed = if trimmed.ends_with('|') && !is_escaped_at(trimmed.as_bytes(), trimmed.len() - 1)
    {
        &trimmed[..trimmed.len() - 1]
    } else {
        trimmed
    };

    let mut cells = Vec::new();
    let bytes = trimmed.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_code_ticks = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'\\' && in_code_ticks == 0 && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if in_code_ticks == 0 {
                in_code_ticks = run;
            } else if in_code_ticks == run {
                in_code_ticks = 0;
            }
            i += run;
            continue;
        }
        if bytes[i] == b'|' && in_code_ticks == 0 {
            cells.push(unescape_table_pipe(trimmed[start..i].trim()));
            start = i + 1;
        }
        i += 1;
    }
    cells.push(unescape_table_pipe(trimmed[start..].trim()));
    cells
}

fn is_escaped_at(bytes: &[u8], idx: usize) -> bool {
    let mut backslashes = 0usize;
    let mut k = idx;
    while k > 0 && bytes[k - 1] == b'\\' {
        backslashes += 1;
        k -= 1;
    }
    backslashes % 2 == 1
}

fn unescape_table_pipe(cell: &str) -> String {
    if !cell.contains("\\|") {
        return cell.to_owned();
    }
    cell.replace("\\|", "|")
}

fn render_gfm_table(
    headers: &[String],
    aligns: &[TableAlign],
    body_rows: &[Vec<String>],
    out: &mut String,
) {
    let cols = aligns.len();
    out.push_str("<table>\n<thead>\n<tr>\n");
    for c in 0..cols {
        out.push_str("<th");
        push_align_attr(out, aligns[c]);
        out.push('>');
        if let Some(cell) = headers.get(c) {
            parse_inline(cell, 0, false, out);
        }
        out.push_str("</th>\n");
    }
    out.push_str("</tr>\n</thead>\n");

    if !body_rows.is_empty() {
        out.push_str("<tbody>\n");
        for row in body_rows {
            out.push_str("<tr>\n");
            for c in 0..cols {
                out.push_str("<td");
                push_align_attr(out, aligns[c]);
                out.push('>');
                if let Some(cell) = row.get(c) {
                    parse_inline(cell, 0, false, out);
                }
                out.push_str("</td>\n");
            }
            out.push_str("</tr>\n");
        }
        out.push_str("</tbody>\n");
    }
    out.push_str("</table>\n");
}

fn push_align_attr(out: &mut String, align: TableAlign) {
    match align {
        TableAlign::None => {}
        TableAlign::Left => out.push_str(" align=\"left\""),
        TableAlign::Center => out.push_str(" align=\"center\""),
        TableAlign::Right => out.push_str(" align=\"right\""),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Unordered(u8),
    Ordered(u8),
}

#[derive(Clone, Copy)]
struct ListMarker<'a> {
    kind: ListKind,
    indent: usize,
    content_indent: usize,
    start_num: u64,
    rest: &'a str,
}

fn parse_list_marker(line: &str) -> Option<ListMarker<'_>> {
    let indent = count_leading_spaces(line);
    let trimmed = line.trim_start_matches([' ', '\t']);
    let bytes = trimmed.as_bytes();
    let &first = bytes.first()?;

    // Unordered: -, *, + followed by space/tab or end of line
    if matches!(first, b'-' | b'*' | b'+') {
        if bytes.len() == 1 {
            return Some(ListMarker {
                kind: ListKind::Unordered(first),
                indent,
                content_indent: indent + 2,
                start_num: 1,
                rest: "",
            });
        }
        if matches!(bytes[1], b' ' | b'\t') {
            let after_marker = &trimmed[1..];
            let spaces = count_leading_spaces(after_marker).min(4);
            let rest = strip_up_to_spaces(after_marker, spaces.max(1));
            return Some(ListMarker {
                kind: ListKind::Unordered(first),
                indent,
                content_indent: indent + 1 + spaces.max(1),
                start_num: 1,
                rest,
            });
        }
        return None;
    }

    // Ordered: 1..9 digits followed by '.' or ')' and space/tab or EOL
    if first.is_ascii_digit() {
        let digits = bytes.iter().take_while(|&&b| b.is_ascii_digit()).count();
        if digits == 0 || digits > 9 || digits >= bytes.len() {
            return None;
        }
        let delim = bytes[digits];
        if delim != b'.' && delim != b')' {
            return None;
        }
        let after_pos = digits + 1;
        let start_num = trimmed[..digits].parse::<u64>().ok()?;
        if after_pos == bytes.len() {
            return Some(ListMarker {
                kind: ListKind::Ordered(delim),
                indent,
                content_indent: indent + after_pos + 1,
                start_num,
                rest: "",
            });
        }
        if matches!(bytes[after_pos], b' ' | b'\t') {
            let after_marker = &trimmed[after_pos..];
            let spaces = count_leading_spaces(after_marker).min(4);
            let rest = strip_up_to_spaces(after_marker, spaces.max(1));
            return Some(ListMarker {
                kind: ListKind::Ordered(delim),
                indent,
                content_indent: indent + after_pos + spaces.max(1),
                start_num,
                rest,
            });
        }
    }

    None
}

fn parse_list(
    lines: &[&str],
    start: usize,
    first_marker: ListMarker<'_>,
    depth: usize,
    out: &mut String,
) -> usize {
    let base_indent = first_marker.indent;
    let kind = first_marker.kind;
    let start_num = first_marker.start_num;

    let mut items: Vec<(Option<bool>, Vec<&str>)> = Vec::new();
    let mut loose = false;
    let mut i = start;

    while i < lines.len() {
        let Some(marker) = parse_list_marker(lines[i]) else {
            break;
        };
        if marker.kind != kind || marker.indent > base_indent + 1 || marker.indent + 1 < base_indent
        {
            break;
        }
        // Horizontal rule check on subsequent lines
        if is_horizontal_rule(lines[i]) {
            break;
        }

        let item_content_indent = marker.content_indent;
        let (checkbox, first_rest) = strip_task_checkbox(marker.rest);
        let mut item_lines: Vec<&str> = Vec::new();
        item_lines.push(first_rest);
        i += 1;

        let mut saw_blank_in_item = false;
        while i < lines.len() {
            let cur = lines[i];
            if cur.trim().is_empty() {
                // Look ahead past blank lines
                let mut k = i;
                while k < lines.len() && lines[k].trim().is_empty() {
                    k += 1;
                }
                if k >= lines.len() {
                    i = k;
                    break;
                }
                let next_indent = count_leading_spaces(lines[k]);
                if next_indent >= item_content_indent
                    || (next_indent > base_indent && parse_list_marker(lines[k]).is_some())
                {
                    item_lines.push("");
                    saw_blank_in_item = true;
                    i += 1;
                    continue;
                }
                // Check if next non-blank line is another sibling item of this list
                if let Some(next_m) = parse_list_marker(lines[k]) {
                    if next_m.kind == kind
                        && next_m.indent <= base_indent + 1
                        && next_m.indent + 1 >= base_indent
                        && !is_horizontal_rule(lines[k])
                    {
                        loose = true;
                        i = k;
                        break;
                    }
                }
                i = k;
                break;
            }

            let cur_indent = count_leading_spaces(cur);
            // Nested list or indented continuation
            if cur_indent >= item_content_indent
                || (cur_indent > base_indent && parse_list_marker(cur).is_some())
            {
                let strip_amt = cur_indent.min(item_content_indent);
                item_lines.push(strip_up_to_spaces(cur, strip_amt));
                i += 1;
                continue;
            }

            // Sibling list item or new block at base level ends this item
            if parse_list_marker(cur).is_some()
                || is_horizontal_rule(cur)
                || parse_atx_heading(cur).is_some()
                || parse_code_fence_open(cur).is_some()
                || is_blockquote_line(cur)
            {
                break;
            }

            // Lazy continuation line (when no blank line preceded it)
            if !saw_blank_in_item {
                item_lines.push(cur.trim_start());
                i += 1;
                continue;
            }
            break;
        }

        if saw_blank_in_item {
            loose = true;
        }
        items.push((checkbox, item_lines));
    }

    match kind {
        ListKind::Unordered(_) => out.push_str("<ul>\n"),
        ListKind::Ordered(_) => {
            if start_num != 1 {
                out.push_str("<ol start=\"");
                out.push_str(&start_num.to_string());
                out.push_str("\">\n");
            } else {
                out.push_str("<ol>\n");
            }
        }
    }

    for (checkbox, item_lines) in items {
        out.push_str("<li>");
        let has_nested_block = item_lines.iter().enumerate().any(|(idx, &l)| {
            (idx > 0
                && (parse_list_marker(l).is_some()
                    || is_blockquote_line(l)
                    || parse_code_fence_open(l).is_some()
                    || parse_atx_heading(l).is_some()
                    || is_horizontal_rule(l)))
                || l.trim().is_empty()
        });

        if !loose && !has_nested_block {
            if let Some(checked) = checkbox {
                push_checkbox_html(out, checked);
            }
            render_paragraph_lines(&item_lines, out);
            out.push_str("</li>\n");
        } else if !loose && item_lines.len() >= 2 && parse_list_marker(item_lines[1]).is_some() {
            // Tight item with inline first line immediately followed by nested list
            if let Some(checked) = checkbox {
                push_checkbox_html(out, checked);
            }
            parse_inline(item_lines[0].trim(), 0, false, out);
            out.push('\n');
            parse_blocks(&item_lines[1..], depth + 1, out);
            out.push_str("</li>\n");
        } else {
            out.push('\n');
            let mut inner = String::new();
            parse_blocks(&item_lines, depth + 1, &mut inner);
            if let Some(checked) = checkbox {
                if let Some(rest) = inner.strip_prefix("<p>") {
                    out.push_str("<p>");
                    push_checkbox_html(out, checked);
                    out.push_str(rest);
                } else {
                    push_checkbox_html(out, checked);
                    out.push_str(&inner);
                }
            } else {
                out.push_str(&inner);
            }
            out.push_str("</li>\n");
        }
    }

    match kind {
        ListKind::Unordered(_) => out.push_str("</ul>\n"),
        ListKind::Ordered(_) => out.push_str("</ol>\n"),
    }

    i
}

fn strip_task_checkbox(s: &str) -> (Option<bool>, &str) {
    if let Some(rest) = s.strip_prefix("[ ] ") {
        (Some(false), rest)
    } else if s == "[ ]" {
        (Some(false), "")
    } else if let Some(rest) = s.strip_prefix("[x] ").or_else(|| s.strip_prefix("[X] ")) {
        (Some(true), rest)
    } else if s == "[x]" || s == "[X]" {
        (Some(true), "")
    } else {
        (None, s)
    }
}

fn push_checkbox_html(out: &mut String, checked: bool) {
    if checked {
        out.push_str("<input checked=\"\" disabled=\"\" type=\"checkbox\"> ");
    } else {
        out.push_str("<input disabled=\"\" type=\"checkbox\"> ");
    }
}

// ============================================================================
// Inline Markdown Parser
// ============================================================================

fn parse_inline(input: &str, depth: usize, in_link: bool, out: &mut String) {
    if depth >= MAX_INLINE_DEPTH {
        push_escaped_html_text(out, input);
        return;
    }

    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];

        // 1. Backslash escape for ASCII punctuation
        if b == b'\\' && i + 1 < len && bytes[i + 1].is_ascii_punctuation() {
            push_escaped_html_char(out, bytes[i + 1] as char);
            i += 2;
            continue;
        }

        // 2. Inline code span (`...`)
        if b == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            if let Some(close_start) = find_closing_backticks(bytes, i + ticks, ticks) {
                let raw = &input[i + ticks..close_start];
                let code = normalize_code_span(raw);
                out.push_str("<code>");
                push_escaped_html_text(out, &code);
                out.push_str("</code>");
                i = close_start + ticks;
                continue;
            }
            for _ in 0..ticks {
                out.push('`');
            }
            i += ticks;
            continue;
        }

        // 3. Image: ![alt](src "title")
        if b == b'!' && i + 1 < len && bytes[i + 1] == b'[' {
            if let Some((alt, url, title, next_i)) = parse_link_or_image(input, i + 1) {
                if is_safe_img_src(&url) {
                    let plain_alt = strip_inline_md_to_plain(&alt);
                    out.push_str("<img src=\"");
                    push_escaped_html_attr(out, &url);
                    out.push_str("\" alt=\"");
                    push_escaped_html_attr(out, &plain_alt);
                    out.push('"');
                    if let Some(t) = title {
                        out.push_str(" title=\"");
                        push_escaped_html_attr(out, &t);
                        out.push('"');
                    }
                    out.push('>');
                } else {
                    push_escaped_html_text(out, &alt);
                }
                i = next_i;
                continue;
            }
        }

        // 4. Link: [text](url "title")
        if b == b'[' && !in_link {
            if let Some((label, url, title, next_i)) = parse_link_or_image(input, i) {
                if is_safe_href(&url) {
                    out.push_str("<a href=\"");
                    push_escaped_html_attr(out, &url);
                    out.push('"');
                    if let Some(t) = title {
                        out.push_str(" title=\"");
                        push_escaped_html_attr(out, &t);
                        out.push('"');
                    }
                    out.push('>');
                    parse_inline(&label, depth + 1, true, out);
                    out.push_str("</a>");
                } else {
                    parse_inline(&label, depth + 1, true, out);
                }
                i = next_i;
                continue;
            }
        }

        // 5. Angle-bracket autolinks & safe inline tags (<sup>, <sub>, <br>)
        if b == b'<' {
            if let Some((tag_html, next_i)) = parse_safe_inline_html(input, i) {
                out.push_str(tag_html);
                i = next_i;
                continue;
            }
            if !in_link {
                if let Some((href, display, next_i)) = parse_angle_autolink(input, i) {
                    out.push_str("<a href=\"");
                    push_escaped_html_attr(out, &href);
                    out.push_str("\">");
                    push_escaped_html_text(out, &display);
                    out.push_str("</a>");
                    i = next_i;
                    continue;
                }
            }
            out.push_str("&lt;");
            i += 1;
            continue;
        }

        if b == b'>' {
            out.push_str("&gt;");
            i += 1;
            continue;
        }

        // 6. HTML entity or bare '&'
        if b == b'&' {
            if let Some((ch, next_i)) = try_parse_entity(input, i) {
                push_escaped_html_char(out, ch);
                i = next_i;
            } else {
                out.push_str("&amp;");
                i += 1;
            }
            continue;
        }

        // 7. Strikethrough (~~...~~)
        if b == b'~' && i + 1 < len && bytes[i + 1] == b'~' {
            if let Some(close) = find_closing_delim(input, i + 2, "~~", false) {
                out.push_str("<del>");
                parse_inline(&input[i + 2..close], depth + 1, in_link, out);
                out.push_str("</del>");
                i = close + 2;
                continue;
            }
        }

        // 8. Bold / Italic (* and _)
        if b == b'*' || b == b'_' {
            if let Some(next_i) = try_parse_emphasis(input, i, b, depth, in_link, out) {
                i = next_i;
                continue;
            }
        }

        // 9. GFM bare autolinks (https://, http://, www.)
        if !in_link && (b == b'h' || b == b'H' || b == b'w' || b == b'W') && is_autolink_boundary(input, i) {
            if let Some((href, display, next_i)) = parse_bare_autolink(input, i) {
                out.push_str("<a href=\"");
                push_escaped_html_attr(out, &href);
                out.push_str("\">");
                push_escaped_html_text(out, &display);
                out.push_str("</a>");
                i = next_i;
                continue;
            }
        }

        // 10. Ordinary character
        if b < 0x80 {
            out.push(b as char);
            i += 1;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
}

fn push_escaped_html_char(out: &mut String, ch: char) {
    match ch {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        _ => out.push(ch),
    }
}

fn find_closing_backticks(bytes: &[u8], start: usize, target_len: usize) -> Option<usize> {
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            if run == target_len {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn normalize_code_span(raw: &str) -> String {
    let mut s = raw.replace('\n', " ");
    if s.len() >= 2
        && s.starts_with(' ')
        && s.ends_with(' ')
        && s.bytes().any(|b| b != b' ')
    {
        s = s[1..s.len() - 1].to_owned();
    }
    s
}

fn parse_safe_inline_html(input: &str, start: usize) -> Option<(&'static str, usize)> {
    let rest = &input[start..];
    let candidates: &[(&str, &str)] = &[
        ("<sup>", "<sup>"),
        ("</sup>", "</sup>"),
        ("<sub>", "<sub>"),
        ("</sub>", "</sub>"),
        ("<br>", "<br>"),
        ("<br/>", "<br>"),
        ("<br />", "<br>"),
    ];
    for &(pat, canonical) in candidates {
        if rest.len() >= pat.len() && rest.as_bytes()[..pat.len()].eq_ignore_ascii_case(pat.as_bytes())
        {
            return Some((canonical, start + pat.len()));
        }
    }
    None
}

fn parse_angle_autolink(input: &str, start: usize) -> Option<(String, String, usize)> {
    let bytes = input.as_bytes();
    let gt = bytes[start + 1..].iter().position(|&b| b == b'>')?;
    let end = start + 1 + gt;
    let inner = &input[start + 1..end];
    if inner.is_empty()
        || inner.contains(char::is_whitespace)
        || inner.contains('<')
    {
        return None;
    }
    // URI autolink (http://, https://, mailto:, zotero://, etc.)
    if let Some(colon) = inner.find(':') {
        let scheme = &inner[..colon];
        if scheme.len() >= 2
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            && is_safe_href(inner)
        {
            return Some((inner.to_owned(), inner.to_owned(), end + 1));
        }
    }
    // Email autolink
    if let Some(at) = inner.find('@') {
        let local = &inner[..at];
        let domain = &inner[at + 1..];
        if !local.is_empty()
            && !domain.is_empty()
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.ends_with('.')
        {
            return Some((format!("mailto:{inner}"), inner.to_owned(), end + 1));
        }
    }
    None
}

fn is_autolink_boundary(input: &str, idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    match input[..idx].chars().next_back() {
        Some(c) => c.is_whitespace() || matches!(c, '(' | '[' | '*' | '_' | '~'),
        None => true,
    }
}

fn parse_bare_autolink(input: &str, start: usize) -> Option<(String, String, usize)> {
    let rest = &input[start..];
    let bytes = rest.as_bytes();
    let is_http = bytes.len() > 8
        && (bytes[..8].eq_ignore_ascii_case(b"https://")
            || bytes[..7].eq_ignore_ascii_case(b"http://"));
    let is_www = !is_http && bytes.len() > 4 && bytes[..4].eq_ignore_ascii_case(b"www.");
    if !is_http && !is_www {
        return None;
    }

    let mut end = 0usize;
    while end < bytes.len() && !bytes[end].is_ascii_whitespace() && bytes[end] != b'<' {
        end += 1;
    }

    // Trim trailing sentence punctuation per GFM §6.9
    let mut url_slice = &rest[..end];
    loop {
        let before = url_slice.len();
        url_slice = url_slice.trim_end_matches(['?', '!', '.', ',', ':', '*', '_', '~', '\'', '"']);
        if url_slice.ends_with(')') {
            let opens = url_slice.bytes().filter(|&b| b == b'(').count();
            let closes = url_slice.bytes().filter(|&b| b == b')').count();
            if closes > opens {
                url_slice = &url_slice[..url_slice.len() - 1];
            }
        }
        if url_slice.ends_with(']') {
            let opens = url_slice.bytes().filter(|&b| b == b'[').count();
            let closes = url_slice.bytes().filter(|&b| b == b']').count();
            if closes > opens {
                url_slice = &url_slice[..url_slice.len() - 1];
            }
        }
        if url_slice.len() == before {
            break;
        }
    }

    let min_len = if is_http { 10 } else { 6 };
    if url_slice.len() < min_len || !url_slice.contains('.') {
        return None;
    }

    let href = if is_www {
        format!("http://{url_slice}")
    } else {
        url_slice.to_owned()
    };
    Some((href, url_slice.to_owned(), start + url_slice.len()))
}

fn parse_link_or_image(
    input: &str,
    open_bracket: usize,
) -> Option<(String, String, Option<String>, usize)> {
    let bytes = input.as_bytes();
    if bytes.get(open_bracket) != Some(&b'[') {
        return None;
    }

    // Find matching ']', skipping backslash escapes and code spans
    let mut i = open_bracket + 1;
    let mut bracket_depth = 1usize;
    while i < bytes.len() && bracket_depth > 0 {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'`' => {
                let run = bytes[i..].iter().take_while(|&&c| c == b'`').count();
                if let Some(close) = find_closing_backticks(bytes, i + run, run) {
                    i = close + run;
                } else {
                    i += run;
                }
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    break;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    if bracket_depth != 0 {
        return None;
    }
    let close_bracket = i;
    if bytes.get(close_bracket + 1) != Some(&b'(') {
        return None;
    }

    let label = input[open_bracket + 1..close_bracket].to_owned();
    let mut pos = close_bracket + 2;
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }

    // Parse destination: <...> or bare with balanced parentheses
    let url = if pos < bytes.len() && bytes[pos] == b'<' {
        pos += 1;
        let start = pos;
        while pos < bytes.len() && bytes[pos] != b'>' && bytes[pos] != b'\n' {
            if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
                pos += 2;
            } else {
                pos += 1;
            }
        }
        if pos >= bytes.len() || bytes[pos] != b'>' {
            return None;
        }
        let u = unescape_md_str(&input[start..pos]);
        pos += 1;
        u
    } else {
        let start = pos;
        let mut paren_depth = 0usize;
        while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
            match bytes[pos] {
                b'\\' if pos + 1 < bytes.len() => pos += 2,
                b'(' => {
                    paren_depth += 1;
                    pos += 1;
                }
                b')' => {
                    if paren_depth == 0 {
                        break;
                    }
                    paren_depth -= 1;
                    pos += 1;
                }
                _ => pos += 1,
            }
        }
        unescape_md_str(&input[start..pos])
    };

    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }

    // Optional title: "..." or '...'
    let mut title = None;
    if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
        let quote = bytes[pos];
        pos += 1;
        let start = pos;
        while pos < bytes.len() && bytes[pos] != quote {
            if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
                pos += 2;
            } else {
                pos += 1;
            }
        }
        if pos >= bytes.len() {
            return None;
        }
        title = Some(unescape_md_str(&input[start..pos]));
        pos += 1;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
    }

    if bytes.get(pos) != Some(&b')') {
        return None;
    }

    Some((label, url, title, pos + 1))
}

fn try_parse_entity(input: &str, start: usize) -> Option<(char, usize)> {
    let bytes = input.as_bytes();
    let max_end = (start + 34).min(bytes.len());
    let mut j = start + 1;
    while j < max_end {
        let b = bytes[j];
        if b == b';' {
            let body = &input[start + 1..j];
            return decode_entity_body(body).map(|ch| (ch, j + 1));
        }
        if !(b.is_ascii_alphanumeric() || (j == start + 1 && b == b'#')) {
            return None;
        }
        j += 1;
    }
    None
}

fn try_parse_emphasis(
    input: &str,
    start: usize,
    ch: u8,
    depth: usize,
    in_link: bool,
    out: &mut String,
) -> Option<usize> {
    let bytes = input.as_bytes();
    let intraword_guarded = ch == b'_';

    // For '_', disallow opening immediately after an alphanumeric character
    if intraword_guarded && start > 0 {
        if input[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
        {
            return None;
        }
    }

    let run = bytes[start..].iter().take_while(|&&b| b == ch).count();
    let delim_str = if ch == b'*' { "***" } else { "___" };

    // Triple delimiter: ***text***, ***italic* bold**, or ***bold** italic*
    if run >= 3 {
        if let Some(close3) = find_closing_delim(input, start + 3, &delim_str[..3], intraword_guarded)
        {
            out.push_str("<strong><em>");
            parse_inline(&input[start + 3..close3], depth + 1, in_link, out);
            out.push_str("</em></strong>");
            return Some(close3 + 3);
        }
        // Check whether outer is '*' (***bold** italic*) or '**' (***italic* bold**).
        let close2 = find_closing_delim(input, start + 2, &delim_str[..2], intraword_guarded);
        let close1 = find_closing_delim(input, start + 1, &delim_str[..1], intraword_guarded);
        if let (Some(c2), Some(c1)) = (close2, close1) {
            if c2 < c1 {
                // e.g. ***bold** and plain* -> <em><strong>bold</strong> and plain</em>
                out.push_str("<em>");
                parse_inline(&input[start + 1..c1], depth + 1, in_link, out);
                out.push_str("</em>");
                return Some(c1 + 1);
            }
            // e.g. ***italic* and plain** -> <strong><em>italic</em> and plain</strong>
            out.push_str("<strong>");
            parse_inline(&input[start + 2..c2], depth + 1, in_link, out);
            out.push_str("</strong>");
            return Some(c2 + 2);
        }
    }

    // Double delimiter: **bold** / __bold__
    if run >= 2 {
        if let Some(close2) = find_closing_delim(input, start + 2, &delim_str[..2], intraword_guarded)
        {
            out.push_str("<strong>");
            parse_inline(&input[start + 2..close2], depth + 1, in_link, out);
            out.push_str("</strong>");
            return Some(close2 + 2);
        }
    }

    // Single delimiter: *italic* / _italic_
    if let Some(close1) = find_closing_delim(input, start + 1, &delim_str[..1], intraword_guarded) {
        out.push_str("<em>");
        parse_inline(&input[start + 1..close1], depth + 1, in_link, out);
        out.push_str("</em>");
        return Some(close1 + 1);
    }

    None
}

fn find_closing_delim(
    input: &str,
    search_start: usize,
    delim: &str,
    intraword_guarded: bool,
) -> Option<usize> {
    let bytes = input.as_bytes();
    let d_bytes = delim.as_bytes();
    let d_len = d_bytes.len();
    if search_start >= bytes.len() {
        return None;
    }
    // Opening delimiter cannot be followed immediately by whitespace
    if input[search_start..]
        .chars()
        .next()
        .is_some_and(char::is_whitespace)
    {
        return None;
    }

    let mut i = search_start;
    while i + d_len <= bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                i += 2;
                continue;
            }
            b'`' => {
                let run = bytes[i..].iter().take_while(|&&c| c == b'`').count();
                if let Some(close) = find_closing_backticks(bytes, i + run, run) {
                    i = close + run;
                } else {
                    i += run;
                }
                continue;
            }
            _ => {}
        }

        if &bytes[i..i + d_len] == d_bytes && i > search_start {
            // Closing delimiter cannot be preceded immediately by whitespace
            let prev_ws = input[..i]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace);
            // For '_', disallow closing immediately before an alphanumeric character
            let next_alnum = intraword_guarded
                && input[i + d_len..]
                    .chars()
                    .next()
                    .is_some_and(char::is_alphanumeric);

            // For single-char delimiter, avoid splitting a ** run unless it's a valid close
            let is_part_of_double = d_len == 1
                && (bytes.get(i + 1) == Some(&d_bytes[0])
                    || (i > search_start && bytes[i - 1] == d_bytes[0]));

            if !prev_ws && !next_alnum && !is_part_of_double {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn unescape_md_str(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_owned();
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            out.push(bytes[i + 1] as char);
            i += 2;
        } else if bytes[i] < 0x80 {
            out.push(bytes[i] as char);
            i += 1;
        } else {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn strip_inline_md_to_plain(s: &str) -> String {
    unescape_md_str(s)
}
