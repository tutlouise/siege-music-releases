//! Fonts: Windows' own Segoe UI for text and Segoe Fluent Icons (or MDL2 Assets) for
//! the player buttons, memory-mapped from C:\Windows\Fonts. A mapped file is shared
//! with every other program and costs this process (almost) no memory of its own.
//! Songs titled in other scripts (Japanese, Korean, Chinese, Thai, Indic, symbols)
//! find a system font that has them, mapped the same way, only when first needed.
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use egui::epaint::text::{FallbackRequest, FontInsert, FontPriority, InsertFontFamily};
use egui::{FontData, FontDefinitions, FontFamily, FontProvider};

static HAVE_ICONS: AtomicBool = AtomicBool::new(false);

/// Whether the icon font was found (else buttons use short text).
pub fn have_icons() -> bool {
    HAVE_ICONS.load(Ordering::Relaxed)
}

pub fn icons() -> FontFamily {
    FontFamily::Name("icons".into())
}

/// Segoe UI Semibold: titles (YouTube's medium weight).
pub fn medium() -> FontFamily {
    FontFamily::Name("medium".into())
}

/// Segoe UI Bold: page headings.
pub fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

fn fonts_dir() -> PathBuf {
    std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("Fonts")
}

fn map(name: &str) -> Option<egui::epaint::text::Blob> {
    let f = std::fs::File::open(fonts_dir().join(name)).ok()?;
    // SAFETY: system font files are not modified while Windows runs.
    let m = unsafe { memmap2::Mmap::map(&f) }.ok()?;
    Some(Arc::new(m))
}

pub fn install(ctx: &egui::Context) {
    let mut defs = FontDefinitions::empty();
    let ui = match map("segoeui.ttf") {
        Some(b) => FontData::from_blob(b, 0),
        None => FontData::from_static(epaint_default_fonts::UBUNTU_LIGHT),
    };
    defs.font_data.insert("ui".into(), Arc::new(ui));
    defs.families.insert(FontFamily::Proportional, vec!["ui".into()]);
    defs.families.insert(FontFamily::Monospace, vec!["ui".into()]);
    for (family, file) in [(medium(), "seguisb.ttf"), (bold(), "segoeuib.ttf")] {
        let FontFamily::Name(name) = &family else { continue };
        match map(file) {
            Some(b) => {
                defs.font_data.insert(name.to_string(), Arc::new(FontData::from_blob(b, 0)));
                defs.families.insert(family.clone(), vec![name.to_string(), "ui".into()]);
            }
            None => {
                defs.families.insert(family.clone(), vec!["ui".into()]);
            }
        }
    }
    match map("SegoeIcons.ttf").or_else(|| map("segmdl2.ttf")) {
        Some(b) => {
            defs.font_data.insert("icons".into(), Arc::new(FontData::from_blob(b, 0)));
            defs.families.insert(icons(), vec!["icons".into(), "ui".into()]);
            HAVE_ICONS.store(true, Ordering::Relaxed);
        }
        None => {
            defs.families.insert(icons(), vec!["ui".into()]);
        }
    }
    ctx.set_fonts(defs);
    ctx.add_font_provider(Arc::new(SystemFallback::default()));
}

/// Fonts tried, in order, for characters Segoe UI lacks: (file, face index).
const FALLBACKS: &[(&str, u32)] = &[
    ("seguisym.ttf", 0),
    ("YuGothR.ttc", 0),
    ("msyh.ttc", 0),
    ("malgun.ttf", 0),
    ("Nirmala.ttc", 0),
    ("Nirmala.ttf", 0),
    ("leelawui.ttf", 0),
    ("ebrima.ttf", 0),
    ("seguiemj.ttf", 0),
    ("msgothic.ttc", 0),
    ("simsun.ttc", 0),
];

#[derive(Default)]
struct SystemFallback {
    mapped: Mutex<Vec<Option<Option<egui::epaint::text::Blob>>>>,
}

impl FontProvider for SystemFallback {
    fn font_for(&self, req: &FallbackRequest<'_>) -> Option<FontInsert> {
        use skrifa::MetadataProvider as _;
        let ch = req.cluster.chars().next()?;
        let mut mapped = self.mapped.lock().unwrap();
        if mapped.is_empty() {
            mapped.resize(FALLBACKS.len(), None);
        }
        for (i, (file, index)) in FALLBACKS.iter().enumerate() {
            let blob = mapped[i].get_or_insert_with(|| map(file)).clone();
            let Some(blob) = blob else { continue };
            let has = skrifa::FontRef::from_index((*blob).as_ref(), *index).is_ok_and(|f| f.charmap().map(ch).is_some());
            if has {
                return Some(FontInsert {
                    name: (*file).to_string(),
                    data: FontData::from_blob(blob, *index),
                    families: vec![InsertFontFamily { family: req.family.clone(), priority: FontPriority::Lowest }],
                });
            }
        }
        None
    }
}
