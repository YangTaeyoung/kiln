//! 계정 저장·전환·사용량 조회. 상태는 `Arc` 안에 두고, 느린 작업은 백그라운드 스레드에서 돈다.

use crate::connection::{self, Connection, Launch, Preset};
use crate::store::{CredentialStore, FileStore, SecurityCli, read_secret, write_secret_atomic};
use crate::ui::{AccountsEvent, UiState};
use crate::{Profile, Tool, Usage, antigravity, claude, claude_refresh, codex, now_unix};
use anyhow::{Context, Result, anyhow, bail, ensure};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 사용량 프로브. accessToken 을 받아 사용량을 돌려준다.
pub type UsageProbe = Arc<dyn Fn(&str) -> Result<Usage> + Send + Sync>;

/// 파일 경로·비밀값 저장소·프로브 묶음. 테스트는 [`Env::sandbox`] 로 임시 디렉토리와 메모리 저장소를 쓴다.
#[derive(Clone)]
pub struct Env {
    pub home: PathBuf,
    pub antigravity_keychains: bool,
    pub antigravity_identity: Arc<dyn Fn(&str) -> Result<String> + Send + Sync>,
    pub antigravity_usage: Arc<dyn Fn(&Path) -> Result<Usage> + Send + Sync>,
    pub claude_config_dir: Option<PathBuf>,
    pub codex_home: PathBuf,
    /// Captured native extension overrides; projected only into the selected child.
    pub claude_plugin_cache: Option<PathBuf>,
    pub claude_plugin_dirs: bool,
    pub claude_plugin_seed: bool,
    /// true 면 Claude Code 의 현재 자격증명을 `store` 의 `Claude Code-credentials` 항목으로 다룬다(macOS).
    pub claude_live_in_store: bool,
    pub store: Arc<dyn CredentialStore>,
    pub settings_path: PathBuf,
    pub probe: UsageProbe,
    /// None keeps the offline rollout reader available in isolated fixtures.
    pub codex_probe: Option<UsageProbe>,
    /// Reads a Codex account's usage through its CLI; the flag also reads reset-credit details.
    pub codex_native_probe: Option<Arc<dyn Fn(&Path, &str, bool) -> Result<Usage> + Send + Sync>>,
    /// Redeems one Codex reset credit through the CLI of a Codex home.
    pub codex_reset: Arc<dyn Fn(&Path, &str) -> Result<crate::ResetOutcome> + Send + Sync>,
    /// Reads a Codex account's token usage history through the CLI of a Codex home.
    pub codex_history: Arc<dyn Fn(&Path, &str) -> Result<crate::UsageHistory> + Send + Sync>,
    /// Sends a Claude refresh grant to the CLI's token endpoint.
    pub(crate) claude_renew: Arc<dyn Fn(&claude_refresh::Grant) -> Result<claude_refresh::Renewed> + Send + Sync>,
    /// 키체인 account 속성을 모를 때 쓰는 사용자 이름.
    pub username: String,
}

/// The credential store outside macOS: protected files and the Credential Manager on
/// Windows, owner-only files elsewhere.
fn platform_store(files: FileStore) -> Arc<dyn CredentialStore> {
    #[cfg(windows)]
    return Arc::new(crate::store::WindowsStore { files });
    #[cfg(not(windows))]
    Arc::new(files)
}

impl Env {
    /// 실제 홈 디렉토리·키체인(macOS) 또는 0600 파일(그 밖)·`kiln_common` 설정 경로.
    pub fn real() -> Self {
        let home = kiln_common::paths::home().unwrap_or_else(std::env::temp_dir);
        let claude_config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
        let codex_env = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
        let codex_home = codex::codex_home(&home, codex_env.as_deref());
        let macos = cfg!(target_os = "macos");
        let agy_home = home.clone();
        let files = FileStore { base_dir: kiln_common::paths::config_file("accounts-credentials") };
        let store: Arc<dyn CredentialStore> = if macos { Arc::new(SecurityCli) } else { platform_store(files) };
        Env {
            antigravity_keychains: cfg!(target_os = "macos"),
            antigravity_identity: Arc::new(antigravity::identity),
            antigravity_usage: Arc::new(move |runtime| {
                let binary = crate::login::find_cli(&agy_home, Tool::Antigravity).context("Antigravity CLI not installed")?;
                crate::antigravity_usage::probe(&binary, runtime)
            }),
            home,
            claude_config_dir,
            codex_home,
            claude_plugin_cache: std::env::var_os("CLAUDE_CODE_PLUGIN_CACHE_DIR").filter(|v| !v.is_empty()).map(PathBuf::from),
            claude_plugin_dirs: std::env::var_os("CLAUDE_CODE_PLUGIN_DIRS").is_some_and(|v| !v.is_empty()),
            claude_plugin_seed: std::env::var_os("CLAUDE_CODE_PLUGIN_SEED_DIR").is_some_and(|v| !v.is_empty()),
            claude_live_in_store: macos,
            store,
            settings_path: kiln_common::paths::config_file("accounts.json"),
            probe: Arc::new(|token: &str| claude::probe_usage(token)),
            codex_probe: Some(Arc::new(codex::probe_usage)),
            codex_native_probe: Some(Arc::new(codex::probe_native)),
            codex_reset: Arc::new(codex::consume_reset),
            codex_history: Arc::new(codex::usage_history),
            claude_renew: Arc::new(claude_refresh::request),
            username: std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default(),
        }
    }

    /// `root` 아래 가짜 홈과 메모리 저장소를 쓰는 환경. 프로브는 항상 실패한다.
    pub fn sandbox(root: &Path, claude_live_in_store: bool) -> (Self, Arc<crate::MemoryStore>) {
        let store = Arc::new(crate::MemoryStore::new());
        let home = root.join("home");
        let env = Env {
            antigravity_keychains: false,
            antigravity_usage: Arc::new(|_| Err(anyhow!("probe disabled"))),
            antigravity_identity: Arc::new(|_| Err(anyhow!("identity probe disabled"))),
            codex_home: home.join(".codex"),
            home,
            claude_config_dir: None,
            claude_plugin_cache: None,
            claude_plugin_dirs: false,
            claude_plugin_seed: false,
            claude_live_in_store,
            store: store.clone(),
            settings_path: root.join("config/accounts.json"),
            probe: Arc::new(|_: &str| Err(anyhow!("probe disabled"))),
            codex_probe: None,
            codex_native_probe: None,
            codex_reset: Arc::new(|_, _| Err(anyhow!("reset credits disabled"))),
            codex_history: Arc::new(|_, _| Err(anyhow!("usage history disabled"))),
            claude_renew: Arc::new(|_| Err(anyhow!("renewal disabled"))),
            username: "tester".into(),
        };
        (env, store)
    }

    fn claude_credentials_path(&self) -> PathBuf {
        claude::credentials_path(&self.home, self.claude_config_dir.as_deref())
    }

    fn claude_json_path(&self) -> PathBuf {
        let config_dir = self.claude_config_dir.clone().unwrap_or_else(|| self.home.join(".claude"));
        let legacy = config_dir.join(".config.json");
        if legacy.exists() { legacy } else {
            self.claude_config_dir.as_ref().map(|dir| dir.join(".claude.json")).unwrap_or_else(|| claude::claude_json_path(&self.home))
        }
    }

    /// Match the CLI's Keychain primary / private-file fallback. An inaccessible
    /// primary is not evidence that a historical file token is current.
    pub(crate) fn claude_secret(&self, config: Option<&Path>) -> Result<Option<(String, Option<String>)>> {
        if self.claude_live_in_store {
            let service = crate::login::claude_service(config);
            if let Some(secret) = self.store.get(&service, &self.username)? {
                return Ok(Some((secret, Some(self.username.clone()))));
            }
            if let Some((secret, account)) = self.store.get_by_service(&service)? {
                return Ok(Some((secret, Some(account))));
            }
        }
        Ok(read_secret(&claude::credentials_path(&self.home, config))?.map(|secret| (secret, None)))
    }
}

/// 프로필 스냅샷을 담는 키체인 service 이름.
pub fn profile_service(tool: Tool) -> String {
    format!("kiln-accounts-{}", tool.key())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredProfile {
    #[serde(flatten)]
    profile: Profile,
    /// Claude: `~/.claude.json` 의 `oauthAccount` 원문(계정 식별 메타데이터).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oauth_account: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection: Option<(Preset, Option<String>)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_usage: Option<Usage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_usage_at: Option<i64>,
    /// An isolated browser login is saved but not installed in the live CLI yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending_login: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ToolSettings {
    #[serde(default)]
    auto_rotate: bool,
    #[serde(default)]
    active: Option<String>,
    /// 현재 계정으로 전환한 시각(unix 초).
    #[serde(default)]
    active_since: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    live_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    external_connection_fingerprint: Option<String>,
    /// Claude Code 키체인 항목의 account 속성.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keychain_account: Option<String>,
    #[serde(default)]
    profiles: Vec<StoredProfile>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Settings {
    #[serde(default)]
    claude: ToolSettings,
    #[serde(default)]
    codex: ToolSettings,
    #[serde(default)]
    antigravity: ToolSettings,
}

impl Settings {
    fn tool(&self, t: Tool) -> &ToolSettings {
        match t {
            Tool::Claude => &self.claude,
            Tool::Codex => &self.codex,
            Tool::Antigravity => &self.antigravity,
            Tool::Other(_) => {
                static NONE: std::sync::LazyLock<ToolSettings> = std::sync::LazyLock::new(ToolSettings::default);
                &NONE
            }
        }
    }

    fn tool_mut(&mut self, t: Tool) -> &mut ToolSettings {
        match t {
            Tool::Claude => &mut self.claude,
            Tool::Codex => &mut self.codex,
            Tool::Antigravity => &mut self.antigravity,
            Tool::Other(_) => unreachable!("{NO_ACCOUNTS}"),
        }
    }
}

/// Callers check [`Tool::has_accounts`] before changing or polling accounts.
const NO_ACCOUNTS: &str = "this agent has no saved accounts";

fn idx(t: Tool) -> usize {
    match t {
        Tool::Claude => 0,
        Tool::Codex => 1,
        Tool::Antigravity => 2,
        Tool::Other(_) => unreachable!("{NO_ACCOUNTS}"),
    }
}

#[derive(Default)]
pub(crate) struct State {
    usage_poll: HashMap<(Tool, String), UsagePoll>,
    settings_visible: bool,
    settings: Settings,
    usage: HashMap<(Tool, String), Usage>,
    limited_at: HashMap<(Tool, String), i64>,
    login_required: std::collections::HashSet<(Tool, String)>,
    /// Codex usage history per profile, as last requested.
    histories: HashMap<String, HistoryState>,
    /// Logins whose refresh token was rejected, by the digest of their access token.
    renewal_rejected: HashMap<(Tool, String), Vec<u8>>,
    login_checked_at: Option<std::time::Instant>,
    pub(crate) refreshing: [bool; 3],
    pub(crate) busy: [Option<String>; 3],
    pub(crate) error: [Option<String>; 3],
    pub(crate) notice: [Option<String>; 3],
    /// 현재 로그인된 계정 이메일(백그라운드에서 읽는다). 바깥 `None` 은 아직 모름.
    pub(crate) live_email: [Option<Option<String>>; 3],
    pub(crate) events: Vec<AccountsEvent>,
}

/// A Codex account's usage history request.
#[derive(Clone, Debug, PartialEq)]
pub enum HistoryState {
    Loading,
    Ready(crate::UsageHistory),
    Failed(String),
}

/// Where the credentials of a usage read are kept.
#[derive(Clone, Debug, PartialEq)]
enum UsageSource {
    /// A profile's runtime folder, which Claude Code panels of that profile renew.
    Runtime(PathBuf),
    /// The live CLI configuration of the active profile.
    Live,
    /// Kiln's saved copy, which no CLI renews.
    Snapshot,
    /// A Claude sign-in kept only in Kiln's store until it is applied.
    Staged,
}

/// Whether a profile's usage read waits until its sign-in is applied, as a staged Codex sign-in does.
fn usage_waits_for_apply(tool: Tool, pending: bool) -> bool {
    pending && tool == Tool::Codex
}

/// Attempts to take the CLI's refresh locks before a renewal waits for the next round.
const RENEWAL_LOCK_ATTEMPTS: u32 = if cfg!(test) { 1 } else { 5 };

#[derive(Clone, Default)]
struct UsagePoll {
    fingerprint: Vec<u8>,
    next_at: i64,
    blocked_until: i64,
}

struct Inner {
    env: Env,
    state: Mutex<State>,
    /// 자격증명 파일·키체인을 바꾸는 작업을 한 번에 하나씩 돌린다.
    op: Mutex<()>,
    ctx: Mutex<Option<egui::Context>>,
    pub(crate) ui: Mutex<UiState>,
    login: Mutex<[Option<Arc<crate::login::LoginControl>>; 3]>,
    shutting_down: std::sync::atomic::AtomicBool,
    usage_worker_started: std::sync::atomic::AtomicBool,
}

/// 계정 관리자. 복제해도 같은 상태를 공유한다.
#[derive(Clone)]
pub struct AccountManager {
    inner: Arc<Inner>,
}

/// 소진된 것으로 표시한 계정을 건너뛰는 시간(초).
const LIMITED_HOLD_SECS: i64 = 5 * 3600;

impl AccountManager {
    /// 실제 환경에서 설정을 읽고, 현재 로그인 계정 확인을 백그라운드로 시작한다.
    pub fn load() -> Self {
        let m = Self::with_env(Env::real());
        m.start_usage_updates();
        m
    }

    /// 주어진 환경으로 만든다. 설정 파일만 읽고 자격증명에는 손대지 않는다.
    pub fn with_env(env: Env) -> Self {
        let settings: Settings = kiln_common::store::load_json(&env.settings_path);
        let mut usage = HashMap::new();
        for t in Tool::NATIVE.into_iter().filter(|tool| tool.has_accounts()) {
            for p in &settings.tool(t).profiles {
                if let Some(u) = &p.last_usage {
                    usage.insert((t, p.profile.id.clone()), u.clone());
                }
            }
        }
        AccountManager {
            inner: Arc::new(Inner {
                env,
                state: Mutex::new(State { settings, usage, ..Default::default() }),
                op: Mutex::new(()),
                ctx: Mutex::new(None),
                ui: Mutex::new(UiState::default()),
                login: Mutex::new([None, None, None]),
                shutting_down: std::sync::atomic::AtomicBool::new(false),
                usage_worker_started: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    pub fn env(&self) -> &Env {
        &self.inner.env
    }

    /// 백그라운드 작업이 끝나면 다시 그리게 할 컨텍스트.
    pub fn set_repaint_context(&self, ctx: &egui::Context) {
        let mut c = self.inner.ctx.lock();
        if c.is_none() {
            *c = Some(ctx.clone());
        }
    }

    fn repaint(&self) {
        if let Some(c) = self.inner.ctx.lock().as_ref() {
            c.request_repaint();
        }
    }

    pub(crate) fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.inner.state.lock())
    }

    pub(crate) fn ui_state(&self) -> parking_lot::MutexGuard<'_, UiState> {
        self.inner.ui.lock()
    }

    pub fn profiles(&self, tool: Tool) -> Vec<Profile> {
        self.with_state(|s| s.settings.tool(tool).profiles.iter().map(|p| p.profile.clone()).collect())
    }

    pub fn active(&self, tool: Tool) -> Option<String> {
        self.with_state(|s| s.settings.tool(tool).active.clone())
    }

    pub fn pending_login(&self, tool: Tool, id: &str) -> bool {
        self.with_state(|s| s.settings.tool(tool).profiles.iter().find(|profile| profile.profile.id == id).is_some_and(|profile| profile.pending_login))
    }

    pub fn usage(&self, tool: Tool, id: &str) -> Option<Usage> {
        self.with_state(|s| s.usage.get(&(tool, id.to_string())).cloned())
    }

    pub fn is_refreshing(&self, tool: Tool) -> bool {
        self.with_state(|s| s.refreshing[idx(tool)])
    }

    pub fn auto_rotate(&self, tool: Tool) -> bool {
        self.with_state(|s| s.settings.tool(tool).auto_rotate)
    }

    pub fn set_auto_rotate(&self, tool: Tool, on: bool) {
        self.with_state(|s| s.settings.tool_mut(tool).auto_rotate = on);
        self.persist_logged();
    }

    /// 현재 로그인된 계정 이메일. 아직 확인 전이면 `None`, 확인했지만 모르면 `Some(None)`.
    pub fn live_email(&self, tool: Tool) -> Option<Option<String>> {
        self.with_state(|s| s.live_email[idx(tool)].clone())
    }

    pub fn login_command(&self, tool: Tool) -> String {
        crate::login_command(tool)
    }

    pub fn login_status(&self, tool: Tool) -> Option<crate::LoginStatus> {
        self.inner.login.lock()[idx(tool)].as_ref().map(|job| job.status.lock().clone())
    }

    #[cfg(test)]
    pub(crate) fn login_fixture(&self, tool: Tool, status: crate::LoginStatus) -> Arc<crate::login::LoginControl> {
        self.login_fixture_for_profile(tool, status, None)
    }

    #[cfg(test)]
    pub(crate) fn login_fixture_for_profile(&self, tool: Tool, status: crate::LoginStatus, profile_id: Option<String>) -> Arc<crate::login::LoginControl> {
        self.ui_state().feedback_profile[idx(tool)] = profile_id.clone();
        let mut control = crate::login::LoginControl::default();
        control.profile_id = profile_id;
        let control = Arc::new(control);
        *control.status.lock() = status;
        self.inner.login.lock()[idx(tool)] = Some(control.clone());
        self.with_state(|s| s.busy[idx(tool)] = Some(kiln_common::i18n::tr("브라우저에서 로그인을 완료하세요").into()));
        control
    }

    pub fn login_profile(&self, tool: Tool) -> Option<Profile> {
        let id = self.inner.login.lock()[idx(tool)].as_ref()?.profile_id.clone()?;
        self.profiles(tool).into_iter().find(|p| p.id == id)
    }

    pub fn login_required(&self, tool: Tool, id: &str) -> bool {
        self.with_state(|s| s.login_required.contains(&(tool, id.to_string())))
    }

    /// Local credential presence, not a remote login guarantee. Never run a
    /// provider request or Keychain operation on the render thread.
    pub fn refresh_login_status(&self) {
        let started = self.with_state(|s| {
            if s.login_checked_at.is_some_and(|at| at.elapsed().as_secs() < 15) { return false; }
            s.login_checked_at = Some(std::time::Instant::now());
            true
        });
        if !started { return; }
        self.repaint();
        let m = self.clone();
        std::thread::spawn(move || {
            for tool in Tool::ACCOUNTS { m.check_live_identity(tool); }
            m.check_profile_credentials();
            m.repaint();
        });
    }

    fn check_profile_credentials(&self) {
        let _op = self.inner.op.lock();
        for tool in Tool::NATIVE {
            for p in self.profiles(tool) {
                if self.connection_summary(tool, &p.id).is_some() { continue; }
                // An unapplied successful login is ready for Apply, not logged out.
                let secret = if self.pending_login(tool, &p.id) {
                    self.inner.env.store.get(&profile_service(tool), &p.id)
                } else if self.runtime_dir(tool, &p.id).join("initialized").exists() {
                    self.runtime_secret(tool, &p.id).map(|secret| match secret {
                        Some(runtime) => Some(self.live_stands_in(tool, &p.id, &runtime).unwrap_or(runtime)),
                        None => None,
                    })
                } else { self.inner.env.store.get(&profile_service(tool), &p.id) };
                if let Ok(secret) = secret {
                    let missing = secret.as_deref().is_none_or(|secret| match tool {
                        Tool::Claude => claude::access_token(secret).is_err(),
                        // Missing identity and unsupported auth methods are not logout.
                        Tool::Codex => codex::credentials_missing(secret),
                        Tool::Antigravity => antigravity::access_token(secret).is_err(),
                        Tool::Other(_) => false,
                    });
                    let digest = secret.as_deref().and_then(|secret| claude::access_token(secret).ok()).map(|token| {
                        use sha2::{Digest, Sha256};
                        Sha256::digest(token.as_bytes()).to_vec()
                    });
                    self.with_state(|s| {
                        let key = (tool, p.id.clone());
                        let rejected = s.renewal_rejected.get(&key).is_some_and(|rejected| Some(rejected) == digest.as_ref());
                        if !rejected { s.renewal_rejected.remove(&key); }
                        if missing || rejected { s.login_required.insert(key); } else { s.login_required.remove(&key); }
                    });
                }
                // An inaccessible Keychain or network error is not proof of logout.
            }
        }
    }

    pub fn cancel_login(&self, tool: Tool) {
        if let Some(job) = &self.inner.login.lock()[idx(tool)] {
            job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            self.with_state(|s| s.busy[idx(tool)] = Some(kiln_common::i18n::tr("로그인 취소 중…").into()));
        }
        self.repaint();
    }

    /// Stop disposable browser-login CLIs before the GUI process exits.
    /// Existing terminal sessions and installed live CLI credentials are untouched.
    pub fn shutdown_logins(&self) -> bool {
        self.inner.shutting_down.store(true, std::sync::atomic::Ordering::Relaxed);
        let jobs: Vec<_> = self.inner.login.lock().iter().flatten().cloned().collect();
        for job in &jobs { job.shutdown(); }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        jobs.iter().all(|job| job.wait_for_cleanup(deadline))
    }

    pub fn login_is_cancelling(&self, tool: Tool) -> bool {
        self.inner.login.lock()[idx(tool)].as_ref().is_some_and(|job| job.cancel.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub fn submit_login_code(&self, tool: Tool, code: &str) -> Result<()> {
        let jobs = self.inner.login.lock();
        let job = jobs[idx(tool)].as_ref()
            .ok_or_else(|| anyhow!(kiln_common::i18n::tr("로그인 대기가 종료되었습니다. 다시 시도하세요")))?;
        job.send_code(code)?;
        if tool == Tool::Antigravity {
            self.with_state(|s| {
                s.error[idx(tool)] = None;
                s.busy[idx(tool)] = Some(kiln_common::i18n::tr("로그인 코드를 확인하고 있습니다").to_string());
            });
        }
        drop(jobs);
        self.repaint();
        Ok(())
    }

    /// The browser authenticates the user; no terminal panel or live credential
    /// mutation is needed while waiting. A successful job saves its own snapshot.
    pub fn start_login(&self, tool: Tool, label: &str) {
        let label = label.trim().to_string();
        if label.is_empty() { return; }
        if self.login_status(tool).is_some() || self.with_state(|s| s.busy[idx(tool)].is_some()) { return; }
        let Some(binary) = crate::login::find_cli(&self.inner.env.home, tool) else {
            self.with_state(|s| s.error[idx(tool)] = Some(kiln_common::trf!("{}가 설치되어 있지 않습니다. 설치 후 다시 시도하세요", tool.display_name())));
            return;
        };
        self.start_login_with_binary(tool, label, binary, std::time::Duration::from_secs(300));
    }

    fn start_login_with_binary(&self, tool: Tool, label: String, binary: PathBuf, timeout: std::time::Duration) {
        self.start_login_job(tool, label, None, binary, timeout);
    }

    pub fn start_relogin(&self, tool: Tool, id: &str) {
        if self.connection_summary(tool, id).is_some() { return; }
        if self.login_status(tool).is_some() || self.with_state(|s| s.busy[idx(tool)].is_some()) { return; }
        let Some(profile) = self.profiles(tool).into_iter().find(|p| p.id == id) else { return; };
        self.ui_state().feedback_profile[idx(tool)] = Some(id.to_string());
        let Some(binary) = crate::login::find_cli(&self.inner.env.home, tool) else {
            self.with_state(|s| s.error[idx(tool)] = Some(kiln_common::trf!("{}가 설치되어 있지 않습니다. 설치 후 다시 시도하세요", tool.display_name())));
            return;
        };
        self.start_login_job(tool, profile.label, Some(id.to_string()), binary, std::time::Duration::from_secs(300));
    }

    fn save_relogin_locked(&self, tool: Tool, id: &str, credentials: crate::login::LoginCredentials) -> Result<Profile> {
        let profile = self.profiles(tool).into_iter().find(|p| p.id == id)
            .ok_or_else(|| anyhow!(kiln_common::i18n::tr("다시 로그인할 프로필을 찾을 수 없습니다")))?;
        let matches = profile.email.as_ref().zip(credentials.email.as_ref())
            .is_some_and(|(old, new)| old.eq_ignore_ascii_case(new));
        if !matches { bail!("{}", kiln_common::i18n::tr("선택한 프로필과 다른 계정입니다. 기존 계정으로 다시 로그인하세요")); }
        let matching_ids = self.profiles(tool).into_iter()
            .filter(|p| p.email.as_ref().zip(credentials.email.as_ref()).is_some_and(|(old, new)| old.eq_ignore_ascii_case(new)))
            .map(|p| p.id).collect::<Vec<_>>();
        if matching_ids != [id.to_string()] { bail!("{}", kiln_common::i18n::tr("다시 로그인할 프로필을 찾을 수 없습니다")); }
        // Pin the original profile before mutating credentials. Same-account
        // browser sign-in is staged until the user's explicit Apply action.
        let saved = self.save_credentials_locked(tool, &profile.label, credentials.secret, None, credentials.email, credentials.oauth, false)?;
        // The new sign-in replaces the previous failure and is read with the next scheduler tick.
        self.with_state(|s| {
            let key = (tool, id.to_string());
            s.login_required.remove(&key);
            s.renewal_rejected.remove(&key);
            if s.usage.get(&key).is_some_and(Usage::is_unavailable) { s.usage.remove(&key); }
            s.usage_poll.insert(key, UsagePoll { next_at: now_unix(), ..Default::default() });
        });
        Ok(saved)
    }

    fn start_login_job(&self, tool: Tool, label: String, profile_id: Option<String>, binary: PathBuf, timeout: std::time::Duration) {
        if !tool.has_accounts() { return; }
        let mut control = crate::login::LoginControl::default();
        control.profile_id = profile_id.clone();
        let control = Arc::new(control);
        {
            let mut jobs = self.inner.login.lock();
            if self.inner.shutting_down.load(std::sync::atomic::Ordering::Relaxed) { return; }
            if jobs[idx(tool)].is_some() { return; }
            let reserved = self.with_state(|s| {
                if s.busy[idx(tool)].is_some() { return false; }
                s.busy[idx(tool)] = Some(kiln_common::i18n::tr("브라우저에서 로그인을 완료하세요").to_string());
                s.error[idx(tool)] = None;
                s.notice[idx(tool)] = None;
                true
            });
            if !reserved { return; }
            self.ui_state().feedback_profile[idx(tool)] = profile_id.clone();
            jobs[idx(tool)] = Some(control.clone());
        }
        let m = self.clone();
        let redraw = m.clone();
        std::thread::spawn(move || {
            let result = crate::login::run_login(&m.inner.env, tool, &binary, &control, timeout, Arc::new(move || redraw.repaint()))
                .and_then(|credentials| {
                    let _op = m.inner.op.lock();
                    if control.cancel.load(std::sync::atomic::Ordering::Relaxed) { bail!(kiln_common::i18n::tr("로그인을 취소했습니다")); }
                    // Saving a second account must not silently replace the account
                    // used by existing agent sessions or revoke its refresh token.
                    if let Some(id) = profile_id {
                        let profile = m.save_relogin_locked(tool, &id, credentials)?;
                        Ok(kiln_common::trf!("‘{}’ 로그인 완료. ‘적용’을 누르면 갱신됩니다", profile.label))
                    } else {
                        let profile = m.save_credentials_locked(tool, &label, credentials.secret, None, credentials.email, credentials.oauth, false)?;
                        Ok(kiln_common::trf!("‘{}’ 계정을 저장했습니다", profile.label))
                    }
                });
            m.inner.login.lock()[idx(tool)] = None;
            if result.is_ok() { m.refresh_usage(tool); }
            m.with_state(|s| {
                s.busy[idx(tool)] = None;
                match result {
                    Ok(notice) => s.notice[idx(tool)] = Some(notice),
                    Err(error) => s.error[idx(tool)] = Some(format!("{error:#}")),
                }
            });
            m.repaint();
        });
        self.repaint();
    }

    /// 목록 순서를 `ids` 순서로 바꾼다. 빠진 id 는 원래 순서대로 뒤에 붙는다.
    pub fn set_order(&self, tool: Tool, ids: &[String]) -> Result<()> {
        self.with_state(|s| {
            let ps = &mut s.settings.tool_mut(tool).profiles;
            ps.sort_by_key(|p| ids.iter().position(|i| *i == p.profile.id).unwrap_or(usize::MAX));
        });
        self.persist()
    }

    fn persist(&self) -> Result<()> {
        let snapshot = self.with_state(|s| s.settings.clone());
        kiln_common::store::save_json(&self.inner.env.settings_path, &snapshot)
    }

    fn persist_logged(&self) {
        if let Err(e) = self.persist() {
            log::warn!("accounts: failed to save settings: {e:#}");
        }
    }

    // ---- 현재 자격증명(live) ----

    /// 현재 로그인된 자격증명과 (Claude 키체인이면) account 속성.
    fn read_live(&self, tool: Tool) -> Result<Option<(String, Option<String>)>> {
        let env = &self.inner.env;
        match tool {
            Tool::Claude => env.claude_secret(env.claude_config_dir.as_deref()),
            Tool::Codex => Ok(codex::read_credentials(&env.codex_home, env.store.as_ref())?.map(|v| (v, None))),
            Tool::Antigravity => env.store.get(antigravity::SERVICE, antigravity::ACCOUNT)?.map(|raw| antigravity::decode(&raw).map(|s| (s, None))).transpose(),
            Tool::Other(_) => Ok(None),
        }
    }

    fn write_live(&self, tool: Tool, secret: &str) -> Result<()> {
        let env = &self.inner.env;
        match tool {
            Tool::Claude if env.claude_live_in_store => {
                let acct = self
                    .with_state(|s| s.settings.claude.keychain_account.clone())
                    .filter(|a| !a.is_empty())
                    .unwrap_or_else(|| env.username.clone());
                env.store.set(&crate::login::claude_service(env.claude_config_dir.as_deref()), &acct, secret)
            }
            Tool::Claude => write_secret_atomic(&env.claude_credentials_path(), secret.as_bytes()),
            Tool::Codex => write_secret_atomic(&codex::auth_path(&env.codex_home), secret.as_bytes()),
            Tool::Antigravity => bail!("Antigravity logins are not saved as accounts"),
            Tool::Other(_) => bail!(NO_ACCOUNTS),
        }
    }

    /// 현재 로그인 계정의 이메일과 (Claude) oauthAccount.
    fn live_identity(&self, tool: Tool, live_secret: Option<&str>) -> (Option<String>, Option<Value>) {
        match tool {
            Tool::Claude => match claude::read_oauth_account(&self.inner.env.claude_json_path()) {
                Ok(Some(oa)) => (claude::oauth_email(&oa), Some(oa)),
                Ok(None) => (None, None),
                Err(e) => {
                    log::warn!("accounts: failed to read oauthAccount: {e:#}");
                    (None, None)
                }
            },
            Tool::Codex => (live_secret.and_then(codex::auth_email), None),
            Tool::Antigravity | Tool::Other(_) => (None, None),
        }
    }

    fn check_live_identity_async(&self) {
        let m = self.clone();
        std::thread::spawn(move || {
            for t in Tool::ACCOUNTS {
                m.check_live_identity(t);
            }
            m.check_profile_credentials();
            m.repaint();
        });
    }

    fn check_live_identity(&self, tool: Tool) {
        let _ = self.reconcile_live_login(tool);
        let _ = self.reconcile_native_connection(tool);
    }

    fn live_fingerprint(secret: &str) -> String {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(secret.as_bytes()))
    }

    /// Adopt verified external OAuth changes without rewriting the external CLI's login.
    fn reconcile_live_login(&self, tool: Tool) -> Result<()> {
        let _op = self.inner.op.lock();
        if self.with_state(|s| s.busy[idx(tool)].is_some()) { return Ok(()); }
        let Some((secret, acct)) = self.read_live(tool)? else {
            let changed = self.with_state(|s| {
                s.live_email[idx(tool)] = Some(None);
                let ts = s.settings.tool_mut(tool);
                if ts.live_fingerprint.as_deref() == Some("absent") { return false; }
                ts.live_fingerprint = Some("absent".into());
                true
            });
            return if changed { self.persist() } else { Ok(()) };
        };
        let digest = Self::live_fingerprint(&secret);
        let (baseline, active) = self.with_state(|s| {
            let ts = s.settings.tool(tool);
            (ts.live_fingerprint.clone(), ts.active.clone())
        });
        if baseline.as_deref() == Some(digest.as_str()) { return Ok(()); }
        // Existing installs did not track the native CLI baseline. Do not
        // replace their selected profile merely because Kiln was upgraded.
        if baseline.is_none() && active.is_some() {
            self.with_state(|s| s.settings.tool_mut(tool).live_fingerprint = Some(digest));
            return self.persist();
        }
        if tool == Tool::Codex && !codex::has_chatgpt_tokens(&secret) { return Ok(()); }
        if tool == Tool::Claude { claude::access_token(&secret)?; }
        let (email, oauth) = if tool == Tool::Antigravity {
            (Some((self.inner.env.antigravity_identity)(&secret)?), None)
        } else {
            self.live_identity(tool, Some(&secret))
        };
        let Some(email) = email else { return Ok(()); };
        // A rotated native token does not supersede an isolated active login
        // of the same identity, which owns its own refresh token.
        if let Some(id) = active.as_deref()
            && self.profiles(tool).iter().any(|p| p.id == id && p.email.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(&email)))
        {
            self.with_state(|s| {
                s.live_email[idx(tool)] = Some(Some(email));
                s.settings.tool_mut(tool).live_fingerprint = Some(digest);
            });
            return self.persist();
        }
        let existing = self.profiles(tool).into_iter().find(|p| p.email.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(&email)));
        if let Some(profile) = existing.as_ref()
            && self.runtime_dir(tool, &profile.id).join("initialized").is_file()
            && self.runtime_secret(tool, &profile.id)?.is_none()
        {
            self.write_runtime(tool, &profile.id, &secret, oauth.as_ref())?;
        }
        let profile = self.save_credentials_locked(tool, "", secret, acct, Some(email), oauth, true)?;
        self.with_state(|s| s.events.push(AccountsEvent::Switched { tool, id: profile.id }));
        Ok(())
    }

    // Read only explicitly supported native configurations; never run helpers,
    // load project settings, or copy arbitrary configuration into a profile.
    fn native_connection(&self, tool: Tool) -> Option<Connection> {
        let env = &self.inner.env;
        let mut config = Connection::default();
        match tool {
            Tool::Claude => {
                let root = env.claude_config_dir.clone().unwrap_or_else(|| env.home.join(".claude"));
                let raw = std::fs::read_to_string(root.join("settings.json")).ok()?;
                let doc: Value = serde_json::from_str(&raw).ok()?;
                let value = |key: &str| doc["env"][key].as_str().unwrap_or_default().to_owned();
                config.base_url = value("ANTHROPIC_BASE_URL");
                config.model = value("ANTHROPIC_MODEL");
                config.key = value("ANTHROPIC_AUTH_TOKEN");
                if config.key.is_empty() {
                    config.key = value("ANTHROPIC_API_KEY");
                    config.x_api_key = true;
                } else if config.base_url.is_empty() {
                    return None;
                }
            }
            Tool::Codex => {
                let native_key = self.read_live(tool).ok().flatten().and_then(|(secret, _)| {
                    let doc: Value = serde_json::from_str(&secret).ok()?;
                    doc["OPENAI_API_KEY"].as_str().map(str::to_owned)
                });
                let doc = std::fs::read_to_string(env.codex_home.join("config.toml")).ok()
                    .and_then(|raw| raw.parse::<toml::Table>().ok()).unwrap_or_default();
                config.model = doc.get("model").and_then(toml::Value::as_str).unwrap_or_default().into();
                if let Some(provider) = doc.get("model_provider").and_then(toml::Value::as_str).filter(|p| *p != "openai") {
                    let provider = doc.get("model_providers")?.get(provider)?;
                    if provider.get("wire_api").and_then(toml::Value::as_str).is_some_and(|wire| wire != "responses") { return None; }
                    config.base_url = provider.get("base_url")?.as_str()?.into();
                    let key = provider.get("env_key")?.as_str()?;
                    config.key = std::env::var(key).ok()?;
                } else {
                    config.key = native_key?;
                }
            }
            Tool::Antigravity | Tool::Other(_) => return None,
        }
        if !config.base_url.is_empty() { config.preset = Preset::Gateway; }
        config.launch(tool).ok()?;
        Some(config)
    }

    fn native_connection_digest(config: Option<&Connection>) -> String {
        config.and_then(|c| serde_json::to_string(c).ok()).map_or_else(|| "absent".into(), |s| Self::live_fingerprint(&s))
    }

    fn reconcile_native_connection(&self, tool: Tool) -> Result<()> {
        if tool == Tool::Antigravity { return Ok(()); }
        let _op = self.inner.op.lock();
        if self.with_state(|s| s.busy[idx(tool)].is_some()) { return Ok(()); }
        let config = self.native_connection(tool);
        let digest = Self::native_connection_digest(config.as_ref());
        let (baseline, active) = self.with_state(|s| {
            let ts = s.settings.tool(tool);
            (ts.external_connection_fingerprint.clone(), ts.active.clone())
        });
        if baseline.as_deref() == Some(digest.as_str()) { return Ok(()); }
        let previous = self.with_state(|s| s.settings.clone());
        if let Some(config) = config.filter(|_| baseline.is_some() || active.is_none()) {
            let existing = self.profiles(tool).iter().filter(|p| self.connection_summary(tool, &p.id).is_some())
                .find(|p| self.read_connection(tool, &p.id).ok().is_some_and(|saved| {
                    saved.preset == config.preset
                        && saved.x_api_key == config.x_api_key
                        && saved.key.trim() == config.key.trim()
                        && saved.base_url.trim_end_matches('/') == config.base_url.trim_end_matches('/')
                        && saved.model.trim() == config.model.trim()
                })).cloned();
            let profile = if let Some(profile) = existing { profile } else {
                let label = config.destination().unwrap_or_else(|| format!("{} API", tool.display_name()));
                self.save_connection_locked(tool, None, &label, config)?
            };
            self.with_state(|s| {
                let ts = s.settings.tool_mut(tool);
                ts.active = Some(profile.id.clone());
                ts.active_since = now_unix();
                s.events.push(AccountsEvent::Switched { tool, id: profile.id });
            });
        }
        self.with_state(|s| s.settings.tool_mut(tool).external_connection_fingerprint = Some(digest));
        if let Err(error) = self.persist() {
            self.with_state(|s| s.settings = previous);
            return Err(error);
        }
        Ok(())
    }

    // ---- 저장·전환 ----

    /// 현재 로그인된 계정을 프로필로 저장하고 활성으로 표시한다. 같은 이메일이 있으면 그 프로필을 갱신한다.
    pub fn save_current(&self, tool: Tool, label: &str) -> Result<Profile> {
        ensure!(tool.has_accounts(), "{} logins are not saved as accounts", tool.display_name());
        let _op = self.inner.op.lock();
        let (secret, acct) = self.read_live(tool)?.ok_or_else(|| match tool {
            Tool::Claude => anyhow!(kiln_common::i18n::tr("저장할 Claude Code 계정이 없습니다. ‘새 계정 추가’에서 로그인하세요")),
            Tool::Codex => anyhow!(kiln_common::i18n::tr("저장할 Codex 계정이 없습니다. ‘새 계정 추가’에서 로그인하세요")),
            Tool::Antigravity => anyhow!(kiln_common::i18n::tr("저장할 Antigravity 계정이 없습니다. ‘새 계정 추가’에서 로그인하세요")),
            Tool::Other(_) => anyhow!(NO_ACCOUNTS),
        })?;
        if tool == Tool::Codex && !codex::has_chatgpt_tokens(&secret) {
            bail!(kiln_common::trf!("Codex 가 ChatGPT 계정으로 로그인되어 있지 않습니다(API 키 로그인은 저장하지 않습니다)"));
        }
        let (email, oauth) = if tool == Tool::Antigravity { (Some((self.inner.env.antigravity_identity)(&secret)?), None) } else { self.live_identity(tool, Some(&secret)) };
        self.save_credentials_locked(tool, label, secret, acct, email, oauth, true)
    }

    fn save_credentials_locked(&self, tool: Tool, label: &str, secret: String, acct: Option<String>, email: Option<String>, oauth: Option<Value>, activate: bool) -> Result<Profile> {
        let service = profile_service(tool);
        let now = now_unix();
        let (previous_settings, previous_live) = self.with_state(|s| (s.settings.clone(), s.live_email[idx(tool)].clone()));

        let existing = email.as_ref().and_then(|e| {
            self.with_state(|s| {
                s.settings
                    .tool(tool)
                    .profiles
                    .iter()
                    .find(|p| p.profile.email.as_deref().is_some_and(|pe| pe.eq_ignore_ascii_case(e)))
                    .map(|p| p.profile.id.clone())
            })
        });
        let id = existing.clone().unwrap_or_else(|| new_id(tool));
        let previous_secret = self.inner.env.store.get(&service, &id)?;
        self.inner.env.store.set(&service, &id, &secret)?;

        let profile = self.with_state(|s| {
            let ts = s.settings.tool_mut(tool);
            if let Some(a) = acct.filter(|a| !a.is_empty()) {
                ts.keychain_account = Some(a);
            }
            if activate {
                ts.active = Some(id.clone());
                ts.active_since = now;
                ts.live_fingerprint = Some(Self::live_fingerprint(&secret));
            }
            let profile = if let Some(p) = ts.profiles.iter_mut().find(|p| p.profile.id == id) {
                p.pending_login = !activate;
                if oauth.is_some() {
                    p.oauth_account = oauth.clone();
                }
                p.profile.clone()
            } else {
                let n = ts.profiles.len() + 1;
                let label = label.trim();
                let label = if !label.is_empty() {
                    label.to_string()
                } else if let Some(e) = &email {
                    e.split('@').next().unwrap_or(e).to_string()
                } else {
                    kiln_common::trf!("계정 {n}")
                };
                let p = Profile { id: id.clone(), tool, label, email: email.clone(), added_unix: now as u64 };
                ts.profiles.push(StoredProfile { profile: p.clone(), oauth_account: oauth.clone(), connection: None, last_usage: None, last_usage_at: None, pending_login: !activate });
                p
            };
            if activate { s.live_email[idx(tool)] = Some(email.clone()); }
            profile
        });
        if let Err(error) = self.persist() {
            self.with_state(|s| { s.settings = previous_settings; s.live_email[idx(tool)] = previous_live; });
            let rollback = if let Some(secret) = previous_secret {
                self.inner.env.store.set(&service, &id, &secret)
            } else { self.inner.env.store.delete(&service, &id).map(|_| ()) };
            if rollback.is_err() { log::warn!("accounts: profile persistence failed; credential rollback requires retry"); }
            return Err(error);
        }
        // Explicit sign-in is the only operation allowed to replace an existing
        // runtime credential. Ordinary launches must preserve CLI refreshes.
        if activate && self.runtime_dir(tool, &profile.id).is_dir() {
            if let Err(error)=self.write_runtime(tool, &profile.id, &secret, oauth.as_ref()) {
                self.with_state(|s| {s.settings=previous_settings;s.live_email[idx(tool)]=previous_live;});
                if let Some(previous)=previous_secret {self.inner.env.store.set(&service,&id,&previous)?;} else {self.inner.env.store.delete(&service,&id)?;}
                self.persist()?;
                return Err(error);
            }
        }
        self.with_state(|s| s.events.push(AccountsEvent::Saved { tool, id: profile.id.clone() }));
        Ok(profile)
    }

    pub fn connection_summary(&self, tool: Tool, id: &str) -> Option<(Preset, Option<String>)> {
        self.with_state(|s| s.settings.tool(tool).profiles.iter()
            .find(|p| p.profile.id == id).and_then(|p| p.connection.clone()))
    }

    fn connection_service(tool: Tool) -> String { format!("kiln-connections-{}", tool.key()) }

    fn read_connection(&self, tool: Tool, id: &str) -> Result<Connection> {
        let secret = self.inner.env.store.get(&Self::connection_service(tool), id)?
            .context("Connection credentials are missing")?;
        serde_json::from_str(&secret).map_err(|_| anyhow!("Invalid connection credentials"))
    }

    pub(crate) fn edit_connection(&self, tool: Tool, id: &str) -> Result<Connection> {
        let _op = self.inner.op.lock();
        ensure!(self.connection_summary(tool, id).is_some(), "Connection was removed");
        self.read_connection(tool, id)
    }

    pub fn save_connection(&self, tool: Tool, id: Option<&str>, label: &str, config: Connection) -> Result<Profile> {
        let _op = self.inner.op.lock();
        self.save_connection_locked(tool, id, label, config)
    }

    fn save_connection_locked(&self, tool: Tool, id: Option<&str>, label: &str, config: Connection) -> Result<Profile> {
        config.launch(tool)?;
        let label = label.trim();
        ensure!(!label.is_empty(), "Enter a connection name");
        if let Some(id) = id { ensure!(self.connection_summary(tool, id).is_some(), "Connection was removed"); }
        let id = id.map(str::to_owned).unwrap_or_else(|| new_id(tool));
        let service = Self::connection_service(tool);
        let previous_secret = self.inner.env.store.get(&service, &id)?;
        self.inner.env.store.set(&service, &id, &serde_json::to_string(&config)?)?;
        let previous = self.with_state(|s| s.settings.clone());
        let summary = Some((config.preset, config.destination()));
        let profile = self.with_state(|s| {
            let rows = &mut s.settings.tool_mut(tool).profiles;
            if let Some(row) = rows.iter_mut().find(|p| p.profile.id == id) {
                row.profile.label = label.into();
                row.connection = summary;
                return row.profile.clone();
            }
            let profile = Profile { id: id.clone(), tool, label: label.into(), email: None, added_unix: now_unix() as u64 };
            rows.push(StoredProfile { profile: profile.clone(), oauth_account: None, last_usage: None,
                last_usage_at: None, pending_login: false, connection: summary });
            profile
        });
        if let Err(error) = self.persist() {
            self.with_state(|s| s.settings = previous);
            if let Some(secret) = previous_secret { self.inner.env.store.set(&service, &id, &secret)?; }
            else { self.inner.env.store.delete(&service, &id)?; }
            return Err(error);
        }
        Ok(profile)
    }

    /// Resolve launch configuration and credentials in the final launch helper.
    pub fn connection_launch(&self, tool: Tool, vars: &[(String, String)]) -> Result<Option<Launch>> {
        let Some((_, id)) = vars.iter().find(|(k, _)| k == connection::MARKER) else { return Ok(None); };
        let _op = self.inner.op.lock();
        self.validate_launch_environment(tool, vars)?;
        ensure!(self.connection_summary(tool, id).is_some(), "Connection was removed");
        Ok(Some(self.read_connection(tool, id)?.launch(tool)?))
    }

    /// Persistent CLI-owned credentials: bootstrap once, then let the CLI refresh them.
    pub fn adopt_external_login(&self, tool: Tool) {
        if tool.has_accounts() { self.check_live_identity(tool); }
    }

    pub fn launch_environment(&self, tool: Tool) -> Result<Vec<(String, String)>> {
        self.launch_environment_base(tool)
    }

    /// Background new-launch preparation only. Optional asset failures are safe,
    /// bounded status rows; account/environment validation retains existing errors.
    pub fn prepare_launch_environment(&self, tool: Tool) -> Result<(Vec<(String, String)>, crate::extensions::ExtensionReport)> {
        let mut variables = self.launch_environment_base(tool)?;
        let mut report = crate::extensions::ExtensionReport::default();
        let Some(id) = variables.iter().find(|(key, _)| key == "KILN_AGENT_PROFILE").map(|(_, value)| value.clone()) else { return Ok((variables, report)); };
        if tool == Tool::Antigravity { return Ok((variables, report)); }
        let _op = self.inner.op.lock();
        self.validate_launch_environment(tool, &variables)?;
        let env = &self.inner.env;
        let source = if tool == Tool::Claude { env.claude_config_dir.clone().unwrap_or_else(|| env.home.join(".claude")) } else { env.codex_home.clone() };
        let destination = self.runtime_dir(tool, &id);
        report = crate::extensions::reconcile_with_overrides(tool, &source, &destination,
            env.claude_plugin_cache.as_deref(), env.claude_plugin_dirs, env.claude_plugin_seed);
        if tool == Tool::Codex
            && let Some(marketplace) = crate::extensions::prepare_codex_chrome(
                &env.home, &source, &destination, &mut report,
            )
        {
            variables.push(marketplace);
        }
        if tool == Tool::Claude {
            variables.push(("CLAUDE_CODE_PLUGIN_CACHE_DIR".into(), destination.join("plugins").to_string_lossy().into_owned()));
            if env.claude_plugin_dirs { variables.push(("CLAUDE_CODE_PLUGIN_DIRS".into(), String::new())); }
            if env.claude_plugin_seed { variables.push(("CLAUDE_CODE_PLUGIN_SEED_DIR".into(), String::new())); }
        }
        Ok((variables, report))
    }

    fn launch_environment_base(&self, tool: Tool) -> Result<Vec<(String, String)>> {
        if !tool.has_accounts() { return Ok(Vec::new()); }
        let _op = self.inner.op.lock();
        let Some(id) = self.active(tool) else { return Ok(Vec::new()); };
        let dir = self.runtime_dir(tool, &id);
        let env = &self.inner.env;
        if self.connection_summary(tool, &id).is_some() {
            // Never inherit subscription auth or provider settings into a connection.
            std::fs::create_dir_all(&dir)?;
            #[cfg(unix)] {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
            }
            if !dir.join("initialized").is_file() {
                write_secret_atomic(&dir.join("initialized"), b"1")?;
            }
            if tool == Tool::Claude { crate::claude_mcp::inherit(&env.claude_json_path(), &dir)?; }
            return Ok(vec![
                ((if tool == Tool::Claude { "CLAUDE_CONFIG_DIR" } else { "CODEX_HOME" }).into(), dir.to_string_lossy().into_owned()),
                ("KILN_AGENT_PROFILE".into(), id.clone()),
                (connection::MARKER.into(), id),
            ]);
        }
        if tool == Tool::Antigravity {
            if self.runtime_secret(tool, &id)?.is_none() {
                ensure!(!self.pending_login(tool, &id), "{}", kiln_common::i18n::tr("로그인 갱신을 적용한 후 새 세션을 여세요"));
                ensure!(!dir.join("initialized").exists(), "{}", kiln_common::i18n::tr("이 계정은 다시 로그인해야 합니다."));
                let secret = env.store.get(&profile_service(tool), &id)?.context("saved account credentials missing")?;
                self.write_runtime(tool, &id, &secret, None)?;
            }
            antigravity::prepare(env, &dir)?;
            let mut variables = antigravity::environment(&dir);
            variables.push(("KILN_AGENT_PROFILE".into(), id));
            return Ok(variables);
        }
        let credential = self.runtime_secret(tool, &id)?;
        if credential.is_none() {
            if self.pending_login(tool, &id) { bail!("{}", kiln_common::i18n::tr("로그인 갱신을 적용한 후 새 세션을 여세요")); }
            // An initialized directory with missing credentials means logout, not a
            // request to restore an old refresh token from a historical snapshot.
            if dir.join("initialized").exists() { bail!("{}", kiln_common::i18n::tr("이 계정은 다시 로그인해야 합니다.")); }
            let secret = env.store.get(&profile_service(tool), &id)?.context("saved account credentials missing")?;
            std::fs::create_dir_all(&dir)?;
            #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?; }
            let source = match tool {
                Tool::Claude => env.claude_config_dir.clone().unwrap_or_else(||env.home.join(".claude")),
                Tool::Codex => env.codex_home.clone(),
                Tool::Antigravity => bail!("Antigravity logins are not saved as accounts"),
                Tool::Other(_) => bail!(NO_ACCOUNTS),
            };
            for file in match tool {
                Tool::Claude => &["settings.json", "CLAUDE.md"][..],
                Tool::Codex => &["config.toml", "AGENTS.md"][..],
                Tool::Antigravity | Tool::Other(_) => &[][..],
            } {
                if !dir.join(file).exists() && let Ok(bytes) = std::fs::read(source.join(file)) { write_secret_atomic(&dir.join(file), &bytes)?; }
            }
            if tool == Tool::Claude {
                let oauth = self.with_state(|s|s.settings.claude.profiles.iter().find(|p|p.profile.id==id).and_then(|p|p.oauth_account.clone()));
                claude::write_oauth_account(&claude::config_path(&dir), oauth.as_ref())?;
                if env.claude_live_in_store { env.store.set(&crate::login::claude_service(Some(&dir)), &env.username, &secret)?; }
                else { write_secret_atomic(&dir.join(".credentials.json"), secret.as_bytes())?; }
            } else { write_secret_atomic(&dir.join("auth.json"), secret.as_bytes())?; }
            write_secret_atomic(&dir.join("initialized"), b"1")?;
        }
        if tool == Tool::Claude { crate::claude_mcp::inherit(&env.claude_json_path(), &dir)?; }
        let mut variables = vec![(if tool == Tool::Claude { "CLAUDE_CONFIG_DIR" } else { "CODEX_HOME" }.into(), dir.to_string_lossy().into_owned()), ("KILN_AGENT_PROFILE".into(), id.clone())];
        if tool == Tool::Codex && !dir.join("auth.json").exists() {
            // A legacy/manual CLI may have migrated this namespace to Keyring.
            // Preserve its current store; never seed a second refresh-token copy.
            self.usage_secret(tool, &id)?.context("account identity unavailable")?;
            variables.push(("KILN_CODEX_AUTH_STORE".into(), "keyring".into()));
        }
        Ok(variables)
    }

    /// Validate the original saved account before interrupting a running panel.
    pub fn validate_launch_environment(&self,tool:Tool,variables:&[(String,String)])->Result<()> {
        let id=variables.iter().find(|(key,_)|key=="KILN_AGENT_PROFILE").map(|(_,value)|value);
        if tool == Tool::Antigravity && id.is_none() { return Ok(()); }
        if !tool.has_accounts() { ensure!(id.is_none(), "unexpected account for {}", tool.display_name()); return Ok(()); }
        let id=id.context("original account not recorded")?;
        if !self.profiles(tool).iter().any(|p|p.id==*id) {bail!("original account was removed");}
        let marker = variables.iter().find(|(key, _)| key == connection::MARKER).map(|(_, value)| value);
        ensure!(if self.connection_summary(tool, id).is_some() { marker == Some(id) } else { marker.is_none() }, "Connection identity changed");
        let key=match tool {Tool::Claude=>"CLAUDE_CONFIG_DIR",Tool::Codex=>"CODEX_HOME",Tool::Antigravity=>"HOME",Tool::Other(_)=>bail!(NO_ACCOUNTS)};
        let config=variables.iter().find(|(k,_)|k==key).map(|(_,v)|PathBuf::from(v)).context("original account configuration missing")?;
        if config!=self.runtime_dir(tool,id) {bail!("account configuration changed");}
        if tool == Tool::Claude { crate::claude_mcp::inherit(&self.inner.env.claude_json_path(), &config)?; }
        if tool == Tool::Antigravity {
            for pair in antigravity::environment(&config) { ensure!(variables.contains(&pair), "Antigravity account configuration changed"); }
            ensure!(self.runtime_secret(tool, id)?.is_some(), "Antigravity sign-in required");
            antigravity::prepare(&self.inner.env, &config)?;
        }
        Ok(())
    }

    fn runtime_dir(&self, tool: Tool, id: &str) -> PathBuf {
        // IDs are generated by Kiln, never accepted as a filesystem path.
        self.inner.env.settings_path.parent().unwrap().join("agent-accounts").join(tool.key()).join(id)
    }

    fn runtime_oauth(&self,tool:Tool,id:&str)->Result<Option<Value>> {
        if tool!=Tool::Claude {return Ok(None);}
        let path=claude::config_path(&self.runtime_dir(tool,id));
        match std::fs::metadata(&path) {
            Ok(_)=>claude::read_oauth_account(&path),
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>Ok(None),
            Err(e)=>Err(e.into()),
        }
    }

    fn restore_runtime(&self, tool: Tool, id: &str, secret: Option<&str>, oauth: Option<&Value>) -> Result<()> {
        let dir=self.runtime_dir(tool,id);
        if tool == Tool::Antigravity { return antigravity::write(&self.inner.env, &dir, secret); }
        if tool==Tool::Claude {claude::write_oauth_account(&claude::config_path(&dir),oauth)?;}
        if tool==Tool::Claude && self.inner.env.claude_live_in_store {
            let service=crate::login::claude_service(Some(&dir));
            if let Some(secret)=secret {self.inner.env.store.set(&service,&self.inner.env.username,secret)?;}
            else {self.inner.env.store.delete(&service,&self.inner.env.username)?;}
            // Preserve the CLI's private-file fallback if Keychain refresh used it.
            let fallback=dir.join(".credentials.json");
            if fallback.exists() {
                if let Some(secret)=secret {write_secret_atomic(&fallback,secret.as_bytes())?;}
                else {std::fs::remove_file(fallback)?;}
            }
        } else {
            let path=dir.join(if tool==Tool::Claude {".credentials.json"} else {"auth.json"});
            if let Some(secret)=secret {write_secret_atomic(&path,secret.as_bytes())?;}
            else if path.exists() {std::fs::remove_file(path)?;}
        }
        Ok(())
    }

    fn write_runtime(&self, tool: Tool, id: &str, secret: &str, oauth: Option<&Value>) -> Result<()> {
        let dir=self.runtime_dir(tool,id);
        let old=self.runtime_secret(tool,id)?;
        let old_oauth=self.runtime_oauth(tool,id)?;
        let result=(|| {self.restore_runtime(tool,id,Some(secret),oauth)?;write_secret_atomic(&dir.join("initialized"),b"1")})();
        if let Err(error)=result {
            self.restore_runtime(tool,id,old.as_deref(),old_oauth.as_ref())?;
            return Err(error);
        }
        Ok(())
    }

    fn runtime_secret(&self, tool: Tool, id: &str) -> Result<Option<String>> {
        let dir = self.runtime_dir(tool, id);
        if !dir.is_dir() { return Ok(None); }
        match tool {
            Tool::Claude => Ok(self.inner.env.claude_secret(Some(&dir))?.map(|x| x.0)),
            Tool::Codex => {
                // Managed panels pin file storage; prefer that file, then inspect
                // CLI-owned Keyring configuration for legacy/manual sessions.
                if let Some(secret) = read_secret(&dir.join("auth.json"))? { return Ok(Some(secret)); }
                codex::read_credentials(&dir, self.inner.env.store.as_ref())
            },
            Tool::Antigravity => antigravity::read(&self.inner.env, &dir),
            Tool::Other(_) => Ok(None),
        }
    }

    /// 현재 자격증명을 활성 프로필 스냅샷에 되돌려 쓴다(토큰 회전 대응).
    /// 현재 로그인 이메일과 활성 프로필 이메일이 둘 다 있는데 다르면 쓰지 않는다.
    pub fn sync_back(&self, tool: Tool) -> Result<()> {
        let _op = self.inner.op.lock();
        self.sync_back_locked(tool)
    }

    fn sync_back_locked(&self, tool: Tool) -> Result<()> {
        let Some((active, active_email)) = self.with_state(|s| {
            let ts = s.settings.tool(tool);
            let a = ts.active.clone()?;
            let p = ts.profiles.iter().find(|p| p.profile.id == a)?;
            if p.pending_login || p.connection.is_some() { return None; }
            Some((a, p.profile.email.clone()))
        }) else {
            return Ok(());
        };
        if let Some(secret) = self.runtime_secret(tool, &active)? {
            self.inner.env.store.set(&profile_service(tool), &active, &secret)?;
            return Ok(());
        }
        if self.runtime_dir(tool, &active).join("initialized").exists() { return Ok(()); }
        if tool == Tool::Antigravity { return Ok(()); }
        let Some((secret, _)) = self.read_live(tool)? else { return Ok(()); };
        let (live_email, oauth) = self.live_identity(tool, Some(&secret));
        if active_email.as_ref().is_none_or(|a| live_email.as_ref().is_none_or(|l|!a.eq_ignore_ascii_case(l))) {
            log::warn!("accounts: sync-back skipped for {}: logged-in account differs from active profile", tool.key());
            return Ok(());
        }
        self.inner.env.store.set(&profile_service(tool), &active, &secret)?;
        if let Some(oa) = oauth {
            self.with_state(|s| {
                if let Some(p) = s.settings.tool_mut(tool).profiles.iter_mut().find(|p| p.profile.id == active) {
                    p.oauth_account = Some(oa);
                }
            });
        }
        Ok(())
    }

    fn restore_live(&self,tool:Tool,previous:Option<&str>)->Result<()> {
        if tool == Tool::Antigravity { return Ok(()); }
        if let Some(secret)=previous {return self.write_live(tool,secret);}
        let env=&self.inner.env;
        if tool==Tool::Claude && env.claude_live_in_store {
            let service=crate::login::claude_service(env.claude_config_dir.as_deref());
            if let Some((_,account))=env.store.get_by_service(&service)? {env.store.delete(&service,&account)?;}
        } else if tool.has_accounts() {
            let path=if tool==Tool::Claude {env.claude_credentials_path()} else {codex::auth_path(&env.codex_home)};
            if path.exists() {std::fs::remove_file(path)?;}
        }
        Ok(())
    }

    /// 활성 프로필로 sync-back 한 뒤 `id` 의 자격증명을 현재 자격증명으로 바꾼다.
    pub fn switch_to(&self, tool: Tool, id: &str) -> Result<()> {
        let _op = self.inner.op.lock();
        let Some((email, oauth)) = self.with_state(|s| {
            s.settings.tool(tool).profiles.iter().find(|p| p.profile.id == id).map(|p| (p.profile.email.clone(), p.oauth_account.clone()))
        }) else {
            bail!(kiln_common::trf!("프로필을 찾을 수 없습니다: {id}"));
        };
        self.sync_back_locked(tool)?;
        let native_fingerprint = self.read_live(tool).ok()
            .map(|current| current.map_or_else(|| "absent".into(), |(secret, _)| Self::live_fingerprint(&secret)));
        let external_digest = Self::native_connection_digest(self.native_connection(tool).as_ref());
        if self.connection_summary(tool, id).is_some() {
            self.read_connection(tool, id)?.launch(tool)?;
            let previous = self.with_state(|s| {
                let old = s.settings.clone();
                let ts = s.settings.tool_mut(tool);
                ts.active = Some(id.into());
                ts.active_since = now_unix();
                ts.live_fingerprint = native_fingerprint;
                ts.external_connection_fingerprint = Some(external_digest);
                old
            });
            if let Err(error) = self.persist() {
                self.with_state(|s| s.settings = previous);
                return Err(error);
            }
            self.with_state(|s| s.events.push(AccountsEvent::Switched { tool, id: id.into() }));
            return Ok(());
        }
        if self.active(tool).as_deref() == Some(id) && !self.pending_login(tool, id) {
            return Ok(());
        }
        let pending=self.pending_login(tool,id);
        let secret = if pending {self.inner.env.store.get(&profile_service(tool),id)?.context("new sign-in credentials missing")?}
            else if let Some(secret)=self.runtime_secret(tool,id)? {secret}
            else if self.runtime_dir(tool,id).join("initialized").exists() {bail!("{}",kiln_common::i18n::tr("이 계정은 다시 로그인해야 합니다."));}
            else {self.inner.env.store.get(&profile_service(tool),id)?.with_context(||kiln_common::trf!("프로필 {id} 의 저장된 자격증명이 없습니다"))?};
        let previous_runtime=self.runtime_secret(tool,id)?;
        let previous_runtime_oauth=self.runtime_oauth(tool,id)?;
        let previous = if tool == Tool::Antigravity { None } else { self.read_live(tool)? };
        let previous_oauth=if tool==Tool::Claude {claude::read_oauth_account(&self.inner.env.claude_json_path())?} else {None};
        let (previous_settings,previous_email,previous_events)=self.with_state(|s|(s.settings.clone(),s.live_email[idx(tool)].clone(),s.events.len()));
        if tool != Tool::Antigravity { self.write_live(tool, &secret)?; }
        if tool == Tool::Claude && let Some(oa) = &oauth
            && let Err(error) = claude::write_oauth_account(&self.inner.env.claude_json_path(), Some(oa)) {
            self.restore_live(tool,previous.as_ref().map(|(v,_)|v.as_str()))?;
            return Err(error);
        }
        if tool == Tool::Antigravity || pending && self.runtime_dir(tool,id).is_dir() {
            if let Err(error)=self.write_runtime(tool,id,&secret,oauth.as_ref()) {
                self.restore_live(tool,previous.as_ref().map(|(v,_)|v.as_str()))?;
                if tool==Tool::Claude {claude::write_oauth_account(&self.inner.env.claude_json_path(),previous_oauth.as_ref())?;}
                return Err(error);
            }
        }
        self.with_state(|s| {
            let ts = s.settings.tool_mut(tool);
            ts.active = Some(id.to_string());
            ts.active_since = now_unix();
            ts.external_connection_fingerprint = Some(external_digest);
            ts.live_fingerprint = if tool == Tool::Antigravity { native_fingerprint } else { Some(Self::live_fingerprint(&secret)) };
            if let Some(profile) = ts.profiles.iter_mut().find(|profile| profile.profile.id == id) { profile.pending_login = false; }
            s.live_email[idx(tool)] = Some(email);
            s.login_required.remove(&(tool, id.to_string()));
            s.events.push(AccountsEvent::Switched { tool, id: id.to_string() });
        });
        if let Err(error)=self.persist() {
            self.with_state(|s| {s.settings=previous_settings;s.live_email[idx(tool)]=previous_email;s.events.truncate(previous_events);});
            if tool == Tool::Antigravity || pending && self.runtime_dir(tool,id).is_dir() {self.restore_runtime(tool,id,previous_runtime.as_deref(),previous_runtime_oauth.as_ref())?;}
            self.restore_live(tool,previous.as_ref().map(|(v,_)|v.as_str()))?;
            if tool==Tool::Claude {claude::write_oauth_account(&self.inner.env.claude_json_path(),previous_oauth.as_ref())?;}
            return Err(error);
        }
        Ok(())
    }

    /// 저장된 프로필을 지운다. 사용 중인 프로필은 지울 수 없다.
    pub fn remove(&self, tool: Tool, id: &str) -> Result<()> {
        let _op = self.inner.op.lock();
        if self.active(tool).as_deref() == Some(id) {
            bail!(kiln_common::trf!("사용 중인 계정은 삭제할 수 없습니다. 다른 계정으로 전환한 뒤 삭제하세요"));
        }
        if !self.profiles(tool).iter().any(|p| p.id == id) {
            bail!(kiln_common::trf!("프로필을 찾을 수 없습니다: {id}"));
        }
        let service = if self.connection_summary(tool, id).is_some() { Self::connection_service(tool) } else { profile_service(tool) };
        self.inner.env.store.delete(&service, id)?;
        self.with_state(|s| {
            s.settings.tool_mut(tool).profiles.retain(|p| p.profile.id != id);
            s.usage.remove(&(tool, id.to_string()));
            s.usage_poll.remove(&(tool, id.to_string()));
            s.limited_at.remove(&(tool, id.to_string()));
            s.login_required.remove(&(tool, id.to_string()));
        });
        self.persist()
    }

    pub fn rename(&self, tool: Tool, id: &str, label: &str) -> Result<()> {
        let label = label.trim();
        if label.is_empty() {
            bail!(kiln_common::trf!("이름은 비울 수 없습니다"));
        }
        let found = self.with_state(|s| {
            s.settings.tool_mut(tool).profiles.iter_mut().find(|p| p.profile.id == id).map(|p| p.profile.label = label.to_string()).is_some()
        });
        if !found {
            bail!(kiln_common::trf!("프로필을 찾을 수 없습니다: {id}"));
        }
        self.persist()
    }

    // ---- 사용량·순환 ----

    /// 계정이 한도에 걸렸다고 표시한다. 새 사용량이 들어오거나 일정 시간이 지나면 풀린다.
    pub fn mark_limited(&self, tool: Tool, id: &str) {
        self.with_state(|s| {
            s.limited_at.insert((tool, id.to_string()), now_unix());
        });
    }

    fn is_exhausted(s: &State, tool: Tool, id: &str, now: i64) -> bool {
        let key = (tool, id.to_string());
        s.usage.get(&key).is_some_and(|u| u.exhausted_at(now)) || s.limited_at.get(&key).is_some_and(|t| now - t < LIMITED_HOLD_SECS)
    }

    /// 활성 계정 다음부터 순서대로 돌며 한도가 소진되지 않은 첫 계정. 활성 계정은 고르지 않는다.
    pub fn next_with_headroom(&self, tool: Tool) -> Option<Profile> {
        let now = now_unix();
        self.with_state(|s| {
            let ts = s.settings.tool(tool);
            let n = ts.profiles.len();
            let start = ts.active.as_ref().and_then(|a| ts.profiles.iter().position(|p| p.profile.id == *a));
            if start.is_some_and(|i| ts.profiles[i].connection.is_some()) { return None; }
            let first = start.map_or(0, |i| i + 1);
            (0..n)
                .map(|k| (first + k) % n)
                .filter(|i| Some(*i) != start)
                .filter(|i| !ts.profiles[*i].pending_login && ts.profiles[*i].connection.is_none())
                .map(|i| &ts.profiles[i].profile)
                .find(|p| !Self::is_exhausted(s, tool, &p.id, now))
                .cloned()
        })
    }

    /// 활성 계정을 한도 도달로 표시하고 여유 있는 다음 계정으로 전환한다. 전환한 계정을 돌려준다.
    pub fn rotate(&self, tool: Tool) -> Result<Option<Profile>> {
        if let Some(a) = self.active(tool) {
            if self.connection_summary(tool, &a).is_some() { return Ok(None); }
            self.mark_limited(tool, &a);
        }
        let Some(next) = self.next_with_headroom(tool) else {
            return Ok(None);
        };
        self.switch_to(tool, &next.id)?;
        Ok(Some(next))
    }

    fn set_usage(&self, tool: Tool, id: &str, u: Usage) {
        self.with_state(|s| {
            if !s.settings.tool(tool).profiles.iter().any(|p| p.profile.id == id) { return; }
            let key = (tool, id.to_string());
            if !u.is_unavailable() {
                s.limited_at.remove(&key);
                if let Some(p) = s.settings.tool_mut(tool).profiles.iter_mut().find(|p| p.profile.id == id) {
                    p.last_usage = Some(u.clone());
                    p.last_usage_at = Some(now_unix());
                }
            } else if let Some(prev) = s.usage.get(&key)
                && (prev.five_hour.is_some() || prev.seven_day.is_some() || !prev.groups.is_empty())
            {
                let mut kept = prev.clone();
                kept.status = u.status.clone();
                s.usage.insert(key, kept);
                return;
            }
            s.usage.insert(key, u);
        });
    }

    /// Starts one lifecycle-bound background worker. The settings pane need not be open.
    fn start_usage_updates(&self) {
        self.start_usage_updates_with_interval(std::time::Duration::from_secs(300));
    }

    fn start_usage_updates_with_interval(&self, interval: std::time::Duration) {
        use std::sync::atomic::Ordering;
        if self.inner.usage_worker_started.swap(true, Ordering::Relaxed) { return; }
        let weak = Arc::downgrade(&self.inner);
        std::thread::spawn(move || {
            let mut next = std::time::Instant::now();
            loop {
                let Some(inner) = weak.upgrade() else { break };
                if inner.shutting_down.load(Ordering::Relaxed) { break; }
                let manager = AccountManager { inner };
                let periodic = std::time::Instant::now() >= next;
                for tool in Tool::NATIVE.into_iter().filter(|tool| tool.has_accounts()) {
                    if periodic || manager.usage_due(tool, now_unix()) {
                        manager.refresh_usage_impl(tool, false);
                    }
                }
                if periodic {
                    if manager.inner.env.settings_path == kiln_common::paths::config_file("accounts.json") {
                        manager.check_live_identity_async();
                    }
                    next = std::time::Instant::now() + interval;
                }
                drop(manager);
                std::thread::sleep(interval.min(std::time::Duration::from_secs(1)));
            }
        });
    }

    /// A later account can become due between periodic credential checks.
    fn usage_due(&self, tool: Tool, now: i64) -> bool {
        self.with_state(|s| !s.refreshing[idx(tool)] && s.settings.tool(tool).profiles.iter().any(|profile| {
            !usage_waits_for_apply(tool, profile.pending_login) && s.usage_poll.get(&(tool, profile.profile.id.clone())).is_some_and(|poll| {
                poll.next_at > 0 && now >= poll.next_at.max(poll.blocked_until)
            })
        }))
    }

    pub fn usage_fetched_at(&self, tool: Tool, id: &str) -> Option<i64> {
        self.with_state(|s| s.settings.tool(tool).profiles.iter().find(|p| p.profile.id == id).and_then(|p| p.last_usage_at))
    }

    /// Opening settings refreshes both providers before cached usage is rendered.
    pub fn settings_visibility(&self, visible: bool) {
        let opened = self.with_state(|s| {
            let opened = visible && !s.settings_visible;
            s.settings_visible = visible;
            opened
        });
        if opened {
            for tool in Tool::NATIVE.into_iter().filter(|tool| tool.has_accounts()) { self.refresh_usage(tool); }
        }
    }

    /// Refresh all saved accounts; concurrent requests and provider backoff are respected.
    pub fn refresh_usage(&self, tool: Tool) { self.refresh_usage_impl(tool, true); }

    fn refresh_usage_impl(&self, tool: Tool, manual: bool) {
        use std::sync::atomic::Ordering;
        if !tool.has_accounts() || self.inner.shutting_down.load(Ordering::Relaxed) || self.profiles(tool).is_empty() { return; }
        let started = self.with_state(|s| !std::mem::replace(&mut s.refreshing[idx(tool)], true));
        if !started { return; }
        self.repaint();
        let m = self.clone();
        std::thread::spawn(move || {
            if tool == Tool::Antigravity {
                m.refresh_antigravity_usage(manual);
            } else if tool == Tool::Codex && m.inner.env.codex_native_probe.is_some() {
                m.refresh_native_codex(manual);
            } else {
                m.check_profile_credentials();
                if tool == Tool::Codex && m.inner.env.codex_probe.is_none() {
                    m.refresh_codex_logs();
                } else { m.refresh_profiles(tool, manual); }
            }
            m.with_state(|s| s.refreshing[idx(tool)] = false);
            m.persist_logged();
            m.repaint();
        });
    }

    /// Test-only synchronous boundary; never used by rendering.
    pub fn refresh_usage_blocking(&self, tool: Tool) {
        self.refresh_usage(tool);
        while self.is_refreshing(tool) { std::thread::sleep(std::time::Duration::from_millis(5)); }
    }

    fn refresh_antigravity_usage(&self, manual: bool) {
        let tool = Tool::Antigravity;
        for profile in self.profiles(tool) {
            if self.connection_summary(tool, &profile.id).is_some() { continue; }
            if self.inner.shutting_down.load(std::sync::atomic::Ordering::Relaxed) { break; }
            if self.pending_login(tool, &profile.id) { continue; }
            let due = self.with_state(|state| {
                let poll = state.usage_poll.entry((tool, profile.id.clone())).or_default();
                now_unix() >= poll.blocked_until && (manual || now_unix() >= poll.next_at)
            });
            if !due { continue; }
            let runtime = self.runtime_dir(tool, &profile.id);
            let result = (|| -> Result<Usage> {
                {
                    let _op = self.inner.op.lock();
                    self.runtime_secret(tool, &profile.id)?.context("Antigravity sign-in required")?;
                    antigravity::prepare(&self.inner.env, &runtime)?;
                }
                let usage = (self.inner.env.antigravity_usage)(&runtime)?;
                let secret = self.runtime_secret(tool, &profile.id)?.context("Antigravity sign-in required")?;
                let actual = (self.inner.env.antigravity_identity)(&secret)?;
                ensure!(profile.email.as_ref().is_some_and(|email| email.eq_ignore_ascii_case(&actual)), "account credentials do not match saved profile");
                Ok(usage)
            })();
            let _op = self.inner.op.lock();
            if self.pending_login(tool, &profile.id) || !self.profiles(tool).iter().any(|p| p.id == profile.id && p.email == profile.email) { continue; }
            self.with_state(|state| {
                let poll = state.usage_poll.entry((tool, profile.id.clone())).or_default();
                poll.next_at = now_unix() + 300;
                poll.blocked_until = if result.is_err() { poll.next_at } else { 0 };
            });
            self.set_usage(tool, &profile.id, result.unwrap_or_else(Usage::unavailable));
            self.repaint();
        }
    }

    fn refresh_native_codex(&self, manual: bool) {
        for profile in self.profiles(Tool::Codex) {
            if self.connection_summary(Tool::Codex, &profile.id).is_some() { continue; }
            if self.inner.shutting_down.load(std::sync::atomic::Ordering::Relaxed) { break; }
            if self.pending_login(Tool::Codex, &profile.id) { continue; }
            let now = now_unix();
            let due = self.with_state(|s| {
                let poll = s.usage_poll.entry((Tool::Codex, profile.id.clone())).or_default();
                now >= poll.blocked_until && (manual || now >= poll.next_at)
            });
            if !due { continue; }
            let result = self.probe_codex_profile(&profile, manual);
            let _op = self.inner.op.lock();
            if self.pending_login(Tool::Codex, &profile.id) || !self.profiles(Tool::Codex).iter().any(|p| p.id == profile.id && p.email == profile.email) { continue; }
            self.with_state(|s| {
                let poll = s.usage_poll.entry((Tool::Codex, profile.id.clone())).or_default();
                poll.next_at = now_unix() + 300;
                poll.blocked_until = if result.is_err() { poll.next_at } else { 0 };
            });
            self.set_usage(Tool::Codex, &profile.id, result.unwrap_or_else(Usage::unavailable));
            self.repaint();
        }
    }

    fn probe_codex_profile(&self, profile: &Profile, details: bool) -> Result<Usage> {
        let probe = self.inner.env.codex_native_probe.as_ref().context("Codex usage reader unavailable")?;
        self.with_codex_home(profile, |home, email| probe(home, email, details))
    }

    /// Runs `call` with the Codex home that holds `profile`'s login and its email: the
    /// profile's runtime folder, or the default CLI home for the active profile when the
    /// runtime login is missing. The CLI checks the account's identity before answering.
    fn with_codex_home<T>(&self, profile: &Profile, call: impl Fn(&Path, &str) -> Result<T>) -> Result<T> {
        let runtime = self.runtime_dir(Tool::Codex, &profile.id);
        let home = if runtime.is_dir() { &runtime } else { &self.inner.env.codex_home };
        let email = profile.email.as_deref().context("account identity unavailable")?;
        call(home, email).or_else(|error| {
            if error.to_string() == "authentication required"
                && home != &self.inner.env.codex_home
                && self.active(Tool::Codex).as_deref() == Some(&profile.id)
            {
                call(&self.inner.env.codex_home, email)
            } else { Err(error) }
        })
    }

    fn codex_profile(&self, id: &str) -> Result<Profile> {
        let profile = self.profiles(Tool::Codex).into_iter().find(|profile| profile.id == id).context("account profile missing")?;
        if self.pending_login(Tool::Codex, id) { bail!("account sign-in is not applied yet"); }
        Ok(profile)
    }

    /// Redeems one rate-limit reset credit of Codex profile `id` through its CLI, then reads
    /// its usage again with the reset-credit details.
    pub fn redeem_reset_credit(&self, id: &str) -> Result<crate::ResetOutcome> {
        let profile = self.codex_profile(id)?;
        let outcome = self.with_codex_home(&profile, |home, email| (self.inner.env.codex_reset)(home, email))?;
        self.refresh_usage(Tool::Codex);
        Ok(outcome)
    }

    /// Starts reading the token usage history of Codex profile `id`.
    pub fn load_usage_history(&self, id: &str) {
        let id = id.to_owned();
        let started = self.with_state(|s| {
            if s.histories.get(&id) == Some(&HistoryState::Loading) { return false; }
            s.histories.insert(id.clone(), HistoryState::Loading);
            true
        });
        if !started { return; }
        self.repaint();
        let manager = self.clone();
        std::thread::spawn(move || {
            let result = manager.codex_profile(&id).and_then(|profile| manager.with_codex_home(&profile, |home, email| (manager.inner.env.codex_history)(home, email)));
            let state = match result { Ok(history) => HistoryState::Ready(history), Err(error) => HistoryState::Failed(format!("{error:#}")) };
            manager.with_state(|s| s.histories.insert(id, state));
            manager.repaint();
        });
    }

    /// The last usage history request of Codex profile `id`.
    pub fn usage_history(&self, id: &str) -> Option<HistoryState> {
        self.with_state(|s| s.histories.get(id).cloned())
    }

    fn usage_secret(&self, tool: Tool, id: &str) -> Result<Option<String>> {
        Ok(self.usage_credentials(tool, id)?.map(|(secret, _)| secret))
    }

    /// The credentials a usage read uses for profile `id`, and where they are kept.
    fn usage_credentials(&self, tool: Tool, id: &str) -> Result<Option<(String, UsageSource)>> {
        let stored = self.with_state(|state| state.settings.tool(tool).profiles.iter().find(|profile| profile.profile.id == id).cloned()).context("account profile missing")?;
        let expected = stored.profile.email.as_deref().context("account identity unavailable")?;
        let matches = |email: Option<String>| email.is_some_and(|email| email.eq_ignore_ascii_case(expected));
        if tool == Tool::Claude && stored.pending_login {
            let secret = self.inner.env.store.get(&profile_service(tool), id)?;
            if secret.is_some() && !matches(stored.oauth_account.as_ref().and_then(claude::oauth_email)) { bail!("account credentials do not match saved profile"); }
            return Ok(secret.map(|secret| (secret, UsageSource::Staged)));
        }
        if self.runtime_dir(tool, id).is_dir() {
            let Some(secret) = self.runtime_secret(tool, id)? else { return Ok(None); };
            let email = match tool {
                Tool::Claude => self.runtime_oauth(tool, id)?.as_ref().and_then(claude::oauth_email),
                Tool::Codex => codex::auth_email(&secret),
                Tool::Antigravity | Tool::Other(_) => None,
            };
            if !matches(email) { bail!("account credentials do not match saved profile"); }
            if let Some(live) = self.live_stands_in(tool, id, &secret) { return Ok(Some((live, UsageSource::Live))); }
            return Ok(Some((secret, UsageSource::Runtime(self.runtime_dir(tool, id)))));
        }
        if self.active(tool).as_deref() == Some(id)
            && let Some((secret, _)) = self.read_live(tool)?
            && matches(self.live_identity(tool, Some(&secret)).0)
        { return Ok(Some((secret, UsageSource::Live))); }
        let secret = self.inner.env.store.get(&profile_service(tool), id)?;
        let email = match tool {
            Tool::Claude => stored.oauth_account.as_ref().and_then(claude::oauth_email),
            Tool::Codex => secret.as_deref().and_then(codex::auth_email),
            Tool::Antigravity | Tool::Other(_) => None,
        };
        if secret.is_some() && !matches(email) { bail!("account credentials do not match saved profile"); }
        Ok(secret.map(|secret| (secret, UsageSource::Snapshot)))
    }

    /// The live Claude login that stands in for the runtime login `runtime` of the active
    /// profile `id` while `runtime` is expiring and the live CLI login of the same account is
    /// not: the CLI in use renews the live login, and the runtime copy of an account whose
    /// sessions use the live login is no longer renewed by anything.
    fn live_stands_in(&self, tool: Tool, id: &str, runtime: &str) -> Option<String> {
        if tool != Tool::Claude || self.active(tool).as_deref() != Some(id) { return None; }
        let now_ms = now_unix().saturating_mul(1000);
        if !claude_refresh::expiring(runtime, now_ms) { return None; }
        let expected = self.with_state(|state| state.settings.tool(tool).profiles.iter().find(|profile| profile.profile.id == id).and_then(|profile| profile.profile.email.clone()))?;
        let (live, _) = self.read_live(tool).ok().flatten()?;
        let same_account = self.live_identity(tool, Some(&live)).0.is_some_and(|email| email.eq_ignore_ascii_case(&expected));
        (same_account && claude::access_token(&live).is_ok() && !claude_refresh::expiring(&live, now_ms)).then_some(live)
    }

    /// Renews Claude `secret` for profile `id` when it is about to expire, as the CLI renews it:
    /// in a Claude Code credential store under the CLI's locks, or in Kiln's store when Kiln holds
    /// the only copy of the login. None while the CLI is renewing it.
    fn renew_claude(&self, id: &str, source: &UsageSource, secret: &str, now_ms: i64) -> Result<Option<String>> {
        let env = &self.inner.env;
        let (config, folder) = match source {
            UsageSource::Runtime(dir) => (Some(dir.clone()), dir.clone()),
            UsageSource::Live => (env.claude_config_dir.clone(), env.claude_config_dir.clone().unwrap_or_else(|| env.home.join(".claude"))),
            UsageSource::Snapshot | UsageSource::Staged => return self.renew_saved_claude(id, source, secret, now_ms),
        };
        let observed = claude::access_token(secret)?;
        std::fs::create_dir_all(&folder)?;
        let Some(_lock) = claude_refresh::RefreshLock::acquire(&folder, RENEWAL_LOCK_ATTEMPTS, std::time::Duration::from_millis(1500))? else { return Ok(None) };
        let read = || -> Result<(String, Option<String>)> {
            let _op = self.inner.op.lock();
            if self.usage_credentials(Tool::Claude, id)?.is_none_or(|(_, now)| &now != source) { bail!("account credentials changed"); }
            env.claude_secret(config.as_deref())?.context("account credentials missing")
        };
        let (stored, _) = read()?;
        if claude::access_token(&stored).ok().as_deref() != Some(observed.as_str()) || !claude_refresh::expiring(&stored, now_ms) {
            return Ok(Some(stored));
        }
        let grant = claude_refresh::Grant::from_secret(&stored).ok_or(claude_refresh::SignInRequired)?;
        let renewed = (env.claude_renew)(&grant)?;
        let _op = self.inner.op.lock();
        let (current, account) = env.claude_secret(config.as_deref())?.context("account credentials missing")?;
        let Some(next) = claude_refresh::merged(&current, &grant.refresh_token, &renewed, now_ms)? else { return Ok(Some(current)) };
        match account {
            Some(account) if env.claude_live_in_store => env.store.set(&crate::login::claude_service(config.as_deref()), &account, &next)?,
            _ => write_secret_atomic(&claude::credentials_path(&env.home, config.as_deref()), next.as_bytes())?,
        }
        Ok(Some(next))
    }

    /// Renews a Claude login kept only in Kiln's store: a staged sign-in, or the saved login of
    /// an inactive profile without a runtime folder; the active profile's saved login is not
    /// renewed. The renewed login is saved while the stored refresh token is still the one sent.
    fn renew_saved_claude(&self, id: &str, source: &UsageSource, secret: &str, now_ms: i64) -> Result<Option<String>> {
        let env = &self.inner.env;
        let service = profile_service(Tool::Claude);
        let current = || -> Result<String> {
            if *source == UsageSource::Snapshot && self.active(Tool::Claude).as_deref() == Some(id) { bail!("sign-in expired"); }
            if self.usage_credentials(Tool::Claude, id)?.is_none_or(|(_, now)| &now != source) { bail!("account credentials changed"); }
            env.store.get(&service, id)?.context("account credentials missing")
        };
        let stored = {
            let _op = self.inner.op.lock();
            current()?
        };
        if claude::access_token(&stored).ok() != claude::access_token(secret).ok() || !claude_refresh::expiring(&stored, now_ms) {
            return Ok(Some(stored));
        }
        let grant = claude_refresh::Grant::from_secret(&stored).ok_or(claude_refresh::SignInRequired)?;
        let renewed = (env.claude_renew)(&grant)?;
        let _op = self.inner.op.lock();
        let latest = current()?;
        let Some(next) = claude_refresh::merged(&latest, &grant.refresh_token, &renewed, now_ms)? else { return Ok(Some(latest)) };
        env.store.set(&service, id, &next)?;
        Ok(Some(next))
    }

    fn refresh_profiles(&self, tool: Tool, manual: bool) {
        self.refresh_profiles_with_clock(tool, manual, &now_unix);
    }

    fn refresh_profiles_with_clock(&self, tool: Tool, manual: bool, clock: &dyn Fn() -> i64) {
        use sha2::{Digest, Sha256};
        for profile in self.profiles(tool) {
            if self.connection_summary(tool, &profile.id).is_some() { continue; }
            if self.inner.shutting_down.load(std::sync::atomic::Ordering::Relaxed) { break; }
            let credentials = {
                let _op = self.inner.op.lock();
                if usage_waits_for_apply(tool, self.pending_login(tool, &profile.id)) { continue; }
                self.usage_credentials(tool, &profile.id)
            };
            let (mut secret, source) = match credentials {
                Ok(Some(credentials)) => credentials,
                _ => {
                    self.with_state(|s| {
                        if s.settings.tool(tool).profiles.iter().any(|p| p.profile.id == profile.id) {
                            s.usage_poll.entry((tool, profile.id.clone())).or_default().next_at = clock() + 300;
                        }
                    });
                    self.set_usage(tool, &profile.id, Usage::unavailable("no credentials"));
                    continue;
                }
            };
            // The digest stays in memory; a CLI token refresh makes a previously blocked account eligible.
            // Backoff belongs to the bearer/account, not changing CLI bookkeeping fields.
            let identity = match tool {
                Tool::Claude => claude::access_token(&secret).unwrap_or_default(),
                Tool::Codex => serde_json::from_str::<Value>(&secret).ok().map(|doc| format!("{}\0{}",
                    doc.pointer("/tokens/access_token").and_then(Value::as_str).unwrap_or_default(),
                    doc.pointer("/tokens/account_id").and_then(Value::as_str).unwrap_or_default())).unwrap_or_default(),
                Tool::Antigravity | Tool::Other(_) => String::new(),
            };
            let mut fingerprint = Sha256::digest(identity.as_bytes()).to_vec();
            let now = clock();
            let due = self.with_state(|s| {
                let poll = s.usage_poll.entry((tool, profile.id.clone())).or_default();
                if poll.fingerprint != fingerprint { *poll = UsagePoll { fingerprint: fingerprint.clone(), ..Default::default() }; }
                now >= poll.blocked_until && (manual || now >= poll.next_at)
            });
            if !due { continue; }
            if tool == Tool::Claude && claude_refresh::expiring(&secret, now.saturating_mul(1000)) {
                let postpone = |s: &mut State, next_at: i64, blocked_until: i64| {
                    s.usage_poll.insert((tool, profile.id.clone()), UsagePoll { fingerprint: fingerprint.clone(), next_at, blocked_until });
                };
                match self.renew_claude(&profile.id, &source, &secret, now.saturating_mul(1000)) {
                    Ok(Some(renewed)) => {
                        secret = renewed;
                        fingerprint = Sha256::digest(claude::access_token(&secret).unwrap_or_default().as_bytes()).to_vec();
                    }
                    Ok(None) => {
                        self.with_state(|s| postpone(s, now + 60, 0));
                        continue;
                    }
                    Err(error) => {
                        let rejected = error.downcast_ref::<claude_refresh::SignInRequired>().is_some();
                        self.with_state(|s| {
                            postpone(s, now + 300, if rejected { i64::MAX } else { 0 });
                            if rejected {
                                s.renewal_rejected.insert((tool, profile.id.clone()), fingerprint.clone());
                                s.login_required.insert((tool, profile.id.clone()));
                            }
                        });
                        self.set_usage(tool, &profile.id, Usage::unavailable(error));
                        self.repaint();
                        continue;
                    }
                }
            }
            let result = match tool {
                Tool::Claude => claude::access_token(&secret).and_then(|token| (self.inner.env.probe)(&token)),
                Tool::Codex => (self.inner.env.codex_probe.as_ref().expect("online probe"))(&secret),
                Tool::Antigravity => Err(anyhow!("Antigravity usage is not available")),
                Tool::Other(_) => Err(anyhow!(NO_ACCOUNTS)),
            };
            let _op = self.inner.op.lock();
            // A response belongs to the exact profile credentials it was requested with.
            if usage_waits_for_apply(tool, self.pending_login(tool, &profile.id)) || self.usage_secret(tool, &profile.id).ok().flatten().as_deref() != Some(&secret) { continue; }
            let exists = self.profiles(tool).iter().any(|p| p.id == profile.id);
            if !exists { continue; }
            let (usage, delay) = match result {
                Ok(usage) => (usage, 0),
                Err(error) => {
                    let delay = error.downcast_ref::<crate::usage_http::RetryLater>().map_or(0, |retry| retry.0);
                    (Usage::unavailable(error), delay)
                }
            };
            self.with_state(|s| {
                s.usage_poll.insert((tool, profile.id.clone()), UsagePoll { fingerprint, next_at: now + 300, blocked_until: now + delay });
            });
            self.set_usage(tool, &profile.id, usage);
            self.repaint();
        }
    }

    fn refresh_codex_logs(&self) {
        let (active, since) = self.with_state(|s| (s.settings.codex.active.clone(), s.settings.codex.active_since));
        let Some(active) = active else { return };
        let runtime = self.runtime_dir(Tool::Codex, &active);
        let home = if runtime.is_dir() { &runtime } else { &self.inner.env.codex_home };
        match codex::latest_observed(home, now_unix()) {
            Some(observed) if observed.at_unix >= since => self.set_usage(Tool::Codex, &active, observed.usage),
            _ if self.usage(Tool::Codex, &active).is_none() => self.set_usage(Tool::Codex, &active, Usage::unavailable(kiln_common::i18n::tr("최근 세션 기록 없음"))),
            _ => {},
        }
    }

    /// UI 가 아직 가져가지 않은 이벤트를 꺼낸다.
    pub(crate) fn drain_events(&self) -> Vec<AccountsEvent> {
        self.with_state(|s| std::mem::take(&mut s.events))
    }

    /// 백그라운드에서 `f` 를 돌리고, 끝나면 결과를 알림·오류 칸에 남긴다.
    pub(crate) fn run_async(&self, tool: Tool, busy: &str, f: impl FnOnce(&AccountManager) -> Result<String> + Send + 'static) {
        let already = self.with_state(|s| {
            if s.busy[idx(tool)].is_some() {
                return true;
            }
            s.busy[idx(tool)] = Some(busy.to_string());
            s.error[idx(tool)] = None;
            s.notice[idx(tool)] = None;
            false
        });
        if already {
            return;
        }
        let m = self.clone();
        std::thread::spawn(move || {
            let r = f(&m);
            m.with_state(|s| {
                s.busy[idx(tool)] = None;
                match r {
                    Ok(msg) if !msg.is_empty() => s.notice[idx(tool)] = Some(msg),
                    Ok(_) => {}
                    Err(e) => s.error[idx(tool)] = Some(format!("{e:#}")),
                }
            });
            m.repaint();
        });
    }
}

fn new_id(tool: Tool) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{}-{:x}{:02x}", tool.key(), nanos & 0xffff_ffff_ffff, SEQ.fetch_add(1, Ordering::Relaxed) & 0xff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_gateway_settings_select_matching_connection_without_duplicate() {
        let root = tempfile::tempdir().unwrap();
        let (env, _) = Env::sandbox(root.path(), false);
        let manager = AccountManager::with_env(env.clone());
        let source = env.home.join(".claude/settings.json");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        let native = |host: &str, key: &str| {
            std::fs::write(&source, serde_json::to_vec(&serde_json::json!({
                "env": {"ANTHROPIC_BASE_URL": host, "ANTHROPIC_AUTH_TOKEN": key}
            })).unwrap()).unwrap();
        };
        native("https://first.example", "fixture-key-a");
        manager.reconcile_native_connection(Tool::Claude).unwrap();
        let first = manager.active(Tool::Claude).unwrap();
        native("https://second.example", "fixture-key-b");
        manager.reconcile_native_connection(Tool::Claude).unwrap();
        let second = manager.active(Tool::Claude).unwrap();
        assert_ne!(first, second);
        manager.switch_to(Tool::Claude, &first).unwrap();
        manager.reconcile_native_connection(Tool::Claude).unwrap();
        assert_eq!(manager.active(Tool::Claude).as_deref(), Some(first.as_str()));
        native("https://first.example/", "fixture-key-a");
        manager.reconcile_native_connection(Tool::Claude).unwrap();
        assert_eq!(manager.profiles(Tool::Claude).len(), 2);
        assert!(!std::fs::read_to_string(env.settings_path).unwrap().contains("fixture-key"));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn external_antigravity_login_imports_verified_identity() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), false);
        env.antigravity_identity = Arc::new(|secret| Ok(format!("{}@example.test", antigravity::access_token(secret)?)));
        let manager = AccountManager::with_env(env);
        for name in ["first", "second", "first"] {
            store.set(antigravity::SERVICE, antigravity::ACCOUNT, &serde_json::json!({"token":{"access_token":name,"refresh_token":"fixture"}}).to_string()).unwrap();
            manager.reconcile_live_login(Tool::Antigravity).unwrap();
            let profile = manager.profiles(Tool::Antigravity).into_iter().find(|p| Some(&p.id) == manager.active(Tool::Antigravity).as_ref()).unwrap();
            assert_eq!(profile.email.unwrap(), format!("{name}@example.test"));
        }
        assert_eq!(manager.profiles(Tool::Antigravity).len(), 2);
    }

    #[test]
    fn external_claude_login_reuses_existing_profile_and_imports_new_identity() {
        let root = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(root.path(), true);
        let mgr = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "first@example.test", "first");
        mgr.reconcile_live_login(Tool::Claude).unwrap();
        let first = mgr.active(Tool::Claude).unwrap();
        login_claude(&env, &store, "second@example.test", "second");
        mgr.reconcile_live_login(Tool::Claude).unwrap();
        assert_ne!(mgr.active(Tool::Claude).as_deref(), Some(first.as_str()));
        login_claude(&env, &store, "first@example.test", "first-relogin");
        mgr.reconcile_live_login(Tool::Claude).unwrap();
        assert_eq!(mgr.active(Tool::Claude).as_deref(), Some(first.as_str()));
        assert_eq!(mgr.profiles(Tool::Claude).len(), 2);
    }

    #[test]
    fn gateway_connection_pins_credentials_without_persisting_them_in_launch_environment() {
        let root = tempfile::tempdir().unwrap();
        let (env, _) = Env::sandbox(root.path(), false);
        let manager = AccountManager::with_env(env.clone());
        let connection = |key: &str| Connection {
            preset: Preset::Gateway, base_url: "https://gateway.example/v1".into(),
            key: key.into(), ..Default::default()
        };
        let first = manager.save_connection(Tool::Codex, None, "Work", connection("fixture-key-one")).unwrap();
        let second = manager.save_connection(Tool::Codex, None, "Test", connection("fixture-key-two")).unwrap();
        manager.switch_to(Tool::Codex, &first.id).unwrap();
        let pinned = manager.launch_environment(Tool::Codex).unwrap();
        assert!(!serde_json::to_string(&pinned).unwrap().contains("fixture-key"));
        assert!(!std::fs::read_to_string(&env.settings_path).unwrap().contains("fixture-key"));
        assert!(!env.codex_home.join("auth.json").exists());
        assert!(manager.next_with_headroom(Tool::Codex).is_none());
        manager.switch_to(Tool::Codex, &second.id).unwrap();
        let reopened = AccountManager::with_env(env);
        assert_eq!(reopened.connection_launch(Tool::Codex, &pinned).unwrap().unwrap().env["KILN_CODEX_API_KEY"], "fixture-key-one");
        reopened.save_connection(Tool::Codex, Some(&first.id), "Work", connection("fixture-key-renewed")).unwrap();
        assert_eq!(reopened.connection_launch(Tool::Codex, &pinned).unwrap().unwrap().env["KILN_CODEX_API_KEY"], "fixture-key-renewed");
        reopened.remove(Tool::Codex, &first.id).unwrap();
        assert!(reopened.connection_launch(Tool::Codex, &pinned).is_err());
    }

    #[test]
    #[ignore = "requires explicit owner authorization and real Keychain opt-in"]
    fn live_saved_account_usage_without_persisting_settings() {
        let tool = match std::env::var("KILN_VERIFY_TOOL").as_deref() {
            Ok("claude") => Tool::Claude,
            Ok("codex") => Tool::Codex,
            _ => panic!("explicit tool required"),
        };
        let index: usize = std::env::var("KILN_VERIFY_PROFILE_INDEX").expect("explicit profile ordinal").parse().unwrap();
        let manager = AccountManager::with_env(Env::real());
        let profile = manager.profiles(tool).into_iter().nth(index).expect("saved profile");
        let usage = if tool == Tool::Codex {
            let history = manager.with_codex_home(&profile, |home, email| (manager.inner.env.codex_history)(home, email)).expect("live Codex usage history");
            assert!(history.daily.iter().all(|(date, _)| date.len() == 10));
            eprintln!("history: {} days, lifetime tokens {:?}, peak daily tokens {:?}", history.daily.len(), history.lifetime_tokens, history.peak_daily_tokens);
            let usage = manager.probe_codex_profile(&profile, true).expect("live Codex quota request");
            eprintln!("credits: {:?}\nreset credits: {:?}", usage.credits, usage.resets);
            usage
        } else {
            let secret = manager.usage_secret(tool, &profile.id).unwrap().expect("profile credentials");
            let token = claude::access_token(&secret).expect("subscription authentication");
            let usage = (manager.inner.env.probe)(&token).expect("live Claude quota request");
            eprintln!("extra usage: {:?}", usage.extra);
            usage
        };
        assert!(!usage.is_unavailable());
        assert!(usage.five_hour.is_some() || usage.seven_day.is_some());
    }

    #[test]
    #[ignore = "requires explicit owner authorization and real Keychain opt-in"]
    fn live_claude_login_renewal_without_persisting_settings() {
        let index: usize = std::env::var("KILN_VERIFY_PROFILE_INDEX").expect("explicit profile ordinal").parse().unwrap();
        let manager = AccountManager::with_env(Env::real());
        let profile = manager.profiles(Tool::Claude).into_iter().nth(index).expect("saved profile");
        let (secret, source) = manager.usage_credentials(Tool::Claude, &profile.id).unwrap().expect("profile credentials");
        let now_ms = now_unix() * 1000;
        let secret = if claude_refresh::expiring(&secret, now_ms) {
            manager.renew_claude(&profile.id, &source, &secret, now_ms).expect("login renewal").expect("CLI refresh lock free")
        } else { secret };
        assert!(!claude_refresh::expiring(&secret, now_ms));
        let usage = (manager.inner.env.probe)(&claude::access_token(&secret).unwrap()).expect("live Claude quota request");
        assert!(!usage.is_unavailable());
        assert!(usage.five_hour.is_some() || usage.seven_day.is_some());
    }

    #[test]
    fn a_reset_credit_is_redeemed_in_the_profile_home_and_usage_is_read_again_in_detail() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let root = tempfile::tempdir().unwrap();
        let (mut env, _) = Env::sandbox(root.path(), false);
        std::fs::create_dir_all(&env.codex_home).unwrap();
        std::fs::write(env.codex_home.join("auth.json"), codex::tests::fake_auth("fixture@example.test", "fixture")).unwrap();
        let detailed = Arc::new(AtomicUsize::new(0));
        let seen = detailed.clone();
        env.codex_native_probe = Some(Arc::new(move |_, _, details| {
            if details { seen.fetch_add(1, Ordering::SeqCst); }
            Ok(Usage { five_hour: Some((0.0, None)), status: "allowed".into(), resets: Some(crate::ResetCredits { available: 0, next_expiry: None }), ..Default::default() })
        }));
        let homes = Arc::new(Mutex::new(Vec::new()));
        let used = homes.clone();
        env.codex_reset = Arc::new(move |home, email| { used.lock().push((home.to_path_buf(), email.to_owned())); Ok(crate::ResetOutcome::Reset) });
        let manager = AccountManager::with_env(env);
        let profile = manager.save_current(Tool::Codex, "Fixture").unwrap();
        let runtime = manager.runtime_dir(Tool::Codex, &profile.id);
        std::fs::create_dir_all(&runtime).unwrap();
        assert_eq!(manager.redeem_reset_credit(&profile.id).unwrap(), crate::ResetOutcome::Reset);
        assert_eq!(*homes.lock(), vec![(runtime, "fixture@example.test".to_owned())]);
        while manager.is_refreshing(Tool::Codex) { std::thread::sleep(std::time::Duration::from_millis(5)); }
        assert_eq!(detailed.load(Ordering::SeqCst), 1, "usage is read again with reset-credit details");
        assert_eq!(manager.usage(Tool::Codex, &profile.id).unwrap().resets.unwrap().available, 0);
        assert!(manager.redeem_reset_credit("codex-missing").is_err());
    }

    #[test]
    fn usage_history_is_read_in_the_background_for_one_account() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, _) = Env::sandbox(root.path(), false);
        std::fs::create_dir_all(&env.codex_home).unwrap();
        std::fs::write(env.codex_home.join("auth.json"), codex::tests::fake_auth("fixture@example.test", "fixture")).unwrap();
        let history = crate::UsageHistory { lifetime_tokens: Some(10), daily: vec![("2026-10-20".into(), 10)], ..Default::default() };
        let answer = history.clone();
        env.codex_history = Arc::new(move |_, email| { assert_eq!(email, "fixture@example.test"); Ok(answer.clone()) });
        let manager = AccountManager::with_env(env);
        let profile = manager.save_current(Tool::Codex, "Fixture").unwrap();
        assert_eq!(manager.usage_history(&profile.id), None);
        manager.load_usage_history(&profile.id);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while matches!(manager.usage_history(&profile.id), None | Some(HistoryState::Loading)) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(manager.usage_history(&profile.id), Some(HistoryState::Ready(history)));
    }

    #[test]
    fn active_codex_uses_matching_live_credentials_when_runtime_auth_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, _) = Env::sandbox(root.path(), false);
        std::fs::create_dir_all(&env.codex_home).unwrap();
        std::fs::write(env.codex_home.join("auth.json"), codex::tests::fake_auth("fixture@example.test", "fixture")).unwrap();
        let live = env.codex_home.clone();
        env.codex_native_probe = Some(Arc::new(move |home, email, _| {
            assert_eq!(email, "fixture@example.test");
            if home != live { anyhow::bail!("authentication required"); }
            Ok(Usage { five_hour: Some((0.42, None)), status: "allowed".into(), ..Default::default() })
        }));
        let manager = AccountManager::with_env(env);
        let profile = manager.save_current(Tool::Codex, "Fixture").unwrap();
        std::fs::create_dir_all(manager.runtime_dir(Tool::Codex, &profile.id)).unwrap();
        manager.refresh_usage_blocking(Tool::Codex);
        assert_eq!(manager.usage(Tool::Codex, &profile.id).unwrap().five_hour.unwrap().0, 0.42);
        manager.with_state(|s| s.settings.codex.active = None);
        assert_eq!(manager.probe_codex_profile(&profile, false).unwrap_err().to_string(), "authentication required");
    }

    #[test]
    fn claude_credentials_prefer_the_current_user_keychain_item() {
        let root = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(root.path(), true);
        store.set(claude::CLAUDE_SERVICE, "another-user", r#"{"mcpOAuth":{}}"#).unwrap();
        store.set(claude::CLAUDE_SERVICE, &env.username, &claude_cred("current-token")).unwrap();
        let (secret, account) = env.claude_secret(None).unwrap().unwrap();
        assert_eq!(secret, claude_cred("current-token"));
        assert_eq!(account.as_deref(), Some(env.username.as_str()));
    }

    #[test]
    fn native_codex_usage_does_not_parse_cli_owned_encrypted_credentials() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, _) = Env::sandbox(root.path(), false);
        std::fs::create_dir_all(&env.codex_home).unwrap();
        std::fs::write(env.codex_home.join("auth.json"), codex::tests::fake_auth("fixture@example.test", "fixture")).unwrap();
        env.codex_native_probe = Some(Arc::new(|home, email, _| {
            assert_eq!(email, "fixture@example.test");
            assert_eq!(std::fs::read_to_string(home.join("auth.json")).unwrap(), "encrypted-fixture");
            Ok(Usage { five_hour: Some((0.42, None)), status: "allowed".into(), ..Default::default() })
        }));
        let manager = AccountManager::with_env(env);
        let profile = manager.save_current(Tool::Codex, "Fixture").unwrap();
        let runtime = manager.runtime_dir(Tool::Codex, &profile.id);
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::write(runtime.join("auth.json"), "encrypted-fixture").unwrap();
        manager.refresh_usage_blocking(Tool::Codex);
        assert_eq!(manager.usage(Tool::Codex, &profile.id).unwrap().five_hour.unwrap().0, 0.42);
    }

    #[test]
    fn settings_open_fetches_once_and_reopening_fetches_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        env.probe = Arc::new(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(Usage { five_hour: Some((0.3, None)), status: "allowed".into(), ..Default::default() })
        });
        login_claude(&env, &store, "fixture@example.test", "fixture");
        let manager = AccountManager::with_env(env);
        manager.save_current(Tool::Claude, "Fixture").unwrap();
        for expected in [1, 2] {
            manager.settings_visibility(true);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while manager.is_refreshing(Tool::Claude) {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            manager.settings_visibility(true);
            assert_eq!(calls.load(Ordering::SeqCst), expected);
            manager.settings_visibility(false);
        }
    }

    #[test]
    fn two_claude_accounts_use_fresh_keychain_tokens_and_cli_config_metadata() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        env.probe = Arc::new(|token| Ok(Usage { five_hour: Some((match token { "at-a-fresh" => 0.2, "at-b-fresh" => 0.7, _ => panic!("stale or wrong-account token selected") }, None)), status: "allowed".into(), ..Default::default() }));
        let m = AccountManager::with_env(env.clone());
        let mut saved = Vec::new();
        for (email, marker) in [("a@example.test", "a"), ("b@example.test", "b")] {
            login_claude(&env, &store, email, marker);
            let p = m.save_current(Tool::Claude, marker).unwrap();
            m.launch_environment(Tool::Claude).unwrap();
            let dir = m.runtime_dir(Tool::Claude, &p.id);
            write_secret_atomic(&dir.join(".credentials.json"), claude_cred("stale-file").as_bytes()).unwrap();
            store.set(&crate::login::claude_service(Some(&dir)), &env.username, &claude_cred(&format!("{marker}-fresh"))).unwrap();
            claude::write_oauth_account(&dir.join(".config.json"), Some(&serde_json::json!({"emailAddress":email}))).unwrap();
            // The newer CLI config is authoritative even when an old file remains.
            claude::write_oauth_account(&dir.join(".claude.json"), Some(&serde_json::json!({"emailAddress":"stale@example.test"}))).unwrap();
            saved.push(p);
        }
        m.refresh_usage_blocking(Tool::Claude);
        assert_eq!(m.usage(Tool::Claude, &saved[0].id).unwrap().five_hour.unwrap().0, 0.2);
        assert_eq!(m.usage(Tool::Claude, &saved[1].id).unwrap().five_hour.unwrap().0, 0.7);
        m.check_profile_credentials();
        assert!(saved.iter().all(|p| !m.login_required(Tool::Claude, &p.id)));
    }

    #[test]
    fn codex_optional_identity_and_legacy_keyring_do_not_report_logout() {
        let root = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(root.path(), false);
        let m = AccountManager::with_env(env.clone());
        login_codex(&env, "work@example.test", "old");
        let p = m.save_current(Tool::Codex, "Work").unwrap();
        m.launch_environment(Tool::Codex).unwrap();
        let dir = m.runtime_dir(Tool::Codex, &p.id);
        let cases = [serde_json::json!({"tokens":{"access_token":"fixture", "id_token":"no-email"}}), serde_json::json!({"agent_identity":{"agent_runtime_id":"fixture","agent_private_key":"fixture","email":null}}), serde_json::json!({"auth_mode":"future","new_credential":"fixture"})];
        for doc in cases {
            write_secret_atomic(&dir.join("auth.json"), serde_json::to_string(&doc).unwrap().as_bytes()).unwrap();
            m.check_profile_credentials();
            assert!(!m.login_required(Tool::Codex, &p.id));
            assert!(m.usage_secret(Tool::Codex, &p.id).is_err(), "unknown identity must never attribute quota to the saved account");
        }
        std::fs::remove_file(dir.join("auth.json")).unwrap();
        std::fs::write(dir.join("config.toml"), "cli_auth_credentials_store = 'keyring'\n").unwrap();
        if cfg!(windows) {
            // The CLI keeps keyring secrets in its encrypted store by default on Windows.
            m.check_profile_credentials();
            assert!(!m.login_required(Tool::Codex, &p.id));
            assert!(m.usage_secret(Tool::Codex, &p.id).is_err());
            std::fs::write(dir.join("config.toml"), "cli_auth_credentials_store = 'keyring'\n[features]\nsecret_auth_storage = false\n").unwrap();
        }
        store.set("Codex Auth", &codex::keyring_account(&dir), &fake_auth("work@example.test", "fresh")).unwrap();
        m.check_profile_credentials();
        assert!(!m.login_required(Tool::Codex, &p.id));
        assert!(m.usage_secret(Tool::Codex, &p.id).unwrap().is_some());
        assert!(m.launch_environment(Tool::Codex).unwrap().iter().any(|(key,value)|key=="KILN_CODEX_AUTH_STORE" && value=="keyring"));
        assert!(!dir.join("auth.json").exists(), "launch must not duplicate a Keyring refresh token into a file");
        store.delete("Codex Auth", &codex::keyring_account(&dir)).unwrap();
        m.check_profile_credentials();
        assert!(m.login_required(Tool::Codex, &p.id));
    }

    #[test]
    fn usage_never_attributes_external_or_runtime_login_to_another_profile() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        for tool in Tool::ACCOUNTS {
            for runtime_changed in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let (mut env, store) = Env::sandbox(dir.path(), true);
                let calls = Arc::new(AtomicUsize::new(0));
                let count = calls.clone();
                env.probe = Arc::new(move |token| {
                    count.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(token, "at-a");
                    Ok(Usage {five_hour:Some((0.25,None)),status:"allowed".into(),..Default::default()})
                });
                let count = calls.clone();
                env.codex_probe = Some(Arc::new(move |auth| {
                    count.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(serde_json::from_str::<Value>(auth).unwrap()["tokens"]["account_id"], "a");
                    Ok(Usage {five_hour:Some((0.25,None)),status:"allowed".into(),..Default::default()})
                }));
                let login = |email, marker| match tool {
                    Tool::Claude => login_claude(&env, &store, email, marker),
                    Tool::Codex => login_codex(&env, email, marker),
                    Tool::Antigravity | Tool::Other(_) => unreachable!(),
                };
                login("a@example.test", "a");
                let manager = AccountManager::with_env(env.clone());
                let profile = manager.save_current(tool, "A").unwrap();
                if runtime_changed {
                    manager.launch_environment(tool).unwrap();
                    let other = match tool {
                        Tool::Claude => claude_cred("b"),
                        Tool::Codex => fake_auth("b@example.test", "b"),
                        Tool::Antigravity | Tool::Other(_) => unreachable!(),
                    };
                    manager.restore_runtime(tool, &profile.id, Some(&other), Some(&serde_json::json!({"emailAddress":"b@example.test"}))).unwrap();
                } else { login("b@example.test", "b"); }
                manager.refresh_usage_blocking(tool);
                assert_eq!(manager.active(tool).as_deref(), Some(profile.id.as_str()));
                assert_eq!(calls.load(Ordering::Relaxed), if runtime_changed { 0 } else { 1 });
                if runtime_changed { assert!(manager.usage(tool, &profile.id).unwrap().is_unavailable()); }
                else { assert_eq!(manager.usage(tool, &profile.id).unwrap().five_hour.unwrap().0, 0.25); }
            }
        }
    }

    #[test]
    fn slower_previous_batch_does_not_delay_a_later_account_until_next_batch() {
        use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(dir.path(), true);
        let time = Arc::new(AtomicI64::new(1_000));
        let first = Arc::new(AtomicUsize::new(0));
        let later = Arc::new(AtomicUsize::new(0));
        let (probe_time, probe_first, probe_later) = (time.clone(), first.clone(), later.clone());
        env.probe = Arc::new(move |token| {
            if token == "at-a" {
                let call = probe_first.fetch_add(1, Ordering::Relaxed);
                probe_time.fetch_add(if call == 0 { 15 } else { 1 }, Ordering::Relaxed);
            } else { probe_later.fetch_add(1, Ordering::Relaxed); }
            Ok(Usage { five_hour: Some((0.2, None)), status: "allowed".into(), ..Default::default() })
        });
        let manager = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "a@example.test", "a");
        manager.save_current(Tool::Claude, "a").unwrap();
        login_claude(&env, &store, "b@example.test", "b");
        let b = manager.save_current(Tool::Claude, "b").unwrap();
        let clock = || time.load(Ordering::Relaxed);
        manager.refresh_profiles_with_clock(Tool::Claude, false, &clock);
        time.store(1_300, Ordering::Relaxed);
        manager.refresh_profiles_with_clock(Tool::Claude, false, &clock);
        assert_eq!(clock(), 1_301);
        assert_eq!(later.load(Ordering::Relaxed), 1);
        assert!(!manager.usage_due(Tool::Claude, 1_314));
        assert!(manager.usage_due(Tool::Claude, 1_315), "wake at the later account's deadline, not the next 1,600 batch");
        time.store(1_315, Ordering::Relaxed);
        manager.refresh_profiles_with_clock(Tool::Claude, false, &clock);
        assert_eq!(first.load(Ordering::Relaxed), 2);
        assert_eq!(later.load(Ordering::Relaxed), 2);
        assert!(!manager.usage_due(Tool::Claude, 1_599));
        manager.with_state(|s| s.usage_poll.get_mut(&(Tool::Claude, b.id.clone())).unwrap().blocked_until = 2_000);
        let a = manager.profiles(Tool::Claude)[0].id.clone();
        manager.with_state(|s| s.settings.claude.profiles[0].pending_login = true);
        assert!(manager.usage_due(Tool::Claude, 1_900), "a staged Claude login keeps its own schedule");
        manager.with_state(|s| s.usage_poll.get_mut(&(Tool::Claude, a.clone())).unwrap().blocked_until = 2_000);
        assert!(!manager.usage_due(Tool::Claude, 1_900), "provider delays do not cause busy polling");
        manager.with_state(|s| {
            s.settings.claude.profiles[0].pending_login = false;
            s.usage_poll.get_mut(&(Tool::Claude, a)).unwrap().blocked_until = 0;
        });
        manager.refresh_profiles_with_clock(Tool::Claude, true, &clock);
        store.delete(&profile_service(Tool::Claude), &b.id).unwrap();
        manager.with_state(|s| s.usage_poll.get_mut(&(Tool::Claude, b.id.clone())).unwrap().blocked_until = 0);
        time.store(2_000, Ordering::Relaxed);
        // Remove the active global credentials too; no CLI/network request should spin.
        store.delete(claude::CLAUDE_SERVICE, "claude-code-user").unwrap();
        manager.refresh_profiles_with_clock(Tool::Claude, false, &clock);
        assert!(!manager.usage_due(Tool::Claude, 2_001));
    }

    #[test]
    fn background_usage_updates_all_accounts_without_settings_and_stops_on_exit() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(dir.path(), true);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        env.probe = Arc::new(move |token| {
            count.fetch_add(1, Ordering::Relaxed);
            Ok(Usage { five_hour: Some((if token == "at-a" {0.2} else {0.8}, None)), status:"allowed".into(), ..Default::default() })
        });
        let count = calls.clone();
        env.codex_probe = Some(Arc::new(move |auth| {
            count.fetch_add(1, Ordering::Relaxed);
            let value: Value = serde_json::from_str(auth).unwrap();
            Ok(Usage { five_hour: Some((if value["tokens"]["account_id"] == "c" {0.3} else {0.9}, None)), status:"allowed".into(), ..Default::default() })
        }));
        let manager = AccountManager::with_env(env.clone());
        let mut profiles = Vec::new();
        for marker in ["a", "b"] {
            login_claude(&env, &store, &format!("{marker}@example.test"), marker);
            profiles.push(manager.save_current(Tool::Claude, marker).unwrap());
        }
        for marker in ["c", "d"] {
            login_codex(&env, &format!("{marker}@example.test"), marker);
            profiles.push(manager.save_current(Tool::Codex, marker).unwrap());
        }
        let interval = std::time::Duration::from_millis(10);
        manager.start_usage_updates_with_interval(interval);
        manager.start_usage_updates_with_interval(interval); // Idempotent, including the background lifecycle.
        let wait_for = |wanted| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while calls.load(Ordering::Relaxed) < wanted || Tool::NATIVE.iter().any(|&tool| manager.is_refreshing(tool)) {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(interval);
            }
        };
        wait_for(4);
        for (profile, expected) in profiles.iter().zip([0.2,0.8,0.3,0.9]) {
            assert_eq!(manager.usage(profile.tool, &profile.id).unwrap().five_hour.unwrap().0, expected);
            assert!(manager.usage_fetched_at(profile.tool, &profile.id).is_some());
        }
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        manager.with_state(|state| for poll in state.usage_poll.values_mut() { poll.next_at = 0; });
        wait_for(8); // A later background cycle, with no settings UI or manual refresh.
        manager.shutdown_logins();
        wait_for(8);
        let stopped = calls.load(Ordering::Relaxed);
        std::thread::sleep(interval * 3);
        assert_eq!(calls.load(Ordering::Relaxed), stopped);
        let reloaded = AccountManager::with_env(env);
        assert!(reloaded.usage_fetched_at(Tool::Claude, &profiles[0].id).is_some());
    }

    #[test]
    fn refresh_backoff_is_per_account_and_retains_last_good_values_on_repeated_failures() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(dir.path(), true);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        env.probe = Arc::new(move |_| {
            if count.fetch_add(1, Ordering::Relaxed) == 0 { Ok(Usage { five_hour:Some((0.4,None)), status:"allowed".into(), ..Default::default() }) }
            else { Err(crate::usage_http::RetryLater(900).into()) }
        });
        let manager = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "a@example.test", "a");
        let profile = manager.save_current(Tool::Claude, "a").unwrap();
        manager.refresh_usage_blocking(Tool::Claude);
        let fetched = manager.usage_fetched_at(Tool::Claude, &profile.id);
        manager.refresh_usage_blocking(Tool::Claude);
        manager.refresh_usage_blocking(Tool::Claude);
        assert_eq!(calls.load(Ordering::Relaxed), 2, "manual refresh also honors Retry-After");
        manager.with_state(|state| state.usage_poll.values_mut().for_each(|poll| poll.blocked_until = 0));
        manager.refresh_usage_blocking(Tool::Claude);
        assert_eq!(manager.usage(Tool::Claude, &profile.id).unwrap().five_hour.unwrap().0, 0.4);
        assert_eq!(manager.usage_fetched_at(Tool::Claude, &profile.id), fetched);
        login_claude(&env, &store, "a@example.test", "new-token");
        manager.refresh_usage_blocking(Tool::Claude);
        assert_eq!(calls.load(Ordering::Relaxed), 4, "new CLI credentials clear the old credential backoff");
    }

    #[test]
    fn deleted_profile_cannot_be_resurrected_by_a_slow_usage_response() {
        let dir = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(dir.path(), true);
        let (started, begin) = std::sync::mpsc::channel();
        let (finish, done) = std::sync::mpsc::channel();
        let done = Mutex::new(done);
        env.probe = Arc::new(move |token| {
            if token == "at-a" { started.send(()).unwrap(); done.lock().recv().unwrap(); }
            Ok(Usage {five_hour:Some((0.4,None)),status:"allowed".into(),..Default::default()})
        });
        let manager = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "a@example.test", "a");
        let profile = manager.save_current(Tool::Claude, "a").unwrap();
        login_claude(&env, &store, "b@example.test", "b");
        manager.save_current(Tool::Claude, "b").unwrap();
        manager.refresh_usage(Tool::Claude);
        begin.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        manager.remove(Tool::Claude, &profile.id).unwrap();
        finish.send(()).unwrap();
        while manager.is_refreshing(Tool::Claude) { std::thread::sleep(std::time::Duration::from_millis(5)); }
        assert!(manager.usage(Tool::Claude, &profile.id).is_none());
    }
    use crate::codex::tests::fake_auth;
    use crate::store::CredentialStore;

    fn claude_cred(marker: &str) -> String {
        serde_json::json!({"claudeAiOauth": {"accessToken": format!("at-{marker}"), "refreshToken": format!("rt-{marker}"), "expiresAt": 4_102_444_800_000i64}}).to_string()
    }

    fn expired_claude_cred(marker: &str) -> String {
        serde_json::json!({"claudeAiOauth": {"accessToken": format!("at-{marker}"), "refreshToken": format!("rt-{marker}"), "expiresAt": 1,
            "scopes": ["user:inference", "user:profile"], "subscriptionType": "max"}, "mcpOAuth": {"kept": true}}).to_string()
    }

    fn renewal(marker: &str) -> crate::claude_refresh::Renewed {
        crate::claude_refresh::Renewed { access_token: format!("at-{marker}"), refresh_token: Some(format!("rt-{marker}")), expires_in: 28_800, scope: None, refresh_token_expires_in: None }
    }

    /// Two saved Claude accounts with runtime folders; `b` is idle and holds `b_secret`.
    fn idle_claude_account(env: &Env, store: &crate::MemoryStore, m: &AccountManager, b_secret: &str) -> (Profile, Profile, PathBuf) {
        login_claude(env, store, "b@example.test", "b-old");
        let b = m.save_current(Tool::Claude, "b").unwrap();
        m.launch_environment(Tool::Claude).unwrap();
        let dir = m.runtime_dir(Tool::Claude, &b.id);
        claude::write_oauth_account(&dir.join(".claude.json"), Some(&serde_json::json!({"emailAddress": "b@example.test"}))).unwrap();
        login_claude(env, store, "a@example.test", "a");
        let a = m.save_current(Tool::Claude, "a").unwrap();
        store.set(&crate::login::claude_service(Some(&dir)), &env.username, b_secret).unwrap();
        assert_eq!(m.active(Tool::Claude).as_deref(), Some(a.id.as_str()));
        (a, b, dir)
    }

    fn usage_from(token: &'static str, value: f32) -> UsageProbe {
        Arc::new(move |seen: &str| {
            if seen == token { Ok(Usage { five_hour: Some((value, None)), status: "allowed".into(), ..Default::default() }) }
            else if seen == "at-a" { Ok(Usage { five_hour: Some((0.1, None)), status: "allowed".into(), ..Default::default() }) }
            else { panic!("usage requested with {seen}") }
        })
    }

    #[test]
    fn an_idle_account_login_is_renewed_under_the_cli_locks_before_its_usage_is_read() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        env.probe = usage_from("at-b-renewed", 0.4);
        let grants = Arc::new(AtomicUsize::new(0));
        let seen = grants.clone();
        let runtime = root.path().join("config/agent-accounts/claude");
        env.claude_renew = Arc::new(move |grant| {
            seen.fetch_add(1, Ordering::SeqCst);
            assert_eq!(grant.refresh_token, "rt-b-old");
            assert_eq!(grant.scope.as_deref(), Some("user:inference user:profile"));
            let locked = std::fs::read_dir(&runtime).unwrap().flatten().any(|entry| entry.path().join(".oauth_refresh.lock").is_dir());
            assert!(locked, "the grant is sent while the CLI lock is held");
            Ok(renewal("b-renewed"))
        });
        let m = AccountManager::with_env(env.clone());
        let (_, b, dir) = idle_claude_account(&env, &store, &m, &expired_claude_cred("b-old"));
        m.refresh_usage_blocking(Tool::Claude);
        assert_eq!(m.usage(Tool::Claude, &b.id).unwrap().five_hour.unwrap().0, 0.4);
        assert_eq!(grants.load(Ordering::SeqCst), 1);
        let stored: Value = serde_json::from_str(&store.get(&crate::login::claude_service(Some(&dir)), &env.username).unwrap().unwrap()).unwrap();
        assert_eq!(stored["claudeAiOauth"]["accessToken"], "at-b-renewed");
        assert_eq!(stored["claudeAiOauth"]["refreshToken"], "rt-b-renewed");
        assert!(stored["claudeAiOauth"]["expiresAt"].as_i64().unwrap() > now_unix() * 1000);
        assert_eq!(stored["claudeAiOauth"]["subscriptionType"], "max");
        assert_eq!(stored["mcpOAuth"]["kept"], true);
        assert!(!dir.join(".oauth_refresh.lock").exists(), "the locks are released");
        m.refresh_usage_blocking(Tool::Claude);
        assert_eq!(grants.load(Ordering::SeqCst), 1, "a fresh login is not renewed again");
    }

    #[test]
    fn a_login_renewed_elsewhere_is_used_without_another_grant() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        env.claude_renew = Arc::new(|_| panic!("the other process already renewed this login"));
        let m = AccountManager::with_env(env.clone());
        let (_, b, dir) = idle_claude_account(&env, &store, &m, &claude_cred("b-fresh"));
        let source = UsageSource::Runtime(dir);
        assert_eq!(m.renew_claude(&b.id, &source, &expired_claude_cred("b-old"), now_unix() * 1000).unwrap(), Some(claude_cred("b-fresh")));
    }

    #[test]
    fn a_rejected_refresh_token_asks_to_sign_in_and_stops_usage_requests() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        env.probe = usage_from("at-b-new-login", 0.3);
        let grants = Arc::new(AtomicUsize::new(0));
        let seen = grants.clone();
        env.claude_renew = Arc::new(move |_| { seen.fetch_add(1, Ordering::SeqCst); Err(crate::claude_refresh::SignInRequired.into()) });
        let m = AccountManager::with_env(env.clone());
        let (_, b, dir) = idle_claude_account(&env, &store, &m, &expired_claude_cred("b-old"));
        m.refresh_usage_blocking(Tool::Claude);
        assert!(m.usage(Tool::Claude, &b.id).unwrap().status.contains("sign-in required"));
        m.check_profile_credentials();
        assert!(m.login_required(Tool::Claude, &b.id), "the rejected login still asks for sign-in after a presence check");
        m.refresh_usage_blocking(Tool::Claude);
        assert_eq!(grants.load(Ordering::SeqCst), 1, "a rejected login is not renewed again");
        store.set(&crate::login::claude_service(Some(&dir)), &env.username, &claude_cred("b-new-login")).unwrap();
        m.check_profile_credentials();
        assert!(!m.login_required(Tool::Claude, &b.id));
        m.refresh_usage_blocking(Tool::Claude);
        assert_eq!(m.usage(Tool::Claude, &b.id).unwrap().five_hour.unwrap().0, 0.3);
    }

    #[test]
    fn the_live_login_stands_in_for_an_expired_runtime_login_of_the_active_account() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        env.probe = usage_from("at-a-live", 0.6);
        env.claude_renew = Arc::new(|_| panic!("neither login is renewed by Kiln"));
        let m = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "a@example.test", "a-old");
        let a = m.save_current(Tool::Claude, "a").unwrap();
        m.launch_environment(Tool::Claude).unwrap();
        let dir = m.runtime_dir(Tool::Claude, &a.id);
        claude::write_oauth_account(&dir.join(".claude.json"), Some(&serde_json::json!({"emailAddress": "a@example.test"}))).unwrap();
        store.set(&crate::login::claude_service(Some(&dir)), &env.username, &expired_claude_cred("a-runtime")).unwrap();
        store.set(claude::CLAUDE_SERVICE, &env.username, &claude_cred("a-live")).unwrap();
        assert_eq!(m.active(Tool::Claude).as_deref(), Some(a.id.as_str()));
        m.refresh_usage_blocking(Tool::Claude);
        assert_eq!(m.usage(Tool::Claude, &a.id).unwrap().five_hour.unwrap().0, 0.6, "usage is read with the live login");
        m.check_profile_credentials();
        assert!(!m.login_required(Tool::Claude, &a.id));
        store.set(claude::CLAUDE_SERVICE, &env.username, &expired_claude_cred("a-live")).unwrap();
        env.claude_renew = Arc::new(|_| Err(crate::claude_refresh::SignInRequired.into()));
        let m = AccountManager::with_env(env.clone());
        m.refresh_usage_blocking(Tool::Claude);
        m.check_profile_credentials();
        assert!(m.login_required(Tool::Claude, &a.id), "with no usable login the account still asks to sign in");
    }

    #[test]
    fn a_runtime_login_that_is_still_valid_is_used_before_the_live_login() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        env.probe = usage_from("at-a-runtime", 0.2);
        let m = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "a@example.test", "a-old");
        let a = m.save_current(Tool::Claude, "a").unwrap();
        m.launch_environment(Tool::Claude).unwrap();
        let dir = m.runtime_dir(Tool::Claude, &a.id);
        claude::write_oauth_account(&dir.join(".claude.json"), Some(&serde_json::json!({"emailAddress": "a@example.test"}))).unwrap();
        store.set(&crate::login::claude_service(Some(&dir)), &env.username, &claude_cred("a-runtime")).unwrap();
        store.set(claude::CLAUDE_SERVICE, &env.username, &claude_cred("a-live")).unwrap();
        m.refresh_usage_blocking(Tool::Claude);
        assert_eq!(m.usage(Tool::Claude, &a.id).unwrap().five_hour.unwrap().0, 0.2);
    }

    /// Two saved Claude accounts without runtime folders; `a` is active and `b` holds `b_secret`.
    fn inactive_claude_snapshot(env: &Env, store: &crate::MemoryStore, m: &AccountManager, b_secret: &str) -> (Profile, Profile) {
        login_claude(env, store, "b@example.test", "b-old");
        let b = m.save_current(Tool::Claude, "b").unwrap();
        store.set(&profile_service(Tool::Claude), &b.id, b_secret).unwrap();
        login_claude(env, store, "a@example.test", "a");
        let a = m.save_current(Tool::Claude, "a").unwrap();
        assert!(!m.runtime_dir(Tool::Claude, &b.id).exists());
        (a, b)
    }

    #[test]
    fn an_inactive_accounts_saved_login_is_renewed_before_its_usage_is_read() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        env.probe = usage_from("at-b-renewed", 0.4);
        let grants = Arc::new(AtomicUsize::new(0));
        let seen = grants.clone();
        env.claude_renew = Arc::new(move |grant| {
            seen.fetch_add(1, Ordering::SeqCst);
            assert_eq!(grant.refresh_token, "rt-b-old");
            Ok(renewal("b-renewed"))
        });
        let m = AccountManager::with_env(env.clone());
        let (_, b) = inactive_claude_snapshot(&env, &store, &m, &expired_claude_cred("b-old"));
        m.refresh_usage_blocking(Tool::Claude);
        assert_eq!(m.usage(Tool::Claude, &b.id).unwrap().five_hour.unwrap().0, 0.4);
        let saved: Value = serde_json::from_str(&store.get(&profile_service(Tool::Claude), &b.id).unwrap().unwrap()).unwrap();
        assert_eq!(saved["claudeAiOauth"]["accessToken"], "at-b-renewed");
        assert_eq!(saved["claudeAiOauth"]["refreshToken"], "rt-b-renewed");
        assert!(saved["claudeAiOauth"]["expiresAt"].as_i64().unwrap() > now_unix() * 1000);
        assert_eq!(saved["claudeAiOauth"]["subscriptionType"], "max");
        assert_eq!(saved["mcpOAuth"]["kept"], true);
        assert_eq!(live_claude(&store), claude_cred("a"), "the live CLI login is untouched");
        assert!(!m.runtime_dir(Tool::Claude, &b.id).exists());
        m.refresh_usage_blocking(Tool::Claude);
        assert_eq!(grants.load(Ordering::SeqCst), 1, "a fresh login is not renewed again");
    }

    #[test]
    fn a_rejected_saved_login_asks_to_sign_in_without_a_usage_request() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        env.probe = usage_from("unused", 0.0);
        env.claude_renew = Arc::new(|_| Err(crate::claude_refresh::SignInRequired.into()));
        let m = AccountManager::with_env(env.clone());
        let (_, b) = inactive_claude_snapshot(&env, &store, &m, &expired_claude_cred("b-old"));
        m.refresh_usage_blocking(Tool::Claude);
        assert!(m.usage(Tool::Claude, &b.id).unwrap().status.contains("sign-in required"));
        assert!(m.login_required(Tool::Claude, &b.id));
        assert_eq!(store.get(&profile_service(Tool::Claude), &b.id).unwrap(), Some(expired_claude_cred("b-old")));
    }

    #[test]
    fn a_saved_login_replaced_during_renewal_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        env.probe = usage_from("at-b-new-login", 0.2);
        let m = AccountManager::with_env(env.clone());
        let (_, b) = inactive_claude_snapshot(&env, &store, &m, &expired_claude_cred("b-old"));
        let (shared, id) = (store.clone(), b.id.clone());
        let mut env = env;
        env.claude_renew = Arc::new(move |_| {
            shared.set(&profile_service(Tool::Claude), &id, &claude_cred("b-new-login")).unwrap();
            Ok(renewal("b-renewed"))
        });
        let m = AccountManager::with_env(env);
        m.refresh_usage_blocking(Tool::Claude);
        assert_eq!(store.get(&profile_service(Tool::Claude), &b.id).unwrap(), Some(claude_cred("b-new-login")));
        assert_eq!(m.usage(Tool::Claude, &b.id).unwrap().five_hour.unwrap().0, 0.2);
    }

    #[test]
    fn the_active_accounts_saved_login_is_not_renewed() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        env.probe = usage_from("unused", 0.0);
        env.claude_renew = Arc::new(|_| panic!("the active account's login is shared with the live CLI"));
        let m = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "a@example.test", "a");
        let a = m.save_current(Tool::Claude, "a").unwrap();
        store.set(&profile_service(Tool::Claude), &a.id, &expired_claude_cred("a")).unwrap();
        set_claude_identity(&env, "someone-else@example.test");
        m.refresh_usage_blocking(Tool::Claude);
        assert!(m.usage(Tool::Claude, &a.id).unwrap().status.contains("sign-in expired"));
        assert_eq!(store.get(&profile_service(Tool::Claude), &a.id).unwrap(), Some(expired_claude_cred("a")));
    }

    #[test]
    fn a_staged_login_is_renewed_in_the_saved_copy_only() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        env.probe = usage_from("at-a-renewed", 0.5);
        env.claude_renew = Arc::new(|grant| {
            assert_eq!(grant.refresh_token, "rt-a-staged");
            Ok(renewal("a-renewed"))
        });
        let m = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "a@example.test", "a");
        let a = m.save_current(Tool::Claude, "a").unwrap();
        m.save_relogin_locked(Tool::Claude, &a.id, crate::login::LoginCredentials {
            secret: expired_claude_cred("a-staged"), email: a.email.clone(), oauth: None,
        }).unwrap();
        m.refresh_usage_blocking(Tool::Claude);
        assert_eq!(m.usage(Tool::Claude, &a.id).unwrap().five_hour.unwrap().0, 0.5);
        let saved: Value = serde_json::from_str(&store.get(&profile_service(Tool::Claude), &a.id).unwrap().unwrap()).unwrap();
        assert_eq!(saved["claudeAiOauth"]["refreshToken"], "rt-a-renewed");
        assert_eq!(live_claude(&store), claude_cred("a"), "the live CLI login is untouched");
        assert!(m.pending_login(Tool::Claude, &a.id));
    }

    #[test]
    #[cfg(unix)]
    fn a_staged_relogin_reads_usage_with_the_new_login_before_apply() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(d.path(), false);
        env.probe = usage_from("at-fresh", 0.25);
        env.claude_renew = Arc::new(|_| Err(crate::claude_refresh::SignInRequired.into()));
        let m = AccountManager::with_env(env.clone());
        m.write_live(Tool::Claude, &expired_claude_cred("old")).unwrap();
        set_claude_identity(&env, "same@example.test");
        let original = m.save_current(Tool::Claude, "Work").unwrap();
        m.launch_environment(Tool::Claude).unwrap();
        let other = m.save_credentials_locked(Tool::Claude, "Personal", claude_cred("a"), None, Some("a@example.test".into()), None, true).unwrap();
        m.refresh_usage_blocking(Tool::Claude);
        assert!(m.usage(Tool::Claude, &original.id).unwrap().status.contains("sign-in required"));
        let script = d.path().join("login-fixture");
        std::fs::write(&script, format!("#!/bin/sh\nprintf '%s' '{}' > \"$CLAUDE_CONFIG_DIR/.credentials.json\"\nprintf '%s' '{{\"oauthAccount\":{{\"emailAddress\":\"same@example.test\"}}}}' > \"$CLAUDE_CONFIG_DIR/.claude.json\"\n", claude_cred("fresh"))).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        m.start_login_job(Tool::Claude, original.label.clone(), Some(original.id.clone()), script, std::time::Duration::from_secs(3));
        let start = std::time::Instant::now();
        while m.with_state(|s| s.busy[idx(Tool::Claude)].is_some()) || m.is_refreshing(Tool::Claude) {
            assert!(start.elapsed() < std::time::Duration::from_secs(4));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(m.with_state(|s| s.error[idx(Tool::Claude)].is_none()), "{:?}", m.with_state(|s| s.error[idx(Tool::Claude)].clone()));
        assert_eq!(m.usage(Tool::Claude, &original.id).unwrap().five_hour.unwrap().0, 0.25);
        assert!(!m.login_required(Tool::Claude, &original.id));
        assert!(m.pending_login(Tool::Claude, &original.id));
        assert_eq!(m.active(Tool::Claude), Some(other.id));
        assert_eq!(m.runtime_secret(Tool::Claude, &original.id).unwrap(), Some(expired_claude_cred("old")));
        assert_eq!(m.read_live(Tool::Claude).unwrap().map(|(secret, _)| secret), Some(expired_claude_cred("old")));
        assert_eq!(store.get(&profile_service(Tool::Claude), &original.id).unwrap(), Some(claude_cred("fresh")));
    }

    #[test]
    fn a_staged_relogin_clears_the_previous_failure() {
        let d = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(d.path(), true);
        let m = AccountManager::with_env(env.clone());
        let (_, b) = inactive_claude_snapshot(&env, &store, &m, &expired_claude_cred("b-old"));
        m.set_usage(Tool::Claude, &b.id, Usage::unavailable("sign-in required"));
        m.save_relogin_locked(Tool::Claude, &b.id, crate::login::LoginCredentials {
            secret: claude_cred("b-new"), email: b.email.clone(), oauth: None,
        }).unwrap();
        assert!(m.usage(Tool::Claude, &b.id).is_none());
        assert!(m.usage_due(Tool::Claude, now_unix()), "the new login is read with the next scheduler tick");
    }

    #[test]
    fn a_held_cli_lock_postpones_renewal_without_a_usage_request() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), true);
        env.probe = usage_from("unused", 0.0);
        env.claude_renew = Arc::new(|_| panic!("the CLI is renewing this login"));
        let m = AccountManager::with_env(env.clone());
        let (_, b, dir) = idle_claude_account(&env, &store, &m, &expired_claude_cred("b-old"));
        std::fs::create_dir(dir.join(".oauth_refresh.lock")).unwrap();
        m.refresh_usage_blocking(Tool::Claude);
        assert!(m.usage(Tool::Claude, &b.id).is_none());
        assert!(dir.join(".oauth_refresh.lock").is_dir(), "another process's lock is left alone");
    }

    fn set_claude_identity(env: &Env, email: &str) {
        let p = env.claude_json_path();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut doc: serde_json::Map<String, Value> = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        doc.insert("oauthAccount".into(), serde_json::json!({"emailAddress": email, "accountUuid": email}));
        doc.insert("numStartups".into(), 7.into());
        std::fs::write(&p, serde_json::to_vec(&doc).unwrap()).unwrap();
    }

    /// 키체인(메모리) 모드에서 Claude 로그인 상태를 흉내 낸다.
    fn login_claude(env: &Env, store: &crate::MemoryStore, email: &str, marker: &str) {
        store.set(claude::CLAUDE_SERVICE, "claude-code-user", &claude_cred(marker)).unwrap();
        set_claude_identity(env, email);
    }

    #[test]
    fn review_r5_environment_resolution_does_not_reconcile_extensions() {
        let root=tempfile::tempdir().unwrap();let(env,store)=Env::sandbox(&root.path().canonicalize().unwrap(),true);
        write_secret_atomic(&env.home.join(".claude/skills/fixture/SKILL.md"),b"inert").unwrap();
        let manager=AccountManager::with_env(env.clone());login_claude(&env,&store,"fixture@example.test","fixture");let profile=manager.save_current(Tool::Claude,"").unwrap();
        manager.launch_environment(Tool::Claude).unwrap();assert!(!manager.runtime_dir(Tool::Claude,&profile.id).join("kiln-extension-state").exists());
        let(_,report)=manager.prepare_launch_environment(Tool::Claude).unwrap();assert!(report.entries.iter().any(|e|e.state=="prepared"));
    }

    #[test]
    fn extension_preparation_pins_accounts_and_never_refreshes_from_validation() {
        let root = tempfile::tempdir().unwrap();
        let canonical = root.path().canonicalize().unwrap();
        let (env, store) = Env::sandbox(&canonical, true);
        let source = env.home.join(".claude/skills/fixture/SKILL.md");
        write_secret_atomic(&source, b"original fixture").unwrap();
        let manager = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "first@example.test", "credential-first");
        let first = manager.save_current(Tool::Claude, "First").unwrap();
        let (pinned, report) = manager.prepare_launch_environment(Tool::Claude).unwrap();
        assert!(report.entries.iter().any(|e|e.state=="prepared"), "{report:?}");
        let imported = manager.runtime_dir(Tool::Claude, &first.id).join("skills/fixture/SKILL.md");
        assert_eq!(std::fs::read(&imported).unwrap(), b"original fixture");
        let credential = manager.runtime_secret(Tool::Claude, &first.id).unwrap();
        write_secret_atomic(&source, b"updated fixture").unwrap();
        manager.validate_launch_environment(Tool::Claude, &pinned).unwrap();
        assert_eq!(std::fs::read(&imported).unwrap(), b"original fixture", "validation must not update running workers' assets");
        manager.prepare_launch_environment(Tool::Claude).unwrap();
        assert_eq!(std::fs::read(&imported).unwrap(), b"updated fixture");
        assert_eq!(manager.runtime_secret(Tool::Claude, &first.id).unwrap(), credential);
        assert!(pinned.iter().all(|(k,_)|k!="HOME"));
        login_claude(&env, &store, "second@example.test", "credential-second");
        let second = manager.save_current(Tool::Claude, "Second").unwrap();
        manager.prepare_launch_environment(Tool::Claude).unwrap();
        assert!(manager.runtime_dir(Tool::Claude, &second.id).join("skills/fixture/SKILL.md").is_file());
        assert_ne!(manager.runtime_dir(Tool::Claude, &first.id), manager.runtime_dir(Tool::Claude, &second.id));
    }

    #[test]
    fn extension_gateway_isolation_and_cache_overrides_remain_explicit() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, _) = Env::sandbox(&root.path().canonicalize().unwrap(), false);
        env.claude_plugin_cache = Some(env.home.join("external-plugin-cache"));
        env.claude_plugin_dirs = true;
        write_secret_atomic(&env.home.join(".claude/agents/fixture.md"), b"inert fixture").unwrap();
        write_secret_atomic(&env.home.join(".claude/settings.json"), br#"{"env":{"TOKEN":"SOURCE_CANARY"}}"#).unwrap();
        let manager = AccountManager::with_env(env);
        let account = manager.save_connection(Tool::Claude, None, "Gateway", Connection {
            preset: Preset::Gateway, base_url: "https://gateway.example".into(), key: "KEY_CANARY".into(), ..Default::default()
        }).unwrap();
        manager.switch_to(Tool::Claude, &account.id).unwrap();
        let (variables,report)=manager.prepare_launch_environment(Tool::Claude).unwrap();
        let runtime=manager.runtime_dir(Tool::Claude,&account.id);
        assert!(runtime.join("agents/fixture.md").is_file());
        assert!(!runtime.join("settings.json").exists());
        assert!(variables.contains(&("CLAUDE_CODE_PLUGIN_CACHE_DIR".into(),runtime.join("plugins").to_string_lossy().into_owned())));
        assert!(variables.contains(&("CLAUDE_CODE_PLUGIN_DIRS".into(),String::new())));
        assert_eq!(report.entries.iter().filter(|e|e.reason=="EXTERNAL_PLUGIN_ROOT").count(),2);
        let public=serde_json::to_string(&report).unwrap();assert!(!public.contains("KEY_CANARY")&&!public.contains("SOURCE_CANARY"));
    }

    #[test]
    fn claude_launch_inherits_mcp_into_an_existing_account_without_replacing_login() {
        let root = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(root.path(), true);
        let manager = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "work@example.test", "work");
        let profile = manager.save_current(Tool::Claude, "Work").unwrap();
        let pinned = manager.launch_environment(Tool::Claude).unwrap();
        let runtime = manager.runtime_dir(Tool::Claude, &profile.id);
        let before = manager.runtime_secret(Tool::Claude, &profile.id).unwrap();
        let source = serde_json::json!({
            "oauthAccount": {"emailAddress": "other@example.test"},
            "mcpServers": {"user-fixture": {"command": "fixture-user"}},
            "projects": {"/fixture/project": {
                "mcpServers": {"local-fixture": {"command": "fixture-local"}},
                "disabledMcpServers": ["disabled-fixture"],
                "hasTrustDialogAccepted": true
            }}
        });
        write_secret_atomic(&env.claude_json_path(), &serde_json::to_vec(&source).unwrap()).unwrap();
        manager.launch_environment(Tool::Claude).unwrap();
        let read = || -> Value { serde_json::from_slice(&std::fs::read(claude::config_path(&runtime)).unwrap()).unwrap() };
        let actual = read();
        assert_eq!(actual["mcpServers"], source["mcpServers"]);
        assert_eq!(actual["projects"]["/fixture/project"]["mcpServers"], source["projects"]["/fixture/project"]["mcpServers"]);
        assert_eq!(actual["projects"]["/fixture/project"]["disabledMcpServers"], source["projects"]["/fixture/project"]["disabledMcpServers"]);
        assert!(actual["projects"]["/fixture/project"].get("hasTrustDialogAccepted").is_none());
        assert_eq!(actual["oauthAccount"]["emailAddress"], "work@example.test");
        assert_eq!(manager.runtime_secret(Tool::Claude, &profile.id).unwrap(), before);
        let mut source = source;
        source["mcpServers"]["user-fixture"]["command"] = "fixture-updated".into();
        write_secret_atomic(&env.claude_json_path(), &serde_json::to_vec(&source).unwrap()).unwrap();
        manager.validate_launch_environment(Tool::Claude, &pinned).unwrap();
        assert_eq!(read()["mcpServers"], source["mcpServers"], "restarts refresh their pinned account too");
    }

    #[test]
    fn claude_gateway_inherits_mcp_from_the_custom_legacy_config_only() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, _) = Env::sandbox(root.path(), false);
        let custom = root.path().join("native-custom-config");
        env.claude_config_dir = Some(custom.clone());
        let native = serde_json::json!({"mcpServers": {"fixture": {"command": "fixture-custom"}},
            "oauthAccount": {"emailAddress": "native@example.test"}, "apiKey": "must-not-import"});
        write_secret_atomic(&custom.join(".config.json"), &serde_json::to_vec(&native).unwrap()).unwrap();
        write_secret_atomic(&env.home.join(".claude.json"), br#"{"mcpServers":{"wrong-source":{"command":"wrong"}}}"#).unwrap();
        let manager = AccountManager::with_env(env);
        let profile = manager.save_connection(Tool::Claude, None, "Fixture", Connection {
            preset: Preset::Gateway, base_url: "https://gateway.example".into(), key: "fixture-key".into(), ..Default::default()
        }).unwrap();
        manager.switch_to(Tool::Claude, &profile.id).unwrap();
        manager.launch_environment(Tool::Claude).unwrap();
        let actual: Value = serde_json::from_slice(&std::fs::read(claude::config_path(&manager.runtime_dir(Tool::Claude, &profile.id))).unwrap()).unwrap();
        assert_eq!(actual["mcpServers"], native["mcpServers"]);
        assert!(actual.get("oauthAccount").is_none());
        assert!(actual.get("apiKey").is_none());
    }

    #[test]
    #[ignore = "requires KILN_TEST_CLAUDE pointing to the installed official CLI; isolated files only"]
    fn official_claude_reads_inherited_user_local_and_project_mcp_in_their_original_scopes() {
        let binary = std::env::var_os("KILN_TEST_CLAUDE").expect("explicit official CLI path");
        let root = tempfile::tempdir().unwrap();
        let (env, _) = Env::sandbox(root.path(), false);
        let project = root.path().join("project");
        let other = root.path().join("other-project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let project = kiln_common::paths::canonicalize(project).unwrap();
        let other = kiln_common::paths::canonicalize(other).unwrap();
        let source = serde_json::json!({"mcpServers": {"kiln-user-fixture": {"type":"stdio", "command":"fixture-user"}},
            "projects": {(project.to_str().unwrap()): {"mcpServers": {"kiln-local-fixture": {"type":"stdio", "command":"fixture-local"}}}}});
        write_secret_atomic(&env.home.join(".claude.json"), &serde_json::to_vec(&source).unwrap()).unwrap();
        write_secret_atomic(&project.join(".mcp.json"), br#"{"mcpServers":{"kiln-project-fixture":{"type":"stdio","command":"fixture-project"}}}"#).unwrap();
        let manager = AccountManager::with_env(env.clone());
        let profile = manager.save_connection(Tool::Claude, None, "Fixture", Connection {
            preset: Preset::Gateway, base_url: "http://127.0.0.1:1".into(), key: "fixture-key".into(), ..Default::default()
        }).unwrap();
        manager.switch_to(Tool::Claude, &profile.id).unwrap();
        let vars = manager.launch_environment(Tool::Claude).unwrap();
        for (cwd, name, expected) in [
            (&project, "kiln-user-fixture", true), (&project, "kiln-local-fixture", true),
            (&project, "kiln-project-fixture", true), (&other, "kiln-local-fixture", false),
            (&other, "kiln-user-fixture", true), (&other, "kiln-project-fixture", false),
        ] {
            let output = std::process::Command::new(&binary).args(["mcp", "get", name])
                .env_clear().env("HOME", &env.home).env("USERPROFILE", &env.home)
                .env("PATH", std::env::var_os("PATH").unwrap_or_default()).envs(vars.iter().cloned())
                .current_dir(cwd).output().unwrap();
            assert_eq!(output.status.success(), expected, "unexpected {name} scope");
            if expected { assert!(String::from_utf8_lossy(&output.stdout).contains("fixture-")); }
        }
    }

    fn login_codex(env: &Env, email: &str, marker: &str) {
        write_secret_atomic(&codex::auth_path(&env.codex_home), fake_auth(email, marker).as_bytes()).unwrap();
    }

    fn live_claude(store: &crate::MemoryStore) -> String {
        store.get_by_service(claude::CLAUDE_SERVICE).unwrap().unwrap().0
    }

    #[test]
    fn browser_relogin_waits_for_apply_before_replacing_runtime() {
        let d=tempfile::tempdir().unwrap();let(env,store)=Env::sandbox(d.path(),true);let m=AccountManager::with_env(env.clone());
        login_claude(&env,&store,"a@x.com","old");let a=m.save_current(Tool::Claude,"").unwrap();m.launch_environment(Tool::Claude).unwrap();
        let oauth=claude::read_oauth_account(&env.claude_json_path()).unwrap();
        {let _op=m.inner.op.lock();m.save_credentials_locked(Tool::Claude,"",claude_cred("new"),None,Some("a@x.com".into()),oauth,false).unwrap();}
        assert!(m.pending_login(Tool::Claude,&a.id));assert_eq!(m.runtime_secret(Tool::Claude,&a.id).unwrap(),Some(claude_cred("old")));
        m.switch_to(Tool::Claude,&a.id).unwrap();assert!(!m.pending_login(Tool::Claude,&a.id));assert_eq!(m.runtime_secret(Tool::Claude,&a.id).unwrap(),Some(claude_cred("new")));
    }

    #[test]
    fn persistent_claude_accounts_keep_rotated_credentials_and_logout() {
        let d=tempfile::tempdir().unwrap();let(env,store)=Env::sandbox(d.path(),true);let m=AccountManager::with_env(env.clone());
        login_claude(&env,&store,"a@x.com","a1");let a=m.save_current(Tool::Claude,"").unwrap();
        let aenv=m.launch_environment(Tool::Claude).unwrap();let adir=PathBuf::from(&aenv[0].1);
        store.set(&crate::login::claude_service(Some(&adir)),&env.username,&claude_cred("a-refreshed")).unwrap();
        login_claude(&env,&store,"b@x.com","b1");let b=m.save_current(Tool::Claude,"").unwrap();
        let benv=m.launch_environment(Tool::Claude).unwrap();assert_ne!(aenv[0].1,benv[0].1);
        m.switch_to(Tool::Claude,&a.id).unwrap();assert_eq!(m.runtime_secret(Tool::Claude,&a.id).unwrap(),Some(claude_cred("a-refreshed")));
        assert_eq!(m.launch_environment(Tool::Claude).unwrap(),aenv);
        store.delete(&crate::login::claude_service(Some(&adir)),&env.username).unwrap();
        assert!(m.launch_environment(Tool::Claude).is_err(),"logout must not resurrect old snapshot");
        login_claude(&env,&store,"a@x.com","new-login");m.save_current(Tool::Claude,"").unwrap();
        assert_eq!(m.runtime_secret(Tool::Claude,&a.id).unwrap(),Some(claude_cred("new-login")));assert!(m.launch_environment(Tool::Claude).is_ok());
        assert_ne!(a.id,b.id);
    }
    #[test]
    fn claude_private_file_refresh_is_fallback_when_keychain_is_absent() {
        let d=tempfile::tempdir().unwrap();let(env,store)=Env::sandbox(d.path(),true);let m=AccountManager::with_env(env.clone());
        login_claude(&env,&store,"a@x.com","keychain-old");let a=m.save_current(Tool::Claude,"").unwrap();m.launch_environment(Tool::Claude).unwrap();
        store.delete(&crate::login::claude_service(Some(&m.runtime_dir(Tool::Claude,&a.id))), &env.username).unwrap();
        let path=m.runtime_dir(Tool::Claude,&a.id).join(".credentials.json");write_secret_atomic(&path,claude_cred("file-refreshed").as_bytes()).unwrap();
        assert_eq!(m.runtime_secret(Tool::Claude,&a.id).unwrap(),Some(claude_cred("file-refreshed")));
        m.sync_back(Tool::Claude).unwrap();assert_eq!(store.get(&profile_service(Tool::Claude),&a.id).unwrap(),Some(claude_cred("file-refreshed")));
    }

    #[test]
    fn failed_apply_rolls_back_runtime_and_active_account() {
        let d=tempfile::tempdir().unwrap();let(env,store)=Env::sandbox(d.path(),true);let m=AccountManager::with_env(env.clone());
        login_claude(&env,&store,"a@x.com","old");let a=m.save_current(Tool::Claude,"").unwrap();m.launch_environment(Tool::Claude).unwrap();m.drain_events();
        let oauth=claude::read_oauth_account(&env.claude_json_path()).unwrap();
        {let _op=m.inner.op.lock();m.save_credentials_locked(Tool::Claude,"",claude_cred("new"),None,Some("a@x.com".into()),oauth,false).unwrap();}
        m.drain_events();
        std::fs::remove_file(&env.settings_path).unwrap();std::fs::create_dir(&env.settings_path).unwrap();
        assert!(m.switch_to(Tool::Claude,&a.id).is_err());
        assert!(m.pending_login(Tool::Claude,&a.id));assert_eq!(m.runtime_secret(Tool::Claude,&a.id).unwrap(),Some(claude_cred("old")));assert!(m.drain_events().is_empty());
    }

    #[test]
    fn missing_identity_does_not_overwrite_snapshot() {
        let d=tempfile::tempdir().unwrap();let(env,store)=Env::sandbox(d.path(),true);let m=AccountManager::with_env(env.clone());
        login_claude(&env,&store,"a@x.com","a1");let a=m.save_current(Tool::Claude,"").unwrap();
        claude::write_oauth_account(&env.claude_json_path(),None).unwrap();store.set(claude::CLAUDE_SERVICE,"claude-code-user",&claude_cred("unknown-account")).unwrap();
        m.sync_back(Tool::Claude).unwrap();assert_eq!(store.get(&profile_service(Tool::Claude),&a.id).unwrap(),Some(claude_cred("a1")));
    }

    #[test]
    fn save_current_captures_and_dedupes_by_email() {
        let d = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(d.path(), true);
        let m = AccountManager::with_env(env.clone());
        assert!(m.save_current(Tool::Claude, "x").is_err());

        login_claude(&env, &store, "a@x.com", "a1");
        let a = m.save_current(Tool::Claude, "work").unwrap();
        assert_eq!(a.label, "work");
        assert_eq!(a.email.as_deref(), Some("a@x.com"));
        assert_eq!(m.active(Tool::Claude).as_deref(), Some(a.id.as_str()));

        login_claude(&env, &store, "A@x.com", "a2");
        let again = m.save_current(Tool::Claude, "other").unwrap();
        assert_eq!(again.id, a.id);
        assert_eq!(again.label, "work");
        assert_eq!(m.profiles(Tool::Claude).len(), 1);
        assert_eq!(store.get(&profile_service(Tool::Claude), &a.id).unwrap(), Some(claude_cred("a2")));

        let raw = std::fs::read_to_string(&env.settings_path).unwrap();
        assert!(!raw.contains("at-a2") && !raw.contains("rt-a2"), "settings must not contain secrets");
        assert!(raw.contains("claude-code-user"));
    }

    #[test]
    #[cfg(unix)]
    fn gui_shutdown_reaps_both_login_children_and_cleans_only_isolated_credentials() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(d.path(), true);
        let manager = AccountManager::with_env(env.clone());
        login_codex(&env, "active@example.test", "active");
        login_claude(&env, &store, "live@example.test", "live");
        let codex_before = std::fs::read(codex::auth_path(&env.codex_home)).unwrap();
        let claude_before = store.get_by_service(claude::CLAUDE_SERVICE).unwrap();
        let fixture_dir = d.path().to_string_lossy().replace('\'', "'\\''");
        let binary = d.path().join("login-shutdown-fixture");
        std::fs::write(&binary, format!(
            "#!/bin/sh\nfixture_dir='{fixture_dir}'\ncase \"$1\" in auth) fixture_tool=claude;; *) fixture_tool=codex;; esac\nprintf '%s\\n' \"$$\" > \"$fixture_dir/$fixture_tool.pid\"\nprintf '%s\\n' \"$HOME\" > \"$fixture_dir/$fixture_tool.home\"\nprintf '%s\\n' \"$CLAUDE_CONFIG_DIR\" > \"$fixture_dir/$fixture_tool.config\"\nexec /bin/sleep 60\n"
        )).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        for tool in Tool::ACCOUNTS {
            manager.start_login_with_binary(tool, "Disposable".into(), binary.clone(), std::time::Duration::from_secs(90));
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut children = Vec::new();
        for name in ["claude", "codex"] {
            let home_file = d.path().join(format!("{name}.home"));
            while ["home", "config", "pid"].iter().any(|suffix| std::fs::read_to_string(d.path().join(format!("{name}.{suffix}"))).ok().is_none_or(|s| s.trim().is_empty())) {
                assert!(std::time::Instant::now() < deadline, "fixture login did not start");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let home = PathBuf::from(std::fs::read_to_string(home_file).unwrap().trim());
            if name == "claude" { assert_eq!(home, env.home, "Claude must retain the system home for Keychain"); }
            else { assert!(!home.starts_with(&env.home), "Codex home stays disposable"); }
            let config = PathBuf::from(std::fs::read_to_string(d.path().join(format!("{name}.config"))).unwrap().trim());
            let isolated = config.parent().unwrap().to_path_buf();
            assert!(!isolated.starts_with(d.path()), "login configuration is separate from live files");
            let pid: i32 = std::fs::read_to_string(d.path().join(format!("{name}.pid"))).unwrap().trim().parse().unwrap();
            children.push((pid, isolated));
        }
        let isolated_claude = children[0].1.join("claude");
        let service = crate::login::claude_service(Some(&isolated_claude));
        store.set(&service, "fixture", "disposable").unwrap();
        let started = std::time::Instant::now();
        assert!(manager.shutdown_logins(), "GUI exit must wait for login cleanup");
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        for (pid, isolated) in children {
            assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "disposable login process survived GUI shutdown");
            assert!(!isolated.exists(), "disposable credential files survived GUI shutdown");
        }
        assert!(store.get_by_service(&service).unwrap().is_none());
        assert_eq!(store.get_by_service(claude::CLAUDE_SERVICE).unwrap(), claude_before);
        assert_eq!(std::fs::read(codex::auth_path(&env.codex_home)).unwrap(), codex_before);
        let marker = d.path().join("codex.pid");
        std::fs::remove_file(&marker).unwrap();
        manager.start_login_with_binary(Tool::Codex, "After exit".into(), binary, std::time::Duration::from_secs(1));
        assert!(!marker.exists(), "a closing GUI must not admit another login");
    }

    #[test]
    #[cfg(unix)]
    fn shutdown_before_worker_launch_completes_without_creating_a_child() {
        let d = tempfile::tempdir().unwrap();
        let (env, _) = Env::sandbox(d.path(), false);
        let control = Arc::new(crate::login::LoginControl::default());
        control.shutdown();
        let result = crate::login::run_login(&env, Tool::Codex, Path::new("/does-not-exist"), &control, std::time::Duration::from_secs(1), Arc::new(|| {}));
        assert!(result.is_err());
        assert!(control.wait_for_cleanup(std::time::Instant::now() + std::time::Duration::from_millis(100)));
    }

    #[test]
    #[cfg(unix)]
    fn background_login_auto_saves_named_profile_and_keeps_active_account() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(d.path(), false);
        let m = AccountManager::with_env(env.clone());
        login_codex(&env, "active@example.test", "old");
        let active = m.save_current(Tool::Codex, "Active").unwrap();
        m.drain_events();
        let live_before = std::fs::read(codex::auth_path(&env.codex_home)).unwrap();
        let script = d.path().join("isolated-login-fixture");
        let auth = fake_auth("new@example.test", "new");
        std::fs::write(&script, format!("#!/bin/sh\nprintf '%s' '{}' > \"$CODEX_HOME/auth.json\"\n", auth)).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        m.start_login_with_binary(Tool::Codex, "Company".into(), script, std::time::Duration::from_secs(3));
        let start = std::time::Instant::now();
        while m.login_status(Tool::Codex).is_some() {
            assert!(start.elapsed() < std::time::Duration::from_secs(4));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let profiles = m.profiles(Tool::Codex);
        assert_eq!(profiles.len(), 2);
        let added = profiles.iter().find(|profile| profile.label == "Company").unwrap();
        assert_eq!(added.email.as_deref(), Some("new@example.test"));
        assert_eq!(m.active(Tool::Codex).as_deref(), Some(active.id.as_str()));
        assert_eq!(std::fs::read(codex::auth_path(&env.codex_home)).unwrap(), live_before);
        assert_eq!(store.get(&profile_service(Tool::Codex), &added.id).unwrap(), Some(auth));
        assert!(m.next_with_headroom(Tool::Codex).is_none(), "automatic rotation must wait for explicit Apply of a new browser login");
        let events = m.drain_events();
        assert!(events.iter().any(|event| matches!(event, AccountsEvent::Saved { id, .. } if id == &added.id)));
        assert!(!events.iter().any(|event| matches!(event, AccountsEvent::RunLogin(_))));
        let settings = std::fs::read_to_string(&env.settings_path).unwrap();
        assert!(!settings.contains("access-new") && !settings.contains("refresh-new"));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn antigravity_submission_updates_progress_and_clears_busy_after_rejection() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, Instant};
        let root = tempfile::tempdir().unwrap();
        let (env, _) = Env::sandbox(root.path(), false);
        let manager = AccountManager::with_env(env);
        let gate = root.path().join("release-error");
        let script = root.path().join("fake-agy");
        std::fs::write(&script, format!(r#"#!/usr/bin/python3
import os, tty, time
from pathlib import Path
print('Select login method:\n1. Google OAuth', flush=True)
input()
tty.setraw(0)
print('Paste the authorization code below:', flush=True)
while os.read(0, 1) != b'\r': pass
while not Path({:?}).exists(): time.sleep(.01)
print('Got an error: token exchange failed: invalid_grant fixture-secret\nPress any key to go back.', flush=True)
time.sleep(30)
"#, gate.to_string_lossy())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        manager.start_login_with_binary(Tool::Antigravity, "Fixture".into(), script, Duration::from_secs(6));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !manager.login_status(Tool::Antigravity).is_some_and(|s| s.accepts_code) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        manager.submit_login_code(Tool::Antigravity, "fixture-code").unwrap();
        manager.with_state(|state| assert_eq!(state.busy[idx(Tool::Antigravity)].as_deref(), Some("로그인 코드를 확인하고 있습니다")));
        assert!(!manager.login_status(Tool::Antigravity).unwrap().accepts_code);
        std::fs::write(&gate, b"ready").unwrap();
        while manager.with_state(|state| state.busy[idx(Tool::Antigravity)].is_some()) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(manager.login_status(Tool::Antigravity).is_none());
        assert!(manager.profiles(Tool::Antigravity).is_empty());
        manager.with_state(|state| {
            let error = state.error[idx(Tool::Antigravity)].as_deref().unwrap();
            assert!(error.contains("새 코드"));
            assert!(!error.contains("fixture-secret"));
            assert!(state.error[idx(Tool::Codex)].is_none());
        });
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn antigravity_usage_is_scoped_to_each_runtime_and_rejects_another_identity() {
        let root = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(root.path(), false);
        env.antigravity_identity = Arc::new(|secret| Ok(format!("{}@example.test", antigravity::access_token(secret)?)));
        let homes = Arc::new(Mutex::new(Vec::new()));
        let observed = homes.clone();
        env.antigravity_usage = Arc::new(move |home| {
            observed.lock().push(home.to_path_buf());
            Ok(Usage { groups: vec![crate::QuotaGroup { name: "Gemini Models".into(), buckets: vec![crate::QuotaBucket { window: "weekly".into(), used: Some(0.25), reset: None }] }], status: "allowed".into(), ..Default::default() })
        });
        let manager = AccountManager::with_env(env);
        let token = |who| serde_json::json!({"token":{"access_token":who,"refresh_token":"fixture"}}).to_string();
        store.set(antigravity::SERVICE, antigravity::ACCOUNT, &token("first")).unwrap();
        let first = manager.save_current(Tool::Antigravity, "First").unwrap();
        manager.launch_environment(Tool::Antigravity).unwrap();
        store.set(antigravity::SERVICE, antigravity::ACCOUNT, &token("second")).unwrap();
        let second = manager.save_current(Tool::Antigravity, "Second").unwrap();
        manager.launch_environment(Tool::Antigravity).unwrap();
        manager.refresh_usage_blocking(Tool::Antigravity);
        assert_eq!(manager.usage(Tool::Antigravity, &first.id).unwrap().groups[0].buckets[0].used, Some(0.25));
        assert_eq!(manager.usage(Tool::Antigravity, &second.id).unwrap().groups.len(), 1);
        assert!(homes.lock().contains(&manager.runtime_dir(Tool::Antigravity, &first.id)));
        assert!(homes.lock().contains(&manager.runtime_dir(Tool::Antigravity, &second.id)));
        manager.restore_runtime(Tool::Antigravity, &first.id, Some(&token("wrong")), None).unwrap();
        manager.refresh_usage_blocking(Tool::Antigravity);
        assert!(manager.usage(Tool::Antigravity, &first.id).unwrap().is_unavailable());
        assert!(!manager.usage(Tool::Antigravity, &second.id).unwrap().is_unavailable());
    }

    #[test]
    #[cfg(unix)]
    fn targeted_browser_relogin_keeps_profile_and_requires_apply_for_both_tools() {
        use std::os::unix::fs::PermissionsExt;
        for tool in Tool::ACCOUNTS {
            let d = tempfile::tempdir().unwrap();
            let (env, store) = Env::sandbox(d.path(), false);
            let m = AccountManager::with_env(env.clone());
            let old = if tool == Tool::Codex { fake_auth("same@example.test", "old") } else { claude_cred("old") };
            m.write_live(tool, &old).unwrap();
            if tool == Tool::Claude { set_claude_identity(&env, "same@example.test"); }
            let original = m.save_current(tool, "Work").unwrap();
            m.launch_environment(tool).unwrap();
            // Keep another profile active while repairing the original.
            let other = m.save_credentials_locked(tool, "Personal", old.clone(), None, Some("other@example.test".into()), None, true).unwrap();
            m.drain_events();
            let fresh = if tool == Tool::Codex { fake_auth("same@example.test", "fresh") } else { claude_cred("fresh") };
            let script = d.path().join("login-fixture");
            let body = if tool == Tool::Codex {
                format!("printf '%s' '{}' > \"$CODEX_HOME/auth.json\"", fresh)
            } else {
                format!("printf '%s' '{}' > \"$CLAUDE_CONFIG_DIR/.credentials.json\"\nprintf '%s' '{{\"oauthAccount\":{{\"emailAddress\":\"same@example.test\"}}}}' > \"$CLAUDE_CONFIG_DIR/.claude.json\"", fresh)
            };
            std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
            m.start_login_job(tool, original.label.clone(), Some(original.id.clone()), script, std::time::Duration::from_secs(3));
            let start = std::time::Instant::now();
            while m.with_state(|s| s.busy[idx(tool)].is_some()) {
                assert!(start.elapsed() < std::time::Duration::from_secs(4));
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(m.with_state(|s| s.error[idx(tool)].is_none()), "{:?}", m.with_state(|s| s.error[idx(tool)].clone()));
            assert_eq!(m.profiles(tool), vec![original.clone(), other.clone()]);
            assert_eq!(m.active(tool), Some(other.id));
            assert_eq!(m.runtime_secret(tool, &original.id).unwrap(), Some(old));
            assert_eq!(store.get(&profile_service(tool), &original.id).unwrap(), Some(fresh.clone()));
            assert!(m.pending_login(tool, &original.id));
            m.switch_to(tool, &original.id).unwrap();
            assert_eq!(m.runtime_secret(tool, &original.id).unwrap(), Some(fresh));
            assert!(!m.pending_login(tool, &original.id));
            let reloaded = AccountManager::with_env(env);
            assert_eq!(reloaded.profiles(tool), m.profiles(tool));
        }
    }

    #[test]
    #[cfg(unix)]
    fn cancelling_targeted_browser_login_leaves_profile_runtime_and_snapshot_unchanged() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(d.path(), false);
        let m = AccountManager::with_env(env.clone());
        login_codex(&env, "same@example.test", "old");
        let original = m.save_current(Tool::Codex, "Work").unwrap();
        m.launch_environment(Tool::Codex).unwrap();
        m.drain_events();
        let before = std::fs::read(&env.settings_path).unwrap();
        let script = d.path().join("cancel-login-fixture");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 20\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        m.start_login_job(Tool::Codex, original.label.clone(), Some(original.id.clone()), script, std::time::Duration::from_secs(3));
        assert_eq!(m.login_profile(Tool::Codex), Some(original.clone()));
        m.cancel_login(Tool::Codex);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while m.with_state(|s| s.busy[idx(Tool::Codex)].is_some()) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(m.login_status(Tool::Codex).is_none());
        assert_eq!(m.profiles(Tool::Codex), vec![original.clone()]);
        assert_eq!(store.get(&profile_service(Tool::Codex), &original.id).unwrap(), Some(fake_auth("same@example.test", "old")));
        assert_eq!(m.runtime_secret(Tool::Codex, &original.id).unwrap(), Some(fake_auth("same@example.test", "old")));
        assert_eq!(std::fs::read(&env.settings_path).unwrap(), before);
        assert!(m.drain_events().is_empty());
    }

    #[test]
    fn staged_relogin_cannot_bootstrap_runtime_before_apply() {
        let d = tempfile::tempdir().unwrap();
        let (env, _) = Env::sandbox(d.path(), false);
        let m = AccountManager::with_env(env.clone());
        login_codex(&env, "same@example.test", "old");
        let original = m.save_current(Tool::Codex, "Work").unwrap();
        m.save_relogin_locked(Tool::Codex, &original.id, crate::login::LoginCredentials {
            secret: fake_auth("same@example.test", "new"), email: original.email.clone(), oauth: None,
        }).unwrap();
        assert!(m.launch_environment(Tool::Codex).is_err());
        assert!(!m.runtime_dir(Tool::Codex, &original.id).exists());
        m.switch_to(Tool::Codex, &original.id).unwrap();
        assert!(m.launch_environment(Tool::Codex).is_ok());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn antigravity_accounts_stage_switch_and_keep_runtime_tokens_separate() {
        let d = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(d.path(), false);
        env.antigravity_identity = Arc::new(|secret| Ok(format!("{}@example.test", antigravity::access_token(secret)?)));
        let m = AccountManager::with_env(env.clone());
        let secret = |token: &str| serde_json::json!({"token":{"access_token":token,"refresh_token":"fixture"}}).to_string();
        store.set(antigravity::SERVICE, antigravity::ACCOUNT, &secret("first")).unwrap();
        let first = m.save_current(Tool::Antigravity, "Personal").unwrap();
        let first_env = m.launch_environment(Tool::Antigravity).unwrap();
        let second = m.save_credentials_locked(Tool::Antigravity, "Work", secret("second"), None, Some("second@example.test".into()), None, false).unwrap();
        assert_eq!(m.active(Tool::Antigravity).as_deref(), Some(first.id.as_str()));
        m.switch_to(Tool::Antigravity, &second.id).unwrap();
        let second_env = m.launch_environment(Tool::Antigravity).unwrap();
        assert_ne!(first_env, second_env);
        assert_eq!(store.get(antigravity::SERVICE, antigravity::ACCOUNT).unwrap(), Some(secret("first")));
        assert_eq!(m.runtime_secret(Tool::Antigravity, &first.id).unwrap(), Some(secret("first")));
        assert_eq!(m.runtime_secret(Tool::Antigravity, &second.id).unwrap(), Some(secret("second")));
        m.validate_launch_environment(Tool::Antigravity, &first_env).unwrap();
        m.restore_runtime(Tool::Antigravity, &first.id, Some(&secret("renewed")), None).unwrap();
        m.switch_to(Tool::Antigravity, &first.id).unwrap();
        assert_eq!(m.runtime_secret(Tool::Antigravity, &first.id).unwrap(), Some(secret("renewed")));
        assert!(m.save_relogin_locked(Tool::Antigravity, &first.id, crate::login::LoginCredentials {
            secret: secret("wrong"), email: Some("another@example.test".into()), oauth: None,
        }).is_err());
        let same = m.save_relogin_locked(Tool::Antigravity, &first.id, crate::login::LoginCredentials {
            secret: secret("fresh"), email: first.email.clone(), oauth: None,
        }).unwrap();
        assert_eq!(same.id, first.id);
        assert!(m.pending_login(Tool::Antigravity, &first.id));
        assert_eq!(m.runtime_secret(Tool::Antigravity, &first.id).unwrap(), Some(secret("renewed")));
        m.switch_to(Tool::Antigravity, &first.id).unwrap();
        assert_eq!(m.runtime_secret(Tool::Antigravity, &first.id).unwrap(), Some(secret("fresh")));
        assert!(m.remove(Tool::Antigravity, &first.id).is_err());
        let saved = std::fs::read_to_string(&env.settings_path).unwrap();
        assert!(saved.contains("antigravity")); assert!(!saved.contains("access_token")); assert!(!saved.contains("refresh_token"));
        assert_eq!(AccountManager::with_env(env).profiles(Tool::Antigravity).len(), 2);
        m.restore_runtime(Tool::Antigravity, &first.id, None, None).unwrap();
        assert!(m.launch_environment(Tool::Antigravity).is_err());
        assert!(m.validate_launch_environment(Tool::Antigravity, &first_env).is_err());
        assert!(m.runtime_secret(Tool::Antigravity, &second.id).unwrap().is_some());
    }

    #[test]
    fn targeted_relogin_rejects_another_account_and_missing_identity_without_mutation() {
        for tool in Tool::ACCOUNTS {
            let d = tempfile::tempdir().unwrap();
            let (env, store) = Env::sandbox(d.path(), false);
            let m = AccountManager::with_env(env.clone());
            let old = if tool == Tool::Codex { fake_auth("same@example.test", "old") } else { claude_cred("old") };
            m.write_live(tool, &old).unwrap();
            if tool == Tool::Claude { set_claude_identity(&env, "same@example.test"); }
            let original = m.save_current(tool, "Work").unwrap();
            m.launch_environment(tool).unwrap();
            m.drain_events();
            let settings = std::fs::read(&env.settings_path).unwrap();
            for email in [Some("wrong@example.test".to_string()), None] {
                assert!(m.save_relogin_locked(tool, &original.id, crate::login::LoginCredentials { secret: "fresh".into(), email, oauth: None }).is_err());
                assert_eq!(m.profiles(tool), vec![original.clone()]);
                assert_eq!(store.get(&profile_service(tool), &original.id).unwrap(), Some(old.clone()));
                assert_eq!(m.runtime_secret(tool, &original.id).unwrap(), Some(old.clone()));
                assert_eq!(std::fs::read(&env.settings_path).unwrap(), settings);
                assert!(m.drain_events().is_empty());
            }
        }
    }

    #[test]
    fn removed_runtime_credentials_require_signin_but_expiry_and_probe_errors_do_not() {
        for tool in Tool::ACCOUNTS {
            let d = tempfile::tempdir().unwrap();
            let (env, _) = Env::sandbox(d.path(), false);
            let m = AccountManager::with_env(env.clone());
            let old = if tool == Tool::Codex { fake_auth("same@example.test", "old") } else { claude_cred("expired-but-refreshable") };
            m.write_live(tool, &old).unwrap();
            if tool == Tool::Claude { set_claude_identity(&env, "same@example.test"); }
            let original = m.save_current(tool, "Work").unwrap();
            m.launch_environment(tool).unwrap();
            m.set_usage(tool, &original.id, Usage::unavailable("network timeout"));
            m.check_profile_credentials();
            assert!(!m.login_required(tool, &original.id));
            std::fs::remove_file(m.runtime_dir(tool, &original.id).join(if tool == Tool::Claude { ".credentials.json" } else { "auth.json" })).unwrap();
            m.check_profile_credentials();
            assert!(m.login_required(tool, &original.id));
            m.save_relogin_locked(tool, &original.id, crate::login::LoginCredentials { secret: old, email: original.email.clone(), oauth: None }).unwrap();
            m.check_profile_credentials();
            assert!(!m.login_required(tool, &original.id), "staged credentials must expose Apply rather than ask for another login");
        }
    }

    #[test]
    fn imported_profile_storage_failure_rolls_back_profile_and_secret() {
        let d = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(d.path(), false);
        // A regular file as parent makes atomic settings persistence fail.
        let blocked = d.path().join("not-a-directory");
        std::fs::write(&blocked, b"fixture").unwrap();
        env.settings_path = blocked.join("accounts.json");
        let m = AccountManager::with_env(env);
        let error = m.save_credentials_locked(Tool::Codex, "Company", fake_auth("new@example.test", "new"), None, Some("new@example.test".into()), None, false);
        assert!(error.is_err());
        assert!(m.profiles(Tool::Codex).is_empty());
        assert!(m.active(Tool::Codex).is_none());
        assert!(store.is_empty());
        assert!(m.drain_events().is_empty());
    }

    #[test]
    fn browser_reauthentication_is_kept_until_explicit_apply_even_for_active_profile() {
        let d = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(d.path(), false);
        let m = AccountManager::with_env(env.clone());
        login_codex(&env, "same@example.test", "old");
        let profile = m.save_current(Tool::Codex, "Personal").unwrap();
        let fresh = fake_auth("same@example.test", "fresh");
        let imported = m.save_credentials_locked(Tool::Codex, "Personal", fresh.clone(), None, Some("same@example.test".into()), None, false).unwrap();
        assert_eq!(imported.id, profile.id);
        assert!(m.pending_login(Tool::Codex, &profile.id));
        m.sync_back(Tool::Codex).unwrap();
        assert_eq!(store.get(&profile_service(Tool::Codex), &profile.id).unwrap(), Some(fresh.clone()), "live token sync must not erase the new isolated login");
        assert_eq!(std::fs::read_to_string(codex::auth_path(&env.codex_home)).unwrap(), fake_auth("same@example.test", "old"));
        m.switch_to(Tool::Codex, &profile.id).unwrap();
        assert_eq!(std::fs::read_to_string(codex::auth_path(&env.codex_home)).unwrap(), fresh);
        assert!(!m.pending_login(Tool::Codex, &profile.id));
    }

    #[test]
    fn switch_syncs_back_rotated_tokens_then_restores_target() {
        let d = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(d.path(), true);
        let m = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "a@x.com", "a1");
        let a = m.save_current(Tool::Claude, "").unwrap();
        login_claude(&env, &store, "b@x.com", "b1");
        let b = m.save_current(Tool::Claude, "").unwrap();
        assert_eq!(b.label, "b");

        // B 로 쓰는 동안 토큰이 회전했다.
        store.set(claude::CLAUDE_SERVICE, "claude-code-user", &claude_cred("b2")).unwrap();
        m.switch_to(Tool::Claude, &a.id).unwrap();
        assert_eq!(store.get(&profile_service(Tool::Claude), &b.id).unwrap(), Some(claude_cred("b2")));
        assert_eq!(live_claude(&store), claude_cred("a1"));
        assert_eq!(store.get_by_service(claude::CLAUDE_SERVICE).unwrap().unwrap().1, "claude-code-user");
        let oa = claude::read_oauth_account(&env.claude_json_path()).unwrap().unwrap();
        assert_eq!(claude::oauth_email(&oa).as_deref(), Some("a@x.com"));
        let doc: Value = serde_json::from_slice(&std::fs::read(env.claude_json_path()).unwrap()).unwrap();
        assert_eq!(doc["numStartups"], 7);
        assert_eq!(m.active(Tool::Claude).as_deref(), Some(a.id.as_str()));

        // 다시 B 로: A 에서 회전한 토큰을 A 에 되돌려 쓰고 B 의 최신 토큰을 복원한다.
        store.set(claude::CLAUDE_SERVICE, "claude-code-user", &claude_cred("a3")).unwrap();
        m.switch_to(Tool::Claude, &b.id).unwrap();
        assert_eq!(store.get(&profile_service(Tool::Claude), &a.id).unwrap(), Some(claude_cred("a3")));
        assert_eq!(live_claude(&store), claude_cred("b2"));
    }

    #[test]
    fn sync_back_skips_when_logged_in_account_differs() {
        let d = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(d.path(), true);
        let m = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "a@x.com", "a1");
        let a = m.save_current(Tool::Claude, "").unwrap();
        // 저장하지 않은 C 계정으로 새로 로그인했다.
        login_claude(&env, &store, "c@x.com", "c1");
        m.sync_back(Tool::Claude).unwrap();
        assert_eq!(store.get(&profile_service(Tool::Claude), &a.id).unwrap(), Some(claude_cred("a1")));
    }

    #[test]
    fn claude_file_mode_uses_credentials_json() {
        let d = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(d.path(), false);
        let m = AccountManager::with_env(env.clone());
        let cred_path = env.claude_credentials_path();
        write_secret_atomic(&cred_path, claude_cred("a1").as_bytes()).unwrap();
        set_claude_identity(&env, "a@x.com");
        let a = m.save_current(Tool::Claude, "").unwrap();
        write_secret_atomic(&cred_path, claude_cred("b1").as_bytes()).unwrap();
        set_claude_identity(&env, "b@x.com");
        let b = m.save_current(Tool::Claude, "").unwrap();
        m.switch_to(Tool::Claude, &a.id).unwrap();
        assert_eq!(std::fs::read_to_string(&cred_path).unwrap(), claude_cred("a1"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&cred_path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(store.get_by_service(claude::CLAUDE_SERVICE).unwrap().is_none());
        assert_eq!(store.get(&profile_service(Tool::Claude), &b.id).unwrap(), Some(claude_cred("b1")));
    }

    #[test]
    fn codex_save_switch_swaps_auth_json() {
        let d = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(d.path(), true);
        let m = AccountManager::with_env(env.clone());
        let auth = codex::auth_path(&env.codex_home);
        login_codex(&env, "one@x.com", "o1");
        let one = m.save_current(Tool::Codex, "").unwrap();
        assert_eq!(one.email.as_deref(), Some("one@x.com"));
        login_codex(&env, "two@x.com", "t1");
        let two = m.save_current(Tool::Codex, "개인").unwrap();
        assert_eq!(two.label, "개인");

        login_codex(&env, "two@x.com", "t2");
        m.switch_to(Tool::Codex, &one.id).unwrap();
        assert_eq!(std::fs::read_to_string(&auth).unwrap(), fake_auth("one@x.com", "o1"));
        assert_eq!(store.get(&profile_service(Tool::Codex), &two.id).unwrap(), Some(fake_auth("two@x.com", "t2")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&auth).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::write(&auth, r#"{"OPENAI_API_KEY":"sk-test"}"#).unwrap();
        assert!(m.save_current(Tool::Codex, "").is_err());
    }

    #[test]
    fn remove_and_rename() {
        let d = tempfile::tempdir().unwrap();
        let (env, store) = Env::sandbox(d.path(), true);
        let m = AccountManager::with_env(env.clone());
        login_codex(&env, "one@x.com", "o1");
        let one = m.save_current(Tool::Codex, "").unwrap();
        login_codex(&env, "two@x.com", "t1");
        let two = m.save_current(Tool::Codex, "").unwrap();
        assert!(m.remove(Tool::Codex, &two.id).is_err());
        m.rename(Tool::Codex, &one.id, "  회사  ").unwrap();
        assert!(m.rename(Tool::Codex, &one.id, " ").is_err());
        assert_eq!(m.profiles(Tool::Codex)[0].label, "회사");
        m.remove(Tool::Codex, &one.id).unwrap();
        assert_eq!(store.get(&profile_service(Tool::Codex), &one.id).unwrap(), None);
        assert_eq!(m.profiles(Tool::Codex).len(), 1);

        let reloaded = AccountManager::with_env(env);
        assert_eq!(reloaded.profiles(Tool::Codex), m.profiles(Tool::Codex));
        assert_eq!(reloaded.active(Tool::Codex).as_deref(), Some(two.id.as_str()));
    }

    fn three_codex(d: &Path) -> (AccountManager, Vec<Profile>) {
        let (env, _store) = Env::sandbox(d, true);
        let m = AccountManager::with_env(env.clone());
        let ps: Vec<Profile> = ["a", "b", "c"]
            .iter()
            .map(|n| {
                login_codex(&env, &format!("{n}@x.com"), n);
                m.save_current(Tool::Codex, n).unwrap()
            })
            .collect();
        (m, ps)
    }

    #[test]
    fn next_with_headroom_round_robin_skips_exhausted() {
        let d = tempfile::tempdir().unwrap();
        let (m, ps) = three_codex(d.path());
        let now = now_unix();
        m.switch_to(Tool::Codex, &ps[0].id).unwrap();
        assert_eq!(m.next_with_headroom(Tool::Codex).unwrap().id, ps[1].id);

        m.set_usage(Tool::Codex, &ps[1].id, Usage { five_hour: Some((1.0, Some(now + 600))), seven_day: None, status: "allowed".into(), ..Default::default() });
        assert_eq!(m.next_with_headroom(Tool::Codex).unwrap().id, ps[2].id);

        m.switch_to(Tool::Codex, &ps[2].id).unwrap();
        assert_eq!(m.next_with_headroom(Tool::Codex).unwrap().id, ps[0].id);
        m.mark_limited(Tool::Codex, &ps[0].id);
        assert_eq!(m.next_with_headroom(Tool::Codex), None);

        // 창이 초기화된 계정은 다시 후보가 된다.
        m.set_usage(Tool::Codex, &ps[1].id, Usage { five_hour: Some((1.0, Some(now - 1))), seven_day: None, status: "allowed".into(), ..Default::default() });
        assert_eq!(m.next_with_headroom(Tool::Codex).unwrap().id, ps[1].id);
    }

    #[test]
    fn rotate_marks_active_and_switches() {
        let d = tempfile::tempdir().unwrap();
        let (m, ps) = three_codex(d.path());
        assert_eq!(m.active(Tool::Codex).as_deref(), Some(ps[2].id.as_str()));
        let next = m.rotate(Tool::Codex).unwrap().unwrap();
        assert_eq!(next.id, ps[0].id);
        let next = m.rotate(Tool::Codex).unwrap().unwrap();
        assert_eq!(next.id, ps[1].id);
        assert_eq!(m.rotate(Tool::Codex).unwrap(), None);
        let codex_auth = std::fs::read_to_string(codex::auth_path(&m.env().codex_home)).unwrap();
        assert_eq!(codex::auth_email(&codex_auth).as_deref(), Some("b@x.com"));
    }

    #[test]
    fn refresh_claude_uses_probe_per_profile() {
        let d = tempfile::tempdir().unwrap();
        let (mut env, store) = Env::sandbox(d.path(), true);
        env.probe = Arc::new(|tok: &str| {
            let util = if tok == "at-a1" { 0.25 } else { 1.0 };
            Ok(Usage { five_hour: Some((util, Some(4_000_000_000))), seven_day: Some((0.5, None)), status: "allowed".into(), ..Default::default() })
        });
        let m = AccountManager::with_env(env.clone());
        login_claude(&env, &store, "a@x.com", "a1");
        let a = m.save_current(Tool::Claude, "").unwrap();
        login_claude(&env, &store, "b@x.com", "b1");
        let b = m.save_current(Tool::Claude, "").unwrap();
        m.refresh_usage_blocking(Tool::Claude);
        assert_eq!(m.usage(Tool::Claude, &a.id).unwrap().five_hour.unwrap().0, 0.25);
        assert_eq!(m.usage(Tool::Claude, &b.id).unwrap().five_hour.unwrap().0, 1.0);
        assert_eq!(m.next_with_headroom(Tool::Claude).unwrap().id, a.id);
        m.switch_to(Tool::Claude, &a.id).unwrap();
        assert_eq!(m.next_with_headroom(Tool::Claude), None);
        assert_eq!(m.live_email(Tool::Claude), Some(Some("a@x.com".into())));
    }

    #[test]
    fn refresh_codex_attributes_rollout_to_active_after_switch() {
        let d = tempfile::tempdir().unwrap();
        let (m, ps) = three_codex(d.path());
        let day = m.env().codex_home.join("sessions/2099/01/01");
        std::fs::create_dir_all(&day).unwrap();
        let line = serde_json::json!({"timestamp": "2099-01-01T00:00:00Z", "type": "event_msg", "payload": {"type": "token_count", "rate_limits": {"primary": {"used_percent": 30.0, "window_minutes": 300, "resets_at": 4_200_000_000i64}, "secondary": {"used_percent": 70.0, "window_minutes": 10080, "resets_at": 4_200_000_000i64}, "plan_type": "plus"}}});
        std::fs::write(day.join("rollout-x.jsonl"), format!("{line}\n")).unwrap();
        m.refresh_usage_blocking(Tool::Codex);
        let u = m.usage(Tool::Codex, &ps[2].id).unwrap();
        assert_eq!(u.five_hour, Some((0.3, Some(4_200_000_000))));
        assert_eq!(u.seven_day.unwrap().0, 0.7);
        assert!(m.usage(Tool::Codex, &ps[0].id).is_none());
    }

    #[test]
    fn settings_persist_auto_rotate_and_order() {
        let d = tempfile::tempdir().unwrap();
        let (m, ps) = three_codex(d.path());
        m.set_auto_rotate(Tool::Codex, true);
        m.set_order(Tool::Codex, &[ps[2].id.clone(), ps[0].id.clone()]).unwrap();
        let r = AccountManager::with_env(m.env().clone());
        assert!(r.auto_rotate(Tool::Codex));
        assert!(!r.auto_rotate(Tool::Claude));
        let ids: Vec<String> = r.profiles(Tool::Codex).into_iter().map(|p| p.id).collect();
        assert_eq!(ids, vec![ps[2].id.clone(), ps[0].id.clone(), ps[1].id.clone()]);
    }
}
