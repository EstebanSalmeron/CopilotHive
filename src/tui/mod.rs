//! Tabbed terminal UI: one ACP session per project, live agent monitoring, token usage.
/// `format!` choosing the Spanish or English template by current UI language.
macro_rules! tr_fmt {
    ($es:literal, $en:literal $(, $a:expr)* $(,)?) => {
        if crate::tui::settings::is_en() { format!($en $(, $a)*) } else { format!($es $(, $a)*) }
    };
}

mod branch;
mod clipboard;
mod code;
mod dashboard;
mod dbpanel;
mod elicit;
mod finder;
mod git;
mod gitbranch;
mod history;
mod input;
mod jump;
mod k8s;
mod markdown;
mod mcp;
mod modals;
mod multi;
mod open;
mod pr;
mod prompts;
mod rootpick;
mod session;
mod settings;
mod splash;
mod syntax;
mod theme;
mod tour;
mod widgets;

use crate::acp::{self, ConfigOpt, Ctl, Elicit, Perm, Update};
use crate::agents::{self, AgentDef};
use crate::config::Project;
use crate::events::{Status, Tree};
use anyhow::{Context, Result, bail};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event as Term, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::SetTitle;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use session::{new_tab, spawn_tab, start_tab};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

type Tx = UnboundedSender<(usize, Msg)>;

enum Msg {
    Update(Update),
    Perm(Perm),
    Elicit(Elicit),
    Lines(Vec<String>),
    Ready,
    Session(String),
    Done(String),
    Warn(String),
    NewVersion(String),
    Updated(Result<(), String>),
    Ntfy(Result<crate::ntfy::Server, String>),
    Failed(String),
    History(history::Loaded),
    Open(open::Loaded),
    Git(git::Loaded),
    Pr(pr::Loaded),
    MonthUsage(HashMap<String, u64>),
    LastPrompts(HashMap<String, String>),
}

#[derive(PartialEq, Clone, Copy, Debug)]
enum ToolState {
    Running,
    Ok,
    Failed,
}

enum Item {
    User(String),
    /// Markdown; consecutive chunks are appended.
    Agent(String),
    Tool {
        id: String,
        title: String,
        kind: String,
        state: ToolState,
    },
    Note(String),
}

enum Life {
    /// Lazy start: the session has not been launched yet.
    Idle,
    Starting,
    Ready,
    Failed(String),
}

/// Scroll position as rows above the bottom; 0 follows new output.
#[derive(Default)]
struct Scroll {
    off: usize,
    unseen: bool,
    last_total: usize,
    height: usize,
}

impl Scroll {
    /// Called on every draw with the current row count and viewport height.
    fn sync(&mut self, total: usize, height: usize) {
        if self.off > 0 && total > self.last_total {
            self.off += total - self.last_total;
            self.unseen = true;
        }
        self.last_total = total;
        self.height = height;
        self.off = self.off.min(total.saturating_sub(height));
        if self.off == 0 {
            self.unseen = false;
        }
    }

    fn up(&mut self, n: usize) {
        self.off = self.off.saturating_add(n);
    }

    fn down(&mut self, n: usize) {
        self.off = self.off.saturating_sub(n);
    }

    fn page(&self) -> usize {
        self.height.saturating_sub(1).max(1)
    }
}

struct Cache {
    width: usize,
    rev: u64,
    theme: u8,
    lines: Vec<Line<'static>>,
}

struct Tab {
    /// Stable id: messages from tasks carry it, tab positions shift on close.
    id: usize,
    /// Aborted on drop so closing the tab kills the session task and its copilot child.
    task: Option<tokio::task::AbortHandle>,
    name: String,
    cwd: String,
    /// `(folder, branch)` for `cwd` and each extra dir inside a git repo, refreshed about once a second.
    branches: Vec<(String, String)>,
    sid: Option<String>,
    /// ISO timestamp of the last user prompt in this project (opened-only sessions don't count).
    last_session: Option<String>,
    items: Vec<Item>,
    rev: u64,
    cache: Option<Cache>,
    tree: Tree,
    perm: Option<Perm>,
    elicit: Option<elicit::Prompt>,
    /// Context window usage from ACP `usage_update`: (used, size).
    ctx: Option<(u64, u64)>,
    life: Life,
    busy: bool,
    editor: input::Editor,
    typing: bool,
    scroll: Scroll,
    /// Transcript text selection: inner rect, rendered rows and (anchor, cursor) in (col, row).
    view: Rect,
    view_text: Vec<Vec<String>>,
    sel: Option<((u16, u16), (u16, u16))>,
    sub_scroll: SideScroll,
    mcp_scroll: SideScroll,
    prompts: UnboundedSender<(String, Vec<String>)>,
    /// Base64 PNGs pasted into the draft, sent with the next prompt.
    images: Vec<String>,
    ctl: UnboundedSender<Ctl>,
    /// ACP session config options (model, reasoning_effort, allow_all...).
    config: Vec<ConfigOpt>,
    /// Auto-approve every permission request (mirrors the ACP `allow_all` option).
    allow_all: bool,
    /// Push a phone notification (ntfy) when a turn finishes; toggled with `N`.
    notify: bool,
    /// `allow_all` from the projects config; survives turning kamikaze mode off.
    config_allow_all: bool,
    defs: Vec<AgentDef>,
    /// Mandatory models from the Copilot user settings (`subagents.agents.<name>.model`).
    assigned: HashMap<String, String>,
    /// Selected row of the full dashboard, by agent name so it survives re-sorting.
    dash_sel: Option<String>,
    /// MCP servers the session was started with, and whether each is enabled.
    mcp: Vec<(mcp::Server, bool)>,
    /// Project group; tabs without one form their own implicit group.
    group: Option<String>,
    /// Extra directories the session may access (`copilot --add-dir`); empty for single projects.
    extra_dirs: Vec<String>,
    /// Set while a lazy tab has not started its session yet.
    pending: Option<session::Pending>,
    /// Read-only code browser shown in place of the sidebar.
    code: Option<code::Browser>,
    db: Option<dbpanel::Panel>,
    /// A `/db <question>` prompt is in flight; its SQL reply goes to the DB console.
    db_wait: bool,
    k8s: Option<k8s::Panel>,
    k8s_mem: k8s::Memory,
}

impl Drop for Tab {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

impl Tab {
    /// Compact branch label for the tab bar: the branch if every folder shares it, else a count.
    fn branch_label(&self) -> Option<String> {
        let (_, first) = self.branches.first()?;
        if self.branches.iter().all(|(_, b)| b == first) {
            Some(first.clone())
        } else {
            let mut distinct: Vec<&String> = self.branches.iter().map(|(_, b)| b).collect();
            distinct.sort();
            distinct.dedup();
            Some(tr_fmt!("{} ramas", "{} branches", distinct.len()))
        }
    }

    /// Full branch text for the info bar: one branch, or `folder:branch` per folder in multi sessions.
    fn branch_detail(&self) -> Option<String> {
        match self.branches.as_slice() {
            [] => None,
            [(_, b)] => Some(b.clone()),
            all => Some(
                all.iter()
                    .map(|(d, b)| format!("{d}:{b}"))
                    .collect::<Vec<_>>()
                    .join("  "),
            ),
        }
    }

    fn new(
        name: String,
        prompts: UnboundedSender<(String, Vec<String>)>,
        ctl: UnboundedSender<Ctl>,
        defs: Vec<AgentDef>,
        assigned: HashMap<String, String>,
    ) -> Self {
        Tab {
            id: 0,
            task: None,
            name,
            cwd: String::new(),
            branches: vec![],
            sid: None,
            last_session: None,
            items: vec![],
            rev: 0,
            cache: None,
            tree: Tree::default(),
            perm: None,
            elicit: None,
            ctx: None,
            life: Life::Starting,
            busy: false,
            editor: input::Editor::default(),
            typing: false,
            scroll: Scroll::default(),
            view: Rect::default(),
            view_text: Vec::new(),
            sel: None,
            sub_scroll: SideScroll::default(),
            mcp_scroll: SideScroll::default(),
            prompts,
            images: vec![],
            ctl,
            config: vec![],
            allow_all: false,
            notify: false,
            config_allow_all: false,
            defs,
            assigned,
            dash_sel: None,
            mcp: vec![],
            group: None,
            extra_dirs: vec![],
            pending: None,
            code: None,
            db: None,
            db_wait: false,
            k8s: None,
            k8s_mem: k8s::Memory::default(),
        }
    }

    fn close_k8s(&mut self) {
        if let Some(k) = self.k8s.take() {
            self.k8s_mem = k.memory();
        }
    }

    fn config_opt(&self, id: &str) -> Option<&ConfigOpt> {
        self.config.iter().find(|o| o.id == id)
    }

    /// Observed model id, falling back to the ACP config value.
    fn model(&self) -> Option<&str> {
        self.tree
            .model()
            .or_else(|| self.config_opt("model").map(|o| o.current.as_str()))
    }

    fn set_config(&self, id: &str, value: &str) {
        let _ = self.ctl.send(Ctl::SetConfig {
            id: id.into(),
            value: value.into(),
        });
    }

    fn set_allow_all(&mut self, on: bool) {
        self.allow_all = on;
        self.set_config("allow_all", if on { "on" } else { "off" });
        if on {
            self.answer(acp::approve_option);
        }
    }

    fn working(&self) -> bool {
        !matches!(self.life, Life::Failed(_))
            && (self.busy
                || self
                    .tree
                    .agents
                    .first()
                    .is_some_and(|a| a.id.is_none() && a.status == Status::Running))
    }

    fn push(&mut self, item: Item) {
        self.items.push(item);
        self.rev += 1;
    }

    fn on_update(&mut self, u: Update) {
        match u {
            Update::Text(s) => {
                self.rev += 1;
                match self.items.last_mut() {
                    Some(Item::Agent(t)) => t.push_str(&s),
                    _ => self.items.push(Item::Agent(s)),
                }
            }
            Update::User(s) => {
                self.rev += 1;
                match self.items.last_mut() {
                    Some(Item::User(t)) => t.push_str(&s),
                    _ => self.items.push(Item::User(s)),
                }
            }
            Update::Usage { used, size } => self.ctx = Some((used, size)),
            Update::Config(opts) => {
                if let Some(o) = opts.iter().find(|o| o.id == "allow_all") {
                    self.allow_all = o.current == "on" || settings::kamikaze();
                }
                self.config = opts;
            }
            Update::Tool {
                id,
                title,
                kind,
                status,
            } => {
                let state = match status.as_deref() {
                    Some("completed") => Some(ToolState::Ok),
                    Some("failed") => Some(ToolState::Failed),
                    Some(_) => Some(ToolState::Running),
                    None => None,
                };
                self.rev += 1;
                let found = self.items.iter_mut().find_map(|i| match i {
                    Item::Tool {
                        id: i,
                        title,
                        kind,
                        state,
                    } if *i == id => Some((title, kind, state)),
                    _ => None,
                });
                match found {
                    Some((t, k, s)) => {
                        if let Some(x) = title {
                            *t = x;
                        }
                        if let Some(x) = kind {
                            *k = x;
                        }
                        *s = state.unwrap_or(*s);
                    }
                    None => self.items.push(Item::Tool {
                        title: title.unwrap_or_else(|| "tool".into()),
                        kind: kind.unwrap_or_default(),
                        state: state.unwrap_or(ToolState::Running),
                        id,
                    }),
                }
            }
        }
    }

    fn send_prompt(&mut self) {
        let text = self.editor.text.trim().to_string();
        if text.is_empty() && self.images.is_empty() {
            return;
        }
        let n = self.images.len();
        if self
            .prompts
            .send((text.clone(), self.images.clone()))
            .is_ok()
        {
            self.editor.take();
            self.images.clear();
            let shown = match (text.is_empty(), n) {
                (_, 0) => text,
                (true, n) => format!("📎 ×{n}"),
                (false, n) => format!("📎 ×{n} {text}"),
            };
            self.push(Item::User(shown));
            self.busy = true;
            self.scroll.off = 0;
        } else {
            self.push(Item::Note(
                settings::tr(
                    "la sesión no está disponible; el borrador se conserva",
                    "session unavailable; draft kept",
                )
                .into(),
            ));
        }
    }

    /// Sends `full` to the agent but shows only `shown` in the transcript.
    fn send_hidden(&mut self, shown: String, full: String) -> bool {
        if self.prompts.send((full, vec![])).is_err() {
            return false;
        }
        self.push(Item::User(shown));
        self.busy = true;
        self.scroll.off = 0;
        true
    }

    /// Sends a push notification for this tab when they are enabled (`N`).
    fn push_notify(&self, what: &str) {
        if self.notify
            && let Some(url) = crate::ntfy::url()
        {
            crate::ntfy::publish(&url, &format!("{} {what}", self.name));
        }
    }

    fn needs_attention(&self) -> bool {
        self.perm.is_some() || self.elicit.is_some()
    }

    fn cancel_turn(&mut self) {
        if self.working() {
            // Dropping pending requests replies "cancelled" so the request loop can continue.
            self.perm = None;
            self.elicit = None;
            let _ = self.ctl.send(Ctl::Cancel);
        }
    }

    fn answer(&mut self, pick: for<'a> fn(&'a serde_json::Value) -> Option<&'a str>) {
        if let Some(p) = self.perm.take() {
            let _ = p.reply.send(pick(&p.params).map(str::to_string));
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Dash {
    Side,
    Full,
    Hidden,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Pane {
    #[default]
    Transcript,
    Dashboard,
    Subagents,
    Mcp,
    Code,
    Db,
    K8s,
}

/// Top-down scroll state for a sidebar box (0 = top).
#[derive(Default, Clone, Copy)]
struct SideScroll {
    off: usize,
    max: usize,
    height: usize,
    /// `(start, len)` of a line range to bring into view on the next draw.
    want: Option<(usize, usize)>,
}

impl SideScroll {
    fn sync(&mut self, total: usize, height: usize) {
        self.height = height;
        self.max = total.saturating_sub(height);
        self.off = self.off.min(self.max);
    }

    fn reveal(&mut self, start: usize, len: usize) {
        if start < self.off {
            self.off = start;
        } else if start + len > self.off + self.height {
            self.off = (start + len).saturating_sub(self.height).min(start);
        }
        self.off = self.off.min(self.max);
    }

    fn up(&mut self, n: usize) {
        self.off = self.off.saturating_sub(n);
    }

    fn down(&mut self, n: usize) {
        self.off = self.off.saturating_add(n).min(self.max);
    }

    fn page(&self) -> usize {
        self.height.saturating_sub(1).max(1)
    }
}

#[derive(PartialEq)]
enum Confirm {
    Quit,
    AllowAll,
    CloseTab,
    Clear,
    Restart,
    CancelTurn,
}

enum SelTarget {
    Config(String),
    AgentModel(String),
}

struct Selector {
    title: String,
    target: SelTarget,
    /// (value, label)
    items: Vec<(String, String)>,
    sel: usize,
}

pub struct App {
    /// Project name -> configured `db-name`, prefilled in the DB connection form.
    db_names: HashMap<String, String>,
    db_keys: HashMap<String, crate::secrets::Keys>,
    /// Newer release tag found at startup (`U` installs it).
    new_version: Option<String>,
    updating: bool,
    tabs: Vec<Tab>,
    next_id: usize,
    current: usize,
    /// Ids of the tabs, most recently shown first (for the `r` list).
    recent: Vec<usize>,
    dash: Dash,
    focus: Pane,
    dash_scroll: SideScroll,
    /// Tab id to leave once the past-session scan finishes, if still shown (setting `open_recent`).
    pick_recent: Option<usize>,
    panes: Vec<(Pane, Rect)>,
    help: bool,
    tour: Option<tour::Tour>,
    confirm: Option<Confirm>,
    selector: Option<Selector>,
    history: Option<history::History>,
    open: Option<open::Browser>,
    git: Option<git::View>,
    pr: Option<pr::View>,
    settings: Option<settings::Menu>,
    mcp: Option<mcp::Menu>,
    multi: Option<multi::Picker>,
    jump: Option<jump::Jump>,
    finder: Option<finder::Finder>,
    root_pick: Option<rootpick::RootPicker>,
    /// Tab that was current when the (empty) custom group was selected; see `custom_empty`.
    empty_view: Option<usize>,
    /// Number of sessions in sessions.toml, shown on the custom group chip.
    pub(super) saved_n: usize,
    prompts: Option<prompts::Menu>,
    k8s_forwards: k8s::Forwards,
    month_label: String,
    month_sessions: HashMap<String, u64>,
    month_loaded: bool,
    tx: Tx,
    ntfy_starting: bool,
    tick: u64,
}

impl App {
    pub(super) fn month_credits(&self) -> f64 {
        self.month_sessions
            .values()
            .copied()
            .fold(0u64, u64::saturating_add) as f64
            / 1e9
    }

    fn record_month(&mut self, sid: String, n: u64) {
        if n > 0 {
            self.month_sessions
                .entry(sid)
                .and_modify(|v| *v = (*v).max(n))
                .or_insert(n);
        }
    }

    fn on_msg(&mut self, id: usize, m: Msg) {
        match m {
            Msg::NewVersion(tag) => {
                self.new_version = Some(tag);
            }
            Msg::Updated(r) => {
                self.updating = false;
                let text = match r {
                    Ok(()) => settings::tr(
                        "actualizado: reinicia copilot-hive para usar la nueva versión",
                        "updated: restart copilot-hive to use the new version",
                    )
                    .to_string(),
                    Err(e) => format!(
                        "{}: {e}",
                        settings::tr("fallo al actualizar", "update failed")
                    ),
                };
                if let Some(t) = self.tabs.get_mut(self.current) {
                    t.push(Item::Note(text));
                }
            }
            Msg::Ntfy(r) => self.on_ntfy_ready(id, r),
            m => self.on_msg_tab(id, m),
        }
    }

    fn on_msg_tab(&mut self, id: usize, m: Msg) {
        if let Msg::MonthUsage(map) = m {
            for (sid, n) in map {
                self.record_month(sid, n);
            }
            self.month_loaded = true;
            return;
        }
        if let Msg::LastPrompts(map) = m {
            for t in &mut self.tabs {
                if let Some(ts) = map
                    .get(&t.cwd)
                    .filter(|ts| Some(*ts) > t.last_session.as_ref())
                {
                    t.last_session = Some(ts.clone());
                }
            }
            if let Some(id) = self.pick_recent.take()
                && self.tabs[self.current].id == id
                && let Some(i) = widgets::sidebar_order(self)
                    .into_iter()
                    .find(|&i| self.tabs[i].last_session.is_some())
            {
                self.current = i;
                self.empty_view = None;
                self.track_current();
            }
            return;
        }
        if let Msg::History(ev) = m {
            if let Some(h) = &mut self.history {
                h.on_loaded(ev);
            }
            return;
        }
        if let Msg::Open(ev) = m {
            if let Some(o) = &mut self.open {
                o.on_loaded(ev);
            }
            return;
        }
        if let Msg::Git(ev) = m {
            let act = self
                .git
                .as_mut()
                .map_or(git::Action::None, |g| g.on_loaded(ev));
            self.handle_git_action(act);
            return;
        }
        if let Msg::Pr(ev) = m {
            if pr::is_merged(&ev) {
                splash::play_sfx(splash::Sfx::Merged);
            }
            if let Some(note) = pr::done_note(&ev)
                && let Some(t) = self.tabs.iter_mut().find(|t| t.id == id)
            {
                t.push(Item::Note(note));
            }
            let act = self
                .pr
                .as_mut()
                .map_or(pr::Action::None, |p| p.on_loaded(ev));
            self.handle_pr_action(act);
            return;
        }
        // Late messages from a closed tab find no id and are dropped.
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return;
        };
        match m {
            Msg::Update(u) => t.on_update(u),
            Msg::Perm(p) if t.allow_all || settings::kamikaze() => {
                let title = p.params["toolCall"]["title"].as_str().unwrap_or("tool");
                let note = tr_fmt!(
                    "↯ auto-aprobado (allow all): {title}",
                    "↯ auto-approved (allow all): {title}"
                );
                let _ = p
                    .reply
                    .send(acp::approve_option(&p.params).map(str::to_string));
                t.push(Item::Note(note));
            }
            Msg::Perm(p) => {
                t.perm = Some(p);
                splash::play_sfx(splash::Sfx::Question);
                t.push_notify("needs permission");
            }
            Msg::Elicit(e) => {
                t.elicit = Some(elicit::Prompt::new(e));
                splash::play_sfx(splash::Sfx::Question);
                t.push_notify("has a question");
            }
            Msg::Lines(ls) => {
                ls.iter().for_each(|l| t.tree.apply(l));
                if t.tree.last_prompt > t.last_session {
                    t.last_session.clone_from(&t.tree.last_prompt);
                }
                if let Some(sid) = t.sid.clone() {
                    let n = t.tree.month_nano_aiu;
                    self.record_month(sid, n);
                }
            }
            Msg::Ready => t.life = Life::Ready,
            Msg::Session(s) => {
                let n = t.tree.month_nano_aiu;
                t.sid = Some(s.clone());
                self.record_month(s, n);
            }
            Msg::Done(reason) => {
                if std::mem::take(&mut t.db_wait)
                    && reason != "cancelled"
                    && let Some(d) = &mut t.db
                {
                    let sql = t.items.iter().rev().find_map(|i| match i {
                        Item::Agent(a) => crate::db::extract_sql(a),
                        _ => None,
                    });
                    match sql {
                        Some(sql) => d.suggest(&sql),
                        None => d.note_error("the agent did not return a SQL block"),
                    }
                }
                t.busy = false;
                t.perm = None;
                t.elicit = None;
                if reason != "cancelled" {
                    splash::play_sfx(splash::Sfx::Done);
                    t.push_notify("finished");
                }
                if reason == "cancelled" {
                    t.push(Item::Note(
                        settings::tr("turno cancelado", "turn cancelled").into(),
                    ));
                }
            }
            Msg::Warn(w) => t.push(Item::Note(w)),
            Msg::Failed(e) => {
                t.life = Life::Failed(e);
                t.busy = false;
                t.perm = None;
                t.elicit = None;
            }
            Msg::History(_)
            | Msg::Open(_)
            | Msg::Git(_)
            | Msg::Pr(_)
            | Msg::MonthUsage(_)
            | Msg::LastPrompts(_)
            | Msg::NewVersion(_)
            | Msg::Updated(_)
            | Msg::Ntfy(_) => {}
        }
    }

    fn animating(&self) -> bool {
        self.git.as_ref().is_some_and(git::View::loading)
            || self.pr.as_ref().is_some_and(pr::View::loading)
            || self.finder.as_ref().is_some_and(finder::Finder::loading)
            || self.tabs[self.current]
                .code
                .as_ref()
                .is_some_and(code::Browser::indexing)
            || self.tabs[self.current]
                .db
                .as_ref()
                .is_some_and(dbpanel::Panel::busy)
            || self.tabs[self.current]
                .k8s
                .as_ref()
                .is_some_and(k8s::Panel::busy)
            || self
                .tabs
                .iter()
                .any(|t| t.needs_attention() || t.working() || matches!(t.life, Life::Starting))
    }

    /// Terminal title with a status icon aggregated over all tabs, so the host terminal's
    /// tab (e.g. Ghostty) shows whether this hive needs attention, is working, or is idle.
    fn window_title(&self) -> String {
        let icon = if self.tabs.iter().any(Tab::needs_attention) {
            "❓"
        } else if self.tabs.iter().any(Tab::working) {
            "🧠"
        } else {
            "💤"
        };
        let cur = self.tabs.get(self.current);
        let name = cur.map_or("hive", |t| &t.name);
        let bell = if cur.is_some_and(|t| t.notify) {
            "🔔"
        } else {
            ""
        };
        format!("{icon}{bell} {name}")
    }

    fn has_modal(&self) -> bool {
        self.help
            || self.tour.is_some()
            || self.confirm.is_some()
            || self.selector.is_some()
            || self.history.is_some()
            || self.open.is_some()
            || self.settings.is_some()
            || self.mcp.is_some()
            || self.multi.is_some()
            || self.jump.is_some()
            || self.finder.is_some()
            || self.root_pick.is_some()
            || self.prompts.is_some()
            || self.tabs[self.current].needs_attention()
    }

    fn cycle_focus(&mut self, delta: isize) {
        if self.dash == Dash::Full || self.panes.len() < 2 {
            return;
        }
        let i = self
            .panes
            .iter()
            .position(|(p, _)| *p == self.focus)
            .unwrap_or(0);
        let n = self.panes.len() as isize;
        let next = (i as isize + delta).rem_euclid(n) as usize;
        self.focus = self.panes[next].0;
    }

    fn pane_at(&self, col: u16, row: u16) -> Option<Pane> {
        let pos = Position::new(col, row);
        self.panes
            .iter()
            .find(|(_, r)| r.contains(pos))
            .map(|(p, _)| *p)
    }

    fn side_scroll_mut(&mut self, pane: Pane) -> Option<&mut SideScroll> {
        match pane {
            Pane::Transcript | Pane::Code | Pane::Db | Pane::K8s => None,
            Pane::Dashboard => Some(&mut self.dash_scroll),
            Pane::Subagents => Some(&mut self.tabs[self.current].sub_scroll),
            Pane::Mcp => Some(&mut self.tabs[self.current].mcp_scroll),
        }
    }

    fn scroll_pane(&mut self, pane: Pane, delta: isize) {
        if pane == Pane::K8s {
            if let Some(k) = &mut self.tabs[self.current].k8s {
                k.scroll(delta, &self.k8s_forwards);
            }
            return;
        }
        if pane == Pane::Db {
            if let Some(d) = &mut self.tabs[self.current].db {
                d.scroll(delta);
            }
            return;
        }
        if pane == Pane::Code {
            if let Some(c) = &mut self.tabs[self.current].code {
                c.scroll(delta);
            }
            return;
        }
        if let Some(s) = self.side_scroll_mut(pane) {
            if delta < 0 {
                s.up(delta.unsigned_abs());
            } else {
                s.down(delta as usize);
            }
        } else {
            let s = &mut self.tabs[self.current].scroll;
            if delta < 0 {
                s.up(delta.unsigned_abs());
            } else {
                s.down(delta as usize);
            }
        }
    }

    fn scroll_pane_page(&mut self, pane: Pane, up: bool) {
        if pane == Pane::K8s {
            let step = self.tabs[self.current]
                .k8s
                .as_ref()
                .map_or(1, k8s::Panel::page) as isize;
            return self.scroll_pane(pane, if up { -step } else { step });
        }
        if pane == Pane::Db {
            return self.scroll_pane(pane, if up { -10 } else { 10 });
        }
        if pane == Pane::Code {
            let step = self.tabs[self.current]
                .code
                .as_ref()
                .map_or(1, |c| c.page()) as isize;
            return self.scroll_pane(pane, if up { -step } else { step });
        }
        let step = match self.side_scroll_mut(pane) {
            Some(s) => s.page(),
            None => self.tabs[self.current].scroll.page(),
        } as isize;
        self.scroll_pane(pane, if up { -step } else { step });
    }

    fn scroll_pane_edge(&mut self, pane: Pane, top: bool) {
        if pane == Pane::K8s {
            if let Some(k) = &mut self.tabs[self.current].k8s {
                k.edge(top, &self.k8s_forwards);
            }
            return;
        }
        if pane == Pane::Db {
            if let Some(d) = &mut self.tabs[self.current].db {
                d.edge(top);
            }
            return;
        }
        if pane == Pane::Code {
            if let Some(c) = &mut self.tabs[self.current].code {
                c.edge(top);
            }
            return;
        }
        if let Some(s) = self.side_scroll_mut(pane) {
            s.off = if top { 0 } else { s.max };
        } else {
            let s = &mut self.tabs[self.current].scroll;
            if top {
                s.up(usize::MAX / 2);
            } else {
                s.off = 0;
            }
        }
    }

    /// Returns true if the screen needs a redraw.
    fn on_mouse(&mut self, m: MouseEvent) -> bool {
        if self.has_modal() || self.dash == Dash::Full {
            return false;
        }
        if let Some(g) = &mut self.git {
            let (dirty, act) = g.on_mouse(m);
            self.handle_git_action(act);
            return dirty;
        }
        if let Some(p) = &mut self.pr {
            let (dirty, act) = p.on_mouse(m);
            self.handle_pr_action(act);
            return dirty;
        }
        if matches!(
            m.kind,
            MouseEventKind::Down(_) | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) && self.pane_at(m.column, m.row) == Some(Pane::Code)
        {
            let t = &mut self.tabs[self.current];
            t.sel = None;
            t.typing = false;
            self.focus = Pane::Code;
            if let Some(c) = &mut t.code {
                c.on_mouse(m);
            }
            return true;
        }
        if matches!(
            m.kind,
            MouseEventKind::Down(_) | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) && self.pane_at(m.column, m.row) == Some(Pane::K8s)
        {
            let t = &mut self.tabs[self.current];
            t.sel = None;
            t.typing = false;
            self.focus = Pane::K8s;
            match m.kind {
                MouseEventKind::ScrollUp => self.scroll_pane(Pane::K8s, -3),
                MouseEventKind::ScrollDown => self.scroll_pane(Pane::K8s, 3),
                _ => {}
            }
            return true;
        }
        if matches!(
            m.kind,
            MouseEventKind::Down(_) | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) && self.pane_at(m.column, m.row) == Some(Pane::Db)
        {
            let t = &mut self.tabs[self.current];
            t.sel = None;
            t.typing = false;
            self.focus = Pane::Db;
            match m.kind {
                MouseEventKind::ScrollUp => self.scroll_pane(Pane::Db, -3),
                MouseEventKind::ScrollDown => self.scroll_pane(Pane::Db, 3),
                _ => {}
            }
            return true;
        }
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let t = &mut self.tabs[self.current];
                let had = t.sel.take().is_some_and(|(a, b)| a != b);
                if t.view.contains(Position::new(m.column, m.row)) {
                    t.sel = Some(((m.column, m.row), (m.column, m.row)));
                    let changed = self.focus != Pane::Transcript;
                    self.focus = Pane::Transcript;
                    return changed || had;
                }
                let Some(p) = self.pane_at(m.column, m.row) else {
                    return had;
                };
                let changed = self.focus != p || had;
                self.focus = p;
                if p != Pane::Transcript && self.tabs[self.current].typing {
                    self.tabs[self.current].typing = false;
                    return true;
                }
                changed
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let t = &mut self.tabs[self.current];
                let v = t.view;
                let Some((_, cur)) = t.sel.as_mut() else {
                    return false;
                };
                let col = m.column.clamp(v.x, (v.x + v.width).saturating_sub(1));
                let row = m.row.clamp(v.y, (v.y + v.height).saturating_sub(1));
                *cur = (col, row);
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let t = &mut self.tabs[self.current];
                match t.sel {
                    Some((a, b)) if a != b => {
                        let text = widgets::selected_text(t);
                        let _ = clipboard::write_text(&text);
                    }
                    _ => t.sel = None,
                }
                true
            }
            MouseEventKind::ScrollUp => {
                self.tabs[self.current].sel = None;
                let target = self.pane_at(m.column, m.row).unwrap_or(self.focus);
                self.scroll_pane(target, -3);
                true
            }
            MouseEventKind::ScrollDown => {
                self.tabs[self.current].sel = None;
                let target = self.pane_at(m.column, m.row).unwrap_or(self.focus);
                self.scroll_pane(target, 3);
                true
            }
            _ => false,
        }
    }

    /// Indices of the tabs in the current tab's group, in tab order.
    pub(super) fn group_tabs(&self) -> Vec<usize> {
        let g = self.cur_group();
        (0..self.tabs.len())
            .filter(|&i| self.tabs[i].group.as_deref() == g)
            .collect()
    }

    /// The custom group has no tabs yet and is the one being viewed. It stays "viewed" only
    /// while `current` is unchanged, so any tab switch leaves it.
    pub(super) fn custom_empty(&self) -> bool {
        self.empty_view == Some(self.current)
            && !self
                .tabs
                .iter()
                .any(|t| t.group.as_deref() == Some(multi::GROUP))
    }

    pub(super) fn cur_group(&self) -> Option<&str> {
        if self.custom_empty() {
            Some(multi::GROUP)
        } else {
            self.tabs[self.current].group.as_deref()
        }
    }

    /// The custom group first (even with no tabs), then the others in order of first
    /// appearance (`None` = ungrouped tabs).
    pub(super) fn groups(&self) -> Vec<Option<&str>> {
        let mut out: Vec<Option<&str>> = vec![Some(multi::GROUP)];
        for t in &self.tabs {
            let g = t.group.as_deref();
            if !out.contains(&g) {
                out.push(g);
            }
        }
        out
    }

    /// Selects the `to`-th tab of the current group.
    fn switch(&mut self, to: usize) {
        if let Some(&i) = self.group_tabs().get(to) {
            self.current = i;
        }
    }

    /// Jumps to the first tab of the next/previous group; a no-op with a single group.
    fn switch_group(&mut self, delta: isize) -> bool {
        let groups = self.groups();
        let cur = self.cur_group();
        let at = groups.iter().position(|g| *g == cur).unwrap_or(0);
        let to = groups[(at as isize + delta).rem_euclid(groups.len() as isize) as usize];
        if let Some(i) = self.tabs.iter().position(|t| t.group.as_deref() == to) {
            self.current = i;
            self.empty_view = None;
        } else {
            self.empty_view = Some(self.current);
            // Saved sessions are not reopened on startup; offer them when the group is selected.
            if !multi::load().is_empty() {
                self.open_multi_picker(true);
            }
        }
        false
    }

    /// Handles bracketed paste: inserts sanitized text into the prompt without sending it.
    fn on_paste(&mut self, text: &str) -> bool {
        if self.help
            || self.tour.is_some()
            || self.confirm.is_some()
            || self.selector.is_some()
            || self.settings.is_some()
            || self.mcp.is_some()
            || self.open.is_some()
            || self.git.is_some()
            || self.pr.is_some()
            || self.history.is_some()
            || self.jump.is_some()
            || self.finder.is_some()
            || self.root_pick.is_some()
            || self.multi.is_some()
            || self.custom_empty()
        {
            return false;
        }
        if let Some(p) = &mut self.prompts {
            return p.on_paste(text);
        }
        let t = &mut self.tabs[self.current];
        if t.perm.is_some() {
            return false;
        }
        if let Some(el) = &mut t.elicit {
            return el.on_paste(text);
        }
        if self.focus == Pane::Db
            && !t.typing
            && let Some(d) = &mut t.db
        {
            return d.on_paste(text);
        }
        let clean = clipboard::sanitize(text);
        if clean.is_empty() {
            return false;
        }
        t.editor.insert_str(&clean);
        t.typing = true;
        self.focus = Pane::Transcript;
        if self.dash == Dash::Full {
            self.dash = Dash::Side;
        }
        true
    }

    /// Returns true to quit.
    fn on_key(&mut self, k: KeyEvent) -> bool {
        let quit = self.on_key_inner(k);
        self.track_current();
        self.sync_git_tab();
        self.sync_pr_tab();
        quit
    }

    /// Moves the shown tab to the front of the recency list, whatever changed `current`.
    fn track_current(&mut self) {
        let id = self.tabs[self.current].id;
        if self.recent.first() != Some(&id) {
            self.recent.retain(|&i| i != id);
            self.recent.insert(0, id);
        }
    }

    /// Switches to the previously shown tab; pressing again returns (alt-tab style).
    fn toggle_last_tab(&mut self) {
        let prev = self
            .recent
            .iter()
            .skip(1)
            .find_map(|id| self.tabs.iter().position(|t| t.id == *id));
        if let Some(i) = prev {
            self.current = i;
            self.empty_view = None;
        }
    }

    /// Lists the other open tabs, most recently shown first.
    fn open_recent(&mut self) {
        let items: Vec<jump::Item> = self
            .recent
            .iter()
            .filter_map(|id| self.tabs.iter().position(|t| t.id == *id))
            .filter(|&i| i != self.current)
            .map(|i| jump::Item {
                target: jump::Target::Tab(i),
                name: self.tabs[i].name.clone(),
                group: self.tabs[i].group.clone(),
            })
            .collect();
        if !items.is_empty() {
            self.jump = Some(jump::Jump::recent(items));
        }
    }

    fn on_key_inner(&mut self, k: KeyEvent) -> bool {
        let (code, mods) = (k.code, k.modifiers);
        let n = self.tabs.len();
        if self.help {
            self.help = false;
            return false;
        }
        if let Some(t) = &mut self.tour {
            if t.on_key(code, self.tick) {
                self.tour = None;
            }
            return false;
        }
        if let Some(c) = self.confirm.take() {
            if code != KeyCode::Char('y') {
                return false;
            }
            match c {
                Confirm::Quit => return true,
                Confirm::CloseTab => self.close_current(),
                Confirm::Clear => self.restart_current(true),
                Confirm::Restart => self.restart_current(false),
                Confirm::AllowAll => self.tabs[self.current].set_allow_all(true),
                Confirm::CancelTurn => self.tabs[self.current].cancel_turn(),
            }
            return false;
        }
        if self.selector.is_some() {
            self.on_selector_key(code);
            return false;
        }
        if let Some(m) = &mut self.settings {
            let was = settings::kamikaze();
            if m.on_key(code) {
                self.settings = None;
            }
            if settings::kamikaze() != was {
                self.apply_kamikaze();
            }
            return false;
        }
        if let Some(m) = &mut self.mcp {
            match m.on_key(code) {
                mcp::Action::None => {}
                mcp::Action::Close => self.mcp = None,
                mcp::Action::Apply => {
                    self.mcp = None;
                    self.restart_current(false);
                }
            }
            return false;
        }
        if let Some(rp) = &mut self.root_pick {
            match rp.on_key(code) {
                rootpick::Action::None => {}
                rootpick::Action::Close => self.root_pick = None,
                rootpick::Action::Pick(root) => {
                    let pr = rp.is_pr();
                    self.root_pick = None;
                    if pr {
                        self.open_pr(Some(root));
                    } else {
                        self.open_code(root);
                    }
                }
                rootpick::Action::All => {
                    self.root_pick = None;
                    self.open_pr(None);
                }
            }
            return false;
        }
        if let Some(fd) = &mut self.finder {
            match fd.on_key(code) {
                finder::Action::None => {}
                finder::Action::Close => self.finder = None,
                finder::Action::Open(root, path) => {
                    self.finder = None;
                    self.show_in_code(root, path);
                }
            }
            return false;
        }
        if let Some(j) = &mut self.jump {
            match j.on_key(code) {
                jump::Action::None => {}
                jump::Action::Close => self.jump = None,
                jump::Action::Go(jump::Target::Tab(i)) => {
                    self.jump = None;
                    self.current = i;
                    self.empty_view = None;
                }
                jump::Action::Go(jump::Target::Folder(cwd)) => {
                    self.jump = None;
                    self.empty_view = None;
                    self.open_dir(PathBuf::from(&cwd));
                    self.open_history_of(Some(cwd));
                }
            }
            return false;
        }
        if let Some(m) = &mut self.multi {
            let action = m.on_key(code);
            if !matches!(action, multi::Action::None) {
                self.saved_n = multi::load().len();
            }
            match action {
                multi::Action::None => {}
                multi::Action::Close => self.multi = None,
                multi::Action::Start(items, alias) => {
                    self.multi = None;
                    let saved = multi::Saved::from_items(&items, alias);
                    let (saved, note) = multi::remember(saved);
                    self.open_multi(saved);
                    if let Some(e) = note {
                        let t = &mut self.tabs[self.current];
                        t.push(Item::Note(format!("sessions.toml: {e}")));
                    }
                }
                multi::Action::Open(saved) => {
                    self.multi = None;
                    self.open_multi(saved);
                }
            }
            return false;
        }
        if self.custom_empty() {
            match code {
                KeyCode::Char('{') if settings::group_nav() => return self.switch_group(-1),
                KeyCode::Char('}') if settings::group_nav() => return self.switch_group(1),
                KeyCode::Char('g') => self.open_multi_picker(false),
                KeyCode::Char('G') => self.open_multi_picker(true),
                KeyCode::Char('q') if self.tabs.iter().any(Tab::working) => {
                    self.confirm = Some(Confirm::Quit);
                }
                KeyCode::Char('q') => return true,
                _ => {}
            }
            return false;
        }
        if let Some(p) = &mut self.prompts {
            match p.on_key(k) {
                prompts::Action::None => {}
                prompts::Action::Close => self.prompts = None,
                prompts::Action::Apply(text) => {
                    self.prompts = None;
                    let t = &mut self.tabs[self.current];
                    text.chars().for_each(|c| t.editor.insert(c));
                    t.typing = true;
                    self.focus = Pane::Transcript;
                    if self.dash == Dash::Full {
                        self.dash = Dash::Side;
                    }
                }
            }
            return false;
        }
        if let Some(o) = &mut self.open {
            match o.on_key(code) {
                open::Action::None => {}
                open::Action::Close => self.open = None,
                open::Action::Load(req, dir, hidden) => {
                    spawn_read_dir(req, dir, hidden, &self.tx);
                }
                open::Action::Open(path) => {
                    self.open = None;
                    self.open_dir(path);
                }
            }
            return false;
        }
        if let Some(h) = &mut self.history {
            match h.on_key(code) {
                history::Action::None => {}
                history::Action::Close => self.history = None,
                history::Action::Resume(sid, title) => {
                    self.history = None;
                    self.resume(sid, &title);
                }
                history::Action::Load(req, title, path) => {
                    let tx = self.tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let res = crate::history::load(&path).map_err(|e| format!("{e:#}"));
                        let _ =
                            tx.send((0, Msg::History(history::Loaded::Session(req, title, res))));
                    });
                }
            }
            return false;
        }
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let alt = mods.contains(KeyModifiers::ALT);
        let t = &mut self.tabs[self.current];
        if self.focus == Pane::K8s
            && !t.typing
            && t.perm.is_none()
            && t.elicit.is_none()
            && let Some(k) = &mut t.k8s
        {
            match k.on_key(code, mods, &mut self.k8s_forwards) {
                k8s::Key::Handled => return false,
                k8s::Key::Blur => {
                    self.focus = Pane::Transcript;
                    return false;
                }
                k8s::Key::Close => {
                    t.close_k8s();
                    self.focus = Pane::Transcript;
                    return false;
                }
                k8s::Key::Unhandled => {}
            }
        }
        if self.focus == Pane::Db
            && !t.typing
            && t.perm.is_none()
            && t.elicit.is_none()
            && let Some(d) = &mut t.db
        {
            match d.on_key(code, mods) {
                dbpanel::Key::Handled => return false,
                dbpanel::Key::Blur => {
                    self.focus = Pane::Transcript;
                    return false;
                }
                dbpanel::Key::Close => {
                    t.db = None;
                    self.focus = Pane::Transcript;
                    return false;
                }
                dbpanel::Key::Unhandled => {}
            }
        }
        if self.focus == Pane::Code
            && !t.typing
            && matches!(code, KeyCode::Tab | KeyCode::BackTab)
            && !t.extra_dirs.is_empty()
            && t.code.is_some()
        {
            if code == KeyCode::Tab {
                self.root_pick = Some(rootpick::RootPicker::new(Self::tab_dirs(t)));
            }
            return false;
        }
        if code == KeyCode::Tab
            && let Some(p) = &self.pr
            && p.in_list()
            && !p.asking()
            && p.dirs().len() > 1
        {
            self.root_pick = Some(rootpick::RootPicker::for_prs(p.dirs().to_vec()));
            return false;
        }
        match code {
            KeyCode::Tab | KeyCode::BackTab
                if t.perm.is_none() && t.elicit.as_ref().is_some_and(elicit::Prompt::is_form) => {}
            KeyCode::Tab if settings::group_nav() => return self.switch_by(1),
            KeyCode::BackTab if settings::group_nav() => return self.switch_by(-1),
            KeyCode::Char('c') if ctrl => {
                t.cancel_turn();
                return false;
            }
            KeyCode::Up | KeyCode::Down if alt => {
                return self.switch_sidebar(if code == KeyCode::Up { -1 } else { 1 });
            }
            KeyCode::Char(d @ '1'..='9') if alt => {
                self.switch(d as usize - '1' as usize);
                return false;
            }
            _ => {}
        }
        if t.perm.is_some() {
            match code {
                KeyCode::Char('y') => t.answer(acp::approve_option),
                KeyCode::Char('n') | KeyCode::Esc => t.answer(acp::reject_option),
                KeyCode::Char('a') => {
                    t.answer(|p| acp::always_option(p).or(acp::approve_option(p)))
                }
                KeyCode::Char('A') => self.request_allow_all(),
                KeyCode::Char('!') => return self.jump_attention(),
                _ => {}
            }
            return false;
        }
        if let Some(el) = &mut t.elicit {
            if code == KeyCode::Char('!') && !el.wants_text() {
                return self.jump_attention();
            }
            match el.on_key(k) {
                elicit::Action::None => {}
                elicit::Action::Cancel => t.elicit = None,
                elicit::Action::Submit(note) => {
                    t.elicit = None;
                    t.push(Item::Note(note));
                }
            }
            return false;
        }
        if let Some(p) = &self.pr {
            let asking = p.asking();
            match code {
                _ if asking => {}
                KeyCode::Char('}') if settings::group_nav() => return self.switch_group(1),
                KeyCode::Char('{') if settings::group_nav() => return self.switch_group(-1),
                KeyCode::Char('`' | '§') => {
                    self.toggle_last_tab();
                    return false;
                }
                KeyCode::Char('v') => {
                    self.open_git();
                    return false;
                }
                KeyCode::Char('s') => {
                    self.pr = None;
                    self.dash = Dash::Full;
                    self.focus = Pane::Transcript;
                    return false;
                }
                KeyCode::Char('d') => {
                    self.pr = None;
                    self.dash = match self.dash {
                        Dash::Side | Dash::Full => Dash::Hidden,
                        Dash::Hidden => Dash::Side,
                    };
                    return false;
                }
                KeyCode::Char('?') => {
                    self.help = true;
                    return false;
                }
                KeyCode::Char('q') => {
                    if self.tabs.iter().any(Tab::working) {
                        self.confirm = Some(Confirm::Quit);
                        return false;
                    }
                    return true;
                }
                _ => {}
            }
            let act = self
                .pr
                .as_mut()
                .map_or(pr::Action::None, |p| p.on_key(code));
            self.handle_pr_action(act);
            return false;
        }
        if self.git.is_some() {
            let picking = self.git.as_ref().is_some_and(git::View::picker_open);
            match code {
                _ if picking => {
                    let act = self
                        .git
                        .as_mut()
                        .map_or(git::Action::None, |g| g.on_key(code));
                    self.handle_git_action(act);
                    return false;
                }
                KeyCode::Char('}') if settings::group_nav() => return self.switch_group(1),
                KeyCode::Char('{') if settings::group_nav() => return self.switch_group(-1),
                KeyCode::Char('`' | '§') => {
                    self.toggle_last_tab();
                    return false;
                }
                KeyCode::Char('P') => {
                    let t = &self.tabs[self.current];
                    if t.extra_dirs.is_empty() {
                        self.open_pr(None);
                    } else {
                        self.root_pick = Some(rootpick::RootPicker::for_prs(Self::tab_dirs(t)));
                    }
                    return false;
                }
                KeyCode::Char('s') => {
                    self.git = None;
                    self.dash = Dash::Full;
                    self.focus = Pane::Transcript;
                    return false;
                }
                KeyCode::Char('d') => {
                    self.git = None;
                    self.dash = match self.dash {
                        Dash::Side | Dash::Full => Dash::Hidden,
                        Dash::Hidden => Dash::Side,
                    };
                    if self.dash != Dash::Side {
                        self.focus = Pane::Transcript;
                    }
                    return false;
                }
                KeyCode::Char('?') => {
                    self.help = true;
                    return false;
                }
                KeyCode::Char('q') => {
                    if self.tabs.iter().any(Tab::working) {
                        self.confirm = Some(Confirm::Quit);
                    } else {
                        return true;
                    }
                    return false;
                }
                _ => {
                    let act = self
                        .git
                        .as_mut()
                        .map_or(git::Action::None, |g| g.on_key(code));
                    self.handle_git_action(act);
                    return false;
                }
            }
        }
        if ctrl && code == KeyCode::Char('p') {
            self.open_finder();
            return false;
        }
        if self.focus == Pane::Code && !t.typing {
            match code {
                KeyCode::Char('c') => {
                    t.code = None;
                    self.focus = Pane::Transcript;
                    return false;
                }
                _ => {
                    if let Some(c) = &mut t.code {
                        match c.on_key(code) {
                            code::Key::Handled => return false,
                            code::Key::Blur => {
                                self.focus = Pane::Transcript;
                                return false;
                            }
                            code::Key::Unhandled => {}
                        }
                    }
                }
            }
        }
        let scroll_target = if t.typing {
            Pane::Transcript
        } else {
            self.focus
        };
        match code {
            KeyCode::Up | KeyCode::Down if self.dash == Dash::Full && !t.typing => {
                self.move_dash_sel(if code == KeyCode::Up { -1 } else { 1 });
            }
            KeyCode::PageUp => self.scroll_pane_page(scroll_target, true),
            KeyCode::PageDown => self.scroll_pane_page(scroll_target, false),
            KeyCode::Up => self.scroll_pane(scroll_target, -1),
            KeyCode::Down => self.scroll_pane(scroll_target, 1),
            _ if t.typing => match code {
                KeyCode::Esc => t.typing = false,
                KeyCode::Enter if alt || mods.contains(KeyModifiers::SHIFT) => {
                    t.editor.insert('\n')
                }
                KeyCode::Enter => match t.editor.text.trim() {
                    q if q.starts_with("/db ") => {
                        let rest = q[4..].trim();
                        let (spec, question) = match rest.strip_prefix('@') {
                            Some(r) => {
                                let (n, q) = r.split_once(char::is_whitespace).unwrap_or((r, ""));
                                (Some(n.to_string()), q.trim().to_string())
                            }
                            None => (None, rest.to_string()),
                        };
                        t.editor.take();
                        t.typing = false;
                        self.ask_db(spec, question);
                    }
                    "/db" => {
                        t.editor.take();
                        t.typing = false;
                        self.open_db();
                    }
                    "/clear" | "/restart" => {
                        let fresh = t.editor.text.trim() == "/clear";
                        t.editor.take();
                        self.restart_current(fresh);
                    }
                    _ => t.send_prompt(),
                },
                KeyCode::Char('j') if ctrl => t.editor.insert('\n'),
                KeyCode::Char('s') if ctrl => {
                    if t.editor.text.trim().is_empty() {
                        t.push(Item::Note(
                            settings::tr("el borrador está vacío", "draft is empty").into(),
                        ));
                    } else {
                        let draft = t.editor.text.clone();
                        self.prompts = Some(prompts::Menu::save_draft(draft));
                    }
                }
                KeyCode::Char('v') if ctrl => match clipboard::read_png_b64() {
                    Ok(b) => t.images.push(b),
                    Err(e) => t.push(Item::Note(format!("📎 {e:#}"))),
                },
                KeyCode::Backspace if t.editor.is_empty() && !t.images.is_empty() => {
                    t.images.pop();
                }
                KeyCode::Char('w') if ctrl => t.editor.kill_word(),
                KeyCode::Char('u') if ctrl => t.editor.kill_line(),
                KeyCode::Char(c) if !ctrl && !alt => t.editor.insert(c),
                KeyCode::Backspace => t.editor.backspace(),
                KeyCode::Delete => t.editor.delete(),
                KeyCode::Left => t.editor.left(),
                KeyCode::Right => t.editor.right(),
                KeyCode::Home => t.editor.home(),
                KeyCode::End => t.editor.end(),
                _ => {}
            },
            KeyCode::Home => self.scroll_pane_edge(self.focus, true),
            KeyCode::End => self.scroll_pane_edge(self.focus, false),
            KeyCode::Char('k') => self.scroll_pane(self.focus, -1),
            KeyCode::Char('j') => self.scroll_pane(self.focus, 1),
            KeyCode::Char('}') if settings::group_nav() => return self.switch_group(1),
            KeyCode::Char('{') if settings::group_nav() => return self.switch_group(-1),
            KeyCode::Char(']') => self.cycle_focus(1),
            KeyCode::Char('[') => self.cycle_focus(-1),
            KeyCode::Char('q') => {
                if self.tabs.iter().any(Tab::working) {
                    self.confirm = Some(Confirm::Quit);
                } else {
                    return true;
                }
            }
            KeyCode::Char('x') if n < 2 => t.push(Item::Note(
                settings::tr(
                    "no se puede cerrar la última pestaña",
                    "cannot close the last tab",
                )
                .into(),
            )),
            KeyCode::Char('x') if t.working() => self.confirm = Some(Confirm::CloseTab),
            KeyCode::Char('x') => self.close_current(),
            KeyCode::Char('D') => self.open_db(),
            KeyCode::Char('K') => self.open_k8s(),
            KeyCode::Char('d') if t.code.is_some() || t.db.is_some() || t.k8s.is_some() => {
                t.code = None;
                t.db = None;
                t.close_k8s();
                self.dash = Dash::Side;
                self.focus = Pane::Transcript;
            }
            KeyCode::Char('d') => {
                self.dash = match self.dash {
                    Dash::Side | Dash::Full => Dash::Hidden,
                    Dash::Hidden => Dash::Side,
                };
                if self.dash != Dash::Side {
                    self.focus = Pane::Transcript;
                }
            }
            KeyCode::Char('c') => {
                if t.code.is_some() {
                    t.code = None;
                    self.focus = Pane::Transcript;
                } else if t.extra_dirs.is_empty() {
                    let root = PathBuf::from(&t.cwd);
                    self.open_code(root);
                } else {
                    self.root_pick = Some(rootpick::RootPicker::new(Self::tab_dirs(t)));
                }
            }
            KeyCode::Char('s') => {
                self.dash = if self.dash == Dash::Full {
                    Dash::Side
                } else {
                    Dash::Full
                };
                if self.dash != Dash::Side {
                    self.focus = Pane::Transcript;
                }
            }
            KeyCode::Char('v') => self.open_git(),
            KeyCode::Char('P') if !t.extra_dirs.is_empty() => {
                self.root_pick = Some(rootpick::RootPicker::for_prs(Self::tab_dirs(t)));
            }
            KeyCode::Char('P') => self.open_pr(None),
            KeyCode::Char('A') if settings::kamikaze() => t.push(Item::Note(
                settings::tr(
                    "↯ modo kamikaze: allow all está fijo; desactívalo en Ajustes (S)",
                    "↯ kamikaze mode: allow all is locked on; turn it off in Settings (S)",
                )
                .into(),
            )),
            KeyCode::Char('A') if t.allow_all => t.set_allow_all(false),
            KeyCode::Char('A') => self.request_allow_all(),
            KeyCode::Char('m') => self.open_selector(true),
            KeyCode::Char('e') => self.open_selector(false),
            KeyCode::Char('g') => self.open_multi_picker(false),
            KeyCode::Char('G') => self.open_multi_picker(true),
            KeyCode::Char('/') => self.open_jump(),
            KeyCode::Char('r') => self.open_recent(),
            KeyCode::Char('`' | '§') => self.toggle_last_tab(),
            KeyCode::Char('N') => self.toggle_notify(),
            KeyCode::Char('M') => self.mcp = Some(mcp::Menu::new(&t.name, &t.cwd)),
            KeyCode::Char('p') => {
                let draft = t.editor.text.clone();
                self.prompts = Some(prompts::Menu::open(draft));
            }
            KeyCode::Char('S') => self.settings = Some(settings::Menu::new()),
            KeyCode::Char('o') => {
                let dir = start_dir(&t.cwd);
                let (b, req) = open::Browser::open(dir.clone());
                self.open = Some(b);
                spawn_read_dir(req, dir, false, &self.tx);
            }
            KeyCode::Char('H') => self.open_history(),
            KeyCode::Char('U') => self.start_update(),
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('C') => self.confirm = Some(Confirm::Clear),
            KeyCode::Char('R') => self.confirm = Some(Confirm::Restart),
            KeyCode::Char('t') => self.tour = Some(tour::Tour::new(self.tick)),
            KeyCode::Char('!') => return self.jump_attention(),
            KeyCode::Enter | KeyCode::Char('i') => {
                if code == KeyCode::Enter && self.dash == Dash::Full && t.editor.is_empty() {
                    let rows = dashboard::rows(t);
                    let sel = t.dash_sel.as_ref();
                    let row = rows.iter().find(|r| Some(&r.name) == sel || sel.is_none());
                    if let Some(r) = row.filter(|r| r.name != "main") {
                        subagent_prompt(&r.name)
                            .chars()
                            .for_each(|c| t.editor.insert(c));
                    }
                }
                t.typing = true;
                self.focus = Pane::Transcript;
                if self.dash == Dash::Full {
                    self.dash = Dash::Side;
                }
            }
            KeyCode::Char('f') => {
                if t.editor.is_empty() {
                    "/fleet ".chars().for_each(|c| t.editor.insert(c));
                }
                t.typing = true;
                self.focus = Pane::Transcript;
                if self.dash == Dash::Full {
                    self.dash = Dash::Side;
                }
            }
            KeyCode::Esc if t.working() => self.confirm = Some(Confirm::CancelTurn),
            _ => {}
        }
        false
    }

    fn close_current(&mut self) {
        self.tabs.remove(self.current);
        self.current = self.current.min(self.tabs.len() - 1);
    }

    /// Asks before enabling allow all, unless kamikaze mode skips approvals.
    fn request_allow_all(&mut self) {
        if settings::kamikaze() {
            self.tabs[self.current].set_allow_all(true);
        } else {
            self.confirm = Some(Confirm::AllowAll);
        }
    }

    /// Applies a kamikaze mode change to the tabs that are already open.
    fn apply_kamikaze(&mut self) {
        let on = settings::kamikaze();
        for t in &mut self.tabs {
            t.set_allow_all(on || t.config_allow_all);
        }
    }

    /// Replaces the current tab with a fresh ACP process that reloads its session,
    /// so a changed MCP server list takes effect.
    fn restart_current(&mut self, fresh: bool) {
        let old = &self.tabs[self.current];
        let (name, cwd, group) = (old.name.clone(), old.cwd.clone(), old.group.clone());
        let extra = old.extra_dirs.clone();
        let sid = if fresh { None } else { old.sid.clone() };
        let id = self.next_id;
        self.next_id += 1;
        let mut tab = spawn_tab(id, name, cwd, extra, sid, &self.tx);
        let note = if fresh {
            settings::tr(
                "sesión nueva (/clear): contexto vacío; allow all y modelo se restablecen",
                "new session (/clear): empty context; allow all and model are reset",
            )
        } else {
            settings::tr(
                "sesión reiniciada (/restart): agentes y MCP recargados; allow all y modelo se restablecen",
                "session restarted (/restart): agents and MCP reloaded; allow all and model are reset",
            )
        };
        tab.group = group;
        if !settings::kamikaze() {
            tab.push(Item::Note(note.into()));
        }
        self.tabs[self.current] = tab;
    }

    /// Opens a past session in a new tab (`session/load`), or focuses the tab that already has it.
    fn resume(&mut self, sid: String, title: &str) {
        if let Some(i) = self
            .tabs
            .iter()
            .position(|t| t.sid.as_deref() == Some(&sid))
        {
            self.current = i;
            return;
        }
        let cur = &self.tabs[self.current];
        let (name, cwd, group) = (
            format!("{} ↺", cur.name),
            cur.cwd.clone(),
            cur.group.clone(),
        );
        let extra = cur.extra_dirs.clone();
        let id = self.next_id;
        self.next_id += 1;
        let mut tab = spawn_tab(id, name, cwd, extra, Some(sid), &self.tx);
        tab.group = group;
        tab.push(Item::Note(tr_fmt!(
            "sesión reanudada: {title}",
            "session resumed: {title}"
        )));
        self.tabs.push(tab);
        self.current = self.tabs.len() - 1;
    }

    /// Opens `path` as a new tab with a fresh ACP session and focuses it.
    fn open_dir(&mut self, path: PathBuf) {
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        let cwd = path.to_string_lossy().into_owned();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| cwd.clone());
        let id = self.next_id;
        self.next_id += 1;
        let mut tab = spawn_tab(id, name, cwd, vec![], None, &self.tx);
        tab.group = self.tabs[self.current].group.clone();
        self.tabs.push(tab);
        self.current = self.tabs.len() - 1;
    }

    /// Re-reads each tab's branch; true if any changed.
    fn refresh_branches(&mut self) -> bool {
        let mut changed = false;
        for t in &mut self.tabs {
            let b: Vec<(String, String)> = std::iter::once(&t.cwd)
                .chain(&t.extra_dirs)
                .filter_map(|d| {
                    let name = std::path::Path::new(d).file_name()?.to_string_lossy();
                    Some((name.into_owned(), gitbranch::current(d)?))
                })
                .collect();
            if b != t.branches {
                t.branches = b;
                changed = true;
            }
        }
        changed
    }

    /// Folders belonging to a tab: its `cwd` followed by any `extra_dirs`.
    fn tab_dirs(t: &Tab) -> Vec<PathBuf> {
        std::iter::once(&t.cwd)
            .chain(&t.extra_dirs)
            .map(PathBuf::from)
            .collect()
    }

    /// Opens the code browser of the current tab at `root`.
    fn open_code(&mut self, root: PathBuf) {
        let t = &mut self.tabs[self.current];
        t.db = None;
        t.close_k8s();
        t.code = Some(code::Browser::open(root));
        self.focus = Pane::Code;
        if self.dash == Dash::Full {
            self.dash = Dash::Side;
        }
    }

    fn open_finder(&mut self) {
        let dirs = Self::tab_dirs(&self.tabs[self.current]);
        self.finder = Some(finder::Finder::new(dirs));
    }

    /// Shows `path` in the current tab's code browser, rooted at the project `root` it belongs to.
    fn show_in_code(&mut self, root: PathBuf, path: PathBuf) {
        self.git = None;
        self.pr = None;
        if self.dash == Dash::Full {
            self.dash = Dash::Side;
        }
        let t = &mut self.tabs[self.current];
        t.db = None;
        t.close_k8s();
        if t.code.as_ref().is_none_or(|c| c.root() != root) {
            t.code = Some(code::Browser::open(root));
        }
        if let Some(c) = &mut t.code {
            c.show(path);
        }
        t.typing = false;
        self.focus = Pane::Code;
    }

    /// Projects whose DB connections a tab shows: itself, or every member of a group session
    /// (its folders matched to the single-project tabs, else named after the folder).
    fn db_projects(&self, i: usize) -> Vec<String> {
        let t = &self.tabs[i];
        if t.extra_dirs.is_empty() {
            return vec![t.name.clone()];
        }
        let mut out: Vec<String> = vec![];
        for dir in Self::tab_dirs(t) {
            let dir = dir.to_string_lossy().into_owned();
            let name = self
                .tabs
                .iter()
                .find(|o| o.extra_dirs.is_empty() && o.cwd == dir)
                .map(|o| o.name.clone())
                .or_else(|| {
                    std::path::Path::new(&dir)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                });
            if let Some(n) = name.filter(|n| !out.contains(n)) {
                out.push(n);
            }
        }
        out
    }

    /// `/db [@conn] <question>`: opens the console on that connection (default: first dev; `@` alone
    /// lists them) and has the agent write the SQL.
    fn ask_db(&mut self, spec: Option<String>, question: String) {
        if self.tabs[self.current].db.is_none() {
            self.open_db();
        } else {
            self.focus = Pane::Db;
        }
        let t = &mut self.tabs[self.current];
        let Some(d) = &mut t.db else { return };
        let question = Some(question).filter(|q| !q.is_empty());
        if let Err(e) = d.ask(spec.as_deref(), question) {
            t.push(Item::Note(format!("/db: {e}")));
        }
    }

    /// Hands queued `/db` questions to the agent once their connection is ready.
    fn poll_db(&mut self) {
        for t in &mut self.tabs {
            let Some(d) = &mut t.db else { continue };
            if let Some((shown, full)) = d.tick()
                && !t.db_wait
                && t.send_hidden(shown, full)
            {
                t.db_wait = true;
            }
        }
    }

    /// Toggles the DB console in the right-hand panel (replaces the code browser).
    fn open_db(&mut self) {
        self.git = None;
        self.pr = None;
        if self.dash == Dash::Full {
            self.dash = Dash::Side;
        }
        let projects = self.db_projects(self.current);
        let t = &mut self.tabs[self.current];
        if t.db.is_some() {
            t.db = None;
            self.focus = Pane::Transcript;
            return;
        }
        t.code = None;
        t.close_k8s();
        t.typing = false;
        t.db = Some(dbpanel::Panel::open(
            projects,
            self.db_names.clone(),
            self.db_keys.clone(),
        ));
        self.focus = Pane::Db;
    }

    fn poll_k8s(&mut self) -> bool {
        let mut dirty = self.k8s_forwards.poll();
        for t in &mut self.tabs {
            if let Some(k) = &mut t.k8s {
                dirty |= k.poll();
            }
        }
        dirty
    }

    /// Toggles the Kubernetes viewer in the right-hand panel.
    fn open_k8s(&mut self) {
        self.git = None;
        self.pr = None;
        if self.dash == Dash::Full {
            self.dash = Dash::Side;
        }
        let t = &mut self.tabs[self.current];
        if t.k8s.is_some() {
            t.close_k8s();
            self.focus = Pane::Transcript;
            return;
        }
        t.code = None;
        t.db = None;
        t.typing = false;
        t.k8s = Some(k8s::Panel::open(&t.k8s_mem));
        self.focus = Pane::K8s;
    }

    /// Opens the read-only Git view for the current tab's folder(s).
    fn open_git(&mut self) {
        if self.dash == Dash::Full {
            self.dash = Dash::Side;
        }
        self.focus = Pane::Transcript;
        let dirs = Self::tab_dirs(&self.tabs[self.current]);
        let (view, act) = git::View::open(dirs);
        self.pr = None;
        self.git = Some(view);
        self.handle_git_action(act);
    }

    /// Reloads the Git view when the active tab changes to a different set of folders.
    fn sync_git_tab(&mut self) {
        if self.custom_empty() {
            self.git = None;
            return;
        }
        let Some(cur) = self.tabs.get(self.current) else {
            return;
        };
        let dirs = Self::tab_dirs(cur);
        let act = match &mut self.git {
            Some(g) if g.dirs() != dirs.as_slice() => g.switch_dirs(dirs),
            _ => return,
        };
        self.handle_git_action(act);
    }

    /// Opens the pull request view for the current tab's folder(s).
    fn open_pr(&mut self, only: Option<PathBuf>) {
        if self.dash == Dash::Full {
            self.dash = Dash::Side;
        }
        self.focus = Pane::Transcript;
        let dirs = Self::tab_dirs(&self.tabs[self.current]);
        let scope = only.map_or_else(|| dirs.clone(), |d| vec![d]);
        let (view, act) = pr::View::open(dirs, scope);
        self.git = None;
        self.pr = Some(view);
        self.handle_pr_action(act);
    }

    /// Like `sync_git_tab`, for the pull request view.
    fn sync_pr_tab(&mut self) {
        if self.custom_empty() {
            self.pr = None;
            return;
        }
        let Some(cur) = self.tabs.get(self.current) else {
            return;
        };
        if self
            .pr
            .as_ref()
            .is_some_and(|p| p.dirs() != Self::tab_dirs(cur).as_slice())
        {
            self.open_pr(None);
        }
    }

    /// Runs `gh` off the UI thread; the reply is tagged with the tab that asked.
    fn handle_pr_action(&mut self, act: pr::Action) {
        match act {
            pr::Action::None => {}
            pr::Action::Close => self.pr = None,
            act => {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let tx = self.tx.clone();
                    let id = self.tabs[self.current].id;
                    rt.spawn_blocking(move || {
                        if let Some(res) = pr::perform(act) {
                            let _ = tx.send((id, Msg::Pr(res)));
                        }
                    });
                }
            }
        }
    }

    /// Refreshes a pull request whose checks are still running.
    fn poll_pr(&mut self) {
        let act = self.pr.as_mut().map_or(pr::Action::None, pr::View::poll);
        self.handle_pr_action(act);
    }

    fn handle_git_action(&mut self, act: git::Action) {
        match act {
            git::Action::None => {}
            git::Action::Close => self.git = None,
            git::Action::Discover { req, dirs } => {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let tx = self.tx.clone();
                    rt.spawn_blocking(move || {
                        let repos = git::discover_repos(&dirs);
                        let _ = tx.send((0, Msg::Git(git::Loaded::Discovered(req, repos))));
                    });
                }
            }
            git::Action::LoadRepo {
                req,
                cwd,
                all_branches,
            } => {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let tx = self.tx.clone();
                    rt.spawn_blocking(move || {
                        let data = git::load_repo_blocking(&cwd, all_branches);
                        let _ = tx.send((0, Msg::Git(git::Loaded::Repo(req, data))));
                    });
                }
            }
            git::Action::LoadCommit { req, root, hash } => {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let tx = self.tx.clone();
                    rt.spawn_blocking(move || {
                        let res = git::load_commit_blocking(&root, &hash);
                        let _ = tx.send((0, Msg::Git(git::Loaded::Commit(req, res))));
                    });
                }
            }
            git::Action::LoadDiff { req, root, target } => {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let tx = self.tx.clone();
                    rt.spawn_blocking(move || {
                        let res = git::load_diff_blocking(&root, &target);
                        let _ = tx.send((0, Msg::Git(git::Loaded::Diff(req, res))));
                    });
                }
            }
            git::Action::ListBranches { root } => {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let tx = self.tx.clone();
                    rt.spawn_blocking(move || {
                        let res = branch::list_blocking(&root);
                        let _ = tx.send((0, Msg::Git(git::Loaded::Branches(res))));
                    });
                }
            }
            git::Action::Switch { root, name, create } => {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let tx = self.tx.clone();
                    rt.spawn_blocking(move || {
                        let res = branch::switch_blocking(&root, &name, create);
                        let _ = tx.send((0, Msg::Git(git::Loaded::Switched(res))));
                    });
                }
            }
        }
    }

    /// Toggles push notifications for the current tab; the first time it creates the ntfy server.
    fn toggle_notify(&mut self) {
        let id = self.tabs[self.current].id;
        let note = if crate::ntfy::url().is_some() {
            let t = &mut self.tabs[self.current];
            t.notify = !t.notify;
            if t.notify {
                settings::tr("notificaciones push activadas", "push notifications on")
            } else {
                settings::tr("notificaciones push desactivadas", "push notifications off")
            }
        } else if self.ntfy_starting {
            settings::tr(
                "el servidor ntfy se está iniciando…",
                "ntfy server is still starting…",
            )
        } else {
            self.ntfy_starting = true;
            let tx = self.tx.clone();
            tokio::task::spawn_blocking(move || {
                let r = crate::ntfy::setup().map_err(|e| format!("{e:#}"));
                let _ = tx.send((id, Msg::Ntfy(r)));
            });
            settings::tr(
                "creando el servidor ntfy con docker (la primera vez descarga la imagen)…",
                "creating the ntfy server with docker (first run pulls the image)…",
            )
        };
        self.tabs[self.current].push(Item::Note(note.into()));
    }

    fn on_ntfy_ready(&mut self, id: usize, r: Result<crate::ntfy::Server, String>) {
        self.ntfy_starting = false;
        let text = match r {
            Ok(s) => {
                if let Some(u) = crate::ntfy::url() {
                    crate::ntfy::publish(&u, "Copilot Hive connected");
                }
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                    t.notify = true;
                }
                format!(
                    "{} {}  ·  topic: {}",
                    settings::tr(
                        "servidor ntfy listo. En la app ntfy del móvil: ajustes → añadir servidor predeterminado/usar otro servidor:",
                        "ntfy server ready. In the phone's ntfy app: use another server:",
                    ),
                    s.base,
                    s.topic
                )
            }
            Err(e) => format!(
                "{}: {e}",
                settings::tr(
                    "no se pudo crear el servidor ntfy",
                    "could not create the ntfy server"
                )
            ),
        };
        let idx = self
            .tabs
            .iter()
            .position(|t| t.id == id)
            .unwrap_or(self.current);
        if let Some(t) = self.tabs.get_mut(idx) {
            t.push(Item::Note(text));
        }
    }

    /// Opens the past-sessions list for the current tab's folder.
    fn start_update(&mut self) {
        let note = if self.updating {
            settings::tr("actualización en curso…", "update already running")
        } else if self.new_version.is_none() {
            settings::tr("ya tienes la última versión", "already up to date")
        } else {
            self.updating = true;
            let tx = self.tx.clone();
            tokio::task::spawn_blocking(move || {
                let r = crate::update::install().map_err(|e| format!("{e:#}"));
                let _ = tx.send((0, Msg::Updated(r)));
            });
            settings::tr("actualizando…", "updating…")
        };
        if let Some(t) = self.tabs.get_mut(self.current) {
            t.push(Item::Note(note.into()));
        }
    }

    fn open_history(&mut self) {
        self.open_history_of(None);
    }

    /// `recorded` is the folder exactly as Copilot stored it (the tab's `cwd` is canonicalized).
    fn open_history_of(&mut self, recorded: Option<String>) {
        let t = &self.tabs[self.current];
        let (h, req) = history::History::open(&t.name);
        let cwd = recorded.unwrap_or_else(|| t.cwd.clone());
        let tx = self.tx.clone();
        self.history = Some(h);
        tokio::task::spawn_blocking(move || {
            let sessions = crate::history::root()
                .map(|r| crate::history::list(&r, &cwd))
                .unwrap_or_default();
            let _ = tx.send((0, Msg::History(history::Loaded::List(req, sessions))));
        });
    }

    fn open_jump(&mut self) {
        let mut items: Vec<jump::Item> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(tab, t)| jump::Item {
                target: jump::Target::Tab(tab),
                name: t.name.clone(),
                group: t.group.clone(),
            })
            .collect();
        let home = std::env::var("HOME").unwrap_or_default();
        let folders = crate::history::root()
            .map(|r| crate::history::folders(&r))
            .unwrap_or_default();
        for (cwd, _) in folders {
            let open = self
                .tabs
                .iter()
                .any(|t| t.cwd == cwd || t.extra_dirs.contains(&cwd));
            if open {
                continue;
            }
            let name = std::path::Path::new(&cwd)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| cwd.clone());
            let shown = match cwd.strip_prefix(&home) {
                Some(rest) if !home.is_empty() => format!("~{rest}"),
                _ => cwd.clone(),
            };
            items.push(jump::Item {
                target: jump::Target::Folder(cwd),
                name,
                group: Some(format!("↺ {shown}")),
            });
        }
        self.jump = Some(jump::Jump::new(items));
    }

    /// Lists the single-project tabs (deduplicated by folder) for the multi-project picker.
    fn open_multi_picker(&mut self, saved: bool) {
        let mut items: Vec<multi::Item> = vec![];
        let mut sel = 0;
        for (i, t) in self.tabs.iter().enumerate() {
            if t.extra_dirs.is_empty() && items.iter().all(|it| it.cwd != t.cwd) {
                if i == self.current {
                    sel = items.len();
                }
                items.push(multi::Item {
                    name: t.name.clone(),
                    cwd: t.cwd.clone(),
                    group: t.group.clone(),
                });
            }
        }
        let p = multi::Picker::new(items, sel, multi::load());
        self.multi = Some(if saved { p.show_saved() } else { p });
    }

    /// Starts one session in the first folder with the others added via `--add-dir`.
    fn open_multi(&mut self, saved: multi::Saved) {
        let Some((first, rest)) = saved.dirs.split_first() else {
            return;
        };
        let id = self.next_id;
        self.next_id += 1;
        let mut tab = spawn_tab(
            id,
            saved.label().to_string(),
            first.clone(),
            rest.to_vec(),
            None,
            &self.tx,
        );
        tab.group = Some(multi::GROUP.into());
        self.tabs.push(tab);
        self.current = self.tabs.len() - 1;
    }

    fn move_dash_sel(&mut self, delta: isize) {
        let t = &mut self.tabs[self.current];
        let rows = dashboard::rows(t);
        let i = rows
            .iter()
            .position(|r| Some(&r.name) == t.dash_sel.as_ref())
            .unwrap_or(0);
        let j = i
            .saturating_add_signed(delta)
            .min(rows.len().saturating_sub(1));
        t.dash_sel = rows.get(j).map(|r| r.name.clone());
    }

    /// `m`: model of the session (or of the selected agent in the full dashboard); `e`: effort.
    fn open_selector(&mut self, model: bool) {
        let t = &mut self.tabs[self.current];
        let agent = (model && self.dash == Dash::Full)
            .then(|| dashboard::rows(t))
            .and_then(|rows| {
                let sel = t.dash_sel.as_ref();
                rows.into_iter()
                    .find(|r| Some(&r.name) == sel || sel.is_none())
            })
            .filter(|r| r.name != "main")
            .map(|r| r.name);
        let (opt_id, title) = if model {
            ("model", settings::tr("Modelo", "Model"))
        } else {
            ("reasoning_effort", "Reasoning effort")
        };
        let Some(opt) = t.config_opt(opt_id).filter(|o| !o.options.is_empty()) else {
            t.push(Item::Note(tr_fmt!(
                "{title}: opción no disponible en esta sesión",
                "{title}: option not available in this session"
            )));
            return;
        };
        let items = opt.options.clone();
        let (title, target, current) = match agent {
            Some(a) => (
                tr_fmt!("🔒 Modelo obligatorio de {a}", "🔒 Required model of {a}"),
                SelTarget::AgentModel(a.clone()),
                t.assigned.get(&a).cloned().unwrap_or_default(),
            ),
            None => (
                title.to_string(),
                SelTarget::Config(opt_id.into()),
                opt.current.clone(),
            ),
        };
        let sel = items.iter().position(|(v, _)| *v == current).unwrap_or(0);
        self.selector = Some(Selector {
            title,
            target,
            items,
            sel,
        });
    }

    fn on_selector_key(&mut self, code: KeyCode) {
        let Some(s) = &mut self.selector else { return };
        match code {
            KeyCode::Up | KeyCode::Char('k') => s.sel = s.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                s.sel = (s.sel + 1).min(s.items.len().saturating_sub(1))
            }
            KeyCode::Enter => {
                let Some(s) = self.selector.take() else {
                    return;
                };
                let Some((value, _)) = s.items.get(s.sel) else {
                    return;
                };
                let t = &mut self.tabs[self.current];
                match s.target {
                    SelTarget::Config(id) => t.set_config(&id, value),
                    SelTarget::AgentModel(a) => assign_model(t, &a, value, agents::settings_path()),
                }
            }
            KeyCode::Esc => self.selector = None,
            _ => {}
        }
    }

    /// Cycles through the tabs of the current group.
    fn switch_by(&mut self, delta: isize) -> bool {
        let tabs = self.group_tabs();
        if tabs.is_empty() {
            return false;
        }
        let at = tabs.iter().position(|&i| i == self.current).unwrap_or(0);
        self.current = tabs[(at as isize + delta).rem_euclid(tabs.len() as isize) as usize];
        false
    }

    /// Cycles through all projects in the order the sidebar lists them.
    fn switch_sidebar(&mut self, delta: isize) -> bool {
        let order = widgets::sidebar_order(self);
        if let Some(at) = order.iter().position(|&i| i == self.current) {
            self.current = order[(at as isize + delta).rem_euclid(order.len() as isize) as usize];
            self.empty_view = None;
        }
        false
    }

    fn jump_attention(&mut self) -> bool {
        let n = self.tabs.len();
        if let Some(i) = (1..=n)
            .map(|d| (self.current + d) % n)
            .find(|&i| self.tabs[i].needs_attention())
        {
            self.current = i;
        }
        false
    }
}

/// Starting directory for the Open browser: tab `cwd`, else `$HOME`, else `.`.
fn start_dir(cwd: &str) -> PathBuf {
    let p = PathBuf::from(cwd);
    let chosen = if !cwd.is_empty() && p.is_dir() {
        p
    } else {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|h| h.is_dir())
            .unwrap_or_else(|| PathBuf::from("."))
    };
    std::fs::canonicalize(&chosen).unwrap_or(chosen)
}

fn spawn_read_dir(req: u64, dir: PathBuf, show_hidden: bool, tx: &Tx) {
    let tx = tx.clone();
    tokio::task::spawn_blocking(move || {
        let entries = open::read_dir(&dir, show_hidden);
        let _ = tx.send((0, Msg::Open(open::Loaded { req, entries })));
    });
}

/// Draft that asks Copilot to run the given subagent.
fn subagent_prompt(name: &str) -> String {
    format!(
        "{} {name} {} ",
        settings::tr("Usa el subagente", "Use the subagent"),
        settings::tr("para:", "for:")
    )
}

/// Persists a mandatory subagent model in the Copilot user settings and records it.
fn assign_model(t: &mut Tab, agent: &str, model: &str, path: Option<PathBuf>) {
    let r = path
        .context("HOME is not set")
        .and_then(|p| agents::set_model(&p, agent, model));
    let note = match r {
        Ok(()) => {
            t.assigned.insert(agent.into(), model.into());
            tr_fmt!(
                "🔒 {agent} → {model} (settings.json, modelPolicy required; vale para subagentes nuevos)",
                "🔒 {agent} → {model} (settings.json, modelPolicy required; applies to new subagents)"
            )
        }
        Err(e) => tr_fmt!(
            "no se pudo fijar el modelo de {agent}: {e:#}",
            "could not set the model of {agent}: {e:#}"
        ),
    };
    t.push(Item::Note(note));
}

/// `focus`: tab to open on (`--here`); `None` uses the first project, or the most recent one if enabled.
pub async fn run(
    projects: Vec<Project>,
    focus: Option<usize>,
    lazy: bool,
    no_sound: bool,
) -> Result<()> {
    if projects.is_empty() {
        bail!("no projects configured (add [[projects]] entries to the config file)");
    }
    settings::load(lazy);
    if no_sound {
        settings::disable_sound();
    }
    let lazy = settings::lazy();
    let pick_recent = focus.is_none() && settings::open_recent();
    let focus = focus.unwrap_or(0);
    let (tx, mut rx) = unbounded_channel();
    let mut tabs = vec![];
    for (i, p) in projects.iter().enumerate() {
        let cwd = std::fs::canonicalize(&p.path)
            .with_context(|| format!("bad project path {}", p.path.display()))?
            .to_string_lossy()
            .into_owned();
        let mut tab = new_tab(i, p.name.clone(), cwd, vec![], None);
        if !lazy {
            start_tab(&mut tab, &tx);
        }
        tab.group = p.group.clone();
        let settings = agents::settings_path();
        for (agent, model) in &p.agent_models {
            if tab.assigned.get(agent) != Some(model) {
                assign_model(&mut tab, agent, model, settings.clone());
            }
        }
        if p.allow_all {
            tab.allow_all = true;
            tab.config_allow_all = true;
            tab.push(Item::Note(
                settings::tr(
                    "↯ allow_all=true en la config: se aprobarán todos los permisos",
                    "↯ allow_all=true in config: every permission will be approved",
                )
                .into(),
            ));
            tab.set_config("allow_all", "on");
        }
        if let Some(m) = &p.model {
            tab.set_config("model", m);
        }
        tabs.push(tab);
    }
    let month = crate::history::current_month();
    {
        let tx = tx.clone();
        let prefix = month.prefix;
        // 1-day safety margin around UTC month boundary for filesystem mtimes.
        let min_mtime = month.start.checked_sub(Duration::from_secs(86_400));
        tokio::task::spawn_blocking(move || {
            let map = crate::history::root()
                .map(|r| crate::history::month_usage(&r, &prefix, min_mtime))
                .unwrap_or_default();
            let _ = tx.send((0, Msg::MonthUsage(map)));
        });
    }
    {
        let tx = tx.clone();
        let cwds: Vec<String> = tabs.iter().map(|t| t.cwd.clone()).collect();
        tokio::task::spawn_blocking(move || {
            let mut map = crate::history::root()
                .map(|r| crate::history::last_prompts(&r))
                .unwrap_or_default();
            // Copilot records the folder as given; tabs hold it canonicalized.
            for (cwd, ts) in map.clone() {
                if let Ok(c) = std::fs::canonicalize(&cwd) {
                    map.entry(c.to_string_lossy().into_owned()).or_insert(ts);
                }
            }
            map.retain(|k, _| cwds.contains(k));
            let _ = tx.send((0, Msg::LastPrompts(map)));
        });
    }
    let (splash_tx, splash_rx) = std::sync::mpsc::channel();
    {
        let tx = tx.clone();
        tokio::task::spawn_blocking(move || {
            if let Some(tag) = crate::update::newer_release() {
                let _ = splash_tx.send(tag.clone());
                let _ = tx.send((0, Msg::NewVersion(tag)));
            }
        });
    }
    let db_names = projects
        .iter()
        .filter_map(|p| Some((p.name.clone(), p.db_name.clone()?)))
        .collect();
    let db_keys = projects
        .iter()
        .filter_map(|p| Some((p.name.clone(), crate::secrets::Keys::of(p)?)))
        .collect();
    let mut app = App {
        db_names,
        db_keys,
        new_version: None,
        updating: false,
        ntfy_starting: false,
        saved_n: multi::load().len(),
        next_id: tabs.len(),
        recent: tabs.get(focus).map(|t| vec![t.id]).unwrap_or_default(),
        tabs,
        current: focus,
        dash: Dash::Side,
        focus: Pane::Transcript,
        dash_scroll: SideScroll::default(),
        pick_recent: pick_recent.then_some(focus),
        panes: vec![],
        help: false,
        tour: None,
        confirm: None,
        selector: None,
        history: None,
        open: None,
        git: None,
        pr: None,
        settings: None,
        mcp: None,
        multi: None,
        jump: None,
        finder: None,
        root_pick: None,
        empty_view: None,
        prompts: None,
        k8s_forwards: k8s::Forwards::default(),
        month_label: month.label,
        month_sessions: HashMap::new(),
        month_loaded: false,
        tx,
        tick: 0,
    };
    app.refresh_branches();
    struct TermGuard;
    impl Drop for TermGuard {
        fn drop(&mut self) {
            let _ = execute!(
                std::io::stdout(),
                DisableMouseCapture,
                DisableBracketedPaste
            );
        }
    }
    // ratatui::init installs a panic hook that restores the terminal; wrap it to also disable mouse capture and bracketed paste.
    let mut term = ratatui::init();
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(
            std::io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste
        );
        prev_hook(info);
    }));
    let r = match execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste) {
        Ok(()) => {
            let _guard = TermGuard;
            if !settings::skip_intro() {
                let _ = splash::play(&mut term, &splash_rx);
            }
            event_loop(&mut term, &mut app, &mut rx).await
        }
        Err(e) => Err(e.into()),
    };
    ratatui::restore();
    let _ = execute!(std::io::stdout(), SetTitle("hive"));
    r
}

const TICK: Duration = Duration::from_millis(100);

/// Redraws only on messages, input, resize, or an animation tick while something is animating.
async fn event_loop(
    term: &mut DefaultTerminal,
    app: &mut App,
    rx: &mut UnboundedReceiver<(usize, Msg)>,
) -> Result<()> {
    let (mut dirty, mut last_tick) = (true, Instant::now());
    let mut title = String::new();
    loop {
        if let Some(t) = app.tabs.get_mut(app.current)
            && t.pending.is_some()
        {
            start_tab(t, &app.tx);
            dirty = true;
        }
        let new_title = app.window_title();
        if new_title != title {
            title = new_title;
            execute!(std::io::stdout(), SetTitle(&title))?;
        }
        while let Ok((i, m)) = rx.try_recv() {
            app.on_msg(i, m);
            dirty = true;
        }
        while event::poll(Duration::ZERO)? {
            match event::read()? {
                Term::Key(k) if k.kind != KeyEventKind::Release => {
                    dirty = true;
                    if app.on_key(k) {
                        return Ok(());
                    }
                }
                Term::Mouse(m) => {
                    if app.on_mouse(m) {
                        dirty = true;
                    }
                    app.track_current();
                }
                Term::Paste(text) => {
                    if app.on_paste(&text) {
                        dirty = true;
                    }
                }
                Term::Resize(..) => dirty = true,
                _ => {}
            }
        }
        if last_tick.elapsed() >= TICK {
            last_tick = Instant::now();
            app.tick += 1;
            app.poll_db();
            app.poll_pr();
            dirty |= app.poll_k8s();
            if app.tick.is_multiple_of(10) {
                dirty |= app.refresh_branches();
            }
            // Idle blink: redraw when the eyes close and when they reopen.
            dirty |= app.animating()
                || app.tour.is_some()
                || widgets::eyes_closed(app.tick, false)
                || widgets::eyes_closed(app.tick - 1, false)
                || widgets::patrol_idle_tick(app.tick)
                || widgets::quip(app.tick).is_some() != widgets::quip(app.tick - 1).is_some();
        }
        if std::mem::take(&mut dirty) {
            term.draw(|f| widgets::draw(app, f))?;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_tab_branch_label_and_detail() {
        let mut t = tab("a + b");
        t.branches = vec![("a".into(), "master".into()), ("b".into(), "master".into())];
        assert_eq!(t.branch_label().as_deref(), Some("master"));
        t.branches[1].1 = "dev".into();
        assert!(t.branch_label().is_some_and(|l| l.starts_with("2 ")));
        assert_eq!(t.branch_detail().as_deref(), Some("a:master  b:dev"));
        t.branches.clear();
        assert_eq!(t.branch_label(), None);
    }

    pub(super) fn tab(name: &str) -> Tab {
        let (prompts, _) = unbounded_channel();
        let (ctl, _) = unbounded_channel();
        let mut t = Tab::new(name.into(), prompts, ctl, vec![], HashMap::new());
        t.life = Life::Ready;
        t
    }

    pub(super) fn app(mut tabs: Vec<Tab>) -> App {
        tabs.iter_mut().enumerate().for_each(|(i, t)| t.id = i);
        App {
            db_names: HashMap::new(),
            db_keys: HashMap::new(),
            saved_n: 0,
            new_version: None,
            updating: false,
            ntfy_starting: false,
            next_id: tabs.len(),
            recent: tabs.first().map(|t| vec![t.id]).unwrap_or_default(),
            tabs,
            current: 0,
            dash: Dash::Side,
            focus: Pane::Transcript,
            dash_scroll: SideScroll::default(),
            pick_recent: None,
            panes: vec![],
            help: false,
            tour: None,
            confirm: None,
            selector: None,
            history: None,
            open: None,
            git: None,
            pr: None,
            settings: None,
            mcp: None,
            multi: None,
            jump: None,
            finder: None,
            root_pick: None,
            empty_view: None,
            prompts: None,
            k8s_forwards: k8s::Forwards::default(),
            month_label: crate::history::current_month().label,
            month_sessions: HashMap::new(),
            month_loaded: false,
            tx: unbounded_channel().0,
            tick: 0,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn scroll_pauses_and_flags_new_output() {
        let mut s = Scroll::default();
        s.sync(50, 10);
        assert_eq!((s.off, s.unseen), (0, false));
        s.up(5);
        s.sync(50, 10);
        assert_eq!(s.off, 5);
        s.sync(53, 10); // new output while scrolled up: view stays put
        assert_eq!((s.off, s.unseen), (8, true));
        s.up(1000);
        s.sync(53, 10);
        assert_eq!(s.off, 43); // clamped to the top
        s.down(1000);
        s.sync(53, 10);
        assert_eq!((s.off, s.unseen), (0, false));
    }

    #[test]
    fn backtick_toggles_between_last_two_tabs() {
        let mut a = app(vec![tab("a"), tab("b"), tab("c")]);
        a.on_key(key(KeyCode::Tab));
        a.on_key(key(KeyCode::Tab));
        assert_eq!(a.current, 2);
        a.on_key(key(KeyCode::Char('`')));
        assert_eq!(a.current, 1);
        a.on_key(key(KeyCode::Char('`')));
        assert_eq!(a.current, 2); // toggles, doesn't walk further back
        a.on_key(key(KeyCode::Char('§')));
        assert_eq!(a.current, 1);
    }

    #[test]
    fn groups_scope_tab_cycling_and_alt_numbers() {
        let g = |n: &str, g: &str| {
            let mut t = tab(n);
            t.group = Some(g.into());
            t
        };
        let mut a = app(vec![g("a", "X"), g("b", "Y"), g("c", "X"), g("d", "Y")]);
        a.on_key(key(KeyCode::Tab));
        a.on_key(key(KeyCode::Char('r')));
        a.on_key(key(KeyCode::Enter));
        assert_eq!(a.current, 0); // most recent other tab
        a.on_key(key(KeyCode::Tab));
        assert_eq!(a.current, 2); // skips "b": different group
        a.on_key(key(KeyCode::Tab));
        assert_eq!(a.current, 0);
        a.on_key(key(KeyCode::BackTab));
        assert_eq!(a.current, 2);
        a.on_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT));
        assert_eq!(a.current, 2);
        a.on_key(key(KeyCode::Char('}')));
        assert_eq!(a.current, 1); // first tab of the next group
        a.on_key(key(KeyCode::Char('{')));
        assert_eq!(a.current, 0);
        a.on_key(key(KeyCode::Char('{')));
        assert!(a.custom_empty()); // the custom group comes first, even when empty
        assert!(a.group_tabs().is_empty());
        a.multi = None; // the saved-sessions list may open here
        a.on_key(key(KeyCode::Char('x'))); // keys can't reach the hidden tab
        assert!(a.tabs[0].editor.is_empty() && a.tabs.len() == 4);
        a.on_key(key(KeyCode::Char('{')));
        assert_eq!((a.custom_empty(), a.current), (false, 1)); // wraps around
        assert_eq!(a.groups()[0], Some(multi::GROUP));
    }

    #[test]
    fn alt_up_down_cycles_projects_in_sidebar_order() {
        let mut a = app(vec![tab("a"), tab("b"), tab("c")]);
        a.tabs[2].last_session = Some("2026-12-15T10:00:00Z".into());
        a.tabs[1].last_session = Some("2026-12-14T10:00:00Z".into());
        // sidebar order: c, b, a
        a.current = 2;
        a.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT));
        assert_eq!(a.current, 1);
        a.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT));
        a.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT));
        assert_eq!(a.current, 2); // wraps
        a.on_key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert_eq!(a.current, 0);
    }

    #[test]
    fn open_recent_switches_once_scan_arrives_unless_user_moved() {
        let scan = || {
            Msg::LastPrompts(HashMap::from([
                ("/b".to_string(), "2026-12-15T10:00:00Z".to_string()),
                ("/c".to_string(), "2026-12-14T10:00:00Z".to_string()),
            ]))
        };
        let mk = || {
            let mut a = app(vec![tab("a"), tab("b"), tab("c")]);
            a.tabs[1].cwd = "/b".into();
            a.tabs[2].cwd = "/c".into();
            a.pick_recent = Some(a.tabs[0].id);
            a
        };
        let mut a = mk();
        a.on_msg(0, scan());
        assert_eq!(a.current, 1);
        assert_eq!(a.recent[0], a.tabs[1].id);

        let mut a = mk();
        a.current = 2; // user already moved
        a.on_msg(0, scan());
        assert_eq!(a.current, 2);

        let mut a = mk();
        a.pick_recent = None; // setting off
        a.on_msg(0, scan());
        assert_eq!(a.current, 0);
    }

    #[test]
    fn keys_draft_per_tab_and_quit_rules() {
        let mut a = app(vec![tab("a"), tab("b")]);
        assert!(!a.on_key(key(KeyCode::Char('i'))));
        a.on_key(key(KeyCode::Char('q'))); // typed, not quit
        assert_eq!(a.tabs[0].editor.text, "q");
        a.on_key(key(KeyCode::Tab));
        assert_eq!(a.current, 1);
        assert!(a.tabs[1].editor.is_empty());
        a.on_key(key(KeyCode::BackTab));
        assert_eq!(a.tabs[0].editor.text, "q");
        a.on_key(key(KeyCode::Esc));
        assert!(!a.tabs[0].typing);
        a.tabs[1].busy = true;
        assert!(!a.on_key(key(KeyCode::Char('q'))));
        assert!(a.confirm == Some(Confirm::Quit));
        assert!(a.on_key(key(KeyCode::Char('y'))));
        a.tabs[1].busy = false;
        assert!(a.on_key(key(KeyCode::Char('q'))));
    }

    #[test]
    fn esc_cancel_turn_needs_confirmation() {
        let mut a = app(vec![tab("a")]);
        let (ctl_tx, mut ctl_rx) = unbounded_channel();
        a.tabs[0].ctl = ctl_tx;

        // Idle: Esc does nothing and does not arm confirmation.
        a.on_key(key(KeyCode::Esc));
        assert!(a.confirm.is_none());
        assert!(ctl_rx.try_recv().is_err());

        // Working: first Esc arms confirmation; a second Esc dismisses without cancelling.
        a.tabs[0].busy = true;
        a.on_key(key(KeyCode::Esc));
        assert!(a.confirm == Some(Confirm::CancelTurn));
        assert!(ctl_rx.try_recv().is_err());
        a.on_key(key(KeyCode::Esc));
        assert!(a.confirm.is_none());
        assert!(ctl_rx.try_recv().is_err());

        // Working: Esc followed by 'y' sends Ctl::Cancel.
        a.on_key(key(KeyCode::Esc));
        a.on_key(key(KeyCode::Char('y')));
        assert!(a.confirm.is_none());
        assert!(matches!(ctl_rx.try_recv(), Ok(Ctl::Cancel)));
    }

    #[test]
    fn close_tab_rules_and_late_messages() {
        let mut a = app(vec![tab("a"), tab("b"), tab("c")]);
        a.current = 1;
        a.on_key(key(KeyCode::Char('x')));
        assert_eq!((a.tabs.len(), a.current), (2, 1));
        assert_eq!(a.tabs[1].name, "c");
        a.on_msg(1, Msg::Warn("late".into())); // id 1 was closed
        assert!(a.tabs.iter().all(|t| t.items.is_empty()));
        a.on_msg(2, Msg::Warn("hi".into())); // id 2 now sits at position 1
        assert_eq!(a.tabs[1].items.len(), 1);
        a.tabs[1].busy = true;
        a.on_key(key(KeyCode::Char('x')));
        assert!(a.confirm == Some(Confirm::CloseTab) && a.tabs.len() == 2);
        a.on_key(key(KeyCode::Char('y')));
        assert_eq!((a.tabs.len(), a.current), (1, 0));
        a.on_key(key(KeyCode::Char('x')));
        assert_eq!(a.tabs.len(), 1);
    }

    #[test]
    fn enter_in_full_dashboard_drafts_subagent_prompt() {
        let def = |n: &str| crate::agents::AgentDef {
            name: n.into(),
            description: String::new(),
            model: None,
            builtin: true,
        };
        let mut a = app(vec![tab("a")]);
        a.tabs[0].defs = vec![def("explore")].into();
        a.dash = Dash::Full;
        a.tabs[0].dash_sel = Some("explore".into());
        a.on_key(key(KeyCode::Enter));
        assert_eq!(a.tabs[0].editor.text, subagent_prompt("explore"));
        assert!(a.tabs[0].typing && a.dash == Dash::Side);
        // "main" and an existing draft are left untouched
        for (sel, draft) in [("main", ""), ("explore", "draft")] {
            let mut a = app(vec![tab("a")]);
            a.tabs[0].defs = vec![def("explore")].into();
            a.dash = Dash::Full;
            a.tabs[0].dash_sel = Some(sel.into());
            draft.chars().for_each(|c| a.tabs[0].editor.insert(c));
            a.on_key(key(KeyCode::Enter));
            assert_eq!(a.tabs[0].editor.text, draft);
        }
    }

    #[test]
    fn window_title_icon_reflects_aggregate_state() {
        let mut a = app(vec![tab("a"), tab("b")]);
        assert_eq!(a.window_title(), "💤 a");
        a.tabs[1].busy = true;
        assert_eq!(a.window_title(), "🧠 a");
        let (reply, _rx) = tokio::sync::oneshot::channel();
        a.tabs[1].perm = Some(Perm {
            params: serde_json::json!({}),
            reply,
        });
        assert_eq!(a.window_title(), "❓ a");
        a.tabs[0].notify = true;
        assert_eq!(a.window_title(), "❓🔔 a");
    }

    #[test]
    fn allow_all_needs_confirmation_and_approves_pending_permission() {
        let mut a = app(vec![tab("a")]);
        let (reply, mut rx) = tokio::sync::oneshot::channel();
        a.tabs[0].perm = Some(Perm {
            params: serde_json::json!({"options":[{"optionId":"ok","kind":"allow_once"}]}),
            reply,
        });
        a.on_key(key(KeyCode::Char('A')));
        assert!(a.confirm == Some(Confirm::AllowAll) && !a.tabs[0].allow_all);
        a.on_key(key(KeyCode::Char('y')));
        assert!(a.tabs[0].allow_all && a.tabs[0].perm.is_none());
        assert_eq!(rx.try_recv().ok().flatten().as_deref(), Some("ok"));
        // later requests are approved without showing the modal
        let (reply, mut rx) = tokio::sync::oneshot::channel();
        let p = Perm {
            params: serde_json::json!({"options":[{"optionId":"ok","kind":"allow_once"}]}),
            reply,
        };
        a.on_msg(0, Msg::Perm(p));
        assert!(a.tabs[0].perm.is_none());
        assert_eq!(rx.try_recv().ok().flatten().as_deref(), Some("ok"));
        // ACP says it is off: the UI follows
        let off = acp::ConfigOpt {
            id: "allow_all".into(),
            current: "off".into(),
            options: vec![],
        };
        a.on_msg(0, Msg::Update(Update::Config(vec![off])));
        assert!(!a.tabs[0].allow_all);
    }

    #[test]
    fn kamikaze_approves_everything_and_reverts_when_turned_off() {
        let mut configured = tab("b");
        configured.config_allow_all = true;
        let mut a = app(vec![tab("a"), configured]);
        let perm = || {
            let (reply, rx) = tokio::sync::oneshot::channel();
            let params = serde_json::json!({"options":[{"optionId":"ok","kind":"allow_once"}]});
            (Perm { params, reply }, rx)
        };
        let (p, mut pending) = perm();
        a.tabs[1].perm = Some(p);
        // Turn it on from the settings menu (ninth row).
        a.on_key(key(KeyCode::Char('S')));
        for _ in 0..8 {
            a.on_key(key(KeyCode::Down));
        }
        a.on_key(key(KeyCode::Enter));
        a.on_key(key(KeyCode::Esc));
        assert!(a.tabs.iter().all(|t| t.allow_all));
        assert_eq!(pending.try_recv().ok().flatten().as_deref(), Some("ok"));
        // `A` cannot turn it off, and neither can the agent's config.
        a.on_key(key(KeyCode::Char('A')));
        let off = acp::ConfigOpt {
            id: "allow_all".into(),
            current: "off".into(),
            options: vec![],
        };
        a.on_msg(0, Msg::Update(Update::Config(vec![off])));
        assert!(a.tabs[0].allow_all && a.confirm.is_none());
        let (p, mut rx) = perm();
        a.on_msg(0, Msg::Perm(p));
        assert_eq!(rx.try_recv().ok().flatten().as_deref(), Some("ok"));
        // Off again: only the project with `allow_all` in its config keeps it.
        a.on_key(key(KeyCode::Char('S')));
        for _ in 0..8 {
            a.on_key(key(KeyCode::Down));
        }
        a.on_key(key(KeyCode::Enter));
        assert!(!a.tabs[0].allow_all && a.tabs[1].allow_all);
    }

    #[test]
    fn tool_updates_merge_by_id() {
        let mut t = tab("a");
        t.on_update(Update::Tool {
            id: "1".into(),
            title: Some("ls".into()),
            kind: Some("execute".into()),
            status: Some("in_progress".into()),
        });
        t.on_update(Update::Tool {
            id: "1".into(),
            title: None,
            kind: None,
            status: Some("completed".into()),
        });
        assert_eq!(t.items.len(), 1);
        assert!(
            matches!(&t.items[0], Item::Tool { title, state: ToolState::Ok, .. } if title == "ls")
        );
    }

    #[tokio::test]
    async fn open_modal_creates_and_focuses_new_tab() {
        let dir =
            std::env::temp_dir().join(format!("copilot-hive-open-tab-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let canonical = std::fs::canonicalize(&dir).unwrap();

        let mut a = app(vec![tab("initial")]);
        a.tabs[0].cwd = canonical.to_string_lossy().into_owned();
        a.on_key(key(KeyCode::Char('o')));
        assert!(a.open.is_some());

        a.on_key(key(KeyCode::Char('o')));
        assert!(a.open.is_none());
        assert_eq!(a.tabs.len(), 2);
        assert_eq!(a.current, 1);
        assert_eq!(
            a.tabs[1].name,
            canonical.file_name().unwrap().to_string_lossy()
        );
        assert_eq!(a.tabs[1].cwd, canonical.to_string_lossy());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn multi_picker_starts_session_with_extra_dirs() {
        let mut ts: Vec<Tab> = ["a", "b", "c"]
            .iter()
            .map(|n| {
                let mut t = tab(n);
                t.cwd = format!("/tmp/hive-nonexistent/{n}");
                t.group = Some("G".into());
                t
            })
            .collect();
        ts[1].extra_dirs = vec!["/x".into()]; // a multi tab is not offered
        let mut a = app(ts);
        a.on_key(key(KeyCode::Char('g')));
        assert!(a.multi.is_some());
        a.on_key(key(KeyCode::Char(' '))); // a
        a.on_key(key(KeyCode::Char('j')));
        a.on_key(key(KeyCode::Char(' '))); // c (b is skipped)
        a.on_key(key(KeyCode::Enter));
        assert!(a.multi.is_some()); // alias prompt
        a.on_key(key(KeyCode::Enter));
        assert!(a.multi.is_none());
        assert_eq!(a.tabs.len(), 4);
        let t = &a.tabs[3];
        assert_eq!(t.name, "a + c");
        assert_eq!(t.cwd, "/tmp/hive-nonexistent/a");
        assert_eq!(t.extra_dirs, ["/tmp/hive-nonexistent/c"]);
        assert_eq!((a.current, t.group.as_deref()), (3, Some(multi::GROUP)));
    }

    #[test]
    fn group_session_aggregates_member_projects_for_db() {
        let mut ts: Vec<Tab> = ["a", "b", "g"].iter().map(|n| tab(n)).collect();
        for (t, d) in ts.iter_mut().zip(["/w/a", "/w/b", "/w/a"]) {
            t.cwd = d.into();
        }
        ts[2].extra_dirs = vec!["/w/b".into(), "/w/unknown".into()];
        let a = app(ts);
        assert_eq!(a.db_projects(0), ["a"]);
        assert_eq!(a.db_projects(2), ["a", "b", "unknown"]);
    }

    #[test]
    fn prompts_modal_saves_draft_and_applies_to_editor() {
        let mut a = app(vec![tab("a"), tab("b")]);
        // Type a draft in tab a and press Ctrl+S
        a.on_key(key(KeyCode::Char('i')));
        for c in "revisa el diff".chars() {
            a.on_key(key(KeyCode::Char(c)));
        }
        a.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(a.prompts.is_some());
        for c in "review".chars() {
            a.on_key(key(KeyCode::Char(c)));
        }
        a.on_key(key(KeyCode::Enter)); // saves and returns to list
        a.tabs[0].editor.take();
        a.on_key(key(KeyCode::Enter)); // applies selected prompt to editor
        assert!(a.prompts.is_none());
        assert!(a.tabs[0].typing);
        assert_eq!(a.tabs[0].editor.text, "revisa el diff");
    }

    #[test]
    fn prompts_empty_draft_and_full_dashboard_apply() {
        let mut a = app(vec![tab("a")]);
        // Ctrl+S with whitespace-only draft pushes a note instead of opening modal
        a.on_key(key(KeyCode::Char('i')));
        a.on_key(key(KeyCode::Char(' ')));
        a.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(a.prompts.is_none());
        assert!(
            a.tabs[0]
                .items
                .iter()
                .any(|it| matches!(it, Item::Note(s) if !s.is_empty()))
        );

        // Leave typing, switch to Dash::Full, open prompts with 'p', create and apply
        a.tabs[0].editor.take();
        a.on_key(key(KeyCode::Esc));
        a.on_key(key(KeyCode::Char('s'))); // Dash::Full
        assert!(a.dash == Dash::Full);
        a.on_key(key(KeyCode::Char('p')));
        assert!(a.prompts.is_some());
        a.on_key(key(KeyCode::Char('n')));
        for c in "audit".chars() {
            a.on_key(key(KeyCode::Char(c)));
        }
        a.on_key(key(KeyCode::Tab));
        for c in "haz audit".chars() {
            a.on_key(key(KeyCode::Char(c)));
        }
        a.on_key(key(KeyCode::Enter)); // save
        a.on_key(key(KeyCode::Enter)); // apply
        assert!(a.prompts.is_none());
        assert!(a.dash == Dash::Side);
        assert!(a.tabs[0].typing);
        assert_eq!(a.tabs[0].editor.text, "haz audit");
    }

    #[test]
    fn paste_inserts_into_draft_without_sending_and_preserves_formatting() {
        let mut a = app(vec![tab("a")]);
        assert!(!a.tabs[0].typing);
        assert!(a.on_paste("  linea 1\r\n\r\n\t\x1b[1mlinea 2\x1b[0m\rlinea 3"));
        assert!(a.tabs[0].typing);
        assert!(!a.tabs[0].busy);
        assert!(a.tabs[0].items.is_empty());
        assert_eq!(a.tabs[0].editor.text, "  linea 1\n\n    linea 2\nlinea 3");

        // Ignored while a modal is open
        a.help = true;
        assert!(!a.on_paste("ignored"));
        a.help = false;

        // Pasting in prompts form goes to name (single line) or body (multiline)
        a.tabs[0].typing = false;
        a.on_key(key(KeyCode::Char('p')));
        a.on_key(key(KeyCode::Char('n')));
        assert!(a.on_paste("mi\nnombre"));
        a.on_key(key(KeyCode::Tab));
        assert!(a.on_paste("linea A\r\nlinea B"));
        a.on_key(key(KeyCode::Enter)); // save
        a.tabs[0].editor.take();
        a.on_key(key(KeyCode::Enter)); // apply
        assert_eq!(a.tabs[0].editor.text, "linea A\nlinea B");
    }

    #[test]
    fn tab_moves_between_elicit_fields() {
        let mut a = app(vec![tab("a"), tab("b")]);
        let (reply, _rx) = tokio::sync::oneshot::channel();
        a.on_msg(
            0,
            Msg::Elicit(Elicit {
                params: serde_json::json!({"message":"Q","requestedSchema":{"type":"object","properties":{
                    "a":{"type":"string","enum":["X","Y"]},"b":{"type":"string"}}}}),
                reply,
            }),
        );
        a.on_key(key(KeyCode::Tab));
        assert_eq!(a.current, 0);
        assert_eq!(a.tabs[0].elicit.as_ref().map(|e| e.focus_idx()), Some(1));
    }

    #[test]
    fn month_usage_merges_live_without_double_counting_and_survives_close() {
        let mut a = app(vec![tab("a"), tab("b")]);
        assert!(!a.month_loaded);

        // Live events arrive on tab 0 before disk scan finishes.
        a.on_msg(0, Msg::Session("s-live".into()));
        let u = |n: u64| {
            format!(
                r#"{{"type":"session.usage_record","data":{{"usage":{{"copilotUsage":{{"totalNanoAiu":{n}}}}}}}}}"#
            )
        };
        a.on_msg(0, Msg::Lines(vec![u(1_500_000_000)]));
        assert_eq!(a.month_sessions.get("s-live"), Some(&1_500_000_000));

        // Background scan returns an older/smaller snapshot for s-live + another closed session.
        let mut disk = HashMap::new();
        disk.insert("s-live".into(), 1_000_000_000);
        disk.insert("s-other".into(), 2_500_000_000);
        a.on_msg(0, Msg::MonthUsage(disk));
        assert!(a.month_loaded);
        // No double counting; keeps max for s-live + adds s-other = 4.0 cr.
        assert!((a.month_credits() - 4.0).abs() < 1e-9);

        // More live usage updates s-live in place (no double counting).
        a.on_msg(0, Msg::Lines(vec![u(500_000_000)]));
        assert!((a.month_credits() - 4.5).abs() < 1e-9);

        // Closing tab 0 preserves its accumulated monthly usage.
        a.on_key(key(KeyCode::Char('x')));
        assert_eq!(a.tabs.len(), 1);
        assert!((a.month_credits() - 4.5).abs() < 1e-9);
    }

    #[test]
    fn month_usage_handles_lines_before_session_resumed_replay_and_closed_tab0() {
        let cur = crate::history::current_month();
        let u = |ts: &str, n: u64| {
            format!(
                r#"{{"type":"session.usage_record","timestamp":"{ts}","data":{{"usage":{{"copilotUsage":{{"totalNanoAiu":{n}}}}}}}}}"#
            )
        };
        let cur_ts = format!("{}01T12:00:00Z", cur.prefix);
        let old_ts = "1999-12-31T23:59:59Z";

        // Lines arrive before Session id is known; recorded once Session arrives.
        let mut a = app(vec![tab("a"), tab("b")]);
        a.on_msg(0, Msg::Lines(vec![u(&cur_ts, 700_000_000)]));
        assert!(a.month_sessions.is_empty());
        a.on_msg(0, Msg::Session("s-early".into()));
        assert_eq!(a.month_sessions.get("s-early"), Some(&700_000_000));

        // Close tab 0 before Msg::MonthUsage arrives: scan result is still applied.
        a.on_key(key(KeyCode::Char('x')));
        let mut disk = HashMap::new();
        disk.insert("s-resumed".into(), 2_000_000_000);
        a.on_msg(0, Msg::MonthUsage(disk));
        assert!(a.month_loaded);
        assert!((a.month_credits() - 2.7).abs() < 1e-9);

        // Resumed session replays previous-month + partial current-month without dipping, then grows.
        let tid = a.tabs[0].id;
        a.on_msg(tid, Msg::Session("s-resumed".into()));
        a.on_msg(
            tid,
            Msg::Lines(vec![u(old_ts, 9_000_000_000), u(&cur_ts, 1_000_000_000)]),
        );
        assert!((a.month_credits() - 2.7).abs() < 1e-9);
        a.on_msg(tid, Msg::Lines(vec![u(&cur_ts, 1_500_000_000)]));
        assert!((a.month_credits() - 3.2).abs() < 1e-9);
    }

    #[test]
    fn tab_in_code_opens_project_picker_not_tab_switch() {
        let (d1, d2) = (std::env::temp_dir(), std::env::current_dir().unwrap());
        let mut t = tab("a");
        t.cwd = d1.to_string_lossy().into();
        t.extra_dirs = vec![d2.to_string_lossy().into()];
        let mut a = app(vec![t, tab("b")]);
        a.open_code(d1);
        a.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
        assert!(a.root_pick.is_none() && a.current == 0);
        a.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(a.root_pick.is_some() && a.current == 0);
    }

    #[test]
    fn ctrl_p_opens_finder_and_select_opens_code() {
        let mut t = tab("a");
        t.cwd = "/tmp".into();
        let mut a = app(vec![t]);
        a.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert!(a.finder.is_some());
        a.finder = None;
        let dir = std::env::temp_dir().join(format!("hive-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f.rs"), "fn f() {}\n").unwrap();
        a.show_in_code(dir.clone(), dir.join("f.rs"));
        assert_eq!(a.focus, Pane::Code);
        assert!(a.tabs[0].code.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn p_in_multi_session_asks_for_project_or_all() {
        let mut t = tab("a");
        t.cwd = "/tmp".into();
        t.extra_dirs = vec!["/var".into()];
        let mut a = app(vec![t]);
        a.on_key(key(KeyCode::Char('P')));
        assert!(a.root_pick.is_some() && a.pr.is_none());
        a.on_key(key(KeyCode::Char('3')));
        assert!(a.root_pick.is_none());
        assert_eq!(
            a.pr.as_ref().map(|p| p.scope().to_vec()),
            Some(vec![PathBuf::from("/var")])
        );
        a.on_key(key(KeyCode::Tab));
        assert!(a.root_pick.is_some());
        a.on_key(key(KeyCode::Char('1')));
        assert_eq!(a.pr.as_ref().map(|p| p.scope().len()), Some(2));
    }

    #[test]
    fn c_in_multi_session_asks_for_project() {
        let mut t = tab("a");
        t.cwd = "/tmp".into();
        t.extra_dirs = vec!["/var".into()];
        let mut a = app(vec![t]);
        a.on_key(key(KeyCode::Char('c')));
        assert!(a.root_pick.is_some() && a.tabs[0].code.is_none());
        a.on_key(key(KeyCode::Char('2')));
        assert!(a.root_pick.is_none());
        let root = a.tabs[0].code.as_ref().map(|c| c.root().to_path_buf());
        assert_eq!(root, Some(PathBuf::from("/var")));
    }

    #[test]
    fn git_view_toggle_dash_switch_and_tab_sync() {
        let mut t1 = tab("a");
        t1.cwd = "/tmp/repo-a".into();
        let mut t2 = tab("b");
        t2.cwd = "/tmp/repo-b".into();
        let mut a = app(vec![t1, t2]);

        // Open and close with `v`.
        a.on_key(key(KeyCode::Char('v')));
        assert!(a.git.is_some());
        assert_eq!(
            a.git.as_ref().unwrap().cwd(),
            std::path::Path::new("/tmp/repo-a")
        );

        // Switching tabs while Git view is open reloads the new tab's cwd.
        a.on_key(key(KeyCode::Tab));
        assert_eq!(a.current, 1);
        assert_eq!(
            a.git.as_ref().unwrap().cwd(),
            std::path::Path::new("/tmp/repo-b")
        );

        // `v` closes Git view.
        a.on_key(key(KeyCode::Char('v')));
        assert!(a.git.is_none());

        // From Dash::Full, `v` switches to Git view.
        a.on_key(key(KeyCode::Char('s')));
        assert!(a.dash == Dash::Full);
        a.on_key(key(KeyCode::Char('v')));
        assert!(a.git.is_some());
        assert!(a.dash != Dash::Full);

        // From Git view, `s` closes Git and opens Dash::Full.
        a.on_key(key(KeyCode::Char('s')));
        assert!(a.git.is_none());
        assert!(a.dash == Dash::Full);

        // From Git view, `d` closes Git and toggles dashboard.
        a.on_key(key(KeyCode::Char('v')));
        assert!(a.git.is_some());
        a.on_key(key(KeyCode::Char('d')));
        assert!(a.git.is_none());
        assert!(a.dash == Dash::Hidden);
    }

    #[test]
    fn sync_git_tab_closes_git_when_entering_empty_custom_group() {
        let mut t = tab("a");
        t.group = Some("Core".into());
        let mut a = app(vec![t]);

        a.on_key(key(KeyCode::Char('v')));
        assert!(a.git.is_some());

        // Switching to the empty Custom Grouping closes the Git view.
        a.on_key(key(KeyCode::Char('{')));
        assert!(a.custom_empty());
        assert!(a.git.is_none());
    }
}
