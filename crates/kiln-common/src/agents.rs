//! Coding agent CLIs that Kiln runs without a dedicated integration.
//!
//! Each row records how the CLI itself is started. Agents that speak the Agent Client
//! Protocol (<https://agentclientprotocol.com>) also open in the conversation GUI; their
//! arguments come from the protocol's registry. The others run in a terminal.

/// How an agent serves the Agent Client Protocol on stdio.
pub struct Acp {
    /// The executable, when it is not the CLI itself.
    pub program: Option<&'static str>,
    pub args: &'static [&'static str],
    /// Advertised sign-in methods that reuse a saved login without asking the user, in
    /// order of preference. Agents that list one require it before a session starts.
    pub saved_logins: &'static [&'static str],
}

pub struct Spec {
    /// Stable identifier in saved sessions; never rename one.
    pub key: &'static str,
    pub name: &'static str,
    pub program: &'static str,
    pub acp: Option<Acp>,
    /// Arguments placed before a first request in an interactive terminal session. `None`
    /// when the CLI takes no request there.
    pub request: Option<&'static [&'static str]>,
    /// The command that signs in.
    pub login: &'static str,
    /// Name and SVG source of the brand mark.
    pub mark: Option<(&'static str, &'static str)>,
}

const fn acp(args: &'static [&'static str]) -> Option<Acp> {
    Some(Acp { program: None, args, saved_logins: &[] })
}

const fn bridge(program: &'static str) -> Option<Acp> {
    Some(Acp { program: Some(program), args: &[], saved_logins: &[] })
}

macro_rules! mark {
    ($name:literal) => {
        Some(($name, include_str!(concat!("../assets/mark-", $name, ".svg"))))
    };
}

macro_rules! agents {
    ($($agent:ident { $($field:ident: $value:expr),* $(,)? })*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Agent { $($agent),* }

        impl Agent {
            pub const ALL: &'static [Agent] = &[$(Agent::$agent),*];

            pub fn spec(self) -> &'static Spec {
                match self {
                    $(Agent::$agent => {
                        static SPEC: Spec = Spec { $($field: $value),* };
                        &SPEC
                    })*
                }
            }
        }
    };
}

agents! {
    OpenCode { key: "opencode", name: "OpenCode", program: "opencode", acp: acp(&["acp"]), request: Some(&["--prompt"]), login: "opencode auth login", mark: mark!("opencode") }
    Gemini { key: "gemini", name: "Gemini CLI", program: "gemini", acp: acp(&["--acp"]), request: Some(&["--prompt-interactive"]), login: "gemini", mark: mark!("gemini-cli") }
    Copilot { key: "copilot", name: "GitHub Copilot", program: "copilot", acp: acp(&["--acp"]), request: Some(&["--interactive"]), login: "copilot login", mark: mark!("github-copilot") }
    Cursor { key: "cursor", name: "Cursor", program: "cursor-agent", acp: acp(&["acp"]), request: Some(&[]), login: "cursor-agent login", mark: mark!("cursor") }
    Qwen { key: "qwen", name: "Qwen Code", program: "qwen", acp: acp(&["--acp"]), request: Some(&["--prompt-interactive"]), login: "qwen", mark: mark!("qwen") }
    Kimi { key: "kimi", name: "Kimi Code", program: "kimi", acp: acp(&["acp"]), request: None, login: "kimi login", mark: mark!("kimi") }
    Goose { key: "goose", name: "Goose", program: "goose", acp: acp(&["acp"]), request: Some(&["run", "--interactive", "--text"]), login: "goose configure", mark: mark!("goose") }
    Kiro { key: "kiro", name: "Kiro", program: "kiro-cli", acp: acp(&["acp"]), request: Some(&["chat"]), login: "kiro-cli login", mark: mark!("kiro") }
    // A request on Cline's command line approves every tool unless told otherwise.
    Cline { key: "cline", name: "Cline", program: "cline", acp: acp(&["--acp"]), request: Some(&["--tui", "--auto-approve", "false"]), login: "cline auth", mark: mark!("cline") }
    Kilo { key: "kilo", name: "Kilo Code", program: "kilo", acp: acp(&["acp"]), request: Some(&["--prompt"]), login: "kilo auth login", mark: mark!("kilo") }
    Droid { key: "droid", name: "Factory Droid", program: "droid", acp: acp(&["exec", "--output-format", "acp-daemon"]), request: Some(&[]), login: "droid", mark: None }
    Auggie { key: "auggie", name: "Auggie", program: "auggie", acp: acp(&["--acp"]), request: Some(&[]), login: "auggie auth login", mark: None }
    Grok { key: "grok", name: "Grok Build", program: "grok", acp: Some(Acp { program: None, args: &["agent", "stdio"], saved_logins: &["xai.api_key", "cached_token"] }), request: Some(&[]), login: "grok login", mark: mark!("grok") }
    Qoder { key: "qoder", name: "Qoder", program: "qodercli", acp: acp(&["--acp"]), request: Some(&["--prompt-interactive"]), login: "qodercli login", mark: mark!("qoder") }
    Junie { key: "junie", name: "Junie", program: "junie", acp: acp(&["--acp=true"]), request: None, login: "junie", mark: mark!("junie") }
    Vibe { key: "vibe", name: "Mistral Vibe", program: "vibe", acp: bridge("vibe-acp"), request: Some(&[]), login: "vibe --setup", mark: mark!("mistral") }
    Hermes { key: "hermes", name: "Hermes Agent", program: "hermes", acp: acp(&["acp"]), request: None, login: "hermes setup", mark: mark!("hermes") }
    Pi { key: "pi", name: "Pi", program: "pi", acp: bridge("pi-acp"), request: Some(&[]), login: "pi", mark: None }
    Amp { key: "amp", name: "Amp", program: "amp", acp: bridge("amp-acp"), request: None, login: "amp login", mark: mark!("amp") }
    Crush { key: "crush", name: "Crush", program: "crush", acp: None, request: None, login: "crush login", mark: None }
    Aider { key: "aider", name: "Aider", program: "aider", acp: None, request: None, login: "aider", mark: None }
    OpenHands { key: "openhands", name: "OpenHands", program: "openhands", acp: None, request: None, login: "openhands", mark: None }
}

impl Agent {
    pub fn from_key(key: &str) -> Option<Agent> {
        Self::ALL.iter().copied().find(|agent| agent.spec().key == key)
    }

    /// The agent whose foreground process is named `process`.
    pub fn from_process(process: &str) -> Option<Agent> {
        // Kiro's launcher runs the conversation in this second executable.
        if process == "kiro-cli-chat" {
            return Some(Agent::Kiro);
        }
        Self::ALL.iter().copied().find(|agent| agent.spec().program == process)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_unique_and_resolve_back() {
        let mut names = std::collections::HashSet::new();
        for &agent in Agent::ALL {
            let spec = agent.spec();
            assert_eq!(Agent::from_key(spec.key), Some(agent));
            assert_eq!(Agent::from_process(spec.program), Some(agent));
            assert!(!spec.login.is_empty());
            for name in [spec.key, spec.name] {
                assert!(names.insert((name == spec.key, name)), "{name} is used twice");
            }
            assert!(!["claude", "codex", "antigravity"].contains(&spec.key));
        }
        assert_eq!(Agent::from_process("zsh"), None);
    }
}
