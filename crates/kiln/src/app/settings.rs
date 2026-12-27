//! 설정 화면: 왼쪽 분류, 오른쪽 카드형 항목. 바꾸면 바로 적용된다.

use kiln_common::icons::{self, Icon};
use super::state::Settings;
use kiln_common::widgets::{self, ButtonKind};
use super::Action;
use egui::{Align2, Color32, CornerRadius, Frame, Margin, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use kiln_common::{Theme, fonts};

#[derive(Default)]
pub struct SettingsUi {
    pub open: bool,
    pub section: usize,
}

pub struct AboutInfo {
    pub daemon_pid: u32,
    pub daemon_build: String,
    pub connected: bool,
}

const SECTIONS: [(&str, Icon); 6] = [
    ("모양", Icon::Sparkle),
    ("터미널", Icon::Terminal),
    ("동작", Icon::Gear),
    ("계정", Icon::Person),
    ("단축키", Icon::Command),
    ("앱 정보", Icon::Bell),
];

impl SettingsUi {
    pub fn ui(&mut self, ctx: &egui::Context, s: &mut Settings, about: &AboutInfo, accounts: &kiln_accounts::AccountManager, keymap: &mut super::keymap::Keymap, cli: &mut super::agent_runtime::Updates) -> Vec<Action> {
        let t = Theme::current();
        let mut acts = Vec::new();
        let screen = ctx.content_rect();
        let size = vec2(860.0f32.min(screen.width() - 60.0), 580.0f32.min(screen.height() - 80.0));
        let compact = size.y < 340.0 || size.x < 600.0;
        let nav_width = if compact { 0.0 } else {
            ctx.fonts_mut(|fonts| SECTIONS.iter().map(|(label, _)| {
                fonts.layout_no_wrap(kiln_common::i18n::tr(label).to_owned(), fonts::medium(13.5), t.text).size().x
            }).fold(100.0_f32, f32::max)) + 60.0
        };
        let mut close = false;
        let frame = Frame::new().fill(t.bg_panel).stroke(Stroke::new(1.0, t.border_strong)).corner_radius(CornerRadius::same(16)).shadow(t.shadow()).inner_margin(Margin::same(0));
        let modal = egui::Modal::new(egui::Id::new("settings")).frame(frame).backdrop_color(Color32::from_black_alpha(if t.dark { 130 } else { 60 })).show(ctx, |ui| {
            ui.set_min_size(size);
            ui.set_max_size(size);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                // 왼쪽 분류.
                let (nav, _) = ui.allocate_exact_size(vec2(nav_width, size.y), Sense::hover());
                if !compact {
                ui.painter().rect_filled(nav, CornerRadius { nw: 16, sw: 16, ne: 0, se: 0 }, widgets::lerp_color(t.bg_panel, t.bg_elevated, 0.35));
                ui.painter().line_segment([nav.right_top(), nav.right_bottom()], Stroke::new(1.0, t.border));
                ui.painter().text(pos2(nav.left() + 22.0, nav.top() + 30.0), Align2::LEFT_CENTER, kiln_common::i18n::tr("설정"), fonts::semibold(17.0), t.text);
                for (i, (label, icon)) in SECTIONS.iter().enumerate() {
                    let r = egui::Rect::from_min_size(pos2(nav.left() + 12.0, nav.top() + 60.0 + i as f32 * 36.0), vec2(nav.width() - 24.0, 32.0));
                    let resp = ui.interact(r, ui.id().with(("nav", i)), Sense::click());
                    let sel = self.section == i;
                    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, ui.is_enabled(), sel, kiln_common::i18n::tr(label)));
                    widgets::focus_ring(ui, &resp, 8);
                    if sel {
                        ui.painter().rect_filled(r, CornerRadius::same(8), t.bg_selected);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(r, CornerRadius::same(8), t.bg_hover);
                    }
                    icons::paint(ui.painter(), egui::Rect::from_center_size(pos2(r.left() + 18.0, r.center().y), vec2(15.0, 15.0)), *icon, if sel { t.accent } else { t.text_dim });
                    ui.painter().text(pos2(r.left() + 36.0, r.center().y), Align2::LEFT_CENTER, kiln_common::i18n::tr(label), fonts::medium(13.5), if sel { t.text } else { t.text_dim });
                    if resp.clicked() {
                        self.section = i;
                    }
                }
                ui.painter().text(pos2(nav.left() + 22.0, nav.bottom() - 22.0), Align2::LEFT_CENTER, format!("Kiln {}", env!("CARGO_PKG_VERSION")), fonts::regular(11.5), t.text_faint);

                }
                // 오른쪽 내용.
                let content = egui::Rect::from_min_max(pos2(nav.right(), nav.top()), pos2(nav.right() + size.x - nav_width, nav.bottom()));
                let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(content.shrink2(if compact { vec2(16.0, 14.0) } else { vec2(24.0, 22.0) })).layout(egui::Layout::top_down(egui::Align::Min)));
                cui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x=8.0;
                    if compact {
                        ui.label(RichText::new(kiln_common::i18n::tr("설정")).font(fonts::semibold(17.0)));
                        egui::ComboBox::from_id_salt("settings-sections").selected_text(kiln_common::i18n::tr(SECTIONS[self.section].0)).width(130.0).show_ui(ui, |ui| {
                            for (index, (label, _)) in SECTIONS.iter().enumerate() { ui.selectable_value(&mut self.section, index, kiln_common::i18n::tr(label)); }
                        });
                    } else {
                        ui.label(RichText::new(kiln_common::i18n::tr(SECTIONS[self.section].0)).font(fonts::semibold(20.0)).color(t.text));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::icon_button(ui, Icon::Close, 30.0, false, kiln_common::i18n::tr("닫기 (Esc)")).clicked() {
                            close = true;
                        }
                    });
                });
                cui.label(RichText::new(if self.section==4 {kiln_common::i18n::tr("변경 후 ‘단축키 저장’을 눌러 적용하세요")}else{kiln_common::i18n::tr("변경 사항은 자동으로 저장됩니다")}).size(12.0).color(t.text_dim));
                cui.add_space(if self.section==4 {8.0}else{16.0});
                if self.section == 4 {
                    let area = cui.available_rect_before_wrap();
                    let footer_top = (area.bottom() - keymap.footer_height()).max(area.top() + 32.0);
                    let body_rect = egui::Rect::from_min_max(area.min, pos2(area.right(), footer_top - 4.0));
                    let mut body = cui.new_child(egui::UiBuilder::new().max_rect(body_rect).layout(egui::Layout::top_down(egui::Align::Min)));
                    body.spacing_mut().scroll.floating = false;
                    body.spacing_mut().scroll.dormant_handle_opacity = 0.65;
                    egui::ScrollArea::vertical().id_salt("keybinding-edit-list").max_height(body_rect.height()).auto_shrink([false,false]).show(&mut body,|ui| {
                        ui.set_width((content.width()-64.0).max(200.0));
                        keymap.fields_ui(ui); ui.separator(); shortcuts(ui);
                    });
                    let mut footer = cui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_max(pos2(area.left(),footer_top),area.max)).layout(egui::Layout::top_down(egui::Align::Min)));
                    keymap.footer_ui(&mut footer);
                } else {
                egui::ScrollArea::vertical().id_salt(("settings-section", self.section)).auto_shrink([false, false]).show(&mut cui, |ui| {
                    ui.set_width((content.width() - 64.0).max(200.0));
                    match self.section {
                        0 => appearance(ui, s, &mut acts),
                        1 => terminal(ui, s, &mut acts),
                        2 => behavior(ui, s),
                        3 => {accounts_page(ui, accounts, &mut acts, &mut close); cli.ui(ui, s);},
                        _ => about_page(ui, about, &mut acts),
                    }
                });
                }
            });
        });
        if close || modal.should_close() {
            self.open = false;
        }
        acts
    }
}

fn accounts_page(ui: &mut egui::Ui, mgr: &kiln_accounts::AccountManager, acts: &mut Vec<Action>, close: &mut bool) {
    use kiln_accounts::AccountsEvent;
    for e in kiln_accounts::accounts_settings_ui(ui, mgr) {
        match e {
            AccountsEvent::RunLogin(tool) => {
                acts.push(Action::RunLogin(tool));
                *close = true;
            }
            AccountsEvent::Switched { tool, .. } => {
                let name = mgr.active(tool).and_then(|id| mgr.profiles(tool).into_iter().find(|p| p.id == id)).map(|p| p.label).unwrap_or_default();
                acts.push(Action::Toast(kiln_common::trf!("{} 계정을 {name}(으)로 바꿨습니다. 새로 시작하는 세션부터 적용됩니다", tool.display_name())));
            }
            AccountsEvent::Saved { tool, .. } => acts.push(Action::Toast(kiln_common::trf!("{} 계정을 목록에 저장했습니다", tool.display_name()))),
        }
    }
}

fn appearance(ui: &mut egui::Ui, s: &mut Settings, acts: &mut Vec<Action>) {
    let t = Theme::current();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let label = ui.label(kiln_common::i18n::tr("언어"));
        let current = kiln_common::i18n::language();
        let mut selected = current;
        egui::ComboBox::from_id_salt("interface-language")
            .selected_text(current.native_name())
            .show_ui(ui, |ui| {
                for language in kiln_common::i18n::Language::ALL {
                    ui.selectable_value(&mut selected, language, language.native_name());
                }
            }).response.labelled_by(label.id);
        if selected != current { acts.push(Action::SetLanguage(selected)); }
    });
    ui.add_space(20.0);
    ui.label(RichText::new(kiln_common::i18n::tr("테마")).font(fonts::semibold(12.0)).color(t.text_faint));
    ui.add_space(8.0);
    let choices = Theme::choices();
    let saved_available = choices.iter().any(|choice| choice.name == s.theme);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(12.0, 12.0);
        for choice in choices {
            let th = choice.theme;
            let label = choice.display_label();
            let (r, resp) = ui.allocate_exact_size(vec2(120.0, 74.0), Sense::click());
            let sel = s.theme == choice.name;
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, ui.is_enabled(), sel, label));
            widgets::focus_ring(ui, &resp, 10);
            // 미니 미리보기: 레일 + 카드 두 장.
            let preview = egui::Rect::from_min_size(r.min, vec2(r.width(), 46.0));
            ui.painter().rect_filled(preview, CornerRadius::same(10), widgets::canvas_color(&th));
            let rail = egui::Rect::from_min_size(preview.min + vec2(8.0, 10.0), vec2(22.0, preview.height() - 20.0));
            ui.painter().rect_filled(rail, CornerRadius::same(5), th.bg_elevated);
            ui.painter().rect_filled(egui::Rect::from_min_size(rail.min + vec2(5.0, 5.0), vec2(12.0, 12.0)), CornerRadius::same(3), th.accent);
            let c1 = egui::Rect::from_min_max(pos2(rail.right() + 6.0, rail.top()), pos2(preview.center().x + 18.0, rail.bottom()));
            let c2 = egui::Rect::from_min_max(pos2(c1.right() + 5.0, rail.top()), pos2(preview.right() - 8.0, rail.bottom()));
            for (c, lines) in [(c1, [th.green, th.text_dim, th.blue]), (c2, [th.purple, th.text_faint, th.yellow])] {
                ui.painter().rect_filled(c, CornerRadius::same(5), th.bg);
                ui.painter().rect_stroke(c, CornerRadius::same(5), Stroke::new(1.0, th.border), StrokeKind::Inside);
                for (li, col) in lines.iter().enumerate() {
                    let y = c.top() + 8.0 + li as f32 * 5.0;
                    ui.painter().line_segment([pos2(c.left() + 6.0, y), pos2(c.left() + 6.0 + (c.width() - 14.0) * (0.9 - li as f32 * 0.22), y)], Stroke::new(2.5, *col));
                }
            }
            let stroke = if sel { Stroke::new(2.0, t.accent) } else if resp.hovered() { Stroke::new(1.0, t.border_strong) } else { Stroke::new(1.0, t.border) };
            ui.painter().rect_stroke(preview, CornerRadius::same(10), stroke, StrokeKind::Outside);
            let label_rect = egui::Rect::from_min_max(pos2(r.left(), preview.bottom()), r.max);
            ui.painter().with_clip_rect(ui.clip_rect().intersect(label_rect)).text(pos2(r.left() + 2.0, preview.bottom() + 15.0), Align2::LEFT_CENTER, label, fonts::medium(13.0), if sel { t.text } else { t.text_dim });
            let resp = resp.on_hover_text(label);
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() && !sel {
                acts.push(Action::SetTheme(choice.name));
            }
        }
    });
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        if widgets::button(ui, kiln_common::i18n::tr("테마 가져오기"), ButtonKind::Secondary).clicked() {
            acts.push(Action::ImportTheme);
        }
        if widgets::button(ui, kiln_common::i18n::tr("다시 읽기"), ButtonKind::Secondary).clicked() {
            acts.push(Action::ReloadThemes);
        }
        if widgets::button(ui, kiln_common::i18n::tr("테마 폴더 열기"), ButtonKind::Secondary).clicked() {
            let dir = kiln_common::theme::themes_dir();
            if let Err(error) = std::fs::create_dir_all(&dir).map_err(anyhow::Error::from)
                .and_then(|_| open::that_detached(dir).map_err(anyhow::Error::from)) {
                acts.push(Action::Toast(error.to_string()));
            }
        }
    });
    if !saved_available {
        ui.colored_label(t.yellow, kiln_common::i18n::tr("저장된 테마를 찾을 수 없어 기본 테마를 사용합니다"));
    }
    let errors = kiln_common::theme::load_errors();
    if !errors.is_empty() {
        ui.collapsing(kiln_common::i18n::tr("테마 파일 오류"), |ui| {
            for error in errors { ui.colored_label(t.red, error); }
        });
    }
    ui.add_space(18.0);
    widgets::group(ui, kiln_common::i18n::tr("화면"), |ui| {
        widgets::setting_row(ui, kiln_common::i18n::tr("인터페이스 글꼴"), kiln_common::i18n::tr("메뉴, 버튼, 목록과 대화에 쓰입니다"), |ui| {
            if font_picker(ui, "interface-font", kiln_common::i18n::tr("인터페이스 글꼴"), &mut s.interface_font, "Pretendard", false) { acts.push(Action::ApplyFonts); }
        });
        widgets::divider(ui);
        widgets::setting_row(ui, kiln_common::i18n::tr("UI 크기"), kiln_common::i18n::tr("창 전체의 글자와 여백 비율"), |ui| {
            let mut v = (s.ui_scale * 100.0).round() as i32;
            let before = v;
            let mut opts = [(90, kiln_common::i18n::tr("작게")), (100, kiln_common::i18n::tr("보통")), (115, kiln_common::i18n::tr("크게")), (130, kiln_common::i18n::tr("아주 크게"))].to_vec();
            if !opts.iter().any(|(x, _)| *x == v) {
                opts.push((v, kiln_common::i18n::tr("사용자 지정")));
            }
            widgets::segmented(ui, &mut v, &opts);
            if v != before {
                s.ui_scale = v as f32 / 100.0;
                ui.ctx().set_zoom_factor(s.ui_scale);
            }
        });
        widgets::divider(ui);
        widgets::setting_row(ui, kiln_common::i18n::tr("패널 간격"), kiln_common::i18n::tr("터미널·에디터 패널 사이 여백"), |ui| {
            ui.add(egui::Slider::new(&mut s.card_gap, 2.0..=16.0).step_by(1.0).suffix(" px").show_value(true));
        });
    });
}

fn terminal(ui: &mut egui::Ui, s: &mut Settings, acts: &mut Vec<Action>) {
    let t = Theme::current();
    // 미리보기.
    let fid = fonts::mono(s.font_size);
    let lh = ui.fonts_mut(|f| f.row_height(&fid)) * s.line_height;
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), (lh * 4.0 + 28.0).max(118.0)), Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::same(12), t.bg);
    ui.painter().rect_stroke(r, CornerRadius::same(12), Stroke::new(1.0, t.border), StrokeKind::Inside);
    let lines: [&[(&str, Color32)]; 4] = [
        &[("~/dev/kiln ", t.blue), ("main ", t.purple), ("❯ ", t.green), ("claude", t.text)],
        &[("● ", t.orange), (kiln_common::i18n::tr("작업을 계획하는 중… "), t.text), (kiln_common::i18n::tr("(Esc로 중단)"), t.text_faint)],
        &[("fn ", t.purple), ("main", t.blue), ("() { println!(", t.text), (kiln_common::i18n::tr("\"안녕, Kiln\""), t.green), ("); }", t.text)],
        &[("❯ ", t.green), ("cargo test ", t.text), ("-- --nocapture", t.text_dim)],
    ];
    let clip = ui.painter().with_clip_rect(r.shrink(2.0));
    for (i, segs) in lines.iter().enumerate() {
        let mut x = r.left() + 16.0;
        let y = r.top() + 14.0 + i as f32 * lh;
        for (txt, col) in segs.iter() {
            let g = ui.painter().layout_no_wrap(txt.to_string(), fid.clone(), *col);
            let w = g.size().x;
            clip.galley(pos2(x, y), g, *col);
            x += w;
        }
    }
    ui.add_space(16.0);
    widgets::group(ui, kiln_common::i18n::tr("글꼴"), |ui| {
        widgets::setting_row(ui, kiln_common::i18n::tr("터미널 글꼴"), kiln_common::i18n::tr("터미널, 에디터와 코드에 쓰입니다"), |ui| {
            if font_picker(ui, "terminal-font", kiln_common::i18n::tr("터미널 글꼴"), &mut s.terminal_font, "JetBrains Mono", true) { acts.push(Action::ApplyFonts); }
        });
        widgets::divider(ui);
        widgets::setting_row(ui, kiln_common::i18n::tr("글꼴 크기"), &kiln_common::trf!("{} / {} 로도 바꿀 수 있습니다",super::keymap::app_shortcut("⌘="),super::keymap::app_shortcut("⌘-")), |ui| {
            ui.add(egui::Slider::new(&mut s.font_size, 9.0..=24.0).step_by(0.5).suffix(" pt"));
        });
        widgets::divider(ui);
        widgets::setting_row(ui, kiln_common::i18n::tr("줄 간격"), "", |ui| {
            let mut v = (s.line_height * 100.0).round() as i32;
            let before = v;
            widgets::segmented(ui, &mut v, &[(110, kiln_common::i18n::tr("좁게")), (120, kiln_common::i18n::tr("보통")), (140, kiln_common::i18n::tr("넓게"))]);
            if v != before {
                s.line_height = v as f32 / 100.0;
            }
        });
    });
    widgets::group(ui, kiln_common::i18n::tr("입력"), |ui| {
        widgets::setting_toggle(ui, kiln_common::i18n::tr("선택하면 복사"), kiln_common::i18n::tr("터미널에서 선택한 텍스트를 클립보드에 복사합니다"), &mut s.copy_on_select);
        widgets::divider(ui);
        widgets::setting_toggle(ui, kiln_common::i18n::tr("커서 깜박임"), kiln_common::i18n::tr("활성 터미널의 커서만 깜박입니다"), &mut s.cursor_blink);
        widgets::divider(ui);
        widgets::setting_toggle(ui, kiln_common::i18n::tr("Option 키를 Meta 로"), kiln_common::i18n::tr("Option+B 같은 조합을 셸 단축키로 보냅니다"), &mut s.option_as_meta);
    });
    widgets::group(ui, kiln_common::i18n::tr("셸"), |ui| {
        widgets::setting_toggle(ui, kiln_common::i18n::tr("명령어 입력 힌트"), &kiln_common::i18n::tr("입력 중인 명령, 옵션과 경로를 제안합니다. Tab으로 삽입하고 ↓로 목록을 선택하세요."), &mut s.terminal_completion_preview);
        widgets::divider(ui);
        let (empty, example) = if cfg!(windows) { (kiln_common::i18n::tr("비워 두면 PowerShell을 씁니다"), "pwsh.exe") } else { (kiln_common::i18n::tr("비워 두면 로그인 셸($SHELL)을 씁니다"), "/bin/zsh") };
        widgets::setting_row(ui, kiln_common::i18n::tr("기본 셸"), empty, |ui| {
            ui.add(egui::TextEdit::singleline(&mut s.shell).hint_text(example).desired_width(200.0));
        });
    });
}

/// A name the family gives itself in Korean, Japanese or Chinese script.
fn native_alias(family: &kiln_common::font_catalog::InstalledFamily) -> Option<&str> {
    let cjk = |c: char| matches!(c as u32, 0x1100..=0x11FF | 0x3040..=0x30FF | 0x3130..=0x318F | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF);
    family.aliases.iter().map(String::as_str).find(|alias| alias.chars().any(cjk))
}

/// Searchable list of installed font families with the bundled font first.
/// Returns true when the choice changed. `monospace` starts the list filtered to fixed-width families.
fn font_picker(ui: &mut egui::Ui, salt: &str, label: &str, current: &mut Option<kiln_common::font_catalog::FontChoice>, bundled: &str, monospace: bool) -> bool {
    use kiln_common::font_catalog;
    let t = Theme::current();
    let default_label = kiln_common::trf!("기본 ({bundled})");
    let state_id = ui.id().with((salt, "font-picker"));
    let mut changed = false;
    let popup = egui::ComboBox::from_id_salt(salt)
        .selected_text(current.as_ref().map_or(default_label.clone(), |c| c.family.clone()))
        .width(220.0)
        .height(360.0)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show_ui(ui, |ui| {
            ui.set_min_width(280.0);
            let (mut query, mut focused, mut mono_only) = ui.data(|d| d.get_temp::<(String, bool, bool)>(state_id)).unwrap_or((String::new(), false, monospace));
            let search = ui.add(egui::TextEdit::singleline(&mut query).hint_text(kiln_common::i18n::tr("글꼴 검색")).desired_width(f32::INFINITY));
            ui.ctx().accesskit_node_builder(search.id, |node| node.set_label(kiln_common::i18n::tr("글꼴 검색")));
            if !focused { search.request_focus(); focused = true; }
            if monospace {
                ui.checkbox(&mut mono_only, kiln_common::i18n::tr("고정폭 글꼴만 표시"));
            }
            ui.separator();
            if ui.selectable_label(current.is_none(), &default_label).clicked() {
                changed = current.take().is_some();
                ui.close();
            }
            match font_catalog::installed_families(ui.ctx()) {
                None => {
                    ui.horizontal(|ui| { ui.spinner(); ui.label(RichText::new(kiln_common::i18n::tr("설치된 글꼴을 찾는 중…")).color(t.text_dim)); });
                }
                Some(families) => {
                    let list = font_catalog::filter(&families, &query, monospace && mono_only);
                    if list.is_empty() {
                        ui.label(RichText::new(kiln_common::i18n::tr("일치하는 글꼴이 없습니다")).color(t.text_dim));
                    }
                    let row = ui.spacing().interact_size.y;
                    egui::ScrollArea::vertical().id_salt((salt, "families")).max_height(260.0).auto_shrink([false, true]).show_rows(ui, row, list.len(), |ui, range| {
                        for family in &list[range] {
                            let selected = current.as_ref().is_some_and(|c| c.family == family.name);
                            let label = match native_alias(family) { Some(alias) => format!("{} · {alias}", family.name), None => family.name.clone() };
                            if ui.selectable_label(selected, label).clicked() {
                                let choice = family.choice();
                                changed = current.as_ref() != Some(&choice);
                                *current = Some(choice);
                                ui.close();
                            }
                        }
                    });
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(kiln_common::trf!("글꼴 {}개", list.len())).size(11.5).color(t.text_faint));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button(kiln_common::i18n::tr("목록 새로 고침")).clicked() { font_catalog::rescan_installed_families(); }
                        });
                    });
                }
            }
            ui.data_mut(|d| d.insert_temp(state_id, (query, focused, mono_only)));
        });
    ui.ctx().accesskit_node_builder(popup.response.id, |node| node.set_label(label));
    if popup.inner.is_none() {
        ui.data_mut(|d| d.remove::<(String, bool, bool)>(state_id));
    }
    changed
}

fn behavior(ui: &mut egui::Ui, s: &mut Settings) {
    ui.label(kiln_common::i18n::tr("새 에이전트 표시 방식"));
    s.agent_presentation.ui(ui);
    widgets::group(ui, kiln_common::i18n::tr("안전"), |ui| {
        widgets::setting_toggle(ui, kiln_common::i18n::tr("실행 중인 프로세스를 종료하기 전 확인"), kiln_common::i18n::tr("패널·탭·워크스페이스를 닫을 때 실행 중인 프로세스가 있으면 확인합니다"), &mut s.confirm_close_running);
    });
    #[cfg(target_os = "macos")]
    crate::local_network::settings(ui);
    widgets::group(ui, kiln_common::i18n::tr("알림"), |ui| {
        widgets::setting_toggle(ui, kiln_common::i18n::tr("방해 금지"), kiln_common::i18n::tr("에이전트 팝업과 시스템 알림을 끕니다. 알림 센터에는 계속 보관됩니다."), &mut s.do_not_disturb);
        widgets::divider(ui);
        widgets::setting_toggle(ui, kiln_common::i18n::tr("앱 내 알림 팝업"), kiln_common::i18n::tr("새 에이전트 알림을 화면 모서리에 표시합니다"), &mut s.notification_toasts);
        widgets::divider(ui);
        widgets::setting_toggle(ui, kiln_common::i18n::tr("시스템 알림"), kiln_common::i18n::tr("창이 비활성일 때 에이전트 알림을 OS 알림으로도 보냅니다"), &mut s.os_notifications);
    });
}

fn shortcuts(ui: &mut egui::Ui) {
    let rows: [(&str, &[(&str, &str)]); 4] = [
        (kiln_common::i18n::tr("패널과 탭"), &[(kiln_common::i18n::tr("패널 이동"), "⌥⌘←"), (kiln_common::i18n::tr("탭 번호로 전환"), "⌥⌘1")]),
        (kiln_common::i18n::tr("탐색"), &[(kiln_common::i18n::tr("찾기"), "⌘F"), (kiln_common::i18n::tr("프로젝트 전환"), "⌘1")]),
        (kiln_common::i18n::tr("도구"), &[(kiln_common::i18n::tr("파일"), "⇧⌘E"), (kiln_common::i18n::tr("검색"), "⇧⌘F"), ("Git", "⇧⌘G"), ("GitHub", "⇧⌘R"), (kiln_common::i18n::tr("데이터베이스"), "⇧⌘B"), (kiln_common::i18n::tr("문제"), "⇧⌘M"), (kiln_common::i18n::tr("Git 로그"), "⇧⌘L")]),
        (kiln_common::i18n::tr("화면"), &[(kiln_common::i18n::tr("글꼴 크게/작게"), "⌘="), (kiln_common::i18n::tr("설정"), "⌘,")]),
    ];
    for (title, items) in rows {
        widgets::group(ui, title, |ui| {
            for (i, (label, keys)) in items.iter().enumerate() {
                if i > 0 {
                    widgets::divider(ui);
                }
                widgets::setting_row(ui, label, "", |ui| {
                    let ks = widgets::split_keys(&super::keymap::app_shortcut(keys));
                    let rev: Vec<&str> = ks.iter().rev().map(|s| s.as_str()).collect();
                    widgets::keycaps(ui, &rev);
                });
            }
        });
    }
}

fn about_page(ui: &mut egui::Ui, about: &AboutInfo, acts: &mut Vec<Action>) {
    let t = Theme::current();
    widgets::group(ui, kiln_common::i18n::tr("세션 데몬"), |ui| {
        widgets::setting_row(ui, kiln_common::i18n::tr("상태"), if about.connected { kiln_common::i18n::tr("앱을 닫아도 터미널 세션은 계속 실행됩니다.") } else { kiln_common::i18n::tr("연결되지 않음") }, |ui| {
            let (c, label) = if about.connected { (t.green, kiln_common::trf!("실행 중 · pid {}", about.daemon_pid)) } else { (t.red, kiln_common::i18n::tr("끊김").into()) };
            ui.label(RichText::new(label).color(t.text_dim));
            let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 4.0, c);
        });
        widgets::divider(ui);
        widgets::setting_row(ui, kiln_common::i18n::tr("데몬 빌드"), &about.daemon_build, |ui| {
            if widgets::button(ui, kiln_common::i18n::tr("이 버전으로 교체"), ButtonKind::Secondary).on_hover_text(kiln_common::i18n::tr("실행 중인 세션을 유지한 채 데몬만 바꿉니다")).clicked() {
                acts.push(Action::UpgradeDaemon);
            }
        });
    });
    widgets::group(ui, kiln_common::i18n::tr("앱"), |ui| {
        widgets::setting_row(ui, kiln_common::i18n::tr("버전"), &kiln_common::trf!("Kiln {} · 빌드 {}", env!("CARGO_PKG_VERSION"), kiln_daemon::build_id()), |_| {});
        #[cfg(target_os = "macos")]
        { widgets::divider(ui); super::updater::settings(ui); }
        #[cfg(windows)]
        { widgets::divider(ui); super::updater_windows::settings(ui); }
        widgets::divider(ui);
        widgets::setting_row(ui, kiln_common::i18n::tr("설정 폴더"), &kiln_common::paths::config_dir().display().to_string(), |ui| {
            if widgets::button(ui, kiln_common::i18n::tr("열기"), ButtonKind::Secondary).clicked() {
                let _ = open::that_detached(kiln_common::paths::config_dir());
            }
        });
    });
}

/// Held by tests that load custom themes or click in the appearance settings: the theme list is
/// global, and a change to it moves the controls below it.
#[cfg(test)]
static CUSTOM_THEMES_IN_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod custom_theme_tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};

    #[test]
    fn custom_palette_tiles_and_import_reload_controls_emit_expected_actions() {
        let _themes = CUSTOM_THEMES_IN_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        kiln_common::i18n::with_language(kiln_common::i18n::Language::English, || {
            let root = tempfile::tempdir().unwrap();
            struct Restore(std::path::PathBuf);
            impl Drop for Restore {
                fn drop(&mut self) {
                    kiln_common::theme::load_custom_themes(&self.0);
                    Theme::set_current("kiln-dark");
                }
            }
            let _restore = Restore(root.path().join("missing"));
            let file = root.path().join("ocean.json");
            std::fs::write(&file, r##"{"name":"ocean","label":"테마","base":"midnight","colors":{"bg":"#102030"}}"##).unwrap();
            assert!(kiln_common::theme::load_custom_themes(root.path()).is_empty());
            let mut initialized = false;
            let mut h = Harness::builder().with_size([600.0, 800.0]).build_ui_state(|ui, state: &mut (Settings, Vec<Action>)| {
                if !initialized { fonts::install(ui.ctx()); Theme::current().apply(ui.ctx()); initialized = true; return; }
                appearance(ui, &mut state.0, &mut state.1);
            }, (Settings::default(), Vec::new()));
            h.run_steps(3);
            h.get_by_label("테마").click(); h.run_steps(2);
            assert!(h.state().1.iter().any(|action| matches!(action, Action::SetTheme(name) if name == "custom:ocean")));
            h.get_by_label("Import theme").click(); h.run_steps(2);
            assert!(h.state().1.iter().any(|action| matches!(action, Action::ImportTheme)));
            h.get_by_label("Reload").click(); h.run_steps(2);
            assert!(h.state().1.iter().any(|action| matches!(action, Action::ReloadThemes)));
            h.state_mut().0.theme = "custom:ocean".into();
            std::fs::write(&file, "{").unwrap();
            assert_eq!(kiln_common::theme::load_custom_themes(root.path()).len(), 1);
            h.run_steps(3);
            assert!(h.query_by_label("Theme file errors").is_some());
            assert!(h.query_by_label("The saved theme is unavailable; using the default theme").is_some());
        });
    }
}

#[cfg(test)]
mod font_picker_tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};

    fn bundled_families() -> (tempfile::TempDir, Vec<kiln_common::font_catalog::InstalledFamily>) {
        let dir = tempfile::tempdir().unwrap();
        let fonts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../kiln-common/fonts");
        for name in ["Pretendard-Regular.otf", "Pretendard-SemiBold.otf", "JetBrainsMono-Regular.ttf", "JetBrainsMono-Bold.ttf"] {
            std::fs::copy(fonts.join(name), dir.path().join(name)).unwrap();
        }
        let families = kiln_common::font_catalog::scan(&[dir.path().to_path_buf()]);
        (dir, families)
    }

    #[test]
    fn interface_and_terminal_fonts_are_picked_from_searchable_installed_lists() {
        let _themes = CUSTOM_THEMES_IN_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (_dir, families) = bundled_families();
        kiln_common::font_catalog::set_installed_families(families);
        let mut initialized = false;
        let mut h = Harness::builder().with_size([700.0, 900.0]).build_ui_state(|ui, state: &mut (Settings, Vec<Action>)| {
            if !initialized { fonts::install(ui.ctx()); Theme::current().apply(ui.ctx()); initialized = true; return; }
            egui::ScrollArea::vertical().show(ui, |ui| {
                appearance(ui, &mut state.0, &mut state.1);
                terminal(ui, &mut state.0, &mut state.1);
            });
        }, (Settings::default(), Vec::new()));
        h.run_steps(3);

        assert_eq!(h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "터미널 글꼴").value().as_deref(), Some("기본 (JetBrains Mono)"));
        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "터미널 글꼴").click();
        h.run_steps(3);
        assert!(h.query_by_label("JetBrains Mono").is_some());
        assert!(h.query_by_label("Pretendard").is_none(), "terminal list starts with fixed-width families");
        h.get_by_label("고정폭 글꼴만 표시").click();
        h.run_steps(2);
        assert!(h.query_by_label("Pretendard").is_some());
        h.get_by_label("글꼴 검색").focus();
        h.run_steps(1);
        h.get_by_label("글꼴 검색").type_text("jet");
        h.run_steps(2);
        assert!(h.query_by_label("Pretendard").is_none());
        h.get_by_label("JetBrains Mono").click();
        h.run_steps(3);
        let terminal = h.state().0.terminal_font.clone().unwrap();
        assert_eq!(terminal.family, "JetBrains Mono");
        assert!(terminal.bold.unwrap().path.ends_with("JetBrainsMono-Bold.ttf"));
        assert_eq!(h.state().1.iter().filter(|a| matches!(a, Action::ApplyFonts)).count(), 1);
        assert!(h.query_by_label("글꼴 검색").is_none(), "choosing a family closes the list");

        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "인터페이스 글꼴").click();
        h.run_steps(3);
        assert!(h.query_by_label("고정폭 글꼴만 표시").is_none());
        assert!(h.get_by_label("글꼴 검색").is_focused(), "opening the list focuses its search field");
        h.get_by_label("글꼴 검색").type_text("pre");
        h.run_steps(2);
        h.get_by_label("Pretendard").click();
        h.run_steps(3);
        let interface = h.state().0.interface_font.clone().unwrap();
        assert_eq!(interface.family, "Pretendard");
        assert!(interface.semibold.unwrap().path.ends_with("Pretendard-SemiBold.otf"));
        assert_eq!(h.state().0.terminal_font.as_ref().unwrap().family, "JetBrains Mono");

        assert_eq!(h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "인터페이스 글꼴").value().as_deref(), Some("Pretendard"));
        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "인터페이스 글꼴").click();
        h.run_steps(3);
        h.get_by_label("기본 (Pretendard)").click();
        h.run_steps(3);
        assert_eq!(h.state().0.interface_font, None);
        assert_eq!(h.state().1.iter().filter(|a| matches!(a, Action::ApplyFonts)).count(), 3);
    }

    #[test]
    fn saved_font_choices_survive_a_settings_round_trip() {
        let (_dir, families) = bundled_families();
        let settings = Settings { interface_font: Some(families[1].choice()), terminal_font: Some(families[0].choice()), ..Default::default() };
        let json = serde_json::to_string(&settings).unwrap();
        let restored: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.interface_font, settings.interface_font);
        assert_eq!(restored.terminal_font, settings.terminal_font);
        let old: Settings = serde_json::from_str(r#"{"font_size":14.0}"#).unwrap();
        assert_eq!((old.interface_font, old.terminal_font), (None, None));
        let selection = restored.font_selection();
        assert_eq!(selection.terminal.unwrap().family, "JetBrains Mono");
    }
}

#[cfg(test)]
mod keybinding_layout_tests {
    use super::*;
    use egui_kittest::{Harness,kittest::Queryable};
    #[test]
    fn keybinding_save_and_error_remain_visible_at_minimum_scaled_size() {
        let dir=tempfile::tempdir().unwrap();
        let accounts=kiln_accounts::AccountManager::with_env(kiln_accounts::Env::sandbox(dir.path(),false).0);
        let mut initialized=false;
        let mut h=Harness::builder().with_size([720.0/1.3,440.0/1.3]).build_ui_state(|ui,state:&mut (SettingsUi,Settings,super::super::keymap::Keymap)|{
            if !initialized {fonts::install(ui.ctx());Theme::current().apply(ui.ctx());initialized=true;return;}
            state.0.ui(ui.ctx(),&mut state.1,&AboutInfo{daemon_pid:0,daemon_build:String::new(),connected:false},&accounts,&mut state.2,&mut super::super::agent_runtime::Updates::default());
        },(SettingsUi{open:true,section:4},Settings::default(),super::super::keymap::Keymap::default()));
        h.run_steps(3);
        assert!(h.ctx.content_rect().contains_rect(h.get_by_label("단축키 저장").rect()));
        let save=h.get_by_label("단축키 저장").rect();
        let fourth=h.get_by_label("새 워크스페이스").rect();
        assert!(fourth.bottom()<save.top(),"four bindings must fit above the fixed footer");
        h.get_by_label("관리").click();h.run_steps(2);
        assert!(h.query_by_label("기본값 복원").is_some());
        h.key_press(egui::Key::Escape);h.run_steps(2);
        h.render().unwrap().save(std::env::temp_dir().join("kiln-keybindings-fixed-small.png")).unwrap();
        h.state_mut().2.error=Some("중복된 단축키입니다. 다른 키를 입력하세요.".into());
        h.run_steps(3);
        assert!(h.ctx.content_rect().contains_rect(h.get_by_label("단축키 저장").rect()));
        assert!(h.ctx.content_rect().contains_rect(h.get_by_label("중복된 단축키입니다. 다른 키를 입력하세요.").rect()));
        h.event(egui::Event::PointerMoved(egui::pos2(250.0,150.0)));
        h.event(egui::Event::MouseWheel {unit:egui::MouseWheelUnit::Point,delta:egui::vec2(0.0,-900.0),phase:egui::TouchPhase::Move,modifiers:egui::Modifiers::NONE});
        h.run_steps(5);
        assert!(h.ctx.content_rect().contains_rect(h.get_by_label("단축키 저장").rect()));
        assert!(h.ctx.content_rect().contains_rect(h.get_by_label("중복된 단축키입니다. 다른 키를 입력하세요.").rect()));
        h.render().unwrap().save(std::env::temp_dir().join("kiln-keybindings-error-small.png")).unwrap();
        let corrupt=dir.path().join("keybindings.json");
        std::fs::write(&corrupt,b"broken").unwrap();
        h.state_mut().2=super::super::keymap::Keymap::load_path(&corrupt);
        h.run_steps(3);
        for label in ["원본 백업 후 기본값 복구","다시 읽기"] {
            assert!(h.ctx.content_rect().contains_rect(h.get_by_label(label).rect()),"{label}");
        }
        h.render().unwrap().save(std::env::temp_dir().join("kiln-keybindings-recovery-small.png")).unwrap();
    }
}

#[cfg(test)]
mod typography_tests {
    use super::*;
    #[test]
    fn largest_terminal_preview_keeps_its_final_line_inside_the_scroll_view() {
        let ctx=egui::Context::default();fonts::install(&ctx);Theme::current().apply(&ctx);
        let mut settings=Settings{font_size:24.0,line_height:1.4,..Default::default()};
        let input=egui::RawInput{screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,vec2(720.0/1.3,440.0/1.3))),..Default::default()};
        let mut output=ctx.run_ui(input,|ui| {
            egui::ScrollArea::vertical().show(ui,|ui|terminal(ui,&mut settings,&mut Vec::new()));
        });
        let mut checked=false;
        for clipped in &output.shapes {
            if let egui::Shape::Text(text)=&clipped.shape {
                if text.galley.job.text=="cargo test " {
                    assert!(clipped.clip_rect.contains_rect(text.galley.rect.translate(text.pos.to_vec2())),"last preview line must not be cut off by its own preview or parent scroll viewport");
                    checked=true;
                }
            }
        }
        output.textures_delta.clear();
        assert!(checked,"last preview line must be painted");
    }
}

#[cfg(test)]
mod language_layout_tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};

    #[test]
    fn language_sidebar_labels_fit_their_navigation_rows() {
        for language in kiln_common::i18n::Language::ALL {
            kiln_common::i18n::with_language(language, || {
                for size in [[1100.0, 760.0], [720.0, 440.0]] {
                    let dir = tempfile::tempdir().unwrap();
                    let accounts = kiln_accounts::AccountManager::with_env(kiln_accounts::Env::sandbox(dir.path(), false).0);
                    let mut initialized = false;
                    let mut h = Harness::builder().with_size(size).build_ui_state(|ui, state: &mut (SettingsUi, Settings, super::super::keymap::Keymap)| {
                        if !initialized {
                            ui.ctx().set_fonts(fonts::definitions_for_language(false, language));
                            Theme::current().apply(ui.ctx()); initialized = true; return;
                        }
                        state.0.ui(ui.ctx(), &mut state.1, &AboutInfo { daemon_pid: 0, daemon_build: String::new(), connected: false }, &accounts, &mut state.2, &mut super::super::agent_runtime::Updates::default());
                    }, (SettingsUi { open: true, section: 0 }, Settings::default(), super::super::keymap::Keymap::default()));
                    h.run_steps(3);
                    for (source, _) in SECTIONS {
                        let label = kiln_common::i18n::tr(source);
                        let row = h.get_all_by_label(label).map(|node| node.rect()).min_by(|a, b| a.left().total_cmp(&b.left())).unwrap();
                        let painted = h.output().shapes.iter().filter_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) if text.galley.job.text == label && text.pos.x < row.right() => Some(text.galley.rect.translate(text.pos.to_vec2())),
                            _ => None,
                        }).collect::<Vec<_>>();
                        assert!(!painted.is_empty(), "missing {label} in {language:?}");
                        for bounds in painted {
                            assert!(row.contains_rect(bounds), "{language:?} / {label} overflows navigation row: {bounds:?} outside {row:?}");
                        }
                    }
                }
            });
        }
    }
}
