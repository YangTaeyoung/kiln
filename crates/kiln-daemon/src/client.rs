//! 데몬 클라이언트. GUI 와 CLI 가 공유한다.

use crate::transport::{self, Conn};
use crossbeam_channel::{Receiver, Sender, unbounded};
use kiln_proto::*;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub struct Client {
    tx: Sender<ClientMsg>,
    pub rx: Receiver<ServerMsg>,
    next_req: Arc<AtomicU32>,
    pub server_build: String,
    pub server_pid: u32,
    pub can_upgrade: bool,
}

/// Events that need immediate UI handling are separate from output-only frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyKind { Frame, Status, Event }
pub type Notify = Arc<dyn Fn(NotifyKind) + Send + Sync>;

impl Client {
    /// 연결 후 Hello 를 주고받는다. `notify` 는 서버 메시지가 도착할 때마다 호출된다.
    pub fn connect(socket: &str, notify: Option<Notify>) -> std::io::Result<Client> {
        let Conn { mut reader, mut writer } = transport::connect(socket)?;
        write_msg(&mut writer, &ClientMsg::Hello { proto: PROTO_VERSION, build: crate::build_id().into(), client: "kiln".into() })?;
        let hello: ServerMsg = read_msg(&mut reader)?.ok_or_else(|| std::io::Error::other("daemon closed"))?;
        let (server_build, server_pid, can_upgrade) = match hello {
            ServerMsg::Hello { proto, build, pid, can_upgrade } => {
                if proto != PROTO_VERSION {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{PROTO_MISMATCH}: daemon {proto}, client {PROTO_VERSION}")));
                }
                (build, pid, can_upgrade)
            }
            other => return Err(std::io::Error::other(format!("unexpected hello: {other:?}"))),
        };
        let (tx, out_rx) = unbounded::<ClientMsg>();
        let (in_tx, rx) = unbounded::<ServerMsg>();
        std::thread::Builder::new().name("kiln-client-w".into()).spawn(move || {
            let mut buf = Vec::new();
            while let Ok(m) = out_rx.recv() {
                buf.clear();
                buf.extend_from_slice(&encode(&m));
                while let Ok(more) = out_rx.try_recv() {
                    buf.extend_from_slice(&encode(&more));
                    if buf.len()>=1<<20 {break;}
                }
                if writer.write_all(&buf).and_then(|_| writer.flush()).is_err() {
                    break;
                }
            }
        })?;
        std::thread::Builder::new().name("kiln-client-r".into()).spawn(move || {
            while let Ok(Some(m)) = read_msg::<_, ServerMsg>(&mut reader) {
                let kind = match &m {
                    ServerMsg::Frame(_) => NotifyKind::Frame,
                    ServerMsg::SessionUpdated(_) | ServerMsg::SessionTelemetry { .. } | ServerMsg::TerminalHealth { .. } => NotifyKind::Status,
                    _ => NotifyKind::Event,
                };
                if in_tx.send(m).is_err() {
                    break;
                }
                if let Some(n) = &notify {
                    n(kind);
                }
            }
            drop(in_tx);
            if let Some(n) = &notify {
                n(NotifyKind::Event);
            }
        })?;
        Ok(Client { tx, rx, next_req: Arc::new(AtomicU32::new(1)), server_build, server_pid, can_upgrade })
    }

    /// 데몬이 없으면 `exe daemon` 을 분리 실행한 뒤 연결한다.
    /// 프로토콜 버전이 다른 데몬이면 `exe` 로 업그레이드시킨 뒤 연결한다.
    pub fn connect_or_spawn(socket: &str, exe: &Path, notify: Option<Notify>) -> anyhow::Result<Client> {
        match Client::connect(socket, notify.clone()) {
            Ok(c) => return Ok(c),
            Err(e) if is_proto_mismatch(&e) => {
                request_upgrade(socket, exe)?;
            }
            Err(_) if crate::ptyhost::handover_in_progress(socket) => {}
            Err(_) => spawn_daemon(exe, socket)?,
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match Client::connect(socket, notify.clone()) {
                Ok(c) => return Ok(c),
                Err(e) if Instant::now() > deadline => return Err(anyhow::anyhow!("daemon did not start: {e}")),
                Err(_) => std::thread::sleep(Duration::from_millis(30)),
            }
        }
    }

    pub fn send(&self, m: ClientMsg) {
        let _ = self.tx.send(m);
    }

    pub fn next_req(&self) -> u32 {
        self.next_req.fetch_add(1, Ordering::SeqCst)
    }

    /// 요청을 보내고 같은 req 번호의 응답을 기다린다. 다른 메시지는 버린다(CLI 용).
    pub fn request(&self, f: impl FnOnce(u32) -> ClientMsg, timeout: Duration) -> anyhow::Result<ServerMsg> {
        let req = self.next_req();
        self.send(f(req));
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let m = self.rx.recv_timeout(left).map_err(|_| anyhow::anyhow!("timeout waiting for daemon"))?;
            let r = match &m {
                ServerMsg::Sessions { req, .. }
                | ServerMsg::Created { req, .. }
                | ServerMsg::Text { req, .. }
                | ServerMsg::Scrollback { req, .. }
                | ServerMsg::InputState {req,..}
                | ServerMsg::InputAccepted {req,..}
                | ServerMsg::CommandOutput { req, .. }
                | ServerMsg::Error { req, .. }
                | ServerMsg::Pong { req }
                | ServerMsg::TerminalHealth { req, .. }
                | ServerMsg::SearchResult { req, .. } => Some(*req),
                _ => None,
            };
            if r == Some(req) {
                if let ServerMsg::Error { message, .. } = &m {
                    anyhow::bail!("{message}");
                }
                return Ok(m);
            }
        }
    }
}

pub const PROTO_MISMATCH: &str = "protocol mismatch";

pub fn is_proto_mismatch(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::InvalidData && e.to_string().starts_with(PROTO_MISMATCH)
}

/// 버전에 상관없이 인코딩이 고정된 Hello/Upgrade 만 써서 데몬에 업그레이드를 요청한다.
pub fn request_upgrade(socket: &str, exe: &Path) -> std::io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let Conn { mut reader, mut writer } = transport::connect_control(socket, deadline)?;
    write_msg(&mut writer, &ClientMsg::Hello { proto: PROTO_VERSION, build: crate::build_id().into(), client: "kiln-upgrade".into() })?;
    let hello = read_upgrade_reply(&mut reader)?.ok_or_else(|| std::io::Error::other("daemon closed"))?;
    match hello {
        ServerMsg::Hello { can_upgrade: true, .. } => {
            write_msg(&mut writer, &ClientMsg::Upgrade { req: 0, exe: exe.to_string_lossy().into_owned() })?;
            // Keep failure replies: a cancelled handover closes only this
            // control connection and must not be reported as a successful swap.
            loop {
                match read_upgrade_reply(&mut reader)? {
                    None => return Ok(()),
                    Some(ServerMsg::Error { req: 0, message }) => {
                        return Err(std::io::Error::other(message));
                    }
                    Some(_) => {}
                }
            }
        }
        ServerMsg::Hello { .. } => Err(std::io::Error::other("daemon cannot upgrade in place")),
        _ => Err(std::io::Error::other("unexpected hello")),
    }
}

/// Only EOF before the first header byte is a clean handover boundary. Keep
/// the common payload decoder, but reject a truncated upgrade-control header.
fn read_upgrade_reply<R: std::io::Read>(reader: &mut R) -> std::io::Result<Option<ServerMsg>> {
    let mut header = [0; 4];
    if reader.read(&mut header[..1])? == 0 { return Ok(None); }
    reader.read_exact(&mut header[1..])?;
    read_msg(&mut std::io::Read::chain(std::io::Cursor::new(header), reader))
}

#[cfg(test)]
mod upgrade_reply_tests {
    use super::*;
    use crate::transport::Listener;

    fn run_reply(messages: Vec<ServerMsg>) -> std::io::Result<()> {
        run_wire_reply(messages.iter().flat_map(encode).collect())
    }

    fn run_wire_reply(bytes: Vec<u8>) -> std::io::Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("upgrade.sock");
        let listener = Listener::bind(socket.to_str().unwrap()).unwrap();
        let server = std::thread::spawn(move || {
            let Conn { mut reader, mut writer } = listener.accept().unwrap();
            assert!(matches!(read_msg::<_, ClientMsg>(&mut reader).unwrap(),
                Some(ClientMsg::Hello { client, .. }) if client == "kiln-upgrade"));
            write_msg(&mut writer, &ServerMsg::Hello {
                proto: PROTO_VERSION, build: "0.2.15-fixture".into(),
                pid: 123, can_upgrade: true,
            }).unwrap();
            assert!(matches!(read_msg::<_, ClientMsg>(&mut reader).unwrap(),
                Some(ClientMsg::Upgrade { req: 0, exe }) if exe == "/fixture/kiln"));
            writer.write_all(&bytes).unwrap();
            writer.flush().unwrap();
        });
        let result = request_upgrade(socket.to_str().unwrap(), Path::new("/fixture/kiln"));
        server.join().unwrap();
        result
    }

    #[test]
    fn a_rejected_daemon_upgrade_returns_the_failure_instead_of_success() {
        let error = run_reply(vec![ServerMsg::Error {
            req: 0, message: "upgrade failed: input delivery incomplete; sessions retained".into(),
        }]).unwrap_err();
        assert!(error.to_string().contains("input delivery incomplete"));
    }

    #[test]
    fn an_announced_handover_can_close_its_control_connection() {
        run_reply(vec![ServerMsg::Upgrading]).unwrap();
    }

    #[test]
    fn a_truncated_upgrade_header_is_not_a_successful_handover() {
        let error = run_wire_reply(vec![32, 0]).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn rejection_after_an_upgrade_announcement_still_returns_the_failure() {
        let error = run_reply(vec![ServerMsg::Upgrading, ServerMsg::Error {
            req: 0, message: "upgrade failed: owned pause timeout".into(),
        }]).unwrap_err();
        assert!(error.to_string().contains("owned pause timeout"));
    }

    #[derive(Clone, Copy)]
    enum Stall { Hello, Upgrade, HeaderAfterSlowHello, BodyAfterProgress, Write }

    fn stalled_control_request(stall: Stall) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("deadline.sock");
        let listener = Listener::bind(socket.to_str().unwrap()).unwrap();
        let (release, hold) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let Conn { mut reader, mut writer } = listener.accept().unwrap();
            assert!(matches!(read_msg::<_, ClientMsg>(&mut reader).unwrap(), Some(ClientMsg::Hello { .. })));
            if !matches!(stall, Stall::Hello) {
                // A new five-second budget after Hello would exceed the
                // protocol-wide deadline in the partial-header case.
                if matches!(stall, Stall::HeaderAfterSlowHello) {
                    std::thread::sleep(Duration::from_secs(2));
                }
                write_msg(&mut writer, &ServerMsg::Hello {
                    proto: PROTO_VERSION, build: "0.2.15-fixture".into(),
                    pid: 123, can_upgrade: true,
                }).unwrap();
                if !matches!(stall, Stall::Write) {
                    assert!(matches!(read_msg::<_, ClientMsg>(&mut reader).unwrap(), Some(ClientMsg::Upgrade { req: 0, .. })));
                }
                match stall {
                    Stall::HeaderAfterSlowHello => {
                        writer.write_all(&[32, 0]).unwrap();
                        writer.flush().unwrap();
                    }
                    Stall::BodyAfterProgress => {
                        let frame = encode(&ServerMsg::Error {
                            req: 0, message: "owned incomplete error frame".into(),
                        });
                        writer.write_all(&frame[..5]).unwrap();
                        writer.flush().unwrap();
                        std::thread::sleep(Duration::from_secs(2));
                        writer.write_all(&frame[5..6]).unwrap();
                        writer.flush().unwrap();
                    }
                    _ => {}
                }
            }
            // This watchdog closes only the owned peer if the old blocking
            // implementation never observes its advertised five-second limit.
            // Keep both halves alive so Windows cannot see a premature EOF.
            let _ = hold.recv_timeout(Duration::from_secs(8));
            drop((reader, writer));
        });
        // An oversized, nonexistent helper name fills this owned socket's
        // send buffer; request_upgrade never executes the helper itself.
        let exe = if matches!(stall, Stall::Write) {
            std::path::PathBuf::from(format!("/fixture/{}", "x".repeat(16 * 1024 * 1024)))
        } else {
            std::path::PathBuf::from("/fixture/kiln")
        };
        let started = Instant::now();
        let result = request_upgrade(socket.to_str().unwrap(), &exe);
        let elapsed = started.elapsed();
        let _ = release.send(());
        server.join().unwrap();
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(elapsed >= Duration::from_millis(4500), "deadline expired too early: {elapsed:?}");
        assert!(elapsed < Duration::from_millis(6500), "five-second protocol deadline was not enforced: {elapsed:?}");
    }

    #[test]
    fn stalled_hello_obeys_the_five_second_protocol_deadline() {
        stalled_control_request(Stall::Hello);
    }

    #[test]
    fn stalled_upgrade_reply_obeys_the_five_second_protocol_deadline() {
        stalled_control_request(Stall::Upgrade);
    }

    #[test]
    fn partial_header_shares_the_deadline_with_a_slow_hello() {
        stalled_control_request(Stall::HeaderAfterSlowHello);
    }

    #[test]
    fn partial_frame_progress_does_not_extend_the_protocol_deadline() {
        stalled_control_request(Stall::BodyAfterProgress);
    }

    #[test]
    fn blocked_upgrade_write_obeys_the_protocol_deadline() {
        stalled_control_request(Stall::Write);
    }
}

pub fn daemon_log_path(socket: &str) -> std::path::PathBuf {
    let p = Path::new(socket);
    if p.is_absolute() {
        p.with_file_name("daemon.log")
    } else {
        std::env::temp_dir().join("kiln-daemon.log")
    }
}

/// The console `kiln` executable that runs the CLI, the daemon and other helpers for the
/// executable at `current`: `bin/kiln` under an installed GUI, a sibling `kiln` in a build
/// folder, or `current` itself.
pub fn cli_executable(current: &Path) -> std::path::PathBuf {
    let name = format!("kiln{}", std::env::consts::EXE_SUFFIX);
    let Some(dir) = current.parent() else { return current.to_path_buf() };
    let installed = dir.join("bin").join(&name);
    if installed.is_file() {
        return installed;
    }
    let is_cli = current.file_name().is_some_and(|file| file.to_string_lossy().eq_ignore_ascii_case(&name));
    let sibling = dir.join(&name);
    if !is_cli && sibling.is_file() {
        return sibling;
    }
    current.to_path_buf()
}

/// `exe daemon` 을 현재 프로세스와 분리해 실행한다.
pub fn spawn_daemon(exe: &Path, socket: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    let exe_copy = daemon_copy(exe);
    #[cfg(windows)]
    let exe: &Path = exe_copy.as_deref().unwrap_or(exe);
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["daemon", "--socket", socket]).env("KILN_SOCKET", socket);
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
    let log = daemon_log_path(socket);
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match std::fs::OpenOptions::new().create(true).append(true).open(&log) {
        Ok(f) => {
            cmd.stderr(f);
        }
        Err(_) => {
            cmd.stderr(std::process::Stdio::null());
        }
    }
    spawn_detached(&mut cmd)
}

/// Windows 는 실행 중인 exe 를 덮어쓸 수 없으므로 데몬을 빌드별 복사본에서 실행한다.
/// 설치된 kiln.exe 는 잠기지 않아 업데이트로 교체할 수 있다.
#[cfg(windows)]
pub fn daemon_copy(exe: &Path) -> Option<std::path::PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from)?.join("Kiln").join("daemon");
    std::fs::create_dir_all(&base).ok()?;
    let target = base.join(format!("kiln-daemon-{}.exe", crate::exe_build_id(exe)));
    if !target.exists() {
        let tmp = target.with_extension("tmp");
        std::fs::copy(exe, &tmp).ok()?;
        std::fs::rename(&tmp, &target).ok()?;
    }
    // 사용 중이 아닌 이전 복사본은 지운다(사용 중이면 삭제가 실패한다).
    if let Ok(rd) = std::fs::read_dir(&base) {
        for e in rd.flatten() {
            if e.path() != target {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    Some(target)
}

/// 현재 프로세스와 분리해 실행한다(Unix: 새 세션, Windows: 콘솔·잡 객체에서 분리).
pub fn spawn_detached(cmd: &mut std::process::Command) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // 두 번 fork 한다: 중간 프로세스는 바로 끝나고 실제 프로세스는 init 의 자식이 된다.
        // 그래서 띄운 쪽이 좀비를 남기지 않고, 종료 여부를 kill(pid, 0) 으로 정확히 알 수 있다.
        // SAFETY: fork 이후 async-signal-safe 함수(setsid, fork, _exit)만 호출한다.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                match libc::fork() {
                    -1 => Err(std::io::Error::last_os_error()),
                    0 => Ok(()),
                    _ => libc::_exit(0),
                }
            });
        }
        let mut child = cmd.spawn()?;
        let _ = child.wait();
        return Ok(());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        // 부모의 표준 핸들(예: 파이프)을 자식이 물려받아 부모 쪽 파이프가 닫히지 않는 것을 막는다.
        // SAFETY: 현재 프로세스의 표준 핸들 플래그만 바꾼다.
        unsafe {
            use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
            use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
            for h in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                let handle = GetStdHandle(h);
                if !handle.is_null() {
                    SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            Ok(child) => {
                std::mem::forget(child);
                return Ok(());
            }
            Err(e) if e.raw_os_error() == Some(5) => {
                // 잡에서 분리할 수 없다(예: SSH 세션). WMI 로 잡 밖에서 만든다.
                if spawn_via_wmi(cmd).is_ok() {
                    return Ok(());
                }
            }
            Err(_) => {}
        }
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        let child = cmd.spawn()?;
        std::mem::forget(child);
        Ok(())
    }
}

/// A PowerShell expression for `text` that uses only ASCII. Windows PowerShell reads standard
/// input in the console code page, and it also ends a string at a typographic quote.
#[cfg(any(windows, test))]
fn ps_text(text: &str) -> String {
    use base64::Engine;
    if text.is_ascii() {
        return format!("'{}'", text.replace('\'', "''"));
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    format!("[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{encoded}'))")
}

/// Win32_Process.Create 로 창과 콘솔 없이 프로세스를 만든다. 호출자의 잡 객체에 속하지 않는다.
#[cfg(windows)]
fn spawn_via_wmi(cmd: &std::process::Command) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    let quote = |s: &str| if s.contains([' ', '\t', '"']) { format!("\"{}\"", s.replace('"', "\\\"")) } else { s.to_string() };
    let mut line = quote(&cmd.get_program().to_string_lossy());
    for a in cmd.get_args() {
        line.push(' ');
        line.push_str(&quote(&a.to_string_lossy()));
    }
    // Win32_Process.Create starts from the user's default environment, so the caller's
    // environment and the command's changes are passed explicitly. Names compare case-insensitively.
    let mut environment: std::collections::BTreeMap<String, (String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .map(|(k, v)| (k.to_uppercase(), (k, v)))
        .collect();
    for (key, value) in cmd.get_envs() {
        let key = key.to_string_lossy().into_owned();
        match value {
            Some(value) => { environment.insert(key.to_uppercase(), (key, value.to_string_lossy().into_owned())); }
            None => { environment.remove(&key.to_uppercase()); }
        }
    }
    let variables: Vec<String> = environment
        .into_values()
        .filter(|(k, v)| !k.is_empty() && !k.starts_with('=') && !k.contains('=') && !v.contains(['\r', '\n']))
        .map(|(k, v)| ps_text(&format!("{k}={v}")))
        .collect();
    let directory = cmd.get_current_dir().map(|d| d.to_string_lossy().into_owned());
    // ShowWindow 0 hides the window and CreateFlags 8 (DETACHED_PROCESS) gives no console.
    // Use only language features and type accelerators here. A cmdlet such as New-CimInstance
    // makes PowerShell search every installed module first, which can take longer than a
    // client waits for a new terminal. The blank line ends the statement on standard input.
    let script = format!(
        "try {{ $s = ([wmiclass]'\\\\.\\root\\cimv2:Win32_ProcessStartup').CreateInstance(); $s.ShowWindow = [uint16]0; $s.CreateFlags = [uint32]8; $s.EnvironmentVariables = [string[]]@({}); $r = ([wmiclass]'\\\\.\\root\\cimv2:Win32_Process').Create({}, {}, $s); if ($null -eq $r) {{ exit 1 }}; exit $r.ReturnValue }} catch {{ exit 1 }}\n\n",
        variables.join(","),
        ps_text(&line),
        directory.map_or_else(|| "$null".to_string(), |d| ps_text(&d)),
    );
    // The script reaches PowerShell on standard input, so environment values never appear in
    // a command line or a file.
    let mut child = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()?;
    child.stdin.take().ok_or_else(|| std::io::Error::other("no PowerShell input"))?.write_all(script.as_bytes())?;
    let status = child.wait()?;
    if status.success() { Ok(()) } else { Err(std::io::Error::other("WMI process create failed")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_process_created_through_wmi_keeps_the_callers_environment() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("env.txt");
        let mut cmd = std::process::Command::new("cmd.exe");
        assert!(!out.to_string_lossy().contains(' '));
        cmd.arg("/c").arg(format!("echo %KILN_WMI_PROBE%>{}", out.display())).env("KILN_WMI_PROBE", "kept-123");
        spawn_via_wmi(&cmd).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !out.exists() {
            assert!(std::time::Instant::now() < deadline, "the WMI process did not run");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(std::fs::read_to_string(&out).unwrap().trim(), "kept-123");
    }

    #[test]
    fn powershell_text_is_ascii_and_cannot_end_its_string_early() {
        assert_eq!(ps_text("it's $x"), "'it''s $x'");
        let text = ps_text("한글 ’; exit 7 #");
        assert!(text.is_ascii() && !text.contains("exit"), "{text}");
    }

    #[cfg(windows)]
    #[test]
    fn a_process_created_through_wmi_keeps_unicode_values_and_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("작업 ’폴더'");
        std::fs::create_dir(&folder).unwrap();
        let value = "한글 ’; exit 7 #' 끝";
        let mut cmd = std::process::Command::new("cmd.exe");
        // With /u, cmd writes the output of its own commands as UTF-16.
        cmd.args(["/u", "/c", "echo %KILN_WMI_PROBE%>out.txt"]).env("KILN_WMI_PROBE", value).current_dir(&folder);
        spawn_via_wmi(&cmd).unwrap();
        let out = folder.join("out.txt");
        let expected: Vec<u8> = format!("{value}\r\n").encode_utf16().flat_map(u16::to_le_bytes).collect();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::fs::read(&out).unwrap_or_default() != expected {
            assert!(std::time::Instant::now() < deadline, "got {:?}", std::fs::read(&out));
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    #[test]
    fn cli_executable_finds_the_console_binary_beside_or_under_the_gui() {
        let ext = std::env::consts::EXE_SUFFIX;
        let installed = tempfile::tempdir().unwrap();
        let gui = installed.path().join(format!("Kiln{ext}"));
        let cli = installed.path().join("bin").join(format!("kiln{ext}"));
        touch(&gui);
        touch(&cli);
        assert_eq!(cli_executable(&gui), cli);
        assert_eq!(cli_executable(&cli), cli);

        let build = tempfile::tempdir().unwrap();
        let app = build.path().join(format!("kiln-app{ext}"));
        let sibling = build.path().join(format!("kiln{ext}"));
        touch(&app);
        touch(&sibling);
        assert_eq!(cli_executable(&app), sibling);
        assert_eq!(cli_executable(&sibling), sibling);

        let alone = tempfile::tempdir().unwrap();
        let only = alone.path().join(format!("kiln-app{ext}"));
        touch(&only);
        assert_eq!(cli_executable(&only), only);
    }
}

/// Build IDs start with a numeric release version; unknown development IDs remain compatible.
fn release_version(build: &str) -> Option<(u64, u64, u64)> {
    let mut parts = build.split('-').next()?.split('.');
    let version = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    parts.next().is_none().then_some(version)
}
pub fn is_downgrade(current: &str, target: &str) -> bool {
    release_version(current).zip(release_version(target)).is_some_and(|(current, target)| target < current)
}
#[cfg(test)]
mod release_version_tests {
    use super::*;
    #[test]
    fn older_helpers_cannot_replace_newer_daemons() {
        assert!(is_downgrade("0.2.12-build", "0.2.8-build"));
        assert!(!is_downgrade("0.2.8-build", "0.2.12-build"));
        assert!(!is_downgrade("0.2.12-old", "0.2.12-new"));
        assert!(!is_downgrade("unknown", "new"));
    }
}

#[cfg(all(test, unix))]
mod upgrade_target_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn old_or_unresponsive_upgrade_targets_are_rejected_before_handover() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("kiln");
        std::fs::write(&exe, "#!/bin/sh\necho 'kiln 0.0.1'\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(validate_upgrade_target(exe.to_str().unwrap()).is_err());
        std::fs::write(&exe, format!("#!/bin/sh\necho 'kiln {}'\n", env!("CARGO_PKG_VERSION"))).unwrap();
        validate_upgrade_target(exe.to_str().unwrap()).unwrap();
        std::fs::write(&exe, "#!/bin/sh\nexec /bin/sleep 30\n").unwrap();
        let started=Instant::now();
        assert!(validate_upgrade_target(exe.to_str().unwrap()).is_err());
        assert!(started.elapsed() < Duration::from_secs(4));
    }
}

/// Validate before pausing readers or transferring terminal ownership.
/// Probing the helper runs only on an explicit upgrade, never on a GUI frame.
pub(crate) fn validate_upgrade_target(exe: &str) -> anyhow::Result<()> {
    use std::io::Read;
    use anyhow::Context;
    use std::process::{Command, Stdio};
    let mut command = Command::new(exe);
    command.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)] {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        if let Some(status) = child.try_wait()? { break status; }
        if Instant::now() >= deadline {
            let _ = child.kill(); let _ = child.wait();
            anyhow::bail!("upgrade helper version probe timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    anyhow::ensure!(status.success(), "upgrade helper version probe failed");
    let mut bytes = Vec::new();
    child.stdout.take().context("missing upgrade helper output")?.take(4096).read_to_end(&mut bytes)?;
    let output = String::from_utf8(bytes)?;
    let target = output.trim().strip_prefix("kiln ").context("unrecognized upgrade helper")?;
    anyhow::ensure!(release_version(target).is_some(), "unrecognized upgrade helper version");
    anyhow::ensure!(!is_downgrade(env!("CARGO_PKG_VERSION"), target), "refusing to replace daemon with an older helper");
    Ok(())
}
