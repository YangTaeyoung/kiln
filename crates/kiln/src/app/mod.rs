//! Kiln GUI: 스페이스(워크스페이스) → 페이지 → 카드(터미널·에디터·DB 등) 분할 트리.

use kiln_common::paths::Canonical;
pub mod conn;
mod keys;
mod launchers;
pub mod projects;
mod product_ui;
mod keymap;
pub use keymap::app_shortcut;
mod quick;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod updater;
#[cfg(any(windows, test))]
mod updater_windows;
mod notifications;
mod layout;
mod palette;
mod rotation;
mod settings;
mod state;
pub mod terminal;
mod terminal_completion;
mod tools;
mod open_files;
mod workspace_repos;
mod workspace_activity;
mod workspace_dialog;
mod agent_launch;
mod agent_handover;
mod file_lock;
mod capacity_recovery;
pub mod agent_runtime;
pub mod agent_gui;
pub mod conversation_sync;
mod remote_terminal;
mod pane_layout;
mod agent_request;
mod ui;

use conn::{Conn, ConnEvent};
use egui::{Key, KeyboardShortcut, Modifiers, Rect};
use kiln_common::Theme;
use kiln_common::icons;
use kiln_proto::{SessionId, SpawnSpec};
use layout::{Dir, Nav, Node, PaneId};
use state::{PageP, PaneP, Persist, Settings, WorkspaceP};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use terminal::{LinkTarget, TermView};

pub fn run(path: Option<PathBuf>) -> anyhow::Result<()> {
    run_paths(path.into_iter().collect())
}

pub fn run_paths(paths: Vec<PathBuf>) -> anyhow::Result<()> {
    kiln_common::i18n::set_language(kiln_common::i18n::load_language());
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Kiln")
        .with_inner_size([1400.0, 880.0])
        .with_min_inner_size([720.0, 440.0])
        .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../../../../assets/Kiln.png")).unwrap_or_default());
    if cfg!(target_os = "macos") {
        // 제목 표시줄을 숨기고 내용이 창 위까지 올라가게 한다(신호등 버튼은 상단 바 위에 뜬다).
        viewport = viewport.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false);
    }
    // Honor an isolated Kiln configuration for eframe window geometry as well.
    // Preserve the existing default location for ordinary installations.
    let persistence_path = std::env::var_os("KILN_CONFIG_DIR")
        .map(|directory| PathBuf::from(directory).join("egui.ron"));
    // Show each frame on the next display refresh instead of queuing a second frame ahead.
    let wgpu_options = eframe::egui_wgpu::WgpuConfiguration {
        surface: eframe::egui_wgpu::SurfaceConfig::LOW_LATENCY,
        ..Default::default()
    };
    let options = eframe::NativeOptions {
        viewport, persistence_path, wgpu_options,
        #[cfg(target_os = "macos")]
        event_loop_builder: Some(Box::new(|_| macos::prepare_open_file_events())),
        ..Default::default()
    };
    eframe::run_native("Kiln", options, Box::new(move |cc| {
        #[cfg(target_os = "macos")]
        macos::install_quit_guard(&cc.egui_ctx);
        #[cfg(target_os = "macos")]
        updater::install();
        #[cfg(windows)]
        {
            if let Some(dir) = updater_windows::installed_dir() {
                updater_windows::remove_old_copies(&dir);
            }
            updater_windows::check_daily();
        }
        let mut app = KilnApp::new_paths(&cc.egui_ctx, paths);
        app.quick.register(&cc.egui_ctx);
        if let Some(error)=app.quick.error.clone(){app.toast(kiln_common::i18n::tr("빠른 터미널"),error,ToastKind::Error,None);}
        Ok(Box::new(app))
    }))
        .map_err(|e| anyhow::anyhow!("{e}"))
}

pub enum PaneKind {
    Term { session: Option<SessionId>, pending: Option<u32>, view: Option<TermView> },
    Tool(Box<dyn tools::ToolTab>),
}

pub struct Pane {
    pub id: PaneId,
    pub kind: PaneKind,
    pub cwd: Option<String>,
}

impl Pane {
    pub fn session(&self) -> Option<SessionId> {
        match &self.kind {
            PaneKind::Term { session, .. } => *session,
            PaneKind::Tool(_) => None,
        }
    }

    fn tool(&self) -> Option<&dyn tools::ToolTab> {
        match &self.kind {
            PaneKind::Tool(t) => Some(t.as_ref()),
            PaneKind::Term { .. } => None,
        }
    }
}

pub struct Page {
    pub id: u64,
    pub manual_split: bool,
    pub root: Node,
    pub focused: PaneId,
    pub rects: Vec<(PaneId, Rect)>,
    pub zoomed: Option<PaneId>,
    pub title: Option<String>,
    pub agent_request: Option<PathBuf>,
    pub agent_request_offset: usize,
}

impl Page {
    fn new(id: u64, pane: PaneId) -> Page {
        Page { id, manual_split:false, root: Node::Leaf(pane), focused: pane, rects: vec![], zoomed: None, title: None, agent_request:None,agent_request_offset:0 }
    }
}

pub struct Workspace {
    pub conversation_sync: bool,
    pub id: u64,
    pub name: String,
    pub root: PathBuf,
    pub pages: Vec<Page>,
    pub active_page: usize,
    pub sheet: Option<tools::ToolKind>,
    pub last_inspector: tools::ToolKind,
    pub tools: tools::WorkspaceTools,
    pub renaming: Option<String>,
}

impl Workspace {
    fn page(&self) -> &Page {
        &self.pages[self.active_page.min(self.pages.len() - 1)]
    }

    fn page_mut(&mut self) -> &mut Page {
        let i = self.active_page.min(self.pages.len() - 1);
        &mut self.pages[i]
    }

    fn all_panes(&self) -> Vec<PaneId> {
        self.pages.iter().flat_map(|p| p.root.panes()).collect()
    }
}

pub enum Action {
    NewWorkspace(Option<PathBuf>),
    CreateWorkspace { root: PathBuf, name: String },
    NewWorkspaceAt(PathBuf),
    SelectWorkspace(usize),
    ToggleWorkspaceConversationSync(usize),
    ShowWorkspaceConversationSync(usize),
    CloseWorkspace(usize),
    CloseWorkspaceConfirmed(usize),
    QuitConfirmed,
    QuitPreservingDrafts,
    RenameWorkspace(usize, String),
    NewPage,
    OpenFolder,
    NewAgentTask,
    DirectAgent { tool: kiln_accounts::Tool, cwd: Option<PathBuf> },
    GuiAgent { tool: kiln_accounts::Tool, cwd: Option<PathBuf> },
    GuiAgentWithOptions { tool: kiln_accounts::Tool, cwd: PathBuf, options: agent_gui::LaunchOptions },
    AdoptAgentGui(PaneId),
    OpenAgentFolder(kiln_accounts::Tool),
    OpenSsh { alias: String, config_path: Option<PathBuf> },
    OpenSshConnection { alias: String, config_path: Option<PathBuf>, options: kiln_remote::ssh_config::SshOptions },
    SelectPage(usize),
    ClosePage(usize, bool),
    NextPage(i32),
    Split(Dir),
    SplitPane(PaneId, Dir),
    SplitAgent(PaneId, Dir, kiln_accounts::Tool),
    ClosePane(PaneId, bool),
    CloseActive,
    FocusPane(PaneId),
    RevealPane(PaneId),
    OpenRecent,
    OpenLaunchers,
    OpenProjects,
    OpenRecovery,
    ToggleQuickTerminal,
    ReturnQuickTerminal,
    RunSavedCommand(launchers::SelectedCommand),
    Navigate(Nav),
    Equalize,
    Arrange(Dir),
    ArrangeGrid,
    ToggleAutoFocus,
    ToggleFullscreen,
    ToggleZoom(Option<PaneId>),
    FontDelta(f32),
    OpenLink(LinkTarget),
    RestartPane(PaneId),
    RetryTerminalLaunch(PaneId),
    DiscardTerminalLaunch(PaneId),
    ToggleSidebar,
    ToggleSheet(tools::ToolKind),
    OpenSheet(tools::ToolKind),
    ToggleInspector,
    CloseSheet,
    OpenPalette,
    QuickOpen,
    JumpUnread,
    ToggleNotifications,
    FindInFocused,
    AttachSession(SessionId),
    KillSession(SessionId),
    OpenSettings,
    SetLanguage(kiln_common::i18n::Language),
    /// Reinstall fonts after the interface or terminal font setting changed.
    ApplyFonts,
    OpenTerminalSettings,
    ShowAgentRequest(usize),
    CopyAgentRequest(usize),
    UpgradeDaemon,
    OpenTab(tools::TabFactory),
    CloseTabByKey(String),
    RenamedFile(PathBuf, PathBuf),
    NewTermAt(PathBuf),
    RunInTerminal(String),
    RunInTerminalAt { cwd: PathBuf, command: String },
    LaunchAgent { cwd: PathBuf, program: String, context: String, request: String },
    Toast(String),
    SetTheme(String),
    ImportTheme,
    ReloadThemes,
    RevealSession(SessionId),
    /// 계정 로그인 명령을 새 터미널 카드에서 실행한다.
    RunLogin(kiln_accounts::Tool),
    RestartAgent(PaneId),
    /// 다음 계정으로 바꾸고 세션의 에이전트를 이어서 실행한다.
    RotateAccount(SessionId, kiln_accounts::Tool),
    /// Moves the workspace at the first position to the second, keeping the active workspace.
    MoveWorkspace(usize, usize),
    /// Redeems one reset credit of the active account of the tool.
    RedeemResetCredit(kiln_accounts::Tool),
    /// GitHub 저장소(`owner/name`)를 고른 폴더 아래로 복제하고 새 스페이스로 연다.
    CloneRepo(String),
    /// 현재 스페이스 저장소의 Git 로그 카드를 연다.
    OpenHistory,
}

pub(crate) struct Toast {
    title: String,
    body: String,
    at: Instant,
    kind: ToastKind,
    session: Option<SessionId>,
    /// 알림 안의 버튼(이름, 동작). 누르면 동작을 실행하고 알림을 닫는다.
    button: Option<(String, Action)>,
}

#[derive(PartialEq, Clone, Copy)]
pub(crate) enum ToastKind {
    Info,
    Notify,
    Error,
}

pub(crate) struct Confirm {
    title: String,
    body: String,
    ok: String,
    action: Action,
    /// Present only for a running-process panel close; never mutate settings on cancel.
    skip_running_confirmation: Option<bool>,
}

pub struct KilnApp {
    conn: Conn,
    workspaces: Vec<Workspace>,
    active: usize,
    panes: HashMap<PaneId, Pane>,
    pending_creates: HashMap<u32, PaneId>,
    launch_specs: HashMap<PaneId, SpawnSpec>,
    saved_terminals: HashMap<PaneId, state::SavedTerminal>,
    last_scrollback_poll: Option<Instant>,
    capacity_recovery: capacity_recovery::Recovery,
    agent_handover: agent_handover::Transfers,
    cli_updates: agent_runtime::Updates,
    agy_conversations: agent_runtime::Observer,
    conversation_sync: conversation_sync::Manager,
    cli_restarts: HashMap<PaneId, (SessionId, Instant, SpawnSpec, u8)>,
    cli_confirmations: HashMap<PaneId, Instant>,
    pane_layout: pane_layout::PaneLayout,
    cancelled_creates: std::collections::HashSet<u32>,
    cancelled_sessions: std::collections::HashSet<SessionId>,
    terminal_launch_drafts: HashMap<PaneId, state::TerminalLaunchDraft>,
    next_id: u64,
    settings: Settings,
    sidebar_open: bool,
    toasts: Vec<Toast>,
    confirm: Option<Confirm>,
    quit_confirmed: bool,
    /// An installed update starts the new GUI once this one exits.
    #[cfg_attr(not(windows), allow(dead_code))]
    relaunch_after_update: bool,
    palette: palette::Palette,
    recent_panes: Vec<PaneId>,
    launchers: launchers::Launcher,
    projects: projects::Projects,
    workspace_dialog: Option<workspace_dialog::WorkspaceDialog>,
    keymap: keymap::Keymap,
    quick: quick::QuickTerminal,
    recovery_open: bool,
    recovery_messages: Vec<String>,
    save_error: Option<String>,
    rename_page: Option<(usize, String)>,
    settings_ui: settings::SettingsUi,
    notifications: notifications::NotificationCenter,
    last_saved: Option<Persist>,
    last_save_at: Instant,
    state_writer: state::StateWriter,
    /// Sequence of the newest save whose result has been applied.
    saved_sequence: u64,
    focus_terminal: bool,
    restored: bool,
    window_focused: bool,
    actions: Vec<Action>,
    theme: Theme,
    pending_input: HashMap<PaneId, String>,
    pending_agent_prompts: HashMap<PaneId, String>,
    /// Agent launches whose account environment is prepared off the UI thread.
    preparing_agents: Vec<PreparingAgent>,
    agent_views: HashMap<PaneId, agent_gui::AgentPane>,
    /// Native terminal imports wait for a proven PTY exit before starting a worker.
    agent_gui_imports: HashMap<PaneId, agent_gui::NativeImport>,
    shell_agent_views: HashMap<PaneId, SessionId>,
    shell_agent_drafts: HashMap<PaneId, agent_gui::SavedDraft>,
    shell_agent_scan: Option<kiln_common::task::Task<Vec<(PaneId, SessionId, Result<Option<SpawnSpec>, String>)>>>,
    shell_agent_next_scan: Instant,
    agent_request_view: Option<agent_request::RequestView>,
    db: kiln_db::DbManager,
    rotator: rotation::Rotator,
    clones: (std::sync::mpsc::Sender<Result<PathBuf, String>>, std::sync::mpsc::Receiver<Result<PathBuf, String>>),
}

pub(crate) fn shells() -> &'static [&'static str] {
    &["zsh", "bash", "fish", "sh", "dash", "tcsh", "csh", "nu", "pwsh", "powershell", "cmd", "login", "-zsh", "-bash"]
}

fn is_inspector(kind:tools::ToolKind)->bool {
    matches!(kind,tools::ToolKind::Explorer|tools::ToolKind::Search|tools::ToolKind::Git|tools::ToolKind::PullRequests|tools::ToolKind::Database)
}

fn restored_inspector(last:Option<&str>,sheet:Option<&str>)->tools::ToolKind {
    last.into_iter().chain(sheet).find_map(|value| match value {
        "explorer"|"search"|"git"|"prs"|"db"=>Some(tools::ToolKind::from_str(value)),
        _=>None,
    }).unwrap_or(tools::ToolKind::Explorer)
}

/// Installs the fonts of a test UI, with a steady caret: a blinking one requests repaints, and
/// `Harness::run` waits until there are none.
#[cfg(test)]
pub(crate) fn install_test_fonts(ctx: &egui::Context) {
    kiln_common::fonts::install(ctx);
    ctx.all_styles_mut(|s| s.visuals.text_cursor.blink = false);
}

/// Applies a theme to a test UI. Reading the global theme back would race with tests that change
/// it, and each change requests a repaint.
#[cfg(test)]
pub(crate) fn apply_test_theme(ctx: &egui::Context, name: &str) {
    Theme::set_current(name);
    Theme::by_name(name).apply(ctx);
    ctx.global_style_mut(|s| s.visuals.text_cursor.blink = false);
}

#[cfg(test)]
mod inspector_state_tests {
    use super::*;
    #[test]
    fn remembered_inspector_restores_without_inheriting_secondary_tools() {
        use tools::ToolKind::*;
        assert_eq!(restored_inspector(Some("prs"),Some("db")),PullRequests);
        assert_eq!(restored_inspector(None,Some("git")),Git);
        assert_eq!(restored_inspector(Some("db"),Some("search")),Database);
        assert_eq!(restored_inspector(None,Some("db")),Database);
        assert_eq!(restored_inspector(Some("unknown"),Some("problems")),Explorer);
        assert_eq!(restored_inspector(None,None),Explorer);
        let old:state::WorkspaceP=serde_json::from_str(r#"{"name":"parent","root":"/workspace","sheet":"git"}"#).unwrap();
        assert_eq!(old.last_inspector,None);
        assert_eq!(restored_inspector(old.last_inspector.as_deref(),old.sheet.as_deref()),Git);
    }
}

/// An agent launch whose account environment and record are prepared on a worker.
struct PreparingAgent {
    /// Id of the workspace the launch was requested from.
    workspace: u64,
    split: Option<(u64, PaneId, Dir)>,
    task: kiln_common::task::Task<Result<(SpawnSpec, Option<(agent_launch::Prepared, String)>), String>>,
    request: bool,
}

impl KilnApp {
    /// Installs fonts for the current language and selection and drops terminal glyph caches.
    fn reinstall_fonts(&mut self, ctx: &egui::Context) {
        kiln_common::fonts::install(ctx);
        for pane in self.panes.values_mut() {
            if let PaneKind::Term { view: Some(view), .. } = &mut pane.kind {
                view.invalidate_fonts();
            }
        }
        if let Some(view) = &mut self.quick.view { view.invalidate_fonts(); }
        ctx.request_repaint();
    }

    pub fn new(ctx: &egui::Context, open_path: Option<PathBuf>) -> Self {
        Self::new_paths(ctx, open_path.into_iter().collect())
    }

    fn new_paths(ctx: &egui::Context, open_paths: Vec<PathBuf>) -> Self {
        kiln_common::i18n::set_language(kiln_common::i18n::load_language());
        let load_report = state::load_with_report();
        let persisted = load_report.state;
        kiln_common::fonts::set_selection(persisted.settings.font_selection());
        kiln_common::fonts::install(ctx);
        let first_run = persisted.workspaces.is_empty() && open_paths.is_empty();
        #[cfg(target_os = "macos")]
        let first_run = first_run && !macos::has_open_requests();
        let theme_errors = kiln_common::theme::load_custom_themes(&kiln_common::theme::themes_dir());
        for error in &theme_errors { log::warn!("{error}"); }
        Theme::set_current(&persisted.settings.theme);
        let theme = Theme::current();
        theme.apply(ctx);
        ctx.set_zoom_factor(persisted.settings.ui_scale.clamp(0.6, 2.0));
        let mut app = KilnApp {
            conn: Conn::new(ctx.clone()),
            workspaces: Vec::new(),
            active: 0,
            panes: HashMap::new(),
            pending_creates: HashMap::new(),
            launch_specs: HashMap::new(),
            saved_terminals: HashMap::new(),
            last_scrollback_poll: None,
            capacity_recovery: Default::default(),
            agent_handover: Default::default(),
            cli_updates: Default::default(),
            agy_conversations: Default::default(),
            conversation_sync: Default::default(),
            cli_restarts: HashMap::new(),
            cli_confirmations: HashMap::new(),
            pane_layout: Default::default(),
            cancelled_creates: Default::default(),
            cancelled_sessions: Default::default(),
            terminal_launch_drafts: HashMap::new(),
            next_id: 1,
            settings: persisted.settings.clone(),
            sidebar_open: persisted.sidebar_open || persisted.workspaces.is_empty(),
            toasts: Vec::new(),
            confirm: None,
            quit_confirmed: false,
            relaunch_after_update: false,
            palette: palette::Palette::default(),
            recent_panes: persisted.recent_panes.clone(),
            launchers: launchers::Launcher::default(),
            projects: projects::Projects::default(),
            workspace_dialog: None,
            keymap: keymap::Keymap::load(),
            quick: quick::QuickTerminal::default(),
            recovery_open: load_report.warning.is_some(),
            recovery_messages: load_report.warning.into_iter().collect(),
            save_error: None,
            rename_page: None,
            settings_ui: settings::SettingsUi::default(),
            notifications: notifications::NotificationCenter::new(persisted.notifications.clone()),
            last_saved: None,
            last_save_at: Instant::now(),
            state_writer: state::StateWriter::new(state::path()),
            saved_sequence: 0,
            focus_terminal: true,
            restored: false,
            window_focused: true,
            actions: Vec::new(),
            theme,
            pending_input: HashMap::new(),
            pending_agent_prompts: HashMap::new(),
            preparing_agents: Vec::new(),
            agent_views: HashMap::new(),
            agent_gui_imports: HashMap::new(),
            shell_agent_views: HashMap::new(),
            shell_agent_drafts: HashMap::new(),
            shell_agent_scan: None,
            shell_agent_next_scan: Instant::now(),
            agent_request_view:None,
            db: kiln_db::DbManager::load(),
            rotator: rotation::Rotator::new({
                let m = match std::env::var_os("KILN_ACCOUNTS_SANDBOX") {
                    Some(dir) => kiln_accounts::AccountManager::with_env(kiln_accounts::Env::sandbox(Path::new(&dir), false).0),
                    None => kiln_accounts::AccountManager::load(),
                };
                m.set_repaint_context(ctx);
                m
            }),
            clones: std::sync::mpsc::channel(),
        };
        app.restore(persisted, ctx);
        if !app.recovery_messages.is_empty() && state::path().is_file() {
            let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
            let backup=kiln_common::paths::config_file(&format!("state.recovery-{stamp}.json"));
            match std::fs::copy(state::path(),&backup) {
                Ok(_)=>app.recovery_messages.push(kiln_common::trf!("복원 전 상태 보관: {}",backup.display())),
                Err(error)=>app.recovery_messages.push(kiln_common::trf!("복원 전 상태 백업 실패: {error}")),
            }
        }
        app.open_paths(open_paths, ctx);
        #[cfg(target_os = "macos")]
        app.open_native_paths(ctx);
        if app.workspaces.is_empty() {
            let home = kiln_common::paths::home().unwrap_or_else(|| PathBuf::from("."));
            app.add_workspace(first_workspace(std::env::current_dir().ok(), home), ctx);
        }
        if first_run { let root = app.workspaces[app.active].root.clone(); app.projects.open(&root); }
        app
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn restore(&mut self, mut p: Persist, ctx: &egui::Context) {
        let max_new = p.workspaces.iter().flat_map(|w| w.pages.iter()).flat_map(|pg| pg.panes.iter().map(|x| x.id)).max().unwrap_or(0);
        let max_old = p
            .workspaces
            .iter()
            .flat_map(|w| w.tabs.iter())
            .filter_map(|t| match t {
                state::TabP::Terminal { panes, .. } => panes.iter().map(|x| x.id).max(),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        self.next_id = max_new.max(max_old) + 1000;
        for wp in &mut p.workspaces {
            let mut nid = self.next_id;
            wp.migrate(&mut nid);
            self.next_id = nid + 1;
        }
        for wp in &p.workspaces {
            let id = self.id();
            let mut ws = Workspace {
                conversation_sync: wp.conversation_sync,
                id,
                name: wp.name.clone(),
                root: wp.root.clone(),
                pages: Vec::new(),
                active_page: wp.active_page,
                sheet: wp.sheet.as_deref().map(tools::ToolKind::from_str),
                last_inspector: restored_inspector(wp.last_inspector.as_deref(),wp.sheet.as_deref()),
                tools: tools::WorkspaceTools::new(&wp.root, ctx, self.db.clone(), id),
                renaming: None,
            };
            ws.tools.restore_drafts(&wp.drafts);
            for pg in &wp.pages {
                let mut root = pg.root.clone();
                let mut alive = true;
                for pp in &pg.panes {
                    if pp.tool.as_ref().is_some_and(|t| ws.tools.migrate_remote_directory(t)) {
                        ws.sheet = Some(tools::ToolKind::Remote);
                        if !root.remove(pp.id) { alive = false; }
                        continue;
                    }
                    let kind = match &pp.tool {
                        Some(t) => match ws.tools.restore_tool(t, ctx) {
                            Some(tab) => PaneKind::Tool(tab),
                            None => {
                                self.recovery_messages.push(kiln_common::trf!("{} · 패널 {}를 복원하지 못했습니다. 파일 또는 DB 연결을 확인하세요.", wp.name, pp.id));
                                self.recovery_open=true;
                                // 복원할 수 없는 도구 카드(지워진 파일 등)는 빼고, 페이지가 비면 페이지를 버린다.
                                if !root.remove(pp.id) {
                                    alive = false;
                                }
                                continue;
                            }
                        },
                        None => PaneKind::Term { session: pp.session, pending: None, view: pp.session.map(TermView::new) },
                    };
                    if pp.tool.is_none() {
                        if let Some(terminal) = &pp.terminal {
                            self.saved_terminals.insert(pp.id, terminal.clone());
                        }
                        if let Some(spec) = &pp.launch {
                            if let Some(mut view)=agent_gui::AgentPane::from_spec(spec) {
                                if let Some(draft)=&pp.agent_draft {view.restore_draft(draft.clone());}
                                self.agent_views.insert(pp.id,view);
                            } else if let Some(draft) = &pp.agent_draft {
                                self.shell_agent_drafts.insert(pp.id,draft.clone());
                            }
                            self.launch_specs.insert(pp.id, spec.clone());
                        }
                    }
                    self.panes.insert(pp.id, Pane { id: pp.id, kind, cwd: pp.cwd.clone() });
                }
                let panes = root.panes();
                if alive && !panes.is_empty() && panes.iter().all(|x| self.panes.contains_key(x)) {
                    let focused = if panes.contains(&pg.focused) { pg.focused } else { panes[0] };
                    let pid = self.id();
                    ws.pages.push(Page { id: pid, manual_split:pg.manual_split, zoomed:pg.zoomed.filter(|id|panes.contains(id)), root, focused, rects:vec![],title:pg.title.clone(),agent_request:pg.agent_request.clone(),agent_request_offset:pg.agent_request_offset });
                }
            }
            if ws.pages.is_empty() {
                let pane = self.new_term_pane(Some(wp.root.to_string_lossy().into_owned()));
                let pid = self.id();
                ws.pages.push(Page::new(pid, pane));
            }
            ws.active_page = ws.active_page.min(ws.pages.len() - 1);
            for navigation in ws.tools.drafts().remote {
                if navigation.pending_operation.is_some() {
                    self.recovery_messages.push(format!("{} — {}", navigation.profile.name, kiln_common::i18n::tr("이전 원격 전송의 결과를 새로고침해 확인하세요. 작업을 자동으로 재실행하지 않았습니다.")));
                    self.recovery_open = true;
                }
            }
            self.workspaces.push(ws);
        }
        self.active = p.active.min(self.workspaces.len().saturating_sub(1));
        for draft in p.terminal_launch_drafts {
            if self.panes.get(&draft.pane).is_some_and(|p| matches!(p.kind, PaneKind::Term { .. })) {
                self.terminal_launch_drafts.insert(draft.pane, draft);
                self.recovery_open = true;
            }
        }
    }

    fn persist(&self) -> Persist {
        let workspaces = self
            .workspaces
            .iter()
            .map(|w| WorkspaceP {
                conversation_sync: w.conversation_sync,
                name: w.name.clone(),
                root: w.root.clone(),
                active_page: w.active_page,
                sheet: w.sheet.map(|k| k.as_str().to_string()),
                last_inspector: Some(w.last_inspector.as_str().to_owned()),
                drafts: w.tools.drafts(),
                pages: w
                    .pages
                    .iter()
                    .map(|pg| PageP {
                        manual_split:pg.manual_split,
                        zoomed:pg.zoomed,
                        root: pg.root.clone(),
                        focused: pg.focused,
                        title: pg.title.clone(),
                        agent_request:pg.agent_request.clone(),agent_request_offset:pg.agent_request_offset,
                        panes: pg
                            .root
                            .panes()
                            .iter()
                            .filter_map(|p| self.panes.get(p))
                            .map(|p| PaneP {
                                id: p.id,
                                session: p.session(),
                                cwd: p.session().and_then(|s| self.conn.infos.get(&s)).and_then(|i| i.cwd.clone()).or_else(|| p.cwd.clone()),
                                tool: p.tool().and_then(|t| t.persist()),
                                terminal: self.saved_terminals.get(&p.id).cloned(),
                                launch: self.launch_specs.get(&p.id).cloned(),
                                agent_draft: self.agent_views.get(&p.id).map(agent_gui::AgentPane::draft)
                                    .or_else(|| self.shell_agent_drafts.get(&p.id).cloned()),
                            })
                            .collect(),
                    })
                    .collect(),
                ..Default::default()
            })
            .collect();
        let mut launch_drafts: std::collections::BTreeMap<_, _> = self.terminal_launch_drafts.iter().map(|(id,draft)| (*id,draft.clone())).collect();
        for (pane, command) in &self.pending_input {
            launch_drafts.insert(*pane, state::TerminalLaunchDraft { pane:*pane, command:Some(command.trim_end_matches('\r').to_owned()), reason:kiln_common::i18n::tr("실행 확인 전 종료된 요청입니다. 실행 여부를 확인하고 다시 시작하세요.").into() });
        }
        Persist { workspaces, active: self.active, settings: self.settings.clone(), sidebar_open: self.sidebar_open, notifications: self.notifications.items.clone(), recent_panes: self.recent_panes.clone(), terminal_launch_drafts:launch_drafts.into_values().collect() }
    }

    /// Unforced saves are written by the state writer thread; forced saves are durable on return.
    fn save_if_changed(&mut self, force: bool) {
        for (sequence, snapshot, result) in self.state_writer.completed() {
            self.finish_save(sequence, snapshot, result);
        }
        if !force && self.last_save_at.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.last_save_at = Instant::now();
        let p = self.persist();
        // Closing requires a durable checkpoint even when the in-memory state
        // is unchanged: the file may have been removed, blocked or corrupted.
        if force {
            let (sequence, result) = self.state_writer.save_now(&p);
            self.finish_save(sequence, p, result);
        } else if self.last_saved.as_ref() != Some(&p) {
            self.state_writer.submit(p);
        }
    }

    /// Applies a save result unless a newer save has already been applied.
    fn finish_save(&mut self, sequence: u64, snapshot: Persist, result: Result<(), String>) {
        if sequence <= self.saved_sequence {
            return;
        }
        self.saved_sequence = sequence;
        match result {
            Ok(()) => { self.last_saved = Some(snapshot); self.save_error = None; }
            Err(error) => {
                if self.save_error.as_ref() != Some(&error) { self.toast(kiln_common::i18n::tr("작업 상태 저장 실패"), &error, ToastKind::Error, None); }
                self.save_error = Some(error);
            }
        }
    }

    fn new_term_pane(&mut self, cwd: Option<String>) -> PaneId {
        let id = self.id();
        self.panes.insert(id, Pane { id, kind: PaneKind::Term { session: None, pending: None, view: None }, cwd });
        id
    }

    fn workspace_of(&self, pane: PaneId) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.pages.iter().any(|p| p.root.panes().contains(&pane)))
    }

    fn spawn_for_pane(&mut self, pane: PaneId) {
        if self.terminal_launch_drafts.contains_key(&pane) { return; }
        let shell = self.settings.shell.clone();
        let ws_info = self.workspace_of(pane).map(|w| (w.root.to_string_lossy().into_owned(), w.name.clone()));
        let connected = self.conn.is_connected();
        let Some(p) = self.panes.get_mut(&pane) else { return };
        let cwd = p.cwd.clone();
        let PaneKind::Term { pending, .. } = &mut p.kind else { return };
        if pending.is_some() || !connected {
            return;
        }
        let mut spec = self.launch_specs.get(&pane).cloned().unwrap_or_else(|| SpawnSpec {
            cwd: cwd.or_else(|| ws_info.as_ref().map(|w| w.0.clone())),
            program: if shell.is_empty() { None } else { Some(shell) },
            cols: 100,
            rows: 30,
            workspace: ws_info.as_ref().map(|w| w.1.clone()),
            ..Default::default()
        });
        let saved_terminal = self.saved_terminals.get(&pane);
        if spec.name.is_none() {
            spec.name = saved_terminal.and_then(|terminal| terminal.title.clone());
        }
        if spec.workspace.is_none() { spec.workspace = ws_info.map(|w| w.1); }
        // New sessions start at the size of the largest terminal drawn in the latest pass.
        if let Some((cols, rows)) = self.conn.terminal_grid() {
            spec.cols = cols;
            spec.rows = rows;
        }
        let scrollback = saved_terminal.map_or("", |terminal| terminal.scrollback.as_str());
        if let Some(req) = self.conn.create_with_scrollback(spec, scrollback) {
            *pending = Some(req);
            self.pending_creates.insert(req, pane);
        }
    }

    fn reopen_terminal(&mut self, pane: PaneId, previous_session: Option<SessionId>) {
        let spec = self.launch_specs.get(&pane).map_or(Ok(None), |saved| {
            if let Some(spec) = agent_gui::reopen_spec(saved, previous_session)? {
                return Ok(Some(spec));
            }
            agent_runtime::record_path(saved)
                .map(|path| agent_runtime::reopen(&path, &self.rotator.mgr))
                .transpose()
        });

        if let Some(Pane { kind: PaneKind::Term { session, view, .. }, .. }) = self.panes.get_mut(&pane) {
            *session = None;
            *view = None;
        }
        if self.quick.pane == Some(pane) {
            self.quick.view = None;
            self.quick.focus_pending = self.quick.open;
        }
        match spec {
            Ok(Some(spec)) => {
                let shell_view = self.shell_agent_views.remove(&pane).is_some();
                if (shell_view || !self.agent_views.contains_key(&pane))
                    && let Some(mut view) = agent_gui::AgentPane::from_spec(&spec)
                {
                    if let Some(draft) = self.agent_views.get(&pane).map(agent_gui::AgentPane::draft)
                        .or_else(|| self.shell_agent_drafts.remove(&pane))
                    {
                        view.restore_draft(draft);
                    }
                    self.agent_views.insert(pane, view);
                }
                self.launch_specs.insert(pane, spec);
            }
            Ok(_) => {}
            Err(error) => {
                self.retain_terminal_launch(pane, error.to_string());
                return;
            }
        }
        self.spawn_for_pane(pane);
        // The saved view may have already consumed the startup focus request.
        // Its replacement uses a different terminal widget once the shell starts.
        if self.focused_pane() == Some(pane) {
            self.focus_terminal = true;
        }
    }

    fn remember_terminal(&mut self, pane: PaneId, session: SessionId) {
        let Some(info) = self.conn.infos.get(&session) else { return; };
        let terminal = self.saved_terminals.entry(pane).or_default();
        terminal.owner = Some(info.into());
        let process = info.fg_process.as_deref().unwrap_or("");
        if let Some(title) = info.name.clone().or_else(|| ui::meaningful_title(&info.title, process, info.cwd.as_deref())) {
            terminal.title = Some(title);
        }
        if let Some(cwd) = &info.cwd
            && let Some(pane) = self.panes.get_mut(&pane)
            && pane.cwd.as_ref() != Some(cwd)
        {
            pane.cwd = Some(cwd.clone());
        }
    }

    fn request_cli_restart(&mut self, pane: PaneId) {
        if self.cli_restarts.contains_key(&pane) {
            return;
        }
        let Some(session) = self.panes.get(&pane).and_then(Pane::session) else {
            return;
        };
        let result = self
            .launch_specs
            .get(&pane)
            .and_then(agent_runtime::record_path)
            .ok_or_else(|| anyhow::anyhow!("untracked panel"))
            .and_then(|path| {
                let record = agent_runtime::read(&path)?;
                self.rotator
                    .mgr
                    .validate_launch_environment(record.tool, &record.spec.env)?;
                agent_runtime::resume(&path)
            });
        let spec = match result {
            Ok(spec) => spec,
            Err(_) => {
                self.toast(kiln_common::i18n::tr("세션을 재시작할 수 없습니다"), kiln_common::i18n::tr("원래 계정 또는 대화 ID가 확인되지 않았습니다. CLI에서 /resume으로 대화를 선택하세요."), ToastKind::Error, Some(session));
                return;
            }
        };
        let exited = self
            .conn
            .infos
            .get(&session)
            .is_some_and(|info| info.exited.is_some());
        if !self.conn.is_connected() {
            return;
        }
        if !exited {
            self.conn.input(session, vec![3]);
        }
        self.cli_restarts
            .insert(pane, (session, Instant::now(), spec, 1));
    }

    fn tick_cli_updates(&mut self, ctx: &egui::Context) {
        let updated = self.cli_updates.tick(self.settings.cli_auto_update);
        if self.settings.cli_restart_after_update && !updated.is_empty() {
            let candidates = self
                .launch_specs
                .iter()
                .filter_map(|(pane, spec)| {
                    let path = agent_runtime::record_path(spec)?;
                    let record = agent_runtime::read(&path).ok()?;
                    if conversation_sync::handover::blocked(&kiln_common::paths::config_dir(), &path, &record) { return None; }
                    let index = match record.tool {
                        kiln_accounts::Tool::Claude => 0,
                        kiln_accounts::Tool::Codex => 1,
                        kiln_accounts::Tool::Antigravity => 2,
                        kiln_accounts::Tool::Other(_) => return None,
                    };
                    let version = &self.cli_updates.versions[index];
                    (updated.contains(&record.tool)
                        && record.confirmed
                        && record.conversation.is_some()
                        && record.version != version.installed
                        && record.spec.program.as_deref()
                            == version.binary.as_ref().and_then(|p| p.to_str()))
                    .then_some(*pane)
                })
                .collect::<Vec<_>>();
            for pane in candidates {
                self.request_cli_restart(pane);
            }
        }
        let mut ready = vec![];
        let mut failed = vec![];
        for (pane, (session, since, _, _)) in &self.cli_restarts {
            if let Some(info) = self.conn.infos.get(session) {
                if info.exited.is_some() {
                    ready.push(*pane);
                } else if since.elapsed() > Duration::from_secs(15) {
                    failed.push(*pane);
                }
            } else if since.elapsed() > Duration::from_secs(15) {
                failed.push(*pane);
            }
        }
        for (session, since, _, tries) in self.cli_restarts.values_mut() {
            if !ready
                .iter()
                .any(|pane| self.panes.get(pane).and_then(Pane::session) == Some(*session))
                && *tries < 3
                && since.elapsed() > Duration::from_secs(u64::from(*tries) * 2)
                && self.conn.is_connected()
            {
                self.conn.input(*session, vec![3]);
                *tries += 1;
            }
        }
        for pane in ready {
            let (session, _, spec, _) = self.cli_restarts.remove(&pane).unwrap();
            // The old CLI has exited. Do not kill it or issue a /resume into a running TUI.
            if let Some(path) = agent_runtime::record_path(&spec) {
                match agent_runtime::renew(&path) {
                    Ok(spec) => {
                        if !self.conn.kill(session) {
                            continue;
                        }
                        if let Some(p) = self.panes.get_mut(&pane) {
                            p.kind = PaneKind::Term {
                                session: None,
                                pending: None,
                                view: None,
                            };
                        }
                        self.launch_specs.insert(pane, spec);
                        self.cli_confirmations.insert(pane, Instant::now());
                        self.spawn_for_pane(pane);
                    }
                    Err(_) => self.toast(
                        kiln_common::i18n::tr("세션을 재시작할 수 없습니다"),
                        kiln_common::i18n::tr("CLI 실행 경로와 대화 ID를 확인하세요."),
                        ToastKind::Error,
                        Some(session),
                    ),
                }
            }
        }
        for pane in failed {
            let (session, _, _, _) = self.cli_restarts.remove(&pane).unwrap();
            self.toast(kiln_common::i18n::tr("세션 재시작 대기"),kiln_common::i18n::tr("CLI가 종료되지 않았습니다. 실행을 종료한 뒤 패널 메뉴에서 같은 대화로 재시작하세요."),ToastKind::Error,Some(session));
        }
        let confirmed = self
            .cli_confirmations
            .iter()
            .filter_map(|(pane, since)| {
                let record = self
                    .launch_specs
                    .get(pane)
                    .and_then(agent_runtime::record_path)
                    .and_then(|p| agent_runtime::read(&p).ok());
                (record.is_some_and(|r| r.confirmed) || since.elapsed() > Duration::from_secs(30))
                    .then_some((*pane, since.elapsed() > Duration::from_secs(30)))
            })
            .collect::<Vec<_>>();
        for (pane, timed_out) in confirmed {
            self.cli_confirmations.remove(&pane);
            if timed_out {
                let session = self.panes.get(&pane).and_then(Pane::session);
                self.toast(kiln_common::i18n::tr("세션 재시작 확인 필요"),kiln_common::i18n::tr("새 CLI에서 원래 대화가 확인되지 않았습니다. 패널 출력을 확인한 뒤 다시 시도하세요."),ToastKind::Error,session);
            }
        }
        ctx.request_repaint_after(
            if !self.cli_confirmations.is_empty()
                || !self.cli_restarts.is_empty()
                || self.cli_updates.versions.iter().any(|v| v.busy)
            {
                Duration::from_millis(250)
            } else {
                Duration::from_secs(60)
            },
        );
    }

    /// Prepares an agent's account environment and launch record on a worker; the page
    /// opens in the requesting workspace once they are ready.
    fn prepare_agent(&mut self, tool: kiln_accounts::Tool, cwd: PathBuf, request: Option<(String,String,String)>, gui: bool, ctx: &egui::Context) {
        self.prepare_agent_with_options(tool,cwd,request,gui,agent_gui::LaunchOptions::Inherited,ctx);
    }

    fn prepare_agent_with_options(&mut self, tool: kiln_accounts::Tool, cwd: PathBuf, request: Option<(String,String,String)>, gui: bool, options: agent_gui::LaunchOptions, ctx: &egui::Context) {
        let accounts = self.rotator.mgr.clone();
        let is_request=request.is_some();
        let task = kiln_common::task::Task::spawn(ctx, move || {
            if !cwd.is_dir(){return Err(kiln_common::i18n::tr("워크스페이스 폴더를 찾을 수 없습니다.").into());}
            accounts.adopt_external_login(tool);
            let gui=agent_launch::opens_gui(tool,gui,is_request);
            let prepared=match &request {
                Some((_,context,prompt))=>Some((agent_launch::prepare(tool,context,prompt)?,prompt.clone())),
                None=>None,
            };
            let result=if gui {
                let initial_prompt=request.as_ref().map(|(_,context,prompt)|format!("{context}\n## 사용자 요청\n{prompt}"));
                agent_gui::prepare_with_options(tool,cwd,&accounts,initial_prompt,options).map_err(|e|e.to_string())
            }else{
                agent_runtime::managed(tool,cwd,&accounts).and_then(|spec|match &prepared {
                    Some((prepared,_))=>agent_runtime::request_spec(&spec,&prepared.request_path),None=>Ok(spec),
                }).map_err(|e|e.to_string())
            };
            match result {
                Ok(spec)=>Ok((spec,prepared)),
                Err(error)=>{if let Some((prepared,_))=prepared{let _=std::fs::remove_file(prepared.request_path);}Err(error)}
            }
        });
        let workspace=self.ws().id;
        self.preparing_agents.push(PreparingAgent {workspace,split:None,task,request:is_request});
    }

    fn tick_shell_agents(&mut self, ctx: &egui::Context) {
        if let Some(results) = self.shell_agent_scan.as_mut().and_then(|task|task.take()) {
            self.shell_agent_scan = None;
            for (pane, session, result) in results {
                if self.panes.get(&pane).and_then(Pane::session) != Some(session) { continue; }
                match result {
                    Ok(Some(spec)) => {
                        let Some(descriptor) = agent_gui::descriptor(&spec) else { continue; };
                        let attached = self.shell_agent_views.get(&pane) == Some(&session)
                            && self.agent_views.get(&pane).is_some_and(|view|view.descriptor.id == descriptor.id);
                        let detached = spec.env.iter().any(|(key,value)|key == "KILN_SHELL_GUI_DETACHED" && value == "1");
                        if attached {
                            if !detached && let Some(view) = self.agent_views.get_mut(&pane) { view.mark_shell_attached(); }
                            continue;
                        }
                        if self.agent_views.contains_key(&pane) && !self.shell_agent_views.contains_key(&pane) { continue; }
                        if let Some(view) = self.agent_views.get_mut(&pane)
                            && view.descriptor.id != descriptor.id && view.has_draft() {
                            // A newer CLI in the same shell does not own the previous
                            // conversation's unsent or unconfirmed work.
                            view.mark_shell_detached();
                            continue;
                        }
                        let previous = self.launch_specs.get(&pane).and_then(|original|original.env.iter().find(|(key,_)|key == "KILN_SHELL_GUI_AGENT")).map(|(_,id)|id.as_str());
                        if self.shell_agent_drafts.contains_key(&pane) && previous != Some(descriptor.id.as_str()) { continue; }
                        if let Some(mut view) = agent_gui::AgentPane::from_spec(&spec) {
                            view.transcript.presentation = agent_gui::Presentation::Terminal;
                            let default_shell = SpawnSpec {
                                cwd: Some(descriptor.cwd.to_string_lossy().into_owned()),
                                program: (!self.settings.shell.is_empty()).then(||self.settings.shell.clone()),
                                ..Default::default()
                            };
                            {
                                let original = self.launch_specs.entry(pane).or_insert(default_shell);
                                let previous = original.env.iter().find(|(key,_)|key == "KILN_SHELL_GUI_AGENT").map(|(_,id)|id.clone());
                                if previous.as_deref() == Some(&descriptor.id)
                                    && let Some(draft) = self.shell_agent_drafts.remove(&pane) { view.restore_draft(draft); }
                                original.env.retain(|(key,_)|key != "KILN_SHELL_GUI_AGENT");
                                original.env.push(("KILN_SHELL_GUI_AGENT".into(),descriptor.id));
                            }
                            if detached { view.mark_shell_detached(); view.preview_shell_presentation(agent_gui::Presentation::Gui); }
                            self.agent_views.insert(pane,view);
                            self.shell_agent_views.insert(pane,session);
                        }
                    }
                    Ok(None) => {
                        if self.shell_agent_views.contains_key(&pane) {
                            if let Some(view) = self.agent_views.get_mut(&pane)
                                && view.has_draft() {
                                // Preserve the draft and exact identity after host exit;
                                // clearing it explicitly lets a later scan retire this view.
                                view.mark_shell_detached();
                            } else {
                                self.shell_agent_views.remove(&pane);
                                self.agent_views.remove(&pane);
                                if let Some(spec) = self.launch_specs.get_mut(&pane) {
                                    spec.env.retain(|(key, _)| key != "KILN_SHELL_GUI_AGENT");
                                }
                            }
                        }
                    }
                    Err(_) => {
                        if let Some(view) = self.agent_views.get_mut(&pane)
                            && self.shell_agent_views.contains_key(&pane) { view.transport_unverified(); }
                    }
                }
            }
        }
        self.shell_agent_views.retain(|pane,session|self.panes.get(pane).and_then(Pane::session) == Some(*session));
        self.shell_agent_drafts.retain(|pane,_|self.panes.contains_key(pane));
        if self.shell_agent_scan.is_none() && Instant::now() >= self.shell_agent_next_scan
            && self.conn.is_connected() && self.conn.sessions_listed {
            self.shell_agent_next_scan = Instant::now() + Duration::from_millis(400);
            ctx.request_repaint_after(Duration::from_millis(400));
            let sessions: Vec<_> = self.panes.iter().filter_map(|(pane,term)| {
                if self.agent_views.contains_key(pane) && !self.shell_agent_views.contains_key(pane) { return None; }
                let session = term.session()?;
                self.conn.infos.get(&session).filter(|info| info.exited.is_none())?;
                let saved = self.shell_agent_drafts.contains_key(pane).then(|| self.launch_specs.get(pane)
                    .and_then(|spec| spec.env.iter().find(|(key,_)|key == "KILN_SHELL_GUI_AGENT")).map(|(_,id)|id.clone())).flatten();
                Some((*pane,session,saved))
            }).collect();
            if !sessions.is_empty() {
                self.shell_agent_scan = Some(kiln_common::task::Task::spawn(ctx, move || sessions.into_iter().map(|(pane,session,saved)| {
                    let result = agent_gui::shell_binding(session).and_then(|live| match (live,saved) {
                        (Some(spec),_) => Ok(Some(spec)),
                        (None,Some(id)) => agent_gui::saved_shell_spec(session,&id).map(Some),
                        (None,None) => Ok(None),
                    });
                    (pane,session,result.map_err(|error|error.to_string()))
                }).collect()));
            }
        }
    }

    fn tick_agent_gui_imports(&mut self, ctx: &egui::Context) {
        let panes: Vec<_> = self.agent_gui_imports.keys().copied().collect();
        for pane in panes {
            if !self.panes.contains_key(&pane) { self.agent_gui_imports.remove(&pane); continue; }
            let import = self.agent_gui_imports.get_mut(&pane).unwrap();
            if let Some(error) = import.take_error() { self.toast(kiln_common::i18n::tr("대화로 전환할 수 없습니다"), error, ToastKind::Error, None); }
            let import = self.agent_gui_imports.get_mut(&pane).unwrap();
            if import.cancelled() { self.agent_gui_imports.remove(&pane); continue; }
            if import.task.is_none() {
                // A disconnected transport or missing list entry never proves exit.
                let exited = self.conn.is_connected() && self.conn.sessions_listed
                    && self.conn.infos.get(&import.session).is_some_and(|info| info.exited.is_some());
                if !exited || import.bridge_pending() { continue; }
                import.task = Some(import.prepare_task(ctx));
            }
            let result = import.task.as_mut().and_then(|task|task.take());
            if let Some(result) = result {
                let return_to_terminal = import.cancel_requested();
                self.agent_gui_imports.remove(&pane);
                match result {
                    Ok(spec) => {
                        if let Some(mut view) = agent_gui::AgentPane::from_spec(&spec) {
                            if return_to_terminal { view.defer_terminal_after_native_exit(); }
                            self.agent_views.insert(pane, view);
                        }
                        self.launch_specs.insert(pane, spec);
                        if let Some(Pane {kind: PaneKind::Term {session, pending, ..}, ..}) = self.panes.get_mut(&pane) {
                            *session = None; *pending = None;
                        }
                        self.pending_input.remove(&pane);
                        self.pending_agent_prompts.remove(&pane);
                        self.spawn_for_pane(pane);
                        self.focus_terminal = true;
                    }
                    Err(error) => self.toast(kiln_common::i18n::tr("대화로 전환할 수 없습니다"), error, ToastKind::Error, None),
                }
            }
        }
    }

    fn start_prepared_agents(&mut self, ctx: &egui::Context) {
        let mut index = 0;
        while index < self.preparing_agents.len() {
            if self.preparing_agents[index].task.is_pending() {
                index += 1;
                continue;
            }
            let PreparingAgent { workspace, split, mut task, request: _ } = self.preparing_agents.remove(index);
            let result = task
                .take()
                .unwrap_or_else(|| Err(kiln_common::i18n::tr("작업을 시작할 수 없습니다").into()));
            let target = self.workspaces.iter().position(|w| w.id == workspace);
            match (result, target) {
                (Ok((spec,request)), Some(target)) => {
                    if let Some((page, anchor, dir)) = split {
                        self.open_agent_split(target, page, anchor, dir, spec);
                    } else {
                        self.open_agent_page(target, spec, request, ctx);
                    }
                }
                (result, _) => {
                    if let Ok((_,Some((prepared,_))))=&result {
                        let path=prepared.request_path.clone();
                        let _=kiln_common::task::Task::spawn(ctx,move ||std::fs::remove_file(path));
                    }
                    if let Err(error) = result {
                        self.toast(kiln_common::i18n::tr("작업을 시작할 수 없습니다"), error, ToastKind::Error, None);
                    }
                }
            }
        }
    }

    fn open_agent_split(&mut self, workspace: usize, page_id: u64, anchor: PaneId, dir: Dir, spec: SpawnSpec) {
        let Some(page_index) = self.workspaces[workspace].pages.iter().position(|p| p.id == page_id) else { return; };
        let pane = self.new_term_pane(spec.cwd.clone());
        let page = &mut self.workspaces[workspace].pages[page_index];
        if !page.root.split(anchor, dir, pane) {
            self.panes.remove(&pane);
            return;
        }
        page.focused = pane;
        page.zoomed = None;
        if let Some(view)=agent_gui::AgentPane::from_spec(&spec){self.agent_views.insert(pane,view);}
        self.launch_specs.insert(pane, spec);
        self.spawn_for_pane(pane);
        if workspace == self.active && page_index == self.ws().active_page {
            self.focus_terminal = true;
        }
    }

    fn split_cwd(&self, target: PaneId) -> Option<String> {
        self.panes.get(&target).and_then(|p| p.session())
            .and_then(|s| self.conn.infos.get(&s)).and_then(|i| i.cwd.clone())
            .or_else(|| self.panes.get(&target).and_then(|p| p.cwd.clone()))
            .or_else(|| self.workspaces.get(self.active).map(|w| w.root.to_string_lossy().into_owned()))
    }

    fn open_agent_page(&mut self, target: usize, spec: SpawnSpec, request: Option<(agent_launch::Prepared, String)>, ctx: &egui::Context) {
        let pane = self.new_term_pane(spec.cwd.clone());
        let pid = self.id();
        let mut page = Page::new(pid, pane);
        let reveal = request.is_none();
        match request {
            Some((prepared, prompt)) => {
                page.title = Some(prepared.title);
                page.agent_request = Some(prepared.request_path);
                page.agent_request_offset = prepared.request_offset;
                self.pending_agent_prompts.insert(pane, prompt);
                let ws = &mut self.workspaces[target];
                ws.tools.close_agent_task();
                ws.sheet = None;
            }
            // Agent tasks keep following their live CLI title.
            None => page.title = spec.name.clone().filter(|name| !kiln_accounts::Tool::every().any(|tool| tool.display_name() == name)),
        }
        if let Some(view)=agent_gui::AgentPane::from_spec(&spec){self.agent_views.insert(pane,view);}
        self.launch_specs.insert(pane, spec);
        let ws = &mut self.workspaces[target];
        ws.pages.push(page);
        ws.active_page = ws.pages.len() - 1;
        self.spawn_for_pane(pane);
        if target == self.active {
            self.focus_terminal = true;
            if reveal {
                self.reveal_work_surface(ctx);
            }
        }
    }

    fn launch_terminal_page(&mut self, spec: SpawnSpec, ctx: &egui::Context) {
        let pane = self.new_term_pane(spec.cwd.clone());
        let pid = self.id();
        let mut page = Page::new(pid, pane);
        // Agent tasks keep following their live CLI title. SSH aliases remain
        // stable because a remote shell may publish only its working directory.
        page.title = spec.name.clone().filter(|name| !kiln_accounts::Tool::every().any(|tool| tool.display_name() == name));
        self.launch_specs.insert(pane, spec);
        let ws = self.ws();
        ws.pages.push(page);
        ws.active_page = ws.pages.len() - 1;
        self.spawn_for_pane(pane);
        self.focus_terminal = true;
        self.reveal_work_surface(ctx);
    }

    fn add_workspace(&mut self, root: PathBuf, ctx: &egui::Context) {
        let root = normalize_path(root.canonical().unwrap_or(root));
        if let Some(index) = self.workspaces.get(self.active).filter(|ws|normalize_path(ws.tools.canonical_root().to_owned())==root).map(|_|self.active).or_else(||self.workspaces.iter().position(|ws| normalize_path(ws.tools.canonical_root().to_owned()) == root)) {
            self.active = index;
            self.focus_terminal = true;
            self.reveal_work_surface(ctx);
            return;
        }
        let name = root.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| root.to_string_lossy().into_owned());
        self.create_workspace(root, name, ctx);
    }

    fn create_workspace(&mut self, root: PathBuf, name: String, ctx: &egui::Context) -> bool {
        let root=normalize_path(root.canonical().unwrap_or(root));
        if !root.is_dir() || !workspace_dialog::valid_name(&name) {
            self.toast(kiln_common::i18n::tr("워크스페이스를 만들 수 없습니다"), root.display().to_string(), ToastKind::Error, None);
            return false;
        }
        let name=name.trim().to_owned();
        if self.workspaces.iter().any(|w|w.name==name && w.tools.canonical_root()==root) {
            self.toast(kiln_common::i18n::tr("이 폴더에 같은 이름의 워크스페이스가 있습니다."), name, ToastKind::Error, None);
            return false;
        }
        let pane = self.new_term_pane(Some(root.to_string_lossy().into_owned()));
        let (wid, pid) = (self.id(), self.id());
        let conversation_sync = self.workspaces.iter().any(|w| w.conversation_sync && w.tools.canonical_root() == root);
        self.workspaces.push(Workspace {
            conversation_sync,
            id: wid,
            name,
            tools: tools::WorkspaceTools::new(&root, ctx, self.db.clone(), wid),
            root,
            pages: vec![Page::new(pid, pane)],
            active_page: 0,
            sheet: None,
            last_inspector: tools::ToolKind::Explorer,
            renaming: None,
        });
        self.active = self.workspaces.len() - 1;
        self.focus_terminal = true;
        true
    }

    fn ws(&mut self) -> &mut Workspace {
        let i = self.active.min(self.workspaces.len() - 1);
        &mut self.workspaces[i]
    }

    fn focused_pane(&self) -> Option<PaneId> {
        self.workspaces.get(self.active).and_then(|w| w.pages.get(w.active_page)).map(|page| page.focused)
    }

    fn focused_session(&self) -> Option<SessionId> {
        self.focused_pane().and_then(|p| self.panes.get(&p)).and_then(|p| p.session())
    }

    fn focused_cwd(&self) -> Option<String> {
        self.focused_session().and_then(|s| self.conn.infos.get(&s)).and_then(|i| i.cwd.clone())
    }

    fn pane_is_busy(&self, pane: PaneId) -> Option<String> {
        if let Some(view)=self.agent_views.get(&pane){return view.busy().then(||view.descriptor.tool.display_name().into());}
        let s = self.panes.get(&pane)?.session()?;
        let info = self.conn.infos.get(&s)?;
        if info.exited.is_some() {
            return None;
        }
        let fg = info.fg_process.clone()?;
        if shells().contains(&fg.as_str()) { None } else { Some(fg) }
    }

    fn drop_pane(&mut self, p: PaneId) {
        self.agent_views.remove(&p);
        self.agent_gui_imports.remove(&p);
        self.pending_input.remove(&p);
        self.launch_specs.remove(&p);
        self.saved_terminals.remove(&p);
        self.cli_restarts.remove(&p);self.cli_confirmations.remove(&p);
        self.pending_agent_prompts.remove(&p);
        self.terminal_launch_drafts.remove(&p);
        let requests: Vec<_> = self.pending_creates.iter().filter_map(|(req,pane)| (*pane==p).then_some(*req)).collect();
        for req in requests { self.pending_creates.remove(&req); self.cancelled_creates.insert(req); }
        if let Some(pane) = self.panes.remove(&p) {
            if let Some(s) = pane.session() {
                self.conn.kill(s);
            }
        }
    }

    fn block_disconnected_close(&mut self, panes: &[PaneId]) -> bool {
        if !self.conn.is_connected() && panes.iter().any(|id| self.panes.get(id).and_then(Pane::session).is_some()) {
            self.toast(kiln_common::i18n::tr("연결 후 종료할 수 있습니다"), kiln_common::i18n::tr("세션을 종료하지 못해 패널을 유지했습니다. 연결이 복구되면 다시 닫으세요."), ToastKind::Error, None);
            return true;
        }
        false
    }

    fn retain_terminal_launch(&mut self, pane: PaneId, reason: String) {
        let command = self.pending_input.remove(&pane).map(|input| input.trim_end_matches('\r').to_owned());
        self.terminal_launch_drafts.insert(pane, state::TerminalLaunchDraft { pane, command, reason });
        self.recovery_open = true;
    }

    pub(crate) fn terminal_launch_error(&self, pane: PaneId) -> Option<&str> {
        self.terminal_launch_drafts.get(&pane).map(|draft| draft.reason.as_str())
    }

    /// Open a tool without evicting another saved document. The first tool sits
    /// beside a terminal; subsequent tools get persistent tasks of their own.
    fn place_card(&mut self, kind: PaneKind) -> PaneId {
        let has_tool = self.ws().page().root.panes().iter().any(|p| self.panes.get(p).and_then(Pane::tool).is_some());
        let id = self.id();
        self.panes.insert(id, Pane { id, kind, cwd: None });
        if has_tool {
            let page_id = self.id();
            let ws = self.ws();
            ws.pages.push(Page::new(page_id, id));
            ws.active_page = ws.pages.len() - 1;
        } else {
            let page = self.ws().page_mut();
            let focused = page.focused;
            page.root.split(focused, Dir::Horizontal, id);
            page.focused = id;
            page.zoomed = None;
        }
        id
    }

    // ---------- 동작 ----------

    fn apply(&mut self, a: Action, ctx: &egui::Context) {
        self.cancel_pane_layout();
        match a {
            Action::NewAgentTask => {
                self.workspaces[self.active].tools.open_agent_task();
                self.workspaces[self.active].sheet=Some(tools::ToolKind::Git);
                self.focus_terminal=false;
            }
            Action::OpenFolder => {
                let root = self.workspaces[self.active].root.clone();
                if let Some(path) = rfd::FileDialog::new().set_title(kiln_common::i18n::tr("작업 폴더 열기")).set_directory(root).pick_folder() {
                    let canonical=path.canonical().unwrap_or(path);
                    if self.workspaces.iter().filter(|ws|ws.tools.canonical_root()==canonical).count()>1 {self.open_workspace_dialog(canonical);}
                    else {self.add_workspace(canonical,ctx);}
                }
            }
            Action::NewWorkspace(Some(p)) => self.add_workspace(p, ctx),
            Action::NewWorkspace(None) => self.open_workspace_dialog(self.workspaces[self.active].root.clone()),
            Action::NewWorkspaceAt(root) => self.open_workspace_dialog(root),
            Action::ToggleWorkspaceConversationSync(index) => {
                if let Some(workspace) = self.workspaces.get(index) {
                    let enabled = !workspace.conversation_sync;
                    let root = workspace.tools.canonical_root().to_path_buf();
                    if !enabled || conversation_sync::Manager::accounts_ready(&self.rotator.mgr) {
                        for workspace in &mut self.workspaces {
                            if workspace.tools.canonical_root() == root { workspace.conversation_sync = enabled; }
                        }
                        self.conversation_sync.cancel_scan();
                        if enabled {
                            self.conversation_sync.enable(&mut self.settings, &self.rotator.mgr);
                            self.conversation_sync.detail = Some(root);
                        }
                    }
                }
            },
            Action::ShowWorkspaceConversationSync(index) => {
                if let Some(workspace) = self.workspaces.get(index) {
                    self.conversation_sync.detail = Some(workspace.tools.canonical_root().to_path_buf());
                }
            },
            Action::CreateWorkspace {root,name} => {self.create_workspace(root,name,ctx);self.reveal_work_surface(ctx);},
            Action::OpenProjects => {
                let root = self.workspaces[self.active].root.clone();
                self.projects.open(&root);
            }
            Action::OpenRecovery => self.recovery_open = true,
            Action::ReturnQuickTerminal => { self.quick.open=false; self.quick.view=None; if let Some(pane)=self.quick.pane {self.reveal_pane(pane);self.reveal_work_surface(ctx);} },
            Action::ToggleQuickTerminal => { self.quick.open = !self.quick.open; self.quick.focus_pending=self.quick.open; },
            Action::SelectWorkspace(i) => {
                if i < self.workspaces.len() {
                    self.active = i;
                    self.focus_terminal = true;
                }
            }
            Action::CloseWorkspace(i) => {
                if self.block_remote_operations(Some(i)) { return; }
                if let Some(panes)=self.workspaces.get(i).map(|ws|ws.all_panes()) {if self.block_submitted_database_write(&panes){return;}}
                if let Some(ws) = self.workspaces.get(i) {
                    let dirty = self.unsaved_items(Some(i));
                    let busy:Vec<String>=if self.settings.confirm_close_running{ws.all_panes().iter().filter_map(|p|self.pane_is_busy(*p)).collect()}else{vec![]};
                    if !dirty.is_empty() || !busy.is_empty() {
                        self.confirm = Some(Confirm { skip_running_confirmation: None,
                            title: kiln_common::trf!("{} 워크스페이스를 닫을까요?", ws.name),
                            body: kiln_common::trf!("이 워크스페이스의 터미널 세션이 종료됩니다.\n실행 중: {}\n저장하지 않은 변경:\n{}", if busy.is_empty(){kiln_common::i18n::tr("없음").into()}else{busy.join(", ")},if dirty.is_empty(){kiln_common::i18n::tr("없음").into()}else{dirty.join("\n")}),
                            ok: if dirty.is_empty() { kiln_common::i18n::tr("실행 종료 후 워크스페이스 닫기") } else { kiln_common::i18n::tr("변경 버리고 워크스페이스 닫기") }.into(),
                            action: Action::CloseWorkspaceConfirmed(i),
                        });
                    } else {
                        self.apply(Action::CloseWorkspaceConfirmed(i), ctx);
                    }
                }
            }
            Action::QuitPreservingDrafts => {
                if self.block_remote_operations(None) { return; }
                if self.block_submitted_database_write(&self.panes.keys().copied().collect::<Vec<_>>()){return;}
                #[cfg(feature = "updater-test")]
                crate::updater_fixture_event("quit-preserving-drafts");
                self.save_if_changed(true);
                if self.save_error.is_none(){ self.quit_confirmed=true; ctx.send_viewport_cmd(egui::ViewportCommand::Close); }
                else { self.recovery_open=true; #[cfg(target_os="macos")] macos::reply_to_termination(false); }
            }
            Action::QuitConfirmed => {
                if self.block_remote_operations(None) { return; }
                if self.block_submitted_database_write(&self.panes.keys().copied().collect::<Vec<_>>()){return;}
                #[cfg(feature = "updater-test")]
                crate::updater_fixture_event("quit-discarding-drafts");
                let launch_drafts = std::mem::take(&mut self.terminal_launch_drafts);
                let pending_input = std::mem::take(&mut self.pending_input);
                for pane in self.panes.values_mut() { if let PaneKind::Tool(tool) = &mut pane.kind { tool.discard_recovery(true); } }
                for ws in &mut self.workspaces { ws.tools.discard_recovery(true); }
                self.save_if_changed(true);
                if self.save_error.is_none() {
                    self.quit_confirmed = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else {
                    self.terminal_launch_drafts = launch_drafts;
                    self.pending_input = pending_input;
                    // A failed checkpoint must not permanently suppress live drafts.
                    for pane in self.panes.values_mut() {
                        if let PaneKind::Tool(tool) = &mut pane.kind { tool.discard_recovery(false); }
                    }
                    for ws in &mut self.workspaces { ws.tools.discard_recovery(false); }
                    self.recovery_open = true;
                    #[cfg(target_os="macos")] macos::reply_to_termination(false);
                }
            }
            Action::CloseWorkspaceConfirmed(i) => {
                if self.block_remote_operations(Some(i)) { return; }
                if let Some(panes)=self.workspaces.get(i).map(|ws|ws.all_panes()) {if self.block_submitted_database_write(&panes){return;}}
                if i < self.workspaces.len() {
                    if self.block_disconnected_close(&self.workspaces[i].all_panes()) { return; }
                    let ws = self.workspaces.remove(i);
                    if i < self.active { self.active -= 1; }
                    for p in ws.all_panes() {
                        self.drop_pane(p);
                    }
                    ws.tools.lsp.shutdown();
                    if self.workspaces.is_empty() {
                        let home = kiln_common::paths::home().unwrap_or_default();
                        self.add_workspace(home, ctx);
                    }
                    self.active = self.active.min(self.workspaces.len() - 1);
                }
            }
            Action::MoveWorkspace(from, to) => {
                if from != to && from < self.workspaces.len() && to < self.workspaces.len() {
                    let workspace = self.workspaces.remove(from);
                    self.workspaces.insert(to, workspace);
                    self.active = ui::index_after_move(self.active, from, to);
                }
            }
            Action::RenameWorkspace(i, name) => {
                let Some(workspace)=self.workspaces.get(i) else {return;};
                let name=name.trim();
                if !workspace_dialog::valid_name(name) {
                    self.toast(kiln_common::i18n::tr("워크스페이스 이름을 1~100자로 입력하세요."), "", ToastKind::Error, None);
                } else if self.workspaces.iter().enumerate().any(|(index,w)|index!=i && w.name==name && w.tools.canonical_root()==workspace.tools.canonical_root()) {
                    self.toast(kiln_common::i18n::tr("이 폴더에 같은 이름의 워크스페이스가 있습니다."), name, ToastKind::Error, None);
                } else { self.workspaces[i].name=name.to_owned(); }
            }
            Action::OpenAgentFolder(tool) => {
                let root = self.ws().root.clone();
                let Some(cwd) = rfd::FileDialog::new().set_title(kiln_common::i18n::tr("작업 폴더 열기")).set_directory(root).pick_folder() else { return; };
                let cwd = normalize_path(cwd.canonical().unwrap_or(cwd));
                let gui=self.settings.agent_presentation==agent_gui::Presentation::Gui;
                self.add_workspace(cwd.clone(),ctx);
                self.prepare_agent(tool,cwd,None,gui,ctx);
            }
            Action::DirectAgent { tool, cwd } => {
                let cwd = cwd.unwrap_or_else(|| self.ws().root.clone());
                self.prepare_agent(tool, cwd, None, false, ctx);
            }
            Action::GuiAgentWithOptions {tool,cwd,options} => {
                self.prepare_agent_with_options(tool,cwd,None,true,options,ctx);
            }
            Action::GuiAgent {tool,cwd} => {
                let cwd=cwd.unwrap_or_else(||self.ws().root.clone());
                self.prepare_agent(tool,cwd,None,true,ctx);
            }
            Action::OpenSsh { alias, config_path } => {
                self.apply(Action::OpenSshConnection { alias, config_path, options: Default::default() }, ctx);
            }
            Action::OpenSshConnection { alias, config_path, options } => {
                let mut spec = match remote_terminal::ssh_with_options(&alias, config_path.as_deref(), &options) {
                    Ok(spec) => spec,
                    Err(error) => { self.toast(kiln_common::i18n::tr("SSH 터미널을 열 수 없습니다"), error, ToastKind::Error, None); return; }
                };
                spec.cwd = Some(self.ws().root.to_string_lossy().into_owned());
                self.launch_terminal_page(spec, ctx);
            }
            Action::NewPage => {
                let cwd = self.focused_cwd().or_else(|| self.workspaces.get(self.active).map(|w| w.root.to_string_lossy().into_owned()));
                let pane = self.new_term_pane(cwd);
                let pid = self.id();
                let ws = self.ws();
                ws.pages.push(Page::new(pid, pane));
                ws.active_page = ws.pages.len() - 1;
                self.focus_terminal = true;
                self.reveal_work_surface(ctx);
            }
            Action::SelectPage(i) => {
                let ws = self.ws();
                if i < ws.pages.len() {
                    ws.active_page = i;
                }
                self.focus_terminal = true;
                self.reveal_work_surface(ctx);
            }
            Action::NextPage(d) => {
                let ws = self.ws();
                let n = ws.pages.len() as i32;
                ws.active_page = ((ws.active_page as i32 + d).rem_euclid(n)) as usize;
                self.focus_terminal = true;
                self.reveal_work_surface(ctx);
            }
            Action::ClosePage(i, force) => {
                let Some(page) = self.workspaces[self.active].pages.get(i) else { return };
                let panes = page.root.panes();
                if self.block_submitted_database_write(&panes) {return;}
                if self.block_disconnected_close(&panes) { return; }
                if !force {
                    let busy: Vec<String> = if self.settings.confirm_close_running { panes.iter().filter_map(|p| self.pane_is_busy(*p)).collect() } else { vec![] };
                    let mut dirty: Vec<String> = panes.iter().filter_map(|p| self.panes.get(p).and_then(|x| x.tool())).filter(|t| t.is_dirty()).map(|t| t.title()).collect();
                    if panes.iter().any(|p| self.agent_views.get(p).is_some_and(agent_gui::AgentPane::has_draft)) {dirty.push(kiln_common::i18n::tr("대화 초안").into());}
                    if panes.iter().any(|p| self.terminal_launch_drafts.get(p).is_some_and(|d|d.command.is_some())) { dirty.push(kiln_common::i18n::tr("보관한 터미널 실행 요청").into()); }
                    if !busy.is_empty() || !dirty.is_empty() {
                        let mut parts = Vec::new();
                        if !busy.is_empty() {
                            parts.push(kiln_common::trf!("종료할 프로세스: {}", busy.join(", ")));
                        }
                        if !dirty.is_empty() {
                            parts.push(kiln_common::trf!("버릴 변경: {}", dirty.join(", ")));
                        }
                        self.confirm = Some(Confirm { skip_running_confirmation: None, title: kiln_common::i18n::tr("작업 탭을 닫을까요?").into(), body: kiln_common::trf!("{}\n이 탭의 패널과 터미널 세션이 모두 닫힙니다.",parts.join("\n")), ok: if dirty.is_empty(){kiln_common::i18n::tr("실행 종료 후 탭 닫기")}else{kiln_common::i18n::tr("변경 버리고 탭 닫기")}.into(), action: Action::ClosePage(i, true) });
                        return;
                    }
                }
                for p in panes {
                    self.drop_pane(p);
                }
                let ws = self.ws();
                ws.pages.remove(i);
                if ws.pages.is_empty() {
                    self.apply(Action::NewPage, ctx);
                } else if ws.active_page >= i && ws.active_page > 0 {
                    ws.active_page -= 1;
                }
            }
            Action::Split(dir) => {
                let f = self.ws().page().focused;
                self.apply(Action::SplitPane(f, dir), ctx);
            }
            Action::SplitAgent(target, dir, tool) => {
                let Some(cwd) = self.split_cwd(target) else { return; };
                let workspace = self.ws().id;
                let page = self.ws().page().id;
                let accounts = self.rotator.mgr.clone();
                let gui=self.settings.agent_presentation==agent_gui::Presentation::Gui;
                let task = kiln_common::task::Task::spawn(ctx, move || {
                    accounts.adopt_external_login(tool);
                    if agent_launch::opens_gui(tool,gui,false){return agent_gui::prepare(tool,PathBuf::from(cwd),&accounts,None).map(|s|(s,None)).map_err(|e|e.to_string());}
                    agent_runtime::managed(tool, PathBuf::from(cwd), &accounts).map(|s|(s,None)).map_err(|e| e.to_string())
                });
                self.preparing_agents.push(PreparingAgent { workspace, split: Some((page, target, dir)), task, request: false });
            }
            Action::SplitPane(target, dir) => {
                let cwd = self.split_cwd(target);
                let pane = self.new_term_pane(cwd);
                let page = self.ws().page_mut();
                if page.root.split(target, dir, pane) {
                    page.focused = pane;
                    page.zoomed = None;
                }
                self.focus_terminal = true;
            }
            Action::CloseActive => {
                let p = self.ws().page().focused;
                self.apply(Action::ClosePane(p, false), ctx);
            }
            Action::ClosePane(p, force) => {
                if self.block_submitted_database_write(&[p]){return;}
                if self.block_disconnected_close(&[p]) { return; }
                if !force {
                    if self.agent_views.get(&p).is_some_and(agent_gui::AgentPane::has_draft) {
                        self.confirm=Some(Confirm{skip_running_confirmation:None,title:kiln_common::i18n::tr("대화 초안을 버릴까요?").into(),body:kiln_common::i18n::tr("이 패널의 보내지 않은 초안과 전송 확인 대기 요청이 삭제됩니다.").into(),ok:kiln_common::i18n::tr("버리고 닫기").into(),action:Action::ClosePane(p,true)});return;
                    }
                    if self.terminal_launch_drafts.get(&p).is_some_and(|draft|draft.command.is_some()) {
                        self.confirm=Some(Confirm { skip_running_confirmation: None, title:kiln_common::i18n::tr("보관한 실행 요청을 버릴까요?").into(), body:kiln_common::i18n::tr("이 패널의 실행 요청이 삭제됩니다.").into(), ok:kiln_common::i18n::tr("요청 버리고 닫기").into(), action:Action::ClosePane(p,true) });
                        return;
                    }
                    if let Some(proc_name) = self.pane_is_busy(p).filter(|_| self.settings.confirm_close_running) {
                        self.confirm = Some(Confirm { skip_running_confirmation: Some(false),
                            title: kiln_common::i18n::tr("실행 중인 프로세스를 종료할까요?").into(),
                            body: kiln_common::trf!("프로세스: {proc_name}\n이 패널을 닫으면 위 프로세스도 함께 종료됩니다."),
                            ok: kiln_common::i18n::tr("종료하고 닫기").into(),
                            action: Action::ClosePane(p, true),
                        });
                        return;
                    }
                    if let Some(t) = self.panes.get(&p).and_then(|x| x.tool()).filter(|t| t.is_dirty()) {
                        self.confirm = Some(Confirm { skip_running_confirmation: None,
                            title: kiln_common::i18n::tr("저장하지 않은 변경").into(),
                            body: kiln_common::trf!("대상: {}\n저장하지 않은 변경을 버리고 패널을 닫습니다.", t.title()),
                            ok: kiln_common::i18n::tr("버리고 닫기").into(),
                            action: Action::ClosePane(p, true),
                        });
                        return;
                    }
                }
                self.drop_pane(p);
                let ws = self.ws();
                let mut empty_page = None;
                for (i, page) in ws.pages.iter_mut().enumerate() {
                    if page.root.panes().contains(&p) {
                        if page.zoomed == Some(p) {
                            page.zoomed = None;
                        }
                        if page.root.remove(p) {
                            if page.focused == p {
                                page.focused = page.root.panes()[0];
                            }
                        } else {
                            empty_page = Some(i);
                        }
                    }
                }
                if let Some(i) = empty_page {
                    ws.pages.remove(i);
                    if ws.pages.is_empty() {
                        self.apply(Action::NewPage, ctx);
                    }
                    let ws = self.ws();
                    ws.active_page = ws.active_page.min(ws.pages.len() - 1);
                }
                self.focus_terminal = true;
            }
            Action::FocusPane(p) => {
                self.ws().page_mut().focused = p;
                self.focus_terminal = true;
            }
            Action::Navigate(nav) => {
                let page = self.ws().page_mut();
                if let Some(n) = layout::neighbor(&page.rects, page.focused, nav) {
                    page.focused = n;
                }
                self.focus_terminal = true;
            }
            Action::Equalize => self.ws().page_mut().root.equalize(),
            Action::ToggleFullscreen => {
                let fullscreen=ctx.input(|input|input.viewport().fullscreen.unwrap_or(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
            }
            Action::ToggleAutoFocus => { let page=self.ws().page_mut();page.manual_split=!page.manual_split; }
            Action::ArrangeGrid => {
                let page=self.ws().page_mut();
                if let Some(root)=Node::grid(&page.root.panes()){page.root=root;page.zoomed=None;}
            }
            Action::Arrange(dir) => {
                let page = self.ws().page_mut();
                let panes = page.root.panes();
                if let Some(root) = Node::arranged(&panes, dir) { page.root = root; page.zoomed = None; }
            }
            Action::ToggleZoom(p) => {
                let page = self.ws().page_mut();
                let target = p.unwrap_or(page.focused);
                page.zoomed = if page.zoomed.is_some() { None } else { Some(target) };
                page.focused = target;
                self.focus_terminal = true;
            }
            Action::FontDelta(d) => {
                self.settings.font_size = if d == 0.0 { 13.5 } else { (self.settings.font_size + d).clamp(8.0, 32.0) };
            }
            Action::OpenLink(target) => match target {
                LinkTarget::Url(u) => {
                    let _ = open::that_detached(u);
                }
                LinkTarget::File { path, line, col } => {
                    if path.is_dir() {
                        self.actions.push(Action::NewTermAt(path));
                    } else {
                        self.actions.push(Action::OpenTab(tools::open_file_factory(path, line, col)));
                    }
                }
            },
            Action::RestartPane(p) => {
                if self.block_disconnected_close(&[p]) { return; }
                if let Some(pane) = self.panes.get_mut(&p) {
                    let mut cwd = pane.cwd.clone();
                    if let PaneKind::Term { session, view, .. } = &mut pane.kind {
                        if let Some(s) = session.take() {
                            cwd = self.conn.infos.get(&s).and_then(|i| i.cwd.clone()).or(cwd);
                            self.conn.kill(s);
                        }
                        *view = None;
                    }
                    if let Some(pane) = self.panes.get_mut(&p) {
                        pane.cwd = cwd;
                    }
                }
                self.spawn_for_pane(p);
            }
            Action::AdoptAgentGui(pane) => {
                if self.agent_views.contains_key(&pane) || self.agent_gui_imports.contains_key(&pane) { return; }
                if let Some(session) = self.panes.get(&pane).and_then(Pane::session)
                    && let Some(path) = self.launch_specs.get(&pane).and_then(agent_runtime::record_path) {
                    if let Some(info) = self.conn.infos.get(&session) {
                        self.agent_gui_imports.insert(pane, agent_gui::NativeImport::new(ctx, session, info.pid, path, self.conn.socket().to_owned()));
                    }
                }
            }
            Action::RetryTerminalLaunch(p) => {
                if !self.conn.is_connected() {
                    self.toast(kiln_common::i18n::tr("연결을 기다리는 중입니다"), kiln_common::i18n::tr("연결이 복구되면 다시 실행하세요. 요청은 보관되어 있습니다."), ToastKind::Info, None);
                    return;
                }
                if let Some(draft) = self.terminal_launch_drafts.remove(&p) {
                    if let Some(command) = draft.command { self.pending_input.insert(p,format!("{command}\r")); }
                    self.reveal_pane(p);
                    self.reveal_work_surface(ctx);
                    self.spawn_for_pane(p);
                }
            }
            Action::DiscardTerminalLaunch(p) => {
                self.launch_specs.remove(&p);
                self.pending_agent_prompts.remove(&p);
                self.terminal_launch_drafts.remove(&p);
                self.pending_input.remove(&p);
                self.spawn_for_pane(p);
            }
            Action::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            Action::ToggleSheet(kind) => {
                if self.ws().sheet == Some(kind) && !self.ws().tools.is_agent_task_open() {
                    self.apply(Action::CloseSheet,ctx);
                } else { self.apply(Action::OpenSheet(kind),ctx); }
            }
            Action::OpenSheet(kind) => {
                let ws=self.ws();
                ws.tools.close_agent_task();
                ws.sheet=Some(kind);
                if is_inspector(kind) { ws.last_inspector=kind; }
                ws.tools.on_show(kind);
                self.focus_terminal=false;
            }
            Action::ToggleInspector => {
                let ws=self.ws();
                if ws.sheet.is_some_and(is_inspector) && !ws.tools.is_agent_task_open() {
                    self.apply(Action::CloseSheet,ctx);
                } else {
                    let kind=ws.last_inspector;
                    self.apply(Action::OpenSheet(kind),ctx);
                }
            }
            Action::CloseSheet => {
                self.ws().sheet = None;
                self.focus_terminal = true;
            }
            Action::OpenPalette => self.palette.open(),
            Action::OpenRecent => self.palette.open_recent(self.focused_pane().map(|id| format!("pane:{id}"))),
            Action::OpenLaunchers => self.launchers.open(),
            Action::RevealPane(p) => {
                self.reveal_pane(p);
                self.reveal_work_surface(ctx);
            },
            Action::RunSavedCommand(command) => {
                let cwd = command.cwd.unwrap_or_else(|| self.workspaces[self.active].root.clone());
                if !cwd.is_dir() {
                    self.toast(kiln_common::i18n::tr("명령을 실행할 수 없습니다"), kiln_common::i18n::tr("실행 폴더를 찾을 수 없습니다. 실행할 폴더를 다시 선택하세요."), ToastKind::Error, None);
                } else {
                    let pane = self.new_term_pane(Some(cwd.to_string_lossy().into_owned()));
                    let page_id = self.id();
                    let mut page = Page::new(page_id, pane);
                    page.title = Some(command.name);
                    self.ws().pages.push(page);
                    self.ws().active_page = self.ws().pages.len() - 1;
                    self.spawn_for_pane(pane);
                    self.pending_input.insert(pane, format!("{}\r", command.command));
                    self.focus_terminal = true;
                    self.reveal_work_surface(ctx);
                }
            },
            Action::QuickOpen => self.ws().tools.quick_open(),
            Action::ToggleNotifications => self.notifications.open = !self.notifications.open,
            Action::JumpUnread => {
                let session = self.notifications.items.iter().rev().find(|n| !n.read && n.session.is_some_and(|s| self.conn.exists(s))).and_then(|n| n.session);
                if let Some(sid) = session {
                    if self.panes.values().any(|pane| pane.session() == Some(sid)) { self.reveal_session(sid); self.reveal_work_surface(ctx); }
                    else { self.actions.push(Action::AttachSession(sid)); }
                } else { self.notifications.open = true; }
            }
            Action::FindInFocused => {
                if let Some(p) = self.focused_pane() {
                    match self.panes.get_mut(&p).map(|x| &mut x.kind) {
                        Some(PaneKind::Term { view: Some(v), .. }) => v.open_search(),
                        Some(PaneKind::Tool(t)) => t.find(),
                        _ => {}
                    }
                }
            }
            Action::AttachSession(sid) => {
                self.acknowledge_session(sid);
                let pane = self.id();
                self.panes.insert(pane, Pane { id: pane, kind: PaneKind::Term { session: Some(sid), pending: None, view: Some(TermView::new(sid)) }, cwd: None });
                let pid = self.id();
                let ws = self.ws();
                ws.pages.push(Page::new(pid, pane));
                ws.active_page = ws.pages.len() - 1;
                self.focus_terminal = true;
                self.reveal_work_surface(ctx);
            }
            Action::KillSession(sid) => {
                if !self.conn.kill(sid) { self.toast(kiln_common::i18n::tr("연결 후 종료할 수 있습니다"), kiln_common::i18n::tr("세션이 유지됩니다. 연결이 복구되면 다시 종료하세요."), ToastKind::Error, Some(sid)); }
            }
            Action::OpenSettings => self.settings_ui.open = true,
            Action::SetLanguage(language) => {
                match kiln_common::i18n::save_language(language) {
                    Ok(()) => {
                        self.reinstall_fonts(ctx);
                        #[cfg(target_os="macos")]
                        { macos::refresh_settings_menu(); updater::refresh_menu(); }
                        ctx.request_repaint();
                    }
                    Err(error) => self.toast(kiln_common::i18n::tr("설정"), kiln_common::trf!("언어 설정을 저장하지 못했습니다: {error}"), ToastKind::Error, None),
                }
            }
            Action::ApplyFonts => {
                kiln_common::fonts::set_selection(self.settings.font_selection());
                self.reinstall_fonts(ctx);
            }
            Action::ShowAgentRequest(index) => self.show_agent_request(index),
            Action::CopyAgentRequest(index) => self.copy_agent_request(index,ctx),
            Action::OpenTerminalSettings => { self.settings_ui.section=1; self.settings_ui.open=true; },
            Action::UpgradeDaemon => {
                self.conn.upgrade_daemon();
            }
            Action::OpenTab(factory) => {
                // 같은 대상이 이미 카드로 열려 있으면 그 카드로 간다.
                let found = self.workspaces[self.active].pages.iter().enumerate().find_map(|(pi, pg)| {
                    pg.root.panes().into_iter().find(|p| self.panes.get(p).and_then(|x| x.tool()).is_some_and(|t| t.key() == factory.key)).map(|p| (pi, p))
                });
                if let Some((_pi, p)) = found {
                    self.reveal_pane(p);
                    if let Some(Pane { kind: PaneKind::Tool(t), .. }) = self.panes.get_mut(&p) {
                        factory.reuse(t.as_mut());
                    }
                    return;
                }
                let env = self.workspaces[self.active].tools.env();
                match factory.make(ctx, &env) {
                    Ok(tab) if tab.own_page() => {
                        let title = tab.title();
                        let id = self.id();
                        self.panes.insert(id, Pane { id, kind: PaneKind::Tool(tab), cwd: None });
                        let pid = self.id();
                        let ws = self.ws();
                        let mut page = Page::new(pid, id);
                        page.title = Some(title);
                        ws.pages.push(page);
                        ws.active_page = ws.pages.len() - 1;
                    }
                    Ok(tab) => {
                        self.place_card(PaneKind::Tool(tab));
                    }
                    Err(e) => self.toast(kiln_common::i18n::tr("열 수 없습니다"), e, ToastKind::Error, None),
                }
            }
            Action::CloseTabByKey(key) => {
                let found = self.workspaces[self.active].all_panes().into_iter().find(|p| self.panes.get(p).and_then(|x| x.tool()).is_some_and(|t| t.key() == key));
                if let Some(p) = found {
                    self.apply(Action::ClosePane(p, true), ctx);
                }
            }
            Action::RenamedFile(from, to) => {
                let key = format!("file:{}", from.display());
                let found = self.workspaces[self.active].all_panes().into_iter().find(|p| self.panes.get(p).and_then(|x| x.tool()).is_some_and(|t| t.key() == key && !t.is_dirty()));
                if let Some(p) = found {
                    self.apply(Action::ClosePane(p, true), ctx);
                    if to.is_file() {
                        self.apply(Action::OpenTab(tools::open_file_factory(to, None, None)), ctx);
                    }
                }
            }
            Action::NewTermAt(dir) => {
                let pane = self.new_term_pane(Some(dir.to_string_lossy().into_owned()));
                let page = self.ws().page_mut();
                let f = page.focused;
                page.root.split(f, Dir::Horizontal, pane);
                page.focused = pane;
                page.zoomed = None;
                self.focus_terminal = true;
            }
            Action::RunInTerminal(cmd) => {
                let cwd=self.ws().root.clone();
                self.apply(Action::RunInTerminalAt{cwd,command:cmd},ctx);
            }
            Action::LaunchAgent {cwd, program, context, request} => {
                let Some(tool)=kiln_accounts::Tool::from_process(&program) else {return};
                let workspace=self.ws().id;
                if self.preparing_agents.iter().any(|p|p.request && p.workspace==workspace) {return;}
                self.prepare_agent(tool,cwd,Some((program,context,request)),self.settings.agent_presentation==agent_gui::Presentation::Gui,ctx);
            }
            Action::RunInTerminalAt {cwd, command:cmd} => {
                let pane = self.new_term_pane(Some(cwd.to_string_lossy().into_owned()));
                let page = self.ws().page_mut();
                let f = page.focused;
                page.root.split(f, Dir::Vertical, pane);
                page.focused = pane;
                page.zoomed = None;
                self.spawn_for_pane(pane);
                self.pending_input.insert(pane, format!("{cmd}\r"));
                self.focus_terminal = true;
            }
            Action::Toast(t) => self.toast(t, String::new(), ToastKind::Info, None),
            Action::RestartAgent(pane) => {
                if self.shell_agent_views.contains_key(&pane)
                    && self.agent_views.get_mut(&pane).is_some_and(|view|view.restart()) {
                    return;
                }
                if self.shell_agent_views.contains_key(&pane) { return; }
                if let Some(view)=self.agent_views.get_mut(&pane) {
                    if view.restart() {self.apply(Action::RestartPane(pane),ctx);}
                } else {self.request_cli_restart(pane);}
            },
            Action::RunLogin(tool) => self.apply(Action::RunInTerminal(kiln_accounts::login_command(tool).to_string()), ctx),
            Action::RotateAccount(session, tool) => {
                if self.panes.iter().any(|(pane,p)|p.session()==Some(session) && (self.agent_views.contains_key(pane) || self.launch_specs.get(pane).and_then(agent_runtime::record_path).is_some())) {
                    self.toast(kiln_common::i18n::tr("사용량 한도"),kiln_common::i18n::tr("이 패널은 원래 계정을 유지합니다. 계정 설정에서 다른 계정을 선택한 뒤 새 패널을 여세요."),ToastKind::Info,Some(session));
                } else {self.rotator.start(session,tool);}
            },
            Action::RedeemResetCredit(tool) => self.rotator.redeem(tool),
            Action::OpenHistory => {
                if self.ws().tools.has_multiple_repositories(){self.apply(Action::OpenSheet(tools::ToolKind::Git),ctx);self.toast(kiln_common::i18n::tr("저장소별 로그"), kiln_common::i18n::tr("각 저장소의 로그 버튼으로 변경 이력을 확인하세요."), ToastKind::Info,None);return;}
                let root = self.ws().root.clone();
                self.apply(Action::OpenTab(tools::history_factory(root)), ctx);
            }
            Action::CloneRepo(name) => {
                let Some(parent) = rfd::FileDialog::new().set_title(kiln_common::trf!("저장소 복제 위치 선택: {name}")).pick_folder() else { return };
                let dir = name.rsplit('/').next().unwrap_or(&name).to_string();
                let target = parent.join(&dir);
                if target.exists() {
                    self.toast(kiln_common::i18n::tr("이미 있는 폴더입니다"), target.display().to_string(), ToastKind::Error, None);
                    return;
                }
                self.toast(kiln_common::trf!("{name} 복제 중"), target.display().to_string(), ToastKind::Info, None);
                let tx = self.clones.0.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let r = kiln_git::github::clone_repo(&name, &target).map(|_| target).map_err(|e| e.to_string());
                    let _ = tx.send(r);
                    ctx.request_repaint();
                });
            }
            Action::RevealSession(s) => { self.reveal_session(s); self.reveal_work_surface(ctx); },
            Action::SetTheme(name) => {
                Theme::set_current(&name);
                self.theme = Theme::current();
                self.theme.apply(ctx);
                self.settings.theme = name;
                self.conn.sync_palette();
            }
            Action::ImportTheme => {
                let Some(source) = rfd::FileDialog::new()
                    .set_title(kiln_common::i18n::tr("테마 가져오기"))
                    .add_filter("JSON", &["json"]).pick_file() else { return; };
                match kiln_common::theme::import_theme(&source, &kiln_common::theme::themes_dir()) {
                    Ok(name) => {
                        self.apply(Action::ReloadThemes, ctx);
                        self.apply(Action::SetTheme(name), ctx);
                    }
                    Err(error) => self.apply(Action::Toast(kiln_common::trf!("테마를 가져오지 못했습니다: {error}")), ctx),
                }
            }
            Action::ReloadThemes => {
                let errors = kiln_common::theme::load_custom_themes(&kiln_common::theme::themes_dir());
                self.apply(Action::SetTheme(self.settings.theme.clone()), ctx);
                for error in errors {
                    self.apply(Action::Toast(kiln_common::trf!("테마를 읽지 못했습니다: {error}")), ctx);
                }
            }
        }
    }

    fn acknowledge_session(&mut self, sid: SessionId) {
        self.notifications.mark_session_read(sid);
        self.conn.send(kiln_proto::ClientMsg::ClearAttention { session: sid });
    }

    fn session_is_observed(&self, session:SessionId, ctx:&egui::Context)->bool {
        let gui=self.panes.iter().any(|(id,p)|p.session()==Some(session) && self.agent_views.contains_key(id));
        if !gui {
            let Some((observed,viewport))=self.conn.observed_terminal(ctx) else { return false; };
            if observed!=session { return false; }
            if viewport!=ctx.viewport_id() {
                return self.quick.open && self.quick.pane.and_then(|p|self.panes.get(&p)).and_then(Pane::session)==Some(session);
            }
        }
        if !self.window_focused || self.focused_session()!=Some(session) { return false; }
        let Some(workspace)=self.workspaces.get(self.active) else { return false; };
        let (rail,_,_)=self.sidebar_dimensions(ctx.content_rect().width());
        if workspace.sheet.is_some() && ctx.content_rect().width()-rail<700.0 { return false; }
        self.confirm.is_none() && self.rename_page.is_none() && !self.recovery_open && self.agent_request_view.is_none()
            && !self.projects.is_open() && !self.launchers.is_open() && !self.palette.is_open()
            && !workspace.tools.quick_is_open() && !self.settings_ui.open && self.conversation_sync.detail.is_none() && !self.notifications.open
            && self.workspaces.iter().all(|workspace|workspace.renaming.is_none())
    }

    fn sidebar_dimensions(&self, viewport_width: f32) -> (f32, f32, f32) {
        if !self.sidebar_open { return (48.0, 48.0, 48.0); }
        let (min, max) = if viewport_width < 900.0 { (144.0, 160.0) } else { (180.0, 320.0) };
        (self.settings.sidebar_width.clamp(min, max), min, max)
    }

    fn reveal_work_surface(&mut self, ctx: &egui::Context) {
        let (rail, _, _) = self.sidebar_dimensions(ctx.content_rect().width());
        if ctx.content_rect().width() - rail < 700.0 { self.ws().sheet = None; }
    }

    fn reveal_pane(&mut self, target: PaneId) {
        let found = self.workspaces.iter().enumerate().find_map(|(wi, ws)| {
            ws.pages.iter().position(|page| page.root.panes().contains(&target)).map(|pi| (wi, pi))
        });
        let Some((wi, pi)) = found.filter(|_| self.panes.contains_key(&target)) else { return; };
        if self.quick.pane == Some(target) { self.quick.open = false; self.quick.view = None; self.quick.focus_pending = false; }
        self.active = wi;
        self.workspaces[wi].active_page = pi;
        let page = &mut self.workspaces[wi].pages[pi];
        page.focused = target;
        if page.zoomed.is_some() { page.zoomed = Some(target); }
        if let Some(session) = self.panes.get(&target).and_then(Pane::session) { self.acknowledge_session(session); }
        self.focus_terminal = true;
    }

    fn remember_focused_pane(&mut self) {
        self.recent_panes.retain(|id| self.panes.contains_key(id));
        let focused = self.workspaces.get(self.active).and_then(|w| w.pages.get(w.active_page)).map(|p| p.focused);
        if let Some(id) = focused {
            if self.recent_panes.first() != Some(&id) {
                self.recent_panes.retain(|p| *p != id);
                self.recent_panes.insert(0, id);
            }
        }
    }

    fn reveal_session(&mut self, sid: SessionId) {
        let target = self.panes.values().find(|pane| pane.session() == Some(sid)).map(|pane| pane.id);
        if let Some(target) = target { self.reveal_pane(target); }
    }

    fn session_workspace_name(&self, session:SessionId)->String {
        self.workspaces.iter().find(|w|w.all_panes().iter().any(|pid|self.panes.get(pid).and_then(Pane::session)==Some(session)))
            .map(|w|w.name.clone()).unwrap_or_else(||kiln_common::i18n::tr("연결되지 않은 세션").into())
    }

    fn toast(&mut self, title: impl Into<String>, body: impl Into<String>, kind: ToastKind, session: Option<SessionId>) {
        let title = title.into();
        let body = body.into();
        let workspace = session.and_then(|sid| self.workspaces.iter().find(|w| w.all_panes().iter().any(|pid| self.panes.get(pid).and_then(|p| p.session()) == Some(sid))))
            .or_else(|| self.workspaces.get(self.active)).map(|w| w.name.clone()).unwrap_or_default();
        self.notifications.push(&title, &body, kind, session, workspace);
        if kind != ToastKind::Notify || (self.settings.notification_toasts && !self.settings.do_not_disturb) {
            self.toasts.push(Toast { title, body, at: Instant::now(), kind, session, button: None });
        }
    }

    fn transient_info(&mut self, title:&str, body:&str) {
        self.toasts.push(Toast { title:title.into(),body:body.into(),at:Instant::now(),kind:ToastKind::Info,session:None,button:None });
    }

    fn handle_rotation(&mut self, events: Vec<rotation::RotationEvent>) {
        use rotation::RotationEvent as E;
        for e in events {
            match e {
                E::LimitReached { session, tool, reset_hint } => {
                    let offer = self.rotator.reset_offer(tool);
                    let body = match reset_hint {
                        Some(h) => kiln_common::trf!("{} 사용량 한도에 도달했습니다 · {h}", tool.display_name()),
                        None => kiln_common::trf!("{} 사용량 한도에 도달했습니다", tool.display_name()),
                    };
                    let body = match offer { Some(available) => format!("{body} · {}", kiln_common::trf!("초기화권 {}개", available)), None => body };
                    let button = match offer {
                        Some(_) => Some((kiln_common::i18n::tr("초기화권 사용").into(), Action::RedeemResetCredit(tool))),
                        None if tool.supports_rotation() => Some((kiln_common::i18n::tr("다음 계정으로 전환").into(), Action::RotateAccount(session, tool))),
                        None => None,
                    };
                    self.notifications.push(kiln_common::i18n::tr("사용량 한도"), &body, ToastKind::Notify, Some(session), self.session_workspace_name(session));
                    if let Some(item) = self.notifications.items.last_mut() { item.rotate_tool = tool.supports_rotation().then_some(tool); }
                    if self.settings.notification_toasts && !self.settings.do_not_disturb { self.toasts.push(Toast {
                        title: kiln_common::i18n::tr("사용량 한도").into(),
                        body,
                        at: Instant::now(),
                        kind: ToastKind::Notify,
                        session: Some(session),
                        button,
                    }); }
                }
                E::ManagedLimitReached {session,tool} => {
                    self.toast(kiln_common::i18n::tr("사용량 한도"),kiln_common::trf!("{}: 이 패널은 원래 계정을 유지합니다. 계정 설정에서 다른 계정을 선택한 뒤 새 패널을 여세요.",tool.display_name()),ToastKind::Notify,Some(session));
                }
                E::Switched { session, tool, label } => {
                    self.toast(kiln_common::trf!("계정 전환: {label}"), kiln_common::trf!("{} 대화를 이어서 실행합니다", tool.display_name()), ToastKind::Info, Some(session));
                }
                E::NoAccount { tool } => match self.rotator.reset_offer(tool) {
                    Some(available) if self.settings.notification_toasts && !self.settings.do_not_disturb => self.toasts.push(Toast {
                        title: kiln_common::i18n::tr("전환할 계정이 없습니다").into(),
                        body: kiln_common::trf!("초기화권 {}개", available),
                        at: Instant::now(),
                        kind: ToastKind::Notify,
                        session: None,
                        button: Some((kiln_common::i18n::tr("초기화권 사용").into(), Action::RedeemResetCredit(tool))),
                    }),
                    _ => self.toast(kiln_common::i18n::tr("전환할 계정이 없습니다"), kiln_common::trf!("설정 → 계정에서 {} 계정을 더 등록하세요", tool.display_name()), ToastKind::Error, None),
                },
                E::ResetRedeemed { label, outcome } => self.toast(kiln_accounts::reset_outcome_text(outcome, &label), String::new(), ToastKind::Info, None),
                E::ResetFailed { error } => self.toast(kiln_common::i18n::tr("초기화권을 사용하지 못했습니다"), error, ToastKind::Error, None),
                E::Failed { tool, error } => self.toast(kiln_common::trf!("{} 계정 전환 실패", tool.display_name()), error, ToastKind::Error, None),
            }
        }
    }

    // ---------- 이벤트 ----------

    fn handle_conn_events(&mut self, ctx: &egui::Context) {
        for e in std::mem::take(&mut self.conn.events) {
            match e {
                ConnEvent::Activity {session,activity} => {
                    if matches!(activity,kiln_proto::AgentActivity::Running|kiln_proto::AgentActivity::Unknown){continue;}
                    let workspace=self.workspaces.iter().find(|w|w.all_panes().iter().any(|p|self.panes.get(p).and_then(Pane::session)==Some(session))).map(|w|w.name.clone()).unwrap_or_else(||kiln_common::i18n::tr("연결되지 않은 세션").into());
                    let body=match activity {kiln_proto::AgentActivity::Waiting=>kiln_common::i18n::tr("입력을 기다리고 있습니다."),kiln_proto::AgentActivity::Failed=>kiln_common::i18n::tr("작업이 실패했습니다. 출력을 확인하세요."),_=>kiln_common::i18n::tr("작업이 완료되었습니다. 결과를 확인하세요.")};
                    self.notifications.push_activity(activity,session,workspace.clone(),body);
                    if self.session_is_observed(session,ctx) {
                        self.notifications.mark_session_read(session);self.conn.send(kiln_proto::ClientMsg::ClearAttention{session});
                    } else if !self.settings.do_not_disturb {
                        let title=format!("{} · {}",workspace,kiln_common::i18n::tr(activity.label()));
                        if self.settings.notification_toasts {self.toasts.push(Toast{title:title.clone(),body:body.into(),at:Instant::now(),kind:ToastKind::Notify,session:Some(session),button:None});}
                        if !self.window_focused {
                            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
                            if self.settings.os_notifications {os_notify(&title,body);}
                        }
                    }
                }

                ConnEvent::Created { req, session } => {
                    if self.cancelled_creates.remove(&req) {
                        if !self.conn.kill(session) { self.cancelled_sessions.insert(session); }
                        continue;
                    }
                    if let Some(pid) = self.pending_creates.remove(&req) {
                        if let Some(Pane { kind: PaneKind::Term { session: s, pending, view }, .. }) = self.panes.get_mut(&pid) {
                            *s = Some(session);
                            *pending = None;
                            *view = Some(TermView::new(session));
                            if let Some(terminal) = self.saved_terminals.get_mut(&pid) {
                                terminal.owner = self.conn.infos.get(&session).map(Into::into);
                            }
                            if let Some(input) = self.pending_input.remove(&pid) {
                                self.conn.input(session, input.into_bytes());
                            }
                            if let Some(request)=self.pending_agent_prompts.remove(&pid) {
                                if let Some(workspace)=self.workspaces.iter_mut().find(|w|w.pages.iter().any(|p|p.root.panes().contains(&pid))) {
                                    workspace.tools.clear_agent_prompt_if(&request);
                                }
                            }
                        }
                    }
                }
                ConnEvent::Notification { session, title, body } => {
                    let focused_here = self.session_is_observed(session,ctx);
                    if !focused_here {
                        let who = self.conn.infos.get(&session).and_then(|i| i.fg_process.clone()).unwrap_or_else(|| kiln_common::i18n::tr("터미널").into());
                        let t = if title.is_empty() { who } else { title.clone() };
                        self.toast(t.clone(), body.clone(), ToastKind::Notify, Some(session));
                        if !self.window_focused && !self.settings.do_not_disturb {
                            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
                            if self.settings.os_notifications && !self.settings.do_not_disturb {
                                os_notify(&t, &body);
                            }
                        }
                    } else {
                        self.notifications.push(if title.is_empty() { kiln_common::i18n::tr("터미널 알림") } else { &title }, &body, ToastKind::Notify, Some(session), self.workspaces[self.active].name.clone());
                        self.notifications.mark_session_read(session);
                        self.conn.send(kiln_proto::ClientMsg::ClearAttention { session });
                    }
                }
                ConnEvent::Exited { session, code } => {
                    let error = code.is_some_and(|code| code != 0);
                    self.toast(if error { kiln_common::i18n::tr("터미널이 오류로 종료되었습니다") } else { kiln_common::i18n::tr("터미널 세션이 종료되었습니다") },
                        code.map(|c| kiln_common::trf!("종료 코드 {c} · 해당 패널에서 새 셸을 시작할 수 있습니다.")).unwrap_or_else(|| kiln_common::i18n::tr("해당 패널에서 새 셸을 시작할 수 있습니다.").into()),
                        if error { ToastKind::Error } else { ToastKind::Info }, Some(session));
                }
                ConnEvent::Error { req, message } => {
                    if self.cancelled_creates.remove(&req) { continue; }
                    if let Some(pane) = self.pending_creates.remove(&req) {
                        if let Some(Pane { kind:PaneKind::Term { pending, .. }, .. }) = self.panes.get_mut(&pane) { *pending=None; }
                        self.retain_terminal_launch(pane,message);
                    } else { self.toast(kiln_common::i18n::tr("오류"), message, ToastKind::Error, None); }
                }
                ConnEvent::Disconnected => self.retain_disconnected_launches(),
                ConnEvent::Connected => {
                    self.last_scrollback_poll = None;
                    if self.restored {
                        self.transient_info(kiln_common::i18n::tr("데몬에 다시 연결됨"), "");
                    }
                }
                ConnEvent::Upgrading => self.transient_info(kiln_common::i18n::tr("데몬을 새 버전으로 교체하는 중"), kiln_common::i18n::tr("실행 중인 세션은 그대로 유지됩니다")),
                ConnEvent::Scrollback { session, owner, text } => {
                    if text.len() <= kiln_proto::MAX_SAVED_SCROLLBACK_BYTES {
                        for (&pane, terminal) in &mut self.saved_terminals {
                            if terminal.owner == Some(owner)
                                && self.panes.get(&pane).and_then(Pane::session) == Some(session)
                            {
                                terminal.scrollback.clone_from(&text);
                            }
                        }
                    }
                }
                ConnEvent::SessionText { session, text } => {
                    let mut out = Vec::new();
                    self.rotator.set_managed(self.panes.iter().filter_map(|(pane,p)|self.launch_specs.get(pane).filter(|spec|agent_runtime::record_path(spec).is_some() || agent_gui::descriptor(spec).is_some() || self.shell_agent_views.contains_key(pane)).and_then(|_|p.session())));
                    self.rotator.on_text(&self.conn, session, &text, &mut out);
                    self.handle_rotation(out);
                }
                ConnEvent::SearchResult { found } => {
                    if let Some(p) = self.focused_pane() {
                        if let Some(Pane { kind: PaneKind::Term { view: Some(v), .. }, .. }) = self.panes.get_mut(&p) {
                            v.set_search_result(found);
                        }
                    }
                }
            }
        }
        if self.conn.is_connected() {
            for session in std::mem::take(&mut self.cancelled_sessions) { self.conn.kill(session); }
        }
        if self.conn.is_connected() && self.conn.sessions_listed {
            self.sync_workspace_terminals();
        }
        if !self.conn.is_connected() { self.retain_disconnected_launches(); }
    }

    fn sync_workspace_terminals(&mut self) {
        self.restored = true;
        let poll_scrollback = self.last_scrollback_poll.is_none_or(|last| last.elapsed() >= Duration::from_secs(3));
        if poll_scrollback { self.last_scrollback_poll = Some(Instant::now()); }
        let panes: Vec<_> = self.workspaces.iter().flat_map(|w| w.all_panes()).collect();
        for pane in panes {
            let Some(Pane { kind: PaneKind::Term { session, pending, .. }, .. }) = self.panes.get(&pane) else { continue; };
            if pending.is_some() || self.terminal_launch_drafts.contains_key(&pane) { continue; }
            let session = *session;
            let terminal = self.saved_terminals.get(&pane);
            let same_owner = session.and_then(|id| self.conn.infos.get(&id)).is_some_and(|info| {
                terminal.and_then(|saved| saved.owner).is_none_or(|owner| owner == info.into())
            });
            if let Some(session) = session.filter(|_| same_owner) {
                self.remember_terminal(pane, session);
                if poll_scrollback && self.agent_views.get(&pane).is_none_or(|view| view.presentation() == agent_gui::Presentation::Terminal) {
                    self.conn.read_scrollback(session);
                }
            } else if session.is_some() || terminal.is_some() {
                self.reopen_terminal(pane, session);
            } else {
                self.spawn_for_pane(pane);
            }
        }
    }

    fn retain_disconnected_launches(&mut self) {
        for (_, pane) in std::mem::take(&mut self.pending_creates) {
            if let Some(Pane { kind: PaneKind::Term { pending, .. }, .. }) = self.panes.get_mut(&pane) {
                *pending = None;
            }
            self.retain_terminal_launch(pane,kiln_common::i18n::tr("시작 중 연결이 끊겼습니다. 실행 여부를 확인한 뒤 다시 시작하세요.").into());
        }
        // Request IDs belong to one connection; a new client may reuse them.
        self.cancelled_creates.clear();
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let mac = cfg!(target_os = "macos");
        let base = if mac { Modifiers::MAC_CMD } else { Modifiers::CTRL | Modifiers::SHIFT };
        let base_shift = if mac { Modifiers::MAC_CMD | Modifiers::SHIFT } else { Modifiers::CTRL | Modifiers::SHIFT | Modifiers::ALT };
        let base_alt = if mac { Modifiers::MAC_CMD | Modifiers::ALT } else { Modifiers::CTRL | Modifiers::ALT };
        use tools::ToolKind as T;
        let mut table: Vec<(Modifiers, Key, Action)> = vec![
            (base, Key::T, Action::NewPage),
            (base, Key::D, Action::Split(Dir::Horizontal)),
            (base_shift, Key::D, Action::Split(Dir::Vertical)),
            (base, Key::W, Action::CloseActive),
            (base, Key::N, Action::NewWorkspace(None)),
            (base, Key::P, Action::QuickOpen),
            (base, Key::K, Action::OpenPalette),
            (base, Key::J, Action::OpenRecent),
            (base_shift, Key::J, Action::OpenLaunchers),
            (base_shift, Key::P, Action::OpenPalette),
            (base, Key::B, Action::ToggleSidebar),
            (base, Key::Equals, Action::FontDelta(1.0)),
            (base, Key::Plus, Action::FontDelta(1.0)),
            (base, Key::Minus, Action::FontDelta(-1.0)),
            (base, Key::Num0, Action::FontDelta(0.0)),
            (base, Key::F, Action::FindInFocused),
            (base_shift, Key::Enter, Action::ToggleZoom(None)),
            (base_shift, Key::E, Action::ToggleSheet(T::Explorer)),
            (base_shift, Key::L, Action::OpenHistory),
            (base_shift, Key::F, Action::ToggleSheet(T::Search)),
            (base_shift, Key::G, Action::ToggleSheet(T::Git)),
            (base_shift, Key::R, Action::ToggleSheet(T::PullRequests)),
            (base_shift, Key::B, Action::ToggleSheet(T::Database)),
            (base_shift, Key::M, Action::ToggleSheet(T::Problems)),
            (base_shift, Key::U, Action::JumpUnread),
            (base_shift, Key::OpenBracket, Action::NextPage(-1)),
            (base_shift, Key::CloseBracket, Action::NextPage(1)),
            (base_alt, Key::ArrowLeft, Action::Navigate(Nav::Left)),
            (base_alt, Key::ArrowRight, Action::Navigate(Nav::Right)),
            (base_alt, Key::ArrowUp, Action::Navigate(Nav::Up)),
            (base_alt, Key::ArrowDown, Action::Navigate(Nav::Down)),
            (base_alt, Key::Equals, Action::Equalize),
            (base, Key::Comma, Action::OpenSettings),
        ];
        for (m, k, a) in &mut table {
            let id = match a { Action::OpenPalette if *k == Key::K => Some("palette"), Action::OpenRecent=>Some("recent"), Action::OpenLaunchers=>Some("launchers"), Action::NewWorkspace(None)=>Some("projects"), Action::QuickOpen=>Some("files"), Action::ToggleSidebar=>Some("sidebar"), Action::NewPage=>Some("new_task"), Action::Split(Dir::Horizontal)=>Some("split_right"), Action::Split(Dir::Vertical)=>Some("split_down"), Action::CloseActive=>Some("close_panel"), Action::ToggleZoom(_)=>Some("focus_panel"), Action::Equalize=>Some("equalize"), Action::NextPage(1)=>Some("next_task"), Action::NextPage(-1)=>Some("previous_task"), Action::JumpUnread=>Some("unread"), _=>None };
            if let Some(id)=id { let binding=self.keymap.resolve(id,KeyboardShortcut::new(*m,*k)); *m=binding.modifiers; *k=binding.logical_key; }
        }
        // consume_shortcut 은 추가 Shift/Alt 를 무시하므로 수식키가 많은 조합부터 검사한다.
        table.sort_by_key(|(m, _, _)| std::cmp::Reverse(m.shift as u8 + m.alt as u8 + m.ctrl as u8 + m.mac_cmd as u8));
        for (m, k, a) in table {
            if ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(m, k))) {
                self.actions.push(a);
            }
        }
        let nums = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
        let page_mod = if mac { Modifiers::MAC_CMD | Modifiers::ALT } else { Modifiers::ALT };
        for (i, k) in nums.iter().enumerate() {
            if ctx.input_mut(|inp| inp.consume_shortcut(&KeyboardShortcut::new(page_mod, *k))) {
                self.actions.push(Action::SelectPage(i));
            }
            if ctx.input_mut(|inp| inp.consume_shortcut(&KeyboardShortcut::new(base, *k))) {
                self.actions.push(Action::SelectWorkspace(i));
            }
        }
    }
}

/// 테스트용 상태 조회.
impl KilnApp {
    /// Inspect every workspace: inactive editors and pending DB edits are equally important.
    fn unsaved_items(&self, workspace: Option<usize>) -> Vec<String> {
        let mut items: Vec<String> = self.workspaces.iter().enumerate().filter(|(i, _)| workspace.is_none_or(|wanted| *i == wanted))
            .flat_map(|(_, ws)| ws.all_panes().into_iter().filter_map(|id| {
                let tool = self.panes.get(&id)?.tool()?;
                tool.is_dirty().then(|| {
                    let name = tool.path().map(|p| short_path(p)).unwrap_or_else(|| tool.title());
                    format!("• {} — {name}", ws.name)
                })
            })).collect();
        for (_, ws) in self.workspaces.iter().enumerate().filter(|(i, _)| workspace.is_none_or(|wanted| *i == wanted)) {
            items.extend(ws.tools.unsaved_drafts().into_iter().map(|draft| format!("• {} — {draft}", ws.name)));
        }
        for ws in self.workspaces.iter().enumerate().filter(|(i,_)| workspace.is_none_or(|wanted| *i==wanted)).map(|(_,ws)|ws) {
            for pane in ws.all_panes() {
                if workspace.is_some() && self.agent_views.get(&pane).is_some_and(agent_gui::AgentPane::has_draft) {items.push(kiln_common::trf!("• {} — 대화 초안",ws.name));}
                if self.terminal_launch_drafts.get(&pane).is_some_and(|draft|draft.command.is_some()) || self.pending_input.contains_key(&pane) {
                    items.push(kiln_common::trf!("• {} — 실행 확인이 필요한 터미널 요청",ws.name));
                }
            }
        }
        if workspace.is_none() && self.projects.has_unsaved_edits() { items.push(kiln_common::i18n::tr("• 프로젝트 — 편집 중인 작업 정보").into()); }
        if workspace.is_none() && self.keymap.has_unsaved_edits() { items.push(kiln_common::i18n::tr("• 설정 — 저장하지 않은 단축키").into()); }
        if workspace.is_none() && self.launchers.has_unsaved_edits() { items.push(kiln_common::i18n::tr("• 저장 명령 — 작성 중인 명령").into()); }
        items
    }

    fn block_remote_operations(&mut self, workspace: Option<usize>) -> bool {
        let operations = self.workspaces.iter().enumerate().filter(|(i,_)| workspace.is_none_or(|wanted| *i == wanted))
            .flat_map(|(_,ws)| ws.tools.remote_pending_operations()).collect::<Vec<_>>();
        if operations.is_empty() { return false; }
        self.toast(kiln_common::i18n::tr("원격 작업 진행 중"), &operations.join("\n"), ToastKind::Info, None);
        true
    }

    fn block_submitted_database_write(&mut self, panes:&[PaneId])->bool {
        let reason=panes.iter().filter_map(|id|self.panes.get(id).and_then(|p|p.tool())).find_map(|tool|tool.close_block_reason().map(|reason| (reason, tool.key().starts_with("remote-file:"))));
        if let Some((reason, remote))=reason {self.toast(kiln_common::i18n::tr(if remote {"원격 작업 진행 중"} else {"DB 변경 반영 중"}),reason,ToastKind::Info,None);true}else{false}
    }

    fn guard_window_close(&mut self, ctx: &egui::Context) {
        #[cfg(target_os="macos")]
        let native_requested=macos::take_termination_request();
        #[cfg(not(target_os="macos"))]
        let native_requested=false;
        let requested = native_requested || ctx.input(|i| i.viewport().close_requested());
        if self.quit_confirmed || !requested { return; }
        if self.block_remote_operations(None) || self.block_submitted_database_write(&self.panes.keys().copied().collect::<Vec<_>>()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            #[cfg(target_os="macos")] macos::reply_to_termination(false);
            return;
        }
        if self.projects.is_busy() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            #[cfg(target_os="macos")] macos::reply_to_termination(false);
            self.toast(kiln_common::i18n::tr("Worktree 생성 중"), kiln_common::i18n::tr("진행 중인 Git 작업이 끝난 후 종료하세요."), ToastKind::Info, None);
            return;
        }
        if self.agent_views.values().any(agent_gui::AgentPane::importing) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            #[cfg(target_os="macos")] macos::reply_to_termination(false);
            self.toast(kiln_common::i18n::tr("이미지 가져오는 중…"),kiln_common::i18n::tr("이미지 가져오기가 끝난 후 종료하세요."),ToastKind::Info,None);return;
        }
        let dirty = self.unsaved_items(None);
        if dirty.is_empty() {
            self.save_if_changed(true);
            if self.save_error.is_none(){if native_requested{self.quit_confirmed=true;ctx.send_viewport_cmd(egui::ViewportCommand::Close);}return;}
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            #[cfg(target_os="macos")] macos::reply_to_termination(false);
            self.recovery_open=true;
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        // AppKit's NSTerminateLater runs NSModalPanelRunLoopMode, but winit
        // dispatches queued input in the default mode. End native deferral before
        // showing an egui confirmation so its buttons and keyboard remain live.
        #[cfg(target_os="macos")] macos::reply_to_termination(false);
        // A Dock/background quit must reveal the loss prompt. Focus alone does
        // not restore an invisible or minimized viewport.
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        if self.confirm.is_none() {
            let previous = ctx.memory(|m| m.focused());
            ctx.data_mut(|data| data.insert_temp(egui::Id::new("quit-return-focus"), previous));
        }
        self.confirm = Some(Confirm { skip_running_confirmation: None,
            title: kiln_common::i18n::tr("저장하지 않은 변경이 있습니다").into(),
            body: kiln_common::trf!("{}\n실행 중인 터미널 작업은 계속됩니다.\n\n작성 중인 내용:\n{}",
                if !self.launchers.has_unsaved_edits() && !self.projects.has_unsaved_edits() && !self.keymap.has_unsaved_edits() {
                    kiln_common::i18n::tr("다음에 Kiln을 열면 작성 중인 내용을 이어서 편집할 수 있습니다. 파일과 데이터베이스에는 적용하지 않습니다.")
                } else { kiln_common::i18n::tr("계속 편집하려면 취소하세요. 변경 내용을 버리고 종료하면 아래 항목은 복구할 수 없습니다.") }, dirty.join("\n")),
            ok: kiln_common::i18n::tr("변경 버리고 종료").into(),
            action: Action::QuitConfirmed,
        });
    }

    #[doc(hidden)]
    pub fn debug_queue_action(&mut self, action: Action) { self.actions.push(action); }
    /// Isolated GUI guard fixture; never submits a database operation.
    #[doc(hidden)]
    pub fn debug_blocked_database_tool(&mut self, applying:std::sync::Arc<std::sync::atomic::AtomicBool>)->u64 {
        struct Blocked(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl tools::ToolTab for Blocked {
            fn title(&self)->String{"Guard fixture".into()}
            fn key(&self)->String{"guard-fixture".into()}
            fn ui(&mut self,_:&mut egui::Ui)->Vec<Action>{Vec::new()}
            fn is_dirty(&self)->bool{true}
            fn close_block_reason(&self)->Option<&'static str>{self.0.load(std::sync::atomic::Ordering::SeqCst).then_some("Fixture database write is pending")}
        }
        self.place_card(PaneKind::Tool(Box::new(Blocked(applying))));
        self.ws().page().focused
    }


    #[doc(hidden)]
    pub fn debug_apply_action(&mut self, ctx: &egui::Context, action: Action) { self.apply(action,ctx); }
    #[doc(hidden)]
    pub fn debug_set_agent_presentation(&mut self, presentation: agent_gui::Presentation) {self.settings.agent_presentation=presentation;}
    #[doc(hidden)]
    pub fn debug_agent_draft(&self,pane:PaneId)->Option<agent_gui::SavedDraft>{self.agent_views.get(&pane).map(agent_gui::AgentPane::draft)}
    pub fn debug_focused_agent_draft(&self)->Option<agent_gui::SavedDraft>{self.focused_pane().and_then(|p|self.agent_views.get(&p)).map(agent_gui::AgentPane::draft)}
    pub fn debug_set_shell(&mut self, shell: String) { self.settings.shell=shell; }
    #[doc(hidden)]
    pub fn debug_launch_drafts(&self) -> Vec<(PaneId,Option<String>)> { self.terminal_launch_drafts.values().map(|draft|(draft.pane,draft.command.clone())).collect() }
    #[doc(hidden)]
    pub fn debug_pending_launches(&self) -> usize { self.pending_creates.len() }
    #[doc(hidden)]
    pub fn debug_cancelled_launches(&self) -> usize { self.cancelled_creates.len() }
    #[doc(hidden)]
    #[doc(hidden)]
    pub fn debug_cli_fixture_update(&mut self,tool:kiln_accounts::Tool,binary:PathBuf) {self.settings.cli_restart_after_update=true;self.cli_updates.fixture_update(tool,binary);}
    #[doc(hidden)]
    pub fn debug_accounts(&self)->kiln_accounts::AccountManager {self.rotator.mgr.clone()}
    pub fn debug_focused_launch_spec(&self) -> Option<SpawnSpec> { self.focused_pane().and_then(|pane| self.launch_specs.get(&pane)).cloned() }
    #[doc(hidden)]
    pub fn debug_focused_pane_id(&self) -> Option<PaneId> { self.focused_pane() }
    #[doc(hidden)]
    pub fn debug_busy_process(&self, pane: PaneId) -> Option<String> { self.pane_is_busy(pane) }
    #[doc(hidden)]
    pub fn debug_pane_rects(&self) -> Vec<(PaneId,egui::Rect)> { self.workspaces[self.active].page().rects.clone() }
    #[doc(hidden)]
    pub fn debug_pane_sessions(&self) -> Vec<(PaneId,SessionId)> { self.workspaces[self.active].page().root.panes().into_iter().filter_map(|id|self.panes.get(&id).and_then(|pane|pane.session()).map(|session|(id,session))).collect() }
    #[doc(hidden)]
    pub fn debug_split(&mut self,ctx:&egui::Context,vertical:bool) { self.apply(Action::Split(if vertical {Dir::Vertical}else{Dir::Horizontal}),ctx); }
    #[doc(hidden)]
    pub fn debug_disconnect(&mut self, ctx:&egui::Context) {
        let mut offline=Conn::offline(ctx.clone());
        offline.infos=std::mem::take(&mut self.conn.infos);
        offline.screens=std::mem::take(&mut self.conn.screens);
        self.conn=offline;
    }
    #[doc(hidden)]
    pub fn debug_checkpoint_restore(&mut self,ctx:&egui::Context) {
        self.cancel_pane_layout();
        let snapshot=self.persist();
        let bytes=serde_json::to_vec(&snapshot).unwrap();
        self.workspaces.clear();self.panes.clear();self.agent_views.clear();self.agent_gui_imports.clear();self.shell_agent_views.clear();self.shell_agent_drafts.clear();self.shell_agent_scan=None;self.pending_input.clear();self.pending_agent_prompts.clear();self.pending_creates.clear();self.launch_specs.clear();self.saved_terminals.clear();self.cli_restarts.clear();self.cli_confirmations.clear();self.terminal_launch_drafts.clear();
        self.restore(serde_json::from_slice(&bytes).unwrap(),ctx);
    }

    #[doc(hidden)]
    pub fn debug_unsaved_items(&self) -> Vec<String> { self.unsaved_items(None) }

    #[doc(hidden)]
    pub fn debug_workspace_count(&self) -> usize { self.workspaces.len() }
    #[doc(hidden)]
    pub fn debug_active_workspace_name(&self) -> &str { &self.workspaces[self.active].name }
    #[doc(hidden)]
    pub fn debug_workspace_prompts(&self) -> Vec<String> { self.workspaces.iter().map(|w|w.tools.drafts().agent_prompt).collect() }
    #[doc(hidden)]
    pub fn debug_workspace_panes(&self) -> Vec<Vec<PaneId>> { self.workspaces.iter().map(Workspace::all_panes).collect() }
    #[doc(hidden)]
    pub fn debug_set_sidebar_width(&mut self, width:f32) { self.settings.sidebar_width=width; }
    #[doc(hidden)]
    pub fn debug_begin_project_rename(&mut self, name:&str) {self.workspaces[self.active].renaming=Some(name.into());}
    #[doc(hidden)]
    pub fn debug_sheet_open(&self)->bool {self.workspaces[self.active].sheet.is_some()}
    #[doc(hidden)]
    pub fn debug_active_workspace_root(&self) -> &Path { &self.workspaces[self.active].root }
    #[doc(hidden)]
    pub fn debug_tool_keys(&self) -> Vec<String> { self.panes.values().filter_map(|p|p.tool().map(|t|t.key())).collect() }
    #[doc(hidden)]
    pub fn debug_task_count(&self) -> usize { self.workspaces[self.active].pages.len() }
    #[doc(hidden)]
    pub fn debug_focused_is_visible(&self) -> bool {
        let page=self.workspaces[self.active].page();
        page.rects.iter().any(|(id,_)|*id==page.focused)
    }


    #[doc(hidden)]
    pub fn debug_focused_session(&self) -> Option<SessionId> { self.focused_session() }

    #[doc(hidden)]
    pub fn debug_focused_text(&self) -> Option<String> {
        let s = self.focused_session()?;
        let sc = self.conn.screens.get(&s)?;
        Some(sc.lines.iter().map(|l| l.text().trim_end().to_string()).collect::<Vec<_>>().join("\n"))
    }

    #[doc(hidden)]
    pub fn debug_image_count(&self) -> usize {
        self.conn.textures.len()
    }

    #[doc(hidden)]
    pub fn debug_pane_count(&self) -> usize {
        self.workspaces[self.active].page().root.panes().len()
    }

    /// 포커스된 카드 제목(터미널이면 "terminal").
    #[doc(hidden)]
    pub fn debug_active_tab_title(&self) -> String {
        match self.focused_pane().and_then(|p| self.panes.get(&p)).map(|p| &p.kind) {
            Some(PaneKind::Tool(t)) => t.title(),
            _ => "terminal".into(),
        }
    }

    #[doc(hidden)]
    pub fn debug_recovery_fixture(&mut self, prompt:&str) {
        let mut drafts=self.ws().tools.drafts();drafts.agent_prompt=prompt.into();self.ws().tools.restore_drafts(&drafts);
        let pane=self.focused_pane().unwrap();
        self.terminal_launch_drafts.insert(pane,state::TerminalLaunchDraft {pane,command:None,reason:"Invalid shell".into()});
        self.recovery_open=true;
    }

    #[doc(hidden)]
    pub fn debug_workspace_names(&self) -> Vec<String> { self.workspaces.iter().map(|ws| ws.name.clone()).collect() }

    /// The number of task rows the sidebar lists under each workspace.
    #[doc(hidden)]
    pub fn debug_workspace_task_counts(&self) -> Vec<usize> { (0..self.workspaces.len()).map(|i| self.workspace_tasks(i).len()).collect() }

    #[doc(hidden)]
    pub fn debug_set_accounts(&mut self, manager: kiln_accounts::AccountManager) {
        self.rotator = rotation::Rotator::new(manager);
    }

    #[doc(hidden)]
    pub fn debug_codex_limit(&mut self, session: SessionId, switching_on: bool) {
        let tool = kiln_accounts::Tool::Codex;
        self.handle_rotation(vec![if switching_on { rotation::RotationEvent::NoAccount { tool } } else { rotation::RotationEvent::LimitReached { session, tool, reset_hint: None } }]);
    }

    #[doc(hidden)]
    pub fn debug_toast_buttons(&self) -> Vec<String> {
        self.toasts.iter().filter_map(|toast| toast.button.as_ref().map(|(label, _)| label.clone())).collect()
    }

    #[doc(hidden)]
    pub fn debug_limit_workspace(&mut self, session:SessionId)->String {
        self.handle_rotation(vec![rotation::RotationEvent::LimitReached { session,tool:kiln_accounts::Tool::Codex,reset_hint:None }]);
        self.notifications.items.last().unwrap().workspace.clone()
    }

    #[doc(hidden)]
    pub fn debug_open_settings(&mut self, section: usize) {
        self.settings_ui.open = true;
        self.settings_ui.section = section;
    }

    #[doc(hidden)]
    pub fn debug_open_palette(&mut self) {
        self.palette.open();
    }

    #[doc(hidden)]
    pub fn debug_set_theme(&mut self, ctx: &egui::Context, name: &str) {
        self.apply(Action::SetTheme(name.into()), ctx);
    }

    #[doc(hidden)]
    pub fn debug_connection_notice_inbox_growth(&mut self, ctx:&egui::Context)->usize {
        let before=self.notifications.items.len();
        self.conn.events.extend([ConnEvent::Upgrading,ConnEvent::Connected]);
        self.handle_conn_events(ctx);
        self.notifications.items.len()-before
    }

    /// Deliver a daemon event through the same path as live attention updates.
    #[doc(hidden)]
    pub fn debug_deliver_attention(&mut self, ctx:&egui::Context, activity:Option<kiln_proto::AgentActivity>)->bool {
        let session=self.focused_session().expect("focused terminal");
        self.conn.events.push(match activity {
            Some(activity)=>ConnEvent::Activity {session,activity},
            None=>ConnEvent::Notification {session,title:"Attention regression".into(),body:"Review output".into()},
        });
        self.handle_conn_events(ctx);
        self.notifications.items.last().expect("recorded notification").read
    }

    #[doc(hidden)]
    pub fn debug_unread_count(&self)->usize {self.notifications.unread_count()}

    #[doc(hidden)]
    pub fn debug_toast_titles(&self) -> Vec<String> {
        self.toasts.iter().map(|t| t.title.clone()).collect()
    }

    #[doc(hidden)]
    pub fn debug_toast(&mut self, title: &str, body: &str) {
        self.toast(title, body, ToastKind::Notify, None);
    }
}

fn os_notify(title: &str, body: &str) {
    let title = title.to_string();
    let body = body.to_string();
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
            let script = format!("display notification \"{}\" with title \"{}\"", esc(&body), esc(&title));
            let _ = std::process::Command::new("osascript").arg("-e").arg(script).output();
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let _ = std::process::Command::new("notify-send").arg(&title).arg(&body).output();
        }
        #[cfg(windows)]
        {
            let mut cmd = toast_command(&title, &body, toast_app());
            let _ = kiln_common::process::hide_window(&mut cmd).output();
        }
    });
}

/// Windows PowerShell showing a toast whose text and app ID travel in environment
/// variables, so the fixed script never contains either.
#[cfg_attr(not(windows), allow(dead_code))]
fn toast_command(title: &str, body: &str, app: &str) -> std::process::Command {
    use base64::Engine;
    const SCRIPT: &str = "$ErrorActionPreference = 'Stop'
[void][Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]
$xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02)
$text = $xml.GetElementsByTagName('text')
[void]$text.Item(0).AppendChild($xml.CreateTextNode($env:KILN_TOAST_TITLE))
[void]$text.Item(1).AppendChild($xml.CreateTextNode($env:KILN_TOAST_BODY))
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($env:KILN_TOAST_APP).Show([Windows.UI.Notifications.ToastNotification]::new($xml))
";
    let script: Vec<u8> = SCRIPT.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let program = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"))
        .unwrap_or_else(|| PathBuf::from("powershell.exe"));
    let mut cmd = std::process::Command::new(program);
    cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &base64::engine::general_purpose::STANDARD.encode(script)])
        .env("KILN_TOAST_TITLE", title)
        .env("KILN_TOAST_BODY", body)
        .env("KILN_TOAST_APP", app);
    cmd
}

/// The app ID toasts are shown under: Kiln's when its Start-menu shortcut registers it,
/// otherwise Windows PowerShell's, since Windows shows toasts only for registered app IDs.
#[cfg(windows)]
fn toast_app() -> &'static str {
    let registered = std::env::var_os("APPDATA")
        .map(|dir| PathBuf::from(dir).join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Kiln.lnk").is_file())
        .unwrap_or(false);
    if registered { "dev.kiln.app" } else { r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe" }
}

#[cfg(test)]
mod toast_tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn toast_text_travels_in_the_environment_not_the_script() {
        let title = "Build `done' $(rm) \"quoted\"";
        let body = "한글 본문\n둘째 줄";
        let cmd = toast_command(title, body, "dev.kiln.app");
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let encoded = args.iter().position(|a| a == "-EncodedCommand").map(|i| args[i + 1].clone()).expect("encoded script");
        let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).unwrap();
        let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let script = String::from_utf16(&units).unwrap();
        assert!(script.contains("ToastNotificationManager"));
        assert!(!script.contains("Build") && !script.contains("한글"));
        let env: std::collections::HashMap<String, Option<String>> = cmd.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))).collect();
        assert_eq!(env["KILN_TOAST_TITLE"].as_deref(), Some(title));
        assert_eq!(env["KILN_TOAST_BODY"].as_deref(), Some(body));
        assert_eq!(env["KILN_TOAST_APP"].as_deref(), Some("dev.kiln.app"));
    }
}

/// The first workspace when none is saved: the launch folder, unless it is a drive or
/// file-system root or inside the Windows folder.
fn first_workspace(cwd: Option<PathBuf>, home: PathBuf) -> PathBuf {
    cwd.filter(|dir| dir.parent().is_some() && !in_windows_folder(dir)).unwrap_or(home)
}

fn in_windows_folder(dir: &Path) -> bool {
    #[cfg(windows)]
    {
        let Some(root) = std::env::var_os("SystemRoot").map(PathBuf::from) else { return false; };
        let lower = |p: &Path| p.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect::<Vec<_>>();
        lower(dir).starts_with(&lower(&root))
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        false
    }
}

/// Windows 확장 경로 접두(`\\?\`)를 떼어 일반 경로로 만든다.
fn normalize_path(p: PathBuf) -> PathBuf {
    kiln_common::paths::simplified(&p).to_path_buf()
}

/// Input other than pointer motion, which can change application state.
fn changes_state(event: &egui::Event) -> bool {
    !matches!(event, egui::Event::PointerMoved(_) | egui::Event::MouseMoved(_))
}

#[cfg(test)]
mod follow_up_pass_tests {
    use super::*;
    #[test]
    fn first_workspace_avoids_roots_and_the_windows_folder() {
        let home = std::env::temp_dir().join("home");
        let project = std::env::temp_dir().join("project");
        assert_eq!(first_workspace(Some(project.clone()), home.clone()), project);
        assert_eq!(first_workspace(None, home.clone()), home);
        let root = project.ancestors().last().unwrap().to_path_buf();
        assert_eq!(first_workspace(Some(root), home.clone()), home);
        #[cfg(windows)]
        {
            let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
            let shouted = PathBuf::from(system.to_string_lossy().to_uppercase());
            assert_eq!(first_workspace(Some(shouted), home.clone()), home);
        }
    }
    #[test]
    fn clicks_and_keys_change_state_but_pointer_motion_does_not() {
        let click = egui::Event::PointerButton { pos: egui::Pos2::ZERO, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() };
        let key = egui::Event::Key { key: egui::Key::D, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND };
        assert!(changes_state(&click));
        assert!(changes_state(&key));
        assert!(!changes_state(&egui::Event::PointerMoved(egui::Pos2::ZERO)));
        assert!(!changes_state(&egui::Event::MouseMoved(egui::Vec2::ZERO)));
    }
}

/// `p` relative to the first workspace root that contains it, or `short_path` otherwise.
/// The root itself is shown with `short_path`.
pub(crate) fn workspace_path(p: &Path, roots: &[&Path]) -> String {
    roots
        .iter()
        .find_map(|root| p.strip_prefix(root).ok())
        .filter(|relative| !relative.as_os_str().is_empty())
        .map(|relative| relative.to_string_lossy().into_owned())
        .unwrap_or_else(|| short_path(p))
}

#[cfg(test)]
mod workspace_path_tests {
    use super::*;
    #[test]
    fn paths_inside_either_workspace_root_are_relative() {
        let roots = [Path::new("/tmp/work"), Path::new("/private/tmp/work")];
        assert_eq!(workspace_path(Path::new("/private/tmp/work/src/main.rs"), &roots), "src/main.rs");
        assert_eq!(workspace_path(Path::new("/tmp/work/api"), &roots), "api");
        assert_eq!(workspace_path(Path::new("/private/tmp/work"), &roots), "/private/tmp/work");
        assert_eq!(workspace_path(Path::new("/opt/elsewhere"), &roots), "/opt/elsewhere");
    }
}

pub(crate) fn short_path(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if let Some(home) = kiln_common::paths::home() {
        let h = home.to_string_lossy();
        if let Some(rest) = s.strip_prefix(h.as_ref()) {
            return format!("~{rest}");
        }
    }
    s
}

impl eframe::App for KilnApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(target_os = "macos")]
        self.open_native_paths(ctx);
        {
            #[cfg(target_os="macos")]
            let menu_request = macos::take_settings_request();
            #[cfg(not(target_os="macos"))]
            let menu_request = false;
            let helper_request = crate::native_actions::take_settings_request();
            if menu_request || helper_request {
                self.settings_ui.open = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            #[cfg(windows)]
            if let Some(folder) = crate::native_actions::take_folder_request() {
                self.apply(Action::NewWorkspace(Some(folder)), ctx);
            }
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        self.guard_window_close(ctx);
        // Window controls stay available while a settings or project modal is open.
        let fullscreen_shortcut=if cfg!(target_os="macos") {
            KeyboardShortcut::new(Modifiers::CTRL|Modifiers::MAC_CMD,Key::F)
        } else { KeyboardShortcut::new(Modifiers::NONE,Key::F11) };
        if ctx.input_mut(|input|input.consume_shortcut(&fullscreen_shortcut)) {
            self.apply(Action::ToggleFullscreen,ctx);
        }
        crate::companion::publish_unread(self.notifications.unread_count());
        #[cfg(windows)]
        {
            if let Some(version) = updater_windows::take_announcement() {
                self.toast(kiln_common::trf!("Kiln {version} 업데이트"), kiln_common::i18n::tr("설정 → 앱 정보에서 설치할 수 있습니다."), ToastKind::Info, None);
            }
            if !self.relaunch_after_update && matches!(updater_windows::state(), updater_windows::State::Installed(_)) {
                self.relaunch_after_update = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        self.conn.pump();
        let focused_now = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if focused_now && !self.window_focused {
            let ids: Vec<PaneId> = self.workspaces.get(self.active).map(|w| w.all_panes()).unwrap_or_default();
            for p in ids {
                if let Some(Pane { kind: PaneKind::Tool(t), .. }) = self.panes.get_mut(&p) {
                    t.on_focus_regained();
                }
            }
        }
        self.window_focused = focused_now;
        self.handle_conn_events(ctx);
        self.start_prepared_agents(ctx);
        self.tick_shell_agents(ctx);
        self.tick_agent_gui_imports(ctx);
        for (id,view) in &mut self.agent_views {
            let alive=if self.conn.is_connected() && self.conn.sessions_listed {
                self.panes.get(id).and_then(Pane::session).and_then(|s|self.conn.infos.get(&s)).map(|i|i.exited.is_none())
            }else{None};
            if view.shell_detached() {view.set_transport_alive(false);} else {match alive {Some(alive)=>view.set_transport_alive(alive),None=>view.transport_unverified()}};view.tick(ctx);
        }
        while let Ok(r) = self.clones.1.try_recv() {
            match r {
                Ok(p) => self.add_workspace(p, ctx),
                Err(e) => self.toast(kiln_common::i18n::tr("저장소 복제 실패"), e, ToastKind::Error, None),
            }
        }
        self.rotator.set_managed(self.panes.iter().filter_map(|(pane,p)|self.launch_specs.get(pane).filter(|spec|agent_runtime::record_path(spec).is_some() || agent_gui::descriptor(spec).is_some() || self.shell_agent_views.contains_key(pane)).and_then(|_|p.session())));
        self.tick_agent_handover(ctx);
        self.tick_cli_updates(ctx);
        if self.agy_conversations.due() {
            let launches = self.panes.iter().filter_map(|(pane, p)| {
                let info = self.conn.infos.get(&p.session()?)?;
                info.exited.is_none().then_some(())?;
                let (record, generation) = agent_runtime::launch_of(self.launch_specs.get(pane)?)?;
                Some((record, generation, info.pid))
            }).collect();
            self.agy_conversations.tick(launches);
        }
        self.tick_capacity_recovery(ctx);
        let sync_terminals = self.workspaces.iter().flat_map(|w| {
            let root = w.tools.canonical_root().to_path_buf();
            w.all_panes().into_iter().filter_map(|pane| {
                let session = self.panes.get(&pane)?.session()?;
                let info = self.conn.infos.get(&session)?;
                if info.exited.is_some() { return None; }
                let managed = self.agent_views.contains_key(&pane) || self.launch_specs.get(&pane).and_then(agent_runtime::record_path).is_some();
                let active = managed || info.fg_process.as_deref().and_then(rotation::tool_for).is_some();
                Some((session, (root.clone(), active)))
            }).collect::<Vec<_>>()
        }).collect();
        self.conversation_sync.observe_terminals(sync_terminals);
        self.conversation_sync.tick(&mut self.settings, self.workspaces.iter().filter(|w| w.conversation_sync).map(|w| w.tools.canonical_root().to_path_buf()).collect(), ctx);
        self.rotator.poll(&mut self.conn);
        let mut out = Vec::new();
        self.rotator.tick(&mut self.conn, &mut out);
        self.handle_rotation(out);
        if self.rotator.busy() {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if self.conn.infos.values().any(|i| i.fg_process.as_deref().and_then(rotation::tool_for).is_some()) {
            ctx.request_repaint_after(Duration::from_secs(3));
        }
        self.cancel_layout_escape(ctx);
        let quick_open = self.workspaces.get(self.active).is_some_and(|w| w.tools.quick_is_open());
        if self.confirm.is_none() && self.rename_page.is_none() && !self.recovery_open && self.agent_request_view.is_none() && self.workspace_dialog.is_none() && !self.projects.is_open() && !self.launchers.is_open() && !self.palette.is_open() && !quick_open && !self.settings_ui.open && self.conversation_sync.detail.is_none() && !self.notifications.open && self.workspaces.iter().all(|w| w.renaming.is_none()) {
            self.shortcuts(ctx);
        }
        let active = self.active;
        for (i, ws) in self.workspaces.iter_mut().enumerate() {
            ws.tools.tick(i == active);
        }
        for p in self.panes.values_mut() {
            if let PaneKind::Tool(t) = &mut p.kind {
                t.tick();
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        self.theme = Theme::current();
        self.conn.begin_terminal_focus_frame();
        self.ui_topbar(ui);
        self.ui_spaces(ui);
        self.ui_sheet(ui);
        self.ui_canvas(ui);
        // A click closing the confirmation must not hit an underlying modal
        // that becomes visible in the same frame.
        let confirmation_was_open = self.confirm.is_some();
        self.ui_overlays(ctx);
        self.ui_notifications(ctx);
        if !confirmation_was_open {
            self.ui_product_overlays(ctx);
            let restore = ctx.data_mut(|data| data.remove_temp::<bool>(egui::Id::new("quit-restore-focus")).unwrap_or(false));
            if restore {
                let previous = ctx.data_mut(|data| data.remove_temp::<Option<egui::Id>>(egui::Id::new("quit-return-focus")).flatten());
                if let Some(id) = previous { ctx.memory_mut(|memory| memory.request_focus(id)); }
            }
        }

        self.conn.finish_terminal_focus_frame(ctx);
        if let Some((session,_))=self.conn.observed_terminal(ctx) {
            if self.session_is_observed(session,ctx) && (self.notifications.items.iter().any(|n|!n.read && n.session==Some(session)) || self.conn.infos.get(&session).is_some_and(|i|i.attention)) {
                self.acknowledge_session(session);
            }
        }
        let actions = std::mem::take(&mut self.actions);
        // This pass was drawn before its input and actions took effect; the next pass shows them.
        if !actions.is_empty() || ctx.input(|i| i.events.iter().any(changes_state)) {
            ctx.request_repaint();
        }
        for a in actions {
            self.apply(a, ctx);
        }
        self.remember_focused_pane();
        self.save_if_changed(false);
    }

    fn on_exit(&mut self) {
        #[cfg(feature = "updater-test")]
        crate::updater_fixture_event("gui-on-exit");
        if !self.rotator.mgr.shutdown_logins() {
            log::warn!("accounts: browser-login cleanup did not finish before GUI exit");
        }
        self.save_if_changed(true);
        for ws in &self.workspaces {
            ws.tools.lsp.shutdown();
        }
        #[cfg(target_os = "macos")]
        macos::reply_to_termination(true);
        #[cfg(windows)]
        if self.relaunch_after_update {
            if let Some(dir) = updater_windows::installed_dir() {
                let _ = std::process::Command::new(dir.join("Kiln.exe")).spawn();
            }
        }
    }
}
