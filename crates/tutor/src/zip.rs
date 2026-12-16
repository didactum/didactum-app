//! The bounded ZIP reader behind `.docx` text extraction and AirDrop title peeks. It parses
//! records from whatever bytes the caller has read, so a caller with a read budget keeps it.

use std::io::Read;

use quick_xml::events::BytesRef;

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
