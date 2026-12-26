//! Claude Code·OpenAI Codex CLI 의 구독 계정 여러 개를 저장·전환하고 사용량을 보여 준다.
//!
//! Claude Code 자격증명은 macOS 키체인 항목 `Claude Code-credentials`, 그 밖의 OS 는
//! `~/.claude/.credentials.json`(0600)에 있다. Codex 는 `$CODEX_HOME/auth.json`(0600)이다.
//! 프로필 스냅샷은 macOS 키체인(그 밖의 OS 는 0600 파일)에 두고, 설정 파일에는 비밀값을 넣지 않는다.

pub mod antigravity;
pub mod claude;
mod claude_mcp;
pub mod extensions;
mod claude_refresh;
pub mod codex;
pub mod connection;
mod limit;
mod manager;
mod login;
mod usage_http;
mod antigravity_usage;
pub mod store;
mod ui;

pub use limit::{LimitHit, detect_limit};
pub use manager::{AccountManager, Env, HistoryState};
pub use ui::reset_outcome_text;
pub use login::LoginStatus;
pub use store::{CredentialStore, FileStore, MemoryStore, SecurityCli};
pub use ui::{AccountsEvent, accounts_settings_ui};

use serde::{Deserialize, Serialize};

pub use kiln_common::agents::Agent;

/// A coding agent. Saved and sent as its [`Tool::key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Claude,
    Codex,
    Antigravity,
    /// An agent run as installed: no saved accounts, usage or conversation sync.
    Other(Agent),
}

impl Serialize for Tool {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.key())
    }
}

impl<'de> Deserialize<'de> for Tool {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let key = String::deserialize(deserializer)?;
        Tool::from_key(&key).ok_or_else(|| serde::de::Error::custom(format!("unknown agent `{key}`")))
    }
}

impl Tool {
    /// Agents with a dedicated integration.
    pub const NATIVE: [Tool; 3] = [Tool::Claude, Tool::Codex, Tool::Antigravity];
    /// Providers with quota polling and cross-account conversation rotation.
    pub const ACCOUNTS: [Tool; 2] = [Tool::Claude, Tool::Codex];

    /// Every agent Kiln can start.
    pub fn every() -> impl Iterator<Item = Tool> {
        Self::NATIVE.into_iter().chain(Agent::ALL.iter().copied().map(Tool::Other))
    }

    pub fn from_key(key: &str) -> Option<Tool> {
        Self::NATIVE.into_iter().find(|tool| tool.key() == key).or_else(|| Agent::from_key(key).map(Tool::Other))
    }

    /// The agent whose foreground process is named `process`.
    pub fn from_process(process: &str) -> Option<Tool> {
        Self::NATIVE.into_iter().find(|tool| tool.program() == process).or_else(|| Agent::from_process(process).map(Tool::Other))
    }

    /// Whether Kiln saves and switches this tool's logins.
    pub fn has_accounts(self) -> bool {
        match self {
            Tool::Claude | Tool::Codex => true,
            Tool::Antigravity => cfg!(target_os = "macos"),
            Tool::Other(_) => false,
        }
    }

    pub fn supports_rotation(self) -> bool { Self::ACCOUNTS.contains(&self) }

    pub fn icon(self) -> kiln_common::icons::Icon {
        use kiln_common::icons::Icon;
        match self {
            Tool::Claude => Icon::Claude,
            Tool::Codex => Icon::Codex,
            Tool::Antigravity => Icon::Antigravity,
            Tool::Other(agent) => Icon::Agent(agent),
        }
    }

    /// Whether the conversation GUI talks to this agent over the Agent Client Protocol.
    pub fn speaks_acp(self) -> bool { matches!(self, Tool::Antigravity | Tool::Other(_)) }

    /// The executable name of the CLI.
    pub fn program(self) -> &'static str {
        match self {
            Tool::Claude => "claude",
            Tool::Codex => "codex",
            Tool::Antigravity => "agy",
            Tool::Other(agent) => agent.spec().program,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Tool::Claude => "claude",
            Tool::Codex => "codex",
            Tool::Antigravity => "antigravity",
            Tool::Other(agent) => agent.spec().key,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Tool::Claude => "Claude Code",
            Tool::Codex => "Codex",
            Tool::Antigravity => "Antigravity",
            Tool::Other(agent) => agent.spec().name,
        }
    }
}

/// 저장된 계정 하나. 비밀값은 들어 있지 않다.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub tool: Tool,
    pub label: String,
    pub email: Option<String>,
    pub added_unix: u64,
}

/// 사용량. 창마다 (사용률 0..1, 초기화 unix 초). `status` 는 `allowed`·`allowed_warning`·`rejected`
/// 같은 상태 값이거나, 조회 실패면 `unavailable: <이유>` 다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Usage {
    pub five_hour: Option<(f32, Option<i64>)>,
    pub seven_day: Option<(f32, Option<i64>)>,
    pub status: String,
    /// Claude extra-usage spend for the billing period.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<ExtraUsage>,
    /// Codex credit balance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits: Option<Credits>,
    /// Codex rate-limit reset credits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets: Option<ResetCredits>,
    /// Provider model groups, each with its own quota windows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<QuotaGroup>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaGroup { pub name: String, pub buckets: Vec<QuotaBucket> }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaBucket { pub window: String, pub used: Option<f32>, pub reset: Option<i64> }

/// The result of redeeming a Codex rate-limit reset credit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetOutcome {
    Reset,
    NothingToReset,
    NoCredit,
    AlreadyRedeemed,
}

/// Codex's account token usage: summary figures and daily totals, oldest first.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct UsageHistory {
    pub lifetime_tokens: Option<u64>,
    pub peak_daily_tokens: Option<u64>,
    pub current_streak_days: Option<u64>,
    pub longest_streak_days: Option<u64>,
    pub daily: Vec<(String, u64)>,
}

/// Claude extra-usage (overage) spend for the billing period, in minor units of `currency`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct ExtraUsage {
    pub enabled: bool,
    pub used: Option<f64>,
    pub limit: Option<f64>,
    pub currency: Option<String>,
}

/// Codex credits: whether the account has any, whether they are unlimited, and the balance
/// as Codex reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Credits {
    pub has_credits: bool,
    pub unlimited: bool,
    pub balance: Option<String>,
}

/// Codex rate-limit reset credits: how many are available and the nearest expiry (unix
/// seconds) when the details were read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct ResetCredits {
    pub available: u32,
    pub next_expiry: Option<i64>,
}

impl Usage {
    pub fn unavailable(reason: impl std::fmt::Display) -> Self {
        Usage { status: format!("unavailable: {reason}"), ..Default::default() }
    }

    pub fn is_unavailable(&self) -> bool {
        self.status.starts_with("unavailable")
    }

    /// 초기화 시각이 지난 창은 사용률 0 으로 본 창 값.
    pub fn effective(w: Option<(f32, Option<i64>)>, now_unix: i64) -> Option<(f32, Option<i64>)> {
        w.map(|(u, r)| if r.is_some_and(|r| r <= now_unix) { (0.0, r) } else { (u, r) })
    }

    /// 지금 이 계정의 한도가 소진된 상태인지.
    pub fn exhausted_at(&self, now_unix: i64) -> bool {
        let windows = [self.five_hour, self.seven_day];
        let full = windows.iter().any(|w| Usage::effective(*w, now_unix).is_some_and(|(u, _)| u >= 0.999));
        let resets: Vec<i64> = windows.iter().filter_map(|w| w.and_then(|(_, r)| r)).collect();
        let all_reset_passed = !resets.is_empty() && resets.iter().all(|r| *r <= now_unix);
        full || (self.status.starts_with("rejected") && !all_reset_passed)
    }
}

/// 새 계정 로그인에 쓰는 명령. 앱이 터미널에서 실행한 뒤 `save_current` 를 부른다.
pub fn login_command(tool: Tool) -> String {
    match tool {
        Tool::Claude => "claude auth login".to_string(),
        Tool::Codex => "codex login".to_string(),
        Tool::Antigravity => "agy".to_string(),
        Tool::Other(agent) => agent.spec().login.to_string(),
    }
}

/// 가장 최근 세션을 이어 가는 명령.
pub fn resume_command(tool: Tool) -> &'static str {
    match tool {
        Tool::Claude => "claude --continue",
        Tool::Codex => "codex resume --last",
        Tool::Antigravity => "agy -c",
        // Never reached: only agents with saved accounts are rotated and resumed.
        Tool::Other(agent) => agent.spec().program,
    }
}

/// Fixture credentials for tests of crates that use the account manager.
#[doc(hidden)]
pub mod test_support {
    /// A Codex `auth.json` for `email` with tokens named after `marker`.
    pub fn codex_auth(email: &str, marker: &str) -> String {
        use base64::Engine;
        let encode = |value: &serde_json::Value| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(value).unwrap_or_default());
        let id_token = format!("{}.{}.sig", encode(&serde_json::json!({"alg": "none"})), encode(&serde_json::json!({"email": email, "sub": marker})));
        serde_json::json!({
            "auth_mode": "chatgpt",
            "OPENAI_API_KEY": null,
            "tokens": {"id_token": id_token, "access_token": format!("access-{marker}"), "refresh_token": format!("refresh-{marker}"), "account_id": marker},
            "last_refresh": "2026-09-20T00:00:00Z",
        }).to_string()
    }
}

pub(crate) fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_saved_before_credit_figures_still_load_and_new_figures_round_trip() {
        let old: Usage = serde_json::from_str(r#"{"five_hour":[0.5,null],"seven_day":null,"status":"allowed"}"#).unwrap();
        assert_eq!(old, Usage { five_hour: Some((0.5, None)), status: "allowed".into(), ..Default::default() });
        assert_eq!(serde_json::to_value(&old).unwrap(), serde_json::json!({"five_hour": [0.5, null], "seven_day": null, "status": "allowed"}));
        let full = Usage {
            extra: Some(ExtraUsage { enabled: true, used: Some(10.0), limit: Some(50.0), currency: Some("USD".into()) }),
            credits: Some(Credits { has_credits: true, unlimited: false, balance: Some("120".into()) }),
            resets: Some(ResetCredits { available: 2, next_expiry: Some(1_800_000_000) }),
            ..old.clone()
        };
        assert_eq!(serde_json::from_value::<Usage>(serde_json::to_value(&full).unwrap()).unwrap(), full);
    }

    #[test]
    fn agents_are_saved_by_key() {
        for tool in Tool::every() {
            let saved = serde_json::to_value(tool).unwrap();
            assert_eq!(saved, tool.key());
            assert_eq!(serde_json::from_value::<Tool>(saved).unwrap(), tool);
            assert_eq!(Tool::from_process(tool.program()), Some(tool));
        }
        assert_eq!(serde_json::to_value(Tool::NATIVE).unwrap(), serde_json::json!(["claude", "codex", "antigravity"]));
        assert!(serde_json::from_value::<Tool>("unknown".into()).is_err());
    }

    #[test]
    fn exhausted_detection() {
        let now = 1_000_000;
        let full = Usage { five_hour: Some((1.0, Some(now + 60))), seven_day: Some((0.2, None)), status: "allowed".into(), ..Default::default() };
        assert!(full.exhausted_at(now));
        assert!(!full.exhausted_at(now + 61));
        let rejected = Usage { five_hour: Some((0.5, Some(now + 60))), seven_day: None, status: "rejected".into(), ..Default::default() };
        assert!(rejected.exhausted_at(now));
        assert!(!rejected.exhausted_at(now + 60));
        let rejected_no_reset = Usage { status: "rejected".into(), ..Default::default() };
        assert!(rejected_no_reset.exhausted_at(now));
        assert!(!Usage { status: "allowed_warning".into(), five_hour: Some((0.95, None)), seven_day: None, ..Default::default() }.exhausted_at(now));
        assert!(!Usage::unavailable("x").exhausted_at(now));
    }

    #[test]
    fn commands() {
        assert_eq!(resume_command(Tool::Claude), "claude --continue");
        assert_eq!(resume_command(Tool::Codex), "codex resume --last");
        assert_eq!(login_command(Tool::Codex), "codex login");
    }
}
