pub const PROTOCOL_VERSION: u32 = 2;

/// `(tag, bundle)`: the elements a sibling of the Study Kit owns. A page that never uses one never
/// loads its bundle. `scripts/build-assets.mjs` generates the kit's copy, so keep one row per line.
pub const LAZY_ELEMENTS: &[(&str, &str)] = &[
    ("didactum-solve", "solve"),
    ("didactum-scratchpad", "solve"),
    ("didactum-test", "solve"),
    ("didactum-lab", "labs"),
];

/// Strict offline sandbox flags — no `allow-same-origin`, no popups escaping sandbox.
pub const SANDBOX_FLAGS: &str = "allow-scripts allow-forms allow-modals allow-downloads";

pub mod limits {
    pub const SLUG_MAX: usize = 80;
    pub const TITLE_MAX: usize = 160;
    pub const SUMMARY_MAX: usize = 600;
    pub const TAG_MAX: usize = 48;
    pub const TAGS_PER_EXPLAINER: usize = 20;
    pub const STATE_BYTES: usize = 512 * 1024;
    pub const STORE_KEYS: usize = 5_000;
    pub const STORE_VALUE_BYTES: usize = 32 * 1024;
    pub const FILE_BYTES: u64 = 128 * 1024 * 1024;
    pub const FILES_PER_EXPLAINER: usize = 128;
    pub const VERSION_BYTES: u64 = 256 * 1024 * 1024;
    pub const ATTACHMENT_BYTES: u64 = 64 * 1024 * 1024;
    pub const JSON_DEPTH: usize = 24;
    pub const JSON_KEYS: usize = 4_000;
    pub const MAX_TOOL_TURNS: usize = 8;
}

pub mod local_engine_defaults {
    pub const DEFAULT_HOST: &str = "127.0.0.1";
    pub const DEFAULT_PORT: u16 = 18420;
    pub const DEFAULT_MAX_TOKENS: u32 = 24_576;
    pub const DEFAULT_TEMPERATURE: f32 = 0.6;
}

/// The one registry of file types: what is study material, and the MIME type of everything the
/// app reads or serves. `scripts/build-assets.mjs` generates `web/src/lib/files.generated.ts`
/// from it, so keep one row per line.
pub mod files {
    pub const DOCX_MIME: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
    pub const PPTX_MIME: &str = "application/vnd.openxmlformats-officedocument.presentationml.presentation";

    /// How a file is studied. `Asset` files are served, never studied.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FileKind {
        Image,
        Pdf,
        Docx,
        Pptx,
        Text,
        Deck,
        Asset,
    }

    /// Declared types, beyond `text/*`, that are read as text.
    pub const TEXT_MIME_ALIASES: &[&str] = &[
        "application/json",
        "application/xml",
        "application/javascript",
        "application/typescript",
        "application/x-yaml",
        "application/toml",
        "application/sql",
    ];

    /// `(extension, Content-Type, kind)`.
    #[rustfmt::skip]
    pub const FILE_TYPES: &[(&str, &str, FileKind)] = &[
        ("png", "image/png", FileKind::Image),
        ("jpg", "image/jpeg", FileKind::Image),
        ("jpeg", "image/jpeg", FileKind::Image),
        ("heic", "image/heic", FileKind::Image),
        ("heif", "image/heif", FileKind::Image),
        ("webp", "image/webp", FileKind::Image),
        ("gif", "image/gif", FileKind::Image),
        ("tif", "image/tiff", FileKind::Image),
        ("tiff", "image/tiff", FileKind::Image),
        ("bmp", "image/bmp", FileKind::Image),
        ("pdf", "application/pdf", FileKind::Pdf),
        ("docx", DOCX_MIME, FileKind::Docx),
        ("apkg", "application/vnd.anki.apkg", FileKind::Deck),
        ("pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation", FileKind::Pptx),
        ("md", "text/markdown; charset=utf-8", FileKind::Text),
        ("markdown", "text/markdown; charset=utf-8", FileKind::Text),
        ("csv", "text/csv; charset=utf-8", FileKind::Text),
        ("tsv", "text/tab-separated-values; charset=utf-8", FileKind::Text),
        ("json", "application/json; charset=utf-8", FileKind::Text),
        ("jsonl", "application/json; charset=utf-8", FileKind::Text),
        ("ipynb", "application/json; charset=utf-8", FileKind::Text),
        ("html", "text/html; charset=utf-8", FileKind::Text),
        ("htm", "text/html; charset=utf-8", FileKind::Text),
        ("css", "text/css; charset=utf-8", FileKind::Text),
        ("xml", "application/xml; charset=utf-8", FileKind::Text),
        ("js", "text/javascript; charset=utf-8", FileKind::Text),
        ("mjs", "text/javascript; charset=utf-8", FileKind::Text),
        ("cjs", "text/javascript; charset=utf-8", FileKind::Text),
        ("txt", "text/plain; charset=utf-8", FileKind::Text),
        ("yaml", "text/plain; charset=utf-8", FileKind::Text),
        ("yml", "text/plain; charset=utf-8", FileKind::Text),
        ("toml", "text/plain; charset=utf-8", FileKind::Text),
        ("tex", "text/plain; charset=utf-8", FileKind::Text),
        ("py", "text/plain; charset=utf-8", FileKind::Text),
        ("ts", "text/plain; charset=utf-8", FileKind::Text),
        ("tsx", "text/plain; charset=utf-8", FileKind::Text),
        ("jsx", "text/plain; charset=utf-8", FileKind::Text),
        ("rs", "text/plain; charset=utf-8", FileKind::Text),
        ("go", "text/plain; charset=utf-8", FileKind::Text),
        ("java", "text/plain; charset=utf-8", FileKind::Text),
        ("kt", "text/plain; charset=utf-8", FileKind::Text),
        ("swift", "text/plain; charset=utf-8", FileKind::Text),
        ("c", "text/plain; charset=utf-8", FileKind::Text),
        ("h", "text/plain; charset=utf-8", FileKind::Text),
        ("cc", "text/plain; charset=utf-8", FileKind::Text),
        ("cpp", "text/plain; charset=utf-8", FileKind::Text),
        ("hpp", "text/plain; charset=utf-8", FileKind::Text),
        ("m", "text/plain; charset=utf-8", FileKind::Text),
        ("mm", "text/plain; charset=utf-8", FileKind::Text),
        ("cs", "text/plain; charset=utf-8", FileKind::Text),
        ("rb", "text/plain; charset=utf-8", FileKind::Text),
        ("php", "text/plain; charset=utf-8", FileKind::Text),
        ("sh", "text/plain; charset=utf-8", FileKind::Text),
        ("bash", "text/plain; charset=utf-8", FileKind::Text),
        ("zsh", "text/plain; charset=utf-8", FileKind::Text),
        ("sql", "text/plain; charset=utf-8", FileKind::Text),
        ("r", "text/plain; charset=utf-8", FileKind::Text),
        ("jl", "text/plain; charset=utf-8", FileKind::Text),
        ("lua", "text/plain; charset=utf-8", FileKind::Text),
        ("scala", "text/plain; charset=utf-8", FileKind::Text),
        ("hs", "text/plain; charset=utf-8", FileKind::Text),
        ("ml", "text/plain; charset=utf-8", FileKind::Text),
        ("log", "text/plain; charset=utf-8", FileKind::Text),
        ("svg", "image/svg+xml", FileKind::Asset),
        ("avif", "image/avif", FileKind::Asset),
        ("ico", "image/x-icon", FileKind::Asset),
        ("woff", "font/woff", FileKind::Asset),
        ("woff2", "font/woff2", FileKind::Asset),
        ("ttf", "font/ttf", FileKind::Asset),
        ("otf", "font/otf", FileKind::Asset),
        ("mp3", "audio/mpeg", FileKind::Asset),
        ("m4a", "audio/mp4", FileKind::Asset),
        ("wav", "audio/wav", FileKind::Asset),
        ("ogg", "audio/ogg", FileKind::Asset),
        ("mp4", "video/mp4", FileKind::Asset),
        ("webm", "video/webm", FileKind::Asset),
        ("wasm", "application/wasm", FileKind::Asset),
    ];

    fn row(name: &str) -> Option<&'static (&'static str, &'static str, FileKind)> {
        let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
        let (_, ext) = file.rsplit_once('.')?;
        FILE_TYPES.iter().find(|(e, _, _)| ext.eq_ignore_ascii_case(e))
    }

    /// The `Content-Type` to serve `name` with.
    pub fn content_type(name: &str) -> &'static str {
        row(name).map_or("application/octet-stream", |(_, content_type, _)| content_type)
    }

    /// The bare MIME type of `name`, when its extension is registered.
    pub fn mime_type(name: &str) -> Option<&'static str> {
        row(name).map(|(_, content_type, _)| content_type.split(';').next().unwrap_or(content_type))
    }

    /// The image MIME type the first bytes declare, whatever the file is called.
    pub fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
        const MAGIC: &[(&[u8], &str)] = &[
            (b"\x89PNG\r\n\x1a\n", "image/png"),
            (&[0xFF, 0xD8, 0xFF], "image/jpeg"),
            (b"GIF8", "image/gif"),
            (b"II*\0", "image/tiff"),
            (b"MM\0*", "image/tiff"),
            (b"BM", "image/bmp"),
        ];
        if let Some((_, mime)) = MAGIC.iter().find(|(magic, _)| bytes.starts_with(magic)) {
            return Some(mime);
        }
        if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
            return Some("image/webp");
        }
        if bytes.get(4..8) != Some(b"ftyp") {
            return None;
        }
        match bytes.get(8..12)? {
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"hevm" | b"hevs" => Some("image/heic"),
            b"mif1" | b"msf1" => Some("image/heif"),
            _ => None,
        }
    }

    /// The kind of study material `name` is, if any.
    pub fn study_kind(name: &str) -> Option<FileKind> {
        row(name).map(|(_, _, kind)| *kind).filter(|kind| *kind != FileKind::Asset)
    }
}
