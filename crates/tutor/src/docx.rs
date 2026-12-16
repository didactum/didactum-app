//! Pure-Rust `.docx` text extraction: the bounded [`crate::zip`] reader plus a
//! WordprocessingML walker. No native code, so it behaves the same on every platform.

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::error::TutorError;
use crate::zip::{self, Entry};

/// Ceiling on the bytes inflated across every entry read from one document (zip-bomb guard).
pub const MAX_DOCX_INFLATED_BYTES: u64 = 10 * 1024 * 1024;

const MAIN_PART: &str = "word/document.xml";

fn corrupt(what: &str) -> TutorError {
    TutorError::Media(format!("not a readable .docx: {what}"))
}

/// Reads one entry, inflating at most `budget` bytes; a larger entry is refused.
fn read_entry(bytes: &[u8], entry: &Entry, budget: u64) -> Result<Vec<u8>, TutorError> {
    let local = usize::try_from(entry.local_offset)
        .ok()
        .and_then(|at| bytes.get(at..))
        .ok_or_else(|| corrupt("bad local file header"))?;
    let data = zip::entry_data(local, entry).map_err(corrupt)?;
    let too_big = || {
        TutorError::InvalidInput(format!(
            "document expands past the {} MiB limit",
            MAX_DOCX_INFLATED_BYTES / (1024 * 1024)
        ))
    };
    if entry.inflated > budget {
        return Err(too_big());
    }
    let out = zip::inflate(entry.method, data, budget)
        .map_err(|e| corrupt(&format!("{e} in {}", entry.name)))?;
    if out.len() as u64 > budget {
        return Err(too_big());
    }
    Ok(out)
}

/// Appends the readable text of one WordprocessingML part.
fn append_part_text(xml: &str, out: &mut String) -> Result<(), TutorError> {
    let mut reader = Reader::from_str(xml);
    let mut in_text = false;
    // Inside a table cell paragraphs join with spaces, cells with tabs, rows with newlines.
    let mut cell_depth = 0usize;
    let trim_tail = |out: &mut String, chars: &[char]| {
        while out.ends_with(chars) {
            out.pop();
        }
    };
    loop {
        match reader
            .read_event()
            .map_err(|e| corrupt(&format!("malformed XML: {e}")))?
        {
            Event::Start(e) => match e.local_name().as_ref() {
                "t" => in_text = true,
                "tc" => cell_depth += 1,
                _ => {}
            },
            Event::End(e) => match e.local_name().as_ref() {
                "t" => in_text = false,
                "p" if cell_depth > 0 => out.push(' '),
                "p" => out.push('\n'),
                "tc" => {
                    cell_depth = cell_depth.saturating_sub(1);
                    trim_tail(out, &[' ']);
                    out.push('\t');
                }
                "tr" => {
                    trim_tail(out, &['\t', ' ']);
                    out.push('\n');
                }
                _ => {}
            },
            Event::Empty(e) => match e.local_name().as_ref() {
                "tab" => out.push('\t'),
                "br" | "cr" if cell_depth > 0 => out.push(' '),
                "br" | "cr" | "p" => out.push('\n'),
                _ => {}
            },
            Event::Text(t) if in_text => out.push_str(&t),
            Event::GeneralRef(r) if in_text => out.extend(zip::xml_ref_char(&r)),
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

/// Extracts the body text of a `.docx` (plus headers and footnotes), with paragraphs as
/// lines and table cells separated by tabs. Never inflates more than
/// [`MAX_DOCX_INFLATED_BYTES`] in total.
pub fn extract_docx_text(bytes: &[u8]) -> Result<String, TutorError> {
    if !bytes.starts_with(b"PK\x03\x04") {
        return Err(corrupt("missing ZIP signature"));
    }
    let end = zip::end_record(bytes).map_err(corrupt)?;
    let cdir = bytes.get(end.offset as usize..).unwrap_or_default();
    let entries = zip::central_directory(cdir, end.count).map_err(corrupt)?;
    let wanted = |name: &str| {
        name == MAIN_PART
            || name == "word/footnotes.xml"
            || (name.starts_with("word/header") && name.ends_with(".xml"))
    };
    let mut parts: Vec<&Entry> = entries.iter().filter(|e| wanted(&e.name)).collect();
    if !parts.iter().any(|e| e.name == MAIN_PART) {
        return Err(corrupt("no word/document.xml"));
    }
    // Headers first, then the body, then footnotes: the order a reader meets them.
    parts.sort_by_key(|e| match e.name.as_str() {
        MAIN_PART => 1,
        "word/footnotes.xml" => 2,
        _ => 0,
    });

    let mut budget = MAX_DOCX_INFLATED_BYTES;
    let mut text = String::new();
    for entry in parts {
        let raw = read_entry(bytes, entry, budget)?;
        budget -= raw.len() as u64;
        let xml = String::from_utf8_lossy(&raw);
        append_part_text(&xml, &mut text)?;
        text.push('\n');
    }

    // Collapse the blank runs empty paragraphs leave behind.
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
    Ok(clean.trim_end().to_string())
}

#[cfg(test)]
pub(crate) mod fixtures {
    use std::io::Write;

    /// A ZIP holding `files`, deflated or stored, built by hand so tests need no zip crate.
    pub fn zip(files: &[(&str, &[u8])], deflate: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in files {
            let body = if deflate {
                let mut enc =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(data).unwrap();
                enc.finish().unwrap()
            } else {
                data.to_vec()
            };
            let method: u16 = if deflate { 8 } else { 0 };
            let offset = out.len() as u32;
            let crc = crc32(data);
            let mut common = Vec::new();
            common.extend_from_slice(&20u16.to_le_bytes()); // version needed
            common.extend_from_slice(&0u16.to_le_bytes()); // flags
            common.extend_from_slice(&method.to_le_bytes());
            common.extend_from_slice(&[0, 0, 0, 0]); // time, date
            common.extend_from_slice(&crc.to_le_bytes());
            common.extend_from_slice(&(body.len() as u32).to_le_bytes());
            common.extend_from_slice(&(data.len() as u32).to_le_bytes());
            common.extend_from_slice(&(name.len() as u16).to_le_bytes());
            common.extend_from_slice(&0u16.to_le_bytes()); // extra

            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&common);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&body);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes()); // version made by
            central.extend_from_slice(&common);
            central.extend_from_slice(&[0; 6]); // comment len, disk, internal attrs
            central.extend_from_slice(&[0; 4]); // external attrs
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
            }
        }
        !crc
    }

    pub const DOCUMENT_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:r><w:t>Photosynthesis</w:t></w:r></w:p>
<w:p><w:r><w:t xml:space="preserve">Light </w:t></w:r><w:r><w:t>&amp; water</w:t></w:r><w:r><w:tab/><w:t>make sugar</w:t><w:br/><w:t>in chloroplasts.</w:t></w:r></w:p>
<w:p/>
<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Input</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Output</w:t></w:r></w:p></w:tc></w:tr>
<w:tr><w:tc><w:p><w:r><w:t>CO&#8322;</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>O&#x2082;</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
</w:body></w:document>"#;

    pub fn docx(deflate: bool) -> Vec<u8> {
        zip(
            &[
                ("[Content_Types].xml", b"<Types/>"),
                ("word/document.xml", DOCUMENT_XML.as_bytes()),
                (
                    "word/header1.xml",
                    br#"<w:hdr xmlns:w="w"><w:p><w:r><w:t>Biology 101</w:t></w:r></w:p></w:hdr>"#,
                ),
            ],
            deflate,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{docx, zip};
    use super::*;

    #[test]
    fn paragraphs_tables_tabs_breaks_and_entities_become_readable_text() {
        for deflate in [true, false] {
            let text = extract_docx_text(&docx(deflate)).expect("valid docx");
            assert_eq!(
                text,
                "Biology 101\n\nPhotosynthesis\nLight & water\tmake sugar\nin chloroplasts.\n\n\
                 Input\tOutput\nCO\u{2082}\tO\u{2082}",
                "deflate={deflate}"
            );
        }
    }

    #[test]
    fn corrupt_and_foreign_archives_are_refused() {
        let good = docx(true);
        assert!(extract_docx_text(b"%PDF-1.4 not a zip").is_err());
        assert!(extract_docx_text(&good[..good.len() / 2]).is_err(), "truncated");
        let mut flipped = good.clone();
        let cd = flipped.len() - 22;
        flipped[cd + 16] ^= 0x55; // central directory offset now points at garbage
        assert!(extract_docx_text(&flipped).is_err());
        let no_body = zip(&[("word/styles.xml", b"<w:styles/>")], true);
        assert!(extract_docx_text(&no_body).is_err(), "a zip without a body is not a docx");
    }

    #[test]
    fn a_zip_bomb_is_stopped_at_the_inflate_cap() {
        let mut xml = b"<w:document><w:body><w:p><w:r><w:t>".to_vec();
        xml.resize(MAX_DOCX_INFLATED_BYTES as usize + 4096, b'a');
        let bomb = zip(&[("word/document.xml", &xml)], true);
        assert!(bomb.len() < 64 * 1024, "the bomb compresses small ({} bytes)", bomb.len());
        let err = extract_docx_text(&bomb).unwrap_err().to_string();
        assert!(err.contains("limit"), "{err}");

        // A header that lies about the inflated size is still caught while inflating.
        let mut liar = bomb.clone();
        let cd = u32::from_le_bytes(liar[liar.len() - 6..liar.len() - 2].try_into().unwrap()) as usize;
        liar[cd + 24..cd + 28].copy_from_slice(&100u32.to_le_bytes());
        let err = extract_docx_text(&liar).unwrap_err().to_string();
        assert!(err.contains("limit"), "{err}");
    }
}
