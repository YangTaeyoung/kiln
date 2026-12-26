//! Keep long requests out of the terminal line discipline and shell history.
use kiln_accounts::Tool;
use kiln_common::agents::Agent;
use std::{fs,io::Write,path::{Path,PathBuf},sync::atomic::{AtomicU64,Ordering}};

pub const MAX_REQUEST_CHARS:usize=32_000;
const MAX_PAYLOAD_BYTES:usize=120_000;
static SEQUENCE:AtomicU64=AtomicU64::new(0);

pub struct Prepared { pub command:String, pub title:String, pub request_path:PathBuf, pub request_offset:usize }
#[cfg(not(windows))]
fn quote(value:&str)->String {format!("'{}'",value.replace('\'',"'\\''"))}
fn runtime_dirs() -> Vec<PathBuf> {
    let mut extra=Vec::new();
    if let Some(home)=kiln_common::paths::home() {extra.push(home.join(".local").join("bin"));}
    #[cfg(not(windows))]
    extra.extend([PathBuf::from("/opt/homebrew/bin"),PathBuf::from("/usr/local/bin")]);
    extra
}
pub(super) fn executable(name:&str)->Option<PathBuf>{
    kiln_common::paths::find_executable(name,&runtime_dirs())
}
fn runtime_path(inherited: &std::ffi::OsStr, extra: &[PathBuf]) -> anyhow::Result<std::ffi::OsString> {
    let mut dirs=std::env::split_paths(inherited).collect::<Vec<_>>();
    for dir in extra { if dir.is_dir() && !dirs.contains(dir) {dirs.push(dir.clone());} }
    Ok(std::env::join_paths(dirs)?)
}
/// Where the installers of the agents without a dedicated integration put their executables,
/// for an app started without the user's shell `PATH`.
fn agent_dirs()->Vec<PathBuf>{
    let mut dirs=runtime_dirs();
    let Some(home)=kiln_common::paths::home() else {return dirs};
    dirs.extend([".opencode/bin",".bun/bin",".cargo/bin",".npm-global/bin",".volta/bin",".grok/bin",".amp/bin",".local/share/pnpm","Library/pnpm"].map(|dir|home.join(dir)));
    let mut nodes=fs::read_dir(home.join(".nvm/versions/node")).into_iter().flatten().flatten().map(|entry|entry.path().join("bin")).collect::<Vec<_>>();
    let version=|path:&PathBuf|path.parent().and_then(Path::file_name).map(|name|name.to_string_lossy().trim_start_matches('v').split('.').map(|part|part.parse().unwrap_or(0)).collect::<Vec<u32>>());
    nodes.sort_by_key(|path|std::cmp::Reverse(version(path)));
    dirs.extend(nodes);
    dirs
}
/// `goose` is also the name of a widely installed database migration tool.
fn other_goose(binary:&Path)->bool{
    let mut command=std::process::Command::new(binary);
    kiln_common::process::hide_window(&mut command);
    command.arg("--version");
    super::agent_runtime::bounded(command,std::time::Duration::from_secs(5)).is_ok_and(|output|String::from_utf8_lossy(&output).contains("goose version:"))
}
fn agent_in(name:&str,dirs:&[PathBuf])->Option<PathBuf>{
    dirs.iter().filter_map(|dir|kiln_common::paths::find_executable_in(name,std::slice::from_ref(dir))).find(|binary|name!="goose"||!other_goose(binary))
}
fn search_dirs()->Vec<PathBuf>{
    let mut dirs=std::env::var_os("PATH").map(|path|std::env::split_paths(&path).collect::<Vec<_>>()).unwrap_or_default();
    dirs.extend(agent_dirs());
    let mut seen=std::collections::HashSet::new();
    dirs.retain(|dir|seen.insert(dir.clone()));
    dirs
}
/// The executable of an agent's CLI.
pub(super) fn cli(tool:Tool)->Option<PathBuf>{
    match tool {Tool::Other(agent)=>agent_in(agent.spec().program,&search_dirs()),_=>executable(tool.program())}
}
/// The name of the executable that serves the conversation GUI.
pub(super) fn gui_program(tool:Tool)->&'static str{
    match tool {Tool::Other(agent)=>agent.spec().acp.as_ref().and_then(|acp|acp.program).unwrap_or(agent.spec().program),_=>tool.program()}
}
pub(super) fn gui_executable(tool:Tool)->Option<PathBuf>{
    match tool {Tool::Other(_)=>agent_in(gui_program(tool),&search_dirs()),_=>executable(tool.program())}
}
/// Whether a launch opens in the conversation GUI, given the preferred view. An agent that
/// cannot be shown in one of the two opens in the other.
pub(super) fn opens_gui(tool:Tool,preferred:bool,request:bool)->bool{
    let Tool::Other(agent)=tool else {return preferred};
    let Some(acp)=&agent.spec().acp else {return false};
    if request && agent.spec().request.is_none() {return true;}
    preferred && (acp.program.is_none() || gui_executable(tool).is_some())
}
/// Whether a new task can start with a request.
pub(super) fn takes_request(agent:Agent)->bool{agent.spec().acp.is_some()||agent.spec().request.is_some()}

#[derive(Clone,Copy,Debug,PartialEq)]
pub(super) struct Installed{pub agent:Agent,pub gui:bool}
fn scan(dirs:&[PathBuf])->Vec<Installed>{
    Agent::ALL.iter().filter_map(|&agent|{
        agent_in(agent.spec().program,dirs)?;
        let gui=agent.spec().acp.as_ref().is_some_and(|acp|acp.program.is_none_or(|program|agent_in(program,dirs).is_some()));
        Some(Installed{agent,gui})
    }).collect()
}
/// The installed agents without a dedicated integration. Never blocks: a stale answer is
/// returned while a worker looks again.
pub(super) fn installed(ctx:&egui::Context)->Vec<Installed>{
    use std::{sync::Mutex,time::Instant};
    #[derive(Default)]
    struct Cache{found:Vec<Installed>,started:Option<Instant>}
    static CACHE:Mutex<Cache>=Mutex::new(Cache{found:Vec::new(),started:None});
    #[cfg(test)]
    {let _=(ctx,&CACHE);return test_installed::get();}
    #[cfg(not(test))]
    {
        if std::env::var_os("KILN_ACCOUNTS_SANDBOX").is_some() {return Vec::new();}
        let mut cache=CACHE.lock().unwrap_or_else(|e|e.into_inner());
        if cache.started.is_none_or(|at|at.elapsed().as_secs()>30) {
            cache.started=Some(Instant::now());
            let ctx=ctx.clone();
            std::thread::spawn(move||{
                let found=scan(&search_dirs());
                let mut cache=CACHE.lock().unwrap_or_else(|e|e.into_inner());
                if cache.found!=found {cache.found=found;ctx.request_repaint();}
            });
        }
        cache.found.clone()
    }
}
#[cfg(test)]
pub(super) mod test_installed{
    use super::Installed;
    thread_local!{static FOUND:std::cell::RefCell<Vec<Installed>>=const{std::cell::RefCell::new(Vec::new())};}
    pub fn get()->Vec<Installed>{FOUND.with_borrow(Clone::clone)}
    pub fn set(found:Vec<Installed>){FOUND.set(found);}
}
/// [`pin_runtime_path`] for the agent whose executable is `binary`. Scripts installed by a
/// Node version manager need the `node` beside them.
pub(super) fn pin_agent_path(environment:&mut Vec<(String,String)>,tool:Tool,binary:Option<&str>)->anyhow::Result<()>{
    let mut extra=runtime_dirs();
    if matches!(tool,Tool::Other(_)) {
        extra.extend(binary.and_then(|binary|Path::new(binary).parent()).map(Path::to_path_buf));
        extra.extend(agent_dirs());
    }
    pin_path(environment,&extra)
}
/// Pin the GUI/shell caller's search path before the persistent daemon can supply a different one.
/// Preserve its priority; only append the same installed fallback directories used to find the CLI.
pub(super) fn pin_runtime_path(environment: &mut Vec<(String,String)>) -> anyhow::Result<()> {
    pin_path(environment,&runtime_dirs())
}
fn pin_path(environment: &mut Vec<(String,String)>, extra: &[PathBuf]) -> anyhow::Result<()> {
    let index=environment.iter().position(|(key,_)| if cfg!(windows) {key.eq_ignore_ascii_case("PATH")} else {key=="PATH"});
    let inherited=index.map(|i|std::ffi::OsString::from(&environment[i].1)).or_else(||std::env::var_os("PATH")).unwrap_or_default();
    let value=runtime_path(&inherited,extra)?.to_string_lossy().into_owned();
    if let Some(index)=index {environment[index].1=value;} else {environment.push(("PATH".into(),value));}
    Ok(())
}

pub fn prepare(tool:Tool,context:&str,request:&str)->Result<Prepared,String>{
    let program=tool.program();
    let binary=cli(tool).ok_or_else(||kiln_common::trf!("{program}을 찾을 수 없습니다. 설치 후 다시 시작해 주세요."))?;
    prepare_in(&kiln_common::paths::config_dir().join("agent-requests"),&binary,context,request)
}
fn prepare_in(dir:&Path,binary:&Path,context:&str,request:&str)->Result<Prepared,String>{
    if request.trim().is_empty(){return Err(kiln_common::i18n::tr("요청을 입력해 주세요.").into());}
    if request.chars().count()>MAX_REQUEST_CHARS{return Err(kiln_common::i18n::tr("요청은 32,000자 이내로 입력해 주세요.").into());}
    let payload=format!("{context}\n## 사용자 요청\n{request}");
    if payload.contains('\0') || payload.len()>MAX_PAYLOAD_BYTES {return Err(kiln_common::i18n::tr("요청과 저장소 정보가 너무 큽니다. 요청을 나누어 시작해 주세요.").into());}
    // The shell starts in the workspace, which need not be the GUI process cwd.
    let dir=std::path::absolute(dir).map_err(|e|kiln_common::trf!("요청 폴더를 확인할 수 없습니다: {e}"))?;
    let binary=std::path::absolute(binary).map_err(|e|kiln_common::trf!("에이전트 경로를 확인할 수 없습니다: {e}"))?;
    let mut builder=fs::DirBuilder::new();builder.recursive(true);
    #[cfg(unix)]{use std::os::unix::fs::DirBuilderExt;builder.mode(0o700);}
    builder.create(&dir).map_err(|e|kiln_common::trf!("요청을 보관할 수 없습니다: {e}"))?;
    let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let path=dir.join(format!("request-{now}-{}-{}.md",std::process::id(),SEQUENCE.fetch_add(1,Ordering::Relaxed)));
    let mut options=fs::OpenOptions::new();options.write(true).create_new(true);
    #[cfg(unix)]{use std::os::unix::fs::OpenOptionsExt;options.mode(0o600);}
    let result=(||{let mut file=options.open(&path)?;file.write_all(payload.as_bytes())?;file.sync_all()})();
    if let Err(error)=result{let _=fs::remove_file(&path);return Err(kiln_common::trf!("요청을 저장할 수 없습니다: {error}"));}
    // The durable request remains available to an explicitly retried launch after restart.
    #[cfg(not(windows))]
    let command=format!("/bin/sh -c {}",quote(&format!("request=$(/bin/cat {} && printf .) && exec {} \"${{request%.}}\"",quote(&path.to_string_lossy()),quote(&binary.to_string_lossy()))));
    #[cfg(windows)]
    let command={
        use base64::Engine;
        let ps_quote=|s:&str|format!("'{}'",s.replace('\'',"''"));
        let script=format!("& {} (Get-Content -LiteralPath {} -Raw -Encoding UTF8)",ps_quote(&binary.to_string_lossy()),ps_quote(&path.to_string_lossy()));
        let bytes:Vec<u8>=script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        format!("powershell.exe -NoProfile -EncodedCommand {}",base64::engine::general_purpose::STANDARD.encode(bytes))
    };
    let line=request.lines().find(|line|!line.trim().is_empty()).unwrap_or(request).trim();
    let mut title:String=line.chars().take(40).collect();if line.chars().count()>40{title.push('…');}
    Ok(Prepared{command,title,request_path:path,request_offset:context.len()+"\n## 사용자 요청\n".len()})
}

/// The program and leading arguments that run the agent CLI `binary`. On Windows an npm
/// `.cmd` launcher is replaced by what it starts (Node with the package script, or a native
/// executable), since batch files refuse arguments that span lines.
pub(super) fn launcher(binary:&Path)->(PathBuf,Vec<std::ffi::OsString>){
    #[cfg(windows)]
    if let Some(found)=npm_launcher(binary){return found;}
    (binary.to_path_buf(),Vec::new())
}

#[cfg(windows)]
fn npm_launcher(binary:&Path)->Option<(PathBuf,Vec<std::ffi::OsString>)>{
    let extension=binary.extension()?.to_string_lossy().to_ascii_lowercase();
    if extension!="cmd" && extension!="bat" {return None;}
    let folder=binary.parent()?;
    let target=npm_target(&std::fs::read_to_string(binary).ok()?,folder).filter(|t|t.is_file())?;
    if target.extension().is_some_and(|e|e.eq_ignore_ascii_case("exe")) {return Some((target,Vec::new()));}
    let node=Some(folder.join("node.exe")).filter(|p|p.is_file()).or_else(||kiln_common::paths::find_executable("node",&[]))?;
    Some((node,vec![target.into_os_string()]))
}

/// The file an npm `.cmd` launcher starts: the last `"%dp0%\<path>"` in its text, a path
/// inside the launcher's folder.
#[cfg(any(windows,test))]
fn npm_target(text:&str,folder:&Path)->Option<PathBuf>{
    const MARK:&str="\"%dp0%\\";
    let rest=&text[text.rfind(MARK)?+MARK.len()..];
    let relative=&rest[..rest.find('"')?];
    if relative.split('\\').any(|part|part.is_empty()||part==".."||part.contains(':')) {return None;}
    Some(relative.split('\\').fold(folder.to_path_buf(),|path,part|path.join(part)))
}

#[cfg(test)]
mod launcher_tests{
    use super::*;

    const NPM_SHIM: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n";

    #[test]
    fn an_npm_launcher_names_the_script_it_starts() {
        let folder = Path::new("npm");
        assert_eq!(npm_target(NPM_SHIM, folder), Some(folder.join("node_modules").join("@openai").join("codex").join("bin").join("codex.js")));
        assert_eq!(npm_target("@echo off\r\necho hi\r\n", folder), None);
        assert_eq!(npm_target("\"%dp0%\\..\\evil.js\" %*", folder), None);
    }

    #[cfg(windows)]
    #[test]
    fn an_npm_launcher_runs_its_script_with_node_so_requests_can_span_lines() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("node_modules").join("@openai").join("codex").join("bin");
        std::fs::create_dir_all(&script).unwrap();
        std::fs::write(script.join("codex.js"), b"").unwrap();
        std::fs::write(dir.path().join("node.exe"), b"").unwrap();
        std::fs::write(dir.path().join("codex.cmd"), NPM_SHIM).unwrap();
        let (program, lead) = launcher(&dir.path().join("codex.cmd"));
        assert_eq!(program, dir.path().join("node.exe"));
        assert_eq!(lead, vec![std::ffi::OsString::from(script.join("codex.js"))]);
        let native = dir.path().join("claude.exe");
        assert_eq!(launcher(&native), (native.clone(), vec![]));
    }
}

#[cfg(all(test,unix))]
mod tests{
    use super::*;
    #[test]
    fn long_unicode_request_roundtrips_without_shell_expansion(){
        use std::os::unix::fs::PermissionsExt;
        let dir=tempfile::tempdir().unwrap();let binary=dir.path().join("capture agent's input");
        fs::write(&binary,"#!/bin/sh\nprintf '%s' \"$1\" > \"$CAPTURE_FILE\"\n").unwrap();fs::set_permissions(&binary,fs::Permissions::from_mode(0o700)).unwrap();
        let request=format!("프론트와 백엔드를 함께 개선해주세요.\n{}\n' \" $(touch PWNED) `touch PWNED` ; 끝\n\n","한글 요청 ".repeat(1800));
        let context="루트: personal\n- frontend\n- backend";
        let prepared=prepare_in(&dir.path().join("private request's"),&binary,context,&request).unwrap();
        assert!(prepared.command.len()<1024);assert!(!prepared.command.contains("한글"));
        let output=dir.path().join("received");let status=std::process::Command::new("/bin/sh").args(["-c",&prepared.command]).env("CAPTURE_FILE",&output).current_dir(dir.path()).status().unwrap();
        assert!(status.success());assert_eq!(fs::read_to_string(output).unwrap(),format!("{context}\n## 사용자 요청\n{request}"));assert!(!dir.path().join("PWNED").exists());
        let payload=fs::read_dir(dir.path().join("private request's")).unwrap().next().unwrap().unwrap().path();assert_eq!(payload.metadata().unwrap().permissions().mode()&0o777,0o600);
    }
    #[test]
    fn relative_executable_and_config_paths_survive_workspace_cwd() {
        use std::os::unix::fs::PermissionsExt;
        let dir=tempfile::tempdir_in(".").unwrap();
        let relative=PathBuf::from(dir.path().file_name().unwrap());
        let binary=relative.join("agent");
        fs::write(&binary,"#!/bin/sh\nprintf '%s' \"$1\" > \"$CAPTURE_FILE\"\n").unwrap();
        fs::set_permissions(&binary,fs::Permissions::from_mode(0o700)).unwrap();
        let requests=relative.join("requests");
        assert!(requests.is_relative());assert!(binary.is_relative());
        let prepared=prepare_in(&requests,&binary,"parent workspace","front and back").unwrap();
        let workspace=tempfile::tempdir().unwrap();let output=workspace.path().join("captured");
        let status=std::process::Command::new("/bin/sh").args(["-c",&prepared.command])
            .current_dir(workspace.path()).env("CAPTURE_FILE",&output).status().unwrap();
        assert!(status.success());assert_eq!(fs::read_to_string(output).unwrap(),"parent workspace\n## 사용자 요청\nfront and back");
    }

    #[test]
    fn invalid_request_never_creates_a_launch_artifact(){
        let dir=tempfile::tempdir().unwrap();let requests=dir.path().join("requests");
        for request in [" ".to_owned(),"가".repeat(MAX_REQUEST_CHARS+1),"bad\0input".into()]{assert!(prepare_in(&requests,Path::new("/bin/echo"),"context",&request).is_err());}
        assert!(!requests.exists());
    }
}

#[cfg(test)] mod runtime_path_tests {
 use super::*;
 #[test] fn runtime_search_preserves_priority_and_appends_installed_fallbacks_once() {
  let root=tempfile::tempdir().unwrap();let first=root.path().join("existing path");let fallback=root.path().join("runtime bin");fs::create_dir(&first).unwrap();fs::create_dir(&fallback).unwrap();
  let original=std::env::join_paths([&first]).unwrap();let missing=root.path().join("absent");
  let merged=runtime_path(&original,&[first.clone(),missing,fallback.clone(),fallback.clone()]).unwrap();assert_eq!(std::env::split_paths(&merged).collect::<Vec<_>>(),[first.clone(),fallback.clone()]);assert_eq!(runtime_path(&merged,&[fallback]).unwrap(),merged);
 }
 #[test] fn explicit_profile_path_is_pinned_without_replacing_its_priority() {
  let original=std::env::join_paths([PathBuf::from("profile bin")]).unwrap().to_string_lossy().into_owned();
  let mut environment=vec![("PROFILE_MARKER".into(),"unchanged".into()),("PATH".into(),original)];
  pin_runtime_path(&mut environment).unwrap();
  assert_eq!(std::env::split_paths(&environment[1].1).next().unwrap(),PathBuf::from("profile bin"));
  assert_eq!(environment[0],("PROFILE_MARKER".into(),"unchanged".into()));
  let pinned=environment.clone();pin_runtime_path(&mut environment).unwrap();assert_eq!(environment,pinned);
 }
 #[cfg(unix)] #[test] fn non_login_hook_finds_node_from_the_same_runtime_path_as_its_agent() {
  use std::os::unix::fs::PermissionsExt;
  let root=tempfile::tempdir().unwrap();let bin=root.path().join("runtime");fs::create_dir(&bin).unwrap();let node=bin.join("node");fs::write(&node,"#!/bin/sh\nprintf 'owned-hook-node-ok'\n").unwrap();fs::set_permissions(&node,fs::Permissions::from_mode(0o700)).unwrap();
  let path=runtime_path(std::ffi::OsStr::new("/usr/bin:/bin"),&[bin]).unwrap();let output=std::process::Command::new("/bin/sh").args(["-c","node"]).env_clear().env("PATH",path).output().unwrap();assert!(output.status.success());assert_eq!(output.stdout,b"owned-hook-node-ok");
 }
}

#[cfg(all(test,unix))]
mod agent_tests{
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    fn install(dir:&Path,name:&str,script:&str){
        fs::create_dir_all(dir).unwrap();
        let path=dir.join(name);
        fs::write(&path,format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path,fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[test]
    fn the_daemon_recognizes_every_agent_process(){
        let mut known=kiln_proto::AGENT_PROCESSES.to_vec();
        for &process in &known {assert!(Tool::from_process(process).is_some(),"{process}");}
        let mut expected=Tool::every().map(Tool::program).collect::<Vec<_>>();
        expected.push("kiro-cli-chat");
        known.sort_unstable();expected.sort_unstable();
        assert_eq!(known,expected);
    }
    #[test]
    fn the_migration_tool_named_goose_is_not_the_agent(){
        let root=tempfile::tempdir().unwrap();
        let (first,second)=(root.path().join("go"),root.path().join("local"));
        install(&first,"goose","echo 'goose version: v3.24.1'");
        assert_eq!(agent_in("goose",std::slice::from_ref(&first)),None);
        install(&second,"goose","echo ' 1.9.0'");
        assert_eq!(agent_in("goose",&[first,second.clone()]),Some(second.join("goose")));
    }
    #[test]
    fn an_agent_opens_in_the_gui_only_with_what_it_needs_there(){
        let root=tempfile::tempdir().unwrap();
        let dirs=[root.path().to_path_buf()];
        for name in ["opencode","amp","crush"] {install(root.path(),name,"");}
        let gui=|agent|scan(&dirs).into_iter().find(|found|found.agent==agent).map(|found|found.gui);
        assert_eq!([gui(Agent::OpenCode),gui(Agent::Amp),gui(Agent::Crush),gui(Agent::Qwen)],[Some(true),Some(false),Some(false),None]);
        install(root.path(),"amp-acp","");
        assert_eq!(gui(Agent::Amp),Some(true));
        // A request goes where the agent can receive it.
        assert!(!opens_gui(Tool::Other(Agent::Crush),true,false));
        assert!(!opens_gui(Tool::Other(Agent::OpenCode),false,true));
        assert!(opens_gui(Tool::Other(Agent::Kimi),false,true));
        assert!(!opens_gui(Tool::Claude,false,true));
    }
}
