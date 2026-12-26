# Other coding agents

Kiln has dedicated integrations for Claude Code, Codex and Antigravity. It also runs the
agents below. Install the agent's own CLI and sign in to it; Kiln lists every one it finds
in **New Task**, the split menus, the agent request form and the command palette.

| Agent | Command | Conversation GUI | Request in a terminal |
| --- | --- | --- | --- |
| OpenCode | `opencode` | yes | yes |
| Gemini CLI | `gemini` | yes | yes |
| GitHub Copilot | `copilot` | yes | yes |
| Cursor | `cursor-agent` | yes | yes |
| Qwen Code | `qwen` | yes | yes |
| Kimi Code | `kimi` | yes | no |
| Goose | `goose` | yes | yes |
| Kiro | `kiro-cli` | yes | yes |
| Cline | `cline` | yes | yes |
| Kilo Code | `kilo` | yes | yes |
| Factory Droid | `droid` | yes | yes |
| Auggie | `auggie` | yes | yes |
| Grok Build | `grok` | yes | yes |
| Qoder | `qodercli` | yes | yes |
| Junie | `junie` | yes | no |
| Mistral Vibe | `vibe` | with `vibe-acp` | yes |
| Hermes Agent | `hermes` | yes, with its ACP extra | no |
| Pi | `pi` | with `pi-acp` | yes |
| Amp | `amp` | with `amp-acp` | no |
| Crush | `crush` | no | no |
| Aider | `aider` | no | no |
| OpenHands | `openhands` | no | no |

An agent opens in the view it supports. One without a conversation GUI opens in a terminal
and is marked **Terminal** in the menu. A request to an agent that takes none in a terminal
opens in the conversation GUI. Agents that take no request at all are left out of the
request form.

## How it works

The conversation GUI talks to these agents over the
[Agent Client Protocol](https://agentclientprotocol.com), version 1. Models, modes, slash
commands, tool calls and permission requests are the ones the agent reports. Kiln advertises
no file or terminal access of its own, so tools run inside the agent.

Kiln searches `PATH`, then the usual install folders of these CLIs, including Homebrew, npm,
pnpm, Bun, Cargo, Volta and nvm. A `goose` that is the database migration tool of the same
name is skipped.

If an agent needs a login, the conversation names the command to run. Sign in with it in a
terminal, then restart the conversation.

## What the dedicated integrations have in addition

- Saved accounts, usage and account rotation. Other agents use the login of their own CLI.
- Switching one conversation between the GUI and a terminal.
- Reopening a terminal panel in the same conversation. After a restart, the panel starts the
  agent again in its folder; use the agent's own command to resume.
- Conversation sync, CLI updates and the Kiln Remote mobile app.

## Adding an agent

Add a row to `crates/kiln-common/src/agents.rs` and its process name to `AGENT_PROCESSES` in
`crates/kiln-proto/src/lib.rs`. A test compares the two. Never change an existing `key`:
saved sessions store it.
