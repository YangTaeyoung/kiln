//! Bundled UI, monospace and regional CJK fonts, the user's chosen installed fonts,
//! and optional system symbol fallbacks.

use crate::font_catalog::{FaceRef, FontChoice};
use crate::i18n::{self, Language};
use egui::{FontData, FontDefinitions, FontFamily, FontId};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

pub const MEDIUM: &str = "medium";
pub const SEMIBOLD: &str = "semibold";
pub const MONO_BOLD: &str = "mono-bold";

static PRETENDARD: &[u8] = include_bytes!("../fonts/Pretendard-Regular.otf");
static PRETENDARD_MEDIUM: &[u8] = include_bytes!("../fonts/Pretendard-Medium.otf");
static PRETENDARD_SEMIBOLD: &[u8] = include_bytes!("../fonts/Pretendard-SemiBold.otf");
static JBM: &[u8] = include_bytes!("../fonts/JetBrainsMono-Regular.ttf");
static JBM_BOLD: &[u8] = include_bytes!("../fonts/JetBrainsMono-Bold.ttf");
// Upstream collection shares outlines between regional faces. See fonts/README.md.
static CJK: &[u8] = include_bytes!("../fonts/NotoSansCJK-Regular.ttc");

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MEDIUM.into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

pub fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

fn symbol_candidates() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        v.push("/System/Library/Fonts/Apple Symbols.ttf".into());
    }
    #[cfg(target_os = "windows")]
    {
        v.push("C:\\Windows\\Fonts\\seguisym.ttf".into());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        v.push("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf".into());
        v.push("/usr/share/fonts/dejavu/DejaVuSans.ttf".into());
    }
    v
}

fn find_nerd_font() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let windows = std::env::var_os("WINDIR").map(PathBuf::from);
    nerd_font_dirs(home.as_deref(), windows.as_deref()).into_iter().find_map(|d| scan_for(&d, 2))
}

/// Folders searched for a Nerd Font: the user's font folders, then the system's.
fn nerd_font_dirs(home: Option<&Path>, windows: Option<&Path>) -> Vec<PathBuf> {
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
    dirs.push("/usr/share/fonts".into());
    dirs
}

fn scan_for(dir: &Path, depth: u32) -> Option<PathBuf> {
    let rd = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            subdirs.push(p);
            continue;
        }
        let name = p.file_name()?.to_string_lossy().to_lowercase();
        if name.contains("nerdfont") && name.contains("mono") && name.contains("regular") && (name.ends_with(".ttf") || name.ends_with(".otf")) {
            return Some(p);
        }
    }
    if depth > 0 {
        subdirs.into_iter().find_map(|s| scan_for(&s, depth - 1))
    } else {
        None
    }
}

/// Installed fonts placed before the bundled fonts. `None` keeps the bundled font.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Selection {
    /// Proportional, `medium` and `semibold` families.
    pub interface: Option<FontChoice>,
    /// Monospace and `mono-bold` families.
    pub terminal: Option<FontChoice>,
}

static SELECTION: RwLock<Selection> = RwLock::new(Selection { interface: None, terminal: None });
static FILES: Mutex<Option<HashMap<PathBuf, &'static [u8]>>> = Mutex::new(None);

/// Sets the installed fonts that [`install`] and `definitions(true)` use.
pub fn set_selection(selection: Selection) {
    *SELECTION.write().unwrap_or_else(|e| e.into_inner()) = selection;
}

pub fn selection() -> Selection {
    SELECTION.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Font file contents, read once per path for the life of the process.
fn file_bytes(path: &Path) -> Option<&'static [u8]> {
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let files = files.get_or_insert_with(HashMap::new);
    if let Some(bytes) = files.get(path) {
        return Some(bytes);
    }
    let bytes: &'static [u8] = Box::leak(std::fs::read(path).ok()?.into_boxed_slice());
    files.insert(path.to_owned(), bytes);
    Some(bytes)
}

/// Font data for a face that parses and draws text, or `None`.
fn face_data(face: &FaceRef) -> Option<FontData> {
    let bytes = file_bytes(&face.path)?;
    if !crate::font_catalog::face_draws_text(bytes, face.index) {
        return None;
    }
    let mut data = FontData::from_static(bytes);
    data.index = face.index;
    Some(data)
}

/// Names of the loaded faces of one choice, by weight.
#[derive(Default)]
struct Loaded {
    regular: Option<String>,
    medium: Option<String>,
    semibold: Option<String>,
    bold: Option<String>,
}

fn load_choice(defs: &mut FontDefinitions, prefix: &str, choice: Option<&FontChoice>) -> Loaded {
    let Some(choice) = choice else { return Loaded::default() };
    let mut load = |weight: &str, face: Option<&FaceRef>| {
        let data = face_data(face?)?;
        let name = format!("{prefix}-{weight}");
        defs.font_data.insert(name.clone(), Arc::new(data));
        Some(name)
    };
    let regular = load("regular", Some(&choice.regular));
    if regular.is_none() {
        return Loaded::default();
    }
    Loaded {
        medium: load("medium", choice.medium.as_ref()),
        semibold: load("semibold", choice.semibold.as_ref()),
        bold: load("bold", choice.bold.as_ref()),
        regular,
    }
}

/// 글꼴 정의를 만든다. 가족: Proportional(Pretendard), `medium`, `semibold`, Monospace(JetBrains Mono), `mono-bold`.
/// Each family includes bundled CJK coverage, even without system fonts.
/// With `system_fallbacks`, the current [`Selection`] precedes the bundled fonts.
pub fn definitions(system_fallbacks: bool) -> FontDefinitions {
    definitions_for_language(system_fallbacks, i18n::language())
}

/// Build fonts for an explicit language without changing the application language.
pub fn definitions_for_language(system_fallbacks: bool, language: Language) -> FontDefinitions {
    let selection = if system_fallbacks { selection() } else { Selection::default() };
    definitions_with(system_fallbacks, language, &selection)
}

/// Build fonts for an explicit language and installed-font selection.
pub fn definitions_with(system_fallbacks: bool, language: Language, selection: &Selection) -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let egui_fallbacks: Vec<String> = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut put = |name: &str, bytes: &'static [u8]| {
        defs.font_data.insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    };
    put("pretendard", PRETENDARD);
    put("pretendard-medium", PRETENDARD_MEDIUM);
    put("pretendard-semibold", PRETENDARD_SEMIBOLD);
    put("jbm", JBM);
    put("jbm-bold", JBM_BOLD);
    let cjk_index = match language {
        Language::Japanese => 0,
        Language::ChineseSimplified => 2,
        Language::Korean | Language::English => 1,
    };
    let mut cjk = FontData::from_static(CJK);
    cjk.index = cjk_index;
    defs.font_data.insert("cjk".into(), Arc::new(cjk));

    let interface = load_choice(&mut defs, "user-interface", selection.interface.as_ref());
    let terminal = load_choice(&mut defs, "user-terminal", selection.terminal.as_ref());

    let mut extra: Vec<String> = Vec::new();
    if system_fallbacks {
        if let Some(p) = find_nerd_font() {
            if let Ok(b) = std::fs::read(&p) {
                defs.font_data.insert("nerd".into(), Arc::new(FontData::from_owned(b)));
                extra.push("nerd".into());
            }
        }
        for (i, p) in symbol_candidates().into_iter().enumerate() {
            if let Ok(b) = std::fs::read(&p) {
                let n = format!("symbols{i}");
                defs.font_data.insert(n.clone(), Arc::new(FontData::from_owned(b)));
                extra.push(n);
            }
        }
    }
    let chain = |first: &[&str]| -> Vec<String> {
        let mut v: Vec<String> = first.iter().map(|s| s.to_string()).collect();
        // Bundled Pretendard has kana and Hangul but no Han. Regional Han
        // therefore comes from CJK while Latin/monospace typography stays intact.
        v.push("cjk".into());
        v.extend(extra.iter().cloned());
        v.extend(egui_fallbacks.iter().filter(|f| !v.contains(f)).cloned().collect::<Vec<_>>());
        v
    };
    let with = |user: Option<&String>, bundled: &[&'static str]| -> Vec<String> {
        let mut first: Vec<&str> = user.map(String::as_str).into_iter().collect();
        first.extend_from_slice(bundled);
        chain(&first)
    };
    let ui = &interface;
    let term = &terminal;
    defs.families.insert(FontFamily::Proportional, with(ui.regular.as_ref(), &["pretendard"]));
    defs.families.insert(
        FontFamily::Name(MEDIUM.into()),
        with(ui.medium.as_ref().or(ui.regular.as_ref()), &["pretendard-medium", "pretendard"]),
    );
    defs.families.insert(
        FontFamily::Name(SEMIBOLD.into()),
        with(ui.semibold.as_ref().or(ui.bold.as_ref()).or(ui.regular.as_ref()), &["pretendard-semibold", "pretendard"]),
    );
    defs.families.insert(FontFamily::Monospace, with(term.regular.as_ref(), &["jbm", "pretendard"]));
    defs.families.insert(
        FontFamily::Name(MONO_BOLD.into()),
        with(term.bold.as_ref().or(term.semibold.as_ref()).or(term.regular.as_ref()), &["jbm-bold", "jbm", "pretendard"]),
    );
    defs
}

/// 컨텍스트에 글꼴을 설치한다.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(definitions(true));
}

#[cfg(test)]
mod tests {
    use super::*;

    const LANGUAGES: [Language; 4] = [Language::Korean, Language::English, Language::Japanese, Language::ChineseSimplified];

    #[test]
    fn bundled_fonts_render_cjk_in_every_family_without_system_fonts() {
        // Inspect the rendered glyph, not just the retained source character:
        // missing characters retain their char in a galley but use a replacement UV.
        let samples = "日本語設定接続画面検索保存取消こんにちはカタカナ简体中文语言设置终端文件夹编辑器한국어설정연결터미널";
        for language in LANGUAGES {
            let ctx = egui::Context::default();
            ctx.set_fonts(definitions_for_language(false, language));
            let mut output = ctx.run_ui(Default::default(), |ui| {
                ui.fonts_mut(|fonts| {
                    for font in [
                        regular(16.0),
                        medium(16.0),
                        semibold(16.0),
                        mono(16.0),
                        FontId::new(16.0, FontFamily::Name(MONO_BOLD.into())),
                    ] {
                        let missing = fonts.layout_no_wrap("\u{10ffff}".into(), font.clone(), egui::Color32::WHITE);
                        let replacement = missing.rows[0].glyphs[0].uv_rect;
                        for ch in samples.chars() {
                            let galley = fonts.layout_no_wrap(ch.to_string(), font.clone(), egui::Color32::WHITE);
                            assert!(galley.num_vertices > 0, "invisible glyph {ch} in {language:?} / {:?}", font.family);
                            assert_ne!(
                                galley.rows[0].glyphs[0].uv_rect, replacement,
                                "replacement glyph for {ch} in {language:?} / {:?}",
                                font.family
                            );
                        }
                    }
                });
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn regional_faces_are_selected_before_system_fallbacks() {
        for (language, index) in [
            (Language::Japanese, 0),
            (Language::ChineseSimplified, 2),
            (Language::Korean, 1),
            (Language::English, 1),
        ] {
            let defs = definitions_for_language(false, language);
            assert_eq!(defs.font_data["cjk"].index, index);
            for family in defs.families.values() {
                let cjk_position = family.iter().position(|name| name == "cjk").unwrap();
                assert!(family[..cjk_position].iter().any(|name| name.starts_with("pretendard")));
                assert!(family[cjk_position + 1..].iter().all(|name| !name.starts_with("pretendard")));
            }
        }
    }

    #[test]
    fn changing_language_preserves_monospace_ascii_widths() {
        let mut expected_widths = None;
        for language in LANGUAGES {
            let ctx = egui::Context::default();
            ctx.set_fonts(definitions_for_language(false, language));
            let mut output = ctx.run_ui(Default::default(), |ui| {
                ui.fonts_mut(|fonts| {
                    let widths = ['W', 'i', '0'].map(|ch| fonts.glyph_width(&mono(16.0), ch));
                    assert_eq!(widths[0], widths[1]);
                    assert_eq!(widths[1], widths[2]);
                    if let Some(expected) = expected_widths {
                        assert_eq!(widths, expected);
                    }
                    expected_widths = Some(widths);
                });
            });
            output.textures_delta.clear();
        }
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    fn bundled(name: &str) -> FaceRef {
        FaceRef { path: Path::new(env!("CARGO_MANIFEST_DIR")).join("fonts").join(name), index: 0 }
    }

    fn choice(family: &str, regular: FaceRef, bold: Option<FaceRef>) -> FontChoice {
        FontChoice { family: family.into(), regular, medium: None, semibold: None, bold }
    }

    #[test]
    fn chosen_fonts_lead_their_families_before_bundled_fonts() {
        let selection = Selection {
            interface: Some(choice("Mono UI", bundled("JetBrainsMono-Regular.ttf"), Some(bundled("JetBrainsMono-Bold.ttf")))),
            terminal: Some(choice("Pretendard", bundled("Pretendard-Regular.otf"), None)),
        };
        let defs = definitions_with(false, Language::Korean, &selection);
        let family = |f: FontFamily| defs.families[&f].clone();
        assert_eq!(family(FontFamily::Proportional)[..2], ["user-interface-regular", "pretendard"]);
        assert_eq!(family(FontFamily::Name(MEDIUM.into()))[..2], ["user-interface-regular", "pretendard-medium"]);
        assert_eq!(family(FontFamily::Name(SEMIBOLD.into()))[..2], ["user-interface-bold", "pretendard-semibold"]);
        assert_eq!(family(FontFamily::Monospace)[..2], ["user-terminal-regular", "jbm"]);
        assert_eq!(family(FontFamily::Name(MONO_BOLD.into()))[..2], ["user-terminal-regular", "jbm-bold"]);
        for f in defs.families.values() {
            assert!(f.iter().any(|n| n == "cjk"));
        }
    }

    #[test]
    fn chosen_fonts_render_and_change_glyph_widths() {
        let selection = Selection { interface: None, terminal: Some(choice("Pretendard", bundled("Pretendard-Regular.otf"), None)) };
        let ctx = egui::Context::default();
        ctx.set_fonts(definitions_with(false, Language::Korean, &selection));
        let mut output = ctx.run_ui(Default::default(), |ui| {
            ui.fonts_mut(|fonts| {
                assert_ne!(fonts.glyph_width(&mono(16.0), 'i'), fonts.glyph_width(&mono(16.0), 'W'));
                let galley = fonts.layout_no_wrap("한글 日本".into(), mono(16.0), egui::Color32::WHITE);
                assert!(galley.num_vertices > 0);
            });
        });
        output.textures_delta.clear();
    }

    #[test]
    fn unreadable_or_invalid_choices_keep_bundled_fonts() {
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("broken.ttf");
        std::fs::write(&broken, b"not a font").unwrap();
        let selection = Selection {
            interface: Some(choice("Missing", FaceRef { path: dir.path().join("missing.ttf"), index: 0 }, None)),
            terminal: Some(choice("Broken", FaceRef { path: broken, index: 0 }, None)),
        };
        let defs = definitions_with(false, Language::Korean, &selection);
        assert_eq!(defs.families[&FontFamily::Proportional][0], "pretendard");
        assert_eq!(defs.families[&FontFamily::Monospace][0], "jbm");
        assert!(!defs.font_data.keys().any(|k| k.starts_with("user-")));
        let ctx = egui::Context::default();
        ctx.set_fonts(defs);
        let mut output = ctx.run_ui(Default::default(), |_| {});
        output.textures_delta.clear();
    }

    #[test]
    fn a_face_index_outside_the_file_keeps_bundled_fonts() {
        let mut face = bundled("JetBrainsMono-Regular.ttf");
        face.index = 3;
        let selection = Selection { interface: None, terminal: Some(choice("JetBrains Mono", face, None)) };
        let defs = definitions_with(false, Language::Korean, &selection);
        assert_eq!(defs.families[&FontFamily::Monospace][0], "jbm");
    }
}

#[cfg(test)]
mod nerd_font_tests {
    use super::*;

    #[test]
    fn nerd_font_search_includes_the_windows_font_folders() {
        let dirs = nerd_font_dirs(Some(Path::new("home")), Some(Path::new("windows")));
        assert!(dirs.contains(&Path::new("home").join("AppData/Local/Microsoft/Windows/Fonts")));
        assert!(dirs.contains(&Path::new("windows").join("Fonts")));
    }
}
