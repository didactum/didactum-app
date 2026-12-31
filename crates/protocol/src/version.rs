//! The one reading of a version: the engine and Didactum's own updates share it.

use std::cmp::Ordering;

/// SemVer 2.0 precedence, tolerating a `v` prefix and a missing patch number.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    fn parse(raw: &str) -> Option<(Vec<u64>, Vec<&str>)> {
        let raw = raw.trim().trim_start_matches(['v', 'V']);
        let raw = raw.split('+').next()?;
        let (core, pre) = raw.split_once('-').map_or((raw, None), |(c, p)| (c, Some(p)));
        let core = core.split('.').map(|p| p.parse().ok()).collect::<Option<Vec<u64>>>()?;
        Some((core, pre.map(|p| p.split('.').collect()).unwrap_or_default()))
    }
    fn identifier(a: &str, b: &str) -> Ordering {
        let numeric = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
        match (numeric(a), numeric(b)) {
            (true, true) => {
                let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
                a.len().cmp(&b.len()).then_with(|| a.cmp(b))
            }
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => a.cmp(b),
        }
    }
    let (Some((core_a, pre_a)), Some((core_b, pre_b))) = (parse(a), parse(b)) else {
        return a.cmp(b);
    };
    for i in 0..core_a.len().max(core_b.len()) {
        let at = |core: &[u64]| core.get(i).copied().unwrap_or(0);
        match at(&core_a).cmp(&at(&core_b)) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    match (pre_a.is_empty(), pre_b.is_empty()) {
        (true, true) => Ordering::Equal,
        // A release outranks its own prereleases.
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => pre_a
            .iter()
            .zip(&pre_b)
            .map(|(x, y)| identifier(x, y))
            .find(|o| *o != Ordering::Equal)
            .unwrap_or_else(|| pre_a.len().cmp(&pre_b.len())),
    }
}

/// `1.2.3`, `v1.2`, `1.2.3-rc1`: two or more numeric parts, optionally a suffix.
pub fn is_version(raw: &str) -> bool {
    let core = raw.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next().unwrap_or_default();
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() >= 2 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The first `v?major.minor.patch[.more]` in `input`, with its prerelease if it has one.
pub fn extract_semver(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    for i in 0..bytes.len() {
        if !bytes[i].is_ascii_digit() {
            continue;
        }
        // Only start at a boundary (not mid-word like `py3.12`), or right after 'v'/'V'.
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() && !matches!(bytes[i - 1], b'v' | b'V') {
            continue;
        }
        let mut end = i;
        let mut dots = 0usize;
        while end < bytes.len() {
            let b = bytes[end];
            if b.is_ascii_digit() {
                end += 1;
            } else if b == b'.' && end + 1 < bytes.len() && bytes[end + 1].is_ascii_digit() {
                dots += 1;
                end += 1;
            } else {
                break;
            }
        }
        if dots >= 2 {
            let pre = prerelease(&input[end..]).map_or_else(String::new, |p| format!("-{p}"));
            return Some(format!("{}{pre}", &input[i..end]));
        }
    }
    None
}

/// The prerelease at the start of `rest`, the text after a version's numbers: SemVer
/// (`-rc.1`) as written, or PEP 440 (`rc1`, `.dev3`) as `rc.1`, `dev.3`. Build metadata
/// and words such as `-arm64` or `.post1` are not previews.
fn prerelease(rest: &str) -> Option<String> {
    let semver = rest.strip_prefix('-');
    let tail = semver.unwrap_or_else(|| rest.strip_prefix(['.', '_']).unwrap_or(rest));
    let word: String = tail.chars().take_while(char::is_ascii_alphabetic).collect();
    let known = ["a", "b", "alpha", "beta", "rc", "pre", "preview", "dev", "nightly"];
    if !known.contains(&word.to_ascii_lowercase().as_str()) {
        return None;
    }
    if semver.is_some() {
        let end = tail
            .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-'))
            .unwrap_or(tail.len());
        return Some(tail[..end].trim_end_matches(['.', '-']).to_string());
    }
    let number: String = tail[word.len()..].chars().take_while(char::is_ascii_digit).collect();
    Some(if number.is_empty() { word } else { format!("{word}.{number}") })
}

/// The trimmed `<string>` value that directly follows `key` in an XML property list.
pub fn plist_string(plist: &str, key: &str) -> Option<String> {
    let (_, after) = plist.split_once(&format!("<key>{key}</key>"))?;
    let value = after.trim_start().strip_prefix("<string>")?.split_once("</string>")?.0;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_order_by_semver_prerelease_precedence() {
        // The chain from SemVer 2.0 section 11, then the numeric cases channels rely on.
        let ascending = [
            "1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta", "1.0.0-beta.2",
            "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0", "1.0.1-nightly.9", "1.0.1-nightly.10", "v1.1",
        ];
        for pair in ascending.windows(2) {
            assert_eq!(compare_versions(pair[0], pair[1]), Ordering::Less, "{pair:?}");
            assert_eq!(compare_versions(pair[1], pair[0]), Ordering::Greater, "{pair:?}");
        }
        assert_eq!(compare_versions("1.0.0+build.5", "1.0"), Ordering::Equal);
    }

    // A dropped suffix would let a preview engine pass as the release it precedes.
    #[test]
    fn extraction_keeps_the_prerelease_that_orders_a_preview_below_its_release() {
        for (raw, found) in [
            ("v0.9.0-rc.1", "0.9.0-rc.1"),
            ("engine, version 0.9.0rc2.", "0.9.0-rc.2"),
            ("0.9.0.dev3+g1a2b", "0.9.0-dev.3"),
            ("0.9.0b1", "0.9.0-b.1"),
            ("0.9.0-beta", "0.9.0-beta"),
            ("v0.8.5-arm64", "0.8.5"),
            ("0.8.5.post1", "0.8.5"),
            ("0.8.6.4", "0.8.6.4"),
        ] {
            assert_eq!(extract_semver(raw).as_deref(), Some(found), "{raw}");
        }
    }
}
