//! Workspace navigation surfaces reported task state without guessing from CPU
//! output, process existence, or a previously successful shell command.
use super::*;
use egui::{Align2, Color32, FontId, Sense, pos2, vec2};
use kiln_common::{fonts, icons::Icon, widgets};
use kiln_proto::{AgentActivity, SessionInfo, SessionTelemetry, TerminalHealth, TerminalState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskPhase { Stalled, Recovering, Failed, Waiting, Attention, Running, Done, Unknown }

impl TaskPhase {
    fn label(self) -> &'static str { match self {
        Self::Stalled=>kiln_common::i18n::tr("연결 멈춤"), Self::Recovering=>kiln_common::i18n::tr("연결 복구 중"),
        Self::Failed=>kiln_common::i18n::tr("실패"), Self::Waiting=>kiln_common::i18n::tr("입력 대기"), Self::Attention=>kiln_common::i18n::tr("확인 필요"),
        Self::Running=>kiln_common::i18n::tr("작업 중"), Self::Done=>kiln_common::i18n::tr("완료"), Self::Unknown=>kiln_common::i18n::tr("세션 열림"),
    }}
    fn priority(self) -> u8 { match self {
        Self::Stalled=>0, Self::Recovering=>1, Self::Running=>2, Self::Waiting=>3,
        Self::Attention=>4, Self::Failed=>5, Self::Done=>6, Self::Unknown=>7,
    }}
    fn appearance(self, t: &Theme) -> (Icon, Color32) { match self {
        Self::Stalled|Self::Failed=>(Icon::Warning,t.red), Self::Recovering=>(Icon::Refresh,t.orange),
        Self::Waiting|Self::Attention=>(Icon::Bell,t.orange),
        Self::Running=>(Icon::Play,t.blue), Self::Done=>(Icon::Check,t.green), Self::Unknown=>(Icon::Terminal,t.text_dim),
    }}
}

#[derive(Clone)]
pub(super) struct WorkspaceTask {
    pub pane: PaneId,
    pub title: String,
    /// Compact visible distinction; reserve its width instead of truncating it.
    pub qualifier: String,
    pub phase: TaskPhase,
    pub agent: Option<kiln_accounts::Tool>,
    pub updated: u64,
    /// Only real command/notification records have a last-activity timestamp.
    pub recorded: Option<u64>,
}

fn phase(info: &SessionInfo, telemetry: Option<&SessionTelemetry>) -> TaskPhase {
    let agent=info.fg_process.as_deref().and_then(super::rotation::tool_for);
    let activity = super::ui::task_activity(info,telemetry,agent);
    match activity {
        AgentActivity::Failed=>TaskPhase::Failed,
        AgentActivity::Waiting=>TaskPhase::Waiting,
        AgentActivity::Done=>TaskPhase::Done,
        _ if info.attention=>TaskPhase::Attention,
        AgentActivity::Running=>TaskPhase::Running,
        _=>TaskPhase::Unknown,
    }
}

fn phase_with_health(info:&SessionInfo, telemetry:Option<&SessionTelemetry>, health:TerminalHealth)->TaskPhase {
    match health.state {
        TerminalState::Stalled=>TaskPhase::Stalled,
        TerminalState::Recovering=>TaskPhase::Recovering,
        TerminalState::Healthy=>phase(info,telemetry),
    }
}

impl KilnApp {
    pub(super) fn workspace_tasks(&self, index: usize) -> Vec<WorkspaceTask> {
        let mut tasks=Vec::new();
        let mut locations=Vec::new();
        for page in &self.workspaces[index].pages {
            let panes=page.root.panes();
            for &pane in &panes {
                if let Some(view)=self.agent_views.get(&pane) {
                    let phase=match self.agent_lifecycle(pane,view){
                        agent_gui::Lifecycle::Starting=>TaskPhase::Recovering,agent_gui::Lifecycle::Disconnected=>TaskPhase::Stalled,
                        agent_gui::Lifecycle::Failed=>TaskPhase::Failed,agent_gui::Lifecycle::Running=>TaskPhase::Running,
                        agent_gui::Lifecycle::Waiting=>TaskPhase::Waiting,
                        agent_gui::Lifecycle::Ready if view.transcript.entries.iter().any(|e|matches!(e,agent_gui::Entry::Message(m) if m.role==agent_gui::Role::Assistant))=>TaskPhase::Done,
                        _=>TaskPhase::Unknown,
                    };
                    let title=agent_task_title(if panes.len()==1 {page.title.as_deref()} else {None}, self.agent_title(pane,view));
                    let created=self.panes.get(&pane).and_then(Pane::session).and_then(|s|self.conn.infos.get(&s)).map(|i|i.created_unix).unwrap_or_default();
                    tasks.push(WorkspaceTask{pane,title,qualifier:String::new(),phase,agent:Some(view.descriptor.tool),updated:created,recorded:None});
                    locations.push(view.descriptor.cwd.file_name().unwrap_or_default().to_string_lossy().into_owned());continue;
                }
                let terminal = self.panes.get(&pane);
                let session = terminal.and_then(Pane::session);
                let Some((session, info)) = session.and_then(|id| self.conn.infos.get(&id).map(|info| (id, info))) else {
                    if let Some(saved) = self.saved_terminals.get(&pane) {
                        let card = self.card_info(pane);
                        let title = page.title.as_ref().filter(|_| panes.len() == 1)
                            .or(saved.title.as_ref()).cloned().unwrap_or(card.name);
                        tasks.push(WorkspaceTask {
                            pane, title, qualifier: String::new(), phase: TaskPhase::Unknown,
                            agent: None, updated: 0, recorded: None,
                        });
                        locations.push(terminal.and_then(|pane| pane.cwd.as_deref())
                            .and_then(|cwd| Path::new(cwd).file_name())
                            .map(|name| name.to_string_lossy().into_owned()).unwrap_or_default());
                    }
                    continue;
                };
                let telemetry=self.conn.telemetry.get(&session);
                let command_time=telemetry.into_iter().flat_map(|t|&t.commands)
                    .map(|c|c.started_unix.max(c.finished_unix.unwrap_or(0))).max().unwrap_or(0);
                let notice_time=self.notifications.items.iter().filter(|n|n.session==Some(session)).map(|n|n.timestamp).max().unwrap_or(0);
                let mut title=terminal_task_title(if panes.len()==1 {page.title.as_deref()} else {None}, info, &self.card_info(pane).name);
                if title.is_empty() || super::shells().contains(&title.as_str()) || title==kiln_common::i18n::tr("셸") {
                    title=telemetry.and_then(|t|t.commands.last()).map(|c|c.command.lines().next().unwrap_or("").chars().take(120).collect())
                        .filter(|s:&String|!s.is_empty()).unwrap_or_else(||kiln_common::i18n::tr("터미널").into());
                }
                let recorded=Some(command_time.max(notice_time)).filter(|time|*time>0);
                let health=self.conn.terminal_health.get(&session).copied().unwrap_or_default();
                tasks.push(WorkspaceTask {pane,title,qualifier:String::new(),phase:phase_with_health(info,telemetry,health),agent:self.conn.session_agent(session),updated:info.created_unix.max(command_time).max(notice_time),recorded});
                locations.push(info.cwd.as_deref().map(|cwd| {
                    let cwd=Path::new(cwd);
                    cwd.strip_prefix(&self.workspaces[index].root).ok().filter(|p|!p.as_os_str().is_empty())
                        .map(|p|p.to_string_lossy().into_owned())
                        .unwrap_or_else(||cwd.file_name().unwrap_or_default().to_string_lossy().into_owned())
                }).unwrap_or_default());
            }
        }
        // Stable ties preserve page/split order. Animated OSC title frames must
        // never make the list shuffle or imply a new task completion.
        // Distinguish duplicate names only with a meaningful folder, never
        // synthetic ordinals or internal pane IDs.
        distinguish_titles(&mut tasks,&locations);
        tasks.sort_by_key(|t|(t.phase.priority(),std::cmp::Reverse(t.updated)));
        tasks
    }
}

fn agent_task_title(page_title: Option<&str>, conversation_title: String) -> String {
    page_title.filter(|title| named_task_title(title)).map(str::to_owned).unwrap_or(conversation_title)
}
fn named_task_title(title: &str) -> bool {
    let title = title.trim();
    !title.is_empty() && !kiln_accounts::Tool::ALL.iter().any(|tool| tool.display_name() == title || tool.program() == title)
}
fn terminal_task_title(page_title: Option<&str>, info: &SessionInfo, card_title: &str) -> String {
    page_title.filter(|title| named_task_title(title))
        .or_else(|| info.name.as_deref().filter(|title| named_task_title(title)))
        .unwrap_or(card_title).to_owned()
}

fn distinguish_titles(tasks:&mut [WorkspaceTask],locations:&[String]) {
    let names:Vec<_>=tasks.iter().map(|t|t.title.clone()).collect();
    for (i,task) in tasks.iter_mut().enumerate() {
        let peers:Vec<_>=names.iter().enumerate().filter(|(_,name)|**name==names[i]).map(|(index,_)|index).collect();
        if peers.len()<2 {continue;}
        if !locations[i].is_empty() && peers.iter().any(|&j|locations[j]!=locations[i]) {
            task.qualifier=Path::new(&locations[i]).file_name().unwrap_or_default().to_string_lossy().into_owned();
            task.title=format!("{} · {}",names[i],task.qualifier);
        }
    }
}

fn relative_time(updated:u64)->String {
    if updated==0 {return String::new()}
    let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    match now.saturating_sub(updated) {
        0..=59=>kiln_common::i18n::tr("방금").into(), n@60..=3599=>kiln_common::trf!("{}분 전",n/60),
        n@3600..=86399=>kiln_common::trf!("{}시간 전",n/3600), n=>kiln_common::trf!("{}일 전",n/86400),
    }
}

pub(super) fn summary(tasks:&[WorkspaceTask])->String {
    [(TaskPhase::Stalled,kiln_common::i18n::tr("연결 멈춤")),(TaskPhase::Recovering,kiln_common::i18n::tr("연결 복구 중")),(TaskPhase::Failed,kiln_common::i18n::tr("실패")),(TaskPhase::Waiting,kiln_common::i18n::tr("대기")),(TaskPhase::Attention,kiln_common::i18n::tr("확인")),(TaskPhase::Running,kiln_common::i18n::tr("진행")),(TaskPhase::Done,kiln_common::i18n::tr("완료")),(TaskPhase::Unknown,kiln_common::i18n::tr("열림"))]
        .into_iter().filter_map(|(phase,label)| {let n=tasks.iter().filter(|t|t.phase==phase).count();(n>0).then(||format!("{label} {n}"))}).collect::<Vec<_>>().join(" · ")
}

fn elided(ui:&egui::Ui,text:&str,font:FontId,color:Color32,width:f32)->std::sync::Arc<egui::Galley> {
    let mut job=egui::text::LayoutJob::simple_singleline(text.into(),font,color);
    job.wrap.max_width=width.max(1.0); job.wrap.max_rows=1; job.wrap.break_anywhere=true; job.wrap.overflow_character=Some('…');
    ui.fonts_mut(|f|f.layout_job(job))
}

// A clipped folder must still distinguish peers with the same long prefix.
fn visible_qualifier(ui:&egui::Ui,task:&WorkspaceTask,width:f32,theme:&Theme)->String {
    let measure=|text:String|ui.painter().layout_no_wrap(text,fonts::regular(11.0),theme.text_dim).size().x;
    if measure(task.qualifier.clone())<=width {return task.qualifier.clone();}
    let mut suffix: Vec<char> = task.qualifier.chars().collect();
    while !suffix.is_empty() {
        suffix.remove(0);
        let candidate=format!("…{}",suffix.iter().collect::<String>());
        if measure(candidate.clone())<=width {return candidate;}
    }
    String::new()
}

pub(super) fn task_rows(ui:&mut egui::Ui,tasks:&[WorkspaceTask],selected:Option<PaneId>,theme:&Theme)->Option<PaneId> {
    if tasks.is_empty() {return None}
    let key=ui.id().with("workspace-tasks-expanded");
    let expanded=ui.data(|d|d.get_temp::<bool>(key)).unwrap_or(false);
    let mut reveal=None;
    for task in tasks.iter().take(if expanded {usize::MAX}else{3}) {
        let (rect,response)=ui.allocate_exact_size(vec2(ui.available_width(),40.0),Sense::click());
        let chosen=selected==Some(task.pane);
        let agent_name=match task.agent {Some(kiln_accounts::Tool::Claude)=>"Claude Code",Some(kiln_accounts::Tool::Codex)=>"Codex",Some(kiln_accounts::Tool::Antigravity)=>"Antigravity",None=>""};
        let label=if agent_name.is_empty(){format!("{} · {}",task.title,task.phase.label())}else{format!("{} · {agent_name} · {}",task.title,task.phase.label())};
        response.widget_info(||egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel,true,chosen,&label));
        if chosen || response.hovered() {ui.painter().rect_filled(rect,4,if response.hovered(){theme.bg_hover}else{theme.bg_panel});}
        let (icon,color)=task.phase.appearance(theme);
        let color=if task.phase==TaskPhase::Running {super::ui::running_color(task.agent,theme)}else{color};
        let center=pos2(rect.left()+17.0,rect.top()+13.0);
        let branded = task.agent.is_some();
        if task.phase == TaskPhase::Running {
            if branded { super::ui::paint_agent_progress(ui, center, super::ui::running_color(task.agent, theme)); }
            else { super::ui::paint_running(ui, center, color); }
        }
        if task.phase == TaskPhase::Recovering { super::ui::paint_agent_progress(ui, center, color); }
        let mark = if branded { super::ui::agent_icon(task.agent) } else { icon };
        if branded || task.phase != TaskPhase::Running {
            icons::paint(ui.painter(), egui::Rect::from_center_size(center, vec2(18.0,18.0)), mark,
                if branded { super::ui::agent_ink(mark, theme) } else { color });
        }
        if branded && matches!(task.phase,TaskPhase::Stalled|TaskPhase::Recovering) {
            let badge=center+vec2(7.5,7.0);
            ui.painter().circle_filled(badge,6.0,if chosen {theme.bg_panel}else{theme.bg});
            icons::paint(ui.painter(),egui::Rect::from_center_size(badge,vec2(10.0,10.0)),Icon::Warning,color);
        }
        let x=rect.left()+34.0;
        let text_color=if chosen || matches!(task.phase,TaskPhase::Stalled|TaskPhase::Recovering|TaskPhase::Running|TaskPhase::Waiting|TaskPhase::Failed|TaskPhase::Attention){theme.text}else{theme.text_dim};
        let width=rect.right()-x-8.0;
        let qualifier=visible_qualifier(ui,task,width*0.45,theme);
        let suffix=elided(ui,&qualifier,fonts::regular(11.0),theme.text_dim,width*0.45);
        let reserved=if task.qualifier.is_empty(){0.0}else{suffix.size().x+10.0};
        let base=if task.qualifier.is_empty(){task.title.as_str()}else{
            task.title.strip_suffix(&task.qualifier).unwrap_or(&task.title).trim_end_matches([' ','·'])
        };
        let title=elided(ui,base,fonts::medium(12.0),text_color,width-reserved);
        ui.painter().galley(pos2(x,rect.top()+4.0),title,text_color);
        if !task.qualifier.is_empty() {
            ui.painter().galley(pos2(rect.right()-8.0-suffix.size().x,rect.top()+5.0),suffix,theme.text_dim);
        }
        ui.painter().text(pos2(x,rect.top()+26.0),Align2::LEFT_CENTER,task.phase.label(),fonts::regular(11.0),color);
        let age=task.recorded.filter(|_|task.phase!=TaskPhase::Running).map(relative_time).unwrap_or_default();
        let age_width=ui.painter().layout_no_wrap(age.clone(),fonts::regular(11.0),theme.text_dim).size().x;
        // At narrow widths keep the actionable status, move the timestamp to hover.
        if rect.right()-x > age_width+70.0 {ui.painter().text(pos2(rect.right()-8.0,rect.top()+26.0),Align2::RIGHT_CENTER,&age,fonts::regular(11.0),theme.text_dim);}
        widgets::focus_ring(ui,&response,4);
        if widgets::selected_on_press(&response) {reveal=Some(task.pane);}
        response.on_hover_text(kiln_common::trf!("{}\n{}{}\n클릭하여 작업으로 이동",if agent_name.is_empty(){task.title.clone()}else{format!("{} · {agent_name}",task.title)},task.phase.label(),if age.is_empty(){String::new()}else{kiln_common::trf!("\n최근 명령·알림 기록: {age}")}));
    }
    if tasks.len()>3 {
        let text=if expanded {kiln_common::i18n::tr("간단히 보기").into()} else {kiln_common::trf!("작업 {}개 모두 보기",tasks.len())};
        if ui.add_sized([ui.available_width(),24.0],egui::Button::new(egui::RichText::new(text).font(fonts::regular(11.5)).color(theme.text_dim)).frame(false)).clicked() {
            ui.data_mut(|d|d.insert_temp(key,!expanded));
        }
    }
    reveal
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_transport_health_overrides_activity_and_surfaces_both_agent_brands() {
        use egui_kittest::{Harness,kittest::Queryable};
        use kiln_proto::{TerminalHealth,TerminalState};
        let info=SessionInfo {fg_process:Some("codex".into()),..Default::default()};
        let telemetry=SessionTelemetry {activity:AgentActivity::Running,..Default::default()};
        let healthy=TerminalHealth::default();
        let recovering=TerminalHealth {state:TerminalState::Recovering,attempts:1};
        let stalled=TerminalHealth {state:TerminalState::Stalled,attempts:3};
        assert_eq!(phase_with_health(&info,Some(&telemetry),healthy),TaskPhase::Running);
        assert_eq!(phase_with_health(&info,Some(&telemetry),recovering),TaskPhase::Recovering);
        assert_eq!(phase_with_health(&info,Some(&telemetry),stalled),TaskPhase::Stalled);
        let mut order=[TaskPhase::Running,TaskPhase::Waiting,TaskPhase::Recovering,TaskPhase::Stalled];
        order.sort_by_key(|p|p.priority());
        assert_eq!(order,[TaskPhase::Stalled,TaskPhase::Recovering,TaskPhase::Running,TaskPhase::Waiting]);
        for width in [180.0,300.0] {
            for theme in [Theme::KILN_DARK,Theme::KILN_LIGHT] {
                let tasks=vec![
                    WorkspaceTask {pane:1,title:"API 연결".into(),qualifier:String::new(),phase:TaskPhase::Stalled,agent:Some(kiln_accounts::Tool::Codex),updated:0,recorded:None},
                    WorkspaceTask {pane:2,title:"코드 검토".into(),qualifier:String::new(),phase:TaskPhase::Recovering,agent:Some(kiln_accounts::Tool::Claude),updated:0,recorded:None},
                ];
                let mut installed=false;
                let mut h=Harness::builder().with_size([width,140.0]).build_ui_state(move|ui,selected:&mut Option<PaneId>| {
                    if !installed {fonts::install(ui.ctx());theme.apply(ui.ctx());installed=true;return;}
                    if let Some(pane)=task_rows(ui,&tasks,*selected,&theme){*selected=Some(pane);}
                },None);
                h.run_steps(3);
                let row=h.get_by_label("API 연결 · Codex · 연결 멈춤");
                assert!(h.ctx.content_rect().contains_rect(row.rect()));
                row.click();h.run_steps(2);assert_eq!(*h.state(),Some(1));
                h.get_by_label("코드 검토 · Claude Code · 연결 복구 중");
                h.render().unwrap().save(std::env::temp_dir().join(format!("kiln-terminal-health-rows-{}-{}.png",theme.name,width as u32))).unwrap();
            }
        }
    }

    #[test]
    fn idle_and_waiting_rows_identify_agents_at_narrow_and_wide_widths() {
        use egui_kittest::{Harness,kittest::Queryable};
        use kiln_accounts::Tool;
        for theme in [Theme::KILN_DARK,Theme::KILN_LIGHT] {
            for width in [180.0,300.0] {
                let task=|pane,title:&str,agent,phase|WorkspaceTask {pane,title:title.into(),qualifier:String::new(),phase,agent,updated:0,recorded:None};
                let tasks=vec![task(1,"용량 정리",Some(Tool::Claude),TaskPhase::Unknown),
                    task(2,"API 연결",Some(Tool::Codex),TaskPhase::Unknown),
                    task(3,"변경 승인",Some(Tool::Claude),TaskPhase::Waiting)];
                let mut installed=false;
                let mut h=Harness::builder().with_size([width,150.0]).build_ui(move|ui| {
                    if !installed {fonts::install(ui.ctx());theme.apply(ui.ctx());installed=true;return;}
                    task_rows(ui,&tasks,Some(1),&theme);
                });
                h.run_steps(3);
                h.get_by_label("용량 정리 · Claude Code · 세션 열림");
                h.get_by_label("API 연결 · Codex · 세션 열림");
                h.get_by_label("변경 승인 · Claude Code · 입력 대기");
                h.render().unwrap().save(std::env::temp_dir().join(format!("kiln-agent-rows-{}-{}.png",theme.name,width as u32))).unwrap();
            }
        }
    }

    #[test]
    fn duplicate_names_keep_human_distinctions_when_activity_order_changes() {
        use egui_kittest::{Harness,kittest::Queryable};
        let task=|pane,title:&str|WorkspaceTask{pane,title:title.into(),qualifier:String::new(),phase:TaskPhase::Unknown,agent:None,updated:0,recorded:None};
        let mut tasks=vec![task(1004,"터미널"),task(1001,"터미널"),
            task(1051,"동일한 긴 작업 제목으로 프론트와 백엔드 API 연결 상태 확인"),
            task(1062,"동일한 긴 작업 제목으로 프론트와 백엔드 API 연결 상태 확인")];
        distinguish_titles(&mut tasks,&["workspace".into(),"workspace".into(),"frontend-staging".into(),"frontend-production".into()]);
        assert_eq!(tasks[0].title,"터미널");assert_eq!(tasks[1].title,"터미널");
        assert!(tasks[..2].iter().all(|task|task.qualifier.is_empty()));
        assert_eq!(tasks[2].qualifier,"frontend-staging");assert_eq!(tasks[3].qualifier,"frontend-production");
        let mut named=vec![task(2000,"API v2"),task(2001,"API v2"),task(2002,"터미널 2")];
        distinguish_titles(&mut named,&["release-2026".into(),"release-2027".into(),"workspace".into()]);
        assert_eq!(named[0].title,"API v2 · release-2026");
        assert_eq!(named[1].title,"API v2 · release-2027");
        assert_eq!(named[2].title,"터미널 2");
        tasks[1].phase=TaskPhase::Waiting;
        tasks.sort_by_key(|t|t.phase.priority());
        assert_eq!((tasks[0].pane,tasks[0].title.as_str()),(1001,"터미널"));
        assert!(tasks.iter().all(|t|!t.title.contains("패널")&&!t.title.contains(&t.pane.to_string())));
        let mut installed=false;
        let mut h=Harness::builder().with_size([180.0,240.0]).build_ui(move|ui|{
            if !installed{kiln_common::fonts::install(ui.ctx());Theme::current().apply(ui.ctx());installed=true;return;}
            let first=visible_qualifier(ui,&tasks[2],60.0,&Theme::current());
            let second=visible_qualifier(ui,&tasks[3],60.0,&Theme::current());
            assert_ne!(first,second);assert!(first.ends_with("staging"));assert!(second.ends_with("tion"));
            task_rows(ui,&tasks,Some(1001),&Theme::current());
        });
        h.run_steps(3);h.get_by_label("작업 4개 모두 보기").click();h.run_steps(2);
        h.render().unwrap().save(std::env::temp_dir().join("kiln-readable-task-names-180.png")).unwrap();
    }

    #[test]
    fn task_status_does_not_confuse_old_command_success_with_agent_completion() {
        assert!(TaskPhase::Waiting.priority()<TaskPhase::Failed.priority());
        assert!(TaskPhase::Running.priority()<TaskPhase::Failed.priority());
        let mut info=SessionInfo {title:"Claude Code".into(),..Default::default()};
        let mut t=SessionTelemetry {commands:vec![kiln_proto::CommandRecord {exit_code:Some(0),finished_unix:Some(10),..Default::default()}],..Default::default()};
        assert_eq!(phase(&info,Some(&t)),TaskPhase::Unknown);
        info.attention=true; assert_eq!(phase(&info,Some(&t)),TaskPhase::Attention);
        t.activity=AgentActivity::Waiting; assert_eq!(phase(&info,Some(&t)),TaskPhase::Waiting);
        t.activity=AgentActivity::Done; assert_eq!(phase(&info,Some(&t)),TaskPhase::Done);
        info.exited=Some(1); assert_eq!(phase(&info,Some(&t)),TaskPhase::Failed);
        info.exited=None;info.attention=false;t.activity=AgentActivity::Unknown;info.title="⠼ API 구현".into();
        assert_eq!(phase(&info,Some(&t)),TaskPhase::Unknown,"missing process lookup must not revive a stale spinner");
        info.fg_process=Some("codex".into());
        assert_eq!(phase(&info,Some(&t)),TaskPhase::Running);
        info.fg_process=Some("claude".into());
        info.title="◑ Claude task".into(); assert_eq!(phase(&info,Some(&t)),TaskPhase::Running);
        info.title="✳ Claude task".into(); assert_eq!(phase(&info,Some(&t)),TaskPhase::Unknown);
    }

    #[test]
    fn running_shell_and_agent_tasks_precede_waiting_without_reviving_idle_agents() {
        let command=kiln_proto::CommandRecord{command:"build fixture".into(),started_unix:10,..Default::default()};
        let mut telemetry=SessionTelemetry{shell_integration:true,commands:vec![command],..Default::default()};
        let mut info=SessionInfo{fg_process:Some("sleep".into()),..Default::default()};
        assert_eq!(phase(&info,Some(&telemetry)),TaskPhase::Running);
        info.fg_process=Some("codex".into());
        assert_eq!(phase(&info,Some(&telemetry)),TaskPhase::Unknown,"an idle agent's launch command is not a running task");
        telemetry.activity=AgentActivity::Waiting;
        assert_eq!(phase(&info,Some(&telemetry)),TaskPhase::Waiting);
        telemetry.activity=AgentActivity::Running;
        assert_eq!(phase(&info,Some(&telemetry)),TaskPhase::Running);
        telemetry.activity=AgentActivity::Done;
        assert_eq!(phase(&info,Some(&telemetry)),TaskPhase::Done);
        let mut phases=[TaskPhase::Waiting,TaskPhase::Done,TaskPhase::Running,TaskPhase::Failed];
        phases.sort_by_key(|p|p.priority());
        assert_eq!(phases,[TaskPhase::Running,TaskPhase::Waiting,TaskPhase::Failed,TaskPhase::Done]);
    }

    #[test]
    fn workspace_task_rows_are_bounded_and_open_the_selected_split() {
        use egui_kittest::{Harness,kittest::Queryable};
        let tasks=vec![
            WorkspaceTask{pane:11,title:"결제 API 인증 방식 확인".into(),qualifier:String::new(),phase:TaskPhase::Waiting,agent:None,updated:0,recorded:None},
            WorkspaceTask{pane:12,title:"프론트·백엔드 로그인 연결 구현".into(),qualifier:String::new(),phase:TaskPhase::Running,agent:None,updated:0,recorded:None},
            WorkspaceTask{pane:13,title:"캐시 무효화 문제 수정".into(),qualifier:String::new(),phase:TaskPhase::Done,agent:None,updated:0,recorded:None},
            WorkspaceTask{pane:14,title:"아주 긴 최근 작업 제목이 좁은 워크스페이스 목록을 밀어내면 안 됩니다".into(),qualifier:String::new(),phase:TaskPhase::Unknown,agent:None,updated:0,recorded:None},
        ];
        for width in [180.0,280.0] {
            let tasks=tasks.clone(); let mut installed=false;
            let mut h=Harness::builder().with_size([width,260.0]).build_ui_state(move |ui,selected:&mut Option<PaneId>|{
                if !installed {kiln_common::fonts::install(ui.ctx());Theme::current().apply(ui.ctx());installed=true;return;}
                ui.set_max_width(width-16.0);
                if let Some(pane)=task_rows(ui,&tasks,*selected,&Theme::current()){*selected=Some(pane);}
            },None);
            h.run_steps(3);
            assert!(h.query_by_label("캐시 무효화 문제 수정 · 완료").is_some());
            assert!(h.query_by_label("아주 긴 최근 작업 제목이 좁은 워크스페이스 목록을 밀어내면 안 됩니다 · 세션 열림").is_none());
            h.get_by_label("결제 API 인증 방식 확인 · 입력 대기").click();h.run_steps(2);assert_eq!(*h.state(),Some(11));
            h.get_by_label("작업 4개 모두 보기").click();h.run_steps(2);
            let last=h.get_by_label("아주 긴 최근 작업 제목이 좁은 워크스페이스 목록을 밀어내면 안 됩니다 · 세션 열림");
            assert!(h.ctx.content_rect().contains_rect(last.rect()));last.click();h.run_steps(2);assert_eq!(*h.state(),Some(14));
            h.render().unwrap().save(std::env::temp_dir().join(format!("kiln-workspace-tasks-{}.png",width as u32))).unwrap();
        }
    }
}

#[cfg(test)]
mod agent_title_regression {
    use super::*;
    #[test]
    fn native_agent_rows_do_not_let_saved_brand_names_hide_the_current_title() {
        for tool in kiln_accounts::Tool::ALL {
            let mut info = SessionInfo {name: Some(tool.display_name().into()), title: "✳ 로그인 API 버그 수정".into(), ..Default::default()};
            let visible = super::super::ui::meaningful_title(&info.title, tool.program(), None).unwrap();
            for page in [None, Some(tool.display_name()), Some(tool.program()), Some("  ")] {
                assert_eq!(terminal_task_title(page, &info, &visible), "로그인 API 버그 수정");
            }
            info.name = Some("내가 지정한 작업 이름".into());
            assert_eq!(terminal_task_title(Some(tool.display_name()), &info, &visible), "내가 지정한 작업 이름");
            assert_eq!(terminal_task_title(Some("직접 지정한 탭"), &info, &visible), "직접 지정한 탭");
            info.title = "✳ 테스트 결과 확인".into();
            info.name = Some(tool.display_name().into());
            let changed = super::super::ui::meaningful_title(&info.title, tool.program(), None).unwrap();
            assert_eq!(terminal_task_title(Some(tool.display_name()), &info, &changed), "테스트 결과 확인");
        }
    }
    #[test]
    fn workspace_agent_rows_follow_confirmed_conversation_titles() {
        let mut view = agent_gui::AgentPane::fixture(agent_gui::Descriptor {
            id: "title-fixture".into(), tool: kiln_accounts::Tool::Claude,
            cwd: "/fixture/project".into(), account_label: "fixture".into(),
        });
        assert!(agent_task_title(Some("Claude Code"), view.conversation_title()).contains("project"));
        view.transcript.entries.push(agent_gui::Entry::Message(agent_gui::Message {
            id: "user-confirmed".into(), role: agent_gui::Role::User,
            text: "결제 API 인증 방식을 수정해".into(), attachments: vec![],
        }));
        for title in [None, Some("Claude Code"), Some(""), Some("  ")] {
            assert_eq!(agent_task_title(title, view.conversation_title()), "결제 API 인증 방식을 수정해");
        }
        assert_eq!(agent_task_title(Some("사용자가 지정한 제목"), view.conversation_title()), "사용자가 지정한 제목");
        view.transcript.presentation = agent_gui::Presentation::Terminal;
        assert_eq!(agent_task_title(None, view.conversation_title()), "결제 API 인증 방식을 수정해");
    }
}
