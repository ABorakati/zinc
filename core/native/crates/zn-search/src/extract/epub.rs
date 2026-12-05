//! Read text documents from the EPUB ZIP directory without unpacking to disk.

use std::io::Read;

use flate2::read::DeflateDecoder;
use zn_base::html::extract_html_text;

use super::service::ExtractError;

const MAX_CHAPTER_BYTES: usize = 16 * 1024 * 1024;

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(offset..offset + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?) as usize)
}

fn directory(bytes: &[u8]) -> Option<(usize, usize)> {
    let tail = bytes.get(bytes.len().saturating_sub(65_557)..)?;
    let end = tail
        .windows(4)
        .enumerate()
        .rev()
        .find(|(index, signature)| {
            *signature == b"PK\x05\x06"
                && u16_at(tail, index + 20)
                    .is_some_and(|length| index + 22 + usize::from(length) == tail.len())
        })?
        .0;
    let entries = usize::from(u16_at(tail, end + 10)?);
    let offset = u32_at(tail, end + 16)?;
    Some((offset, entries))
}

fn chapter_bytes(
    bytes: &[u8],
    local_offset: usize,
    compressed_size: usize,
) -> Option<&[u8]> {
    let header = bytes.get(local_offset..)?.get(..30)?;
    if !header.starts_with(b"PK\x03\x04") {
        return None;
    }
    let start = local_offset
        .checked_add(30 + usize::from(u16_at(header, 26)?) + usize::from(u16_at(header, 28)?))?;
    bytes.get(start..)?.get(..compressed_size)
}

pub(super) fn extract_text(bytes: &[u8], limit: usize) -> Result<String, ExtractError> {
    let corrupt = || ExtractError::corrupt("Could not read the EPUB archive");
    let (mut offset, entry_count) = directory(bytes).ok_or_else(corrupt)?;
    let mut text = String::new();
    let mut remaining = limit;
    let mut decoded_bytes = 0;
    for _ in 0..entry_count {
        let entry = bytes.get(offset..).ok_or_else(corrupt)?;
        let header = entry.get(..46).ok_or_else(corrupt)?;
        if !header.starts_with(b"PK\x01\x02") {
            return Err(corrupt());
        }
        let name_length = usize::from(u16_at(header, 28).ok_or_else(corrupt)?);
        let extra_length = usize::from(u16_at(header, 30).ok_or_else(corrupt)?);
        let comment_length = usize::from(u16_at(header, 32).ok_or_else(corrupt)?);
        let name = entry.get(46..46 + name_length).ok_or_else(corrupt)?;
        offset += 46 + name_length + extra_length + comment_length;
        let name = String::from_utf8_lossy(name).to_ascii_lowercase();
        if ![".xhtml", ".html", ".htm"].iter().any(|ending| name.ends_with(ending)) {
            continue;
        }
        let uncompressed = u32_at(header, 24).ok_or_else(corrupt)?;
        if uncompressed > MAX_CHAPTER_BYTES {
            return Err(ExtractError::too_large("EPUB chapter exceeds 16 MiB"));
        }
        decoded_bytes += uncompressed;
        if decoded_bytes > super::service::MAX_BYTES as usize {
            return Err(ExtractError::too_large("Expanded EPUB exceeds 300 MiB"));
        }
        if u16_at(header, 8).ok_or_else(corrupt)? & 1 != 0 {
            return Err(ExtractError::encrypted("The EPUB is encrypted"));
        }
        let compressed = chapter_bytes(
            bytes,
            u32_at(header, 42).ok_or_else(corrupt)?,
            u32_at(header, 20).ok_or_else(corrupt)?,
        ).ok_or_else(corrupt)?;
        let decoded;
        let chapter = match u16_at(header, 10).ok_or_else(corrupt)? {
            0 if compressed.len() == uncompressed => compressed,
            8 => {
                let mut output = Vec::new();
                DeflateDecoder::new(compressed)
                    .take(uncompressed as u64 + 1)
                    .read_to_end(&mut output)
                    .map_err(|_| corrupt())?;
                if output.len() != uncompressed {
                    return Err(corrupt());
                }
                decoded = output;
                &decoded
            }
            _ => return Err(corrupt()),
        };
        let chapter = extract_html_text(&String::from_utf8_lossy(chapter), None);
        if chapter.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
            remaining -= 1;
        }
        for ch in chapter.chars().take(remaining) {
            text.push(ch);
            remaining -= 1;
        }
        if remaining == 0 {
            break;
        }
    }
    Ok(text)
}
