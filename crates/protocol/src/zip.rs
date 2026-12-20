//! Bounded ZIP reader/writer behind `.apkg`, `.docx`, `.pptx`, and AirDrop title peeks.
//! Parses records from whatever bytes the caller has read so callers with a read budget keep it.

use std::io::{Read, Write};

use quick_xml::events::{BytesRef, Event};
use quick_xml::Reader;
use thiserror::Error;

const EOCD_SIG: u32 = 0x0605_4b50;
const CDIR_SIG: u32 = 0x0201_4b50;
const LOCAL_SIG: u32 = 0x0403_4b50;

/// Errors returned by bounded ZIP inspection and extraction helpers.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ZipError {
    #[error("not a readable .{ext}: {detail}")]
    Corrupt { ext: String, detail: String },

    #[error("document expands past the {limit_mib} MiB limit")]
    TooLarge { limit_mib: u64 },
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// Where the central directory sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndRecord {
    pub count: u16,
    pub size: usize,
    pub offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub method: u16,
    pub compressed: u64,
    pub inflated: u64,
    pub local_offset: u64,
}

/// Finds the end-of-central-directory record in the last bytes of an archive.
pub fn end_record(tail: &[u8]) -> Result<EndRecord, &'static str> {
    // The end record sits in the last 22 bytes plus a comment of at most 64 KiB.
    let floor = tail.len().saturating_sub(22 + u16::MAX as usize);
    let at = (floor..=tail.len().saturating_sub(22))
        .rev()
        .find(|&i| u32_at(tail, i) == Some(EOCD_SIG))
        .ok_or("no ZIP end-of-central-directory record")?;
    let truncated = "truncated end record";
    let count = u16_at(tail, at + 10).ok_or(truncated)?;
    let size = u32_at(tail, at + 12).ok_or(truncated)? as usize;
    let offset = u32_at(tail, at + 16).ok_or(truncated)?;
    if count == u16::MAX || offset == u32::MAX {
        return Err("ZIP64 archives are not supported");
    }
    Ok(EndRecord { count, size, offset: u64::from(offset) })
}

/// Lists `count` entries from the bytes that start at the central directory.
pub fn central_directory(cdir: &[u8], count: u16) -> Result<Vec<Entry>, &'static str> {
    let mut entries = Vec::new();
    let mut at = 0usize;
    for _ in 0..count {
        if u32_at(cdir, at) != Some(CDIR_SIG) {
            return Err("bad central directory entry");
        }
        let field = |off: usize| u32_at(cdir, at + off).ok_or("truncated entry");
        let short = |off: usize| u16_at(cdir, at + off).ok_or("truncated entry");
        let (name_len, extra_len, comment_len) =
            (usize::from(short(28)?), usize::from(short(30)?), usize::from(short(32)?));
        let name = cdir.get(at + 46..at + 46 + name_len).ok_or("truncated entry name")?;
        entries.push(Entry {
            name: String::from_utf8_lossy(name).into_owned(),
            method: short(10)?,
            compressed: u64::from(field(20)?),
            inflated: u64::from(field(24)?),
            local_offset: u64::from(field(42)?),
        });
        at += 46 + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

/// The entry's stored bytes, given the archive from its local header onwards.
pub fn entry_data<'a>(local: &'a [u8], entry: &Entry) -> Result<&'a [u8], &'static str> {
    if u32_at(local, 0) != Some(LOCAL_SIG) {
        return Err("bad local file header");
    }
    let name_len = usize::from(u16_at(local, 26).ok_or("truncated header")?);
    let extra_len = usize::from(u16_at(local, 28).ok_or("truncated header")?);
    let start = 30 + name_len + extra_len;
    usize::try_from(entry.compressed)
        .ok()
        .and_then(|len| local.get(start..start.checked_add(len)?))
        .ok_or("entry data runs past the end of the file")
}

/// Unpacks at most `limit + 1` bytes, whatever size the header claims; a result longer than
/// `limit` means the entry is larger than allowed.
pub fn inflate(method: u16, data: &[u8], limit: u64) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let read = match method {
        0 => data.take(limit + 1).read_to_end(&mut out),
        8 => flate2::read::DeflateDecoder::new(data).take(limit + 1).read_to_end(&mut out),
        other => return Err(format!("unsupported compression method {other}")),
    };
    read.map_err(|e| format!("deflate error: {e}"))?;
    Ok(out)
}

/// Lists every entry in a ZIP archive from its central directory.
pub fn list_entries(archive: &[u8]) -> Result<Vec<Entry>, &'static str> {
    if !archive.starts_with(b"PK\x03\x04") {
        return Err("missing ZIP signature");
    }
    let end = end_record(archive)?;
    let offset = usize::try_from(end.offset).map_err(|_| "central directory offset overflow")?;
    let cdir = archive
        .get(offset..offset.checked_add(end.size).ok_or("central directory size overflow")?)
        .ok_or("central directory runs past the end of the file")?;
    central_directory(cdir, end.count)
}

/// Lists all entries in `bytes`, returning a structured [`ZipError`] tagged with `ext`.
pub fn open_entries(bytes: &[u8], ext: &str) -> Result<Vec<Entry>, ZipError> {
    let corrupt = |what: &str| ZipError::Corrupt {
        ext: ext.to_string(),
        detail: what.to_string(),
    };
    if !bytes.starts_with(b"PK\x03\x04") {
        return Err(corrupt("missing ZIP signature"));
    }
    let end = end_record(bytes).map_err(corrupt)?;
    let cdir = bytes.get(end.offset as usize..).unwrap_or_default();
    central_directory(cdir, end.count).map_err(corrupt)
}

/// Reads one ZIP entry, inflating at most `budget` bytes; a larger entry is refused.
pub fn read_entry_bounded(
    bytes: &[u8],
    entry: &Entry,
    budget: u64,
    max_bytes: u64,
    ext: &str,
) -> Result<Vec<u8>, ZipError> {
    let corrupt = |what: &str| ZipError::Corrupt {
        ext: ext.to_string(),
        detail: what.to_string(),
    };
    let local = usize::try_from(entry.local_offset)
        .ok()
        .and_then(|at| bytes.get(at..))
        .ok_or_else(|| corrupt("bad local file header"))?;
    let data = entry_data(local, entry).map_err(corrupt)?;
    let too_big = || ZipError::TooLarge {
        limit_mib: max_bytes / (1024 * 1024),
    };
    if entry.inflated > budget {
        return Err(too_big());
    }
    let out = inflate(entry.method, data, budget)
        .map_err(|e| corrupt(&format!("{e} in {}", entry.name)))?;
    if out.len() as u64 > budget {
        return Err(too_big());
    }
    Ok(out)
}

/// IEEE 802.3 CRC-32 checksum used by ZIP headers.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Packs `(name, bytes)` entries into a standard 32-bit ZIP archive (stored or deflated).
pub fn write_zip(entries: &[(&str, &[u8])], deflate: bool) -> Result<Vec<u8>, String> {
    if entries.len() > usize::from(u16::MAX - 1) {
        return Err("too many ZIP entries".to_string());
    }
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| format!("ZIP entry name too long: {name}"))?;
        let raw_len = u32::try_from(data.len())
            .map_err(|_| format!("ZIP entry '{name}' exceeds 4 GiB limit"))?;
        let body = if deflate {
            let mut enc =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(data)
                .map_err(|e| format!("deflate error in '{name}': {e}"))?;
            enc.finish()
                .map_err(|e| format!("deflate error in '{name}': {e}"))?
        } else {
            data.to_vec()
        };
        let comp_len = u32::try_from(body.len())
            .map_err(|_| format!("ZIP entry '{name}' compressed size exceeds 4 GiB limit"))?;
        let offset = u32::try_from(out.len())
            .map_err(|_| "ZIP archive exceeds 4 GiB limit".to_string())?;
        let method: u16 = if deflate { 8 } else { 0 };
        let crc = crc32(data);

        let mut common = Vec::with_capacity(26);
        common.extend_from_slice(&20u16.to_le_bytes()); // version needed
        common.extend_from_slice(&0u16.to_le_bytes()); // flags
        common.extend_from_slice(&method.to_le_bytes());
        common.extend_from_slice(&0u32.to_le_bytes()); // dos time + date
        common.extend_from_slice(&crc.to_le_bytes());
        common.extend_from_slice(&comp_len.to_le_bytes());
        common.extend_from_slice(&raw_len.to_le_bytes());
        common.extend_from_slice(&name_len.to_le_bytes());
        common.extend_from_slice(&0u16.to_le_bytes()); // extra len

        out.extend_from_slice(&LOCAL_SIG.to_le_bytes());
        out.extend_from_slice(&common);
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&body);

        central.extend_from_slice(&CDIR_SIG.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&common);
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cdir_offset = u32::try_from(out.len())
        .map_err(|_| "ZIP archive exceeds 4 GiB limit".to_string())?;
    let cdir_size = u32::try_from(central.len())
        .map_err(|_| "ZIP central directory exceeds 4 GiB limit".to_string())?;
    let count = entries.len() as u16;
    out.extend_from_slice(&central);
    out.extend_from_slice(&EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // cdir start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cdir_size.to_le_bytes());
    out.extend_from_slice(&cdir_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    Ok(out)
}

/// The character an XML reference such as `&amp;` or `&#8322;` stands for.
pub fn xml_ref_char(r: &BytesRef<'_>) -> Option<char> {
    match r.resolve_char_ref() {
        Ok(Some(ch)) => Some(ch),
        _ => match &**r {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => None,
        },
    }
}

/// Collapses runs of blank lines (at most one consecutive blank line, trimmed ends).
pub fn collapse_blank_lines(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines().map(str::trim_end) {
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 || clean.is_empty() {
                continue;
            }
        } else {
            blank = 0;
        }
        clean.push_str(line);
        clean.push('\n');
    }
    clean.trim_end().to_string()
}

/// Normalizes a document title: strips control chars, collapses whitespace, caps at 200 chars.
pub fn normalize_title(raw: &str) -> Option<String> {
    let normalized = crate::validation::clip_text(raw, 200);
    (!normalized.is_empty()).then_some(normalized)
}

/// Extracts `<dc:title>` from an OOXML `docProps/core.xml` payload.
pub fn extract_dc_title(xml: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(xml).ok()?;
    let mut reader = Reader::from_str(text);
    let mut in_title = false;
    let mut out = String::new();
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) if e.local_name().as_ref() == "title" => {
                in_title = true;
                out.clear();
            }
            Event::End(e) if in_title && e.local_name().as_ref() == "title" => {
                return normalize_title(&out);
            }
            Event::Text(t) if in_title => out.push_str(&t),
            Event::CData(c) if in_title => out.push_str(&c),
            Event::GeneralRef(r) if in_title => out.extend(xml_ref_char(&r)),
            Event::Eof => return None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_and_bounded_read_round_trips_and_blocks_zip_bombs() {
        let payload = b"alpha\tbeta\ngamma\tdelta\n".repeat(40);
        let archive = write_zip(&[("deck.tsv", &payload), ("media", b"{}")], true).unwrap();
        let entries = list_entries(&archive).unwrap();
        assert_eq!(entries.len(), 2);
        let decoded = read_entry_bounded(
            &archive,
            &entries[0],
            payload.len() as u64,
            payload.len() as u64,
            "apkg",
        )
        .unwrap();
        assert_eq!(decoded, payload);
        assert!(matches!(
            read_entry_bounded(
                &archive,
                &entries[0],
                (payload.len() - 1) as u64,
                (payload.len() - 1) as u64,
                "apkg",
            ),
            Err(ZipError::TooLarge { .. })
        ));
    }

    #[test]
    fn extract_dc_title_decodes_entities_and_normalizes() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
            <cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
                               xmlns:dc="http://purl.org/dc/elements/1.1/">
                <dc:title>  Linear   Algebra &amp; H&#8322;O  </dc:title>
            </cp:coreProperties>"#;
        assert_eq!(
            extract_dc_title(xml).as_deref(),
            Some("Linear Algebra & H₂O")
        );
    }

    #[test]
    fn collapse_blank_lines_deduplicates_runs_and_trims() {
        assert_eq!(
            collapse_blank_lines("\n\n  first  \n\n\n\nsecond\t \n\n"),
            "  first\n\nsecond"
        );
    }
}
