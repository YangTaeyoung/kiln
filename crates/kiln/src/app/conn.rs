//! GUI 쪽 데몬 연결: 재연결, 자동 데몬 업그레이드, 세션 화면 캐시.

use kiln_daemon::client::Client;
mod repaint;
mod upgrade;
use kiln_proto::*;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 세션 상태(정보·텔레메트리·건강) 메시지는 이 간격 안에서 모아 다시 그린다.
const STATUS_REPAINT_DELAY: Duration = Duration::from_millis(100);
/// 이 시간 넘게 그려지지 않은 세션은 화면 프레임 수신을 멈춘다.
const HIDDEN_DETACH_AFTER: Duration = Duration::from_secs(2);

/// 클라이언트가 보관하는 세션 화면.
#[derive(Default)]
pub struct Screen {
    pub cols: u16,
    pub rows: u16,
    pub lines: Vec<Line>,
    pub cursor: Option<Cursor>,
    pub mode: u32,
    pub display_offset: u32,
    pub history: u32,
    /// 프레임을 받을 때마다 증가한다.
    pub version: u64,
    pub row_versions: Vec<u64>,
    pub images: Vec<ImagePlacement>,
}

impl Screen {
    pub fn apply(&mut self, f: Frame) {
        self.version += 1;
        if f.full || f.rows != self.rows || f.cols != self.cols {
            self.lines = vec![Line::default(); f.rows as usize];
            self.row_versions = vec![self.version; f.rows as usize];
        }
        self.cols = f.cols;
        self.rows = f.rows;
        for (r, l) in f.lines {
            if let Some(slot) = self.lines.get_mut(r as usize) {
                *slot = l;
                self.row_versions[r as usize] = self.version;
            }
        }
        self.cursor = f.cursor;
        self.mode = f.mode;
        self.display_offset = f.display_offset;
        self.history = f.history;
        self.images = f.images;
    }
}

#[derive(Debug, Clone)]
pub enum ConnEvent {
    Activity { session: SessionId, activity: AgentActivity },
    Notification { session: SessionId, title: String, body: String },
    Exited { session: SessionId, code: Option<i32> },
    Created { req: u32, session: SessionId },
    Error { req: u32, message: String },
    /// Ends the old client's request IDs, even if this pump also reconnects.
    Disconnected,
    Connected,
    Upgrading,
    SearchResult { found: bool },
    /// `read_text` 요청에 대한 세션 화면 텍스트.
    SessionText { session: SessionId, text: String },
    Scrollback { session: SessionId, owner: super::state::TerminalOwner, text: String },
}

pub enum State {
    Disconnected { since: Instant, last_error: String },
    Connected,
}

pub struct Conn {
    pub input_times: std::cell::RefCell<HashMap<SessionId, std::time::SystemTime>>,
    pub observed_since: std::time::SystemTime,
    client: Option<Client>,
    pub state: State,
    pub screens: HashMap<SessionId, Screen>,
    pub infos: HashMap<SessionId, SessionInfo>,
    pub telemetry: HashMap<SessionId, SessionTelemetry>,
    pub shell_completions: HashMap<SessionId, ShellCompletion>,
    pub terminal_health: HashMap<SessionId, TerminalHealth>,
    observed_agents: HashMap<SessionId, kiln_accounts::Tool>,
    pub command_outputs: HashMap<(SessionId, u64), (String, bool)>,
    /// 붙어 있는 세션과 요청한 크기.
    attached: HashMap<SessionId, (u16, u16)>,
    /// 붙어 있는 세션이 마지막으로 그려진 `pump` 회차와 시각.
    drawn: HashMap<SessionId, (u64, Instant)>,
    pumps: u64,
    /// Largest terminal grid drawn in the latest `pump` pass, and that pass.
    grid: Option<((u16, u16), u64)>,
    /// Explicitly closed sessions stay hidden from late PTY exit/update events.
    closing_sessions: std::collections::HashSet<SessionId>,
    pub events: Vec<ConnEvent>,
    ctx: egui::Context,
    socket: String,
    exe: std::path::PathBuf,
    last_attempt: Option<Instant>,
    pub daemon_pid: u32,
    pub daemon_build: String,
    upgrades: upgrade::Attempts,
    target_build: String,
    repaint: Arc<repaint::Repaint>,
    pub sessions_listed: bool,
    /// (세션, 이미지 id) → 텍스처.
    pub textures: HashMap<(SessionId, u32), egui::TextureHandle>,
    /// 응답이 오면 클립보드로 복사할 ReadRange 요청.
    pending_copy: std::collections::HashSet<u32>,
    pending_text: HashMap<u32, SessionId>,
    pending_scrollback: HashMap<u32, (SessionId, super::state::TerminalOwner)>,
    cell_px: (u16, u16),
    terminal_palette: TerminalPalette,
    terminal_focus_candidate: Option<(SessionId, egui::ViewportId, egui::Id)>,
    reported_terminal_focus: Option<SessionId>,
    last_health_poll: Option<Instant>,
}

impl Conn {
    pub fn new(ctx: egui::Context) -> Self {
        let exe = daemon_exe();
        let target_build = kiln_daemon::exe_build_id(&exe);
        let mut c = Conn {
            input_times: Default::default(),
            observed_since: std::time::SystemTime::now(),
            client: None,
            state: State::Disconnected { since: Instant::now(), last_error: String::new() },
            screens: HashMap::new(),
            infos: HashMap::new(),
            telemetry: HashMap::new(),
            shell_completions: HashMap::new(),
            terminal_health: HashMap::new(),
            observed_agents: HashMap::new(),
            command_outputs: HashMap::new(),
            attached: HashMap::new(),
            drawn: HashMap::new(),
            pumps: 0,
            grid: None,
            closing_sessions: Default::default(),
            events: Vec::new(),
            ctx,
            socket: socket_name(),
            exe,
            last_attempt: None,
            daemon_pid: 0,
            daemon_build: String::new(),
            upgrades: Default::default(),
            target_build,
            repaint: Arc::default(),
            sessions_listed: false,
            textures: HashMap::new(),
            pending_copy: Default::default(),
            pending_text: HashMap::new(),
            pending_scrollback: HashMap::new(),
            cell_px: (0, 0),
            terminal_palette: palette_for_theme(&kiln_common::Theme::current()),
            terminal_focus_candidate: None,
            reported_terminal_focus: None,
            last_health_poll: None,
        };
        c.try_connect();
        c
    }

    /// 데몬 없이 화면 캐시만 쓰는 연결(렌더링 벤치마크·테스트용).
    #[doc(hidden)]
    pub fn offline(ctx: egui::Context) -> Self {
        Conn {
            input_times: Default::default(),
            observed_since: std::time::SystemTime::now(),
            client: None,
            state: State::Disconnected { since: Instant::now(), last_error: String::new() },
            screens: HashMap::new(),
            infos: HashMap::new(),
            telemetry: HashMap::new(),
            shell_completions: HashMap::new(),
            terminal_health: HashMap::new(),
            observed_agents: HashMap::new(),
            command_outputs: HashMap::new(),
            attached: HashMap::new(),
            drawn: HashMap::new(),
            pumps: 0,
            grid: None,
            closing_sessions: Default::default(),
            events: Vec::new(),
            ctx,
            socket: String::new(),
            exe: Default::default(),
            last_attempt: Some(Instant::now() + Duration::from_secs(3600)),
            daemon_pid: 0,
            daemon_build: String::new(),
            upgrades: Default::default(),
            target_build: String::new(),
            repaint: Arc::default(),
            sessions_listed: false,
            textures: HashMap::new(),
            pending_copy: Default::default(),
            pending_text: HashMap::new(),
            pending_scrollback: HashMap::new(),
            cell_px: (0, 0),
            terminal_palette: palette_for_theme(&kiln_common::Theme::current()),
            terminal_focus_candidate: None,
            reported_terminal_focus: None,
            last_health_poll: None,
        }
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.state, State::Connected)
    }

    fn try_connect(&mut self) {
        self.last_attempt = Some(Instant::now());
        let ctx = self.ctx.clone();
        // 화면·연결 변화는 즉시, 세션 상태 갱신은 짧게 모아서 다시 그린다.
        let repaint = self.repaint.clone();
        let notify: kiln_daemon::client::Notify = Arc::new(move |kind| repaint.notify(kind, &ctx));
        match Client::connect_or_spawn(&self.socket, &self.exe, Some(notify)) {
            Ok(c) => {
                self.shell_completions.clear();
                if self.daemon_pid != 0 && self.daemon_pid != c.server_pid { self.closing_sessions.clear(); }
                self.daemon_pid = c.server_pid;
                self.daemon_build = c.server_build.clone();
                // Same-socket ordering installs the palette before any Create can
                // start a child that immediately asks for its default colors.
                self.terminal_palette = palette_for_theme(&kiln_common::Theme::current());
                c.send(ClientMsg::SetPalette { palette: self.terminal_palette.clone() });
                c.send(ClientMsg::ListSessions { req: c.next_req() });
                if self.cell_px != (0, 0) {
                    c.send(ClientMsg::CellSize { width: self.cell_px.0, height: self.cell_px.1 });
                }
                // 재연결 후 이미지를 다시 받는다.
                self.textures.clear();
                // Command ids are local to the daemon lifetime, never reuse stale output after reconnect.
                self.command_outputs.clear();
                self.last_health_poll = None;
                // Wait for the replacement daemon's inventory before attaching
                // or sending input to numerical session IDs from the old list.
                self.client = Some(c);
                self.state = State::Connected;
                self.events.push(ConnEvent::Connected);
                self.request_upgrade(false);
            }
            Err(e) => {
                self.state = State::Disconnected { since: Instant::now(), last_error: e.to_string() };
            }
        }
    }

    /// 매 프레임 호출: 서버 메시지를 처리하고 끊겼으면 재연결한다.
    pub fn pump(&mut self) {
        self.repaint.frame();
        self.pumps += 1;
        if self.is_connected() {
            self.detach_hidden();
        }
        self.sync_palette();
        let mut disconnected = false;
        let mut msgs = Vec::new();
        if let Some(c) = &self.client {
            let started=Instant::now();
            while msgs.len()<256 && started.elapsed()<Duration::from_millis(2) {
                match c.rx.try_recv() {
                    Ok(m) => msgs.push(m),
                    Err(crossbeam_channel::TryRecvError::Empty) => break,
                    Err(crossbeam_channel::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if !c.rx.is_empty() {self.ctx.request_repaint();}
        }
        for m in msgs {
            self.handle(m);
        }
        if let Some(client) = &self.client {
            if self.last_health_poll.is_none_or(|t|t.elapsed()>=Duration::from_secs(2)) {
                for (&session, info) in &self.infos {
                    if info.exited.is_none() {client.send(ClientMsg::TerminalHealth {req:client.next_req(),session});}
                }
                self.last_health_poll=Some(Instant::now());
            }
            self.ctx.request_repaint_after(Duration::from_secs(1));
        }
        if disconnected {self.connection_lost();}
        if let Some(req) = self.upgrades.expire(Instant::now()) {
            self.events.push(ConnEvent::Error { req, message:kiln_common::i18n::tr("데몬 교체를 완료하지 못했습니다. 설정에서 다시 시도하세요.").to_owned() });
        }
        if self.client.is_none() {
            let due = self.last_attempt.is_none_or(|t| t.elapsed() > Duration::from_millis(150));
            if due {
                self.try_connect();
            }
            self.ctx.request_repaint_after(Duration::from_millis(200));
        }
    }

    fn connection_lost(&mut self){
        self.client=None;
        self.upgrades.disconnected();
        self.pending_copy.clear();
        self.pending_text.clear();
        self.pending_scrollback.clear();
        self.sessions_listed = false;
        self.attached.clear();
        self.drawn.clear();
        self.reported_terminal_focus=None;
        self.shell_completions.clear();
        self.state=State::Disconnected{since:Instant::now(),last_error:"connection lost".into()};
        self.events.push(ConnEvent::Disconnected);
    }

    fn handle(&mut self, m: ServerMsg) {
        match m {
            ServerMsg::Frame(f) => {
                if self.closing_sessions.contains(&f.session) { return; }
                self.screens.entry(f.session).or_default().apply(f);
            }
            ServerMsg::Sessions { sessions, .. } => {
                let live: std::collections::HashSet<_> = sessions.iter().map(|s|s.id).collect();
                for info in sessions.into_iter().filter(|s|!self.closing_sessions.contains(&s.id)).collect::<Vec<_>>() { self.update_info(info); }
                self.infos.retain(|id,_|live.contains(id));
                self.shell_completions.retain(|id,_|self.infos.contains_key(id));
                self.observed_agents.retain(|id,_|self.infos.contains_key(id));
                self.terminal_health.retain(|id,_|self.infos.contains_key(id));
                self.telemetry.retain(|id,_|self.infos.contains_key(id));
                self.screens.retain(|id,_|live.contains(id));
                self.sessions_listed = true;
                if let Some(client) = &self.client {
                    for &session in &self.closing_sessions {
                        if live.contains(&session) { client.send(ClientMsg::Kill { session }); }
                    }
                }
            }
            ServerMsg::SessionUpdated(i) => {
                if self.closing_sessions.contains(&i.id) { return; }
                self.update_info(i);
            }
            ServerMsg::SessionExited { session, code } => {
                if self.closing_sessions.contains(&session) { return; }
                self.shell_completions.remove(&session);
                self.observed_agents.remove(&session);
                self.terminal_health.remove(&session);
                if let Some(i) = self.infos.get_mut(&session) {
                    i.exited = Some(code.unwrap_or(-1));
                }
                if code.is_none() {
                    self.closing_sessions.insert(session);
                    self.infos.remove(&session);
                }
                self.events.push(ConnEvent::Exited { session, code });
            }
            ServerMsg::Notification { session, title, body } => {
                if !self.closing_sessions.contains(&session) { self.events.push(ConnEvent::Notification { session, title, body }); }
            }
            ServerMsg::Clipboard { text, .. } => {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    let _ = cb.set_text(text);
                }
            }
            ServerMsg::Created { req, session } => self.events.push(ConnEvent::Created { req, session }),
            ServerMsg::Error { req, message } => {
                if self.upgrades.error(req).is_none_or(|first| first) {
                    self.events.push(ConnEvent::Error { req, message: kiln_common::i18n::tr(&message).to_owned() });
                }
            }
            ServerMsg::Upgrading => {
                if self.upgrades.acknowledge() { self.events.push(ConnEvent::Upgrading); }
            }
            ServerMsg::SearchResult { found, .. } => self.events.push(ConnEvent::SearchResult { found }),
            ServerMsg::Text { req, text } => {
                if self.pending_copy.remove(&req) {
                    self.ctx.copy_text(text);
                } else if let Some(session) = self.pending_text.remove(&req) {
                    self.events.push(ConnEvent::SessionText { session, text });
                }
            }
            ServerMsg::Scrollback { req, text } => {
                if let (Some((session, owner)), Some(text)) = (self.pending_scrollback.remove(&req), text) {
                    self.events.push(ConnEvent::Scrollback { session, owner, text });
                }
            }
            ServerMsg::ShellCompletion {session,request}=>{if !self.is_connected()||self.closing_sessions.contains(&session)||!self.is_alive(session){return;}if let Some(r)=request{self.shell_completions.insert(session,r);}else{self.shell_completions.remove(&session);}},
            ServerMsg::SessionTelemetry { session, telemetry } => {
                if self.closing_sessions.contains(&session) { return; }
                let old = self.telemetry.get(&session).map(|s|s.activity).unwrap_or_default();
                if old != telemetry.activity { self.events.push(ConnEvent::Activity {session,activity:telemetry.activity}); }
                self.command_outputs.retain(|(sid,id),_| *sid != session || telemetry.commands.iter().any(|c| c.id == *id && c.output_available));
                self.telemetry.insert(session, telemetry);
            },
            ServerMsg::CommandOutput { session, command, text, truncated, .. } => {
                if self.command_outputs.len() >= 40 { self.command_outputs.clear(); }
                self.command_outputs.insert((session, command), (text, truncated));
            },
            ServerMsg::Image { session, id, width, height, rgba } => {
                if rgba.len() == (width * height * 4) as usize {
                    let img = egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
                    let tex = self.ctx.load_texture(format!("kiln-img-{session}-{id}"), img, egui::TextureOptions::LINEAR);
                    self.textures.insert((session, id), tex);
                }
            }
            ServerMsg::TerminalHealth { session, health, .. } => {
                if !self.closing_sessions.contains(&session) && self.is_alive(session) {self.terminal_health.insert(session,health);}
            }
            ServerMsg::Hello { .. } | ServerMsg::Pong { .. } | ServerMsg::InputState {..} | ServerMsg::InputAccepted {..} => {}
        }
    }

    fn update_info(&mut self, mut info: SessionInfo) {
        if self.infos.get(&info.id).is_some_and(|previous| {
            previous.pid != info.pid || previous.created_unix != info.created_unix
        }) {
            self.screens.remove(&info.id);
            self.telemetry.remove(&info.id);
        }
        // A snapshot captured before exit can be queued after the exit event.
        // Preserve completion only for the same process, allowing a new owner.
        if info.exited.is_none()
            && let Some(previous)=self.infos.get(&info.id)
            && previous.pid==info.pid && previous.created_unix==info.created_unix {
                info.exited=previous.exited;
        }
        // A completion capability belongs to one live shell process. The OSC
        // reader can deliver a fresh request before the periodic foreground
        // monitor reports a return to Zsh, so only invalidate the outgoing edge.
        let left_shell_or_replaced = self.infos.get(&info.id).is_some_and(|previous| {
            previous.pid != info.pid || previous.created_unix != info.created_unix
                || (matches!(previous.fg_process.as_deref(), Some("zsh" | "-zsh"))
                    && !matches!(info.fg_process.as_deref(), Some("zsh" | "-zsh")))
        });
        if info.exited.is_some() || left_shell_or_replaced {
            self.shell_completions.remove(&info.id);
        }
        if info.exited.is_some() {self.terminal_health.remove(&info.id);}
        let agent = if info.exited.is_some() { None } else {
            super::ui::session_agent(&info).or_else(|| {
                let previous = self.infos.get(&info.id)?;
                // Wrapped agents can keep the same shell foreground name. Only
                // retain identity when an observed spinner becomes the SAME idle
                // title, not across arbitrary commands or shell-title changes.
                (previous.pid == info.pid && previous.created_unix == info.created_unix
                    && previous.fg_process == info.fg_process
                    && !super::ui::stable_terminal_title(&info.title).is_empty()
                    && super::ui::stable_terminal_title(&previous.title) == super::ui::stable_terminal_title(&info.title))
                    .then(|| self.observed_agents.get(&info.id).copied()).flatten()
            })
        };
        if let Some(agent) = agent { self.observed_agents.insert(info.id, agent); }
        else { self.observed_agents.remove(&info.id); }
        self.infos.insert(info.id, info);
    }

    pub(super) fn session_agent(&self, session: SessionId) -> Option<kiln_accounts::Tool> {
        let info = self.infos.get(&session)?;
        if info.exited.is_some() { return None; }
        super::ui::session_agent(info).or_else(|| self.observed_agents.get(&session).copied())
    }

    pub fn socket(&self) -> &str { &self.socket }

    pub fn send(&self, m: ClientMsg) {
        if let Some(c) = &self.client {
            c.send(m);
        }
    }

    /// Explicit retry shares the automatic request's tracking, including errors.
    pub fn upgrade_daemon(&mut self) -> bool { self.request_upgrade(true) }

    fn request_upgrade(&mut self, manual: bool) -> bool {
        let Some(client) = &self.client else { return false; };
        if !client.can_upgrade || (!manual && std::env::var_os("KILN_NO_AUTO_UPGRADE").is_some()) {
            return false;
        }
        if !self.upgrades.request(client.server_pid, &client.server_build, &self.target_build, manual) {
            return false;
        }
        let req = client.next_req();
        self.upgrades.sent(req, Instant::now());
        client.send(ClientMsg::Upgrade { req, exe:self.exe.to_string_lossy().into_owned() });
        true
    }

    pub fn recover_terminal(&mut self, session: SessionId) {
        if self.closing_sessions.contains(&session) || !self.is_alive(session) {return;}
        self.terminal_health.insert(session,TerminalHealth {state:TerminalState::Recovering,attempts:0});
        self.send(ClientMsg::RecoverTerminal {session});
    }

    /// Share the actual displayed terminal colors, including after reconnection.
    pub fn sync_palette(&mut self) {
        let palette = palette_for_theme(&kiln_common::Theme::current());
        if palette != self.terminal_palette {
            self.terminal_palette = palette.clone();
            self.send(ClientMsg::SetPalette { palette });
        }
    }

    pub fn create(&mut self, spec: SpawnSpec) -> Option<u32> {
        self.create_with_scrollback(spec, "")
    }

    pub fn create_with_scrollback(&mut self, spec: SpawnSpec, scrollback: &str) -> Option<u32> {
        self.sync_palette();
        let c = self.client.as_ref()?;
        let req = c.next_req();
        let message = if scrollback.is_empty() || scrollback.len() > MAX_SAVED_SCROLLBACK_BYTES {
            ClientMsg::Create { req, spec }
        } else {
            ClientMsg::CreateWithScrollback { req, spec, scrollback: scrollback.to_owned() }
        };
        c.send(message);
        Some(req)
    }

    pub fn attach(&mut self, sid: SessionId, cols: u16, rows: u16) {
        if self.client.is_some() && !self.sessions_listed { return; }
        self.drawn.insert(sid, (self.pumps, Instant::now()));
        let area = |(c, r): (u16, u16)| u32::from(c) * u32::from(r);
        if self.grid.is_none_or(|(grid, pass)| pass != self.pumps || area(grid) < area((cols, rows))) {
            self.grid = Some(((cols, rows), self.pumps));
        }
        if self.attached.get(&sid) != Some(&(cols, rows)) {
            let first = !self.attached.contains_key(&sid);
            self.attached.insert(sid, (cols, rows));
            if first {
                self.send(ClientMsg::Attach { session: sid, cols, rows });
            } else {
                self.send(ClientMsg::Resize { session: sid, cols, rows });
            }
        }
    }

    /// 최근에 그린 가장 큰 터미널의 열·행. 새 세션을 이 크기로 만든다.
    pub fn terminal_grid(&self) -> Option<(u16, u16)> {
        self.grid.map(|(grid, _)| grid)
    }

    /// 세션의 열·행. 붙어 있으면 마지막으로 보낸 값, 떨어져 있으면 마지막 화면의 값이다.
    pub(super) fn known_size(&self, sid: SessionId) -> Option<(u16, u16)> {
        self.attached.get(&sid).copied().or_else(|| self.screens.get(&sid).map(|screen| (screen.cols, screen.rows)))
    }

    /// 크기를 바꾸지 않고 화면을 계속 받는다(검사 화면처럼 터미널 캔버스 없이 표시할 때).
    pub fn keep_attached(&mut self, sid: SessionId) {
        if self.attached.contains_key(&sid) {
            self.drawn.insert(sid, (self.pumps, Instant::now()));
        }
    }

    /// 직전 회차에 그려지지 않고 `HIDDEN_DETACH_AFTER`가 지난 세션을 뗀다.
    /// 다시 그려지면 `attach`가 전체 화면을 새로 받는다.
    fn detach_hidden(&mut self) {
        let hidden: Vec<_> = self
            .attached
            .keys()
            .filter(|sid| {
                self.drawn.get(sid).is_none_or(|(pump, at)| {
                    pump.saturating_add(1) < self.pumps && at.elapsed() >= HIDDEN_DETACH_AFTER
                })
            })
            .copied()
            .collect();
        for sid in hidden {
            self.detach(sid);
        }
    }

    pub fn detach(&mut self, sid: SessionId) {
        self.drawn.remove(&sid);
        if self.attached.remove(&sid).is_some() {
            self.send(ClientMsg::Detach { session: sid });
        }
    }

    pub fn input(&self, sid: SessionId, data: Vec<u8>) {
        if self.client.is_some() && !self.sessions_listed { return; }
        if !data.is_empty() && self.terminal_health.get(&sid).is_none_or(|h|h.state==TerminalState::Healthy) {
            self.repaint.input();
            self.input_times.borrow_mut().insert(sid, std::time::SystemTime::now());
            self.send(ClientMsg::Input { session: sid, data });
        }
    }

    /// Only canvases actually owning keyboard focus may claim the frame.
    pub fn begin_terminal_focus_frame(&mut self) { self.terminal_focus_candidate = None; }

    pub fn note_terminal_focus(&mut self, session: SessionId, ctx: &egui::Context, widget: egui::Id) {
        self.terminal_focus_candidate = Some((session, ctx.viewport_id(), widget));
    }

    /// Current keyboard owner, independent of a CLI opting into focus reports.
    /// Missing child-window focus information is intentionally treated as unread.
    pub fn observed_terminal(&self, ctx:&egui::Context) -> Option<(SessionId,egui::ViewportId)> {
        let (session,viewport,widget)=self.terminal_focus_candidate?;
        let focused=if viewport==ctx.viewport_id() {
            ctx.input(|i|i.focused) && ctx.memory(|m|m.focused())==Some(widget) && !egui::Popup::is_any_open(ctx)
        } else {
            ctx.input(|i|i.raw.viewports.get(&viewport).and_then(|v|v.focused)==Some(true))
        };
        focused.then_some((session,viewport))
    }

    pub fn finish_terminal_focus_frame(&mut self, ctx: &egui::Context) {
        if !self.is_connected() { self.reported_terminal_focus = None; return; }
        let next = self.terminal_focus_candidate.filter(|(_, viewport, widget)| {
            // Root overlays can take focus after the terminal was drawn. An immediate
            // child viewport has already validated its own input and focus state.
            *viewport != ctx.viewport_id() || (ctx.input(|i| i.focused)
                && ctx.memory(|m| m.focused()) == Some(*widget) && !egui::Popup::is_any_open(ctx))
        }).map(|(session, _, _)| session);
        for (session, focused) in self.terminal_focus_changes(next) {
            self.report_focus(session, focused);
        }
    }

    /// 포커스 보고(CSI I/O)를 보낸다. 사용자 입력 시각으로는 기록하지 않는다.
    fn report_focus(&self, sid: SessionId, focused: bool) {
        if self.terminal_health.get(&sid).is_none_or(|h| h.state == TerminalState::Healthy) {
            self.send(ClientMsg::Input { session: sid, data: if focused { b"\x1b[I" } else { b"\x1b[O" }.to_vec() });
        }
    }

    fn terminal_focus_changes(&mut self, next: Option<SessionId>) -> Vec<(SessionId, bool)> {
        let enabled = |session| self.screens.get(&session).is_some_and(|screen| screen.mode & mode::FOCUS_EVENTS != 0);
        let next = next.filter(|session| enabled(*session));
        if next == self.reported_terminal_focus { return Vec::new(); }
        let mut events = Vec::with_capacity(2);
        if let Some(previous) = self.reported_terminal_focus.filter(|session| enabled(*session)) { events.push((previous, false)); }
        if let Some(session) = next { events.push((session, true)); }
        self.reported_terminal_focus = next;
        events
    }

    /// 그리드 구간 텍스트를 요청하고, 응답이 오면 클립보드에 복사한다.
    pub fn copy_range(&mut self, session: SessionId, start: (i32, u16), end: (i32, u16)) {
        let req = self.next_req();
        self.pending_copy.insert(req);
        self.send(ClientMsg::ReadRange { req, session, start, end });
    }

    pub fn read_command_output(&mut self, session: SessionId, command: u64) {
        let req = self.next_req();
        self.send(ClientMsg::ReadCommandOutput { req, session, command });
    }

    /// 세션의 보이는 화면 텍스트를 요청한다. 응답은 `ConnEvent::SessionText` 로 온다.
    pub fn read_text(&mut self, session: SessionId) {
        if self.client.is_none() {
            return;
        }
        let req = self.next_req();
        self.pending_text.insert(req, session);
        self.send(ClientMsg::ReadText { req, session, history: 0 });
    }

    pub fn read_scrollback(&mut self, session: SessionId) {
        let Some(client) = &self.client else { return };
        let Some(info) = self.infos.get(&session) else { return };
        if self.pending_scrollback.values().any(|(id, _)| *id == session) { return; }
        let req = client.next_req();
        self.pending_scrollback.insert(req, (session, info.into()));
        client.send(ClientMsg::ReadScrollback { req, session });
    }

    /// 셀 픽셀 크기가 바뀌면 데몬에 알린다(이미지 크기 계산용).
    pub fn set_cell_px(&mut self, w: u16, h: u16) {
        if self.cell_px != (w, h) {
            self.cell_px = (w, h);
            self.send(ClientMsg::CellSize { width: w, height: h });
        }
    }

    pub fn kill(&mut self, sid: SessionId) -> bool {
        self.shell_completions.remove(&sid);
        if !self.is_connected() { return false; }
        self.closing_sessions.insert(sid);
        self.detach(sid);
        self.send(ClientMsg::Kill { session: sid });
        self.screens.remove(&sid);
        self.infos.remove(&sid);
        self.observed_agents.remove(&sid);
        self.terminal_health.remove(&sid);
        self.textures.retain(|(s, _), _| *s != sid);
        true
    }

    pub fn is_alive(&self, sid: SessionId) -> bool {
        self.infos.get(&sid).is_some_and(|i| i.exited.is_none())
    }

    pub fn exists(&self, sid: SessionId) -> bool {
        self.infos.contains_key(&sid)
    }

    pub fn next_req(&self) -> u32 {
        self.client.as_ref().map(|c| c.next_req()).unwrap_or(0)
    }
}

/// 데몬과 보조 프로세스를 실행할 콘솔 `kiln` 파일. `KILN_EXE` 가 있으면 그 경로를 쓴다.
pub fn daemon_exe() -> std::path::PathBuf {
    std::env::var_os("KILN_EXE").map(std::path::PathBuf::from).unwrap_or_else(|| kiln_daemon::client::cli_executable(&std::env::current_exe().unwrap_or_default()))
}

#[cfg(test)]
mod terminal_focus_tests {
    use super::*;
    #[test]
    fn completed_sessions_ignore_late_recovery_and_manual_repair() {
        for finish in 0..3 {
            let mut conn=Conn::offline(egui::Context::default());
            let mut info=SessionInfo {id:7,..Default::default()};
            let live=info.clone();
            conn.handle(ServerMsg::SessionUpdated(info.clone()));
            conn.screens.insert(7,Screen {cols:80,rows:24,..Default::default()});
            conn.handle(ServerMsg::TerminalHealth {req:0,session:7,health:TerminalHealth {state:TerminalState::Recovering,attempts:1}});
            assert_eq!(conn.terminal_health[&7].state,TerminalState::Recovering);
            info.exited=Some(0);
            match finish {
                0=>conn.handle(ServerMsg::SessionExited {session:7,code:Some(0)}),
                1=>conn.handle(ServerMsg::SessionUpdated(info)),
                _=>conn.handle(ServerMsg::Sessions {req:1,sessions:vec![info]}),
            }
            assert!(!conn.terminal_health.contains_key(&7),"completion path {finish}");
            for state in [TerminalState::Recovering,TerminalState::Stalled] {
                conn.handle(ServerMsg::TerminalHealth {req:0,session:7,health:TerminalHealth {state,attempts:3}});
                assert!(!conn.terminal_health.contains_key(&7),"late {state:?} on completed session");
            }
            conn.recover_terminal(7);
            assert!(!conn.terminal_health.contains_key(&7));
            assert_eq!(conn.infos[&7].exited,Some(0));
            assert_eq!(conn.screens.len(),1,"completed screen must be retained");
            assert_eq!(conn.screens[&7].cols,80);
            for stale in [ServerMsg::SessionUpdated(live.clone()),ServerMsg::Sessions {req:2,sessions:vec![live]}] {
                conn.handle(stale);
                assert_eq!(conn.infos[&7].exited,Some(0),"stale live snapshot must not revive the same process");
                conn.handle(ServerMsg::TerminalHealth {req:0,session:7,health:TerminalHealth {state:TerminalState::Stalled,attempts:3}});
                conn.recover_terminal(7);
                assert!(!conn.terminal_health.contains_key(&7));
            }
            conn.handle(ServerMsg::SessionUpdated(SessionInfo {id:7,pid:12,created_unix:34,..Default::default()}));
            conn.recover_terminal(7);
            assert!(conn.is_alive(7),"a genuinely different process remains eligible for repair");
            assert_eq!(conn.terminal_health[&7].state,TerminalState::Recovering);
        }
        let mut conn=Conn::offline(egui::Context::default());
        conn.recover_terminal(99);
        conn.handle(ServerMsg::TerminalHealth {req:0,session:99,health:TerminalHealth {state:TerminalState::Stalled,attempts:3}});
        assert!(conn.terminal_health.is_empty(),"unknown session must not be resurrected");
    }
    #[test]
    fn foreground_identity_is_available_on_first_idle_snapshot_and_reconnect() {
        use kiln_accounts::Tool;
        for process in ["codex", "claude"] {
            let mut info = SessionInfo { id: 9, pid: 13, fg_process: Some(process.into()), title: "Plain task title".into(), ..Default::default() };
            for _ in 0..2 {
                let mut conn = Conn::offline(egui::Context::default());
                conn.handle(ServerMsg::Sessions { req: 1, sessions: vec![info.clone()] });
                assert_eq!(conn.session_agent(9), Some(if process == "codex" { Tool::Codex } else { Tool::Claude }));
                info.title = "Another idle task".into();
                conn.handle(ServerMsg::SessionUpdated(info.clone()));
                assert!(conn.session_agent(9).is_some());
                info.fg_process = Some("bash".into());
                info.title = "⠋ Stale agent title".into();
                conn.handle(ServerMsg::SessionUpdated(info.clone()));
                assert_eq!(conn.session_agent(9), None);
                info.fg_process = Some(process.into());
                info.title = "Plain task title".into();
            }
        }
    }

    #[test]
    fn wrapped_agent_identity_survives_idle_and_clears_on_real_changes() {
        use kiln_accounts::Tool;
        let mut conn=Conn::offline(egui::Context::default());
        let mut info=SessionInfo {id:7,pid:10,created_unix:20,fg_process:Some("zsh (kiro-cli-term)".into()),title:"⠋ Task | personal".into(),..Default::default()};
        conn.handle(ServerMsg::SessionUpdated(info.clone()));
        assert_eq!(conn.session_agent(7),Some(Tool::Codex));
        info.title="Task | personal".into();
        conn.handle(ServerMsg::Sessions{req:1,sessions:vec![info.clone()]});
        assert_eq!(conn.session_agent(7),Some(Tool::Codex));
        for title in ["[ ! ] Action Required | Task | personal","[ . ] Action Required | Task | personal"] {
            info.title=title.into();conn.handle(ServerMsg::SessionUpdated(info.clone()));
            assert_eq!(conn.session_agent(7),Some(Tool::Codex));
        }
        info.title="Task | personal".into();conn.handle(ServerMsg::SessionUpdated(info.clone()));
        assert_eq!(conn.session_agent(7),Some(Tool::Codex),"waiting returns to the same idle title");
        info.title="✳ Task | personal".into();conn.handle(ServerMsg::SessionUpdated(info.clone()));
        assert_eq!(conn.session_agent(7),Some(Tool::Claude));
        info.title="user@host:~/dev/personal".into();conn.handle(ServerMsg::SessionUpdated(info.clone()));
        assert_eq!(conn.session_agent(7),None);
        info.title="⠋ Task | personal".into();conn.handle(ServerMsg::SessionUpdated(info.clone()));
        info.title="Task | personal".into();info.fg_process=Some("vim".into());conn.handle(ServerMsg::SessionUpdated(info.clone()));
        assert_eq!(conn.session_agent(7),None);
        info.title="⠋ Task | personal".into();conn.handle(ServerMsg::SessionUpdated(info.clone()));
        info.title="Task | personal".into();info.pid=99;conn.handle(ServerMsg::SessionUpdated(info.clone()));
        assert_eq!(conn.session_agent(7),None);
        info.title="⠋ Task | personal".into();conn.handle(ServerMsg::SessionUpdated(info.clone()));
        conn.handle(ServerMsg::SessionExited{session:7,code:Some(0)});
        assert_eq!(conn.session_agent(7),None);
        conn.handle(ServerMsg::Sessions{req:2,sessions:vec![]});
        assert!(conn.observed_agents.is_empty());
        info.title="Fix Codex and Claude docs".into();info.exited=None;
        conn.handle(ServerMsg::SessionUpdated(info));assert_eq!(conn.session_agent(7),None);
    }

    #[test]
    fn observation_requires_current_focus_and_known_child_window_focus() {
        let ctx=egui::Context::default();
        let mut conn=Conn::offline(ctx.clone());
        let widget=egui::Id::new("terminal");
        let mut output=ctx.run_ui(egui::RawInput::default(),|ui| {
            let ctx=ui.ctx();
            ctx.memory_mut(|m|m.request_focus(widget));
            conn.note_terminal_focus(7,ctx,widget);
            // No screen or FOCUS_EVENTS mode is needed to observe a terminal.
            assert_eq!(conn.observed_terminal(ctx),Some((7,egui::ViewportId::ROOT)));
            ctx.memory_mut(|m|m.request_focus(egui::Id::new("search")));
            assert_eq!(conn.observed_terminal(ctx),None);
        });output.textures_delta.clear();
        let child=egui::ViewportId::from_hash_of("quick-terminal");
        conn.terminal_focus_candidate=Some((7,child,widget));
        for focused in [None,Some(false),Some(true)] {
            let mut input=egui::RawInput::default();
            input.viewports.entry(child).or_default().focused=focused;
            let mut output=ctx.run_ui(input,|ui| {
                let ctx=ui.ctx();
                assert_eq!(conn.observed_terminal(ctx),focused.filter(|v|*v).map(|_|(7,child)));
            });output.textures_delta.clear();
        }
        conn.begin_terminal_focus_frame();
        assert_eq!(conn.observed_terminal(&ctx),None);
    }

    #[test]
    fn explicit_close_ignores_late_exit_updates_and_list_snapshots() {
        let mut conn=Conn::offline(egui::Context::default());
        conn.state=State::Connected;
        let info=SessionInfo { id:42, ..Default::default() };
        conn.infos.insert(42,info.clone());
        conn.terminal_health.insert(42,TerminalHealth {state:TerminalState::Recovering,attempts:1});
        assert!(conn.kill(42));
        assert!(!conn.terminal_health.contains_key(&42));
        for message in [
            ServerMsg::SessionExited { session:42,code:None },
            ServerMsg::SessionUpdated(SessionInfo { exited:Some(1),..info.clone() }),
            ServerMsg::SessionExited { session:42,code:Some(1) },
            ServerMsg::Sessions { req:3,sessions:vec![info] },
            ServerMsg::Notification { session:42,title:"late".into(),body:String::new() },
            ServerMsg::TerminalHealth {req:0,session:42,health:TerminalHealth {state:TerminalState::Stalled,attempts:3}},
        ] { conn.handle(message); }
        assert!(!conn.exists(42));
        assert!(!conn.terminal_health.contains_key(&42));
        assert!(conn.events.is_empty(),"intentional close must not report a failure or notification");
    }

    #[test]
    fn disconnected_kill_preserves_local_session_and_error_preserves_request_id() {
        let mut conn=Conn::offline(egui::Context::default());
        conn.infos.insert(7,SessionInfo { id:7,..Default::default() });
        assert!(!conn.kill(7));assert!(conn.exists(7));
        conn.handle(ServerMsg::Error { req:19,message:"spawn failed".into() });
        assert!(matches!(conn.events.last(),Some(ConnEvent::Error { req:19,message }) if message=="spawn failed"));
    }

    #[test]
    fn external_kill_tombstones_the_session_before_late_watcher_updates() {
        let mut conn=Conn::offline(egui::Context::default());
        conn.infos.insert(9,SessionInfo { id:9,..Default::default() });
        conn.handle(ServerMsg::SessionExited { session:9,code:None });
        conn.handle(ServerMsg::SessionUpdated(SessionInfo { id:9,exited:Some(1),..Default::default() }));
        conn.handle(ServerMsg::SessionExited { session:9,code:Some(1) });
        assert!(!conn.exists(9));
        assert_eq!(conn.events.len(),1);
        assert!(matches!(conn.events[0],ConnEvent::Exited { session:9,code:None }));
    }
    #[test]
    fn focus_reports_follow_split_tab_and_search_transitions_without_duplicates() {
        let mut conn = Conn::offline(egui::Context::default());
        for id in [1, 2] { conn.screens.insert(id, Screen { mode: mode::FOCUS_EVENTS, ..Default::default() }); }
        assert_eq!(conn.terminal_focus_changes(Some(1)), vec![(1, true)]);
        assert!(conn.terminal_focus_changes(Some(1)).is_empty());
        assert_eq!(conn.terminal_focus_changes(Some(2)), vec![(1, false), (2, true)]);
        // Search, editor, hidden tab, or an unfocused application has no canvas claimant.
        assert_eq!(conn.terminal_focus_changes(None), vec![(2, false)]);
        assert!(conn.terminal_focus_changes(None).is_empty());
        conn.screens.get_mut(&1).unwrap().mode = 0;
        assert!(conn.terminal_focus_changes(Some(1)).is_empty());
        // An already-focused CLI can enable reporting later.
        conn.screens.get_mut(&1).unwrap().mode = mode::FOCUS_EVENTS;
        assert_eq!(conn.terminal_focus_changes(Some(1)), vec![(1, true)]);
    }
}

/// Keep OSC color replies identical to terminal::Palette, without an egui
/// dependency in the protocol or daemon. Explicit application RGB stays intact.
fn palette_for_theme(theme: &kiln_common::Theme) -> TerminalPalette {
    let rgb = |color: egui::Color32| [color.r(), color.g(), color.b()];
    TerminalPalette { fg: rgb(theme.text), bg: rgb(theme.bg), cursor: rgb(theme.accent), ansi: theme.ansi.map(rgb) }
}

#[cfg(test)]mod shell_completion_lifecycle_tests{
use super::*;
#[test]fn completion_cannot_survive_lost_connection_removed_session_or_close(){
let mut conn=Conn::offline(egui::Context::default());conn.state=State::Connected;conn.infos.insert(71,SessionInfo{id:71,..Default::default()});
let message=ServerMsg::ShellCompletion{session:71,request:Some(ShellCompletion{explicit:true,revision:1,buffer:"fixture only".into(),cursor:12,cwd:"/fixture".into(),request_file:String::new(),commands:vec![]})};
conn.handle(message.clone());assert!(conn.shell_completions.contains_key(&71));conn.connection_lost();assert!(conn.shell_completions.is_empty());conn.handle(message.clone());assert!(conn.shell_completions.is_empty(),"late disconnected messages cannot restore a private edit");
conn.state=State::Connected;conn.handle(message.clone());assert!(conn.shell_completions.contains_key(&71));conn.handle(ServerMsg::Sessions{req:1,sessions:vec![]});assert!(conn.shell_completions.is_empty());conn.handle(message.clone());assert!(conn.shell_completions.is_empty(),"absent sessions reject stale edits");
conn.infos.insert(71,SessionInfo{id:71,..Default::default()});conn.handle(message.clone());conn.handle(ServerMsg::SessionExited{session:71,code:Some(0)});conn.handle(message.clone());assert!(conn.shell_completions.is_empty(),"exited shells reject late edits");
conn.infos.insert(71,SessionInfo{id:71,..Default::default()});conn.handle(message.clone());assert!(conn.kill(71));conn.handle(message);assert!(conn.shell_completions.is_empty(),"explicit close must not be undone by late metadata");
}
}

#[cfg(test)]
mod completion_snapshot_transition_tests {
    use super::*;

    fn request() -> ServerMsg {
        ServerMsg::ShellCompletion {
            session: 71,
            request: Some(ShellCompletion {
                explicit: true, revision: 42, buffer: "git st".into(), cursor: 6,
                cwd: "/fixture".into(), request_file: String::new(), commands: vec![],
            }),
        }
    }
    fn update(conn: &mut Conn, info: SessionInfo, snapshot: bool) {
        conn.handle(if snapshot {
            ServerMsg::Sessions { req: 7, sessions: vec![info] }
        } else { ServerMsg::SessionUpdated(info) });
    }
    #[test]
    fn completion_follows_live_shell_identity_in_updates_and_snapshots() {
        for snapshot in [false, true] {
            let live = SessionInfo {
                id: 71, pid: 123, created_unix: 456, fg_process: Some("zsh".into()),
                ..Default::default()
            };
            let changes = [
                SessionInfo { exited: Some(0), ..live.clone() },
                SessionInfo { pid: 124, ..live.clone() },
                SessionInfo { created_unix: 457, ..live.clone() },
                SessionInfo { fg_process: Some("vim".into()), ..live.clone() },
                SessionInfo { fg_process: None, ..live.clone() },
            ];
            for changed in changes {
                let mut conn = Conn::offline(egui::Context::default());
                conn.state = State::Connected;
                update(&mut conn, live.clone(), snapshot);
                conn.handle(request());
                assert!(conn.shell_completions.contains_key(&71));
                update(&mut conn, changed.clone(), snapshot);
                assert!(conn.shell_completions.is_empty(), "snapshot={snapshot}, info={changed:?}");
                // No intervening terminal paint: returning to Zsh must not revive
                // the old private buffer, including stale live snapshots after exit.
                update(&mut conn, live.clone(), snapshot);
                assert!(conn.shell_completions.is_empty());
            }
            let mut conn = Conn::offline(egui::Context::default());
            conn.state = State::Connected;
            update(&mut conn, live.clone(), snapshot);
            conn.handle(request());
            update(&mut conn, SessionInfo { title: "new title".into(), cwd: Some("/other".into()), ..live.clone() }, snapshot);
            assert!(conn.shell_completions.contains_key(&71), "ordinary metadata must preserve the current request");
            for previous in [None, Some("vim".into())] {
                update(&mut conn, SessionInfo { fg_process: previous, ..live.clone() }, snapshot);
                conn.handle(request()); // OSC reader sees live Zsh before the monitor.
                update(&mut conn, live.clone(), snapshot);
                assert_eq!(conn.shell_completions.get(&71).unwrap().revision, 42,
                    "a delayed return-to-Zsh status must not discard a fresh request");
            }
        }
    }
}

#[cfg(test)]
mod hidden_session_tests {
    use super::*;
    #[test]
    fn terminal_grid_is_the_largest_size_drawn_in_the_latest_pass() {
        let mut conn = Conn::offline(egui::Context::default());
        assert_eq!(conn.terminal_grid(), None);
        conn.pumps = 1;
        conn.attach(1, 90, 20);
        conn.attach(2, 180, 50);
        conn.attach(3, 60, 40);
        assert_eq!(conn.terminal_grid(), Some((180, 50)));
        conn.pumps = 2;
        conn.attach(1, 120, 30);
        assert_eq!(conn.terminal_grid(), Some((120, 30)), "a new pass replaces the previous layout");
    }
    #[test]
    fn focus_reports_are_not_recorded_as_user_input() {
        let conn = Conn::offline(egui::Context::default());
        conn.report_focus(1, false);
        conn.report_focus(1, true);
        assert!(conn.input_times.borrow().is_empty());
        conn.input(1, b"x".to_vec());
        assert!(conn.input_times.borrow().contains_key(&1));
    }
    #[test]
    fn sessions_not_drawn_in_the_last_pass_detach_after_the_grace_period() {
        let mut conn = Conn::offline(egui::Context::default());
        conn.pumps = 10;
        conn.attach(1, 80, 24);
        conn.attach(2, 80, 24);
        conn.pumps = 11;
        conn.attach(1, 80, 24);
        let stale = Instant::now() - HIDDEN_DETACH_AFTER - Duration::from_millis(1);
        for sid in [1, 2] {
            conn.drawn.get_mut(&sid).unwrap().1 = stale;
        }
        conn.pumps = 12;
        conn.detach_hidden();
        assert!(conn.attached.contains_key(&1), "drawn in the previous pass");
        assert!(!conn.attached.contains_key(&2), "hidden past the grace period");
        conn.pumps = 20;
        conn.attach(2, 80, 24);
        conn.pumps = 30;
        conn.detach_hidden();
        assert!(conn.attached.contains_key(&2), "recently drawn sessions stay attached across idle passes");
        assert!(!conn.attached.contains_key(&1));
        conn.attach(1, 80, 24);
        conn.drawn.get_mut(&1).unwrap().1 = stale;
        conn.drawn.get_mut(&2).unwrap().1 = stale;
        conn.keep_attached(1);
        conn.pumps = 31;
        conn.detach_hidden();
        assert_eq!(conn.attached.keys().copied().collect::<Vec<_>>(), vec![1], "inspected sessions stay attached");
    }
}
