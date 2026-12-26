//! Agents without a dedicated integration run in a terminal with their own first-request flag.
#![cfg(unix)]
use kiln_accounts::{AccountManager, Env, Tool};
use std::{os::unix::fs::PermissionsExt, path::Path, process::Command};

#[test]
fn a_terminal_request_reaches_the_agent_through_its_own_flag() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let (config, bin) = (root.join("config"), root.join("bin"));
    std::fs::create_dir_all(&bin).unwrap();
    // `--version` fails: these CLIs print it in ways Kiln must not depend on.
    for name in ["opencode", "grok", "crush"] {
        let path = bin.join(name);
        std::fs::write(&path, "#!/bin/sh\n[ \"$1\" = --version ] && exit 3\nprintf '%s\\036' \"$@\" > \"$CAPTURE\"\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    unsafe {
        std::env::set_var("KILN_CONFIG_DIR", &config);
        std::env::set_var("KILN_EXE", env!("CARGO_BIN_EXE_kiln"));
        std::env::set_var("KILN_ACCOUNTS_SANDBOX", root.join("sandbox"));
        std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));
    }
    let (env, _) = Env::sandbox(&root, false);
    let accounts = AccountManager::with_env(env);
    let request = config.join("agent-requests/request.md");
    std::fs::create_dir_all(request.parent().unwrap()).unwrap();
    std::fs::write(&request, "first line\nsecond $(line)").unwrap();
    let run = |key: &str, request: Option<&Path>| {
        let capture = root.join(key);
        let agent = kiln::app::agent_runtime::managed(Tool::from_key(key).unwrap(), root.clone(), &accounts).unwrap();
        let spec = request.map_or(agent.clone(), |path| kiln::app::agent_runtime::request_spec(&agent, path).unwrap());
        let output = Command::new(spec.program.unwrap()).args(spec.args).envs(spec.env).env("CAPTURE", &capture).output().unwrap();
        let captured = std::fs::read_to_string(&capture).unwrap_or_default();
        (output, captured.split_terminator('\u{1e}').map(str::to_owned).collect::<Vec<_>>())
    };
    assert_eq!(run("opencode", Some(&request)).1, ["--prompt", "first line\nsecond $(line)"]);
    assert_eq!(run("grok", Some(&request)).1, ["first line\nsecond $(line)"]);
    // With nothing to pass on, the agent starts in its ordinary interactive mode.
    let (output, arguments) = run("crush", None);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(arguments, [""]);
    let (output, _) = run("crush", Some(&request));
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Crush takes no request in a terminal"));
}
