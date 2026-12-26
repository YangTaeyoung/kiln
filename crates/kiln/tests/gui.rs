//! GUI 를 헤드리스로 띄워 실제 데몬과 연결된 상태에서 입력·분할·스냅샷을 검증한다.

use kiln_common::paths::Canonical;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use kiln::app::KilnApp;
use std::path::PathBuf;
use std::time::{Duration, Instant};

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Public README image: real renderer and isolated PTYs, entirely synthetic text.
#[test]
#[ignore = "regenerates the public documentation screenshot"]
fn public_workspace_preview() {
    use kiln::app::Action;
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let (base,proj)=setup("public-preview");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {fn drop(&mut self){shutdown(&self.0);}}
    let _cleanup=Cleanup(base.clone());
    use_posix_shell(&base);
    let mut h=Harness::builder().with_size([1440.0,860.0]).wgpu().build_eframe(|cc|{
        let mut app=KilnApp::new(&cc.egui_ctx,Some(proj.clone()));app.debug_set_sidebar_width(248.0);app
    });
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some()));
    h.state_mut().debug_begin_project_rename("Acme workspace");h.run_steps(2);
    h.key_press(egui::Key::Enter);h.run_steps(2);
    let client=kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(),None).unwrap();
    let samples=[
        ("Connect the frontend and API","running","\x1b[1;36mACME / CHECKOUT\x1b[0m\n\nConnect the checkout page to the payments API.\nKeep the frontend and backend contract aligned.\n\n\x1b[90mWorkspace\x1b[0m\n  apps/web       React + TypeScript\n  services/api   Go\n  packages/ui    Shared components\n\n\x1b[32m✓\x1b[0m Read workspace instructions\n\x1b[32m✓\x1b[0m Compare request and response types\n\x1b[32m✓\x1b[0m Add payment validation\n\n\x1b[36mWorking on error handling…\x1b[0m\n\n  services/api/payment/handler.go\n  apps/web/src/checkout.tsx\n\n"),
        ("Review the integration tests","waiting","\x1b[1;36mINTEGRATION REVIEW\x1b[0m\n\nChecked the checkout flow across both repositories.\n\n\x1b[32mPASS\x1b[0m  successful payment\n\x1b[32mPASS\x1b[0m  invalid card details\n\x1b[32mPASS\x1b[0m  network retry\n\x1b[32mPASS\x1b[0m  duplicate submission\n\n\x1b[90m24 tests passed · 0 failed\x1b[0m\n\nThe API and frontend agree on the error response.\n\n\x1b[33mOne decision needs your input\x1b[0m\nShould a timed-out payment retry automatically,\nor ask the customer to try again?\n\n")
    ];
    for (i,(title,state,body)) in samples.iter().enumerate() {
        if i>0 {h.key_press_modifiers(cmd(),egui::Key::D);assert!(pump_until(&mut h,10,|h|h.state().debug_pane_count()==2&&h.state().debug_focused_session().is_some()));}
        let sid=h.state().debug_focused_session().unwrap();
        let path=base.join(format!("demo-{i}.sh"));
        let text=format!("\x1b[2J\x1b[H\x1b]0;{title}\x07\x1b]777;kiln-agent;{state}\x07{body}");
        std::fs::write(&path,format!("printf '%s' '{}'\nsleep 120\n",text.replace('\'',"'\\''"))).unwrap();
        client.send(kiln_proto::ClientMsg::Input{session:sid,data:format!("sh '{}'\r",path.display()).into_bytes()});
        assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some_and(|s|s.contains(if i==0{"Working on error"}else{"One decision"}))));
    }
    h.state_mut().debug_queue_action(Action::RevealPane(1));h.run_steps(5);
    let out=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/images");std::fs::create_dir_all(&out).unwrap();
    h.render().unwrap().save(out.join("workspace.png")).unwrap();
}

/// A POSIX shell for terminal fixtures: `/bin/<name>` on Unix and Git for Windows'
/// `bin\\<name>.exe` on Windows, found from the `git` on PATH (`cmd\\git.exe`, or
/// `mingw64\\bin\\git.exe` and the like inside Git Bash).
fn posix_shell(name: &str) -> String {
    #[cfg(unix)]
    return format!("/bin/{name}");
    #[cfg(windows)]
    {
        let git = kiln_common::paths::find_executable("git", &[]).expect("Git for Windows");
        let shell = git.ancestors().skip(1).map(|dir| dir.join("bin").join(format!("{name}.exe"))).find(|path| path.is_file());
        shell.expect("Git for Windows bin folder").to_string_lossy().into_owned()
    }
}

/// Makes `posix_shell("sh")` the terminal shell for apps created with this configuration.
fn use_posix_shell(base: &std::path::Path) {
    #[cfg(windows)]
    std::fs::write(base.join("cfg/state.json"), serde_json::json!({"settings": {"shell": posix_shell("sh")}}).to_string()).unwrap();
    #[cfg(unix)]
    {
        let _ = base;
        // SAFETY: tests that change the shell hold the SERIAL lock.
        unsafe { std::env::set_var("SHELL", "/bin/sh") };
    }
}

/// A command that keeps running in `posix_shell` and the process name it shows: Windows
/// uses a native program because MSYS programs are not descendants of the shell there.
fn long_running(seconds: u32) -> (String, &'static str) {
    if cfg!(windows) { (format!("ping -n {seconds} 127.0.0.1 >/dev/null"), "ping") } else { (format!("sleep {seconds}"), "sleep") }
}

fn setup(tag: &str) -> (PathBuf, PathBuf) {
    #[cfg(unix)]
    let base = PathBuf::from(format!("/tmp/kg-{}-{tag}", std::process::id()));
    #[cfg(windows)]
    let base = std::env::temp_dir().join(format!("kg-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("cfg")).unwrap();
    // Own the physical fixture root before passing it to nofollow runtime I/O.
    let base = base.canonical().unwrap();
    std::fs::create_dir_all(base.join("proj/src")).unwrap();
    std::fs::write(base.join("proj/src/main.rs"), "fn main() {\n    println!(\"hi\");\n}\n").unwrap();
    std::fs::write(base.join("proj/README.md"), "# proj\n").unwrap();
    let git = |args: &[&str]| {
        std::process::Command::new("git").args(args).current_dir(base.join("proj")).output().unwrap();
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["-c", "user.email=t@t", "-c", "user.name=t", "add", "."]);
    git(&["-c", "user.email=t@t", "-c", "user.name=t", "-c", "commit.gpgsign=false", "commit", "-qm", "init"]);
    std::fs::write(base.join("proj/src/lib.rs"), "pub fn add(a: i32, b: i32) -> i32 { a + b }\n").unwrap();
    // SAFETY: 테스트 시작 시 단일 스레드에서 설정한다.
    unsafe {
        std::env::set_var("KILN_SOCKET", base.join("d.sock"));
        std::env::set_var("KILN_CONFIG_DIR", base.join("cfg"));
        std::env::set_var("KILN_ACCOUNTS_SANDBOX", base.join("accounts"));
        std::env::set_var("KILN_EXE", env!("CARGO_BIN_EXE_kiln"));
        std::env::set_var("KILN_NO_AUTO_UPGRADE", "1");
        std::env::set_var("KILN_DB_NO_KEYCHAIN", "1");
    }
    (base.clone(), base.join("proj"))
}

/// 실제 셸 출력(시각, pid, 임시 경로)이 들어가므로 비교하지 않고 검토용 PNG 로 저장한다.
fn save_shot(h: &mut Harness<'_, KilnApp>, name: &str) {
    let img = h.render().expect("render");
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots");
    std::fs::create_dir_all(&dir).unwrap();
    img.save(dir.join(format!("{name}.png"))).unwrap();
}

fn shutdown(base: &std::path::Path) {
    if let Ok(c) = kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(), None) {
        c.send(kiln_proto::ClientMsg::Shutdown);
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(unix)]
#[test]
fn workspace_reopens_the_same_split_with_saved_output_and_directory_after_daemon_shutdown() {
    use kiln_daemon::client::Client;
    use kiln_proto::{ClientMsg, ServerMsg};

    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, project) = setup("workspace-reopen");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) { shutdown(&self.0); }
    }
    let _cleanup = Cleanup(base.clone());
    use_posix_shell(&base);
    let mut h = Harness::builder().with_size([1200.0, 800.0])
        .build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(project.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some()));
    let ctx = h.ctx.clone();
    h.state_mut().debug_split(&ctx, true);
    assert!(pump_until(&mut h, 10, |h| {
        h.state().debug_pane_sessions().len() == 2 && h.state().debug_focused_text().is_some_and(|text| {
            text.lines().any(|line| line.ends_with(['$', '%', '#']))
        })
    }), "wait for the second shell to accept input");

    let socket = base.join("d.sock").to_string_lossy().into_owned();
    let client = Client::connect(&socket, None).unwrap();
    let old_daemon = client.server_pid;
    let session = h.state().debug_focused_session().unwrap();
    let focused = h.state().debug_focused_pane_id();
    let layout = h.state().debug_workspace_panes();
    let list = |client: &Client| {
        let ServerMsg::Sessions { sessions, .. } = client.request(
            |req| ClientMsg::ListSessions { req }, Duration::from_secs(3),
        ).unwrap() else { panic!("missing daemon inventory"); };
        sessions
    };
    let old_shell = list(&client).into_iter().find(|info| info.id == session).unwrap().pid;
    client.send(ClientMsg::Rename { session, name: "Build log".into() });
    client.send(ClientMsg::Input {
        session,
        data: b"cd src && printf x >>../run-count && printf 'OLD_%s\\n' OUTPUT\r".to_vec(),
    });
    let state_file = base.join("cfg/state.json");
    assert!(pump_until(&mut h, 12, |_| {
        let Ok(bytes) = std::fs::read(&state_file) else { return false; };
        let Ok(state) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return false; };
        state["workspaces"][0]["pages"][0]["panes"].as_array().is_some_and(|panes| panes.iter().any(|pane| {
            pane["id"].as_u64() == focused
                && pane["terminal"]["scrollback"].as_str().is_some_and(|text| text.contains("OLD_OUTPUT"))
                && pane["cwd"].as_str().is_some_and(|cwd| PathBuf::from(cwd).ends_with("proj/src"))
        }))
    }), "save the actual previous output and current directory");
    eframe::App::on_exit(h.state_mut());
    drop(h);
    drop(client);
    shutdown(&base);

    let mut h = Harness::builder().with_size([1200.0, 800.0])
        .build_eframe(|cc| KilnApp::new(&cc.egui_ctx, None));
    let client = Client::connect(&socket, None).unwrap();
    assert_ne!(client.server_pid, old_daemon);
    assert!(pump_until(&mut h, 10, |h| {
        h.state().debug_pane_sessions().len() == 2
            && h.state().debug_focused_text().is_some_and(|text| text.contains("OLD_OUTPUT"))
    }), "show the previous text in the original pane without user action");
    assert_eq!(h.state().debug_workspace_panes(), layout);
    assert_eq!(h.state().debug_focused_pane_id(), focused);
    let session = h.state().debug_focused_session().unwrap();
    let sessions = list(&client);
    assert_eq!(sessions.len(), 2);
    let restored = sessions.iter().find(|info| info.id == session).unwrap();
    assert_ne!(restored.pid, old_shell);
    assert_eq!(restored.name.as_deref(), Some("Build log"));
    assert_eq!(
        PathBuf::from(restored.cwd.as_ref().unwrap()).canonicalize().unwrap(),
        project.join("src").canonicalize().unwrap(),
    );
    assert!(pump_until(&mut h, 10, |h| {
        h.output().platform_output.ime.is_some() && h.state().debug_focused_text().is_some_and(|text| {
            text.split_once("OLD_OUTPUT").is_some_and(|(_, after)| {
                after.lines().filter(|line| line.ends_with(['$', '%', '#'])).count() >= 2
            })
        })
    }), "the replacement shell is ready and has keyboard focus");
    h.event(egui::Event::Text("printf 'NEW_%s\\n' OUTPUT".into()));
    assert!(pump_until(&mut h, 10, |h| {
        h.state().debug_focused_text().is_some_and(|text| text.contains("printf 'NEW_%s"))
    }), "the replacement shell echoes keyboard input");
    h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h, 10, |h| {
        h.state().debug_focused_text().is_some_and(|text| text.contains("OLD_OUTPUT") && text.contains("NEW_OUTPUT"))
    }), "restored terminal output: {:?}", h.state().debug_focused_text());
    assert_eq!(std::fs::read_to_string(project.join("run-count")).unwrap(), "x");
}

#[test]
fn console_font_zoom_uses_command_arrows_and_hovered_wheel() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, project) = setup("console-font-zoom");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) { shutdown(&self.0); }
    }
    let _cleanup = Cleanup(base.clone());
    use_posix_shell(&base);
    let mut h = Harness::builder().with_size([1000.0, 700.0])
        .build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(project)));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some()));
    let terminal = h.state().debug_pane_rects()[0].1.center();
    let font_size = |h: &mut Harness<'_, KilnApp>| {
        eframe::App::on_exit(h.state_mut());
        let bytes = std::fs::read(base.join("cfg/state.json")).unwrap();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["settings"]["font_size"].as_f64().unwrap()
    };
    let original = font_size(&mut h);
    h.key_press_modifiers(egui::Modifiers::MAC_CMD, egui::Key::ArrowUp);
    h.run_steps(2);
    assert_eq!(font_size(&mut h), original + 1.0);
    h.event(egui::Event::PointerMoved(terminal));
    h.run_steps(2);
    let wheel = |modifiers, direction| egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, direction),
        modifiers,
        phase: egui::TouchPhase::Move,
    };
    h.event(wheel(egui::Modifiers::MAC_CMD, 1.0));
    h.run_steps(2);
    assert_eq!(font_size(&mut h), original + 2.0);
    h.event(wheel(egui::Modifiers::NONE, -1.0));
    h.key_press(egui::Key::ArrowUp);
    h.run_steps(2);
    assert_eq!(font_size(&mut h), original + 2.0);
    h.key_press_modifiers(egui::Modifiers::MAC_CMD, egui::Key::ArrowDown);
    h.event(wheel(egui::Modifiers::MAC_CMD, -1.0));
    h.run_steps(2);
    assert_eq!(font_size(&mut h), original);
    assert_eq!(h.ctx.zoom_factor(), 1.0, "zoom only changes the terminal font");
}

#[test]
fn custom_theme_selection_reload_and_relaunch_preserve_terminal_sessions() {
    use kiln::app::Action;
    use kiln_common::{Theme, theme};
    use serde_json::json;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("custom-themes");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            shutdown(&self.0);
            theme::load_custom_themes(&self.0.join("missing"));
            Theme::set_current("kiln-dark");
        }
    }
    let _cleanup = Cleanup(base.clone());
    use_posix_shell(&base);
    let dir = base.join("cfg/themes");
    std::fs::create_dir_all(&dir).unwrap();
    let mut ansi = vec!["#112233"; 16];
    ansi[2] = "#43AB6E";
    let mut ocean = json!({"name":"ocean", "label":"Ocean custom", "base":"midnight",
        "colors":{"bg":"#101820", "accent":"#80CBC4"}, "ansi":ansi});
    std::fs::write(dir.join("ocean.json"), ocean.to_string()).unwrap();
    std::fs::write(dir.join("other.json"), json!({"name":"other", "label":"Other custom", "base":"midnight", "colors":{"bg":"#211122"}}).to_string()).unwrap();
    // Startup must load the catalog before resolving the saved selection.
    std::fs::write(base.join("cfg/state.json"), json!({"settings":{"theme":"custom:other", "shell":posix_shell("sh")}}).to_string()).unwrap();
    let render = std::env::var_os("KILN_TEST_RENDER").is_some();
    let builder = Harness::builder().with_size([1100.0, 760.0]);
    let builder = if render { builder.wgpu() } else { builder };
    let mut h = builder.build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| {
        h.state().debug_focused_session().is_some()
            && h.state().debug_focused_text().is_some_and(|text| !text.trim().is_empty())
    }), "custom theme fixture requires a session with actual terminal output");
    assert_eq!(Theme::current().bg, egui::Color32::from_rgb(0x21,0x11,0x22));
    let session = h.state().debug_focused_session();
    h.state_mut().debug_open_settings(0); h.run_steps(3);
    h.get_by_label("Ocean custom").click(); h.run_steps(3);
    assert_eq!(Theme::current().bg, egui::Color32::from_rgb(0x10,0x18,0x20));
    assert_eq!(h.ctx.style_of(egui::Theme::Dark).visuals.hyperlink_color, egui::Color32::from_rgb(0x80,0xcb,0xc4));
    let captures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/reviews");
    if render {
        std::fs::create_dir_all(&captures).unwrap();
        let original = kiln_common::i18n::language();
        for language in kiln_common::i18n::Language::ALL {
            h.state_mut().debug_queue_action(Action::SetLanguage(language)); h.run_steps(3);
            h.render().unwrap().save(captures.join(format!("custom-themes-settings-{}.png", language.code()))).unwrap();
        }
        h.state_mut().debug_queue_action(Action::SetLanguage(original)); h.run_steps(3);
    }
    h.key_press(egui::Key::Escape); h.run_steps(2);
    let session_unchanged = h.state().debug_focused_session() == session;
    let screen = h.state().debug_focused_text();
    let screen_present = screen.is_some();
    let screen_nonempty = screen.as_ref().is_some_and(|text| !text.trim().is_empty());
    assert!(session_unchanged && screen_present && screen_nonempty,
        "custom theme pre-input: session_unchanged={session_unchanged}, screen_present={screen_present}, screen_nonempty={screen_nonempty}");
    h.event(egui::Event::Text("printf '\\033[32mCUSTOM_THEME_MARKER\\033[0m\\n'".into()));
    h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| t.contains("CUSTOM_THEME_MARKER"))));
    let painted_color = |h: &mut Harness<'_, KilnApp>, color: egui::Color32| {
        h.output().shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
            if text.galley.job.text.contains("CUSTOM_THEME_MARKER")
                && text.galley.job.sections.iter().any(|section| section.format.color == color)))
    };
    assert!(pump_until(&mut h, 5, |h| painted_color(h, egui::Color32::from_rgb(0x43,0xab,0x6e))));
    if render { assert!(h.render().unwrap().pixels().filter(|p| p.0[..3] == [0x43,0xab,0x6e]).count() > 10); }
    // Same ID and same base, new palette: existing terminal row caches must change.
    ocean["ansi"][2] = json!("#9D74DD");
    ocean["colors"]["bg"] = json!("#152535");
    std::fs::write(dir.join("ocean.json"), ocean.to_string()).unwrap();
    h.state_mut().debug_open_settings(0); h.run_steps(3);
    h.get_by_label(kiln_common::i18n::tr("다시 읽기")).click(); h.run_steps(3);
    h.key_press(egui::Key::Escape); h.run_steps(3);
    assert_eq!(Theme::current().bg, egui::Color32::from_rgb(0x15,0x25,0x35));
    assert_eq!(h.state().debug_focused_session(), session);
    assert!(painted_color(&mut h, egui::Color32::from_rgb(0x9d,0x74,0xdd)));
    if render {
        let image = h.render().unwrap();
        assert!(image.pixels().filter(|p| p.0[..3] == [0x9d,0x74,0xdd]).count() > 10);
        image.save(captures.join("custom-themes-terminal.png")).unwrap();
    }
    assert!(pump_until(&mut h, 5, |_| {
        std::fs::read(base.join("cfg/state.json")).ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|state| state["settings"]["theme"] == "custom:ocean")
    }));
    drop(h);
    let mut h = Harness::builder().with_size([1100.0, 760.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, None));
    assert_eq!(Theme::current().bg, egui::Color32::from_rgb(0x15,0x25,0x35));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_session() == session));
    // Broken selected files are visible in Settings; repairing and reloading restores selection.
    std::fs::write(dir.join("ocean.json"), "{").unwrap();
    h.state_mut().debug_queue_action(Action::ReloadThemes); h.run_steps(3);
    assert_eq!(Theme::current(), Theme::KILN_DARK);
    assert_eq!(theme::load_errors().len(), 1);
    assert!(Theme::choices().iter().any(|choice| choice.name == "custom:other"));
    std::fs::write(dir.join("ocean.json"), ocean.to_string()).unwrap();
    h.state_mut().debug_queue_action(Action::ReloadThemes); h.run_steps(3);
    assert_eq!(Theme::current().bg, egui::Color32::from_rgb(0x15,0x25,0x35));
    assert!(theme::load_errors().is_empty());
    assert_eq!(h.state().debug_focused_session(), session);
}

#[cfg(unix)]
#[test]
fn linked_resume_stops_the_old_agent_flushes_history_and_reopens_only_the_winner() {
    use std::os::unix::fs::PermissionsExt;
    use kiln::{app::{Action, agent_runtime},};
    use kiln_accounts::Tool;
    use serde_json::json;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("exclusive-handover");
    struct Cleanup(PathBuf, Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for Cleanup { fn drop(&mut self) { shutdown(&self.0); for (key, value) in &self.1 { unsafe { if let Some(value) = value { std::env::set_var(key, value); } else { std::env::remove_var(key); } } } } }
    let _cleanup = Cleanup(base.clone(), ["PATH", "CODEX_HOME", "CLAUDE_CONFIG_DIR"].into_iter().map(|key| (key, std::env::var_os(key))).collect());
    let codex = base.join("codex"); let claude = base.join("claude"); let bin = base.join("bin");
    for dir in [&codex, &claude, &bin] { std::fs::create_dir_all(dir).unwrap(); }
    for tool in Tool::NATIVE {
        let path = bin.join(tool.key());
        std::fs::write(&path, include_str!("fixtures/handover_cli.py")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    unsafe { std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default())); std::env::set_var("CODEX_HOME", &codex); std::env::set_var("CLAUDE_CONFIG_DIR", &claude); }
    let mut h = Harness::builder().with_size([1100.,720.]).wgpu().build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    let manager = h.state().debug_accounts();
    let home = base.join("accounts/home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(home.join(".claude/.credentials.json"), r#"{"claudeAiOauth":{"accessToken":"fixture-only","refreshToken":"fixture-only"}}"#).unwrap();
    std::fs::write(home.join(".claude.json"), json!({"oauthAccount":{"emailAddress":"handover@example.invalid"}}).to_string()).unwrap();
    use base64::Engine;
    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"email":"handover@example.invalid"}"#);
    std::fs::write(home.join(".codex/auth.json"), json!({"tokens":{"id_token":format!("x.{claims}.x"),"access_token":"fixture-only","refresh_token":"fixture-only"}}).to_string()).unwrap();
    for tool in Tool::ACCOUNTS { manager.save_current(tool, "Handover fixture").unwrap(); }
    let endpoint = |tool, key| PathBuf::from(&manager.launch_environment(tool).unwrap().into_iter().find(|(k, _)| k == key).unwrap().1);
    let codex = endpoint(Tool::Codex, "CODEX_HOME"); let claude = endpoint(Tool::Claude, "CLAUDE_CONFIG_DIR");
    unsafe { std::env::set_var("CODEX_HOME", &codex); std::env::set_var("CLAUDE_CONFIG_DIR", &claude); }
    let id = "11111111-1234-1234-1234-123456789abc";
    let path = codex.join("sessions/2026/10/14").join(format!("rollout-{id}.jsonl"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let seed = [json!({"type":"session_meta","payload":{"id":id,"cwd":proj,"cli_version":"0.162.1"}}),
        json!({"type":"event_msg","payload":{"type":"user_message","message":"Remember this conversation","images":[],"local_images":[]}}),
        json!({"type":"response_item","payload":{"type":"message","id":"user-seed","role":"user","content":[{"type":"input_text","text":"Remember this conversation"}]}}),
        json!({"type":"response_item","payload":{"type":"message","id":"assistant-seed","role":"assistant","content":[{"type":"output_text","text":"The initial answer"}]}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"seed"}})];
    std::fs::write(path, seed.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
    h.state_mut().debug_queue_action(Action::ToggleWorkspaceConversationSync(0));
    let launches = || std::fs::read_to_string(base.join("cfg/fixture-launches.jsonl")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).collect::<Vec<_>>();
    assert!(pump_until(&mut h, 20, |_| std::fs::read(base.join("cfg/conversation-sync/native-links.json")).is_ok_and(|b| b.len() > 2)));
    h.key_press(egui::Key::Escape); h.run_steps(3);
    h.state_mut().debug_queue_action(Action::DirectAgent { tool:Tool::Codex, cwd:Some(proj.clone()) });
    assert!(pump_until(&mut h, 25, |_| launches().iter().any(|l| l["tool"] == "codex" && l["resumed"] == true)));
    let codex_record = agent_runtime::record_path(&h.state().debug_focused_launch_spec().unwrap()).unwrap();
    let old_session = h.state().debug_focused_session().unwrap();
    let unrelated = base.join("unrelated"); std::fs::create_dir(&unrelated).unwrap();
    h.state_mut().debug_queue_action(Action::CreateWorkspace { root:unrelated.clone(), name:"Unrelated".into() }); h.run_steps(3);
    h.state_mut().debug_queue_action(Action::DirectAgent { tool:Tool::Claude, cwd:Some(unrelated) });
    assert!(pump_until(&mut h, 10, |_| launches().iter().any(|l| l["unrelated"] == true)));
    let untouched = launches().into_iter().find(|l| l["unrelated"] == true).unwrap();
    h.state_mut().debug_queue_action(Action::SelectWorkspace(0)); h.run_steps(3);
    h.state_mut().debug_queue_action(Action::DirectAgent { tool:Tool::Claude, cwd:Some(proj) });
    assert!(pump_until(&mut h, 30, |_| launches().iter().any(|l| l["tool"] == "claude" && l["resumed"] == true && l["final_two"] == true)), "the new CLI must load the final answer written while the old one stopped");
    assert_eq!(agent_runtime::read(&codex_record).unwrap().conversation.as_deref(), Some(id));
    let cli = kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(), None).unwrap();
    cli.send(kiln_proto::ClientMsg::ListSessions { req: 77 });
    let deadline = Instant::now() + Duration::from_secs(5);
    let infos = loop { if let Ok(kiln_proto::ServerMsg::Sessions { req:77, sessions }) = cli.rx.recv_timeout(Duration::from_millis(100)) { break sessions; } assert!(Instant::now() < deadline); };
    assert!(infos.iter().find(|i| i.id == old_session).unwrap().exited.is_some());
    assert!(unsafe { libc::kill(untouched["pid"].as_i64().unwrap() as i32, 0) } == 0, "the unrelated managed agent must stay alive");
    let new_ids: std::collections::HashSet<_> = launches().iter().filter(|l| l["unrelated"] != true).map(|l| (l["tool"].as_str().unwrap().to_owned(), l["id"].as_str().unwrap().to_owned())).collect();
    assert_eq!(new_ids.len(), 2);
}

/// Focuses the only multiline text input until it holds keyboard focus, then types `text` into it.
fn type_into_prompt(h: &mut Harness<'_, KilnApp>, text: &str) {
    use egui_kittest::kittest::NodeT;
    let input = |h: &Harness<'_, KilnApp>| h.get_by_role(egui::accesskit::Role::MultilineTextInput).accesskit_node().is_focused();
    assert!(pump_until(h, 10, |h| { h.get_by_role(egui::accesskit::Role::MultilineTextInput).focus(); h.step(); input(h) }), "the prompt input takes keyboard focus");
    h.event(egui::Event::Text(text.into()));
    h.run_steps(3);
}

fn pump_until(h: &mut Harness<'_, KilnApp>, secs: u64, mut f: impl FnMut(&mut Harness<'_, KilnApp>) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        h.step();
        if f(h) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    false
}

/// A cold-start child reads OSC 10/11 just as a palette-aware TUI does. Its
/// shaded composer must follow the persisted theme before the first query.
#[cfg(unix)]
#[test]
fn terminal_color_probe_matches_saved_theme_changes_and_reconnect() {
    use std::os::unix::fs::PermissionsExt;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("terminal-palette");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup { fn drop(&mut self) { shutdown(&self.0); } }
    let _cleanup = Cleanup(base.clone());
    let probe = base.join("probe.py");
    let result = base.join("palette.json");
    std::fs::write(&probe, r#"import json, os, re, select, sys, termios, time, tty
tty.setraw(0)
def query():
    os.write(1, b'\x1b]10;?\x07\x1b]11;?\x07')
    data = b''
    end = time.monotonic() + 3
    while len(re.findall(rb'rgb:([0-9a-f]+)/([0-9a-f]+)/([0-9a-f]+)', data)) < 2:
        if time.monotonic() >= end: raise RuntimeError('OSC response timeout')
        if select.select([0], [], [], 0.1)[0]: data += os.read(0, 4096)
    colors = [[int(v[:2], 16) for v in values] for values in re.findall(rb'rgb:([0-9a-f]+)/([0-9a-f]+)/([0-9a-f]+)', data)]
    fg, bg = colors
    # Codex's documented composer fill: 4% black on light, 12% white on dark.
    light = sum(bg) > 384
    top, alpha = (0, .04) if light else (255, .12)
    fill = [int(top * alpha + v * (1-alpha)) for v in bg]
    os.write(1, b'\x1b[2J\x1b[H' + ('\x1b[48;2;%d;%d;%dm' % tuple(fill)).encode() + b'  Ask a question' + b' ' * 60 + b'\x1b[0m\r\n')
    os.write(1, b'\x1b[48;2;13;123;67m explicit application RGB stays intact               \x1b[0m\r\n')
    temp = sys.argv[1] + '.tmp'
    with open(temp, 'w') as f: json.dump({'fg': fg, 'bg': bg, 'fill': fill}, f)
    os.replace(temp, sys.argv[1])
query()
while os.read(0, 1): query()
"#).unwrap();
    let shell = base.join("probe-shell");
    std::fs::write(&shell, format!("#!/bin/sh\nexec /usr/bin/python3 '{}' '{}'\n", probe.display(), result.display())).unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(base.join("cfg/state.json"), serde_json::json!({"settings": {"theme": "kiln-light", "shell": shell}}).to_string()).unwrap();
    let mut h = Harness::builder().with_size([1100.0, 700.0]).wgpu()
        .build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    // The child can finish its probe before the GUI consumes the Created event.
    assert!(pump_until(&mut h, 10, |h| result.exists() && h.state().debug_focused_session().is_some()),
        "cold color probe or GUI session was not ready: result={}, session={:?}", result.exists(), h.state().debug_focused_session());
    let client = kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(), None).unwrap();
    let sid = h.state().debug_focused_session().unwrap();
    let ctx = h.ctx.clone();
    for (index, theme) in [kiln_common::Theme::KILN_LIGHT, kiln_common::Theme::KILN_DARK,
        kiln_common::Theme::MIDNIGHT, kiln_common::Theme::EMBER].into_iter().enumerate() {
        if index > 0 {
            std::fs::remove_file(&result).unwrap();
            h.state_mut().debug_set_theme(&ctx, theme.name);
            // Flush ordering with a Ping on a separate connection is insufficient;
            // allow the application's queued palette to reach the daemon first.
            h.run_steps(5);
            std::thread::sleep(Duration::from_millis(100));
            client.send(kiln_proto::ClientMsg::Input { session: sid, data: b"q".to_vec() });
            assert!(pump_until(&mut h, 5, |_| result.exists()));
        }
        let colors: serde_json::Value = serde_json::from_slice(&std::fs::read(&result).unwrap()).unwrap();
        assert_eq!(colors["fg"], serde_json::json!([theme.text.r(), theme.text.g(), theme.text.b()]));
        assert_eq!(colors["bg"], serde_json::json!([theme.bg.r(), theme.bg.g(), theme.bg.b()]));
        assert!(pump_until(&mut h, 5, |h| h.state().debug_focused_text().is_some_and(|text| text.contains("Ask a question"))));
        let fill = colors["fill"].as_array().unwrap();
        let fill = [fill[0].as_u64().unwrap() as u8, fill[1].as_u64().unwrap() as u8, fill[2].as_u64().unwrap() as u8];
        let fill_color = egui::Color32::from_rgb(fill[0],fill[1],fill[2]);
        assert!(pump_until(&mut h, 5, |h| h.output().shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.fill == fill_color && rect.rect.area()>1000.0))), "new palette output frame was not rendered");
        let image = h.render().unwrap();
        assert!(image.pixels().filter(|p| p.0[..3] == fill).count() > 1000, "{name}: composer fill missing", name=theme.name);
        assert!(image.pixels().filter(|p| p.0[..3] == [13,123,67]).count() > 1000, "explicit RGB was recolored");
        image.save(std::env::temp_dir().join(format!("kiln-osc-composer-{}.png", theme.name))).unwrap();
    }
    // A new GUI connection must publish the selected theme even when the daemon
    // is already alive with another palette; reattaching must preserve the PTY.
    h.state_mut().debug_set_theme(&ctx, "kiln-light");
    h.run_steps(5);
    let mut reconnect = kiln::app::conn::Conn::new(ctx);
    std::fs::remove_file(&result).unwrap();
    let probe_req = reconnect.create(kiln_proto::SpawnSpec { program: Some(shell.to_string_lossy().into_owned()), ..Default::default() }).unwrap();
    assert!(pump_until(&mut h, 10, |_| { reconnect.pump(); result.exists() }));
    assert!(probe_req > 0);
    let colors: serde_json::Value = serde_json::from_slice(&std::fs::read(&result).unwrap()).unwrap();
    assert_eq!(colors["bg"], serde_json::json!([255,255,255]));
}

#[test]
fn terminal_roundtrip_split_and_snapshot() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("main");
    let mut h = Harness::builder().with_size([1280.0, 800.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())), "shell prompt did not appear");

    h.event(egui::Event::Text("echo kiln-$((20+22))".into()));
    h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| t.contains("kiln-42"))), "typed command output missing: {:?}", h.state().debug_focused_text());

    // 한글 IME 커밋.
    h.event(egui::Event::Ime(egui::ImeEvent::Commit("echo 한글".into())));
    h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| t.matches("한글").count() >= 2)));

    // 분할(⌘D / Ctrl+Shift+D).
    let m = if cfg!(target_os = "macos") { egui::Modifiers::MAC_CMD } else { egui::Modifiers::CTRL | egui::Modifiers::SHIFT };
    h.key_press_modifiers(m, egui::Key::D);
    assert!(pump_until(&mut h, 10, |h| h.state().debug_pane_count() == 2 && h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));
    h.event(egui::Event::Text("printf '\\033[1;31mred\\033[0m \\033[42mgreen-bg\\033[0m\\n'".into()));
    h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| t.contains("green-bg\n") || t.matches("green-bg").count() >= 2)));
    h.run_steps(3);
    save_shot(&mut h, "app_split_terminal");
    shutdown(&base);
}

#[cfg(unix)]
#[test]
fn agent_limit_message_offers_account_switch() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("limit");
    let mut h = Harness::builder().with_size([1280.0, 800.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));

    // argv[0] 이 claude 인 프로세스가 한도 메시지를 출력한 채 떠 있다.
    h.event(egui::Event::Text("m='hit your session limit'; (printf \"You've $m · resets 3pm\\n\"; exec -a claude sleep 600)".into()));
    h.key_press(egui::Key::Enter);
    assert!(
        pump_until(&mut h, 15, |h| h.state().debug_toast_titles().iter().any(|t| t == "사용량 한도")),
        "limit toast missing: {:?} / {:?}",
        h.state().debug_toast_titles(),
        h.state().debug_focused_text()
    );
    h.run_steps(3);
    save_shot(&mut h, "app_limit_toast");

    // The same recovery must remain available in the persistent inbox.
    h.get_by_label("알림 센터").click();
    h.run_steps(4);
    save_shot(&mut h, "app_limit_inbox");
    // 등록된 다른 계정이 없으면 전환 대신 안내한다.
    h.get_by_label("다음 계정으로 전환").click();
    assert!(pump_until(&mut h, 10, |h| h.state().debug_toast_titles().iter().any(|t| t == "전환할 계정이 없습니다")), "{:?}", h.state().debug_toast_titles());
    shutdown(&base);
}

/// 실제 입력과 같은 "주 수식키": macOS 는 ⌘, 그 외는 Ctrl(egui 는 command 도 함께 켠다).
fn primary() -> egui::Modifiers {
    if cfg!(target_os = "macos") { egui::Modifiers::MAC_CMD } else { egui::Modifiers { ctrl: true, command: true, ..Default::default() } }
}

fn cmd() -> egui::Modifiers {
    if cfg!(target_os = "macos") { egui::Modifiers::MAC_CMD } else { egui::Modifiers::CTRL | egui::Modifiers::SHIFT }
}

fn cmd_shift() -> egui::Modifiers {
    if cfg!(target_os = "macos") { egui::Modifiers::MAC_CMD | egui::Modifiers::SHIFT } else { egui::Modifiers::CTRL | egui::Modifiers::SHIFT | egui::Modifiers::ALT }
}

#[test]
fn explorer_opens_file_in_editor_and_saves() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("editor");
    let mut h = Harness::builder().with_size([1280.0, 800.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));
    h.key_press_modifiers(cmd_shift(), egui::Key::E);
    assert!(pump_until(&mut h, 5, |h| h.query_by_label("src").is_some()), "explorer not shown");
    h.get_by_label("src").click();
    assert!(pump_until(&mut h, 5, |h| h.query_by_label("main.rs").is_some()));
    h.get_by_label("main.rs").click();
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h, 5, |h| h.state().debug_active_tab_title().contains("main.rs")), "editor tab not opened: {}", h.state().debug_active_tab_title());
    h.run_steps(5);
    save_shot(&mut h, "app_explorer_editor");
    // 편집 후 저장.
    h.key_press_modifiers(primary(), egui::Key::End);
    h.event(egui::Event::Text("// edited by kiln".into()));
    h.run_steps(2);
    h.key_press_modifiers(primary(), egui::Key::S);
    h.run_steps(3);
    let content = std::fs::read_to_string(proj.join("src/main.rs")).unwrap();
    assert!(content.contains("// edited by kiln"), "{content}");
    shutdown(&base);
}

#[test]
fn git_and_db_panels_render() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("panels");
    let mut h = Harness::builder().with_size([1280.0, 800.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));
    h.key_press_modifiers(cmd_shift(), egui::Key::G);
    assert!(pump_until(&mut h, 10, |h| h.query_by_label_contains("lib.rs").is_some()), "git panel did not list untracked file");
    h.run_steps(5);
    save_shot(&mut h, "app_git_panel");
    h.key_press_modifiers(cmd_shift(), egui::Key::B);
    h.run_steps(5);
    save_shot(&mut h, "app_db_panel");
    let _ = cmd();
    shutdown(&base);
}

#[test]
fn inline_image_and_osc8_link_render() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("image");
    use base64::Engine;
    let mut img = image::RgbaImage::new(160, 90);
    for (x, y, p) in img.enumerate_pixels_mut() {
        *p = image::Rgba([(x * 255 / 160) as u8, (y * 255 / 90) as u8, 200, 255]);
    }
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    let seq = format!(
        "\x1b]1337;File=inline=1:{}\x07\x1b]8;;https://github.com/YangTaeyoung\x1b\\OSC8 링크\x1b]8;;\x1b\\\n",
        base64::engine::general_purpose::STANDARD.encode(png)
    );
    std::fs::write(proj.join("demo.seq"), seq).unwrap();
    let mut h = Harness::builder().with_size([1280.0, 800.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));
    h.event(egui::Event::Text("clear; cat demo.seq".into()));
    h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| t.contains("OSC8"))));
    assert!(pump_until(&mut h, 5, |h| h.state().debug_image_count() > 0), "image texture not loaded");
    h.run_steps(5);
    save_shot(&mut h, "app_inline_image");
    shutdown(&base);
}

#[test]
fn notification_inbox_and_narrow_settings_are_operable() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("inbox");
    let mut h = Harness::builder().with_size([900.0, 640.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));
    h.state_mut().debug_toast("검토가 필요합니다", "작업 내용을 확인하고 다음 단계를 선택하세요.");
    h.run_steps(3);
    h.get_by_label("알림 센터").click();
    h.run_steps(4);
    assert!(h.query_by_label("검토가 필요합니다").is_some());
    assert!(h.query_by_label("읽음으로 표시").is_some());
    save_shot(&mut h, "app_notifications");
    let theme_ctx = h.ctx.clone();
    h.state_mut().debug_set_theme(&theme_ctx, "kiln-light");
    h.run_steps(3);
    save_shot(&mut h, "app_notifications_light");
    h.state_mut().debug_set_theme(&theme_ctx, "kiln-dark");
    h.run_steps(3);
    h.get_by_label("모두 읽음").click();
    h.run_steps(3);
    assert!(h.query_by_label("읽음으로 표시").is_none());
    h.get_by_label("방해 금지 켜기").click();
    h.run_steps(3);
    assert!(h.query_by_label("방해 금지 끄기").is_some());
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    h.state_mut().debug_toast("조용히 보관한 알림", "방해 금지 상태에서도 알림 센터에 보관합니다.");
    h.run_steps(3);
    assert!(!h.state().debug_toast_titles().contains(&"조용히 보관한 알림".to_string()));
    h.get_by_label("알림 센터").click();
    h.run_steps(4);
    assert!(h.query_by_label("조용히 보관한 알림").is_some());
    h.get_by_label("읽은 알림 지우기").click();
    h.run_steps(3);
    assert!(h.query_by_label("검토가 필요합니다").is_none());
    assert!(h.query_by_label("조용히 보관한 알림").is_some());
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    h.set_size(egui::vec2(720.0, 440.0));
    h.run_steps(3);
    save_shot(&mut h, "app_minimum_window");
    h.state_mut().debug_open_settings(2);
    h.run_steps(4);
    save_shot(&mut h, "app_settings_narrow");
    assert!(h.query_by_label("에이전트 팝업과 시스템 알림을 끕니다. 알림 센터에는 계속 보관됩니다.").is_some());
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    h.state_mut().debug_open_palette();
    h.run_steps(3);
    h.event(egui::Event::Text("존재하지않는검색어".into()));
    h.run_steps(3);
    assert!(h.query_by_label("검색 결과가 없습니다").is_some());
    save_shot(&mut h, "app_palette_empty");
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    shutdown(&base);
}

#[test]
fn reading_inbox_acknowledges_daemon_attention() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("attention");
    use_posix_shell(&base);
    let mut h = Harness::builder().with_size([1280.0, 800.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));
    let client = kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(), None).unwrap();
    let sessions = || match client.request(|req| kiln_proto::ClientMsg::ListSessions { req }, Duration::from_secs(2)).unwrap() {
        kiln_proto::ServerMsg::Sessions { sessions, .. } => sessions,
        other => panic!("unexpected {other:?}"),
    };
    let first = sessions()[0].id;
    h.key_press_modifiers(cmd(), egui::Key::T);
    assert!(pump_until(&mut h, 5, |_| sessions().len() == 2));
    client.send(kiln_proto::ClientMsg::Input { session: first, data: b"printf '\\033]777;notify;Review ready;Please check\\007'\r".to_vec() });
    assert!(pump_until(&mut h, 5, |h| h.state().debug_toast_titles().iter().any(|t| t == "Review ready")));
    assert!(sessions().iter().find(|s| s.id == first).unwrap().attention);
    h.get_by_label("알림 센터").click();
    h.run_steps(4);
    h.get_by_label("읽음으로 표시").click();
    assert!(pump_until(&mut h, 5, |_| !sessions().iter().find(|s| s.id == first).unwrap().attention));
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    client.send(kiln_proto::ClientMsg::Input { session: first, data: b"printf '\\033]777;notify;Second review;Please check\\007'\r".to_vec() });
    assert!(pump_until(&mut h, 5, |h| h.state().debug_toast_titles().iter().any(|t| t == "Second review")));
    h.key_press_modifiers(cmd_shift(), egui::Key::U);
    assert!(pump_until(&mut h, 5, |_| !sessions().iter().find(|s| s.id == first).unwrap().attention));
    h.get_by_label("알림 센터").click();
    h.run_steps(4);
    assert!(h.query_by_label("읽음으로 표시").is_none());
    shutdown(&base);
}

fn edit_file_without_saving(h: &mut Harness<'_, KilnApp>, path: PathBuf) {
    h.state_mut().debug_queue_action(kiln::app::Action::OpenLink(kiln::app::terminal::LinkTarget::File { path, line: None, col: None }));
    h.run_steps(5);
    h.key_press_modifiers(primary(), egui::Key::End);
    h.event(egui::Event::Text("// unsaved close guard".into()));
    h.run_steps(2);
    assert!(!h.state().debug_unsaved_items().is_empty(), "editor must be dirty before testing close protection");
}

fn request_native_close(h: &mut Harness<'_, KilnApp>) {
    h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.push(egui::ViewportEvent::Close);
    h.step();
}

fn has_viewport_command(h: &Harness<'_, KilnApp>, command: egui::ViewportCommand) -> bool {
    h.output().viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|output| output.commands.contains(&command))
}

#[test]
fn native_quit_protects_unsaved_files_in_inactive_workspaces() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("quit-guard");
    let mut h = Harness::builder().with_size([1280.0, 800.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));
    edit_file_without_saving(&mut h, proj.join("src/main.rs"));
    let other = base.join("other-project");
    std::fs::create_dir_all(&other).unwrap();
    h.state_mut().debug_queue_action(kiln::app::Action::NewWorkspace(Some(other)));
    h.run_steps(3);
    request_native_close(&mut h);
    assert!(has_viewport_command(&h, egui::ViewportCommand::CancelClose));
    let commands = &h.output().viewport_output[&egui::ViewportId::ROOT].commands;
    let order: Vec<_> = [egui::ViewportCommand::Visible(true), egui::ViewportCommand::Minimized(false), egui::ViewportCommand::Focus]
        .iter().map(|command| commands.iter().position(|candidate| candidate == command).expect("quit guard must reveal its prompt")).collect();
    assert!(order.windows(2).all(|positions| positions[0] < positions[1]), "restore visibility before requesting focus");
    assert!(h.query_by_label("저장하지 않은 변경이 있습니다").is_some());
    assert!(h.query_by_label_contains("main.rs").is_some());
    h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.clear();
    h.get_by_label("취소").click();
    h.run_steps(2);
    assert_eq!(h.state().debug_unsaved_items().len(), 1);
    assert!(!has_viewport_command(&h, egui::ViewportCommand::Close));
    assert!(!std::fs::read_to_string(proj.join("src/main.rs")).unwrap().contains("unsaved close guard"));
    request_native_close(&mut h);
    h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.clear();
    h.get_by_label("변경 버리고 종료").click();
    h.step();
    assert!(has_viewport_command(&h, egui::ViewportCommand::Close));
    shutdown(&base);
}

#[test]
fn workspace_close_requires_explicit_discard_and_cancel_preserves_editor() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("workspace-guard");
    let mut h = Harness::builder().with_size([1280.0, 800.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));
    edit_file_without_saving(&mut h, proj.join("src/main.rs"));
    h.state_mut().debug_queue_action(kiln::app::Action::CloseWorkspace(0));
    h.run_steps(2);
    assert!(h.query_by_label("변경 버리고 워크스페이스 닫기").is_some());
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    assert_eq!(h.state().debug_workspace_count(), 1);
    assert_eq!(h.state().debug_unsaved_items().len(), 1);
    // Saving after cancellation must still write the original editor buffer.
    h.key_press_modifiers(primary(), egui::Key::S);
    h.run_steps(3);
    assert!(std::fs::read_to_string(proj.join("src/main.rs")).unwrap().contains("unsaved close guard"));
    assert!(h.state().debug_unsaved_items().is_empty());
    edit_file_without_saving(&mut h, proj.join("src/main.rs"));
    h.state_mut().debug_queue_action(kiln::app::Action::CloseWorkspace(0));
    h.run_steps(2);
    h.get_by_label("변경 버리고 워크스페이스 닫기").click();
    h.run_steps(2);
    assert!(h.state().debug_unsaved_items().is_empty());
    assert!(!h.state().debug_active_tab_title().contains("main.rs"));
    request_native_close(&mut h);
    assert!(!has_viewport_command(&h, egui::ViewportCommand::CancelClose), "clean workspaces should close without a loss prompt");
    shutdown(&base);
}

#[cfg(target_os = "macos")]
#[test]
fn escape_reaches_terminal_while_wide_explorer_stays_open() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("escape-dock");
    std::fs::write(proj.join("escape_probe.py"), "import sys, termios, tty\nfd = sys.stdin.fileno()\nold = termios.tcgetattr(fd)\ntry:\n    tty.setraw(fd)\n    print('READY-FOR-ESCAPE', flush=True)\n    char = sys.stdin.read(1)\nfinally:\n    termios.tcsetattr(fd, termios.TCSADRAIN, old)\nprint('RECEIVED-BYTE-' + str(ord(char)), flush=True)\n").unwrap();
    let mut h = Harness::builder().with_size([1280.0, 800.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));
    h.event(egui::Event::Text("/usr/bin/python3 escape_probe.py".into()));
    h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| t.contains("READY-FOR-ESCAPE"))));
    h.key_press_modifiers(cmd_shift(), egui::Key::E);
    assert!(pump_until(&mut h, 5, |h| h.query_by_label("도구 닫기").is_some()));
    // Opening Explorer intentionally gives its tree keyboard focus. Return to
    // the terminal before checking that a dock does not intercept TUI Escape.
    h.get_by_label("터미널 화면").click();
    h.run_steps(2);
    h.key_press(egui::Key::Escape);
    assert!(pump_until(&mut h, 5, |h| h.state().debug_focused_text().is_some_and(|t| t.contains("RECEIVED-BYTE-27"))), "Escape did not reach the raw-mode terminal");
    assert!(h.query_by_label("도구 닫기").is_some(), "wide dock must remain open on terminal Escape");
    shutdown(&base);
}

#[test]
fn database_inspector_tab_is_bounded_localized_and_restores_selection() {
    use kiln::app::Action;
    use kiln_common::i18n::{self, Language};
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("database-inspector");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup { fn drop(&mut self) { shutdown(&self.0); } }
    let _cleanup = Cleanup(base.clone());
    let mut h = Harness::builder().with_size([1100.0, 700.0]).wgpu()
        .build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_session().is_some()));
    h.key_press_modifiers(cmd_shift(), egui::Key::E);
    h.run_steps(4);
    for theme in ["kiln-light", "kiln-dark"] {
        let ctx=h.ctx.clone();h.state_mut().debug_set_theme(&ctx,theme);
        for language in Language::ALL {
            i18n::save_language(language).unwrap();
            h.run_steps(3);
            let panel_id=egui::Id::new("tools-dock");
            let mut panel=egui::containers::PanelState::load(&h.ctx,panel_id).expect("inspector dock");
            panel.outer_rect.min.x=panel.outer_rect.right()-300.0;
            h.ctx.data_mut(|data| data.insert_persisted(panel_id,panel));h.run_steps(3);
            let panel=egui::containers::PanelState::load(&h.ctx,panel_id).unwrap();
            assert!((panel.size().x-300.0).abs()<1.0,"minimum dock width changed");
            let inner=panel.outer_rect.shrink(10.0);
            let search=i18n::tr("파일 내용 검색 ({})").replace("{}",&kiln::app::app_shortcut("⇧⌘F"));
            for label in [i18n::tr("파일"),i18n::tr("변경"),"GitHub",i18n::tr("데이터베이스"),i18n::tr("파일 작업"),search.as_str()] {
                assert!(inner.contains_rect(h.get_by_label(label).rect()),"{language:?}: {label} is outside the dock");
            }
            h.get_by_label(i18n::tr("데이터베이스")).click();h.run_steps(3);
            h.get_by_label(i18n::tr("데이터베이스에 연결하세요"));
            h.render().unwrap().save(std::env::temp_dir().join(format!("kiln-db-inspector-{theme}-{}.png",language.code()))).unwrap();
            h.state_mut().debug_queue_action(Action::ToggleInspector);h.run_steps(3);
            assert!(!h.state().debug_sheet_open());
            h.state_mut().debug_queue_action(Action::ToggleInspector);h.run_steps(3);
            h.get_by_label(i18n::tr("데이터베이스에 연결하세요"));
            let ctx=h.ctx.clone();h.state_mut().debug_checkpoint_restore(&ctx);h.run_steps(3);
            h.get_by_label(i18n::tr("데이터베이스에 연결하세요"));
            h.get_by_label(i18n::tr("파일")).click();h.run_steps(3);
        }
    }
    h.set_size(egui::vec2(720.0,440.0));h.run_steps(3);
    h.get_by_label(i18n::tr("데이터베이스")).click();h.run_steps(3);
    h.get_by_label(i18n::tr("데이터베이스에 연결하세요"));
    assert!(h.ctx.content_rect().contains_rect(h.get_by_label(i18n::tr("새 연결")).rect()));
    h.get_by_label(i18n::tr("작업으로 돌아가기 (Esc)")).click();h.run_steps(3);
    assert!(!h.state().debug_sheet_open());
}

/// Render the real dock host together with the remote panel, not the panel alone.
#[test]
fn remote_dock_has_one_heading_and_keeps_connection_actions_visible() {
    use kiln_common::i18n::{self, Language};
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("remote-dock-heading");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup { fn drop(&mut self) { shutdown(&self.0); } }
    let _cleanup = Cleanup(base.clone());
    let state = serde_json::json!({"sidebar_open": true, "workspaces": [{
        "name": "Remote fixture", "root": proj, "sheet": "remote",
        "pages": [{"root": {"Leaf": 1}, "focused": 1, "panes": [{"id": 1, "session": null, "cwd": proj}]}]
    }]});
    std::fs::write(base.join("cfg/state.json"), serde_json::to_vec(&state).unwrap()).unwrap();
    let mut h = Harness::builder().with_size([1100.0, 700.0])
        .build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_session().is_some()));
    for theme in ["kiln-light", "kiln-dark"] {
        let ctx = h.ctx.clone(); h.state_mut().debug_set_theme(&ctx, theme);
        for language in Language::ALL {
            i18n::save_language(language).unwrap();
            for width in [720.0, 1100.0] {
                h.set_size(egui::vec2(width, 700.0)); h.run_steps(4);
                assert_eq!(h.query_all_by_label(i18n::tr("원격 연결")).count(), 1,
                    "{language:?}/{theme}/{width}: host and panel must not repeat the heading");
                for label in ["SSH Config 가져오기", "연결 추가"] {
                    let actions: Vec<_> = h.query_all_by_label(i18n::tr(label)).collect();
                    assert!(!actions.is_empty(), "missing {label}");
                    for action in actions {
                        assert!(h.ctx.content_rect().contains_rect(action.rect()), "{label} overflow at {width}");
                    }
                }
            }
        }
    }
}

#[test]
fn sidebar_toggle_changes_layout_at_720_points() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("sidebar-720");
    let mut h = Harness::builder().with_size([720.0, 520.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));
    assert!(h.query_by_label("워크스페이스").is_some());
    h.key_press_modifiers(cmd(), egui::Key::B);
    h.run_steps(3);
    assert!(h.query_by_label("워크스페이스").is_none(), "explicit sidebar toggle must collapse even at a narrow width");
    h.key_press_modifiers(cmd(), egui::Key::B);
    h.run_steps(3);
    assert!(h.query_by_label("워크스페이스").is_some(), "explicit toggle must restore workspace labels");
    shutdown(&base);
}

#[test]
fn recent_work_search_reopens_editor_across_workspaces_and_restores_input() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("recent-work");
    let mut h = Harness::builder().with_size([720.0, 520.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some()));
    edit_file_without_saving(&mut h, proj.join("src/main.rs"));
    let other = base.join("other-project");
    std::fs::create_dir_all(&other).unwrap();
    h.state_mut().debug_queue_action(kiln::app::Action::NewWorkspace(Some(other)));
    h.run_steps(3);
    h.key_press_modifiers(cmd(), egui::Key::J);
    h.run_steps(3);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert!(h.state().debug_active_tab_title().contains("main.rs"), "empty recent switcher should select the previous task");
    h.state_mut().debug_queue_action(kiln::app::Action::SelectWorkspace(1));
    h.run_steps(3);
    h.key_press_modifiers(cmd(), egui::Key::J);
    h.run_steps(3);
    save_shot(&mut h, "recent_work_switcher");
    h.event(egui::Event::Text("main.rs".into()));
    h.run_steps(2);
    {
        use egui_kittest::kittest::NodeT;
        let row=h.get_by_label_contains("main.rs");
        let label=row.accesskit_node().label().unwrap_or_default();
        assert!(label.contains("proj") && label.contains("패널"),"search result must expose project and panel context: {label}");
    }
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert!(h.state().debug_active_tab_title().contains("main.rs"));
    h.key_press_modifiers(primary(), egui::Key::S);
    h.run_steps(3);
    assert!(std::fs::read_to_string(proj.join("src/main.rs")).unwrap().contains("unsaved close guard"));
    h.key_press_modifiers(cmd(), egui::Key::W);
    h.run_steps(3);
    h.key_press_modifiers(cmd(), egui::Key::J);
    h.run_steps(3);
    h.event(egui::Event::Text("main.rs".into()));
    h.run_steps(2);
    assert!(h.query_by_label_contains("main.rs").is_none(), "closed tasks must leave the switcher");
    assert!(h.query_by_label("검색 결과가 없습니다").is_some());
    shutdown(&base);
}

#[test]
fn saved_command_requires_preview_then_runs_once_in_selected_directory() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("saved-command");
    use_posix_shell(&base);
    let cwd = base.join("folder with spaces");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(base.join("cfg")).unwrap();
    let marker = cwd.join("executions.txt");
    let entries = serde_json::json!([{ "name": "Local verification", "command": "printf 'ran-once\\n' >> executions.txt", "cwd": cwd }]);
    std::fs::write(base.join("cfg/commands.json"), serde_json::to_vec(&entries).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The test measures command confirmation and exactly-once routing.
        // Interactive Bash can flush bytes queued during readline startup.
        let shell = base.join("fixture-shell");
        std::fs::write(&shell, r#"#!/bin/sh
printf 'fixture> '
while IFS= read -r line; do
    /bin/sh -c "$line"
    printf 'fixture> '
done
"#).unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(base.join("cfg/state.json"), serde_json::json!({
            "settings": {"shell": shell}
        }).to_string()).unwrap();
    }
    let mut h = Harness::builder().with_size([1024.0, 768.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj)));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some()));
    assert!(!marker.exists(), "loading saved commands must never execute them");
    h.key_press_modifiers(cmd_shift(), egui::Key::J);
    h.run_steps(3);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert!(h.query_by_label("새 터미널에서 실행").is_some());
    save_shot(&mut h, "saved_command_preview");
    assert!(!marker.exists(), "selecting a command must only preview it");
    h.get_by_label("새 터미널에서 실행").click();
    assert!(pump_until(&mut h, 10, |_| {
        std::fs::read_to_string(&marker).is_ok_and(|contents| contents.contains("ran-once\n"))
    }), "saved command did not finish writing its result");
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "ran-once\n");
    h.run_steps(5);
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "ran-once\n", "rendering must not repeat a launch");
    shutdown(&base);
}

#[test]
fn native_quit_protects_unsaved_launcher_draft() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("launcher-quit");
    let mut h = Harness::builder().with_size([1024.0, 768.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj)));
    h.key_press_modifiers(cmd_shift(), egui::Key::J);
    h.run_steps(3);
    h.get_by_label("새 명령").click();
    h.run_steps(3);
    h.event(egui::Event::Text("Retain this draft".into()));
    h.run_steps(3);
    assert!(h.state().debug_unsaved_items().iter().any(|item| item.contains("저장 명령")));
    request_native_close(&mut h);
    assert!(has_viewport_command(&h, egui::ViewportCommand::CancelClose));
    h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.clear();
    h.get_by_label("취소").click();
    h.run_steps(3);
    assert!(h.query_by_label("명령 저장").is_some());
    assert!(h.state().debug_unsaved_items().iter().any(|item| item.contains("저장 명령")));
    assert!(!base.join("cfg/commands.json").exists(), "canceling quit must neither save nor run the draft");
    shutdown(&base);
}

#[test]
fn recovery_center_reports_saved_editor_draft_after_restart() {
    let _serial = SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let (base,proj)=setup("recovery-roundtrip");
    let file=proj.join("src/main.rs");
    let original=std::fs::read_to_string(&file).unwrap();
    let mut h=Harness::builder().with_size([900.0,640.0]).build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some()));
    h.state_mut().debug_queue_action(kiln::app::Action::OpenLink(kiln::app::terminal::LinkTarget::File{path:file.clone(),line:None,col:None}));
    h.run_steps(4);
    h.event(egui::Event::Text("// recovered draft\n".into()));h.run_steps(3);
    assert!(!h.state().debug_unsaved_items().is_empty());
    std::thread::sleep(Duration::from_millis(550));h.run_steps(3);
    assert_eq!(std::fs::read_to_string(&file).unwrap(),original,"checkpoint must not save user file");
    drop(h);
    let mut h=Harness::builder().with_size([900.0,640.0]).build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    h.state_mut().debug_queue_action(kiln::app::Action::OpenRecovery);h.run_steps(4);
    assert!(h.query_by_label("복원한 내용 열기").is_some());
    assert!(!h.state().debug_unsaved_items().is_empty());
    save_shot(&mut h,"recovery_center");shutdown(&base);
}

#[test]
fn native_quit_preserves_project_composer_and_keeps_confirmation_accessible() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("projects-quit");
    let mut h = Harness::builder().with_size([1024.0,768.0]).build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj)));
    h.state_mut().debug_queue_action(kiln::app::Action::OpenProjects);h.run_steps(4);
    h.get_by_label("새 프로젝트").click();h.run_steps(3);
    h.event(egui::Event::Text("Preserve project draft".into()));h.run_steps(3);
    assert!(h.state().debug_unsaved_items().iter().any(|item|item.contains("프로젝트")));
    request_native_close(&mut h);
    assert!(has_viewport_command(&h,egui::ViewportCommand::CancelClose));
    h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.clear();
    h.run_steps(3); // Let the newly centered modal finish its first layout.
    h.get_by_label("취소").click();h.run_steps(4);
    save_shot(&mut h,"project_composer_after_quit_cancel");
    assert!(h.query_by_label("프로젝트 열기").is_some());
    assert!(h.state().debug_unsaved_items().iter().any(|item|item.contains("프로젝트")));
    assert!(!base.join("cfg/projects.json").exists());
    assert!(h.query_all_by_value("Preserve project draft").next().is_some());
    h.event(egui::Event::Text(" continued".into())); h.run_steps(3);
    assert!(h.query_all_by_value("Preserve project draft continued").next().is_some(), "canceling quit must restore typing to the project draft");
    save_shot(&mut h,"project_composer_quit_canceled");shutdown(&base);
}

#[test]
fn opening_another_document_preserves_saved_documents_and_reuses_existing_tasks() {
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let(base,proj)=setup("persistent-documents");
    let mut h=Harness::builder().with_size([1200.0,800.0]).build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    let open=|path|kiln::app::Action::OpenLink(kiln::app::terminal::LinkTarget::File{path,line:None,col:None});
    let first=proj.join("src/main.rs");let second=proj.join("README.md");
    h.state_mut().debug_queue_action(open(first.clone()));h.run_steps(4);
    let tasks=h.state().debug_task_count();
    h.state_mut().debug_queue_action(open(second.clone()));h.run_steps(4);
    let keys=h.state().debug_tool_keys();
    assert!(keys.contains(&format!("file:{}",first.display())));
    assert!(keys.contains(&format!("file:{}",second.display())));
    assert_eq!(h.state().debug_task_count(),tasks+1);
    h.state_mut().debug_queue_action(open(first));h.run_steps(4);
    assert_eq!(h.state().debug_task_count(),tasks+1,"reopening focuses the existing document");
    assert_eq!(h.state().debug_tool_keys().len(),2);
    assert!(h.state().debug_active_tab_title().contains("main.rs"));
    shutdown(&base);
}

#[test]
fn opening_existing_file_and_terminal_commands_reveal_targets_from_zoom() {
    use kiln::app::Action;
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let(base,proj)=setup("zoom-reveal-targets");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup { fn drop(&mut self) { shutdown(&self.0); } }
    let _cleanup=Cleanup(base.clone());
    let mut h=Harness::builder().with_size([1200.0,800.0]).build_eframe(|cc| {
        let mut app=KilnApp::new(&cc.egui_ctx,Some(proj.clone()));
        app.debug_set_shell(posix_shell("sh"));
        app
    });
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some() && h.state().debug_focused_text().is_some_and(|text|!text.trim().is_empty())), "initial shell must be ready before testing zoom navigation");
    let open=||Action::OpenLink(kiln::app::terminal::LinkTarget::File{path:proj.join("src/main.rs"),line:None,col:None});
    h.state_mut().debug_queue_action(open());h.run_steps(4);
    h.key_press_modifiers(primary() | egui::Modifiers::ALT,egui::Key::ArrowLeft);h.run_steps(3);
    assert_eq!(h.state().debug_active_tab_title(),"terminal","test must zoom the other pane first");
    h.state_mut().debug_queue_action(Action::ToggleZoom(None));h.run_steps(3);
    h.state_mut().debug_queue_action(open());h.run_steps(4);
    assert!(h.state().debug_active_tab_title().contains("main.rs"));
    assert!(h.state().debug_focused_is_visible(),"reused file must replace the old zoom target");
    h.state_mut().debug_queue_action(Action::NewTermAt(proj.clone()));h.run_steps(4);
    assert!(h.state().debug_focused_is_visible(),"new terminal must be visible from zoom");
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some() && h.state().debug_focused_text().is_some_and(|text|!text.trim().is_empty())), "new shell must be ready before zooming its command sibling");
    h.state_mut().debug_queue_action(Action::ToggleZoom(None));h.run_steps(3);
    let executed=proj.join("zoom-command-executed");
    // A real execution witness distinguishes command output from PTY input echo.
    h.state_mut().debug_queue_action(Action::RunInTerminal("printf 'executed\\n' > zoom-command-executed; printf 'ZOOM-COMMAND-VISIBLE\\n'".into()));h.run_steps(4);
    assert!(h.state().debug_focused_is_visible(),"command terminal must be visible from zoom");
    let visible=pump_until(&mut h,10,|h|executed.exists() && h.state().debug_focused_text().is_some_and(|text|text.contains("ZOOM-COMMAND-VISIBLE")));
    assert!(visible,"command execution/reveal failed: session={:?}, title={}, panes={:?}, executed={:?}, text={:?}", h.state().debug_focused_session(),h.state().debug_active_tab_title(),h.state().debug_pane_sessions(),std::fs::read_to_string(&executed),h.state().debug_focused_text());
    assert_eq!(std::fs::read_to_string(executed).unwrap(),"executed\n");
}


#[cfg(unix)]
#[test]
fn command_purpose_titles_survive_foreign_shell_markers_across_split_terminals() {
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let isolated_home=tempfile::tempdir().unwrap();let home=isolated_home.path();
    struct Restore(Vec<(&'static str,Option<std::ffi::OsString>)>);
    impl Drop for Restore {fn drop(&mut self){for (key,value) in &self.0 {unsafe {if let Some(value)=value{std::env::set_var(key,value);}else{std::env::remove_var(key);}}}}}
    let _restore=Restore(["HOME","ZDOTDIR","SHELL","GIT_CONFIG_GLOBAL","GIT_CONFIG_NOSYSTEM"].iter().map(|key|(*key,std::env::var_os(key))).collect());
    unsafe {std::env::set_var("HOME",home);std::env::set_var("ZDOTDIR",home);std::env::set_var("SHELL","/bin/zsh");std::env::set_var("GIT_CONFIG_GLOBAL","/dev/null");std::env::set_var("GIT_CONFIG_NOSYSTEM","1");}
    let (base,proj)=setup("shell-purpose");
    // Isolated reproduction of pre-existing integrations. Never source user configuration.
    std::fs::write(home.join(".zshrc"),"PS1='fixture> '\npreexec() { printf '\\e]133;C\\a\\e]633;C\\a'; }\nprecmd() { printf '\\e]133;D;0\\a\\e]133;A\\a'; }\n").unwrap();
    let mut h=Harness::builder().with_size([1280.0,800.0]).build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some_and(|t|t.contains("fixture>"))));
    let common_prefix="shared-long-command-context-".repeat(5);
    h.event(egui::Event::Text(format!("echo {common_prefix}kiln-purpose-alpha")));h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some_and(|t|t.matches("kiln-purpose-alpha").count()>=2)));
    h.key_press_modifiers(if cfg!(target_os="macos"){egui::Modifiers::MAC_CMD}else{egui::Modifiers::CTRL|egui::Modifiers::SHIFT},egui::Key::D);
    assert!(pump_until(&mut h,10,|h|h.state().debug_pane_count()==2 && h.state().debug_focused_text().is_some_and(|t|t.contains("fixture>"))));
    h.event(egui::Event::Text(format!("echo {common_prefix}kiln-purpose-beta")));h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some_and(|t|t.matches("kiln-purpose-beta").count()>=2)));
    h.state_mut().debug_queue_action(kiln::app::Action::OpenRecent);h.run_steps(5);
    assert!(h.query_by_label_contains("kiln-purpose-alpha").is_some(),"first terminal command must identify its recent-work row");
    assert!(h.query_by_label_contains("kiln-purpose-beta").is_some(),"second terminal command must identify its recent-work row");
    assert!(h.query_by_label_contains("터미널 1.1 · 최근 명령 · echo").is_some());
    assert!(h.query_by_label_contains("터미널 1.2 · 최근 명령 · echo").is_some());
    save_shot(&mut h,"recent_command_purpose_labels");shutdown(&base);
}

#[test]
fn failed_discard_checkpoint_keeps_app_open_and_drafts_recoverable() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("discard-save-failure");
    let file = proj.join("src/main.rs");
    let original = std::fs::read_to_string(&file).unwrap();
    let mut h = Harness::builder().with_size([1024.0, 768.0])
        .build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some()));
    edit_file_without_saving(&mut h, file.clone());
    let state = base.join("cfg/state.json");
    let backup = base.join("cfg/state-before-failure.json");
    if state.exists() { std::fs::rename(&state, &backup).unwrap(); }
    std::fs::create_dir(&state).unwrap();
    h.state_mut().debug_queue_action(kiln::app::Action::QuitConfirmed);
    h.step();
    assert!(!has_viewport_command(&h, egui::ViewportCommand::Close));
    assert!(!h.state().debug_unsaved_items().is_empty());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    std::fs::remove_dir(&state).unwrap();
    if backup.exists() { std::fs::rename(&backup, &state).unwrap(); }
    h.state_mut().debug_queue_action(kiln::app::Action::QuitPreservingDrafts);
    h.step();
    assert!(has_viewport_command(&h, egui::ViewportCommand::Close));
    assert!(std::fs::read_to_string(&state).unwrap().contains("unsaved close guard"));
    shutdown(&base);
}

/// The sidebar row of the workspace named `name`: the leftmost node with that label.
fn workspace_row(h: &Harness<'_, KilnApp>, name: &str) -> egui::Rect {
    h.query_all_by_label(name).map(|node| node.rect()).min_by(|a, b| a.left().total_cmp(&b.left())).expect("workspace row")
}

/// Drags the row labelled `from` onto the upper or lower half of the row labelled `to`, aiming at
/// where the target row is drawn in each frame.
fn drag_row(h: &mut Harness<'_, KilnApp>, from: &str, to: &str, upper: bool) {
    let aim = |h: &Harness<'_, KilnApp>| {
        let target = workspace_row(h, to);
        egui::pos2(target.center().x, if upper { target.top() + target.height() * 0.25 } else { target.bottom() - target.height() * 0.25 })
    };
    let start = workspace_row(h, from).center();
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.event(egui::Event::PointerMoved(start));
    h.event(button(start, true));
    h.step();
    for k in 1..=6 {
        let end = aim(h);
        h.event(egui::Event::PointerMoved(start + (end - start) * (k as f32 / 6.0)));
        h.step();
    }
    let end = aim(h);
    h.event(egui::Event::PointerMoved(end));
    h.step();
    h.event(button(aim(h), false));
    h.run_steps(3);
}

#[test]
fn workspaces_are_reordered_by_dragging_their_rows_and_from_their_menu() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("reorder-workspaces");
    let mut h = Harness::builder().with_size([1024.0, 768.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    for name in ["alpha", "beta"] {
        let path = base.join(name);
        std::fs::create_dir_all(&path).unwrap();
        h.state_mut().debug_queue_action(kiln::app::Action::NewWorkspace(Some(path)));
    }
    assert!(pump_until(&mut h, 60, |h| h.state().debug_workspace_task_counts().iter().all(|&tasks| tasks > 0)), "every workspace lists its terminal");
    h.run_steps(3);
    assert_eq!(h.state().debug_workspace_names(), ["proj", "alpha", "beta"]);
    assert_eq!(h.state().debug_active_workspace_name(), "beta");
    drag_row(&mut h, "beta", "proj", true);
    assert_eq!(h.state().debug_workspace_names(), ["beta", "proj", "alpha"]);
    assert_eq!(h.state().debug_active_workspace_name(), "beta", "the active workspace stays selected");
    drag_row(&mut h, "proj", "alpha", false);
    assert_eq!(h.state().debug_workspace_names(), ["beta", "alpha", "proj"]);
    let row = workspace_row(&h, "beta").center();
    h.event(egui::Event::PointerMoved(row));
    for pressed in [true, false] { h.event(egui::Event::PointerButton { pos: row, button: egui::PointerButton::Secondary, pressed, modifiers: egui::Modifiers::NONE }); }
    h.run_steps(3);
    h.get_by_label("아래로 이동").click();
    h.run_steps(3);
    assert_eq!(h.state().debug_workspace_names(), ["alpha", "beta", "proj"]);
    let active = h.state().debug_active_workspace_name().to_owned();
    let ctx = h.ctx.clone();
    h.state_mut().debug_checkpoint_restore(&ctx);
    h.run_steps(5);
    assert_eq!(h.state().debug_workspace_names(), ["alpha", "beta", "proj"], "the saved order is restored");
    assert_eq!(h.state().debug_active_workspace_name(), active);
    let row = workspace_row(&h, "alpha").center();
    h.event(egui::Event::PointerMoved(row));
    for pressed in [true, false] { h.event(egui::Event::PointerButton { pos: row, button: egui::PointerButton::Secondary, pressed, modifiers: egui::Modifiers::NONE }); }
    h.run_steps(3);
    assert!(egui_kittest::kittest::NodeT::accesskit_node(&h.get_by_label("위로 이동")).is_disabled(), "the first row cannot move up");
    shutdown(&base);
}

#[test]
fn closing_other_projects_preserves_the_active_project() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    for active in 0..3 {
        for closed in 0..3 {
            let (base, proj) = setup(&format!("project-selection-{active}-{closed}"));
            let mut roots=vec![proj.clone()];
            for name in ["second", "third"] {
                let path=base.join(name);std::fs::create_dir_all(&path).unwrap();roots.push(path);
            }
            let mut h=Harness::builder().with_size([1024.0,768.0])
                .build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
            for root in &roots[1..] { h.state_mut().debug_queue_action(kiln::app::Action::NewWorkspace(Some(root.clone()))); }
            h.run_steps(2);
            h.state_mut().debug_queue_action(kiln::app::Action::SelectWorkspace(active));
            h.state_mut().debug_queue_action(kiln::app::Action::CloseWorkspaceConfirmed(closed));
            h.run_steps(2);
            let expected=if active!=closed {&roots[active]} else {&roots[if closed==2 {1} else {closed+1}]};
            assert_eq!(h.state().debug_active_workspace_root().canonical().unwrap(),expected.canonical().unwrap(),"active={active}, closed={closed}");
            shutdown(&base);
        }
    }
}

#[test]
fn notification_session_navigation_replaces_the_zoom_target() {
    use kiln::app::Action;
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let (base,proj)=setup("notification-zoom");
    let mut h=Harness::builder().with_size([1200.0,800.0]).build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some()));
    let first=h.state().debug_focused_session().unwrap();
    h.key_press_modifiers(if cfg!(target_os="macos") {egui::Modifiers::MAC_CMD} else {egui::Modifiers::CTRL|egui::Modifiers::SHIFT},egui::Key::D);
    h.run_steps(3);
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some_and(|sid|sid!=first)));
    h.state_mut().debug_queue_action(Action::ToggleZoom(None));h.run_steps(3);
    h.state_mut().debug_queue_action(Action::RevealSession(first));h.run_steps(3);
    assert_eq!(h.state().debug_focused_session(),Some(first));
    assert!(h.state().debug_focused_is_visible(),"notification destination must be visible, not behind another zoomed panel");
    shutdown(&base);
}

#[test]
fn detached_and_existing_sessions_reveal_canvas_behind_wide_sidebar() {
    use kiln::app::Action;
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let(base,proj)=setup("sidebar-reveal");
    let mut h=Harness::builder().with_size([1000.0,720.0]).build_eframe(|cc|{
        let mut app=KilnApp::new(&cc.egui_ctx,Some(proj.clone())); app.debug_set_sidebar_width(320.0); app
    });
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some()));
    let sid=h.state().debug_focused_session().unwrap();
    h.key_press_modifiers(cmd_shift(),egui::Key::E);h.run_steps(3);
    assert!(h.state().debug_sheet_open());
    h.state_mut().debug_queue_action(Action::RevealSession(sid));h.run_steps(3);
    assert!(!h.state().debug_sheet_open(),"1000 - 320 is exclusive even though 1000 - 232 is not");
    h.key_press_modifiers(cmd_shift(),egui::Key::E);h.run_steps(3);
    assert!(h.state().debug_sheet_open());
    h.state_mut().debug_queue_action(Action::AttachSession(sid));h.run_steps(3);
    assert!(!h.state().debug_sheet_open(),"attaching from an inbox must reveal the destination");
    assert_eq!(h.state().debug_focused_session(),Some(sid));
    h.key_press_modifiers(cmd_shift(),egui::Key::E);h.run_steps(3);
    assert!(h.state().debug_sheet_open());
    h.state_mut().debug_queue_action(Action::OpenProjects);h.run_steps(3);
    h.get_by_label("새 프로젝트").click();h.run_steps(3);
    h.event(egui::Event::Text("Existing project".into()));h.run_steps(2);
    h.get_by_label("프로젝트 열기").click();h.run_steps(3);
    assert!(!h.state().debug_sheet_open(),"opening the existing project in terminal mode must reveal its work surface");
    shutdown(&base);
}

#[test]
fn blank_project_name_enter_keeps_rename_open() {
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let(base,proj)=setup("project-rename-empty");
    let mut h=Harness::builder().with_size([1000.0,720.0]).build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    h.state_mut().debug_begin_project_rename("   ");h.run_steps(3);
    h.key_press(egui::Key::Enter);h.run_steps(3);
    assert!(h.query_by_label("워크스페이스 이름 바꾸기").is_some());
    h.event(egui::Event::Text("Renamed project".into()));h.run_steps(2);
    h.key_press(egui::Key::Enter);h.run_steps(3);
    assert!(h.query_by_label("워크스페이스 이름 바꾸기").is_none());
    shutdown(&base);
}

#[test]
fn minimum_quit_confirmation_keeps_all_draft_actions_visible() {
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let (base,proj)=setup("quit-minimum-actions");
    let mut h=Harness::builder().with_size([1280.0,800.0]).build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some()));
    for n in 0..6 {
        let path=proj.join(format!("src/long_unsaved_document_number_{n}_for_quit_guard.rs"));
        std::fs::write(&path,"fn main() {}\n").unwrap();
        edit_file_without_saving(&mut h,path);
    }
    assert_eq!(h.state().debug_unsaved_items().len(),6);
    h.set_size(egui::vec2(720.0/1.3,440.0/1.3));h.run_steps(3);
    request_native_close(&mut h);
    h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.clear();
    h.run_steps(3);
    save_shot(&mut h,"quit_confirmation_minimum_130pct");
    for label in ["작성 내용 남기고 종료","변경 버리고 종료","취소"] {
        assert!(h.ctx.content_rect().contains_rect(h.get_by_label(label).rect()),"{label}: {:?}, viewport {:?}",h.get_by_label(label).rect(),h.ctx.content_rect());
    }
    h.get_by_label("취소").click();h.run_steps(2);
    assert_eq!(h.state().debug_unsaved_items().len(),6);
    shutdown(&base);
}

#[cfg(unix)]
#[test]
fn terminal_focus_reporting_tracks_search_tabs_and_modal_with_real_pty() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("terminal-focus");
    struct DaemonCleanup(PathBuf);
    impl Drop for DaemonCleanup { fn drop(&mut self) { shutdown(&self.0); } }
    let _cleanup = DaemonCleanup(base.clone());
    // Only this isolated daemon/session receives input. Capture raw protocol bytes
    // instead of inferring TUI behavior from GUI selection or focus flags.
    std::fs::write(proj.join("focus-probe.py"), r#"import os, sys, tty
from pathlib import Path
tty.setraw(0)
os.write(1, b'\x1b[?1004h')
Path('focus-ready').touch()
with open('focus-events', 'ab', buffering=0) as events:
    while True:
        data = os.read(0, 128)
        if not data:
            break
        events.write(data)
"#).unwrap();
    let events = proj.join("focus-events");
    let mut h = Harness::builder().with_size([1000.0, 700.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));
    h.event(egui::Event::Text("python3 focus-probe.py".into()));
    h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h, 10, |_| proj.join("focus-ready").exists()));
    let contains = |bytes: &[u8]| std::fs::read(&events).unwrap_or_default().windows(bytes.len()).any(|window| window == bytes);
    assert!(pump_until(&mut h, 5, |_| contains(b"\x1b[I")), "enabling focus events in the active terminal sends FocusIn");
    std::fs::write(&events, []).unwrap();
    h.key_press_modifiers(cmd(), egui::Key::F);
    assert!(pump_until(&mut h, 5, |_| contains(b"\x1b[O")), "search steals focus from the terminal application");
    std::fs::write(&events, []).unwrap();
    h.key_press(egui::Key::Escape);
    assert!(pump_until(&mut h, 5, |_| contains(b"\x1b[I")), "closing search restores application focus");
    std::fs::write(&events, []).unwrap();
    h.key_press_modifiers(cmd(), egui::Key::T);
    assert!(pump_until(&mut h, 5, |_| contains(b"\x1b[O")), "a hidden terminal receives FocusOut when a new tab opens");
    std::fs::write(&events, []).unwrap();
    h.key_press_modifiers(cmd_shift(), egui::Key::OpenBracket);
    assert!(pump_until(&mut h, 5, |_| contains(b"\x1b[I")), "returning to the tab sends FocusIn");
    std::fs::write(&events, []).unwrap();
    h.state_mut().debug_open_settings(1);
    assert!(pump_until(&mut h, 5, |_| contains(b"\x1b[O")), "settings modal blurs the application even without typing");
}

#[cfg(unix)]
#[test]
fn quick_terminal_owns_session_size_when_its_main_tab_is_visible() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("quick-size-owner");
    struct DaemonCleanup(PathBuf);
    impl Drop for DaemonCleanup { fn drop(&mut self) { shutdown(&self.0); } }
    let _cleanup = DaemonCleanup(base.clone());
    std::fs::write(proj.join("resize-probe.py"), r#"import os, signal
from pathlib import Path
log = os.open('resize-events', os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
signal.signal(signal.SIGWINCH, lambda *_: os.write(log, b'R'))
Path('resize-ready').touch()
while True:
    signal.pause()
"#).unwrap();
    let mut h = Harness::builder().with_size([1200.0, 800.0]).build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|t| !t.trim().is_empty())));
    let client = kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(), None).unwrap();
    let sessions = || match client.request(|req| kiln_proto::ClientMsg::ListSessions { req }, Duration::from_secs(2)).unwrap() {
        kiln_proto::ServerMsg::Sessions { sessions, .. } => sessions,
        other => panic!("unexpected {other:?}"),
    };
    let initial = sessions()[0].id;
    h.state_mut().debug_queue_action(kiln::app::Action::ToggleQuickTerminal);
    assert!(pump_until(&mut h, 10, |_| sessions().len() == 2));
    let quick = sessions().into_iter().find(|s| s.id != initial).unwrap().id;
    assert!(pump_until(&mut h, 10, |_| {
        match client.request(|req| kiln_proto::ClientMsg::ReadText { req, session: quick, history: 0 }, Duration::from_secs(2)) {
            Ok(kiln_proto::ServerMsg::Text { text, .. }) => text.lines().any(|line| line.trim_end().ends_with(['$', '%', '#'])),
            _ => false,
        }
    }), "wait for the quick terminal prompt before starting its resize probe");
    client.send(kiln_proto::ClientMsg::Input { session: quick, data: b"python3 resize-probe.py\r".to_vec() });
    assert!(pump_until(&mut h, 10, |_| proj.join("resize-ready").exists()));
    h.state_mut().debug_queue_action(kiln::app::Action::SelectPage(1));
    assert!(pump_until(&mut h, 5, |h| h.query_by_label("빠른 터미널 창에서 열려 있습니다").is_some()));
    for _ in 0..8 { h.step(); std::thread::sleep(Duration::from_millis(30)); }
    let events = proj.join("resize-events");
    std::fs::write(&events, []).unwrap();
    for _ in 0..24 { h.step(); std::thread::sleep(Duration::from_millis(30)); }
    assert!(std::fs::read(&events).unwrap().is_empty(), "two views must not repeatedly resize the same PTY");
    // Returning transfers ownership and keeps the exact session, instead of
    // manufacturing a second terminal merely to avoid the conflicting sizes.
    h.state_mut().debug_queue_action(kiln::app::Action::ReturnQuickTerminal);
    assert!(pump_until(&mut h, 5, |h| h.query_by_label("빠른 터미널 창에서 열려 있습니다").is_none()));
    assert_eq!(sessions().len(), 2);
    assert!(sessions().iter().any(|s| s.id == quick));
}

#[test]
fn workspace_task_rows_reveal_other_workspace_zoomed_split_and_quick_terminal() {
    use kiln::app::Action;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("workspace-task-navigation");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup { fn drop(&mut self) { shutdown(&self.0); } }
    let _cleanup = Cleanup(base.clone());
    let other = base.join("api-services");
    std::fs::create_dir_all(&other).unwrap();
    let mut h = Harness::builder().with_size([1280., 820.]).wgpu()
        .build_eframe(|cc| {
            let mut app = KilnApp::new(&cc.egui_ctx, Some(proj.clone()));
            app.debug_set_sidebar_width(320.);
            app.debug_set_shell(posix_shell("sh"));
            app
        });
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|text| !text.trim().is_empty())));
    let client = kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(), None).unwrap();
    let sessions = || match client.request(|req| kiln_proto::ClientMsg::ListSessions { req }, Duration::from_secs(2)).unwrap() {
        kiln_proto::ServerMsg::Sessions { sessions, .. } => sessions,
        other => panic!("unexpected response: {other:?}"),
    };
    let report = |session, title: &str, activity: &str| {
        let command = format!("printf '\\033]0;{title}\\007\\033]777;kiln-agent;{activity}\\007'; sleep 120\r");
        client.send(kiln_proto::ClientMsg::Input { session, data: command.into_bytes() });
    };
    let first = h.state().debug_focused_session().unwrap();
    // The sidebar row and the page tab of the active page share the accessible name.
    report(first, "API contract review", "waiting");
    assert!(pump_until(&mut h, 8, |h| h.query_all_by_label("API contract review · 입력 대기").next().is_some()));
    h.key_press_modifiers(cmd(), egui::Key::D);
    assert!(pump_until(&mut h, 10, |h| h.state().debug_pane_count() == 2 && h.state().debug_focused_session().is_some_and(|session| session != first)));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|text| !text.trim().is_empty())));
    let second = h.state().debug_focused_session().unwrap();
    report(second, "Frontend authentication", "running");
    assert!(pump_until(&mut h, 8, |h| h.query_all_by_label("Frontend authentication · 작업 중").next().is_some()));
    h.state_mut().debug_queue_action(Action::ToggleZoom(None));
    h.run_steps(3);
    h.state_mut().debug_queue_action(Action::NewWorkspace(Some(other.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_active_workspace_root().canonical().ok() == other.canonical().ok() && h.state().debug_focused_session().is_some_and(|session| session != first && session != second)));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|text| !text.trim().is_empty())));
    let third = h.state().debug_focused_session().unwrap();
    report(third, "API tests complete", "done");
    assert!(pump_until(&mut h, 8, |h| h.query_all_by_label("API tests complete · 완료").next().is_some()));

    // A click in a nonactive workspace must reveal the exact split, including a
    // split hidden by that page's existing zoom, without creating another PTY.
    h.get_by_label("API contract review · 입력 대기").click();
    assert!(pump_until(&mut h, 5, |h| h.state().debug_focused_session() == Some(first) && h.state().debug_focused_is_visible()));
    assert_eq!(h.state().debug_active_workspace_root().canonical().unwrap(), proj.canonical().unwrap());
    h.get_by_label("Frontend authentication · 작업 중").click();
    assert!(pump_until(&mut h, 5, |h| h.state().debug_focused_session() == Some(second) && h.state().debug_focused_is_visible()));
    assert_eq!(sessions().len(), 3);

    h.state_mut().debug_queue_action(Action::ToggleQuickTerminal);
    assert!(pump_until(&mut h, 10, |_| sessions().len() == 4));
    let quick = sessions().into_iter().find(|session| ![first, second, third].contains(&session.id)).unwrap().id;
    report(quick, "Release handoff", "waiting");
    assert!(pump_until(&mut h, 8, |h| h.query_by_label("빠른 터미널 · 입력 대기").is_some()));
    // kittest embeds the native quick viewport over the sidebar and fixes its
    // position. The two ordinary rows above use actual pointer clicks; dispatch
    // the same row action here to verify quick-window ownership transfer.
    h.state_mut().debug_queue_action(Action::SelectPage(1));
    assert!(pump_until(&mut h, 5, |h| h.query_by_label("빠른 터미널 창에서 열려 있습니다").is_some()));
    let quick_pane = h.state().debug_focused_pane_id().unwrap();
    h.state_mut().debug_queue_action(Action::RevealPane(quick_pane));
    let revealed = pump_until(&mut h, 5, |h| h.state().debug_focused_session() == Some(quick) && h.state().debug_focused_is_visible() && h.query_by_label("빠른 터미널 창에서 열려 있습니다").is_none());
    assert!(revealed, "quick {quick:?}, focused {:?}, visible {}, placeholder {}", h.state().debug_focused_session(), h.state().debug_focused_is_visible(), h.query_by_label("빠른 터미널 창에서 열려 있습니다").is_some());
    assert_eq!(sessions().len(), 4, "task navigation must reuse the selected PTY");
    h.run_steps(4);
    save_shot(&mut h, "app_workspace_task_sidebar_320");
}

#[test]
fn closing_last_pane_keeps_workspace_and_replaces_terminal() {
    check_closing_last_work_surface(false);
}

#[test]
fn closing_last_page_keeps_workspace_and_replaces_terminal() {
    check_closing_last_work_surface(true);
}

fn check_closing_last_work_surface(close_page: bool) {
    use kiln::app::Action;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup(if close_page { "close-last-page" } else { "close-last-pane" });
    use_posix_shell(&base);
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) { shutdown(&self.0); }
    }
    let _cleanup = Cleanup(base.clone());
    let other = base.join("other-project");
    std::fs::create_dir_all(&other).unwrap();
    let mut h = Harness::builder().with_size([1280.0, 800.0])
        .build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_session().is_some()));
    let original = h.state().debug_focused_session().unwrap();
    h.state_mut().debug_queue_action(Action::NewWorkspace(Some(other.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_session().is_some_and(|session| session != original)));
    let retained = h.state().debug_focused_session().unwrap();
    h.state_mut().debug_queue_action(Action::SelectWorkspace(0));
    assert!(pump_until(&mut h, 5, |h| h.state().debug_focused_session() == Some(original)));
    let original_pane = h.state().debug_focused_pane_id().unwrap();
    assert_eq!(h.state().debug_task_count(), 1);
    assert_eq!(h.state().debug_pane_count(), 1);

    // Removing the last page leaves a transient empty pages vector while NewPage
    // determines its cwd. This action previously panicked before creating a PTY.
    h.state_mut().debug_queue_action(if close_page { Action::ClosePage(0, true) } else { Action::ClosePane(original_pane, true) });
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_session().is_some_and(|session| session != original && session != retained)));
    let replacement = h.state().debug_focused_session().unwrap();
    assert_eq!(h.state().debug_workspace_count(), 2);
    assert_eq!(h.state().debug_active_workspace_root().canonical().unwrap(), proj.canonical().unwrap());
    assert_eq!(h.state().debug_task_count(), 1);
    assert_eq!(h.state().debug_pane_count(), 1);
    assert_ne!(h.state().debug_focused_pane_id(), Some(original_pane));
    let client = kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(), None).unwrap();
    let sessions = match client.request(|req| kiln_proto::ClientMsg::ListSessions { req }, Duration::from_secs(2)).unwrap() {
        kiln_proto::ServerMsg::Sessions { sessions, .. } => sessions,
        response => panic!("unexpected response: {response:?}"),
    };
    assert!(sessions.iter().any(|session| session.id == replacement && session.exited.is_none()));
    assert!(sessions.iter().any(|session| session.id == retained && session.exited.is_none()));
    assert!(sessions.iter().find(|session| session.id == original).is_none_or(|session| session.exited.is_some()));

    h.state_mut().debug_queue_action(Action::SelectWorkspace(1));
    assert!(pump_until(&mut h, 5, |h| h.state().debug_focused_session() == Some(retained)));
    assert!(pump_until(&mut h, 10, |h| {
        h.state().debug_focused_text().is_some_and(|text| {
            text.lines().any(|line| line.trim_end().ends_with(['$', '%', '#']))
        })
    }), "wait for the retained workspace shell before sending input");
    client.send(kiln_proto::ClientMsg::Input { session: retained, data: b"printf 'other-workspace-%s\\n' alive\r".to_vec() });
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|text| text.contains("other-workspace-alive"))));
    assert_eq!(h.state().debug_active_workspace_root().canonical().unwrap(), other.canonical().unwrap());
}

#[test]
fn language_switch_updates_settings_and_preserves_terminal_content() {
    use kiln_common::i18n::{self, Language};
    use egui_kittest::kittest::{By, NodeT};
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("languages");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) { shutdown(&self.0); i18n::set_language(Language::Korean); }
    }
    let _cleanup = Cleanup(base.clone());
    let mut h = Harness::builder().with_size([1280.0, 800.0]).wgpu()
        .build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|text| !text.trim().is_empty())));
    let session = h.state().debug_focused_session();
    let marker = "사용자 원문 / 日本語 / 中文";
    h.event(egui::Event::Text(format!("printf '%s\\n' '{marker}'")));
    h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_text().is_some_and(|text| text.contains(marker))), "terminal: {:?}", h.state().debug_focused_text());
    for language in [Language::English, Language::Japanese, Language::ChineseSimplified, Language::Korean] {
        h.state_mut().debug_open_settings(0);
        h.run_steps(3);
        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, i18n::tr("언어")).click();
        h.run_steps(2);
        h.get_by_label(language.native_name()).click();
        h.run_steps(3);
        assert_eq!(i18n::language(), language);
        assert_eq!(i18n::load_language(), language, "language must survive relaunch");
        for section in 0..6 {
            h.state_mut().debug_open_settings(section);
            h.run_steps(3);
            assert!(h.query_by_label(i18n::tr("닫기 (Esc)")).is_some(), "settings close is accessible: {language:?}, {section}");
            if language != Language::Korean {
                let untranslated: Vec<_> = h.query_all(By::new().predicate(|node| {
                    node.label().is_some_and(|label| {
                        label.chars().any(|c| ('가'..='힣').contains(&c)) && !label.contains(marker) && label != "한국어"
                    })
                })).map(|node| node.accesskit_node().label().unwrap_or_default().to_owned()).collect();
                assert!(untranslated.is_empty(), "untranslated app UI in {language:?}/{section}: {untranslated:?}");
            }
            if section == 0 {
                let directory = PathBuf::from("/tmp/kiln-localization-review");
                std::fs::create_dir_all(&directory).unwrap();
                h.render().unwrap().save(directory.join(format!("settings-{}.png",language.code()))).unwrap();
            }
        }
        h.key_press(egui::Key::Escape); h.run_steps(2);
        assert_eq!(h.state().debug_focused_session(), session);
        assert!(h.state().debug_focused_text().is_some_and(|text| text.contains(marker)), "user text must not be translated");
        // Text content alone misses stale font-atlas UVs: compare every rendered
        // galley against a fresh layout using the current font definitions.
        for clipped in &h.output().shapes {
            if let egui::Shape::Text(text) = &clipped.shape {
                let fresh = h.ctx.fonts_mut(|fonts| fonts.layout_job((*text.galley.job).clone()));
                let uv = |galley: &egui::Galley| galley.rows.iter()
                    .flat_map(|row| row.visuals.mesh.vertices.iter().map(|vertex| vertex.uv)).collect::<Vec<_>>();
                assert_eq!(uv(&text.galley), uv(&fresh), "stale font atlas after {language:?}: {:?}", text.galley.job.text);
            }
        }
    }
}

#[cfg(target_os="macos")]
#[test]
fn menu_bar_settings_request_reveals_existing_gui() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("menu-settings");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {fn drop(&mut self){shutdown(&self.0);}}
    let _cleanup = Cleanup(base);
    let mut h = Harness::builder().with_size([1280.0,800.0])
        .build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    h.run_steps(3);
    kiln::native_actions::request_settings().unwrap();
    h.run_steps(2);
    assert!(h.query_by_label("닫기 (Esc)").is_some());
    assert!(h.query_by_label("언어").is_some());
    assert!(!kiln::native_actions::take_settings_request());
}

#[cfg(unix)]
#[test]
fn agent_title_animation_reports_activity_and_agent_colors_without_hooks() {
    use kiln::app::Action;
    let _serial = SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let (base,proj) = setup("claude-title-status");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {fn drop(&mut self){shutdown(&self.0);}}
    let _cleanup=Cleanup(base.clone());
    let mut h=Harness::builder().with_size([1280.0,800.0]).build_eframe(|cc| {
        let mut app=KilnApp::new(&cc.egui_ctx,Some(proj.clone()));
        app.debug_set_shell(posix_shell("bash"));app
    });
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some()));
    let original=h.state().debug_focused_session().unwrap();
    h.state_mut().debug_queue_action(Action::NewPage);
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some_and(|s|s!=original)&&h.state().debug_focused_text().is_some_and(|text|!text.trim().is_empty())));
    let session=h.state().debug_focused_session().unwrap();
    let client=kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(),None).unwrap();
    let wait_process = |process: &str| {
        let deadline=Instant::now()+Duration::from_secs(5);
        loop {
            let kiln_proto::ServerMsg::Sessions{sessions,..}=client.request(|req|kiln_proto::ClientMsg::ListSessions{req},Duration::from_secs(1)).unwrap() else {panic!("sessions")};
            if sessions.iter().any(|s|s.id==session && s.fg_process.as_deref()==Some(process)) {break;}
            assert!(Instant::now()<deadline,"foreground {process} missing");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    // Replay the actual OSC title tokens emitted by Claude 2.1.289 through a PTY,
    // without hooks, process-name guesses or artificial telemetry.
    let theme=kiln_common::theme::Theme::current();
    for (frame,label,color) in [('◐',"작업 중",Some(theme.orange)),('◑',"작업 중",Some(theme.orange)),('✳',"세션 열림",None),('⠼',"작업 중",Some(theme.blue)),('◐',"작업 중",Some(theme.orange))] {
        client.send(kiln_proto::ClientMsg::Input{session,data:vec![3]});
        wait_process("bash");
        let process=if frame=='⠼'{"codex"}else{"claude"};
        client.send(kiln_proto::ClientMsg::Input{session,data:format!("printf '\\033]0;{frame} Claude lifecycle\\007'; (exec -a {process} /bin/sleep 120)\r").into_bytes()});
        let agent=if frame=='⠼'{"Codex"}else{"Claude Code"};
        let expected=format!("Claude lifecycle · {agent} · {label}");
        assert!(pump_until(&mut h,5,|h| {
            let arcs:Vec<_>=h.output().shapes.iter().filter_map(|shape|match &shape.shape {
                egui::Shape::Path(path) if path.points.len()==33 && [1.0,1.7].contains(&path.stroke.width) => Some(&path.stroke.color),
                _=>None,
            }).collect();
            h.query_all_by_label(&expected).next().is_some() && match color {
                Some(color)=>arcs.len()==3 && arcs.iter().all(|actual|**actual==egui::epaint::ColorMode::Solid(color)),
                None=>arcs.is_empty(),
            }
        }),"missing {expected} with expected agent color");
        wait_process(process);
        h.run_steps(2);
        let name=if process=="claude" {"claude"} else {"codex"};
        let pixels=(18.0*h.ctx.pixels_per_point()).ceil() as u32;
        let texture=h.ctx.data(|d|d.get_temp::<egui::TextureHandle>(egui::Id::new(("bundled-mark",name,pixels)))).expect("brand texture");
        let marks:Vec<_>=h.output().shapes.iter().filter_map(|s|match &s.shape {
            egui::Shape::Mesh(mesh) if mesh.texture_id==texture.id()=>Some(mesh.calc_bounds()), _=>None,
        }).collect();
        assert_eq!(marks.len(),3,"sidebar, tab and panel header must retain the brand, including while spinning");
        assert!(marks.iter().all(|r|r.size()==egui::vec2(18.0,18.0)));
        for (index,mark) in marks.iter().enumerate() {
            assert!(marks[index+1..].iter().all(|other|mark.center().distance(other.center())>24.0));
        }
        let arcs:Vec<_>=h.output().shapes.iter().filter_map(|shape|match &shape.shape {
            egui::Shape::Path(path) if path.points.len()==33 && [1.0,1.7].contains(&path.stroke.width) => Some(&path.stroke.color),
            _=>None,
        }).collect();
        if let Some(color)=color {
            assert_eq!(arcs.len(),3,"sidebar, tab and panel header must each animate");
            assert!(arcs.iter().all(|actual|**actual==egui::epaint::ColorMode::Solid(color)),"agent colors must agree across all surfaces");
        } else {assert!(arcs.is_empty(),"idle must stop animating");}
        if frame=='◑' || frame=='⠼' {
            h.render().unwrap().save(std::env::temp_dir().join(format!("kiln-agent-color-{}.png",if frame=='◑'{"claude"}else{"codex"}))).unwrap();
        }
        assert_eq!(h.state().debug_focused_session(),Some(session));
    }
    // The idle OSC title has NO brand marker. Identity must survive that real
    // PTY transition and the two native Codex approval-title blink phases.
    for (title,label) in [("⠋ Task | personal","작업 중"),("Task | personal","세션 열림"),
        ("[ ! ] Action Required | Task | personal","입력 대기"),("[ . ] Action Required | Task | personal","입력 대기"),
        ("Task | personal","세션 열림")] {
        client.send(kiln_proto::ClientMsg::Input{session,data:vec![3]});
        wait_process("bash");
        client.send(kiln_proto::ClientMsg::Input{session,data:format!("printf '\\033]0;{title}\\007'; (exec -a codex /bin/sleep 120)\r").into_bytes()});
        wait_process("codex");
        let expected=format!("Task | personal · Codex · {label}");
        let ok=pump_until(&mut h,5,|h|h.query_all_by_label(&expected).next().is_some());
        let snapshot=client.request(|req|kiln_proto::ClientMsg::ListSessions{req},Duration::from_secs(1)).unwrap();
        assert!(ok,"missing {expected}: {snapshot:?}");
        if label!="작업 중" {
            assert!(!h.output().shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Path(path) if path.points.len()==33 && [1.0,1.7].contains(&path.stroke.width))),"idle/waiting must stop busy animations");
        }
    }

}

#[cfg(unix)]
#[test]
fn ime_commits_reach_only_the_focused_pty_once_and_cancellation_sends_nothing() {
    use kiln::app::Action;
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let (base,proj)=setup("ime-pty-lifecycle");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {fn drop(&mut self){shutdown(&self.0);}}
    let _cleanup=Cleanup(base.clone());
    let capture_script=base.join("capture.py");
    std::fs::write(&capture_script,r#"import os, sys, termios, tty
old = termios.tcgetattr(0)
try:
    tty.setraw(0)
    with open(sys.argv[1], 'wb', buffering=0) as output:
        while True:
            data = os.read(0, 4096)
            if not data or data == b'\x04': break
            output.write(data)
finally:
    termios.tcsetattr(0, termios.TCSANOW, old)
"#).unwrap();
    let mut h=Harness::builder().with_size([1280.0,800.0]).build_eframe(|cc| {
        let mut app=KilnApp::new(&cc.egui_ctx,Some(proj));app.debug_set_shell(posix_shell("sh"));app
    });
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some_and(|s|!s.trim().is_empty())));
    let first=h.state().debug_focused_session().unwrap();
    let client=kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(),None).unwrap();
    let captured=base.join("first.bin");
    client.send(kiln_proto::ClientMsg::Input{session:first,data:format!("python3 '{}' '{}'\r",capture_script.display(),captured.display()).into_bytes()});
    assert!(pump_until(&mut h,10,|_|captured.exists()));
    let preedit=|text:&str|egui::Event::Ime(egui::ImeEvent::Preedit{text:text.into(),active_range_chars:Some(text.chars().count()..text.chars().count())});
    h.event(preedit("ㅎ"));h.step();h.event(preedit("한"));h.run_steps(2);
    assert!(std::fs::read(&captured).unwrap().is_empty(),"composition must remain local");
    h.event(preedit(""));h.event(egui::Event::Ime(egui::ImeEvent::Commit("한".into())));h.step();
    h.event(preedit("글"));h.step();h.event(preedit(""));h.event(egui::Event::Ime(egui::ImeEvent::Commit("글".into())));h.step();
    h.event(egui::Event::Text("a".into()));h.key_press(egui::Key::Backspace);h.key_press(egui::Key::Enter);
    // A trigger can arrive in the SAME native batch as the composition commit.
    for trigger in ["?","5"] {
        h.event(preedit("한"));h.step();
        h.event(preedit(""));h.event(egui::Event::Ime(egui::ImeEvent::Commit("한".into())));
        h.event(egui::Event::Text(trigger.into()));h.step();
    }
    let expected="한글a\u{7f}\r한?한5".as_bytes();
    assert!(pump_until(&mut h,5,|_|std::fs::read(&captured).unwrap()==expected),"committed text and following keys must arrive exactly once");
    h.event(preedit("잔"));h.run_steps(2);
    h.state_mut().debug_queue_action(Action::NewPage);
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some_and(|s|s!=first)&&h.state().debug_focused_text().is_some_and(|s|!s.trim().is_empty())));
    let second=h.state().debug_focused_session().unwrap();
    let captured_second=base.join("second.bin");
    client.send(kiln_proto::ClientMsg::Input{session:second,data:format!("python3 '{}' '{}'\r",capture_script.display(),captured_second.display()).into_bytes()});
    assert!(pump_until(&mut h,10,|_|captured_second.exists()));
    // Native cancellation arrives after focus transfer; it must not become text.
    h.event(preedit(""));h.event(egui::Event::Text("x".into()));
    assert!(pump_until(&mut h,5,|_|std::fs::read(&captured_second).unwrap()==b"x"));
    h.state_mut().debug_queue_action(Action::NextPage(-1));h.run_steps(3);
    assert_eq!(h.state().debug_focused_session(),Some(first));
    assert!(!h.output().shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(t) if t.galley.job.text.contains('잔'))),"old tab must not restore an IME overlay");
    h.event(preedit(""));h.key_press(egui::Key::Escape);
    let mut expected=expected.to_vec();expected.push(0x1b);
    assert!(pump_until(&mut h,5,|_|std::fs::read(&captured).unwrap()==expected));
    assert_eq!(std::fs::read(&captured_second).unwrap(),b"x");
}

#[test]
fn adaptive_long_titles_keep_controls_bounded_and_switch_restore_grid_working() {
    use kiln::app::Action;
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let (base,proj)=setup("adaptive-long-title");
    struct Cleanup(PathBuf);impl Drop for Cleanup{fn drop(&mut self){shutdown(&self.0);}}
    let _cleanup=Cleanup(base.clone());
    let mut h=Harness::builder().with_size([1100.0,700.0]).build_eframe(|cc|{
        let mut app=KilnApp::new(&cc.egui_ctx,Some(proj.clone()));
        app.debug_set_shell(posix_shell("bash"));app
    });
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some()));
    let client=kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(),None).unwrap();
    let titles=["첫 번째 프론트엔드 인증 흐름과 backend integration 상태를 검토하는 매우 긴 작업 제목입니다", "두 번째 데이터베이스 마이그레이션과 API compatibility 검증을 진행하는 매우 긴 작업 제목입니다", "세 번째 긴 검토 작업 제목과 terminal integration verification"];
    let mut panes=Vec::new();
    for (index,title) in titles.iter().enumerate() {
        if index>0 {
            h.key_press_modifiers(cmd(),egui::Key::D);
            assert!(pump_until(&mut h,10,|h|h.state().debug_pane_count()==index+1&&h.state().debug_focused_session().is_some()));
        }
        assert!(pump_until(&mut h, 10, |h| {
            h.state().debug_focused_text().is_some_and(|text| {
                text.lines().any(|line| line.ends_with(['$', '%', '#']))
            })
        }), "wait for the Bash prompt before starting foreground work in pane {index}");
        panes.push(h.state().debug_focused_pane_id().unwrap());
        let (busy,busy_name)=long_running(120);
        client.send(kiln_proto::ClientMsg::Input{session:h.state().debug_focused_session().unwrap(),data:format!("printf '\\033]0;{title}\\007'; {busy}\r").into_bytes()});
        assert!(pump_until(&mut h,10,|h|h.state().debug_busy_process(panes[index]).is_some_and(|name|name.contains(busy_name))));
    }
    h.run_steps(3);
    for scale in [1.0,1.3] {
        h.ctx.set_zoom_factor(scale);
        h.set_size(egui::vec2(720.0/scale,440.0/scale));h.run_steps(5);
        assert_eq!(h.state().debug_pane_rects().len(),1,"narrow layout must enter focus view");
        let restore=h.get_by_label("분할로 복원").rect();
        let grid=h.get_by_label("격자로 배치").rect();
        let combo=h.get_by_role(egui::accesskit::Role::ComboBox);
        let selector=combo.rect();
        for rect in [restore,grid,selector] {assert!(h.ctx.content_rect().contains_rect(rect),"scale {scale}: {rect:?}");}
        assert!(grid.right()<=restore.left()&&restore.right()<=selector.left(),"controls must not overlap");
        combo.click();h.run_steps(2);
        let target=if h.state().debug_focused_pane_id()==Some(panes[1]){0}else{1};
        h.get_by_label(&format!("{} · {}",target+1,titles[target])).click();h.run_steps(3);
        assert_eq!(h.state().debug_focused_pane_id(),Some(panes[target]));
        h.get_by_label("분할로 복원").click();h.run_steps(3);
        assert_eq!(h.state().debug_pane_rects().len(),3);
        assert!(h.query_by_label("분할로 복원").is_none());
        h.state_mut().debug_queue_action(Action::ToggleAutoFocus);h.run_steps(3);
        h.render().unwrap().save(std::env::temp_dir().join(format!("kiln-adaptive-long-title-{scale}.png"))).unwrap();
        if scale==1.3 {
            h.get_by_label("격자로 배치").click();h.run_steps(3);
            assert_eq!(h.state().debug_pane_count(),3,"grid action must preserve all sessions");
            h.set_size(egui::vec2(1100.0,700.0));h.run_steps(3);
            let rects=h.state().debug_pane_rects();
            assert_eq!(rects.len(),3);
            assert!(rects.iter().any(|(_,rect)|(rect.top()-rects[0].1.top()).abs()>20.0),"grid must create another row, not leave three horizontal splits");
            assert!(panes.iter().all(|pane|rects.iter().any(|(id,_)|id==pane)),"grid must preserve pane identities");
        }
    }
}

#[test]
fn direct_panel_actions_target_the_clicked_split_and_stay_inside_narrow_headers() {
    use kiln::app::Action;
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let (base,proj)=setup("panel-toolbar");
    struct Cleanup(PathBuf);impl Drop for Cleanup{fn drop(&mut self){shutdown(&self.0);}}
    let _cleanup=Cleanup(base.clone());
    use_posix_shell(&base);
    let mut h=Harness::builder().with_size([1100.0,700.0]).build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some()));
    h.get_by_label("오른쪽으로 나누기").click();
    h.run_steps(3);
    assert!(h.query_by_label("Claude Code").is_some());
    h.get_by_role_and_label(egui::accesskit::Role::Button,"터미널").click();
    assert!(pump_until(&mut h,10,|h|h.state().debug_pane_count()==2&&h.state().debug_focused_session().is_some()));
    let rects=h.state().debug_pane_rects();
    let left=rects.iter().min_by(|a,b|a.1.left().total_cmp(&b.1.left())).unwrap().0;
    let right=rects.iter().max_by(|a,b|a.1.left().total_cmp(&b.1.left())).unwrap().0;
    assert_eq!(h.state().debug_focused_pane_id(),Some(right));
    let button=h.get_all_by_label("아래로 나누기").min_by(|a,b|a.rect().left().total_cmp(&b.rect().left())).unwrap();
    button.click();
    h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::Button,"터미널").click();
    assert!(pump_until(&mut h,10,|h|h.state().debug_pane_count()==3&&h.state().debug_focused_session().is_some()));
    let rects=h.state().debug_pane_rects();
    let left_rect=rects.iter().find(|(id,_)|*id==left).unwrap().1;
    let right_rect=rects.iter().find(|(id,_)|*id==right).unwrap().1;
    assert!(left_rect.height()<right_rect.height()*0.6,"inactive left pane must split, not focused right pane");
    let close=h.get_all_by_label("패널 닫기").filter(|n|n.rect().left()<right_rect.left()).max_by(|a,b|a.rect().top().total_cmp(&b.rect().top())).unwrap();
    close.click();h.run_steps(4);
    assert_eq!(h.state().debug_pane_count(),2);
    assert!(h.state().debug_pane_rects().iter().any(|(id,_)|*id==right));
    // Force a reachable manual divider near its edge, including ~80pt fallback.
    h.state_mut().debug_queue_action(Action::ToggleSidebar);h.run_steps(3);
    h.set_size(egui::vec2(720.0,700.0));h.run_steps(3);
    for target in [180.0,120.0,80.0,40.0] {
        let rects=h.state().debug_pane_rects();
        let divider=(rects[0].1.right()+rects[1].1.left())*0.5;
        let y=(rects[0].1.top()+rects[0].1.bottom())*0.5;
        let origin=rects.iter().map(|r|r.1.left()).fold(f32::INFINITY,f32::min);
        // Node's minimum ratio limits the smallest test to its actual supported width.
        h.event(egui::Event::PointerMoved(egui::pos2(divider,y)));
        h.event(egui::Event::PointerButton{pos:egui::pos2(divider,y),button:egui::PointerButton::Primary,pressed:true,modifiers:egui::Modifiers::NONE});h.step();
        h.event(egui::Event::PointerMoved(egui::pos2(origin+target,y)));h.step();
        h.event(egui::Event::PointerButton{pos:egui::pos2(origin+target,y),button:egui::PointerButton::Primary,pressed:false,modifiers:egui::Modifiers::NONE});h.run_steps(3);
        if let Some(restore)=h.query_by_label("분할로 복원"){restore.click();h.run_steps(3);}
        let pane=h.state().debug_pane_rects().into_iter().min_by(|a,b|a.1.left().total_cmp(&b.1.left())).unwrap().1;
        let controls:Vec<_>=["패널 닫기","오른쪽으로 나누기","아래로 나누기","패널 작업"].into_iter().flat_map(|label|h.query_all_by_label(label)).filter(|n|n.rect().center().x<pane.right()).collect();
        assert!(!controls.is_empty());
        for node in &controls {assert!(pane.contains_rect(node.rect()),"target {target}: button {:?} outside {pane:?}",node.rect());assert!(node.rect().width()>=24.0);}
        for pair in controls.windows(2){assert!(!pair[0].rect().intersects(pair[1].rect()));}
        h.render().unwrap().save(std::env::temp_dir().join(format!("kiln-panel-toolbar-{target:.0}.png"))).unwrap();
    }
    // Closing the last idle pane creates an empty terminal, never closes the app.
    for (id,_) in h.state().debug_pane_rects(){h.state_mut().debug_queue_action(Action::ClosePane(id,false));}h.run_steps(5);
    assert_eq!(h.state().debug_pane_count(),1);
    assert!(!has_viewport_command(&h,egui::ViewportCommand::Close));
}

#[test]
fn running_close_opt_out_persists_only_on_confirmation_and_keeps_unsaved_guards() {
    use kiln::app::Action;
    use kiln_common::i18n::{self,Language};
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let (base,proj)=setup("close-opt-out");
    struct Cleanup(PathBuf);impl Drop for Cleanup{fn drop(&mut self){shutdown(&self.0);i18n::set_language(Language::Korean);}}
    let _cleanup=Cleanup(base.clone());
    use_posix_shell(&base);
    let mut h=Harness::builder().with_size([720.0/1.3,440.0/1.3]).build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some_and(|s|!s.trim().is_empty())));
    h.run_steps(3);
    let pane=h.state().debug_focused_pane_id().unwrap();
    let (busy,busy_name)=long_running(90);
    h.event(egui::Event::Text(busy));h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h,10,|h|h.state().debug_busy_process(pane).is_some_and(|p|p.contains(busy_name))));
    for language in Language::ALL {
        i18n::with_language(language,||{
            h.state_mut().debug_queue_action(Action::ClosePane(pane,false));h.run_steps(3);
            for key in ["다시 묻지 않기","취소","종료하고 닫기"] {
                let rect=h.get_by_label(i18n::tr(key)).rect();
                assert!(h.ctx.content_rect().contains_rect(rect),"{language:?}/{key}: {rect:?}");
            }
            h.render().unwrap().save(std::env::temp_dir().join(format!("kiln-close-opt-out-{}.png",language.code()))).unwrap();
            h.get_by_label(i18n::tr("다시 묻지 않기")).click();h.run_steps(2);
            h.get_by_label(i18n::tr("취소")).click();h.run_steps(3);
            assert!(h.state().debug_busy_process(pane).is_some());
        });
    }
    let settings=||serde_json::from_slice::<serde_json::Value>(&std::fs::read(base.join("cfg/state.json")).unwrap()).unwrap()["settings"]["confirm_close_running"].as_bool().unwrap();
    assert!(settings(),"checking and cancelling never changes the setting");
    h.state_mut().debug_queue_action(Action::ClosePane(pane,false));h.run_steps(3);
    h.get_by_label("다시 묻지 않기").click();h.run_steps(2);h.key_press(egui::Key::Escape);h.run_steps(3);
    assert!(settings());
    h.state_mut().debug_queue_action(Action::ClosePane(pane,false));h.run_steps(3);
    h.get_by_label("다시 묻지 않기").click();h.run_steps(2);
    h.get_by_label("종료하고 닫기").click();h.run_steps(5);
    assert!(!settings());assert_ne!(h.state().debug_focused_pane_id(),Some(pane));
    assert!(!has_viewport_command(&h,egui::ViewportCommand::Close));
    // Dropping the harness does not run eframe's shutdown hook. Without it,
    // the throttled autosave still references the just-killed pane/session;
    // a reconnect can expose its final frame before the live session list.
    // Exercise a normal app restart, including its forced final checkpoint.
    eframe::App::on_exit(h.state_mut());
    let saved:serde_json::Value=serde_json::from_slice(&std::fs::read(base.join("cfg/state.json")).unwrap()).unwrap();
    let saved_pane=&saved["workspaces"][0]["pages"][0]["panes"][0];
    assert_eq!(saved_pane["id"].as_u64(),h.state().debug_focused_pane_id());
    assert_eq!(saved_pane["session"].as_u64(),h.state().debug_focused_session());
    drop(h);
    let mut h=Harness::builder().with_size([1100.0,750.0]).build_eframe(|cc|KilnApp::new(&cc.egui_ctx,None));
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some_and(|s|!s.trim().is_empty())));
    h.run_steps(3);
    let pane=h.state().debug_focused_pane_id().unwrap();
    h.event(egui::Event::Text(long_running(90).0));h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h,10,|h|h.state().debug_busy_process(pane).is_some()));
    h.state_mut().debug_queue_action(Action::ClosePane(pane,false));h.run_steps(5);
    assert!(h.query_by_label("실행 중인 프로세스를 종료할까요?").is_none());
    assert_ne!(h.state().debug_focused_pane_id(),Some(pane));
    edit_file_without_saving(&mut h,proj.join("src/main.rs"));
    let dirty=h.state().debug_focused_pane_id().unwrap();
    h.state_mut().debug_queue_action(Action::ClosePane(dirty,false));h.run_steps(3);
    assert!(h.query_by_label("저장하지 않은 변경").is_some());
    assert!(h.query_by_label("다시 묻지 않기").is_none());
    h.get_by_label("취소").click();h.run_steps(3);
    h.state_mut().debug_open_settings(2);h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox,"실행 중인 프로세스를 종료하기 전 확인").click();h.run_steps(3);
    h.key_press(egui::Key::Escape);h.run_steps(3);
    // Existing global preference can be re-enabled in settings.
    h.state_mut().debug_queue_action(Action::NewPage);h.run_steps(4);
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some_and(|s|!s.trim().is_empty())));
    h.run_steps(3);
    let pane=h.state().debug_focused_pane_id().unwrap();
    h.event(egui::Event::Text(long_running(90).0));h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h,10,|h|h.state().debug_busy_process(pane).is_some()));
    h.state_mut().debug_queue_action(Action::ClosePane(pane,false));h.run_steps(3);
    assert!(h.query_by_label("실행 중인 프로세스를 종료할까요?").is_some());
}

#[test]
fn unified_tools_menu_switches_all_panels_without_replacing_terminal() {
    use kiln_common::i18n;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("unified-tools");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup { fn drop(&mut self) { shutdown(&self.0); } }
    let _cleanup = Cleanup(base.clone());
    let mut h = Harness::builder().with_size([1100., 700.]).wgpu()
        .build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_session().is_some()));
    let session = h.state().debug_focused_session();
    let panes = h.state().debug_pane_count();
    for theme in ["kiln-dark", "kiln-light"] {
        let ctx = h.ctx.clone(); h.state_mut().debug_set_theme(&ctx, theme);
        for (width, scale) in [(1100., 1.), (720., 1.), (720., 1.3)] {
            h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.0);
            h.ctx.set_zoom_factor(scale); h.run_steps(2);
            h.set_size(egui::vec2(width / scale, if width < 1000. {440. / scale} else {700. / scale})); h.run_steps(3);
            for target in ["원격 연결", "데이터베이스", "파일", "검색", "소스 제어", "GitHub", "문제"] {
                let entry = h.get_by_label(i18n::tr("도구"));
                assert!(h.ctx.content_rect().contains_rect(entry.rect()));
                entry.click(); h.run_steps(2);
                for label in ["파일", "검색", "소스 제어", "GitHub", "데이터베이스", "원격 연결", "문제"] {
                    let row = h.query_all_by_label(i18n::tr(label)).find(|node| (node.rect().height()-32.).abs()<0.1 && node.rect().width()>=220.).expect("complete tool row");
                    assert!(h.ctx.content_rect().contains_rect(row.rect()), "{label} outside viewport");
                    assert!(row.rect().width() <= 221., "{label}: tool menu expanded beyond its compact width");
                }
                if target == "원격 연결" {
                    save_shot(&mut h, &format!("app_tools_menu_{theme}_{}_{}", width as u32, (scale*100.) as u32));
                }
                h.query_all_by_label(i18n::tr(target)).find(|node| (node.rect().height()-32.).abs()<0.1 && node.rect().width()>=220.).unwrap().click();
                h.run_steps(3);
                assert!(h.state().debug_sheet_open());
                assert!(!egui::Popup::is_any_open(&h.ctx));
                if target == "데이터베이스" { h.get_by_label(i18n::tr("데이터베이스에 연결하세요")); }
                if target == "원격 연결" { h.get_by_label(i18n::tr("원격 연결")); }
                assert_eq!(h.state().debug_focused_session(), session);
                assert_eq!(h.state().debug_pane_count(), panes);
            }
        }
    }
    h.state_mut().debug_queue_action(kiln::app::Action::CloseSheet); h.run_steps(2);
    h.key_press_modifiers(cmd_shift(), egui::Key::B); h.run_steps(3);
    h.get_by_label(i18n::tr("데이터베이스에 연결하세요"));
}

/// A folder is context, not a unique identity: names, PTYs, layouts and drafts
/// survive independently when two workspaces point at exactly the same path.
#[test]
fn same_directory_named_workspaces_create_choose_restore_and_close_independently() {
    use kiln::app::Action;
    use egui_kittest::kittest::NodeT;
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let (base,proj)=setup("named-workspaces");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {fn drop(&mut self){shutdown(&self.0);}}
    let _cleanup=Cleanup(base.clone());
    use_posix_shell(&base);
    let mut h=Harness::builder().with_size([1100.,760.]).wgpu().build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some() && h.state().debug_focused_text().is_some_and(|text|!text.trim().is_empty())), "original terminal must have produced output before workspace navigation");
    let original=h.state().debug_focused_session().unwrap();
    h.state_mut().debug_queue_action(Action::NewAgentTask);h.run_steps(4);
    type_into_prompt(&mut h,"Review API contract independently");
    assert_eq!(h.state().debug_workspace_prompts(),vec!["Review API contract independently"]);
    h.state_mut().debug_queue_action(Action::CloseSheet);h.run_steps(3);
    h.get_by_label("새 워크스페이스").click();h.run_steps(4);
    let input=h.query_all_by_label("워크스페이스 이름").find(|n|n.accesskit_node().role()==egui::accesskit::Role::TextInput).expect("name input");
    input.focus();h.run_steps(2);h.key_press_modifiers(egui::Modifiers::COMMAND,egui::Key::A);h.run_steps(2);h.event(egui::Event::Text("Documentation review".into()));h.run_steps(3);
    h.render().unwrap().save(std::env::temp_dir().join("kiln015-new-workspace.png")).unwrap();
    assert!(h.ctx.content_rect().contains_rect(h.get_by_label("만들기").rect()));
    h.get_by_label("만들기").click();
    assert!(pump_until(&mut h,10,|h|h.state().debug_workspace_count()==2 && h.state().debug_focused_session().is_some_and(|s|s!=original)));
    let second=h.state().debug_focused_session().unwrap();
    assert_eq!(h.state().debug_active_workspace_name(),"Documentation review");
    h.state_mut().debug_queue_action(Action::RenameWorkspace(1,"proj".into()));h.run_steps(3);
    assert_eq!(h.state().debug_active_workspace_name(),"Documentation review","rename must not create a duplicate name within the folder");
    h.state_mut().debug_queue_action(Action::RenameWorkspace(1,"bad\nname".into()));h.run_steps(3);
    assert_eq!(h.state().debug_active_workspace_name(),"Documentation review");
    assert_eq!(h.state().debug_active_workspace_root(),proj.canonical().unwrap());
    h.state_mut().debug_queue_action(Action::NewAgentTask);h.run_steps(4);
    type_into_prompt(&mut h,"Write separate documentation");
    assert_eq!(h.state().debug_workspace_prompts(),vec!["Review API contract independently","Write separate documentation"]);
    h.state_mut().debug_queue_action(Action::CloseSheet);h.run_steps(3);
    let ctx=h.ctx.clone();h.state_mut().debug_split(&ctx,true);
    assert!(pump_until(&mut h,10,|h|h.state().debug_pane_count()==2 && h.state().debug_pane_sessions().len()==2));
    let layouts=h.state().debug_workspace_panes();assert_eq!(layouts[0].len(),1);assert_eq!(layouts[1].len(),2);
    assert!(layouts[0].iter().all(|id|!layouts[1].contains(id)));
    // A normal folder-open must retain the currently active same-root workspace.
    h.state_mut().debug_queue_action(Action::NewWorkspace(Some(proj.clone())));h.run_steps(3);
    assert_eq!(h.state().debug_active_workspace_name(),"Documentation review");
    // JSON checkpoint/restore is the exact app persistence path, retaining the
    // active workspace, both prompts and all existing terminal identities.
    h.state_mut().debug_checkpoint_restore(&ctx);h.run_steps(5);
    assert_eq!(h.state().debug_workspace_count(),2);
    assert_eq!(h.state().debug_active_workspace_name(),"Documentation review");
    assert_eq!(h.state().debug_workspace_panes(),layouts);
    assert_eq!(h.state().debug_workspace_prompts(),vec!["Review API contract independently","Write separate documentation"]);
    h.state_mut().debug_queue_action(Action::NewWorkspace(None));h.run_steps(4);
    // Choosing an existing workspace does not create another terminal.
    h.query_all_by_label("proj").find(|n|n.accesskit_node().role()==egui::accesskit::Role::Button && n.rect().left()>300.).expect("existing workspace in dialog").click();h.run_steps(4);
    assert_eq!(h.state().debug_active_workspace_name(),"proj");
    assert_eq!(h.state().debug_focused_session(),Some(original));
    h.state_mut().debug_queue_action(Action::NewWorkspace(None));h.run_steps(3);
    h.get_by_label("취소").click();h.run_steps(3);assert_eq!(h.state().debug_workspace_count(),2);
    h.state_mut().debug_queue_action(Action::CloseWorkspace(1));h.run_steps(3);
    assert!(h.query_by_label("변경 버리고 워크스페이스 닫기").is_some(),"closing an independent workspace still protects its drafts");
    h.get_by_label("취소").click();h.run_steps(3);assert_eq!(h.state().debug_workspace_count(),2);
    h.state_mut().debug_queue_action(Action::CloseWorkspaceConfirmed(1));h.run_steps(4);
    assert_eq!(h.state().debug_workspace_count(),1);assert_eq!(h.state().debug_focused_session(),Some(original));
    assert_eq!(h.state().debug_workspace_prompts(),vec!["Review API contract independently"]);
    let client=kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(),None).unwrap();
    let same_session=h.state().debug_focused_session()==Some(original);
    let screen=h.state().debug_focused_text();
    assert!(same_session && screen.as_ref().is_some_and(|text|!text.trim().is_empty()), "before terminal input: original_session={same_session}, screen_present={}, screen_nonempty={}",screen.is_some(),screen.as_ref().is_some_and(|text|!text.trim().is_empty()));
    client.send(kiln_proto::ClientMsg::Input{session:original,data:b"printf 'original-workspace-%s\\n' alive\r".to_vec()});
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some_and(|t|t.contains("original-workspace-alive"))),"focused terminal: {:?}",h.state().debug_focused_text());
    let sessions=match client.request(|req|kiln_proto::ClientMsg::ListSessions{req},Duration::from_secs(2)).unwrap(){kiln_proto::ServerMsg::Sessions{sessions,..}=>sessions,r=>panic!("{r:?}")};
    assert!(sessions.iter().find(|s|s.id==second).is_none_or(|s|s.exited.is_some()));
}

#[test]
fn named_workspace_dialog_fits_long_names_in_four_languages_at_minimum_size() {
    use kiln::app::Action;
    use kiln_common::i18n::{self,Language,tr};
    use egui_kittest::kittest::NodeT;
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let (base,proj)=setup("workspace-dialog-layout");
    struct Cleanup(PathBuf);impl Drop for Cleanup{fn drop(&mut self){shutdown(&self.0);i18n::set_language(Language::Korean);}}
    let _cleanup=Cleanup(base.clone());
    let mut h=Harness::builder().with_size([720.,440.]).wgpu().build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    let long_name="긴워크스페이스이름".repeat(10);
    h.state_mut().debug_begin_project_rename(&long_name);h.run_steps(2);h.key_press(egui::Key::Enter);h.run_steps(3);
    let ctx=h.ctx.clone();
    h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(1.);
    h.ctx.set_zoom_factor(1.3);h.run_steps(3);h.set_size(egui::vec2(720./1.3,440./1.3));h.run_steps(4);
    for language in [Language::Korean,Language::English,Language::Japanese,Language::ChineseSimplified] {
        i18n::set_language(language);
        for theme in ["kiln-dark","kiln-light"] {
            h.state_mut().debug_set_theme(&ctx,theme);
            h.state_mut().debug_queue_action(Action::NewWorkspace(None));h.run_steps(6);
            let viewport=h.ctx.content_rect();
            for label in [tr("만들기"),tr("취소")] {assert!(viewport.contains_rect(h.get_by_label(label).rect()),"{language:?} {theme} {label} outside viewport");}
            for node in h.get_all_by_role(egui::accesskit::Role::TextInput){assert!(viewport.contains_rect(node.rect()));}
            let long=h.query_all_by_label(&long_name).find(|n|n.accesskit_node().role()==egui::accesskit::Role::Button && n.rect().left()>80.).expect("long existing workspace button");
            assert!(viewport.contains_rect(long.rect()),"long name must truncate inside dialog");
            h.render().unwrap().save(std::env::temp_dir().join(format!("kiln015-workspace-{language:?}-{theme}-minimum.png"))).unwrap();
            h.get_by_label(tr("취소")).click();h.run_steps(3);
        }
    }
}

#[test]
fn submitted_database_write_blocks_forced_close_and_quit_until_complete() {
    use kiln::app::Action;
    use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let(base,proj)=setup("db-write-close-guard");
    struct Cleanup(PathBuf);impl Drop for Cleanup {fn drop(&mut self){shutdown(&self.0);}}
    let _cleanup=Cleanup(base);
    let mut h=Harness::builder().with_size([1100.0,760.0]).build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj)));
    let applying=Arc::new(AtomicBool::new(true));
    let pane=h.state_mut().debug_blocked_database_tool(applying.clone());h.run_steps(3);
    for action in [Action::ClosePane(pane,true),Action::ClosePage(0,true),Action::CloseWorkspaceConfirmed(0),Action::QuitPreservingDrafts,Action::QuitConfirmed] {
        h.state_mut().debug_queue_action(action);h.run_steps(3);
        assert!(h.state().debug_tool_keys().contains(&"guard-fixture".into()),"a forced close must preserve the pending write tool");
        assert!(!has_viewport_command(&h,egui::ViewportCommand::Close),"quit must not discard an in-flight submitted write");
    }
    request_native_close(&mut h);assert!(has_viewport_command(&h,egui::ViewportCommand::CancelClose));
    h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.clear();
    applying.store(false,Ordering::SeqCst);
    h.state_mut().debug_queue_action(Action::ClosePane(pane,true));h.run_steps(3);
    assert!(!h.state().debug_tool_keys().contains(&"guard-fixture".into()),"completed writes release the close guard");
}

/// Owned fake CLI: exercises the real GUI -> PTY -> hook -> updater -> exact resume path.
#[cfg(unix)]
#[test]
fn cli_update_restarts_each_exact_conversation_and_account() {
    for tool in kiln_accounts::Tool::NATIVE {cli_update_fixture(tool);}
}
#[cfg(unix)]
fn cli_update_fixture(tool: kiln_accounts::Tool) {
    use kiln::app::{Action,agent_runtime};
    use kiln_accounts::Tool;
    use std::os::unix::fs::PermissionsExt;
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let(base,proj)=setup("cli-update-resume");
    struct Cleanup(PathBuf,Option<std::ffi::OsString>,Option<std::ffi::OsString>);
    impl Drop for Cleanup {fn drop(&mut self){shutdown(&self.0);unsafe {if let Some(path)=&self.1 {std::env::set_var("PATH",path);}else {std::env::remove_var("PATH");} if let Some(path)=&self.2 {std::env::set_var("KILN_ANTIGRAVITY_DIR",path);}else {std::env::remove_var("KILN_ANTIGRAVITY_DIR");}}}}
    let _cleanup=Cleanup(base.clone(),std::env::var_os("PATH"),std::env::var_os("KILN_ANTIGRAVITY_DIR"));
    unsafe {std::env::set_var("KILN_ANTIGRAVITY_DIR",base.join("agy"));}
    let bin=base.join("bin");std::fs::create_dir_all(&bin).unwrap();
    let cli=if tool==Tool::Codex {let dir=base.join("lib/node_modules/@openai/codex/bin");std::fs::create_dir_all(&dir).unwrap();let cli=dir.join("codex");std::os::unix::fs::symlink(&cli,bin.join("codex")).unwrap();cli} else {bin.join(tool.program())};
    if tool==Tool::Codex {
        let npm=bin.join("npm");std::fs::write(&npm,format!("#!/bin/sh\ncase \"$1\" in root) printf '%s\\n' '{}' ;; install) printf '%s' 2.1.2 > '{}' ;; *) exit 2 ;; esac\n",base.join("lib/node_modules").display(),cli.with_file_name("version").display())).unwrap();std::fs::set_permissions(npm,std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(&cli,r#"#!/usr/bin/python3
import sys,os,json,signal,subprocess
from pathlib import Path
version=Path(__file__).resolve().with_name('version')
args=sys.argv[1:]
if args==['--version']:
 print(version.read_text());sys.exit(0)
if args==['update']:
 version.write_text('2.1.2');sys.exit(0)
with Path(__file__).resolve().with_name('argv.jsonl').open('a') as log: log.write(json.dumps(args)+'\n')
if '--resume' in args: cid=args[args.index('--resume')+1]
elif 'resume' in args: cid=args[args.index('resume')+1]
elif '--conversation' in args: cid=args[args.index('--conversation')+1]
else:
 count=Path(__file__).resolve().with_name('count');n=int(count.read_text())+1 if count.exists() else 1;count.write_text(str(n));cid=f'{n:08x}-1234-1234-1234-123456789abc'
if Path(__file__).name=='agy':
 # Like agy: prompts only through --prompt-interactive, no hooks, and the open conversation's presence lock.
 rest=[a for i,a in enumerate(args) if a not in ('--conversation','--prompt-interactive') and (i==0 or args[i-1] not in ('--conversation','--prompt-interactive'))]
 if rest: print('Error: unexpected argument '+repr(rest[0]),flush=True);sys.exit(2)
 presence=Path(os.environ.get('ANTIGRAVITY_APP_DATA_DIR') or os.environ['KILN_ANTIGRAVITY_DIR'])/'presence';presence.mkdir(parents=True,exist_ok=True);held=open(presence/(cid+'.lock'),'w')
 groups=[]
elif '--settings' in args: groups=json.loads(args[args.index('--settings')+1])['hooks']['SessionStart']
else:
 import re
 inline=next(a for a in args if a.startswith('hooks.SessionStart='))
 command=json.loads(re.search(r'command=("(?:\\.|[^"])*")',inline)[1])
 groups=[{'hooks':[{'command':command}]}]
for group in groups:
 for hook in group['hooks']:
  result=subprocess.run(hook['command'],shell=True,input=json.dumps({'hook_event_name':'SessionStart','session_id':cid,'cwd':os.getcwd()}).encode())
  if result.returncode: sys.exit(4)
signal.signal(signal.SIGINT,lambda *a:sys.exit(0))
print('READY '+cid+' '+version.read_text(),flush=True)
while True:
 line=sys.stdin.readline()
 if not line: break
"#).unwrap();std::fs::set_permissions(&cli,std::fs::Permissions::from_mode(0o700)).unwrap();std::fs::write(cli.with_file_name("version"),"2.1.1").unwrap();
    unsafe {std::env::set_var("PATH",format!("{}:{}",bin.display(),std::env::var("PATH").unwrap_or_default()));}
    let mut h=Harness::builder().with_size([1100.,720.]).wgpu().build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some()));
    let (mut account_env, account_store) = kiln_accounts::Env::sandbox(&base.join("accounts"), false);
    account_env.antigravity_identity = std::sync::Arc::new(|secret| kiln_accounts::antigravity::access_token(secret));
    let home = account_env.home.clone();
    let manager = kiln_accounts::AccountManager::with_env(account_env);
    h.state_mut().debug_set_accounts(manager.clone());
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    let sign_in=|email:&str| {
        if tool == Tool::Antigravity && tool.has_accounts() {
            use kiln_accounts::CredentialStore;
            account_store.set(kiln_accounts::antigravity::SERVICE, kiln_accounts::antigravity::ACCOUNT,
                &serde_json::json!({"token":{"access_token":email,"refresh_token":"fixture-only"}}).to_string()).unwrap();
        }
        std::fs::write(home.join(".claude/.credentials.json"),r#"{"claudeAiOauth":{"accessToken":"fixture-only","refreshToken":"fixture-only"}}"#).unwrap();
        std::fs::write(home.join(".claude.json"),serde_json::json!({"oauthAccount":{"emailAddress":email}}).to_string()).unwrap();if tool==Tool::Codex {
            use base64::Engine;
            let claims=base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::json!({"email":email}).to_string());
            std::fs::create_dir_all(home.join(".codex")).unwrap();
            std::fs::write(home.join(".codex/auth.json"),serde_json::json!({"tokens":{"id_token":format!("x.{claims}.x"),"access_token":"fixture-only","refresh_token":"fixture-only"}}).to_string()).unwrap();
        }
        if tool.has_accounts() {manager.save_current(tool,"").unwrap();}
    };
    h.state_mut().debug_set_agent_presentation(kiln::app::agent_gui::Presentation::Terminal);
    sign_in("fixture-a@example.invalid");h.state_mut().debug_queue_action(Action::LaunchAgent{program:tool.program().into(),cwd:proj.clone(),context:"fixture context".into(),request:"fixture task request".into()});
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some_and(|text|text.contains("READY"))));
    let sid_a=h.state().debug_focused_session().unwrap();let pane_a=h.state().debug_focused_pane_id().unwrap();let spec_a=h.state().debug_focused_launch_spec().unwrap();let path_a=agent_runtime::record_path(&spec_a).unwrap();
    assert!(pump_until(&mut h,10,|_|agent_runtime::read(&path_a).is_ok_and(|r|r.confirmed)),"{tool:?} conversation was not confirmed");let a=agent_runtime::read(&path_a).unwrap();
    assert!(a.request_started);
    let output=std::process::Command::new(spec_a.program.as_ref().unwrap()).args(&spec_a.args).envs(spec_a.env.clone()).current_dir(&proj).output().unwrap();
    assert!(output.status.success(),"{}",String::from_utf8_lossy(&output.stderr));
    let starts=std::fs::read_to_string(cli.with_file_name("argv.jsonl")).unwrap();
    let starts=starts.lines().map(|s|serde_json::from_str::<Vec<String>>(s).unwrap()).collect::<Vec<_>>();
    assert_eq!(starts.len(),2);assert!(starts[0].iter().any(|s|s.contains("fixture task request")));
    assert!(!starts[1].iter().any(|s|s.contains("fixture task request")));assert!(starts[1].contains(a.conversation.as_ref().unwrap()));
    if tool==Tool::Antigravity {assert_eq!(starts[0][0],"--prompt-interactive");assert_eq!(starts[1],["--conversation",a.conversation.as_ref().unwrap().as_str()]);}
    sign_in("fixture-b@example.invalid");h.state_mut().debug_queue_action(Action::DirectAgent{tool,cwd:Some(proj.clone())});
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_pane_id()!=Some(pane_a)&&h.state().debug_focused_text().is_some_and(|text|text.contains("READY"))));
    let sid_b=h.state().debug_focused_session().unwrap();let pane_b=h.state().debug_focused_pane_id().unwrap();let spec_b=h.state().debug_focused_launch_spec().unwrap();let path_b=agent_runtime::record_path(&spec_b).unwrap();
    assert!(pump_until(&mut h,10,|_|agent_runtime::read(&path_b).is_ok_and(|r|r.confirmed)),"{tool:?} conversation was not confirmed");let b=agent_runtime::read(&path_b).unwrap();assert_ne!(a.conversation,b.conversation);
    if tool.has_accounts() {assert_ne!(a.spec.env,b.spec.env);} else {assert!(!a.spec.env.iter().chain(&b.spec.env).any(|(k,_)|k=="KILN_AGENT_PROFILE"));}
    h.state_mut().debug_cli_fixture_update(tool,bin.join(tool.program()));
    assert!(pump_until(&mut h,15,|_|agent_runtime::read(&path_a).is_ok_and(|r|r.confirmed&&r.version=="2.1.2")&&agent_runtime::read(&path_b).is_ok_and(|r|r.confirmed&&r.version=="2.1.2")));
    assert_eq!(agent_runtime::read(&path_a).unwrap().conversation,a.conversation);assert_eq!(agent_runtime::read(&path_b).unwrap().conversation,b.conversation);
    assert_eq!(agent_runtime::read(&path_a).unwrap().spec.env,a.spec.env);assert_eq!(agent_runtime::read(&path_b).unwrap().spec.env,b.spec.env);
    h.state_mut().debug_queue_action(Action::RevealPane(pane_a));h.run_steps(4);let new_a=h.state().debug_focused_session().unwrap();assert_ne!(new_a,sid_a);
    h.state_mut().debug_queue_action(Action::RevealPane(pane_b));h.run_steps(4);assert_ne!(h.state().debug_focused_session().unwrap(),sid_b);

}

#[test]
fn workspace_conversation_link_menu_requires_accounts_and_scopes_the_status_dialog() {
    use kiln::app::Action;
    use kiln_accounts::Tool;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (base, proj) = setup("workspace-conversation-menu");
    struct Homes(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for Homes { fn drop(&mut self) { for (key, old) in &self.0 { unsafe { if let Some(value) = old { std::env::set_var(key, value); } else { std::env::remove_var(key); } } } } }
    let _homes = Homes(["CLAUDE_CONFIG_DIR", "CODEX_HOME"].into_iter().map(|key| {
        let old = std::env::var_os(key);
        let root = base.join(key); std::fs::create_dir_all(&root).unwrap();
        unsafe { std::env::set_var(key, root); }
        (key, old)
    }).collect());
    struct Cleanup(PathBuf);
    impl Drop for Cleanup { fn drop(&mut self) { shutdown(&self.0); } }
    let _cleanup = Cleanup(base.clone());
    let mut h = Harness::builder().with_size([1100.0, 760.0]).wgpu().build_eframe(|cc| KilnApp::new(&cc.egui_ctx, Some(proj.clone())));
    assert!(pump_until(&mut h, 10, |h| h.state().debug_focused_session().is_some()));
    h.state_mut().debug_set_sidebar_width(240.0);
    h.state_mut().debug_begin_project_rename("Sync workspace"); h.run_steps(2);
    h.key_press(egui::Key::Enter); h.run_steps(2);
    h.query_all_by_label("Sync workspace").find(|n| n.rect().height() >= 44.0).expect("workspace row").click_secondary(); h.run_steps(2);
    assert!(h.query_by_label("대화 연동").is_some());
    assert!(h.query_by_label("계정 설정 열기").is_some());
    h.state_mut().debug_queue_action(Action::ToggleWorkspaceConversationSync(0)); h.run_steps(2);
    assert!(h.query_by_label("대화 연동 해제").is_none());
    h.key_press(egui::Key::Escape); h.run_steps(2);
    // Synthetic saved accounts; no provider login, model turn or real namespace access.
    let manager = h.state().debug_accounts();
    let home = base.join("accounts/home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(home.join(".claude/.credentials.json"), r#"{"claudeAiOauth":{"accessToken":"fixture-only","refreshToken":"fixture-only"}}"#).unwrap();
    std::fs::write(home.join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"fixture@example.invalid"}}"#).unwrap();
    manager.save_current(Tool::Claude, "Fixture Claude").unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    use base64::Engine;
    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"email":"fixture@example.invalid"}"#);
    std::fs::write(home.join(".codex/auth.json"), serde_json::json!({"tokens":{"id_token":format!("x.{claims}.x"),"access_token":"fixture-only","refresh_token":"fixture-only"}}).to_string()).unwrap();
    manager.save_current(Tool::Codex, "Fixture Codex").unwrap();
    // The saved pair points only at the fixture. The empty workspace has no transcripts.
    h.query_all_by_label("Sync workspace").find(|n| n.rect().height() >= 44.0).expect("workspace row").click_secondary(); h.run_steps(2);
    h.get_by_label("대화 연동").click(); h.run_steps(3);
    assert!(h.query_by_label("같은 폴더에서 /resume으로 정본을 여세요. Kiln 안에서는 이전 에이전트를 중지한 뒤 이어갑니다.").is_some());
    assert!(pump_until(&mut h, 10, |h| h.query_by_label("연결됨 · 해당 폴더에서 대화를 찾지 못함").is_some()));
    assert!(h.query_by_label("Claude Code: Fixture Claude · Codex: Fixture Codex").is_some());
    assert!(h.query_by_label("사본을 만들 계정").is_some());
    assert!(h.query_by_label("중앙 대화 기록으로 연동합니다. Antigravity 원본도 수집하며, 변경 내용은 Claude Code와 Codex에만 복사합니다.").is_some());
    let panes_before = h.state().debug_pane_count();
    h.key_press_modifiers(cmd(), egui::Key::D); h.run_steps(3);
    assert_eq!(h.state().debug_pane_count(), panes_before, "status dialog must block underlying workspace shortcuts");
    h.render().unwrap().save(std::env::temp_dir().join("kiln-workspace-link-dialog.png")).unwrap();
    h.get_by_label("닫기 (Esc)").click(); h.run_steps(2);
    let other = base.join("other"); std::fs::create_dir_all(&other).unwrap();
    h.state_mut().debug_queue_action(Action::CreateWorkspace { root: other, name: "Unlinked workspace".into() }); h.run_steps(3);
    let ctx = h.ctx.clone(); h.state_mut().debug_checkpoint_restore(&ctx); h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Unlinked workspace").click_secondary(); h.run_steps(2);
    assert!(h.query_by_label("대화 연동 해제").is_none());
    assert!(h.query_by_label("대화 연동").is_some());
    h.key_press(egui::Key::Escape); h.run_steps(2);
    assert!(pump_until(&mut h, 10, |h| h.query_by_label("대화 연동됨 · 대화 대기").is_some()), "restored workspace sync must finish discovery before clicking its idle badge");
    h.get_by_label("대화 연동됨 · 대화 대기").click(); h.run_steps(2);
    assert!(h.query_by_label("Claude Code: Fixture Claude · Codex: Fixture Codex").is_some());
    h.get_by_label("닫기 (Esc)").click(); h.run_steps(2);
    h.query_all_by_label("Sync workspace").find(|n| n.rect().height() >= 44.0).expect("workspace row").click_secondary(); h.run_steps(2);
    assert!(h.query_by_label("대화 연동 해제").is_some());
    h.render().unwrap().save(std::env::temp_dir().join("kiln-workspace-link-menu.png")).unwrap();
    h.get_by_label("대화 연동 해제").click(); h.run_steps(2);
    h.query_all_by_label("Sync workspace").find(|n| n.rect().height() >= 44.0).expect("workspace row").click_secondary(); h.run_steps(2);
    assert!(h.query_by_label("대화 연동 해제").is_none());
    assert!(h.query_by_label("대화 연동").is_some());
}

/// No provider calls: a native PTY child emits a structured capacity failure and exits.
#[cfg(unix)]
#[test]
fn capacity_failure_resumes_exact_session_once_and_cancel_stops_the_countdown() {
    capacity_recovery_fixture(false);
}
/// No provider calls: a native PTY child emits a structured capacity failure and keeps reading input.
#[cfg(unix)]
#[test]
fn capacity_failure_in_an_open_agent_continues_in_the_same_session_and_cancel_stops_the_countdown() {
    capacity_recovery_fixture(true);
}
#[cfg(unix)]
fn capacity_recovery_fixture(idle: bool) {
    use kiln::app::{Action,agent_runtime};
    use kiln_accounts::Tool;
    use std::os::unix::fs::PermissionsExt;
    use base64::Engine;
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let(base,proj)=setup("capacity-recovery");
    struct Cleanup(PathBuf,Option<std::ffi::OsString>,Option<std::ffi::OsString>);
    impl Drop for Cleanup {fn drop(&mut self){shutdown(&self.0);unsafe {if let Some(p)=&self.1 {std::env::set_var("PATH",p);}else{std::env::remove_var("PATH");} if let Some(p)=&self.2 {std::env::set_var("CAPACITY_FIXTURE_BIN",p);}else{std::env::remove_var("CAPACITY_FIXTURE_BIN");}}}}
    let _cleanup=Cleanup(base.clone(),std::env::var_os("PATH"),std::env::var_os("CAPACITY_FIXTURE_BIN"));
    let bin=base.join("bin");std::fs::create_dir_all(&bin).unwrap();let cli=bin.join("codex");
    std::fs::write(&cli,r#"#!/usr/bin/python3
import json,os,sys,subprocess,datetime
from pathlib import Path
if sys.argv[1:]==['--version']: print('codex-cli 0.162.1');sys.exit(0)
args=sys.argv[1:];root=Path(os.environ['CODEX_HOME']).resolve();resumed='resume' in args
if resumed: cid=args[args.index('resume')+1]
else:
 count=root/'fixture-count';n=int(count.read_text())+1 if count.exists() else 1;count.write_text(str(n));cid=f'{n:08x}-1234-1234-1234-123456789abc'
path=root/'sessions'/f'rollout-{cid}.jsonl';path.parent.mkdir(parents=True,exist_ok=True)
def event(kind,**kw):
 with path.open('a') as f: f.write(json.dumps({'timestamp':datetime.datetime.now(datetime.timezone.utc).isoformat(),'type':'event_msg','payload':{'type':kind,'turn_id':'fixture-turn-'+cid,**kw}})+'\n')
if not resumed: path.write_text(json.dumps({'type':'session_meta','payload':{'id':cid,'cwd':os.getcwd()}})+'\n')
hook={'hook_event_name':'SessionStart','session_id':cid,'transcript_path':str(path),'cwd':os.getcwd()}
subprocess.run([os.environ['KILN_EXE'],'agent-hook'],input=json.dumps(hook).encode(),check=True)
if not resumed:
 event('task_complete',error={'message':'Selected model is at capacity. Please try a different model.','codex_error_info':'server_overloaded'})
 print('CAPACITY_FIXTURE_FAILED',flush=True);sys.exit(78)
(root/'resumed.json').write_text(json.dumps({'args':args,'id':cid,'cwd':os.getcwd(),'root':str(root)}))
event('task_started');event('task_complete',last_agent_message='Recovered fixture')
print('CAPACITY_FIXTURE_RECOVERED',flush=True)
for line in sys.stdin: pass
"#).unwrap();std::fs::set_permissions(&cli,std::fs::Permissions::from_mode(0o700)).unwrap();
    if idle {
        let script=bin.join("fixture.py");std::fs::rename(&cli,&script).unwrap();
        let c=bin.join("fixture.c");
        std::fs::write(&c,r#"#include <unistd.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
int main(int argc,char **argv) {
 char **args=calloc(argc+2,sizeof(char*));args[0]="/usr/bin/python3";
 char script[4096];snprintf(script,sizeof(script),"%s/fixture.py",getenv("CAPACITY_FIXTURE_BIN"));args[1]=script;
 for(int i=1;i<argc;i++)args[i+1]=argv[i];
 int status;pid_t p=fork();if(p==0){execv(args[0],args);_exit(2);}waitpid(p,&status,0);
 if(!WIFEXITED(status)||WEXITSTATUS(status)!=78)return 0;
 char line[4096];if(fgets(line,sizeof(line),stdin)){
 FILE *f=fopen("capacity-input.txt","w");fputs(line,f);fclose(f);
 printf("CAPACITY_FIXTURE_RECOVERED\n");fflush(stdout);
 }
 while(1)pause();
}
"#).unwrap();
        assert!(std::process::Command::new("/usr/bin/clang").args(["-o"]).arg(&cli).arg(&c).status().unwrap().success());
        // Inherited only by this owned fixture; restore in its cleanup below.
        unsafe {std::env::set_var("CAPACITY_FIXTURE_BIN",&bin);}
    }
    unsafe {std::env::set_var("PATH",format!("{}:{}",bin.display(),std::env::var("PATH").unwrap_or_default()));}
    let mut h=Harness::builder().with_size([1100.,720.]).wgpu().build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_session().is_some()));
    let home=base.join("accounts/home/.codex");std::fs::create_dir_all(&home).unwrap();
    let claims=base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"email":"capacity@example.invalid"}"#);
    std::fs::write(home.join("auth.json"),serde_json::json!({"tokens":{"id_token":format!("x.{claims}.x"),"access_token":"fixture-only","refresh_token":"fixture-only"}}).to_string()).unwrap();
    h.state().debug_accounts().save_current(Tool::Codex,"Capacity fixture").unwrap();
    h.state_mut().debug_queue_action(Action::DirectAgent{tool:Tool::Codex,cwd:Some(proj.clone())});
    assert!(pump_until(&mut h,12,|h|h.query_by_label("자동 재시도 취소").is_some()));
    let original=h.state().debug_focused_session().unwrap();
    let spec=h.state().debug_focused_launch_spec().unwrap();let record=agent_runtime::read(&agent_runtime::record_path(&spec).unwrap()).unwrap();
    let root=PathBuf::from(&record.spec.env.iter().find(|(k,_)|k=="CODEX_HOME").unwrap().1);
    h.render().unwrap().save(std::env::temp_dir().join("kiln-capacity-countdown.png")).unwrap();
    assert!(pump_until(&mut h,30,|h|h.state().debug_focused_text().is_some_and(|s|s.contains("CAPACITY_FIXTURE_RECOVERED"))));
    if idle {
        assert_eq!(h.state().debug_focused_session().unwrap(),original);
        assert!(std::fs::read_to_string(proj.join("capacity-input.txt")).unwrap().contains("Continue the interrupted task"));
    } else {
    assert_ne!(h.state().debug_focused_session().unwrap(),original);
    let observed:serde_json::Value=serde_json::from_slice(&std::fs::read(root.join("resumed.json")).unwrap()).unwrap();
    assert_eq!(observed["id"].as_str(),record.conversation.as_deref());assert_eq!(observed["cwd"].as_str(),proj.canonical().unwrap().to_str());
    assert_eq!(observed["root"].as_str(),root.canonical().unwrap().to_str());
    assert!(observed["args"].as_array().unwrap().iter().any(|v|v.as_str().is_some_and(|s|s.starts_with("Continue the interrupted task"))));
    assert!(!observed["args"].as_array().unwrap().iter().any(|v|v=="--last"));
    }
    h.state_mut().debug_queue_action(Action::DirectAgent{tool:Tool::Codex,cwd:Some(proj)});
    assert!(pump_until(&mut h,12,|h|h.query_by_label("자동 재시도 취소").is_some()));
    let cancelled=h.state().debug_focused_session();h.get_by_label("자동 재시도 취소").click();h.run_steps(3);
    assert!(h.query_by_label("혼잡 자동 재시도 중지됨").is_some());
    let end=Instant::now()+Duration::from_secs(17);while Instant::now()<end {h.step();std::thread::sleep(Duration::from_millis(50));}
    assert_eq!(h.state().debug_focused_session(),cancelled);
    assert_eq!(std::fs::read_to_string(root.join("fixture-count")).unwrap(),"2");
}

/// Exercise the whole terminal -> ZLE -> daemon -> attached menu -> ZLE edit
/// path. Acceptance edits only; Enter still executes at an unselected prompt.
#[cfg(unix)]
#[test]
fn shell_menu_inserts_local_directories_without_executing_and_follows_nested_paths() {
    let _serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
    let home=tempfile::tempdir().unwrap();
    struct Restore(Vec<(&'static str,Option<std::ffi::OsString>)>);
    impl Drop for Restore {fn drop(&mut self){for (key,value) in &self.0 {unsafe{if let Some(value)=value{std::env::set_var(key,value);}else{std::env::remove_var(key);}}}}}
    let _restore=Restore(["HOME","ZDOTDIR","SHELL","GIT_CONFIG_GLOBAL","GIT_CONFIG_NOSYSTEM"].into_iter().map(|k|(k,std::env::var_os(k))).collect());
    // SAFETY: this test and all other GUI environment changes hold SERIAL.
    unsafe {std::env::set_var("HOME",home.path());std::env::set_var("ZDOTDIR",home.path());std::env::set_var("SHELL","/bin/zsh");std::env::set_var("GIT_CONFIG_GLOBAL","/dev/null");std::env::set_var("GIT_CONFIG_NOSYSTEM","1");}
    std::fs::write(home.path().join(".zshrc"),"PS1='fixture> '\n").unwrap();
    let (base,proj)=setup("shell-menu");
    struct Shutdown(PathBuf);
    impl Drop for Shutdown{fn drop(&mut self){shutdown(&self.0);}}
    let _shutdown=Shutdown(base.clone());
    std::fs::create_dir_all(proj.join("source folder/nested 한글")).unwrap();
    std::fs::write(proj.join("source-file.txt"),"fixture").unwrap();
    let mut h=Harness::builder().with_size([1080.0,720.0]).wgpu().build_eframe(|cc|KilnApp::new(&cc.egui_ctx,Some(proj.clone())));
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some_and(|t|t.contains("fixture>"))));
    h.event(egui::Event::Text("cd sou".into()));
    assert!(pump_until(&mut h,10,|h|h.query_by_label("source folder/").is_some()),"typing cd must automatically open local directory choices");
    assert!(h.query_by_label("source-file.txt").is_none(),"cd must exclude files");
    h.render().unwrap().save(std::env::temp_dir().join("kiln-shell-menu-directory-dark.png")).unwrap();
    h.key_press(egui::Key::Tab);
    assert!(pump_until(&mut h,10,|h|h.state().debug_focused_text().is_some_and(|t|t.contains("cd 'source folder/'"))));
    assert!(pump_until(&mut h,10,|h|h.query_by_label("source folder/nested 한글/").is_some()),"after inserting a directory, the next level must be offered");
    let client=kiln_daemon::client::Client::connect(&base.join("d.sock").to_string_lossy(),None).unwrap();
    let session=h.state().debug_focused_session().unwrap();
    let cwd=||{
        let kiln_proto::ServerMsg::Sessions{sessions,..}=client.request(|req|kiln_proto::ClientMsg::ListSessions{req},Duration::from_secs(5)).unwrap() else{panic!("session list");};
        sessions.into_iter().find(|s|s.id==session).and_then(|s|s.cwd).map(PathBuf::from)
    };
    assert_eq!(cwd().unwrap().canonicalize().unwrap(),proj.canonicalize().unwrap(),"Tab must not execute cd");
    h.key_press(egui::Key::Escape);h.run_steps(2);
    h.key_press(egui::Key::Enter);
    assert!(pump_until(&mut h,10,|_|cwd().is_some_and(|p|p.canonicalize().ok()==proj.join("source folder").canonicalize().ok())),"Enter after dismissal must execute the edited buffer");
    let light_ctx=h.ctx.clone();h.state_mut().debug_set_theme(&light_ctx,"kiln-light");
    h.event(egui::Event::Text("cd ne".into()));
    assert!(pump_until(&mut h,10,|h|h.query_by_label("nested 한글/").is_some()));
    h.render().unwrap().save(std::env::temp_dir().join("kiln-shell-menu-directory-light.png")).unwrap();
    h.key_press(egui::Key::Escape);h.run_steps(2);
}
