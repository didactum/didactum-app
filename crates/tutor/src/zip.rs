//! Thin re-export shim from [`protocol::zip`], preserving [`crate::error::TutorError`]
//! adapters for `.docx` / `.pptx` callers inside `tutor`.

pub use protocol::zip::{
    central_directory, collapse_blank_lines, crc32, end_record, entry_data, extract_dc_title,
    inflate, list_entries, normalize_title, write_zip, xml_ref_char, EndRecord, Entry, ZipError,
};

use crate::error::TutorError;

fn map_zip_error(err: ZipError) -> TutorError {
    match err {
        ZipError::Corrupt { .. } => TutorError::Media(err.to_string()),
        ZipError::TooLarge { .. } => TutorError::InvalidInput(err.to_string()),
    }
}

/// Lists all ZIP entries from `bytes`, mapping [`ZipError`] to [`TutorError`].
pub fn open_entries(bytes: &[u8], ext: &str) -> Result<Vec<Entry>, TutorError> {
    protocol::zip::open_entries(bytes, ext).map_err(map_zip_error)
}

/// Reads one ZIP entry, inflating at most `budget` bytes, mapping [`ZipError`] to [`TutorError`].
pub fn read_entry_bounded(
    bytes: &[u8],
    entry: &Entry,
    budget: u64,
    max_bytes: u64,
    ext: &str,
) -> Result<Vec<u8>, TutorError> {
    protocol::zip::read_entry_bounded(bytes, entry, budget, max_bytes, ext).map_err(map_zip_error)
}
