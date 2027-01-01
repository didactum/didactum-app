//! Unpacking an archive that came over the network. Its digest was checked first, but whoever
//! built it could still have been fooled, so nothing in it is taken on trust.

use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;

use crate::error::{LocalEngineError, Result};

/// The most an archive may hold.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub bytes: u64,
    pub entries: usize,
}

fn integrity(message: String) -> LocalEngineError {
    LocalEngineError::Integrity(message)
}

/// Validates a tar entry path strictly: relative, no `..`, no symlinks, no control characters.
fn sanitize_tar_entry_path(raw: &str) -> Result<Option<PathBuf>> {
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return Ok(None);
    }
    if raw.starts_with('/')
        || raw.starts_with('\\')
        || raw.contains(['\\', '\0'])
        || raw.chars().any(|c| c.is_control())
    {
        return Err(integrity(format!(
            "archive contains unsafe path '{raw}'"
        )));
    }
    let mut out = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => {
                let s = part.to_string_lossy();
                if s == ".." || s.contains(['/', '\\', '\0']) {
                    return Err(integrity(format!(
                        "archive contains path traversal entry '{raw}'"
                    )));
                }
                out.push(part);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(integrity(format!(
                    "archive contains path traversal entry '{raw}'"
                )));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Ok(None);
    }
    Ok(Some(out))
}

/// Unpack the `.tar.gz` at `archive` into `dest`. Links, special files, paths out of `dest`, a
/// name that comes twice and anything over `limits` end it with an error; what was unpacked by
/// then is the caller's to remove.
pub fn extract_tar_gz(archive: &Path, dest: &Path, limits: Limits) -> Result<()> {
    std::fs::create_dir_all(dest).map_err(LocalEngineError::io("create the unpack folder"))?;
    let dest = dest.canonicalize().map_err(LocalEngineError::io("open the unpack folder"))?;
    let file = std::fs::File::open(archive).map_err(LocalEngineError::io("open the archive"))?;
    // Headers and padding come on top of the files themselves.
    let most = limits.bytes + (limits.entries as u64 + 32) * 1024;
    let mut reader = GzDecoder::new(std::io::BufReader::new(file)).take(most);
    extract_tar_stream(&mut reader, &dest, limits)?;
    // To the end, where gzip keeps its checksum.
    std::io::copy(&mut reader, &mut std::io::sink())
        .map_err(|e| integrity(format!("not a valid gzip archive: {e}")))?;
    if reader.limit() == 0 {
        return Err(integrity("the archive exceeds its maximum unpacked size".into()));
    }
    Ok(())
}

fn extract_tar_stream<R: Read>(reader: &mut R, canonical_dest: &Path, limits: Limits) -> Result<()> {
    let mut header = [0u8; 512];
    let mut total_bytes: u64 = 0;
    let mut entry_count: usize = 0;
    let mut pax_path: Option<String> = None;
    let mut pax_size: Option<u64> = None;
    let mut gnu_long_name: Option<String> = None;

    loop {
        if !read_exact_or_eof(reader, &mut header)? {
            break;
        }
        if header.iter().all(|&b| b == 0) {
            break;
        }
        verify_tar_checksum(&header)?;

        let typeflag = header[156];
        let raw_size = parse_tar_octal(&header[124..136])?;
        let size = pax_size.take().unwrap_or(raw_size);
        let padded_len = size
            .checked_add((512 - (size % 512)) % 512)
            .ok_or_else(|| integrity("archive entry size overflow".into()))?;

        entry_count += 1;
        if entry_count > limits.entries {
            return Err(integrity(format!("the archive exceeds its maximum entry count ({})", limits.entries)));
        }

        // Handle PAX extended headers (`x` = per-entry, `g` = global) and GNU longname (`L`).
        if matches!(typeflag, b'x' | b'g' | b'L') {
            if size > 64 * 1024 {
                return Err(integrity("archive metadata header too large".into()));
            }
            let mut meta_buf = vec![0u8; size as usize];
            reader
                .read_exact(&mut meta_buf)
                .map_err(|_| integrity("truncated archive metadata header".into()))?;
            discard_exact(reader, padded_len - size)?;

            if typeflag == b'L' {
                let s = String::from_utf8_lossy(&meta_buf)
                    .trim_end_matches('\0')
                    .to_string();
                gnu_long_name = Some(s);
            } else if typeflag == b'x' {
                parse_pax_records(&meta_buf, &mut pax_path, &mut pax_size);
            }
            continue;
        }

        let name = if let Some(p) = pax_path.take() {
            p
        } else if let Some(p) = gnu_long_name.take() {
            p
        } else {
            tar_header_name(&header)
        };

        // Explicitly reject symlinks, hardlinks, FIFOs, devices, and unknown entry types.
        match typeflag {
            b'0' | 0 => {
                // Regular file
                total_bytes = total_bytes
                    .checked_add(size)
                    .ok_or_else(|| integrity("archive size overflow".into()))?;
                if total_bytes > limits.bytes {
                    return Err(integrity(format!(
                        "the archive exceeds its maximum unpacked size ({} bytes)",
                        limits.bytes
                    )));
                }
                let Some(rel_path) = sanitize_tar_entry_path(&name)? else {
                    return Err(integrity("archive contains regular file with empty path".into()));
                };
                // Skip macOS AppleDouble resource fork entries if present.
                if rel_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("._"))
                {
                    discard_exact(reader, padded_len)?;
                    continue;
                }
                let target = canonical_dest.join(&rel_path);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(LocalEngineError::io("create an unpacked file"))?;
                    let canon_parent = parent.canonicalize().map_err(LocalEngineError::io("verify an unpacked file"))?;
                    if !canon_parent.starts_with(canonical_dest) {
                        return Err(integrity(format!(
                            "archive entry escapes target directory: '{name}'"
                        )));
                    }
                }
                let runs = parse_tar_octal(&header[100..108])? & 0o100 != 0;
                let mut out_file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(if runs { 0o755 } else { 0o644 })
                    .open(&target)
                    .map_err(LocalEngineError::io("create an unpacked file"))?;
                let mut remaining = size;
                let mut chunk = [0u8; 16 * 1024];
                while remaining > 0 {
                    let to_read = (remaining as usize).min(chunk.len());
                    reader
                        .read_exact(&mut chunk[..to_read])
                        .map_err(|_| integrity("truncated archive entry".into()))?;
                    std::io::Write::write_all(&mut out_file, &chunk[..to_read]).map_err(LocalEngineError::io("write an unpacked file"))?;
                    remaining -= to_read as u64;
                }
                discard_exact(reader, padded_len - size)?;
            }
            b'5' => {
                // Directory
                if let Some(rel_path) = sanitize_tar_entry_path(&name)? {
                    let target = canonical_dest.join(&rel_path);
                    std::fs::create_dir_all(&target).map_err(LocalEngineError::io("create an unpacked file"))?;
                    let canon = target.canonicalize().map_err(LocalEngineError::io("verify an unpacked file"))?;
                    if !canon.starts_with(canonical_dest) {
                        return Err(integrity(format!(
                            "archive directory escapes target directory: '{name}'"
                        )));
                    }
                }
                discard_exact(reader, padded_len)?;
            }
            b'1' | b'2' => {
                return Err(integrity(format!(
                    "archive contains forbidden link entry '{name}'"
                )));
            }
            other => {
                return Err(integrity(format!(
                    "archive contains unsupported entry type 0x{other:02x} for '{name}'"
                )));
            }
        }
    }
    Ok(())
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = reader
            .read(&mut buf[filled..])
            .map_err(|e| integrity(format!("failed reading the archive: {e}")))?;
        if n == 0 {
            if filled == 0 {
                return Ok(false);
            }
            return Err(integrity("truncated tar header in archive".into()));
        }
        filled += n;
    }
    Ok(true)
}

fn discard_exact<R: Read>(reader: &mut R, mut len: u64) -> Result<()> {
    let mut buf = [0u8; 4096];
    while len > 0 {
        let n = (len as usize).min(buf.len());
        reader
            .read_exact(&mut buf[..n])
            .map_err(|_| integrity("truncated tar padding in archive".into()))?;
        len -= n as u64;
    }
    Ok(())
}

fn verify_tar_checksum(header: &[u8; 512]) -> Result<()> {
    let stored = parse_tar_octal(&header[148..156])?;
    let mut unsigned_sum: u64 = 0;
    for (i, &b) in header.iter().enumerate() {
        let val = if (148..156).contains(&i) { b' ' } else { b };
        unsigned_sum += u64::from(val);
    }
    if unsigned_sum != stored {
        return Err(integrity("corrupt tar header checksum in archive".into()));
    }
    Ok(())
}

fn parse_tar_octal(field: &[u8]) -> Result<u64> {
    if field.first() == Some(&0x80) {
        // GNU base-256 positive integer encoding.
        let mut val = 0u64;
        for &b in &field[1..] {
            val = (val << 8) | u64::from(b);
        }
        return Ok(val);
    }
    let text = std::str::from_utf8(field)
        .map_err(|_| integrity("invalid numeric field in archive tar header".into()))?
        .trim_matches(|c: char| c == '\0' || c == ' ');
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8)
        .map_err(|_| integrity(format!("invalid octal field '{text}' in archive tar header")))
}

fn tar_header_name(header: &[u8; 512]) -> String {
    let name_bytes = &header[0..100];
    let name_end = name_bytes.iter().position(|&b| b == 0).unwrap_or(100);
    let name = String::from_utf8_lossy(&name_bytes[..name_end]).into_owned();

    let prefix_bytes = &header[345..500];
    let prefix_end = prefix_bytes.iter().position(|&b| b == 0).unwrap_or(155);
    let prefix = String::from_utf8_lossy(&prefix_bytes[..prefix_end]).into_owned();

    if prefix.is_empty() {
        name
    } else {
        format!("{prefix}/{name}")
    }
}

fn parse_pax_records(data: &[u8], pax_path: &mut Option<String>, pax_size: &mut Option<u64>) {
    let mut offset = 0;
    while offset < data.len() {
        let rest = &data[offset..];
        let Some(space_idx) = rest.iter().position(|&b| b == b' ') else {
            break;
        };
        let Ok(len_str) = std::str::from_utf8(&rest[..space_idx]) else {
            break;
        };
        let Ok(rec_len) = len_str.parse::<usize>() else {
            break;
        };
        if rec_len == 0 || offset + rec_len > data.len() {
            break;
        }
        let record = &data[offset + space_idx + 1..offset + rec_len];
        let trimmed = record.strip_suffix(b"\n").unwrap_or(record);
        if let Ok(kv) = std::str::from_utf8(trimmed) {
            if let Some(val) = kv.strip_prefix("path=") {
                *pax_path = Some(val.to_string());
            } else if let Some(val) = kv.strip_prefix("size=") {
                if let Ok(sz) = val.parse::<u64>() {
                    *pax_size = Some(sz);
                }
            }
        }
        offset += rec_len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Traversal and links are covered where a hot update is staged (`src-tauri/tests/hot_update.rs`).
    #[test]
    fn an_archive_over_its_limits_is_refused_and_programs_stay_runnable() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let packed = root.path().join("packed");
        std::fs::create_dir_all(packed.join("lib")).unwrap();
        std::fs::write(packed.join("run"), b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(packed.join("run"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(packed.join("lib/data"), vec![0; 4 << 20]).unwrap();
        let archive = root.path().join("a.tar.gz");
        let tar = std::process::Command::new("/usr/bin/tar")
            .arg("-czf").arg(&archive).arg("-C").arg(&packed).args(["run", "lib"])
            .status();
        assert!(tar.unwrap().success());

        let into = |name: &str, bytes, entries| {
            let dest = root.path().join(name);
            extract_tar_gz(&archive, &dest, Limits { bytes, entries }).map(|()| dest)
        };
        for (name, bytes, entries) in [("small", 1 << 20, 16), ("few", 8 << 20, 1)] {
            assert!(matches!(into(name, bytes, entries), Err(LocalEngineError::Integrity(_))), "{name}");
        }
        let whole = into("whole", 8 << 20, 16).unwrap();
        assert_eq!(std::fs::metadata(whole.join("run")).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(std::fs::metadata(whole.join("lib/data")).unwrap().len(), 4 << 20);
    }
}
