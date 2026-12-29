//! Native font loading.
//!
//! egui ships a bundled sans that looks the same everywhere, which is exactly
//! the problem: on macOS it reads as "not a Mac app", and text weight and
//! spacing sit slightly wrong next to every other window on the desktop. Remu
//! loads the platform's own UI font at runtime instead, so it renders in SF Pro
//! on macOS, Segoe UI on Windows, and whatever the distribution ships on Linux.
//!
//! These files are *read from the OS*, never vendored, so no proprietary font
//! is redistributed with the binary. When nothing on the list is present the
//! bundled fallback is kept and [`Report::using_fallback`] says so.

use std::sync::{Arc, OnceLock};

use egui::epaint::text::VariationCoords;
use egui::{FontData, FontDefinitions, FontFamily};

/// Candidate UI fonts, best first.
#[cfg(target_os = "macos")]
const UI_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/SFNS.ttf",
    "/System/Library/Fonts/Helvetica.ttc",
];

#[cfg(target_os = "windows")]
const UI_CANDIDATES: &[&str] = &[
    r"C:\Windows\Fonts\segoeuivf.ttf",
    r"C:\Windows\Fonts\segoeui.ttf",
    r"C:\Windows\Fonts\arial.ttf",
];

#[cfg(all(unix, not(target_os = "macos")))]
const UI_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
    "/usr/share/fonts/TTF/Inter-Regular.ttf",
    "/usr/share/fonts/cantarell/Cantarell-VF.otf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/noto/NotoSans-Regular.ttf",
];

/// The semibold file belonging to a [`UI_CANDIDATES`] face that has no weight
/// axis of its own, by the path of the regular one.
#[cfg(target_os = "macos")]
const SEMIBOLD: &[(&str, &str)] = &[];

#[cfg(target_os = "windows")]
const SEMIBOLD: &[(&str, &str)] = &[
    (
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\seguisb.ttf",
    ),
    (
        r"C:\Windows\Fonts\arial.ttf",
        r"C:\Windows\Fonts\arialbd.ttf",
    ),
];

#[cfg(all(unix, not(target_os = "macos")))]
const SEMIBOLD: &[(&str, &str)] = &[
    (
        "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
        "/usr/share/fonts/truetype/inter/Inter-SemiBold.ttf",
    ),
    (
        "/usr/share/fonts/TTF/Inter-Regular.ttf",
        "/usr/share/fonts/TTF/Inter-SemiBold.ttf",
    ),
    (
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    ),
    (
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
    ),
    (
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/noto/NotoSans-SemiBold.ttf",
    ),
];

/// Candidate monospace fonts, best first. Used for desk IDs, which people read
/// digit by digit and out loud: a tabular, unambiguous face matters more here
/// than anywhere else in the UI.
#[cfg(target_os = "macos")]
const MONO_CANDIDATES: &[&str] = &["/System/Library/Fonts/SFNSMono.ttf"];

#[cfg(target_os = "windows")]
const MONO_CANDIDATES: &[&str] = &[
    r"C:\Windows\Fonts\CascadiaMono.ttf",
    r"C:\Windows\Fonts\consola.ttf",
];

#[cfg(all(unix, not(target_os = "macos")))]
const MONO_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
    "/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
];

/// Which fonts were actually installed, for the About screen and for tests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub ui: Option<String>,
    pub mono: Option<String>,
}

impl Report {
    /// True when neither native font could be loaded and egui's bundled face is
    /// still in use.
    pub fn using_fallback(&self) -> bool {
        self.ui.is_none() && self.mono.is_none()
    }
}

/// The faces the interface is set in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Text,
    /// Buttons, names and headings. egui's own `strong` changes the colour of
    /// text, not its weight.
    Semibold,
    /// Titles: the same weight with the optical size meant for large text.
    Display,
    Mono,
    /// A desk's own ID, where the regular mono looks thin.
    MonoMedium,
    Icons,
    IconsFill,
}

impl Family {
    const NAMED: [Self; 5] = [
        Self::Semibold,
        Self::Display,
        Self::MonoMedium,
        Self::Icons,
        Self::IconsFill,
    ];

    fn bound(self) -> FontFamily {
        match self {
            Self::Text => FontFamily::Proportional,
            Self::Mono => FontFamily::Monospace,
            Self::Semibold => FontFamily::Name("semibold".into()),
            Self::Display => FontFamily::Name("display".into()),
            Self::MonoMedium => FontFamily::Name("mono-medium".into()),
            Self::Icons => FontFamily::Name("icons".into()),
            Self::IconsFill => FontFamily::Name("icons-fill".into()),
        }
    }

    fn fallback(self) -> FontFamily {
        match self {
            Self::Mono | Self::MonoMedium => FontFamily::Monospace,
            _ => FontFamily::Proportional,
        }
    }
}

/// The egui family for `family` in this context.
///
/// egui panics on a family that is not bound, and fonts handed to a context
/// only arrive with its next pass, so the answer comes from what the context
/// has now: the plain face until then.
pub fn family(ctx: &egui::Context, family: Family) -> FontFamily {
    let bound = family.bound();
    if ctx.fonts(|f| f.definitions().families.contains_key(&bound)) {
        bound
    } else {
        family.fallback()
    }
}

/// Installs the best available native fonts into `ctx`.
///
/// Native faces are *prepended* to each family rather than replacing it, so
/// egui's bundled font stays as the last resort for glyphs the system face has
/// no coverage for: emoji in a chat message, say, or Arabic in a filename.
pub fn install(ctx: &egui::Context) -> Report {
    let (defs, report) = definitions();
    ctx.set_fonts(defs.clone());
    report.clone()
}

/// Read once for the life of the process: the macOS face alone is eight
/// megabytes, and every weight of it shares the same bytes.
fn definitions() -> &'static (FontDefinitions, Report) {
    static LOADED: OnceLock<(FontDefinitions, Report)> = OnceLock::new();
    LOADED.get_or_init(|| {
        let mut defs = FontDefinitions::default();
        let mut report = Report::default();
        let bundled_text = defs.families[&FontFamily::Proportional].clone();
        let bundled_mono = defs.families[&FontFamily::Monospace].clone();
        for family in Family::NAMED {
            let fallback = match family.fallback() {
                FontFamily::Monospace => &bundled_mono,
                _ => &bundled_text,
            };
            defs.families.insert(family.bound(), fallback.clone());
        }

        if let Some((path, bytes)) = load_first(UI_CANDIDATES) {
            let bytes: &'static [u8] = bytes.leak();
            // Without an optical size SF is drawn for 28 points, which is what
            // makes it look cramped at 14.
            add(&mut defs, Family::Text, "remu-ui", bytes, 400.0, 17.0);
            let bold = SEMIBOLD
                .iter()
                .find(|(regular, _)| *regular == path)
                .and_then(|(_, bold)| load_first(&[bold]))
                .map_or(bytes, |(_, bold)| bold.leak());
            add(
                &mut defs,
                Family::Semibold,
                "remu-semibold",
                bold,
                600.0,
                17.0,
            );
            add(
                &mut defs,
                Family::Display,
                "remu-display",
                bold,
                600.0,
                28.0,
            );
            report.ui = Some(path);
        }

        if let Some((path, bytes)) = load_first(MONO_CANDIDATES) {
            let bytes: &'static [u8] = bytes.leak();
            add(&mut defs, Family::Mono, "remu-mono", bytes, 400.0, 17.0);
            add(
                &mut defs,
                Family::MonoMedium,
                "remu-mono-medium",
                bytes,
                500.0,
                28.0,
            );
            report.mono = Some(path);
        }

        for (family, key, variant) in [
            (Family::Icons, "remu-icons", egui_phosphor::Variant::Regular),
            (
                Family::IconsFill,
                "remu-icons-fill",
                egui_phosphor::Variant::Fill,
            ),
        ] {
            defs.font_data
                .insert(key.to_owned(), Arc::new(variant.font_data()));
            prepend(&mut defs, family.bound(), key);
        }

        if report.using_fallback() {
            tracing::info!("no native UI font found; using the bundled fallback");
        } else {
            tracing::debug!(ui = ?report.ui, mono = ?report.mono, "loaded native fonts");
        }
        (defs, report)
    })
}

/// Adds one instance of a face. A static font has no axes, and is used as it
/// is: the layout does not depend on the weight.
fn add(
    defs: &mut FontDefinitions,
    family: Family,
    key: &str,
    bytes: &'static [u8],
    weight: f32,
    optical: f32,
) {
    let mut data = FontData::from_static(bytes);
    let mut coords = VariationCoords::default();
    for axis in data.variation_axes() {
        let wanted = match &axis.tag.to_be_bytes() {
            b"wght" => weight,
            b"opsz" => optical,
            _ => continue,
        };
        coords.push(axis.tag, axis.range.clamp(wanted));
    }
    data.tweak.coords = coords;
    defs.font_data.insert(key.to_owned(), Arc::new(data));
    prepend(defs, family.bound(), key);
}

fn prepend(defs: &mut FontDefinitions, family: FontFamily, key: &str) {
    defs.families
        .entry(family)
        .or_default()
        .insert(0, key.to_owned());
}

/// Reads the first candidate that exists. A font present but unreadable (a
/// permissions quirk, a file being replaced by an OS update) is skipped rather
/// than fatal — the next candidate, or the bundled fallback, still renders.
fn load_first(candidates: &[&str]) -> Option<(String, Vec<u8>)> {
    for path in candidates {
        match std::fs::read(path) {
            Ok(bytes) if !bytes.is_empty() => return Some(((*path).to_owned(), bytes)),
            Ok(_) => tracing::debug!(path, "font file is empty; skipping"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => tracing::debug!(path, %err, "could not read font; skipping"),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_candidate_list_yields_no_font_rather_than_panicking() {
        assert!(load_first(&["/definitely/not/a/font.ttf"]).is_none());
        assert!(load_first(&[]).is_none());
    }

    #[test]
    fn skips_an_unreadable_candidate_and_takes_the_next() {
        let real = UI_CANDIDATES
            .iter()
            .find(|p| std::path::Path::new(p).exists());
        let Some(real) = real else {
            // A machine with none of the listed fonts is a legitimate
            // configuration; there is nothing to assert about fallback order.
            return;
        };
        let (picked, bytes) = load_first(&["/nope/missing.ttf", real]).expect("second candidate");
        assert_eq!(&picked, *real);
        assert!(!bytes.is_empty());
    }

    #[test]
    fn report_only_claims_fallback_when_nothing_loaded() {
        assert!(Report::default().using_fallback());
        assert!(!Report {
            ui: Some("x".into()),
            mono: None
        }
        .using_fallback());
    }

    #[test]
    fn prepending_keeps_the_bundled_font_as_a_coverage_fallback() {
        let mut defs = FontDefinitions::default();
        let bundled = defs.families[&FontFamily::Proportional].clone();
        defs.font_data
            .insert("remu-ui".to_owned(), Arc::new(FontData::from_static(&[])));
        prepend(&mut defs, FontFamily::Proportional, "remu-ui");

        let after = &defs.families[&FontFamily::Proportional];
        assert_eq!(after[0], "remu-ui", "native font must be tried first");
        assert!(
            after.ends_with(&bundled),
            "bundled fonts must remain after it for glyph coverage"
        );
    }

    #[test]
    fn installs_into_a_context_without_panicking() {
        // Exercises the real platform paths on whatever machine runs the suite.
        let ctx = egui::Context::default();
        let report = install(&ctx);
        if let Some(path) = &report.ui {
            assert!(std::path::Path::new(path).exists());
        }
    }

    #[test]
    fn every_face_can_be_drawn_before_and_after_the_fonts_arrive() {
        let ctx = egui::Context::default();
        let draw = |ctx: &egui::Context| {
            let mut used = Vec::new();
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                for face in Family::NAMED
                    .into_iter()
                    .chain([Family::Text, Family::Mono])
                {
                    let family = family(ui.ctx(), face);
                    ui.label(egui::RichText::new("Remu").family(family.clone()));
                    used.push(family);
                }
            });
            used
        };
        assert!(!draw(&ctx).contains(&Family::Semibold.bound()));
        install(&ctx);
        assert!(draw(&ctx).contains(&Family::Semibold.bound()));
    }

    #[test]
    fn a_variable_face_is_registered_at_the_weights_the_interface_asks_for() {
        let (defs, report) = definitions();
        let Some(_) = &report.ui else { return };
        let regular = &defs.font_data["remu-ui"];
        let bold = &defs.font_data["remu-semibold"];
        if regular
            .variation_axes()
            .iter()
            .any(|a| a.tag.to_be_bytes() == *b"wght")
        {
            assert_ne!(regular.tweak.coords, bold.tweak.coords);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_finds_its_system_faces() {
        // If Apple moves these, the app silently regresses to the bundled font
        // and looks foreign again; better to fail here.
        let ctx = egui::Context::default();
        let report = install(&ctx);
        assert!(report.ui.is_some(), "SF Pro not found at the expected path");
        assert!(
            report.mono.is_some(),
            "SF Mono not found at the expected path"
        );
    }
}
