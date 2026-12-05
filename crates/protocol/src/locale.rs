//! The twelve languages Didactum speaks, and how any language name or tag maps onto them.

/// One supported language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Locale {
    /// BCP 47 tag, as `<html lang>` and the UI dictionaries spell it.
    pub code: &'static str,
    /// The language's name in itself.
    pub native: &'static str,
    /// The language's name in English, for prompts and logs.
    pub english: &'static str,
    pub rtl: bool,
}

impl Locale {
    pub const fn dir(&self) -> &'static str {
        if self.rtl {
            "rtl"
        } else {
            "ltr"
        }
    }
}

const fn ltr(code: &'static str, native: &'static str, english: &'static str) -> Locale {
    Locale { code, native, english, rtl: false }
}

pub const LOCALES: [Locale; 12] = [
    ltr("en", "English", "English"),
    ltr("es", "Español", "Spanish"),
    ltr("zh-Hans", "简体中文", "Simplified Chinese"),
    ltr("hi", "हिन्दी", "Hindi"),
    Locale { code: "ar", native: "العربية", english: "Arabic", rtl: true },
    ltr("fr", "Français", "French"),
    ltr("pt", "Português", "Portuguese"),
    ltr("de", "Deutsch", "German"),
    ltr("ja", "日本語", "Japanese"),
    ltr("ko", "한국어", "Korean"),
    ltr("ru", "Русский", "Russian"),
    ltr("id", "Bahasa Indonesia", "Indonesian"),
];

pub const DEFAULT_LOCALE: Locale = LOCALES[0];

/// The supported locale a tag (`pt-BR`, `zh_CN`), an English name (`Spanish`) or a
/// native name (`日本語`) names. `None` when it names none of the twelve.
pub fn match_locale(raw: &str) -> Option<Locale> {
    let lower = raw.trim().replace('_', "-").to_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.starts_with("zh") || matches!(lower.as_str(), "chinese" | "mandarin" | "中文" | "汉语" | "普通话") {
        return Some(LOCALES[2]);
    }
    let base = lower.split('-').next().unwrap_or_default();
    LOCALES.iter().copied().find(|l| {
        l.code.eq_ignore_ascii_case(base)
            || l.english.to_lowercase() == lower
            || l.native.to_lowercase() == lower
            || (l.code == "id" && matches!(lower.as_str(), "bahasa" | "indonesia"))
            || (l.code == "pt" && lower == "brazilian portuguese")
    })
}

/// Like [`match_locale`], falling back to English.
pub fn resolve_locale(raw: &str) -> Locale {
    match_locale(raw).unwrap_or(DEFAULT_LOCALE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_tags_resolve_to_the_twelve() {
        for (raw, code) in [
            ("English", "en"),
            ("ar", "ar"),
            ("ar-EG", "ar"),
            ("Arabic", "ar"),
            ("العربية", "ar"),
            ("pt-BR", "pt"),
            ("zh_CN", "zh-Hans"),
            ("zh-Hant", "zh-Hans"),
            ("Mandarin", "zh-Hans"),
            ("日本語", "ja"),
            ("bahasa indonesia", "id"),
        ] {
            assert_eq!(resolve_locale(raw).code, code, "{raw}");
        }
        assert_eq!(match_locale("Klingon"), None);
        assert_eq!(resolve_locale("").code, "en");
        assert_eq!(resolve_locale("ar").dir(), "rtl");
        assert_eq!(LOCALES.iter().filter(|l| l.rtl).count(), 1);
    }
}
