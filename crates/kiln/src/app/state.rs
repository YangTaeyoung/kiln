//! 디스크에 저장하는 앱 상태(스페이스, 페이지, 카드 배치, 세션 id, 설정).

use super::layout::{Node, PaneId};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Default, Clone, PartialEq)]
#[serde(default)]
pub struct Persist {
    pub workspaces: Vec<WorkspaceP>,
    pub active: usize,
    pub settings: Settings,
    pub sidebar_open: bool,
    pub notifications: Vec<super::notifications::Notification>,
    pub recent_panes: Vec<PaneId>,
    pub terminal_launch_drafts: Vec<TerminalLaunchDraft>,
}

/// A launch with no confirmed input delivery. Restored only for explicit review.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct TerminalLaunchDraft {
    pub pane: PaneId,
    pub command: Option<String>,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub agent_presentation: super::agent_gui::Presentation,
    pub font_size: f32,
    /// Installed font for interface text. `None` uses the bundled Pretendard.
    pub interface_font: Option<kiln_common::font_catalog::FontChoice>,
    /// Installed font for terminals, editors and code. `None` uses the bundled JetBrains Mono.
    pub terminal_font: Option<kiln_common::font_catalog::FontChoice>,
    pub ui_scale: f32,
    pub option_as_meta: bool,
    pub terminal_completion_preview: bool,
    pub conversation_sync_enabled: bool,
    pub conversation_sync_limits: std::collections::BTreeMap<PathBuf, usize>,
    pub conversation_sync_pair: Option<super::conversation_sync::Pair>,
    pub cli_auto_update: bool,
    pub cli_restart_after_update: bool,
    pub confirm_close_running: bool,
    pub os_notifications: bool,
    pub notification_toasts: bool,
    pub do_not_disturb: bool,
    pub shell: String,
    pub copy_on_select: bool,
    pub theme: String,
    pub line_height: f32,
    pub cursor_blink: bool,
    pub card_gap: f32,
    pub sidebar_width: f32,
}

impl Settings {
    pub fn font_selection(&self) -> kiln_common::fonts::Selection {
        kiln_common::fonts::Selection { interface: self.interface_font.clone(), terminal: self.terminal_font.clone() }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            agent_presentation: Default::default(),
            font_size: 13.5,
            interface_font: None,
            terminal_font: None,
            ui_scale: 1.0,
            option_as_meta: true,
            terminal_completion_preview: true,
            conversation_sync_enabled: false,
            conversation_sync_limits: Default::default(),
            conversation_sync_pair: None,
            cli_auto_update: false,
            cli_restart_after_update: false,
            confirm_close_running: true,
            os_notifications: true,
            notification_toasts: true,
            do_not_disturb: false,
            shell: String::new(),
            copy_on_select: false,
            theme: "kiln-dark".into(),
            line_height: 1.25,
            cursor_blink: false,
            card_gap: 8.0,
            sidebar_width: 232.0,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(default)]
pub struct WorkspaceP {
    pub conversation_sync: bool,
    pub name: String,
    pub root: PathBuf,
    pub pages: Vec<PageP>,
    pub active_page: usize,
    pub sheet: Option<String>,
    pub last_inspector: Option<String>,
    pub drafts: WorkspaceDrafts,
    /// 이전 형식(탭). 읽을 때 페이지로 옮긴다.
    #[serde(skip_serializing)]
    pub tabs: Vec<TabP>,
    #[serde(skip_serializing)]
    pub active_tab: usize,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct PageP {
    #[serde(default)]
    pub manual_split: bool,
    #[serde(default)]
    pub zoomed: Option<PaneId>,
    pub root: Node,
    pub focused: PaneId,
    pub panes: Vec<PaneP>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub agent_request: Option<PathBuf>,
    #[serde(default)]
    pub agent_request_offset: usize,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct PaneP {
    pub id: PaneId,
    pub session: Option<u64>,
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<SavedTerminal>,
    #[serde(default)]
    pub tool: Option<ToolP>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<kiln_proto::SpawnSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_draft: Option<super::agent_gui::SavedDraft>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
pub struct SavedTerminal {
    #[serde(default)]
    pub owner: Option<TerminalOwner>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scrollback: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalOwner {
    pid: u32,
    created_unix: u64,
}

impl From<&kiln_proto::SessionInfo> for TerminalOwner {
    fn from(info: &kiln_proto::SessionInfo) -> Self {
        Self { pid: info.pid, created_unix: info.created_unix }
    }
}

/// 카드에 담긴 도구(터미널이 아닌 카드).
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub enum ToolP {
    Remote { connection: String, path: String, #[serde(default)] file: Option<kiln_remote::RemoteEntry>, #[serde(default)] draft: Option<kiln_remote::ui::RemoteDraft>, #[serde(default)] profile:Option<kiln_remote::ConnectionProfile>, #[serde(default)] pending_operation:Option<String> },
    Editor { path: PathBuf, #[serde(default)] language_override: Option<String> },
    DbTable { conn: u64, schema: Option<String>, table: String },
    DbConsole { conn: u64 },
    History,
    RepositoryHistory { root: PathBuf },
    EditorDraft { path: PathBuf, draft: kiln_editor::EditorDraft, #[serde(default)] language_override: Option<String> },
    DbConsoleDraft { conn: u64, sql: String },
    DbConsoleDocument { conn: u64, document: kiln_db::ConsoleDocument },
    DbTableDraft { conn: u64, schema: Option<String>, table: String, draft: kiln_db::TableDraft },
    Diff { root: PathBuf, path: PathBuf, staged: bool },
    Commit { root: PathBuf, sha: String },
    Range { root: PathBuf, from: String, to: Option<String> },
    PrDraft { root: PathBuf, repo: Option<String>, number: u64, body: String },
    IssueDraft { root: PathBuf, repo: Option<String>, number: u64, body: String },
    Pr { root: PathBuf, repo: Option<String>, number: u64 },
    Issue { root: PathBuf, repo: Option<String>, number: u64 },
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(default)]
pub struct WorkspaceDrafts {
    pub agent_prompt:String,
    pub repositories: std::collections::BTreeMap<PathBuf, LocalRepositoryDrafts>,
    pub commit_message: String,
    pub github: kiln_git::GithubDrafts,
    pub remote: Vec<kiln_remote::ui::RemoteNavigation>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(default)]
pub struct LocalRepositoryDrafts {pub commit_message:String,pub github:kiln_git::GithubDrafts}

/// 이전 형식의 탭.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub enum TabP {
    Terminal { root: Node, focused: PaneId, panes: Vec<PaneP>, title: Option<String> },
    Editor { path: PathBuf },
    DbTable { conn: u64, schema: Option<String>, table: String },
    DbConsole { conn: u64 },
}

impl WorkspaceP {
    /// 이전 탭 형식을 페이지로 옮긴다. 도구 탭은 카드 하나짜리 페이지가 된다.
    pub fn migrate(&mut self, next_id: &mut u64) {
        if !self.pages.is_empty() || self.tabs.is_empty() {
            return;
        }
        for t in std::mem::take(&mut self.tabs) {
            let page = match t {
                TabP::Terminal { root, focused, panes, title } => PageP { root, focused, panes, title, manual_split:false, zoomed:None,agent_request:None,agent_request_offset:0 },
                other => {
                    *next_id += 1;
                    let id = *next_id;
                    let tool = match other {
                        TabP::Editor { path } => ToolP::Editor { path, language_override: None },
                        TabP::DbTable { conn, schema, table } => ToolP::DbTable { conn, schema, table },
                        TabP::DbConsole { conn } => ToolP::DbConsole { conn },
                        TabP::Terminal { .. } => unreachable!(),
                    };
                    PageP { manual_split:false, zoomed:None, root: Node::Leaf(id), focused: id, panes: vec![PaneP { id, session: None, cwd: None, terminal: None, tool: Some(tool), launch: None, agent_draft: None }], title: None,agent_request:None,agent_request_offset:0 }
                }
            };
            self.pages.push(page);
        }
        self.active_page = self.active_tab.min(self.pages.len().saturating_sub(1));
    }
}

pub fn path() -> PathBuf {
    kiln_common::paths::config_file("state.json")
}

pub struct LoadReport {
    pub state: Persist,
    pub warning: Option<String>,
    pub quarantined: Option<PathBuf>,
}

impl Persist {
    /// Saved Windows workspace and terminal folders without the `\\?\` prefix.
    fn simplify_paths(&mut self) {
        let plain = |text: &mut String| *text = kiln_common::paths::simplified(Path::new(text.as_str())).to_string_lossy().into_owned();
        for workspace in &mut self.workspaces {
            workspace.root = kiln_common::paths::simplified(&workspace.root).into_owned();
            for pane in workspace.pages.iter_mut().flat_map(|page| page.panes.iter_mut()) {
                if let Some(cwd) = &mut pane.cwd { plain(cwd); }
                if let Some(cwd) = pane.launch.as_mut().and_then(|spec| spec.cwd.as_mut()) { plain(cwd); }
            }
        }
    }
}

pub fn load_with_report() -> LoadReport { load_path(&path()) }

pub fn load() -> Persist { load_with_report().state }

fn load_path(path: &std::path::Path) -> LoadReport {
    let mut report = LoadReport { state: Persist::default(), warning: None, quarantined: None };
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Persist>(&bytes) {
            Ok(mut state) => {
                state.simplify_paths();
                report.state = state;
            }
            Err(error) => {
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
                let backup = path.with_file_name(format!("state.corrupt-{stamp}-{}.json", std::process::id()));
                // create_new never replaces a previous recovery file. Keep the source
                // until the backup is fully written, then remove only those exact bytes.
                let result = (|| -> std::io::Result<()> {
                    use std::io::Write;
                    let mut options = std::fs::OpenOptions::new();
                    options.write(true).create_new(true);
                    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; options.mode(0o600); }
                    let mut file = options.open(&backup)?;
                    file.write_all(&bytes)?; file.sync_all()?;
                    if std::fs::read(path)? != bytes { return Err(std::io::Error::other("state changed while preserving it")); }
                    std::fs::remove_file(path)?;
                    Ok(())
                })();
                match result {
                    Ok(()) => { report.warning = Some(kiln_common::trf!("작업 상태 파일을 읽지 못했습니다. 원본을 {}에 보관했습니다. {error}", backup.display())); report.quarantined = Some(backup); }
                    Err(e) => report.warning = Some(kiln_common::trf!("작업 상태를 읽지 못했고 원본 보관에도 실패했습니다. 기존 파일을 덮어쓰지 않습니다. {error}; {e}")),
                }
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
        Err(error) => report.warning = Some(kiln_common::trf!("작업 상태를 읽지 못했습니다. 기존 파일은 유지됩니다. {error}")),
    }
    if report.state.workspaces.is_empty() { report.state.sidebar_open = true; }
    report
}

/// Saves snapshots on a background thread. Only the newest unsaved snapshot is kept;
/// every result carries the sequence number returned for its snapshot. Dropping the
/// writer waits until a queued snapshot has been written.
pub struct StateWriter {
    shared: std::sync::Arc<(std::sync::Mutex<WriterSlot>, std::sync::Condvar)>,
    worker: Option<std::thread::JoinHandle<()>>,
    results: std::sync::mpsc::Receiver<(u64, Persist, Result<(), String>)>,
    path: PathBuf,
    sequence: u64,
}
#[derive(Default)]
struct WriterSlot {
    pending: Option<(u64, Persist)>,
    busy: bool,
    closed: bool,
}
impl StateWriter {
    pub fn new(path: PathBuf) -> Self {
        let shared = std::sync::Arc::new((std::sync::Mutex::new(WriterSlot::default()), std::sync::Condvar::new()));
        let (tx, results) = std::sync::mpsc::channel();
        let (worker, target) = (shared.clone(), path.clone());
        let worker = std::thread::Builder::new().name("kiln-state-writer".into()).spawn(move || loop {
            let (sequence, snapshot) = {
                let (slot, ready) = &*worker;
                let mut slot = slot.lock().unwrap();
                while slot.pending.is_none() && !slot.closed { slot = ready.wait(slot).unwrap(); }
                let Some(next) = slot.pending.take() else { return };
                slot.busy = true;
                next
            };
            let result = save_path(&target, &snapshot);
            let (slot, ready) = &*worker;
            slot.lock().unwrap().busy = false;
            ready.notify_all();
            if tx.send((sequence, snapshot, result)).is_err() { return; }
        }).expect("state writer thread");
        Self { shared, worker: Some(worker), results, path, sequence: 0 }
    }
    /// Queues `snapshot`, replacing any snapshot not yet being written.
    pub fn submit(&mut self, snapshot: Persist) -> u64 {
        self.sequence += 1;
        let (slot, ready) = &*self.shared;
        slot.lock().unwrap().pending = Some((self.sequence, snapshot));
        ready.notify_all();
        self.sequence
    }
    /// Writes `snapshot` on the calling thread after any in-progress background write,
    /// discarding queued snapshots.
    pub fn save_now(&mut self, snapshot: &Persist) -> (u64, Result<(), String>) {
        self.sequence += 1;
        let (slot, ready) = &*self.shared;
        let mut slot = slot.lock().unwrap();
        slot.pending = None;
        while slot.busy { slot = ready.wait(slot).unwrap(); }
        (self.sequence, save_path(&self.path, snapshot))
    }
    /// Results of completed background writes, oldest first.
    pub fn completed(&self) -> Vec<(u64, Persist, Result<(), String>)> {
        self.results.try_iter().collect()
    }
}
impl Drop for StateWriter {
    fn drop(&mut self) {
        let (slot, ready) = &*self.shared;
        slot.lock().unwrap().closed = true;
        ready.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn save_path(path: &std::path::Path, p: &Persist) -> Result<(), String> {
    match std::fs::read(path) {
        Ok(bytes) => { serde_json::from_slice::<Persist>(&bytes).map_err(|e| kiln_common::trf!("손상된 기존 상태 파일을 덮어쓰지 않았습니다: {e}"))?; }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
        Err(e) => return Err(kiln_common::trf!("기존 상태 파일을 확인하지 못했습니다: {e}")),
    }
    let parent = path.parent().ok_or(kiln_common::i18n::tr("상태 파일 경로가 올바르지 않습니다"))?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let temp = path.with_extension(format!("{}-{stamp}.tmp", std::process::id()));
    let result = (|| -> Result<(), String> {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; options.mode(0o600); }
        let bytes = serde_json::to_vec_pretty(p).map_err(|e| e.to_string())?;
        let mut file = options.open(&temp).map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        std::fs::rename(&temp, path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        std::fs::File::open(parent).and_then(|dir| dir.sync_all()).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() { let _ = std::fs::remove_file(&temp); }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn saved_verbatim_windows_folders_load_in_their_plain_form() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(&path, serde_json::json!({
            "workspaces": [{"name": "kiln", "root": r"\\?\C:\kiln", "pages": [{"root": {"Leaf": 1}, "focused": 1,
                "panes": [{"id": 1, "session": null, "cwd": r"\\?\C:\kiln\src"}], "title": null}]}],
        }).to_string()).unwrap();
        let state = load_path(&path).state;
        assert_eq!(state.workspaces[0].root, std::path::PathBuf::from(r"C:\kiln"));
        assert_eq!(state.workspaces[0].pages[0].panes[0].cwd.as_deref(), Some(r"C:\kiln\src"));
    }


    #[test]
    fn state_writer_keeps_the_newest_snapshot_and_forced_saves_win() {
        let dir = tempfile::tempdir().unwrap(); let path = dir.path().join("state.json");
        let mut writer = StateWriter::new(path.clone());
        let snapshot = |active| Persist { active, ..Persist::default() };
        let mut latest = 0;
        for active in 1..=5 { latest = writer.submit(snapshot(active)); }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut results = Vec::new();
        while !results.iter().any(|(sequence, _, _): &(u64, Persist, Result<(), String>)| *sequence == latest) {
            assert!(std::time::Instant::now() < deadline, "the newest snapshot is written");
            results.extend(writer.completed());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(results.iter().all(|(_, _, result)| result.is_ok()));
        assert!(results.windows(2).all(|w| w[0].0 < w[1].0), "results arrive in submission order");
        assert_eq!(load_path(&path).state.active, 5);
        writer.submit(snapshot(6));
        let (forced, result) = writer.save_now(&snapshot(7));
        result.unwrap();
        assert!(forced > latest);
        assert_eq!(load_path(&path).state.active, 7, "the forced snapshot replaces the queued one");
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(writer.completed().iter().all(|(sequence, _, _)| *sequence < forced));
        assert_eq!(load_path(&path).state.active, 7);
    }

    #[test]
    fn corrupt_state_is_preserved_and_new_state_can_be_saved() {
        let dir = tempfile::tempdir().unwrap(); let path = dir.path().join("state.json");
        let original = b"{broken with original draft text";
        std::fs::write(&path, original).unwrap();
        assert!(save_path(&path, &Persist::default()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let report = load_path(&path);
        assert!(report.warning.is_some());
        assert_eq!(std::fs::read(report.quarantined.unwrap()).unwrap(), original);
        save_path(&path, &Persist::default()).unwrap();
        assert!(load_path(&path).warning.is_none());
    }

    #[test]
    fn state_save_failures_are_returned_and_retry_succeeds() {
        let dir = tempfile::tempdir().unwrap(); let blocker = dir.path().join("parent");
        std::fs::write(&blocker, "not a directory").unwrap();
        let path = blocker.join("state.json");
        assert!(save_path(&path, &Persist::default()).is_err());
        std::fs::remove_file(&blocker).unwrap();
        save_path(&path, &Persist::default()).unwrap();
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600); }
    }

    #[test]
    fn legacy_layout_defaults_and_manual_focus_preference_round_trip() {
        let old=r#"{"root":{"Leaf":7},"focused":7,"panes":[{"id":7,"session":10,"cwd":"/tmp"}],"title":"Build"}"#;
        let mut page:PageP=serde_json::from_str(old).unwrap();
        assert!(!page.manual_split);assert_eq!(page.zoomed,None);
        page.manual_split=true;page.zoomed=Some(7);
        let restored:PageP=serde_json::from_slice(&serde_json::to_vec(&page).unwrap()).unwrap();
        assert!(restored.manual_split);assert_eq!(restored.zoomed,Some(7));assert_eq!(restored.panes[0].session,Some(10));
    }

    #[test]
    fn editor_language_override_is_optional_for_legacy_state() {
        let old: ToolP = serde_json::from_str(r#"{"Editor":{"path":"/tmp/query.txt"}}"#).unwrap();
        assert!(matches!(old, ToolP::Editor { language_override: None, .. }));
        let selected = ToolP::Editor { path: "/tmp/query.txt".into(), language_override: Some("SQL".into()) };
        let restored: ToolP = serde_json::from_str(&serde_json::to_string(&selected).unwrap()).unwrap();
        assert!(restored == selected);
    }

    #[test]
    fn old_tab_format_migrates_to_pages() {
        let json = r#"{"workspaces":[{"name":"w","root":"/tmp","tabs":[
            {"Terminal":{"root":{"Leaf":3},"focused":3,"panes":[{"id":3,"session":7,"cwd":"/tmp"}],"title":null}},
            {"Editor":{"path":"/tmp/a.rs"}}
        ],"active_tab":1,"tool":"git","tool_open":true}],"active":0}"#;
        let mut p: Persist = serde_json::from_str(json).unwrap();
        let mut next = 100;
        p.workspaces[0].migrate(&mut next);
        let w = &p.workspaces[0];
        assert_eq!(w.pages.len(), 2);
        assert_eq!(w.active_page, 1);
        assert_eq!(w.pages[0].panes[0].session, Some(7));
        assert!(matches!(w.pages[1].panes[0].tool, Some(ToolP::Editor { .. })));
        let out = serde_json::to_string(&p).unwrap();
        assert!(!out.contains("\"tabs\""));
    }
}
