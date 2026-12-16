//! Typed settings for the engine / parser switches.
//!
//! Every switch is a named `#[repr(u8)]` mode instead of a raw
//! `AtomicU8`/`AtomicBool` matched on magic strings at each use site
//! (the numeric tags are the C ABI contract). A string is parsed exactly
//! once at the boundary, and the rest of the core works with typed
//! values.

use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// A mode that can round-trip through its numeric C tag and its CLI tag.
///
/// `code`/`from_code` are the numeric ABI representation; `tag`/
/// `from_tag` are the human/CLI representation. Both directions are
/// explicit matches (no `as` casts), so adding a variant is a compile
/// error until every mapping is updated.
pub(crate) trait Mode: Copy + Default + Send + Sync + 'static {
    fn code(self) -> u8;
    fn from_code(code: u8) -> Option<Self>;
    /// Reverse of `from_tag`; used by tests and diagnostics.
    #[allow(dead_code)]
    fn tag(self) -> &'static str;
    fn from_tag(tag: &str) -> Option<Self>;
}

/// Parse a CLI/ABI tag. `auto` is a shared alias for "the kind's
/// default mode", so every switch accepts it without repeating the
/// variant in each enum.
pub(crate) fn parse<M: Mode>(tag: &str) -> Option<M> {
    match tag {
        "auto" => Some(M::default()),
        other => M::from_tag(other),
    }
}

/// A typed atomic mode slot. `get` never panics on a corrupted value:
/// it falls back to the mode's default (tag 0).
pub(crate) struct AtomicMode<M: Mode> {
    bits: AtomicU8,
    _marker: PhantomData<M>,
}

impl<M: Mode> AtomicMode<M> {
    pub(crate) const fn new() -> Self {
        Self {
            bits: AtomicU8::new(0),
            _marker: PhantomData,
        }
    }

    pub(crate) fn get(&self) -> M {
        M::from_code(self.bits.load(Ordering::Relaxed)).unwrap_or_default()
    }

    pub(crate) fn set(&self, mode: M) {
        self.bits.store(mode.code(), Ordering::Relaxed);
    }
}

macro_rules! mode_enum {
    (
        $(#[$meta:meta])*
        $name:ident {
            $($variant:ident = $code:literal => $tag:literal),+ $(,)?
        }
        default $default:ident
    ) => {
        $(#[$meta])*
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name {
            $($variant = $code),+
        }

        impl Default for $name {
            fn default() -> Self {
                Self::$default
            }
        }

        impl TryFrom<u8> for $name {
            type Error = u8;

            fn try_from(code: u8) -> Result<Self, Self::Error> {
                match code {
                    $($code => Ok(Self::$variant),)+
                    other => Err(other),
                }
            }
        }

        impl From<$name> for u8 {
            fn from(mode: $name) -> u8 {
                match mode {
                    $($name::$variant => $code),+
                }
            }
        }

        impl $name {
            /// Reverse of `from_tag`; used by tests and diagnostics.
            #[allow(dead_code)]
            pub(crate) fn tag(self) -> &'static str {
                match self {
                    $(Self::$variant => $tag),+
                }
            }

            pub(crate) fn from_tag(tag: &str) -> Option<Self> {
                match tag {
                    $($tag => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }

        impl Mode for $name {
            fn code(self) -> u8 {
                u8::from(self)
            }

            fn from_code(code: u8) -> Option<Self> {
                Self::try_from(code).ok()
            }

            fn tag(self) -> &'static str {
                $name::tag(self)
            }

            fn from_tag(tag: &str) -> Option<Self> {
                $name::from_tag(tag)
            }
        }
    };
}

mode_enum! {
    /// Speech engine selection: `auto` prefers a host engine, then the
    /// Apple analyzer shim, then the classic recognizer.
    SpeechEngineMode {
        Auto = 0 => "auto",
        Analyzer = 1 => "analyzer",
        Classic = 2 => "classic",
    }
    default Auto
}

mode_enum! {
    /// OCR engine selection: `auto`/`document` use the document shim,
    /// `classic` goes straight to the line-based recognizers.
    OcrEngineMode {
        Auto = 0 => "auto",
        Document = 1 => "document",
        Classic = 2 => "classic",
    }
    default Auto
}

mode_enum! {
    /// Rich-text readers: AppKit/Contacts system APIs vs pure Rust.
    RichTextEngine {
        Native = 0 => "native",
        Rust = 1 => "rust",
    }
    default Native
}

mode_enum! {
    /// PDF text layer: PDFKit first vs lopdf text only.
    PdfParserEngine {
        Pdfkit = 0 => "pdfkit",
        Text = 1 => "text",
    }
    default Pdfkit
}

mode_enum! {
    /// Video inputs: embedded captions first vs always transcribe.
    VideoParserEngine {
        Captions = 0 => "captions",
        Transcribe = 1 => "transcribe",
    }
    default Captions
}

mode_enum! {
    /// Extension routing: magic/UTType sniffing vs the filename only.
    DetectEngine {
        Auto = 0 => "auto",
        Extension = 1 => "extension",
    }
    default Auto
}

mode_enum! {
    /// Unknown/binary fallback: Spotlight text vs a readable preview.
    UnknownEngine {
        Spotlight = 0 => "spotlight",
        Preview = 1 => "preview",
    }
    default Spotlight
}

mode_enum! {
    /// User-facing file categories (Settings toggles).
    Category {
        Document = 0 => "document",
        Image = 1 => "image",
        Audio = 2 => "audio",
        Archive = 3 => "archive",
        Text = 4 => "text",
        Data = 5 => "data",
    }
    default Data
}

impl Category {
    pub(crate) const COUNT: usize = 6;

    fn index(self) -> usize {
        match self {
            Self::Document => 0,
            Self::Image => 1,
            Self::Audio => 2,
            Self::Archive => 3,
            Self::Text => 4,
            Self::Data => 5,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Document => "Document",
            Self::Image => "Image",
            Self::Audio => "Audio/video",
            Self::Archive => "Archive",
            Self::Text => "Text/code",
            Self::Data => "Data",
        }
    }
}

/// What a path is, for icons/labels/previews in every frontend.
///
/// The numeric tags are frozen C ABI values (`MD_KIND_*` in
/// `markdownify.h`); `code`/`from_code` and `tag`/`from_tag` are explicit
/// matches so adding a variant fails to compile until the C contract is
/// updated. Kept separate from [`Category`] (the Settings toggles):
/// a CSV is `Spreadsheet` kind but `Data` category.
#[repr(i32)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileKind {
    Text = 0,
    Markup = 1,
    Data = 2,
    Document = 3,
    Spreadsheet = 4,
    Slides = 5,
    Image = 6,
    Audio = 7,
    Video = 8,
    Archive = 9,
    Database = 10,
    Folder = 11,
    #[default]
    Other = 12,
}

impl FileKind {
    pub const ALL: [Self; 13] = [
        Self::Text,
        Self::Markup,
        Self::Data,
        Self::Document,
        Self::Spreadsheet,
        Self::Slides,
        Self::Image,
        Self::Audio,
        Self::Video,
        Self::Archive,
        Self::Database,
        Self::Folder,
        Self::Other,
    ];

    /// Frozen numeric ABI tag (`MD_KIND_*`).
    pub fn code(self) -> i32 {
        match self {
            Self::Text => 0,
            Self::Markup => 1,
            Self::Data => 2,
            Self::Document => 3,
            Self::Spreadsheet => 4,
            Self::Slides => 5,
            Self::Image => 6,
            Self::Audio => 7,
            Self::Video => 8,
            Self::Archive => 9,
            Self::Database => 10,
            Self::Folder => 11,
            Self::Other => 12,
        }
    }

    pub fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::Text),
            1 => Some(Self::Markup),
            2 => Some(Self::Data),
            3 => Some(Self::Document),
            4 => Some(Self::Spreadsheet),
            5 => Some(Self::Slides),
            6 => Some(Self::Image),
            7 => Some(Self::Audio),
            8 => Some(Self::Video),
            9 => Some(Self::Archive),
            10 => Some(Self::Database),
            11 => Some(Self::Folder),
            12 => Some(Self::Other),
            _ => None,
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Markup => "markup",
            Self::Data => "data",
            Self::Document => "document",
            Self::Spreadsheet => "spreadsheet",
            Self::Slides => "slides",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Archive => "archive",
            Self::Database => "database",
            Self::Folder => "folder",
            Self::Other => "other",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "text" => Some(Self::Text),
            "markup" => Some(Self::Markup),
            "data" => Some(Self::Data),
            "document" => Some(Self::Document),
            "spreadsheet" => Some(Self::Spreadsheet),
            "slides" => Some(Self::Slides),
            "image" => Some(Self::Image),
            "audio" => Some(Self::Audio),
            "video" => Some(Self::Video),
            "archive" => Some(Self::Archive),
            "database" => Some(Self::Database),
            "folder" => Some(Self::Folder),
            "other" => Some(Self::Other),
            _ => None,
        }
    }
}

/// Which engine produced (or is producing) a job's text. The numeric
/// tags are frozen C ABI values (`MD_ENGINE_*` in `markdownify.h`);
/// `code`/`from_code` are explicit matches so adding a variant fails to
/// compile until the C contract is updated.
#[repr(i32)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EngineKind {
    #[default]
    None = 0,
    Ocr = 1,
    Speech = 2,
    Captions = 3,
    RichText = 4,
    Contacts = 5,
    Text = 6,
    PdfText = 7,
    PdfRender = 8,
    Other = 9,
}

impl EngineKind {
    pub const ALL: [Self; 10] = [
        Self::None,
        Self::Ocr,
        Self::Speech,
        Self::Captions,
        Self::RichText,
        Self::Contacts,
        Self::Text,
        Self::PdfText,
        Self::PdfRender,
        Self::Other,
    ];

    /// Frozen numeric ABI tag (`MD_ENGINE_*`).
    pub fn code(self) -> i32 {
        match self {
            Self::None => 0,
            Self::Ocr => 1,
            Self::Speech => 2,
            Self::Captions => 3,
            Self::RichText => 4,
            Self::Contacts => 5,
            Self::Text => 6,
            Self::PdfText => 7,
            Self::PdfRender => 8,
            Self::Other => 9,
        }
    }

    pub fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::None),
            1 => Some(Self::Ocr),
            2 => Some(Self::Speech),
            3 => Some(Self::Captions),
            4 => Some(Self::RichText),
            5 => Some(Self::Contacts),
            6 => Some(Self::Text),
            7 => Some(Self::PdfText),
            8 => Some(Self::PdfRender),
            9 => Some(Self::Other),
            _ => None,
        }
    }
}

/// Coarse job phase, derived in the core from state and engine events.
/// The numeric tags are frozen C ABI values (`MD_PHASE_*` in
/// `markdownify.h`); hosts map them to localized labels.
#[repr(i32)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JobPhase {
    #[default]
    Queued = 0,
    Running = 1,
    Ocr = 2,
    Speech = 3,
    Captions = 4,
    /// Host-only/reserved: the core never emits it (a host doing its
    /// own AI reflow step may display it).
    Reflow = 5,
    Done = 6,
    Failed = 7,
    Cancelled = 8,
}

impl JobPhase {
    pub const ALL: [Self; 9] = [
        Self::Queued,
        Self::Running,
        Self::Ocr,
        Self::Speech,
        Self::Captions,
        Self::Reflow,
        Self::Done,
        Self::Failed,
        Self::Cancelled,
    ];

    /// Frozen numeric ABI tag (`MD_PHASE_*`).
    pub fn code(self) -> i32 {
        match self {
            Self::Queued => 0,
            Self::Running => 1,
            Self::Ocr => 2,
            Self::Speech => 3,
            Self::Captions => 4,
            Self::Reflow => 5,
            Self::Done => 6,
            Self::Failed => 7,
            Self::Cancelled => 8,
        }
    }

    pub fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::Queued),
            1 => Some(Self::Running),
            2 => Some(Self::Ocr),
            3 => Some(Self::Speech),
            4 => Some(Self::Captions),
            5 => Some(Self::Reflow),
            6 => Some(Self::Done),
            7 => Some(Self::Failed),
            8 => Some(Self::Cancelled),
            _ => None,
        }
    }
}

mode_enum! {
    /// Enrichment toggles, keyed by the format family they apply to.
    EnrichmentFormat {
        Pdf = 0 => "pdf",
        Office = 1 => "office",
        PdfMeta = 2 => "pdfmeta",
        Media = 3 => "media",
    }
    default Pdf
}

impl EnrichmentFormat {
    pub(crate) const COUNT: usize = 4;

    fn index(self) -> usize {
        match self {
            Self::Pdf => 0,
            Self::Office => 1,
            Self::PdfMeta => 2,
            Self::Media => 3,
        }
    }

    /// Map a routed file extension to the enrichment family that
    /// governs it, if any.
    pub(crate) fn for_extension(ext: &str) -> Option<Self> {
        match ext {
            "pdf" => Some(Self::Pdf),
            "pdfmeta" => Some(Self::PdfMeta),
            "media" => Some(Self::Media),
            "pptx" | "docx" | "xlsx" | "epub" | "odt" | "ods" | "odp" => Some(Self::Office),
            _ => None,
        }
    }
}

/// Per-category enable flags, indexed by [`Category`].
pub(crate) struct CategoryFlags([AtomicBool; Category::COUNT]);

impl CategoryFlags {
    pub(crate) const fn new() -> Self {
        Self([const { AtomicBool::new(true) }; Category::COUNT])
    }

    pub(crate) fn get(&self, category: Category) -> bool {
        self.0[category.index()].load(Ordering::Relaxed)
    }

    pub(crate) fn set(&self, category: Category, enabled: bool) {
        self.0[category.index()].store(enabled, Ordering::Relaxed);
    }
}

/// Per-format enrichment flags, indexed by [`EnrichmentFormat`].
pub(crate) struct EnrichmentFlags([AtomicBool; EnrichmentFormat::COUNT]);

impl EnrichmentFlags {
    pub(crate) const fn new() -> Self {
        Self([const { AtomicBool::new(true) }; EnrichmentFormat::COUNT])
    }

    pub(crate) fn get(&self, format: EnrichmentFormat) -> bool {
        self.0[format.index()].load(Ordering::Relaxed)
    }

    pub(crate) fn set(&self, format: EnrichmentFormat, enabled: bool) {
        self.0[format.index()].store(enabled, Ordering::Relaxed);
    }
}
