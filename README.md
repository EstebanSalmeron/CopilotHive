# Copilot Hive

A Rust terminal UI (TUI) for running **multiple GitHub Copilot CLI sessions in parallel** and monitoring their agents, subagents, permissions, and AI Credits usage in real time.

It connects to Copilot over **ACP** ([Agent Client Protocol](https://docs.github.com/en/copilot/reference/copilot-cli-reference/acp-server), `copilot --acp --stdio`) for interactive control and reads `~/.copilot/session-state/<sessionId>/events.jsonl` to build the subagent hierarchy and usage metrics.

![Copilot Hive multi-project view](docs/assets/tui-overview.svg)

## Key features

- **Multi-project tabs:** open multiple repositories at once (from config or with the folder picker `o`), each with its own ACP session, independent prompt draft, and status indicator.
- **Fuzzy project jump (`/`):** type to filter open tabs by name or group and jump to one. Folders with no tab but with past Copilot sessions are listed too (marked `↺`); `Enter` opens the folder and its session history so you can resume a conversation.
- **Git branch per tab:** each tab shows `⎇ <branch>` (the info bar shows it for the active tab). Multi-project tabs show the shared branch, or `N branches` with `folder:branch` details in the info bar when they differ.
- **Project groups:** tag projects with an optional `group` in the config; the header lists every group (project count, `●` working, red `!` pending permission) and shows only the current group's tabs. Switch group with `{` / `}`; `Tab` and `Alt+1..9` move within the group.
- **Multi-project sessions (`g`):** pick any set of open projects (they appear under the `Custom Grouping` group, always the first one in the group row, even when empty; `G` opens the saved list directly; selecting the group with `{`/`}` while it has no open sessions shows the saved ones) (or a whole group with `g` inside the picker) and start one session that can access all of them. Started sessions are remembered in `~/.config/copilot-hive/sessions.toml` and can be reopened after a restart (`Tab` inside the picker).
- **Read-only code browser (`c`) & file finder (`Ctrl+P`):** a viewer in place of the sidebar (70% of the width, soft-wrapped; `w` toggles wrap) to browse the project's files. Identifiers with a known definition are underlined; click one to jump to it (click again to cycle through several, `Backspace`/right-click to go back). `Ctrl+P` fuzzy-finds a file across all folders of the session and opens it there. Definitions are indexed with text heuristics (no LSP).
- **Pull requests (`P`):** a GitHub-style view in the terminal, built on the [GitHub CLI](https://cli.github.com) (`gh auth login` first). It opens the current branch's PR (or lists the open ones, from every repository in the tab's folders, so workspaces and multi-project sessions work) with description and reviews, checks with live progress, files and diff, and a merge box: `t` toggles draft / ready for review, `m` merges with a method the repository allows. Both ask for confirmation, and a merge only goes through if the head is still the commit you were looking at.
- **SQL console (`D` / `/db`):** a Harlequin-style panel on the right: tables/views navigator (`/` fuzzy filter), multi-line SQL console, results table (horizontal scroll, `y` copies). Postgres and MySQL via the `psql`/`mysql` CLIs (Oracle not yet). Connections are per project (group sessions aggregate their members') in `~/.config/copilot-hive/databases.toml`, one per dev/test/prod with a green/yellow/red border; passwords go to the **macOS Keychain**. Each connection can start its own port-forward command (`d1`, `t3`, `salestool.sh`, …), stopped when you close the panel; prod asks before any write; `Ctrl+C` cancels. `/db [@conn] <question>` has the agent write the SQL from the schema and runs it if it is read-only.
- **Git view (`v`):** commit graph, changed files and diffs for the project; `b` inside it switches or creates branches (fuzzy picker, local or remote).
- **Kubernetes viewer (`K`):** right-hand panel with contexts/namespaces, Pods, Services, streaming logs and port-forwards. It requires `kubectl` on your `PATH`, uses an isolated `kubectl --context` and never modifies `~/.kube/config`.
- **Real-time dashboard:** sidebar panel (`d`) and full view (`s`) showing running agents, projects ordered by their last real session (a prompt; just opening one doesn't count) with its age, agents ordered by recent activity, a spinner on running subagents, grouped completed history, spend bars, assigned vs. actual models, and tool call activity.
- **Permissions & `/fleet`:** approve or deny requests (`y`/`n`/`a`), jump to the next blocked project with `!`, toggle *allow all* (`A`), or dispatch parallel subagents with `/fleet` (`f`).
- **Kamikaze mode** (Settings `S`, off by default): skips agent permission approvals. All sessions run with *allow all* and enabling it needs no confirmation. The SQL console guards stay: prod writes still ask for `y`, and `/db` still waits for you to review SQL that modifies data. Saved as `kamikaze` in `~/.config/copilot-hive/settings.toml`. Use at your own risk.
- **Usage & monthly budget:** live AI Credits (and USD estimate) per agent, per session, and month-to-date across all projects in the header.
- **Reusable local prompts (`p` / `Ctrl+S`):** shared prompt library stored locally in `~/.config/copilot-hive/prompts.toml`.
- **Models, subagents & MCP control:** switch model (`m`) and reasoning effort (`e`), pin required subagent models (`🔒`), enable/disable MCP servers per project (`M`), and resume past sessions (`H`).
- **Terminal tab status icon:** the window title is prefixed with an aggregate status over all tabs (❓ pending permission/question, 🧠 an agent working, 💤 idle), useful in terminals like Ghostty. A 🔔 is added next to it when phone notifications are on for the current tab.
- **Phone notifications (`N`):** per-tab toggle that pushes to your phone through ntfy when the tab's turn finishes or it asks a question / needs a permission (🔔 in the tab bar while enabled; state is not kept between runs). The first press starts a personal ntfy server in docker (`copilot-hive-ntfy`, port 8088, random private topic saved in `~/.config/copilot-hive/ntfy.json`) and shows the address and topic to subscribe to in the ntfy app; the phone must reach this machine (same Wi-Fi/Tailscale). Set `ntfy_url` in `projects.toml` to use an existing topic instead.
- **Sounds & intro:** an animated startup screen and notification sounds (agent done, permission/question, PR merged). Both can be turned off in Settings (`S`: *Sound*, *Skip intro*); start with `--no-sound` to mute a single run. Sounds work on macOS (`afplay`) and Linux (`paplay` or `aplay`) only.
- **Interactive tutorial (`t`):** a 10-page animated tour of the main features; it never opens by itself.
- **Mouse, themes & i18n:** independent pane focus and scrolling (`]`/`[` or mouse click/wheel), dark/light theme, and English/Spanish UI (`S`).

![Full subagents dashboard](docs/assets/dashboard-full.svg)

## Requirements

- **Rust** stable (2024 edition) — only to build from source.
- **GitHub Copilot CLI** (`copilot`) installed and authenticated in your `PATH` with ACP support (`copilot --acp --stdio`).
- Optional: `docker` for the built-in ntfy server (`N`), `gh` for the PR view, `kubectl` for the Kubernetes viewer, `psql`/`mysql` for the SQL console.
- TrueColor-capable terminal (minimum `60×20`; sidebar appears at `100+` columns).

## Install & run

No Rust needed — prebuilt binaries (macOS, Linux, Windows) are published on each release:

```bash
# macOS / Linux
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/EstebanSalmeron/CopilotHive/releases/latest/download/copilot-hive-installer.sh | sh
# Windows (PowerShell)
irm https://github.com/EstebanSalmeron/CopilotHive/releases/latest/download/copilot-hive-installer.ps1 | iex
```

On startup the TUI checks (via `curl`, silently on failure) whether a newer release exists and shows `U` in the bottom bar.

Releases are cut with `git tag vX.Y.Z && git push --tags` (workflow: `.github/workflows/release.yml`, generated by `dist generate`).

Updating: when a newer release exists the bottom bar shows `U update to vX.Y.Z`; press `U` (or run `copilot-hive update`) to run the release installer, then restart.

From source:

```bash
git clone https://github.com/EstebanSalmeron/CopilotHive.git
cd CopilotHive
cargo install --path .
```

Or run directly without installing:

```bash
cargo run --release -- tui
```

`copilot-hive tui` accepts `--config FILE`, `--here` (open the current directory as an extra tab; without a config, only that one) and `--no-sound`. Other subcommands: `copilot-hive update`, `copilot-hive mcp` and `copilot-hive spike` (the original ACP spike).

### Project configuration

By default it reads `~/.config/copilot-hive/projects.toml` (or `--config PATH`):

```toml
[[projects]]
name = "api-service"
path = "/path/to/api-service"

[[projects]]
name = "web-app"
path = "/path/to/web-app"
```

Add an optional `group` to organise many projects. Groups are ordered by first appearance; projects without a `group` form their own group, so existing configs behave as before:

```toml
[[projects]]
name = "customer-service"
path = "/path/to/customer-service"
group = "Core"
```

Other optional settings (see [`docs/config.example.toml`](docs/config.example.toml) for a commented template):

```toml
# Top level, before the first [[projects]]
lazy_start = false                # only start the focused tab's session; others start when first shown
# ntfy_url = "https://ntfy.sh/my-private-topic"  # optional: use this topic instead of the app's own docker ntfy server (`N`)
# db-user-key / db-password-key / secret-command may also be set here as defaults for every project

[[projects]]
name = "backend"
path = "/path/to/backend"
allow_all = false                 # start with all permissions approved (dangerous; default false)
model = "claude-sonnet-4.5"       # session model at startup
db-name = "backend"               # prefilled when adding a DB connection (`db_name` also works)
db-user-key = "db-{env}-user"     # keys read from the secret-command output; {env} = dev/test/prod
db-password-key = "db-{env}-password"
secret-command = "my-secret-cli get -format=json path/to/{env}-secret"

[projects.agent_models]           # required subagent models
explore = "claude-haiku-4.5"
```

- `lazy_start` is also a Settings (`S`) option; the saved setting takes precedence over the file.
- `agent_models` is written to `~/.copilot/settings.json`, so it applies to your whole user, not just this project. If two projects disagree, the last one wins.
- `secret-command` is a shell command that prints a JSON object containing the `db-user-key` and `db-password-key` entries. It runs on first use and again only if the database rejects the stored credentials; the values are kept in the macOS Keychain.

If the file does not exist, Copilot Hive opens in the current working directory. See [`docs/config.example.toml`](docs/config.example.toml) for a template.

### Database MCP (`copilot-hive mcp`)

A local MCP server over stdio that gives an agent **read-only** access to the databases configured in the DB panel (`databases.toml`). Tools: `list_connections`, `list_tables`, `describe_table`, `run_query`. Register it in your MCP config as `command = "copilot-hive"`, `args = ["mcp"]`; the project defaults to the one whose folder is the current directory.

- Resolves the connection from the project (`env` defaults to `dev`; the project's `db-name`, or the project name if unset, breaks ties).
- No dangling connections: every tool call opens its own client process and port-forward tunnel and closes both as soon as the query is done.
- Safety: one read-only statement per call, the DB session itself is read-only, 30 s timeout, row cap; prod is allowed (read-only).
- Credentials: Keychain. With `db-user-key`, `db-password-key` and `secret-command` set (top-level as defaults for every project, or per project; `{env}` expands to dev/test/prod), the first use runs the command through `sh -c`. It must print a JSON object on stdout (flat, or nested under `data`/`data.data`), and the two keys are read from it and stored in the Keychain. The command is only run again if the database rejects the login. Secrets are never printed or logged. The DB panel (`D`) uses the same settings and Keychain entries for those projects, so a connection works there without storing a password by hand.

Register it once in `~/.copilot/mcp-config.json` (the binary must be a release that includes `mcp`):

```json
{ "mcpServers": { "hive-db": { "type": "local", "command": "copilot-hive", "args": ["mcp"], "tools": ["*"] } } }
```

## Quick keybindings

| Key | Action |
|-----|--------|
| `Tab` / `Alt+1..9` | Switch project tab within the current group |
| `Alt+↑` / `Alt+↓` | Previous / next project in the sidebar order (all groups) |
| `}` / `{` | Next / previous group |
| `x` | Close the current tab (asks first if it is working; the last tab can't be closed) |
| `g` | Multi-project session: `/` fuzzy search, `Space` pick (first = `cwd`), `a` all, `g` whole group, `c` clear, `Enter` start (always asks for an alias first; empty = none), `n` alias, `Tab` saved sessions (`Enter` open, `r` alias, `d` twice to delete) · `G` opens the saved list directly |
| `Enter` / `i` | Compose prompt (`Alt+Enter` / `Ctrl+J` newline, `Ctrl+S` save prompt, `Ctrl+V` paste image on macOS) |
| `f` | Open prompt prefilled with `/fleet ` |
| `p` | Local saved prompts |
| `K` | Kubernetes viewer (contexts, Pods, Services, logs, port-forwards) |
| `t` | Interactive tutorial (in the pull request view, `t` toggles draft / ready instead) |
| `U` | Update to the latest release (when the bottom bar shows it) |
| `d` / `s` | Toggle sidebar dashboard / full subagents view |
| `c` | Read-only code browser (click a symbol → definition, `Backspace` back, `w` wrap, `Esc` close file) |
| `Ctrl+P` | Fuzzy-find a file in the session's projects and open it in the code browser |
| `D` | SQL console (`/db` too; `/db @name <question>` asks the agent for SQL on that connection) |
| `v` | Git view (commit graph, changed files, diffs); `b` inside it switches or creates branches |
| `P` | Pull requests: `↑↓`/`Enter` pick one · `1`/`2`/`3` conversation, checks, diff (file list + changes; `n`/`N` or click to change file) · `t` draft/ready · `m` merge · `r` refresh · `o` browser · `Esc` back |
| `]` / `[` | Cycle pane focus (or mouse click / scroll wheel) |
| `y` / `n` / `a` | Approve / deny / always approve permission (`!` jumps to next pending) |
| `m` / `e` | Change model / reasoning effort |
| `/` | Fuzzy-jump to an open project, or reopen a folder with past sessions (`↺`) and resume one |
| `H` / `o` | Session history / open folder in new tab |
| `N` | Toggle phone push (ntfy) when this tab's turn finishes or it needs a question/permission answer; the first press creates a personal ntfy server with docker and shows the address/topic to subscribe to in the ntfy app |
| `M` / `S` / `A` | MCP servers / settings (theme, language, startup project: first or most recent, sound, skip intro, kamikaze mode) / allow all |
| `?` / `q` | Help (in the selected language, English or Spanish) / quit |

### SQL console keys (`D` / `/db`)

| Where | Key | Action |
|-------|-----|--------|
| Anywhere | `Ctrl+C` | Cancel a connect in progress or a running query |
| Anywhere | `Esc` / `q` | Back / close the panel (closing stops the tunnel) |
| Connections | `Enter` · `a` · `d d` | Connect (starts the forward command) · add · delete |
| Tables | `/` · `Enter` · `r` · `x` | Fuzzy filter · open (`select … limit 100`) · refresh · disconnect |
| Console | `Enter` · `Alt+Enter`/`Ctrl+J` | Run · newline |
| Console | `↑↓` `PgUp/PgDn` wheel · `Ctrl+Y` · `Ctrl+L` | Move between lines · copy results/error · clear console |
| Results | `↑↓` `PgUp/PgDn` · `←→` · `y` | Scroll rows · scroll columns · copy as TSV |
| Any pane | `Tab` / `Shift+Tab` | Move between list, console and results |
| Prod | `y` | Confirm a non-read-only statement |
| Prompt | `/db <question>` | Agent writes the SQL on the only dev connection (picker if several) |
| Prompt | `/db @name <question>` · `@name:prod` · `@` | Use that connection / pin the env / open the picker |

Full keybinding reference in [`docs/tui-keys.md`](docs/tui-keys.md).

## Architecture & development

- `src/acp/`: minimal JSON-RPC over NDJSON client for `copilot --acp --stdio`.
- `src/events.rs` & `src/history.rs`: incremental `events.jsonl` reader for subagent trees, session history, and monthly usage.
- `src/ntfy.rs`: ntfy push notifications (local docker server or custom `ntfy_url`, published with `curl`).
- `src/db.rs`, `src/secrets.rs` & `src/mcp_server.rs`: DB clients, Keychain credentials and the read-only database MCP.
- `src/tui/`: `ratatui` interface (tabs, markdown, dashboard, code browser, git, pull requests, SQL console, Kubernetes viewer, modals, local prompts, MCP, settings, and the startup splash/tutorial).

Local checks:

```bash
cargo fmt --check
cargo clippy -- -D warnings
cargo test
```
