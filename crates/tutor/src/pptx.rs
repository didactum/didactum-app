//! Pure-Rust `.pptx` slide and speaker-notes extraction: the bounded [`crate::zip`] reader
//! plus a PresentationML / DrawingML walker. No native code, so it behaves the same on every
//! platform.

use std::collections::{HashMap, HashSet};

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

use crate::error::TutorError;
use crate::zip::{self, Entry};

/// Ceiling on the bytes inflated across every entry read from one presentation (zip-bomb guard).
pub const MAX_PPTX_INFLATED_BYTES: u64 = 10 * 1024 * 1024;

/// Delimiter separating slide body text from speaker notes in formatted slide pages.
pub const SPEAKER_NOTES_MARKER: &str = "--- Speaker notes ---";

const CORE_PROPS_PART: &str = "docProps/core.xml";
const PRESENTATION_PART: &str = "ppt/presentation.xml";
const PRESENTATION_RELS_PART: &str = "ppt/_rels/presentation.xml.rels";
const NOTES_REL_SUFFIX: &str = "/notesSlide";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PptxSlide {
    pub number: usize,
    pub title: Option<String>,
    pub body: String,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PptxDeck {
    pub title: Option<String>,
    pub slides: Vec<PptxSlide>,
}

fn corrupt(what: &str) -> TutorError {
    TutorError::Media(format!("not a readable .pptx: {what}"))
}

fn read_entry(bytes: &[u8], entry: &Entry, budget: u64) -> Result<Vec<u8>, TutorError> {
    zip::read_entry_bounded(bytes, entry, budget, MAX_PPTX_INFLATED_BYTES, "pptx")
}

fn decode_attr<'a>(a: quick_xml::events::attributes::Attribute<'a>) -> Option<String> {
    a.normalized_value(XmlVersion::default())
        .ok()
        .map(|v| v.into_owned())
}

fn attr_value(e: &BytesStart<'_>, wanted: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == wanted)
        .and_then(decode_attr)
}

fn rel_id_attr(e: &BytesStart<'_>) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.as_ref() == "r:id" || (a.key.local_name().as_ref() == "id" && a.key.prefix().is_some()))
        .and_then(decode_attr)
}

fn is_slide_entry(name: &str) -> bool {
    let Some(file) = name.strip_prefix("ppt/slides/") else {
        return false;
    };
    !file.contains('/') && file.starts_with("slide") && file.ends_with(".xml")
}

fn slide_number(name: &str) -> Option<usize> {
    let file = name.rsplit('/').next()?;
    let num = file.strip_prefix("slide")?.strip_suffix(".xml")?;
    num.parse::<usize>().ok()
}

fn resolve_rel_target(base_dir: &str, target: &str) -> String {
    let mut parts: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        base_dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn parse_relationships(xml: &str, base_dir: &str) -> Result<Vec<(String, String, String)>, TutorError> {
    let mut reader = Reader::from_str(xml);
    let mut rels = Vec::new();
    let mut handle = |e: &BytesStart<'_>| {
        if e.local_name().as_ref() != "Relationship" {
            return;
        }
        let Some(id) = attr_value(e, "Id") else {
            return;
        };
        let Some(rel_type) = attr_value(e, "Type") else {
            return;
        };
        let Some(target) = attr_value(e, "Target") else {
            return;
        };
        rels.push((id, rel_type, resolve_rel_target(base_dir, &target)));
    };
    loop {
        match reader
            .read_event()
            .map_err(|e| corrupt(&format!("malformed relationship XML: {e}")))?
        {
            Event::Start(e) => handle(&e),
            Event::Empty(e) => handle(&e),
            Event::Eof => return Ok(rels),
            _ => {}
        }
    }
}

fn parse_presentation_slide_rids(xml: &str) -> Result<Vec<String>, TutorError> {
    let mut reader = Reader::from_str(xml);
    let mut rids = Vec::new();
    let mut in_list = false;
    loop {
        match reader
            .read_event()
            .map_err(|e| corrupt(&format!("malformed presentation XML: {e}")))?
        {
            Event::Start(e) => match e.local_name().as_ref() {
                "sldIdLst" => in_list = true,
                "sldId" if in_list => {
                    if let Some(rid) = rel_id_attr(&e) {
                        rids.push(rid);
                    }
                }
                _ => {}
            },
            Event::Empty(e) if in_list && e.local_name().as_ref() == "sldId" => {
                if let Some(rid) = rel_id_attr(&e) {
                    rids.push(rid);
                }
            }
            Event::End(e) if e.local_name().as_ref() == "sldIdLst" => in_list = false,
            Event::Eof => return Ok(rids),
            _ => {}
        }
    }
}

/// Extracts `(slide_title, cleaned_text)` from one DrawingML slide or notesSlide part.
fn extract_drawing_text(xml: &str, is_notes: bool) -> Result<(Option<String>, String), TutorError> {
    let mut reader = Reader::from_str(xml);
    let mut in_text = false;
    let mut cell_depth = 0usize;
    let mut in_sp = false;
    let mut skip_sp = false;
    let mut in_title_sp = false;
    let mut in_fld_slidenum = false;
    let mut title_buf = String::new();
    let mut slide_title: Option<String> = None;
    let mut out = String::new();

    let trim_tail = |buf: &mut String, chars: &[char]| {
        while buf.ends_with(chars) {
            buf.pop();
        }
    };

    let apply_placeholder = |e: &BytesStart<'_>,
                             in_sp: bool,
                             is_notes: bool,
                             skip_sp: &mut bool,
                             in_title_sp: &mut bool| {
        if !in_sp {
            return;
        }
        let Some(ph_type) = attr_value(e, "type") else {
            return;
        };
        match ph_type.as_str() {
            "title" | "ctrTitle" if !is_notes => *in_title_sp = true,
            "sldNum" => *skip_sp = true,
            "sldImg" | "hdr" | "ftr" | "dt" if is_notes => *skip_sp = true,
            _ => {}
        }
    };

    loop {
        match reader
            .read_event()
            .map_err(|e| corrupt(&format!("malformed slide XML: {e}")))?
        {
            Event::Start(e) => match e.local_name().as_ref() {
                "sp" => {
                    in_sp = true;
                    skip_sp = false;
                    in_title_sp = false;
                    title_buf.clear();
                }
                "ph" => apply_placeholder(&e, in_sp, is_notes, &mut skip_sp, &mut in_title_sp),
                "fld" => {
                    if attr_value(&e, "type").is_some_and(|t| t.eq_ignore_ascii_case("slidenum")) {
                        in_fld_slidenum = true;
                    }
                }
                "t" if !skip_sp && !in_fld_slidenum => in_text = true,
                "tc" if !skip_sp => cell_depth += 1,
                _ => {}
            },
            Event::Empty(e) => match e.local_name().as_ref() {
                "ph" => apply_placeholder(&e, in_sp, is_notes, &mut skip_sp, &mut in_title_sp),
                "tab" if !skip_sp && !in_fld_slidenum => {
                    out.push('\t');
                    if in_title_sp {
                        title_buf.push('\t');
                    }
                }
                "br" if !skip_sp && !in_fld_slidenum => {
                    out.push(if cell_depth > 0 { ' ' } else { '\n' });
                    if in_title_sp {
                        title_buf.push(' ');
                    }
                }
                "p" if !skip_sp => out.push('\n'),
                _ => {}
            },
            Event::End(e) => match e.local_name().as_ref() {
                "t" => in_text = false,
                "fld" => in_fld_slidenum = false,
                "p" if !skip_sp => {
                    if cell_depth > 0 {
                        out.push(' ');
                    } else {
                        out.push('\n');
                    }
                    if in_title_sp && !title_buf.is_empty() && !title_buf.ends_with('\n') {
                        title_buf.push('\n');
                    }
                }
                "tc" if !skip_sp => {
                    cell_depth = cell_depth.saturating_sub(1);
                    trim_tail(&mut out, &[' ']);
                    out.push('\t');
                }
                "tr" if !skip_sp => {
                    trim_tail(&mut out, &['\t', ' ']);
                    out.push('\n');
                }
                "sp" => {
                    if in_title_sp && slide_title.is_none() {
                        slide_title = zip::normalize_title(&title_buf);
                    }
                    title_buf.clear();
                    in_sp = false;
                    skip_sp = false;
                    in_title_sp = false;
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                _ => {}
            },
            Event::Text(t) if in_text => {
                out.push_str(&t);
                if in_title_sp {
                    title_buf.push_str(&t);
                }
            }
            Event::CData(c) if in_text => {
                out.push_str(&c);
                if in_title_sp {
                    title_buf.push_str(&c);
                }
            }
            Event::GeneralRef(r) if in_text => {
                if let Some(ch) = zip::xml_ref_char(&r) {
                    out.push(ch);
                    if in_title_sp {
                        title_buf.push(ch);
                    }
                }
            }
            Event::Eof => return Ok((slide_title, zip::collapse_blank_lines(&out))),
            _ => {}
        }
    }
}

/// Peeks a slide's title placeholder (`title` or `ctrTitle`) from raw `slide*.xml` bytes.
pub fn extract_pptx_title_from_slide_xml(xml: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(xml).ok()?;
    extract_drawing_text(text, false)
        .ok()
        .and_then(|(title, _)| title)
}

/// Formats one slide's text together with its speaker notes for page browsing.
pub fn format_slide_page(slide: &PptxSlide) -> String {
    let body = slide.body.trim();
    let notes = slide
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());
    match (body.is_empty(), notes) {
        (false, Some(n)) => format!("{body}\n\n{SPEAKER_NOTES_MARKER}\n{n}"),
        (false, None) => body.to_string(),
        (true, Some(n)) => format!("{SPEAKER_NOTES_MARKER}\n{n}"),
        (true, None) => String::new(),
    }
}

/// Formats a whole deck with `--- Page N ---` markers so `inspect_attachment` and syllabus import
/// address individual slides cleanly. Returns `None` when every slide and note is empty.
pub fn format_pptx_text(deck: &PptxDeck) -> Option<String> {
    let pages: Vec<String> = deck.slides.iter().map(format_slide_page).collect();
    if pages.iter().all(|p| p.trim().is_empty()) {
        return None;
    }
    let mut out = String::new();
    for (idx, page) in pages.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n\n");
        }
        out.push_str(&format!("--- Page {} ---", idx + 1));
        if !page.is_empty() {
            out.push('\n');
            out.push_str(page);
        }
    }
    Some(out)
}

/// Extracts ordered slides, speaker notes, and title metadata from a `.pptx` presentation.
/// Never inflates more than [`MAX_PPTX_INFLATED_BYTES`] in total.
pub fn extract_pptx_deck(bytes: &[u8]) -> Result<PptxDeck, TutorError> {
    let entries = zip::open_entries(bytes, "pptx")?;
    let mut by_name: HashMap<&str, &Entry> = HashMap::with_capacity(entries.len());
    for entry in &entries {
        by_name.entry(entry.name.as_str()).or_insert(entry);
    }

    let mut slide_entries: Vec<&Entry> = entries
        .iter()
        .filter(|e| is_slide_entry(&e.name))
        .collect();
    if slide_entries.is_empty() {
        return Err(corrupt("no ppt/slides/slide*.xml"));
    }
    slide_entries.sort_by(|a, b| {
        slide_number(&a.name)
            .cmp(&slide_number(&b.name))
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut budget = MAX_PPTX_INFLATED_BYTES;

    let core_title = if let Some(core_entry) = by_name.get(CORE_PROPS_PART) {
        let raw = read_entry(bytes, core_entry, budget)?;
        budget -= raw.len() as u64;
        zip::extract_dc_title(&raw)
    } else {
        None
    };

    // Prefer presentation.xml slide order when presentation.xml + its .rels are both present.
    let mut ordered_slides: Vec<&Entry> = Vec::with_capacity(slide_entries.len());
    if let (Some(pres), Some(pres_rels)) =
        (by_name.get(PRESENTATION_PART), by_name.get(PRESENTATION_RELS_PART))
    {
        let raw_rels = read_entry(bytes, pres_rels, budget)?;
        budget -= raw_rels.len() as u64;
        let rels_xml = String::from_utf8_lossy(&raw_rels);
        let rel_map: HashMap<String, String> = parse_relationships(&rels_xml, "ppt")?
            .into_iter()
            .map(|(id, _, target)| (id, target))
            .collect();

        let raw_pres = read_entry(bytes, pres, budget)?;
        budget -= raw_pres.len() as u64;
        let pres_xml = String::from_utf8_lossy(&raw_pres);
        let rids = parse_presentation_slide_rids(&pres_xml)?;

        let mut seen: HashSet<&str> = HashSet::new();
        for rid in rids {
            if let Some(target) = rel_map.get(&rid) {
                if let Some(&entry) = by_name.get(target.as_str()) {
                    if is_slide_entry(&entry.name) && seen.insert(entry.name.as_str()) {
                        ordered_slides.push(entry);
                    }
                }
            }
        }
        for entry in slide_entries {
            if seen.insert(entry.name.as_str()) {
                ordered_slides.push(entry);
            }
        }
    } else {
        ordered_slides = slide_entries;
    }

    let mut slides = Vec::with_capacity(ordered_slides.len());
    for (idx, slide_entry) in ordered_slides.iter().enumerate() {
        let raw_slide = read_entry(bytes, slide_entry, budget)?;
        budget -= raw_slide.len() as u64;
        let slide_xml = String::from_utf8_lossy(&raw_slide);
        let (slide_title, body) = extract_drawing_text(&slide_xml, false)?;

        let notes_path = resolve_notes_path(bytes, slide_entry, &by_name, &mut budget)?;
        let notes = if let Some(notes_entry) = notes_path.and_then(|p| by_name.get(p.as_str()).copied()) {
            let raw_notes = read_entry(bytes, notes_entry, budget)?;
            budget -= raw_notes.len() as u64;
            let notes_xml = String::from_utf8_lossy(&raw_notes);
            let (_, notes_text) = extract_drawing_text(&notes_xml, true)?;
            let trimmed = notes_text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        } else {
            None
        };

        slides.push(PptxSlide {
            number: idx + 1,
            title: slide_title,
            body,
            notes,
        });
    }

    let title = core_title.or_else(|| slides.first().and_then(|s| s.title.clone()));
    Ok(PptxDeck { title, slides })
}

fn resolve_notes_path(
    bytes: &[u8],
    slide_entry: &Entry,
    by_name: &HashMap<&str, &Entry>,
    budget: &mut u64,
) -> Result<Option<String>, TutorError> {
    if let Some(slide_file) = slide_entry.name.strip_prefix("ppt/slides/") {
        let rels_name = format!("ppt/slides/_rels/{slide_file}.rels");
        if let Some(rels_entry) = by_name.get(rels_name.as_str()) {
            let raw = read_entry(bytes, rels_entry, *budget)?;
            *budget -= raw.len() as u64;
            let rels_xml = String::from_utf8_lossy(&raw);
            for (_, rel_type, target) in parse_relationships(&rels_xml, "ppt/slides")? {
                if rel_type.ends_with(NOTES_REL_SUFFIX) {
                    return Ok(Some(target));
                }
            }
        }
    }
    Ok(slide_number(&slide_entry.name).map(|n| format!("ppt/notesSlides/notesSlide{n}.xml")))
}

#[cfg(test)]
pub(crate) mod fixtures {
    use crate::docx::fixtures::zip;

    pub fn pptx(deflate: bool) -> Vec<u8> {
        let core = br#"<?xml version="1.0" encoding="UTF-8"?>
<cp:coreProperties xmlns:cp="cp" xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>Cell Biology &amp; Respiration</dc:title>
</cp:coreProperties>"#;
        let pres = br#"<?xml version="1.0" encoding="UTF-8"?>
<p:presentation xmlns:p="p" xmlns:r="r">
  <p:sldIdLst>
    <p:sldId id="256" r:id="rId1"/>
    <p:sldId id="257" r:id="rId2"/>
    <p:sldId id="258" r:id="rId3"/>
  </p:sldIdLst>
</p:presentation>"#;
        let pres_rels = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="rel">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide2.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide10.xml"/>
</Relationships>"#;
        let slide1 = br#"<?xml version="1.0" encoding="UTF-8"?>
<p:sld xmlns:p="p" xmlns:a="a">
  <p:cSld><p:spTree>
    <p:sp>
      <p:nvSpPr><p:nvPr><p:ph type="ctrTitle"/></p:nvPr></p:nvSpPr>
      <p:txBody><a:p><a:r><a:t>ATP Synthesis</a:t></a:r></a:p></p:txBody>
    </p:sp>
    <p:sp>
      <p:txBody><a:p><a:r><a:t>Glycolysis &amp; Krebs cycle</a:t></a:r></a:p></p:txBody>
    </p:sp>
    <p:sp>
      <p:nvSpPr><p:nvPr><p:ph type="sldNum"/></p:nvPr></p:nvSpPr>
      <p:txBody><a:p><a:fld type="slidenum"><a:t>1</a:t></a:fld></a:p></p:txBody>
    </p:sp>
  </p:spTree></p:cSld>
</p:sld>"#;
        let slide1_rels = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="rel">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide4.xml"/>
</Relationships>"#;
        let notes4 = br#"<?xml version="1.0" encoding="UTF-8"?>
<p:notes xmlns:p="p" xmlns:a="a">
  <p:cSld><p:spTree>
    <p:sp>
      <p:nvSpPr><p:nvPr><p:ph type="body" idx="1"/></p:nvPr></p:nvSpPr>
      <p:txBody><a:p><a:r><a:t>Emphasize net 2 ATP in glycolysis.</a:t></a:r></a:p></p:txBody>
    </p:sp>
    <p:sp>
      <p:nvSpPr><p:nvPr><p:ph type="sldNum"/></p:nvPr></p:nvSpPr>
      <p:txBody><a:p><a:fld type="slidenum"><a:t>1</a:t></a:fld></a:p></p:txBody>
    </p:sp>
  </p:spTree></p:cSld>
</p:notes>"#;
        let slide2 = br#"<?xml version="1.0" encoding="UTF-8"?>
<p:sld xmlns:p="p" xmlns:a="a">
  <p:cSld><p:spTree>
    <p:sp>
      <p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>
      <p:txBody><a:p><a:r><a:t>Reaction Table</a:t></a:r></a:p></p:txBody>
    </p:sp>
    <p:graphicFrame><a:tbl>
      <a:tr><a:tc><a:p><a:r><a:t>Input</a:t></a:r></a:p></a:tc><a:tc><a:p><a:r><a:t>Output</a:t></a:r></a:p></a:tc></a:tr>
      <a:tr><a:tc><a:p><a:r><a:t>C&#8326;H&#8321;&#8322;O&#8326;</a:t></a:r></a:p></a:tc><a:tc><a:p><a:r><a:t>Pyruvate</a:t></a:r></a:p></a:tc></a:tr>
    </a:tbl></p:graphicFrame>
  </p:spTree></p:cSld>
</p:sld>"#;
        let slide10 = br#"<?xml version="1.0" encoding="UTF-8"?>
<p:sld xmlns:p="p" xmlns:a="a">
  <p:cSld><p:spTree>
    <p:sp><p:txBody><a:p><a:r><a:t>Electron Transport Chain</a:t></a:r></a:p></p:txBody></p:sp>
  </p:spTree></p:cSld>
</p:sld>"#;

        zip(
            &[
                ("[Content_Types].xml", b"<Types/>"),
                ("docProps/core.xml", core),
                ("ppt/presentation.xml", pres),
                ("ppt/_rels/presentation.xml.rels", pres_rels),
                ("ppt/slides/slide10.xml", slide10),
                ("ppt/slides/slide2.xml", slide2),
                ("ppt/slides/slide1.xml", slide1),
                ("ppt/slides/_rels/slide1.xml.rels", slide1_rels),
                ("ppt/notesSlides/notesSlide4.xml", notes4),
            ],
            deflate,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::pptx;
    use super::*;
    use crate::docx::fixtures::zip;

    #[test]
    fn ordered_slides_notes_tables_and_title_extract_cleanly() {
        for deflate in [true, false] {
            let deck = extract_pptx_deck(&pptx(deflate)).expect("valid pptx");
            assert_eq!(deck.title.as_deref(), Some("Cell Biology & Respiration"));
            assert_eq!(deck.slides.len(), 3);

            assert_eq!(deck.slides[0].number, 1);
            assert_eq!(deck.slides[0].title.as_deref(), Some("ATP Synthesis"));
            assert_eq!(deck.slides[0].body, "ATP Synthesis\nGlycolysis & Krebs cycle");
            assert_eq!(
                deck.slides[0].notes.as_deref(),
                Some("Emphasize net 2 ATP in glycolysis.")
            );

            assert_eq!(deck.slides[1].number, 2);
            assert_eq!(deck.slides[1].title.as_deref(), Some("Reaction Table"));
            assert_eq!(
                deck.slides[1].body,
                "Reaction Table\nInput\tOutput\nC\u{2086}H\u{2081}\u{2082}O\u{2086}\tPyruvate"
            );
            assert_eq!(deck.slides[1].notes, None);

            // slide10 follows slide2 numerically and per presentation.xml order.
            assert_eq!(deck.slides[2].number, 3);
            assert_eq!(deck.slides[2].body, "Electron Transport Chain");
        }
    }

    #[test]
    fn numeric_slide_order_and_slide_title_fallback_work_without_presentation_xml() {
        let slide1 = br#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>Intro Slide</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#;
        let slide2 = br#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Second</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#;
        let slide10 = br#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Tenth</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#;
        let notes2 = br#"<p:notes xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Fallback note 2</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:notes>"#;

        let raw = zip(
            &[
                ("ppt/slides/slide10.xml", slide10),
                ("ppt/slides/slide2.xml", slide2),
                ("ppt/slides/slide1.xml", slide1),
                ("ppt/notesSlides/notesSlide2.xml", notes2),
            ],
            true,
        );
        let deck = extract_pptx_deck(&raw).expect("minimal pptx");
        assert_eq!(deck.title.as_deref(), Some("Intro Slide"));
        assert_eq!(
            deck.slides.iter().map(|s| s.body.as_str()).collect::<Vec<_>>(),
            vec!["Intro Slide", "Second", "Tenth"]
        );
        assert_eq!(deck.slides[1].notes.as_deref(), Some("Fallback note 2"));
    }

    #[test]
    fn corrupt_and_non_pptx_archives_are_refused() {
        let good = pptx(true);
        assert!(extract_pptx_deck(b"%PDF-1.4 not a zip").is_err());
        assert!(extract_pptx_deck(&good[..good.len() / 2]).is_err());
        let no_slides = zip(&[("word/document.xml", b"<w:document/>")], true);
        assert!(extract_pptx_deck(&no_slides).is_err());
    }

    #[test]
    fn a_zip_bomb_is_stopped_at_the_inflate_cap() {
        let mut xml = b"<p:sld xmlns:p=\"p\" xmlns:a=\"a\"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>".to_vec();
        xml.resize(MAX_PPTX_INFLATED_BYTES as usize + 4096, b'a');
        let bomb = zip(&[("ppt/slides/slide1.xml", &xml)], true);
        let err = extract_pptx_deck(&bomb).unwrap_err().to_string();
        assert!(err.contains("limit"), "{err}");

        let mut liar = bomb;
        let cd = u32::from_le_bytes(liar[liar.len() - 6..liar.len() - 2].try_into().unwrap()) as usize;
        liar[cd + 24..cd + 28].copy_from_slice(&100u32.to_le_bytes());
        let err = extract_pptx_deck(&liar).unwrap_err().to_string();
        assert!(err.contains("limit"), "{err}");
    }
}
