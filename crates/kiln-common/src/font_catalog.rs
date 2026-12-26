//! Installed font discovery and saved interface/terminal font choices.

use serde::{Deserialize, Serialize};
use skrifa::attribute::Style;
use skrifa::instance::{LocationRef, Size};
use skrifa::string::StringId;
use skrifa::{FontRef, GlyphId, MetadataProvider};
use std::collections::{BTreeMap, HashSet};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// One face inside a font file. `index` selects the face in a collection (`.ttc`).
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Hash, Debug)]
pub struct FaceRef {
    pub path: PathBuf,
    #[serde(default)]
    pub index: u32,
}

/// A chosen family with the faces used for each weight Kiln draws.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct FontChoice {
    pub family: String,
    pub regular: FaceRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub medium: Option<FaceRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semibold: Option<FaceRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bold: Option<FaceRef>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledFace {
    pub face: FaceRef,
    pub weight: f32,
    pub italic: bool,
}

/// An installed family that can draw Latin text with outlines.
#[derive(Clone, Debug, PartialEq)]
pub struct InstalledFamily {
    pub name: String,
    /// Other names the font gives the family, such as its Korean or Japanese name.
    pub aliases: Vec<String>,
    /// True when the upright regular face has equal advances for Latin letters and digits.
    pub monospace: bool,
    pub faces: Vec<InstalledFace>,
}

impl InstalledFamily {
    /// Upright faces nearest to regular, medium, semibold and bold weights.
    pub fn choice(&self) -> FontChoice {
        let upright: Vec<&InstalledFace> = self.faces.iter().filter(|f| !f.italic).collect();
        let faces = if upright.is_empty() { self.faces.iter().collect() } else { upright };
        let regular = faces
            .iter()
            .min_by(|a, b| weight_distance(a.weight, 400.0).total_cmp(&weight_distance(b.weight, 400.0)))
            .map(|f| f.face.clone())
            .expect("installed families have at least one face");
        let pick = |target: f32, range: RangeInclusive<f32>| {
            faces
                .iter()
                .filter(|f| range.contains(&f.weight) && f.face != regular)
                .min_by(|a, b| (a.weight - target).abs().total_cmp(&(b.weight - target).abs()))
                .map(|f| f.face.clone())
        };
        FontChoice {
            family: self.name.clone(),
            medium: pick(500.0, 450.0..=560.0),
            semibold: pick(600.0, 560.0..=660.0),
            bold: pick(700.0, 660.0..=820.0),
            regular,
        }
    }
}

fn weight_distance(weight: f32, target: f32) -> f32 {
    // Lighter faces rank after heavier faces at the same distance.
    let d = (weight - target).abs();
    if weight < target { d + 0.5 } else { d }
}

/// Folders holding fonts installed for the user and the system.
pub fn font_dirs(home: Option<&Path>, windows: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = home {
        dirs.push(home.join("Library/Fonts"));
        dirs.push(home.join(".local/share/fonts"));
        dirs.push(home.join(".fonts"));
        dirs.push(home.join("AppData/Local/Microsoft/Windows/Fonts"));
    }
    if let Some(windows) = windows {
        dirs.push(windows.join("Fonts"));
    }
    dirs.push("/Library/Fonts".into());
    dirs.push("/System/Library/Fonts".into());
    dirs.push("/usr/share/fonts".into());
    dirs.push("/usr/local/share/fonts".into());
    dirs
}

fn default_font_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let windows = std::env::var_os("WINDIR").map(PathBuf::from);
    font_dirs(home.as_deref(), windows.as_deref())
}

fn is_font_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else { return false };
    matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc")
}

fn collect_files(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
            continue;
        }
        if path.is_dir() {
            if depth > 0 {
                collect_files(&path, depth - 1, out);
            }
        } else if is_font_file(&path) {
            out.push(path);
        }
    }
}

fn family_name(font: &FontRef) -> Option<String> {
    [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME].into_iter().find_map(|id| {
        let name = font.localized_strings(id).english_or_first()?.to_string();
        let name = name.trim().to_owned();
        (!name.is_empty()).then_some(name)
    })
}

fn family_aliases(font: &FontRef, name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME] {
        for string in font.localized_strings(id) {
            let alias = string.to_string().trim().to_owned();
            if !alias.is_empty() && alias != name && !out.contains(&alias) {
                out.push(alias);
            }
        }
    }
    out
}

fn outline_glyph(font: &FontRef, ch: char) -> Option<GlyphId> {
    let gid = font.charmap().map(ch)?;
    (gid != GlyphId::NOTDEF && font.outline_glyphs().get(gid).is_some()).then_some(gid)
}

/// True when the face parses and draws `A` with an outline.
pub fn face_draws_text(bytes: &[u8], index: u32) -> bool {
    FontRef::from_index(bytes, index).is_ok_and(|font| outline_glyph(&font, 'A').is_some())
}

fn is_monospace(font: &FontRef) -> bool {
    let metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
    let mut widths = "iMW0.".chars().map(|ch| outline_glyph(font, ch).and_then(|gid| metrics.advance_width(gid)));
    let Some(Some(first)) = widths.next() else { return false };
    widths.all(|w| w.is_some_and(|w| (w - first).abs() < 0.5))
}

/// Families found in `dirs`, sorted by name. Hidden families (names starting with `.`) are excluded.
pub fn scan(dirs: &[PathBuf]) -> Vec<InstalledFamily> {
    let mut files = Vec::new();
    for dir in dirs {
        collect_files(dir, 4, &mut files);
    }
    let mut seen = HashSet::new();
    let mut families: BTreeMap<String, (InstalledFamily, Option<(f32, bool)>)> = BTreeMap::new();
    for path in files {
        let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !seen.insert(key) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        for index in 0..256 {
            let Ok(font) = FontRef::from_index(&bytes, index) else { break };
            let Some(name) = family_name(&font) else { continue };
            if name.starts_with('.') || name == "LastResort" || outline_glyph(&font, 'A').is_none() {
                continue;
            }
            let attributes = font.attributes();
            let face = InstalledFace {
                face: FaceRef { path: path.clone(), index },
                weight: attributes.weight.value(),
                italic: attributes.style != Style::Normal,
            };
            let (family, regular) = families.entry(name.to_lowercase()).or_insert_with(|| {
                (InstalledFamily { name: name.clone(), aliases: Vec::new(), monospace: false, faces: Vec::new() }, None)
            });
            for alias in family_aliases(&font, &family.name) {
                if !family.aliases.contains(&alias) {
                    family.aliases.push(alias);
                }
            }
            if family.faces.iter().any(|f| f.weight == face.weight && f.italic == face.italic) {
                continue;
            }
            let rank = (face.italic, weight_distance(face.weight, 400.0));
            if regular.is_none_or(|(d, italic)| (rank.0, rank.1) < (italic, d)) {
                *regular = Some((rank.1, rank.0));
                family.monospace = is_monospace(&font);
            }
            family.faces.push(face);
        }
    }
    let mut out: Vec<InstalledFamily> = families.into_values().map(|(family, _)| family).collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

enum CatalogState {
    Idle,
    Scanning,
    Ready(Arc<Vec<InstalledFamily>>),
}

static CATALOG: Mutex<CatalogState> = Mutex::new(CatalogState::Idle);

/// Installed families, scanned once in the background. `None` while the scan runs;
/// `ctx` is repainted when it finishes.
pub fn installed_families(ctx: &egui::Context) -> Option<Arc<Vec<InstalledFamily>>> {
    let mut state = CATALOG.lock().unwrap_or_else(|e| e.into_inner());
    match &*state {
        CatalogState::Ready(families) => Some(families.clone()),
        CatalogState::Scanning => None,
        CatalogState::Idle => {
            let ctx = ctx.clone();
            let spawned = std::thread::Builder::new().name("kiln-font-scan".into()).spawn(move || {
                let families = Arc::new(scan(&default_font_dirs()));
                let mut state = CATALOG.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(*state, CatalogState::Scanning) {
                    *state = CatalogState::Ready(families);
                }
                drop(state);
                ctx.request_repaint();
            });
            if spawned.is_ok() {
                *state = CatalogState::Scanning;
            }
            None
        }
    }
}

/// Replaces the installed-font list with `families`; a scan already running keeps this list.
pub fn set_installed_families(families: Vec<InstalledFamily>) {
    *CATALOG.lock().unwrap_or_else(|e| e.into_inner()) = CatalogState::Ready(Arc::new(families));
}

/// Discards the scanned list so the next [`installed_families`] call scans again.
pub fn rescan_installed_families() {
    let mut state = CATALOG.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(*state, CatalogState::Ready(_)) {
        *state = CatalogState::Idle;
    }
}

/// Families whose name or an alias contains every whitespace-separated term of `query`, ignoring case.
pub fn filter<'a>(families: &'a [InstalledFamily], query: &str, monospace_only: bool) -> Vec<&'a InstalledFamily> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    families
        .iter()
        .filter(|f| !monospace_only || f.monospace)
        .filter(|f| {
            std::iter::once(&f.name).chain(&f.aliases).any(|name| {
                let name = name.to_lowercase();
                terms.iter().all(|t| name.contains(t.as_str()))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundled(dir: &Path) {
        let fonts = Path::new(env!("CARGO_MANIFEST_DIR")).join("fonts");
        let nested = dir.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        for name in ["Pretendard-Regular.otf", "Pretendard-SemiBold.otf", "JetBrainsMono-Regular.ttf"] {
            std::fs::copy(fonts.join(name), dir.join(name)).unwrap();
        }
        std::fs::copy(fonts.join("Pretendard-Medium.otf"), nested.join("Pretendard-Medium.otf")).unwrap();
        std::fs::copy(fonts.join("JetBrainsMono-Bold.ttf"), nested.join("JetBrainsMono-Bold.ttf")).unwrap();
        std::fs::write(dir.join("broken.ttf"), b"not a font").unwrap();
        std::fs::copy(fonts.join("JetBrainsMono-Regular.ttf"), dir.join(".hidden.ttf")).unwrap();
    }

    #[test]
    fn scan_groups_faces_by_family_and_detects_monospace() {
        let dir = tempfile::tempdir().unwrap();
        bundled(dir.path());
        let families = scan(&[dir.path().to_path_buf()]);
        let names: Vec<&str> = families.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["JetBrains Mono", "Pretendard"]);
        assert!(families[0].monospace);
        assert!(!families[1].monospace);
        assert_eq!(families[0].faces.len(), 2);
        assert_eq!(families[1].faces.len(), 3);
    }

    #[test]
    fn choice_maps_weights_to_matching_faces() {
        let dir = tempfile::tempdir().unwrap();
        bundled(dir.path());
        let families = scan(&[dir.path().to_path_buf()]);
        let pretendard = families[1].choice();
        assert!(pretendard.regular.path.ends_with("Pretendard-Regular.otf"));
        assert!(pretendard.medium.unwrap().path.ends_with("nested/Pretendard-Medium.otf"));
        assert!(pretendard.semibold.unwrap().path.ends_with("Pretendard-SemiBold.otf"));
        assert_eq!(pretendard.bold, None);
        let mono = families[0].choice();
        assert!(mono.regular.path.ends_with("JetBrainsMono-Regular.ttf"));
        assert!(mono.bold.unwrap().path.ends_with("JetBrainsMono-Bold.ttf"));
    }

    #[test]
    fn filter_matches_every_term_and_monospace() {
        let dir = tempfile::tempdir().unwrap();
        bundled(dir.path());
        let families = scan(&[dir.path().to_path_buf()]);
        let names = |q: &str, mono: bool| filter(&families, q, mono).iter().map(|f| f.name.clone()).collect::<Vec<_>>();
        assert_eq!(names("mono jet", false), ["JetBrains Mono"]);
        assert_eq!(names("PRET", false), ["Pretendard"]);
        assert_eq!(names("", true), ["JetBrains Mono"]);
        assert!(names("pret", true).is_empty());
    }

    #[test]
    fn font_dirs_include_user_and_system_folders() {
        let dirs = font_dirs(Some(Path::new("home")), Some(Path::new("windows")));
        assert!(dirs.contains(&Path::new("home").join("Library/Fonts")));
        assert!(dirs.contains(&PathBuf::from("/Library/Fonts")));
        assert!(dirs.contains(&PathBuf::from("/System/Library/Fonts")));
        assert!(dirs.contains(&Path::new("windows").join("Fonts")));
    }
}
