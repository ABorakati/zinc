use alloc::boxed::Box;
use alloc::vec::Vec;

use hayro_postscript::{Number, Scanner, Token};

#[cfg(feature = "embed-cmaps")]
use crate::bcmap;
use crate::{
    BfRange, CMap, CMapName, CharacterCollection, CidFamily, CidRange, CodespaceRange,
    MAX_NESTING_DEPTH, Metadata, PartitionedRanges, Range, WritingMode,
};

struct Context<F> {
    buf: Vec<u8>,
    get_cmap: F,
}

pub(crate) fn parse_inner<'a>(
    data: &[u8],
    get_cmap: impl Fn(CMapName<'_>) -> Option<&'a [u8]> + Clone + 'a,
    depth: u32,
) -> Option<CMap> {
    if depth >= MAX_NESTING_DEPTH {
        return None;
    }

    #[cfg(feature = "embed-cmaps")]
    if data.starts_with(b"bcmap") {
        return bcmap::parse(data, get_cmap, depth);
    }

    parse_text(data, None, |name| {
        parse_inner(get_cmap(name)?, get_cmap.clone(), depth + 1)
    })
}

pub(crate) fn parse_text(
    data: &[u8],
    supplied_base: Option<CMap>,
    get_cmap: impl Fn(CMapName<'_>) -> Option<CMap>,
) -> Option<CMap> {
    let mut scanner = Scanner::new(data);
    let mut ctx = Context {
        buf: Vec::new(),
        get_cmap,
    };
    let mut codespace_ranges = Vec::new();
    let mut ranges = PartitionedRanges::new();
    let mut notdef_ranges = PartitionedRanges::new();
    let mut bf_entries = Vec::new();
    let mut base = None;

    let mut registry = None;
    let mut ordering = None;
    let mut supplement = None;
    let mut cmap_name = None;
    let mut writing_mode = None;
    let mut last = None;
    // Zinc: preserve mappings parsed before an unparseable tail or an unresolvable `usecmap`
    // (ported from craft-libs / PdfCraft #3177), failing only when nothing usable was parsed.
    let mut truncated = false;
    let mut usecmap_failed = false;

    while !scanner.at_end() {
        let Ok(obj) = scanner.parse_token() else {
            truncated = true;
            break;
        };
        let prev = last.replace(obj.clone());

        let Token::Name(name) = &obj else { continue };

        if name.is_literal() {
            match name.as_str() {
                // Some generators emit Registry/Ordering as names instead of strings.
                Some("Registry") => {
                    registry = parse_string_or_name(&mut scanner);
                }
                Some("Ordering") => {
                    ordering = parse_string_or_name(&mut scanner);
                }
                Some("Supplement") => {
                    supplement = parse_integer(&mut scanner).and_then(|n| i32::try_from(n).ok());
                }
                Some("CMapName") => {
                    cmap_name = scanner.parse_name().ok().map(|n| n.as_bytes().to_vec());
                }
                Some("WMode") => {
                    writing_mode = parse_writing_mode(&mut scanner);
                }
                _ => {}
            }
        } else {
            match name.as_str() {
                Some("begincodespacerange") => {
                    if parse_codespace_range(&mut scanner, &mut codespace_ranges, &mut ctx).is_none()
                    {
                        truncated = true;
                        break;
                    }
                }
                Some("begincidrange") => {
                    if parse_range(&mut scanner, &mut ranges, &mut ctx, "endcidrange").is_none() {
                        truncated = true;
                        break;
                    }
                }
                Some("begincidchar") => {
                    if parse_char(&mut scanner, &mut ranges, &mut ctx, "endcidchar").is_none() {
                        truncated = true;
                        break;
                    }
                }
                Some("beginnotdefrange") => {
                    if parse_range(&mut scanner, &mut notdef_ranges, &mut ctx, "endnotdefrange")
                        .is_none()
                    {
                        truncated = true;
                        break;
                    }
                }
                Some("beginnotdefchar") => {
                    if parse_char(&mut scanner, &mut notdef_ranges, &mut ctx, "endnotdefchar")
                        .is_none()
                    {
                        truncated = true;
                        break;
                    }
                }
                Some("beginbfchar") => {
                    if parse_bf_char(&mut scanner, &mut bf_entries, &mut ctx).is_none() {
                        truncated = true;
                        break;
                    }
                }
                Some("beginbfrange") => {
                    if parse_bf_range(&mut scanner, &mut bf_entries, &mut ctx).is_none() {
                        truncated = true;
                        break;
                    }
                }
                Some("usecmap") => {
                    let Some(Token::Name(operand)) = prev else {
                        usecmap_failed = true;
                        continue;
                    };

                    if !operand.is_literal() {
                        usecmap_failed = true;
                        continue;
                    }

                    if supplied_base.is_none() {
                        // Zinc: drop only an unresolvable/unparseable `usecmap` base so entries
                        // defined in this CMap still apply (ported from craft-libs #3177).
                        match (ctx.get_cmap)(CMapName::from_bytes(operand.as_bytes())) {
                            Some(nested) => base = Some(Box::new(nested)),
                            None => usecmap_failed = true,
                        }
                    }
                }
                _ => {}
            }
        }
    }

    ranges.sort();
    notdef_ranges.sort();
    bf_entries.sort_by_key(|a| a.range.start);

    // PDFJS-3323 has an invalid CIDSystemInfo, which is ignored.
    let character_collection = if let (Some(registry), Some(ordering), Some(supplement)) =
        (registry, ordering, supplement)
    {
        Some(CharacterCollection {
            family: CidFamily::from_registry_ordering(&registry, &ordering),
            supplement,
        })
    } else {
        None
    };

    let metadata = Metadata {
        character_collection,
        name: cmap_name,
        writing_mode,
    };

    // Zinc: if a CMap was truncated or its `usecmap` base failed and it yielded no usable
    // mappings of its own, report failure so caller fallback encodings still run.
    let final_base = supplied_base.map(Box::new).or(base);
    if (truncated || usecmap_failed)
        && ranges.is_empty()
        && notdef_ranges.is_empty()
        && bf_entries.is_empty()
        && final_base.is_none()
    {
        return None;
    }

    Some(CMap {
        metadata,
        codespace_ranges,
        cid_ranges: ranges,
        notdef_ranges,
        bf_entries,
        base: final_base,
    })
}

fn parse_writing_mode(scanner: &mut Scanner<'_>) -> Option<WritingMode> {
    match parse_integer(scanner)? {
        0 => Some(WritingMode::Horizontal),
        1 => Some(WritingMode::Vertical),
        _ => None,
    }
}

fn parse_integer(scanner: &mut Scanner<'_>) -> Option<i64> {
    match scanner.parse_number().ok()? {
        Number::Integer(n) => Some(n),
        Number::Real(_) => None,
    }
}

fn parse_string_or_name(scanner: &mut Scanner<'_>) -> Option<Vec<u8>> {
    match scanner.parse_token().ok()? {
        Token::String(s) => s.decode().ok(),
        Token::Name(n) => Some(n.as_bytes().to_vec()),
        _ => None,
    }
}

fn parse_codespace_range<F>(
    scanner: &mut Scanner<'_>,
    ranges: &mut Vec<CodespaceRange>,
    ctx: &mut Context<F>,
) -> Option<()> {
    loop {
        let obj = scanner.parse_token().ok()?;

        if name_matches(&obj, "endcodespacerange") {
            return Some(());
        }

        // Zinc: skip malformed codespace entries instead of discarding the entire CMap (#3177).
        let Some(low) = extract_u32_code(&obj, &mut ctx.buf) else {
            continue;
        };
        let Ok(n_bytes) = u8::try_from(ctx.buf.len()) else {
            continue;
        };
        let Some(high) = read_u32_code(scanner, &mut ctx.buf) else {
            continue;
        };

        if ctx.buf.len() != usize::from(n_bytes) {
            continue;
        }

        ranges.push(CodespaceRange {
            number_bytes: n_bytes,
            low,
            high,
        });
    }
}

fn parse_range<F>(
    scanner: &mut Scanner<'_>,
    ranges: &mut PartitionedRanges,
    ctx: &mut Context<F>,
    end_marker: &str,
) -> Option<()> {
    loop {
        let obj = scanner.parse_token().ok()?;

        if name_matches(&obj, end_marker) {
            return Some(());
        }

        // Zinc: skip malformed cidrange entries instead of discarding the entire CMap (#3177).
        let Some(start) = extract_u32_code(&obj, &mut ctx.buf) else {
            continue;
        };
        let byte_len = ctx.buf.len();
        let Some(end) = read_u32_code(scanner, &mut ctx.buf) else {
            continue;
        };
        let Some(cid_start) = parse_integer(scanner).and_then(|n| u32::try_from(n).ok()) else {
            continue;
        };

        ranges.push(
            byte_len,
            CidRange {
                range: Range { start, end },
                cid_start,
            },
        );
    }
}

fn parse_char<F>(
    scanner: &mut Scanner<'_>,
    ranges: &mut PartitionedRanges,
    ctx: &mut Context<F>,
    end_marker: &str,
) -> Option<()> {
    loop {
        let obj = scanner.parse_token().ok()?;

        if name_matches(&obj, end_marker) {
            return Some(());
        }

        // Zinc: skip malformed cidchar entries instead of discarding the entire CMap (#3177).
        let Some(code) = extract_u32_code(&obj, &mut ctx.buf) else {
            continue;
        };
        let byte_len = ctx.buf.len();
        let Some(cid_start) = parse_integer(scanner).and_then(|n| u32::try_from(n).ok()) else {
            continue;
        };

        ranges.push(
            byte_len,
            CidRange {
                range: Range {
                    start: code,
                    end: code,
                },
                cid_start,
            },
        );
    }
}

fn parse_bf_char<F>(
    scanner: &mut Scanner<'_>,
    entries: &mut Vec<BfRange>,
    ctx: &mut Context<F>,
) -> Option<()> {
    loop {
        let obj = scanner.parse_token().ok()?;

        if name_matches(&obj, "endbfchar") {
            return Some(());
        }

        // Zinc: skip malformed bfchar entries (keeping pair alignment) instead of discarding
        // the entire CMap (ported from craft-libs #3177).
        let Some(code) = extract_u32_code(&obj, &mut ctx.buf) else {
            let _ = scanner.parse_token();
            continue;
        };
        let Ok(dst) = scanner.parse_string() else {
            continue;
        };
        if dst.decode_into(&mut ctx.buf).is_err() {
            continue;
        }

        let Some(dst_base) = decode_be(&ctx.buf) else {
            continue;
        };
        entries.push(BfRange {
            range: Range {
                start: code,
                end: code,
            },
            dst_base,
        });
    }
}

fn parse_bf_range<F>(
    scanner: &mut Scanner<'_>,
    entries: &mut Vec<BfRange>,
    ctx: &mut Context<F>,
) -> Option<()> {
    loop {
        let obj = scanner.parse_token().ok()?;

        if name_matches(&obj, "endbfrange") {
            return Some(());
        }

        // Zinc: skip malformed bfrange entries (keeping alignment) instead of discarding the
        // entire CMap (ported from craft-libs #3177).
        let Some(start) = extract_u32_code(&obj, &mut ctx.buf) else {
            let _ = scanner.parse_token();
            let _ = scanner.parse_token();
            continue;
        };
        let Some(end) = read_u32_code(scanner, &mut ctx.buf) else {
            let _ = scanner.parse_token();
            continue;
        };

        let Ok(next) = scanner.parse_token() else {
            continue;
        };

        match &next {
            Token::String(s) => {
                if s.decode_into(&mut ctx.buf).is_err() {
                    continue;
                }

                let Some(dst_base) = decode_be(&ctx.buf) else {
                    continue;
                };
                entries.push(BfRange {
                    range: Range { start, end },
                    dst_base,
                });
            }
            _ if name_matches(&next, "[") => {
                // Zinc: inspect each token directly so a short array stops cleanly at `]` instead
                // of consuming `]` inside `parse_string` and eating the rest of the CMap.
                let mut closed = false;
                for code in start..=end {
                    let Ok(tok) = scanner.parse_token() else {
                        closed = true;
                        break;
                    };
                    if name_matches(&tok, "]") {
                        closed = true;
                        break;
                    }
                    let Token::String(s) = tok else {
                        continue;
                    };
                    if s.decode_into(&mut ctx.buf).is_err() {
                        continue;
                    }

                    let Some(dst_base) = decode_be(&ctx.buf) else {
                        continue;
                    };
                    entries.push(BfRange {
                        range: Range {
                            start: code,
                            end: code,
                        },
                        dst_base,
                    });
                }

                // Consume trailing tokens up to the closing bracket if the array had extra items.
                if !closed {
                    while let Ok(tok) = scanner.parse_token() {
                        if name_matches(&tok, "]") {
                            break;
                        }
                    }
                }
            }
            _ => continue,
        }
    }
}

fn decode_be(bytes: &[u8]) -> Option<Vec<u16>> {
    if bytes.is_empty() {
        return None;
    }

    let mut out = Vec::with_capacity(bytes.len().div_ceil(2));
    let mut i = 0;

    // Some files have odd-length bf strings; treat the leading byte as its own unit.
    if !bytes.len().is_multiple_of(2) {
        out.push(u16::from(bytes[0]));
        i = 1;
    }

    while i < bytes.len() {
        out.push(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
        i += 2;
    }

    Some(out)
}

#[inline]
fn read_u32_code(scanner: &mut Scanner<'_>, buf: &mut Vec<u8>) -> Option<u32> {
    let s = scanner.parse_string().ok()?;
    s.decode_into(buf).ok()?;
    bytes_to_u32(buf)
}

#[inline]
fn extract_u32_code(obj: &Token<'_>, buf: &mut Vec<u8>) -> Option<u32> {
    let Token::String(s) = obj else { return None };
    s.decode_into(buf).ok()?;
    bytes_to_u32(buf)
}

#[inline]
fn bytes_to_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 4 {
        return None;
    }

    let mut val = 0_u32;
    for &b in bytes {
        val = (val << 8) | b as u32;
    }

    Some(val)
}

fn name_matches(obj: &Token<'_>, expected: &str) -> bool {
    matches!(obj, Token::Name(name) if !name.is_literal() && name.as_str() == Some(expected))
}
