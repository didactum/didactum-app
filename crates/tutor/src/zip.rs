//! The bounded ZIP reader behind `.docx` text extraction and AirDrop title peeks. It parses
//! records from whatever bytes the caller has read, so a caller with a read budget keeps it.

use std::io::Read;

use quick_xml::events::{BytesRef, Event};
use quick_xml::Reader;

use crate::error::TutorError;

const EOCD_SIG: u32 = 0x0605_4b50;
const CDIR_SIG: u32 = 0x0201_4b50;
const LOCAL_SIG: u32 = 0x0403_4b50;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// Where the central directory sits.
#[derive(Debug, Clone, Copy)]
pub struct EndRecord {
    pub count: u16,
    pub size: usize,
    pub offset: u64,
}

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

/// Opens a ZIP archive and parses its central directory entries.
pub fn open_entries(bytes: &[u8], ext: &str) -> Result<Vec<Entry>, TutorError> {
    let corrupt = |what: &str| TutorError::Media(format!("not a readable .{ext}: {what}"));
    if !bytes.starts_with(b"PK\x03\x04") {
        return Err(corrupt("missing ZIP signature"));
    }
    let end = end_record(bytes).map_err(|e| corrupt(e))?;
    let cdir = bytes.get(end.offset as usize..).unwrap_or_default();
    central_directory(cdir, end.count).map_err(|e| corrupt(e))
}

/// Reads one ZIP entry, inflating at most `budget` bytes; a larger entry is refused.
pub fn read_entry_bounded(
    bytes: &[u8],
    entry: &Entry,
    budget: u64,
    max_bytes: u64,
    ext: &str,
) -> Result<Vec<u8>, TutorError> {
    let corrupt = |what: &str| TutorError::Media(format!("not a readable .{ext}: {what}"));
    let local = usize::try_from(entry.local_offset)
        .ok()
        .and_then(|at| bytes.get(at..))
        .ok_or_else(|| corrupt("bad local file header"))?;
    let data = entry_data(local, entry).map_err(corrupt)?;
    let too_big = || {
        TutorError::InvalidInput(format!(
            "document expands past the {} MiB limit",
            max_bytes / (1024 * 1024)
        ))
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
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let truncated: String = collapsed.chars().take(200).collect();
    Some(truncated.trim().to_string()).filter(|s| !s.is_empty())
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
