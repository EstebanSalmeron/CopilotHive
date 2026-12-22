//! Pull request viewer (`P`), driven by the GitHub CLI (`gh`): list, overview, checks, diff,
//! draft/ready toggle and merge.
use super::gitbranch;
use super::k8s::{format_age, now_unix_secs, parse_rfc3339_utc};
use super::markdown;
use super::settings::tr;
use super::theme::*;
use super::widgets::{block, trunc, trunc_start};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::style::Color;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

/// How often an open PR with unfinished checks (or unknown mergeability) is re-read.
const POLL: Duration = Duration::from_secs(10);
const MAX_DIFF_LINES: usize = 5000;
const LIST_FIELDS: &str =
    "number,title,isDraft,headRefName,author,updatedAt,url,statusCheckRollup,reviewDecision";
const VIEW_FIELDS: &str = "number,title,body,state,isDraft,url,author,baseRefName,headRefName,\
headRefOid,additions,deletions,changedFiles,mergeable,mergeStateStatus,reviewDecision,\
latestReviews,reviewRequests,reviews,comments,statusCheckRollup,updatedAt";

static NEXT_REQ: AtomicU64 = AtomicU64::new(1);

fn next_req() -> u64 {
    NEXT_REQ.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum CheckState {
    Ok,
    Failed,
    Running,
    Skipped,
}

#[derive(Clone, Debug)]
pub(super) struct Check {
    name: String,
    workflow: String,
    state: CheckState,
    started: Option<i64>,
    completed: Option<i64>,
}

#[derive(Clone, Debug)]
pub(super) struct Entry {
    dir: PathBuf,
    repo: String,
    number: u64,
    title: String,
    draft: bool,
    branch: String,
    author: String,
    updated: String,
    url: String,
    checks: Vec<Check>,
    review: String,
    /// Its branch is checked out in one of the tab's folders.
    current: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Method {
    Merge,
    Squash,
    Rebase,
}

impl Method {
    fn flag(self) -> &'static str {
        match self {
            Method::Merge => "--merge",
            Method::Squash => "--squash",
            Method::Rebase => "--rebase",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Method::Merge => "merge commit",
            Method::Squash => "squash",
            Method::Rebase => "rebase",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Pr {
    number: u64,
    title: String,
    body: String,
    state: String,
    draft: bool,
    author: String,
    base: String,
    head: String,
    head_oid: String,
    additions: u64,
    deletions: u64,
    changed: u64,
    mergeable: String,
    merge_state: String,
    review: String,
    reviewers: Vec<(String, String)>,
    /// `(author, timestamp, verdict or empty, body)`, oldest first.
    comments: Vec<(String, String, String, String)>,
    checks: Vec<Check>,
    methods: Vec<Method>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Op {
    SetDraft(bool),
    /// Merge only if the head is still the commit that was on screen.
    Merge(Method, String),
    Browse,
}

pub(super) enum Loaded {
    /// The PRs found, plus one message per repository that could not be read.
    List(u64, Result<(Vec<Entry>, Vec<String>), String>),
    Pr(u64, Result<Box<Pr>, String>),
    Diff(u64, Result<String, String>),
    Done {
        url: String,
        number: u64,
        op: Op,
        res: Result<(), String>,
    },
}

pub(super) enum Action {
    None,
    Close,
    List {
        req: u64,
        dirs: Vec<PathBuf>,
    },
    View {
        req: u64,
        dir: PathBuf,
        url: String,
    },
    Diff {
        req: u64,
        dir: PathBuf,
        url: String,
    },
    Run {
        dir: PathBuf,
        url: String,
        number: u64,
        op: Op,
    },
}

/// Runs the blocking `gh` work of an action; `None` for actions that need none.
pub(super) fn perform(action: Action) -> Option<Loaded> {
    match action {
        Action::None | Action::Close => None,
        Action::List { req, dirs } => Some(Loaded::List(req, list_blocking(&dirs))),
        Action::View { req, dir, url } => {
            Some(Loaded::Pr(req, view_blocking(&dir, &url).map(Box::new)))
        }
        Action::Diff { req, dir, url } => Some(Loaded::Diff(
            req,
            gh(&dir, &["pr", "diff", &url, "--color", "never"]),
        )),
        Action::Run {
            dir,
            url,
            number,
            op,
        } => {
            let args = op_args(&op, &url);
            let res = gh(&dir, &args).map(|_| ());
            Some(Loaded::Done {
                url,
                number,
                op,
                res,
            })
        }
    }
}

fn op_args<'a>(op: &'a Op, url: &'a str) -> Vec<&'a str> {
    match op {
        Op::SetDraft(true) => vec!["pr", "ready", url, "--undo"],
        Op::SetDraft(false) => vec!["pr", "ready", url],
        Op::Merge(m, sha) => vec!["pr", "merge", url, m.flag(), "--match-head-commit", sha],
        Op::Browse => vec!["pr", "view", url, "--web"],
    }
}

fn gh(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("gh")
        .args(args)
        .current_dir(dir)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_PAGER", "cat")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            format!(
                "{}: {e}",
                tr(
                    "no se pudo ejecutar gh (GitHub CLI)",
                    "could not run gh (GitHub CLI)"
                )
            )
        })?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(clean(String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn gh_json(dir: &Path, args: &[&str]) -> Result<Value, String> {
    serde_json::from_str(&gh(dir, args)?).map_err(|e| format!("gh json: {e}"))
}

/// Open PRs of every repository in the tab's folders, including repositories nested in them
/// (a workspace folder holding several projects).
fn list_blocking(dirs: &[PathBuf]) -> Result<(Vec<Entry>, Vec<String>), String> {
    let mut repos: Vec<(PathBuf, String)> = super::git::discover_repos(dirs)
        .into_iter()
        .map(|r| (r.path, r.name))
        .collect();
    if repos.is_empty() {
        // Let `gh` explain what is wrong with the folder.
        repos = dirs.iter().map(|d| (d.clone(), String::new())).collect();
    }
    let results: Vec<Result<Value, String>> = std::thread::scope(|scope| {
        let calls: Vec<_> = repos
            .iter()
            .map(|(dir, _)| {
                scope.spawn(move || {
                    gh_json(dir, &["pr", "list", "--limit", "50", "--json", LIST_FIELDS])
                })
            })
            .collect();
        calls
            .into_iter()
            .map(|c| c.join().unwrap_or_else(|_| Err("gh".into())))
            .collect()
    });
    let mut out = vec![];
    let mut errors = vec![];
    let mut any_ok = false;
    for ((dir, name), res) in repos.iter().zip(results) {
        match res {
            Ok(v) => {
                any_ok = true;
                let branch = gitbranch::current(&dir.to_string_lossy());
                add_entries(&mut out, parse_list(dir, name, &v), branch.as_deref());
            }
            Err(e) if name.is_empty() => errors.push(e),
            Err(e) => errors.push(format!("{name}: {}", e.replace('\n', " "))),
        }
    }
    // PRs of checked-out branches go first.
    out.sort_by_key(|e| !e.current);
    match errors.first() {
        Some(e) if !any_ok => Err(e.clone()),
        _ => Ok((out, errors)),
    }
}

/// Appends a repository's PRs. Clones and worktrees of one repository list the same PRs: each is
/// kept once, pointing at the folder that has its branch checked out.
fn add_entries(out: &mut Vec<Entry>, found: Vec<Entry>, branch: Option<&str>) {
    for mut e in found {
        e.current = branch == Some(e.branch.as_str());
        match out.iter_mut().find(|o| o.url == e.url) {
            Some(o) if e.current && !o.current => *o = e,
            Some(_) => {}
            None => out.push(e),
        }
    }
}

fn view_blocking(dir: &Path, url: &str) -> Result<Pr, String> {
    let v = gh_json(dir, &["pr", "view", url, "--json", VIEW_FIELDS])?;
    let mut pr = parse_pr(&v);
    pr.methods = match repo_of(url) {
        Some(repo) => gh_json(
            dir,
            &[
                "repo",
                "view",
                &repo,
                "--json",
                "mergeCommitAllowed,squashMergeAllowed,rebaseMergeAllowed",
            ],
        )
        .map(|v| parse_methods(&v))?,
        None => vec![],
    };
    Ok(pr)
}

/// `https://host/owner/name/pull/1` → `host/owner/name`.
fn repo_of(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    Some(rest.split_once("/pull/")?.0.to_string())
}

fn parse_methods(v: &Value) -> Vec<Method> {
    [
        ("mergeCommitAllowed", Method::Merge),
        ("squashMergeAllowed", Method::Squash),
        ("rebaseMergeAllowed", Method::Rebase),
    ]
    .into_iter()
    .filter(|(k, _)| v[*k].as_bool() == Some(true))
    .map(|(_, m)| m)
    .collect()
}

/// Drops escapes and control characters from text written by other people.
fn clean(s: &str) -> String {
    super::clipboard::sanitize(s)
}

fn text(v: &Value) -> String {
    clean(v.as_str().unwrap_or_default())
}

fn one_line(v: &Value) -> String {
    text(v).replace('\n', " ")
}

fn array(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// Removes `<!-- … -->` blocks (templates and bot markers that GitHub never shows).
fn strip_comments(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("<!--") {
        out.push_str(&rest[..i]);
        rest = rest[i..].find("-->").map_or("", |j| &rest[i + j + 3..]);
    }
    out.push_str(rest);
    out.trim().to_string()
}

fn time(v: &Value) -> Option<i64> {
    // gh reports unfinished checks with year-1 timestamps.
    v.as_str()
        .and_then(parse_rfc3339_utc)
        .filter(|secs| *secs > 0)
}

fn parse_check(v: &Value) -> Check {
    let status_context = v["__typename"].as_str() == Some("StatusContext");
    let state = if status_context {
        match v["state"].as_str().unwrap_or_default() {
            "SUCCESS" => CheckState::Ok,
            "FAILURE" | "ERROR" => CheckState::Failed,
            _ => CheckState::Running,
        }
    } else if v["status"].as_str() != Some("COMPLETED") {
        CheckState::Running
    } else {
        match v["conclusion"].as_str().unwrap_or_default() {
            "SUCCESS" => CheckState::Ok,
            "SKIPPED" | "NEUTRAL" => CheckState::Skipped,
            _ => CheckState::Failed,
        }
    };
    Check {
        name: one_line(&v[if status_context { "context" } else { "name" }]),
        workflow: one_line(&v["workflowName"]),
        state,
        started: time(&v["startedAt"]),
        completed: time(&v["completedAt"]),
    }
}

fn parse_list(dir: &Path, repo: &str, v: &Value) -> Vec<Entry> {
    array(v)
        .iter()
        .map(|p| Entry {
            dir: dir.to_path_buf(),
            repo: repo.to_string(),
            number: p["number"].as_u64().unwrap_or(0),
            title: one_line(&p["title"]),
            draft: p["isDraft"].as_bool() == Some(true),
            branch: one_line(&p["headRefName"]),
            author: one_line(&p["author"]["login"]),
            updated: one_line(&p["updatedAt"]),
            url: one_line(&p["url"]),
            checks: array(&p["statusCheckRollup"])
                .iter()
                .map(parse_check)
                .collect(),
            review: one_line(&p["reviewDecision"]),
            current: false,
        })
        .collect()
}

fn parse_pr(v: &Value) -> Pr {
    let count = |k: &str| v[k].as_u64().unwrap_or(0);
    let mut reviewers: Vec<(String, String)> = array(&v["latestReviews"])
        .iter()
        .map(|r| (one_line(&r["author"]["login"]), one_line(&r["state"])))
        .collect();
    for r in array(&v["reviewRequests"]) {
        let name = ["login", "slug", "name"]
            .iter()
            .map(|k| one_line(&r[*k]))
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        reviewers.push((name, "REQUESTED".into()));
    }
    let mut comments: Vec<(String, String, String, String)> = array(&v["comments"])
        .iter()
        .map(|c| (c, "createdAt", ""))
        .chain(
            array(&v["reviews"])
                .iter()
                .map(|r| (r, "submittedAt", r["state"].as_str().unwrap_or_default())),
        )
        .map(|(c, when, verdict)| {
            (
                one_line(&c["author"]["login"]),
                one_line(&c[when]),
                verdict.to_string(),
                strip_comments(&text(&c["body"])),
            )
        })
        // A "commented" review without a body only carries inline comments.
        .filter(|c| !c.3.is_empty() || matches!(c.2.as_str(), "APPROVED" | "CHANGES_REQUESTED"))
        .collect();
    comments.sort_by(|a, b| a.1.cmp(&b.1));
    Pr {
        number: count("number"),
        title: one_line(&v["title"]),
        body: strip_comments(&text(&v["body"])),
        state: one_line(&v["state"]),
        draft: v["isDraft"].as_bool() == Some(true),
        author: one_line(&v["author"]["login"]),
        base: one_line(&v["baseRefName"]),
        head: one_line(&v["headRefName"]),
        head_oid: one_line(&v["headRefOid"]),
        additions: count("additions"),
        deletions: count("deletions"),
        changed: count("changedFiles"),
        mergeable: one_line(&v["mergeable"]),
        merge_state: one_line(&v["mergeStateStatus"]),
        review: one_line(&v["reviewDecision"]),
        reviewers,
        comments,
        checks: array(&v["statusCheckRollup"])
            .iter()
            .map(parse_check)
            .collect(),
        methods: vec![],
    }
}

/// `(passed, failed, running, skipped)`.
fn tally(checks: &[Check]) -> (usize, usize, usize, usize) {
    let n = |s| checks.iter().filter(|c| c.state == s).count();
    (
        n(CheckState::Ok),
        n(CheckState::Failed),
        n(CheckState::Running),
        n(CheckState::Skipped),
    )
}

impl Pr {
    /// Why this PR cannot be merged from here.
    fn blocker(&self) -> Option<&'static str> {
        if self.state != "OPEN" {
            Some(tr("el PR no está abierto", "the PR is not open"))
        } else if self.draft {
            Some(tr(
                "es un borrador: márcalo como listo primero (t)",
                "it is a draft: mark it ready first (t)",
            ))
        } else if self.mergeable == "CONFLICTING" {
            Some(tr(
                "tiene conflictos con la rama base",
                "it has conflicts with the base branch",
            ))
        } else if self.methods.is_empty() {
            Some(tr(
                "el repositorio no permite ningún método de merge",
                "the repository allows no merge method",
            ))
        } else {
            None
        }
    }

    /// Things worth reading before confirming a merge.
    fn warnings(&self) -> Vec<String> {
        let (_, failed, running, _) = tally(&self.checks);
        let mut out = vec![];
        if failed > 0 {
            out.push(tr_fmt!(
                "{failed} checks fallando",
                "{failed} checks failing"
            ));
        }
        if running > 0 {
            out.push(tr_fmt!(
                "{running} checks sin terminar",
                "{running} checks still running"
            ));
        }
        match self.review.as_str() {
            "CHANGES_REQUESTED" => out.push(tr("cambios solicitados", "changes requested").into()),
            "REVIEW_REQUIRED" => out.push(tr("falta revisión", "review required").into()),
            _ => {}
        }
        if self.merge_state == "BLOCKED" {
            out.push(tr("bloqueado por reglas de la rama", "blocked by branch rules").into());
        }
        out
    }

    fn unsettled(&self) -> bool {
        self.state == "OPEN" && (tally(&self.checks).2 > 0 || self.mergeable == "UNKNOWN")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Conversation,
    Checks,
    Files,
}

const TABS: [Tab; 3] = [Tab::Conversation, Tab::Checks, Tab::Files];

/// A question shown in the merge box; every key goes to it until answered.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Ask {
    Method,
    Confirm(Op),
}

struct Detail {
    dir: PathBuf,
    url: String,
    pr: Option<Box<Pr>>,
    tab: Tab,
    scroll: usize,
    /// Selected file of the diff tab.
    file: usize,
    diff: Option<Result<String, String>>,
    diff_req: u64,
}

pub(super) struct View {
    /// Every folder of the tab.
    dirs: Vec<PathBuf>,
    /// Folders whose PRs are listed.
    scope: Vec<PathBuf>,
    list: Vec<Entry>,
    /// Repositories the last listing could not read.
    unread: Vec<String>,
    sel: usize,
    detail: Option<Detail>,
    /// Open the PR of the checked-out branch once the first list arrives, if there is only one.
    auto_open: bool,
    req: u64,
    loading: bool,
    loaded_at: Instant,
    ask: Option<Ask>,
    busy: bool,
    error: Option<String>,
    notice: Option<String>,
    // Hit boxes and sizes from the last draw.
    rows: Vec<(Rect, usize)>,
    tabs_hit: Vec<(Rect, Tab)>,
    keys_hit: Vec<(Rect, KeyCode)>,
    page: usize,
    total: usize,
    /// Files in the diff as last drawn.
    files: usize,
}

impl View {
    pub(super) fn open(dirs: Vec<PathBuf>, scope: Vec<PathBuf>) -> (Self, Action) {
        let mut v = Self {
            dirs,
            scope,
            list: vec![],
            unread: vec![],
            sel: 0,
            detail: None,
            auto_open: true,
            req: 0,
            loading: false,
            loaded_at: Instant::now(),
            ask: None,
            busy: false,
            error: None,
            notice: None,
            rows: vec![],
            tabs_hit: vec![],
            keys_hit: vec![],
            page: 1,
            total: 0,
            files: 0,
        };
        let act = v.reload();
        (v, act)
    }

    pub(super) fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    #[cfg(test)]
    pub(super) fn scope(&self) -> &[PathBuf] {
        &self.scope
    }

    /// True on the list (not a PR), where `Tab` asks for another project.
    pub(super) fn in_list(&self) -> bool {
        self.detail.is_none()
    }

    pub(super) fn loading(&self) -> bool {
        self.loading
            || self.busy
            || self
                .detail
                .as_ref()
                .and_then(|d| d.pr.as_ref())
                .is_some_and(|p| tally(&p.checks).2 > 0)
    }

    /// True while a question is on screen, so global shortcuts must not fire.
    pub(super) fn asking(&self) -> bool {
        self.ask.is_some()
    }

    fn reload(&mut self) -> Action {
        self.req = next_req();
        self.loading = true;
        self.loaded_at = Instant::now();
        match &self.detail {
            Some(d) => Action::View {
                req: self.req,
                dir: d.dir.clone(),
                url: d.url.clone(),
            },
            None => Action::List {
                req: self.req,
                dirs: self.scope.clone(),
            },
        }
    }

    /// Re-reads a PR whose checks are still running.
    pub(super) fn poll(&mut self) -> Action {
        let due = !self.loading
            && !self.busy
            && self.loaded_at.elapsed() >= POLL
            && self
                .detail
                .as_ref()
                .and_then(|d| d.pr.as_ref())
                .is_some_and(|p| p.unsettled());
        if due { self.reload() } else { Action::None }
    }

    fn open_entry(&mut self, i: usize) -> Action {
        let Some(e) = self.list.get(i) else {
            return Action::None;
        };
        self.sel = i;
        self.detail = Some(Detail {
            dir: e.dir.clone(),
            url: e.url.clone(),
            pr: None,
            tab: Tab::Conversation,
            scroll: 0,
            file: 0,
            diff: None,
            diff_req: 0,
        });
        self.error = None;
        self.notice = None;
        self.reload()
    }

    fn set_tab(&mut self, tab: Tab) -> Action {
        let Some(d) = &mut self.detail else {
            return Action::None;
        };
        if d.tab != tab {
            d.tab = tab;
            d.scroll = 0;
        }
        if tab == Tab::Files && d.diff.is_none() && d.diff_req == 0 {
            d.diff_req = next_req();
            return Action::Diff {
                req: d.diff_req,
                dir: d.dir.clone(),
                url: d.url.clone(),
            };
        }
        Action::None
    }

    pub(super) fn on_loaded(&mut self, ev: Loaded) -> Action {
        match ev {
            Loaded::List(req, res) if req == self.req && self.detail.is_none() => {
                self.loading = false;
                match res {
                    Ok((list, unread)) => {
                        self.unread = unread;
                        let url = self.list.get(self.sel).map(|e| e.url.clone());
                        self.list = list;
                        self.error = None;
                        self.sel = url
                            .and_then(|u| self.list.iter().position(|e| e.url == u))
                            .unwrap_or(0);
                        let mut current = self.list.iter().enumerate().filter(|(_, e)| e.current);
                        let only = match (current.next(), current.next()) {
                            (Some((i, _)), None) => Some(i),
                            _ => None,
                        };
                        if std::mem::take(&mut self.auto_open)
                            && let Some(i) = only
                        {
                            return self.open_entry(i);
                        }
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            Loaded::Pr(req, res) if req == self.req => {
                self.loading = false;
                self.loaded_at = Instant::now();
                let Some(d) = &mut self.detail else {
                    return Action::None;
                };
                match res {
                    Ok(pr) => {
                        // New commits invalidate both the diff and a pending confirmation.
                        if d.pr.as_ref().is_some_and(|old| old.head_oid != pr.head_oid) {
                            d.diff = None;
                            d.diff_req = 0;
                            self.ask = None;
                        }
                        // A failed diff is asked for again on every reload.
                        if matches!(d.diff, Some(Err(_))) {
                            d.diff = None;
                        }
                        d.pr = Some(pr);
                        self.error = None;
                        let tab = d.tab;
                        return self.set_tab(tab);
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            Loaded::Diff(req, res) => {
                if let Some(d) = &mut self.detail
                    && d.diff_req == req
                {
                    d.diff = Some(res);
                    d.diff_req = 0;
                }
            }
            Loaded::Done { url, op, res, .. } => {
                if op != Op::Browse {
                    self.busy = false;
                }
                if self.detail.as_ref().is_none_or(|d| d.url != url) {
                    return Action::None;
                }
                let failed = res.is_err();
                match res {
                    Ok(()) => {
                        self.notice = op_done(&op).map(str::to_string);
                        self.error = None;
                    }
                    Err(e) => self.error = Some(e),
                }
                if op != Op::Browse {
                    let act = self.reload();
                    // The reload clears `error` on success; keep the reason on screen.
                    if failed {
                        self.notice = self.error.clone();
                    }
                    return act;
                }
            }
            _ => {}
        }
        Action::None
    }

    fn run(&mut self, op: Op) -> Action {
        let Some(d) = &self.detail else {
            return Action::None;
        };
        let Some(pr) = &d.pr else {
            return Action::None;
        };
        let act = Action::Run {
            dir: d.dir.clone(),
            url: d.url.clone(),
            number: pr.number,
            op: op.clone(),
        };
        if op != Op::Browse {
            self.busy = true;
            self.notice = None;
            self.error = None;
        }
        act
    }

    fn scroll_by(&mut self, delta: isize) {
        let max = self.total.saturating_sub(self.page);
        if let Some(d) = &mut self.detail {
            d.scroll = d.scroll.saturating_add_signed(delta).min(max);
        } else {
            self.sel = self
                .sel
                .saturating_add_signed(delta)
                .min(self.list.len().saturating_sub(1));
        }
    }

    pub(super) fn on_key(&mut self, code: KeyCode) -> Action {
        if let Some(ask) = self.ask.take() {
            return self.answer(ask, code);
        }
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_by(1),
            KeyCode::PageUp => self.scroll_by(-(self.page as isize)),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_by(self.page as isize),
            KeyCode::Home => self.scroll_by(isize::MIN),
            KeyCode::End => self.scroll_by(isize::MAX),
            KeyCode::Char('P') => return Action::Close,
            KeyCode::Char('r') if !self.loading => return self.reload(),
            _ if self.detail.is_none() => match code {
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                    return self.open_entry(self.sel);
                }
                KeyCode::Esc => return Action::Close,
                _ => {}
            },
            KeyCode::Esc | KeyCode::Backspace => {
                self.detail = None;
                self.error = None;
                self.notice = None;
                self.auto_open = false;
                return self.reload();
            }
            KeyCode::Char(c @ '1'..='3') => return self.set_tab(TABS[c as usize - '1' as usize]),
            KeyCode::Left | KeyCode::Char('h') => return self.step_tab(TABS.len() - 1),
            KeyCode::Right | KeyCode::Char('l') => return self.step_tab(1),
            KeyCode::Char('n') => self.step_file(true),
            KeyCode::Char('N') => self.step_file(false),
            KeyCode::Char('o') => return self.run(Op::Browse),
            KeyCode::Char('t') if !self.busy => {
                if let Some(pr) = self.detail.as_ref().and_then(|d| d.pr.as_ref())
                    && pr.state == "OPEN"
                {
                    self.ask = Some(Ask::Confirm(Op::SetDraft(!pr.draft)));
                }
            }
            KeyCode::Char('m') if !self.busy => {
                if let Some(pr) = self.detail.as_ref().and_then(|d| d.pr.as_ref()) {
                    match pr.blocker() {
                        Some(why) => self.notice = Some(why.to_string()),
                        None => self.ask = Some(Ask::Method),
                    }
                }
            }
            _ => {}
        }
        Action::None
    }

    /// Any key other than an offered one cancels the question.
    fn answer(&mut self, ask: Ask, code: KeyCode) -> Action {
        match ask {
            Ask::Method => {
                let method = match code {
                    KeyCode::Char('m') => Method::Merge,
                    KeyCode::Char('s') => Method::Squash,
                    KeyCode::Char('r') => Method::Rebase,
                    _ => return Action::None,
                };
                if let Some(pr) = self.detail.as_ref().and_then(|d| d.pr.as_ref())
                    && pr.methods.contains(&method)
                {
                    self.ask = Some(Ask::Confirm(Op::Merge(method, pr.head_oid.clone())));
                } else {
                    self.ask = Some(Ask::Method);
                }
                Action::None
            }
            Ask::Confirm(op) if code == KeyCode::Char('y') => self.run(op),
            Ask::Confirm(_) => Action::None,
        }
    }

    fn step_tab(&mut self, by: usize) -> Action {
        let Some(d) = &self.detail else {
            return Action::None;
        };
        let i = TABS.iter().position(|t| *t == d.tab).unwrap_or(0);
        self.set_tab(TABS[(i + by) % TABS.len()])
    }

    fn select_file(&mut self, i: usize) {
        if let Some(d) = &mut self.detail
            && d.tab == Tab::Files
            && i < self.files
        {
            d.file = i;
            d.scroll = 0;
        }
    }

    fn step_file(&mut self, forward: bool) {
        let Some(d) = &self.detail else { return };
        let i = if forward {
            d.file + 1
        } else {
            d.file.saturating_sub(1)
        };
        if i != d.file {
            self.select_file(i);
        }
    }

    /// Returns `(needs redraw, action)`.
    pub(super) fn on_mouse(&mut self, m: MouseEvent) -> (bool, Action) {
        let at = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::ScrollUp => self.scroll_by(-3),
            MouseEventKind::ScrollDown => self.scroll_by(3),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(&(_, key)) = self.keys_hit.iter().find(|(r, _)| r.contains(at)) {
                    return (true, self.on_key(key));
                }
                if self.ask.is_some() {
                    return (false, Action::None);
                }
                if let Some(&(_, tab)) = self.tabs_hit.iter().find(|(r, _)| r.contains(at)) {
                    return (true, self.set_tab(tab));
                }
                if let Some(&(_, i)) = self.rows.iter().find(|(r, _)| r.contains(at)) {
                    if self.detail.is_some() {
                        self.select_file(i);
                        return (true, Action::None);
                    }
                    return (true, self.open_entry(i));
                }
                return (false, Action::None);
            }
            _ => return (false, Action::None),
        }
        (true, Action::None)
    }

    /// Status-bar shortcuts for what is on screen.
    pub(super) fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if self.detail.is_none() {
            return vec![
                ("↑↓/jk", tr("elegir", "select")),
                ("Enter", tr("abrir", "open")),
                ("r", tr("refrescar", "refresh")),
                ("P/Esc", tr("cerrar", "close")),
                ("Tab", tr("proyecto", "project")),
            ];
        }
        vec![
            ("←→/123", tr("pestaña", "tab")),
            ("↑↓/jk", "scroll"),
            ("n/N", tr("archivo del diff", "diff file")),
            ("t", tr("borrador/listo", "draft/ready")),
            ("m", "merge"),
            ("r", tr("refrescar", "refresh")),
            ("o", tr("navegador", "browser")),
            ("Esc", tr("lista", "list")),
            ("P", tr("cerrar", "close")),
        ]
    }

    pub(super) fn draw(&mut self, f: &mut Frame, area: Rect, tick: u64) {
        self.rows.clear();
        self.tabs_hit.clear();
        self.keys_hit.clear();
        if self.detail.is_some() {
            self.draw_detail(f, area, tick);
        } else {
            self.draw_list(f, area, tick);
        }
    }

    fn draw_list(&mut self, f: &mut Frame, area: Rect, tick: u64) {
        let mut title = vec![Span::styled(" Pull requests ", bold(c_accent()))];
        if self.scope != self.dirs
            && let [one] = self.scope.as_slice()
        {
            let name = one.file_name().map_or_else(
                || one.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            title.push(Span::styled(format!("· {name} "), fg(c_attention())));
        }
        if self.loading {
            title.push(Span::styled(format!("{} ", spinner(tick)), fg(c_running())));
        }
        let blk = block(Line::from(title), c_accent());
        let inner = blk.inner(area);
        f.render_widget(blk, area);
        let w = inner.width as usize;
        if let Some(e) = &self.error {
            let lines = wrapped(e, w, c_error());
            f.render_widget(Paragraph::new(lines), inner);
            return;
        }
        // Say which repositories are missing from the list instead of dropping them silently.
        let mut inner = inner;
        if !self.unread.is_empty() {
            let rows = (self.unread.len() as u16).min(3).min(inner.height / 2);
            let [list, foot] =
                Layout::vertical([Constraint::Min(0), Constraint::Length(rows)]).areas(inner);
            let lines: Vec<Line> = self
                .unread
                .iter()
                .map(|e| Line::styled(trunc(&format!("⚠ {e}"), w), fg(c_attention())))
                .collect();
            f.render_widget(Paragraph::new(lines), foot);
            inner = list;
        }
        if self.list.is_empty() {
            let msg = if self.loading {
                tr("Cargando PRs…", "Loading pull requests…")
            } else {
                tr("No hay PRs abiertos", "No open pull requests")
            };
            f.render_widget(
                Paragraph::new(Line::styled(msg, fg(c_dim()))).alignment(Alignment::Center),
                inner,
            );
            return;
        }
        // Two rows per PR: title, then metadata.
        let per_page = (inner.height as usize / 2).max(1);
        self.page = per_page;
        self.total = self.list.len();
        let first = (self.sel + 1).saturating_sub(per_page);
        let multi = self.list.iter().any(|e| e.repo != self.list[0].repo);
        let now = now_unix_secs();
        for (row, (i, e)) in self
            .list
            .iter()
            .enumerate()
            .skip(first)
            .take(per_page)
            .enumerate()
        {
            let selected = i == self.sel;
            let r =
                Rect::new(inner.x, inner.y + row as u16 * 2, inner.width, 2).intersection(inner);
            self.rows.push((r, i));
            let (mark, color) = check_mark(&e.checks, tick);
            let num = format!("#{} ", e.number);
            let used = 4 + num.width();
            let lead = Line::from(vec![
                Span::styled(if selected { "▌ " } else { "  " }, fg(c_accent())),
                Span::styled(mark, fg(color)),
                Span::raw(" "),
                Span::styled(num, fg(c_dim())),
                Span::styled(
                    trunc(&e.title, w.saturating_sub(used)),
                    if selected {
                        bold(c_accent())
                    } else {
                        bold(c_fg())
                    },
                ),
            ]);
            let repo = if multi {
                format!("{} · ", e.repo)
            } else {
                String::new()
            };
            let review = review_label(&e.review)
                .map(|(t, _)| format!(" · {t}"))
                .unwrap_or_default();
            let draft = if e.draft {
                tr("borrador · ", "draft · ")
            } else {
                ""
            };
            let here = if e.current {
                tr("rama actual · ", "current branch · ")
            } else {
                ""
            };
            let meta = format!(
                "    {here}{draft}{repo}{} · {} · {}{review}",
                e.author,
                e.branch,
                format_age(&e.updated, now)
            );
            let lines = vec![lead, Line::styled(trunc(&meta, w), fg(c_dim()))];
            let para = Paragraph::new(lines);
            f.render_widget(
                if selected {
                    para.style(fg(c_fg()).bg(c_surface()))
                } else {
                    para
                },
                r,
            );
        }
    }

    fn draw_detail(&mut self, f: &mut Frame, area: Rect, tick: u64) {
        let loading = self.loading || self.busy;
        let Some(d) = &mut self.detail else { return };
        let Some(pr) = &d.pr else {
            let blk = block(Line::styled(" Pull request ", bold(c_accent())), c_accent());
            let inner = blk.inner(area);
            f.render_widget(blk, area);
            let lines = match &self.error {
                Some(e) => wrapped(e, inner.width as usize, c_error()),
                None => vec![Line::styled(
                    format!("{} {}", spinner(tick), tr("Cargando…", "Loading…")),
                    fg(c_dim()),
                )],
            };
            f.render_widget(Paragraph::new(lines), inner);
            return;
        };
        let w = area.width.saturating_sub(2) as usize;

        let merge_lines = merge_box(pr, tick, w);
        let extra: Vec<Line> = self
            .error
            .iter()
            .map(|e| (e, c_error()))
            .chain(self.notice.iter().map(|n| (n, c_attention())))
            .take(1)
            .flat_map(|(t, c)| wrapped(t, w, c).into_iter().take(3))
            .collect();
        // Short terminals keep the content readable by dropping merge box detail rows.
        let max_box = area.height.saturating_sub(5 + 1 + 4).max(3);
        let box_h = (merge_lines.len() + extra.len() + 1 + 2) as u16;
        let [head, tabs, body, foot] = Layout::vertical([
            Constraint::Length(4),
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(box_h.min(max_box)),
        ])
        .areas(area);

        // Header.
        let mut title = vec![Span::styled(
            format!(" PR #{} ", pr.number),
            bold(c_accent()),
        )];
        if loading {
            title.push(Span::styled(format!("{} ", spinner(tick)), fg(c_running())));
        }
        let (badge, color) = state_badge(pr);
        let meta = format!(" {} · {} → {}  ", pr.author, pr.head, pr.base);
        let stats = format!("  ·  {} {}", pr.changed, tr("archivos", "files"));
        let plus = format!("+{}", pr.additions);
        let minus = format!(" −{}", pr.deletions);
        let room = w.saturating_sub(badge.width() + plus.width() + minus.width() + stats.width());
        f.render_widget(
            Paragraph::new(vec![
                Line::styled(trunc(&pr.title, w), bold(c_fg())),
                Line::from(vec![
                    Span::styled(badge, bold(c_bg()).bg(color)),
                    Span::styled(trunc(&meta, room), fg(c_dim())),
                    Span::styled(plus, fg(c_ok())),
                    Span::styled(minus, fg(c_error())),
                    Span::styled(stats, fg(c_dim())),
                ]),
            ])
            .block(block(Line::from(title), c_border())),
            head,
        );

        // Tab bar.
        let mut x = tabs.x + 1;
        let mut spans = vec![Span::raw(" ")];
        for (i, t) in TABS.iter().enumerate() {
            let label = match t {
                Tab::Conversation => format!(
                    " {} {} ({}) ",
                    i + 1,
                    tr("Conversación", "Conversation"),
                    pr.comments.len()
                ),
                Tab::Checks => format!(" {} Checks ({}) ", i + 1, pr.checks.len()),
                Tab::Files => format!(" {} Diff ({}) ", i + 1, pr.changed),
            };
            let lw = label.width() as u16;
            self.tabs_hit
                .push((Rect::new(x, tabs.y, lw, 1).intersection(tabs), *t));
            x += lw + 1;
            spans.push(Span::styled(
                label,
                if *t == d.tab {
                    bold(c_bg()).bg(c_accent())
                } else {
                    fg(c_dim()).bg(c_surface())
                },
            ));
            spans.push(Span::raw(" "));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), tabs);

        // Scrollable content.
        let blk = block("", c_accent());
        let inner = blk.inner(body);
        f.render_widget(blk, body);
        let mut inner = inner;
        let lines = match d.tab {
            Tab::Conversation => conversation(pr, inner.width as usize),
            Tab::Checks => checks_tab(&pr.checks, inner.width as usize, tick),
            Tab::Files => match &d.diff {
                None => vec![Line::styled(
                    format!(
                        "{} {}",
                        spinner(tick),
                        tr("Cargando diff…", "Loading diff…")
                    ),
                    fg(c_dim()),
                )],
                Some(Err(e)) => wrapped(e, inner.width as usize, c_error()),
                Some(Ok(diff)) => {
                    let files = split_diff(diff);
                    d.file = d.file.min(files.len().saturating_sub(1));
                    self.files = files.len();
                    // Side by side when there is room, else the list on top.
                    let wide = inner.width >= 90;
                    let [list, rule, rest] = if wide {
                        Layout::horizontal([
                            Constraint::Length((inner.width / 3).min(44)),
                            Constraint::Length(1),
                            Constraint::Min(1),
                        ])
                        .areas(inner)
                    } else {
                        Layout::vertical([
                            Constraint::Length((files.len() as u16).min(inner.height / 3).max(1)),
                            Constraint::Length(1),
                            Constraint::Min(1),
                        ])
                        .areas(inner)
                    };
                    let first = (d.file + 1).saturating_sub(list.height as usize);
                    for (row, (i, file)) in files
                        .iter()
                        .enumerate()
                        .skip(first)
                        .take(list.height as usize)
                        .enumerate()
                    {
                        let r = Rect::new(list.x, list.y + row as u16, list.width, 1);
                        self.rows.push((r, i));
                        let line = file_row(
                            &file.path,
                            file.added,
                            file.deleted,
                            list.width as usize,
                            i == d.file,
                        );
                        f.render_widget(Paragraph::new(line), r);
                    }
                    let sep: Vec<Line> = if wide {
                        vec![Line::styled("│", fg(c_border())); rule.height as usize]
                    } else {
                        vec![Line::styled(
                            "─".repeat(rule.width as usize),
                            fg(c_border()),
                        )]
                    };
                    f.render_widget(Paragraph::new(sep), rule);
                    let [title, code] =
                        Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(rest);
                    inner = code;
                    match files.get(d.file) {
                        Some(file) => {
                            let head = format!(" {}/{}  n/N", d.file + 1, files.len());
                            let room = (title.width as usize).saturating_sub(head.width() + 1);
                            f.render_widget(
                                Paragraph::new(Line::from(vec![
                                    Span::styled(trunc_start(&file.path, room), bold(c_accent())),
                                    Span::styled(head, fg(c_dim())),
                                ])),
                                title,
                            );
                            diff_lines(file, inner.width as usize)
                        }
                        None => vec![Line::styled(tr("Sin cambios.", "No changes."), fg(c_dim()))],
                    }
                }
            },
        };
        self.page = inner.height as usize;
        self.total = lines.len();
        d.scroll = d.scroll.min(self.total.saturating_sub(self.page));
        let shown: Vec<Line> = lines.into_iter().skip(d.scroll).take(self.page).collect();
        f.render_widget(Paragraph::new(shown), inner);

        // Merge box: status rows, then the buttons (or the pending question).
        let blk = block(Line::styled(" Merge ", bold(c_fg())), merge_color(pr));
        let inner = blk.inner(foot);
        f.render_widget(blk, foot);
        if inner.height == 0 {
            return;
        }
        let status_h = inner.height - 1;
        let mut status: Vec<Line> = extra;
        status.extend(merge_lines);
        status.truncate(status_h as usize);
        f.render_widget(
            Paragraph::new(status),
            Rect::new(inner.x, inner.y, inner.width, status_h),
        );
        let row = Rect::new(inner.x, inner.y + status_h, inner.width, 1);
        let (question, buttons) = self.buttons(tick);
        let mut spans = vec![Span::raw(" ")];
        let mut x = row.x + 1;
        if !question.is_empty() {
            x += question.width() as u16;
            spans.push(Span::styled(question, bold(c_attention())));
        }
        for (key, label, color) in buttons {
            let shown = match key {
                KeyCode::Char(c) => c.to_string(),
                _ => "Esc".to_string(),
            };
            let text = format!(" {shown} {label} ");
            let bw = text.width() as u16;
            self.keys_hit
                .push((Rect::new(x, row.y, bw, 1).intersection(row), key));
            x += bw + 1;
            spans.push(Span::styled(text, bold(c_bg()).bg(color)));
            spans.push(Span::raw(" "));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), row);
    }

    /// The last row of the merge box: an optional question and its clickable keys.
    fn buttons(&self, tick: u64) -> (String, Vec<(KeyCode, String, Color)>) {
        let key = KeyCode::Char;
        let Some(pr) = self.detail.as_ref().and_then(|d| d.pr.as_ref()) else {
            return (String::new(), vec![]);
        };
        let cancel = (KeyCode::Esc, tr("cancelar", "cancel").to_string(), c_dim());
        if self.busy {
            return (
                format!(
                    "{} {}",
                    spinner(tick),
                    tr("enviando a GitHub…", "sending to GitHub…")
                ),
                vec![],
            );
        }
        match &self.ask {
            Some(Ask::Method) => {
                let mut b: Vec<_> = pr
                    .methods
                    .iter()
                    .map(|m| {
                        let k = match m {
                            Method::Merge => 'm',
                            Method::Squash => 's',
                            Method::Rebase => 'r',
                        };
                        (key(k), m.label().to_string(), c_ok())
                    })
                    .collect();
                b.push(cancel);
                (tr("¿Cómo? ", "How? ").to_string(), b)
            }
            Some(Ask::Confirm(op)) => {
                let q = match op {
                    Op::Merge(m, _) => {
                        let warn = pr.warnings();
                        let warn = if warn.is_empty() {
                            String::new()
                        } else {
                            format!("⚠ {} — ", warn.join(", "))
                        };
                        tr_fmt!(
                            "{warn}¿{} #{} en {}? ",
                            "{warn}{} #{} into {}? ",
                            m.label(),
                            pr.number,
                            pr.base
                        )
                    }
                    Op::SetDraft(true) => tr("¿Pasar a borrador? ", "Convert to draft? ").into(),
                    _ => tr(
                        "¿Marcar como listo para revisión? ",
                        "Mark as ready for review? ",
                    )
                    .into(),
                };
                (
                    q,
                    vec![(key('y'), tr("sí", "yes").to_string(), c_ok()), cancel],
                )
            }
            None => {
                let mut b = vec![];
                if self.detail.as_ref().is_some_and(|d| d.tab != Tab::Files) {
                    b.push((
                        key('3'),
                        tr("Ver diff", "View diff").to_string(),
                        c_purple(),
                    ));
                }
                if pr.state == "OPEN" {
                    let label = if pr.draft {
                        tr("Listo para revisión", "Ready for review")
                    } else {
                        tr("Pasar a borrador", "Convert to draft")
                    };
                    b.push((key('t'), label.to_string(), c_accent()));
                    let color = if pr.blocker().is_some() {
                        c_dim()
                    } else {
                        c_ok()
                    };
                    b.push((key('m'), "Merge".to_string(), color));
                }
                b.push((key('r'), tr("Refrescar", "Refresh").to_string(), c_dim()));
                b.push((key('o'), tr("Navegador", "Browser").to_string(), c_dim()));
                (String::new(), b)
            }
        }
    }
}

fn op_done(op: &Op) -> Option<&'static str> {
    match op {
        Op::SetDraft(true) => Some(tr("PR convertido a borrador", "PR converted to draft")),
        Op::SetDraft(false) => Some(tr("PR listo para revisión", "PR marked ready for review")),
        Op::Merge(..) => Some(tr("PR fusionado", "PR merged")),
        Op::Browse => None,
    }
}

pub(super) fn is_merged(ev: &Loaded) -> bool {
    matches!(
        ev,
        Loaded::Done {
            op: Op::Merge(..),
            res: Ok(()),
            ..
        }
    )
}

/// Transcript note for a finished draft/merge action, so the result is kept even if the view closed.
pub(super) fn done_note(ev: &Loaded) -> Option<String> {
    let Loaded::Done {
        number, op, res, ..
    } = ev
    else {
        return None;
    };
    match res {
        Ok(()) => op_done(op).map(|t| format!("#{number}: {t}")),
        Err(e) => Some(format!("#{number}: {e}")),
    }
}

fn wrapped(text: &str, width: usize, color: Color) -> Vec<Line<'static>> {
    text.split('\n')
        .flat_map(|l| markdown::wrap(&Line::styled(l.to_string(), fg(color)), width))
        .collect()
}

fn state_badge(pr: &Pr) -> (String, Color) {
    match pr.state.as_str() {
        "MERGED" => (format!(" ⇄ {} ", tr("Fusionado", "Merged")), c_purple()),
        "CLOSED" => (format!(" ✗ {} ", tr("Cerrado", "Closed")), c_error()),
        _ if pr.draft => (format!(" ◌ {} ", tr("Borrador", "Draft")), c_dim()),
        _ => (format!(" ● {} ", tr("Abierto", "Open")), c_ok()),
    }
}

fn review_label(decision: &str) -> Option<(&'static str, Color)> {
    match decision {
        "APPROVED" => Some((tr("aprobado", "approved"), c_ok())),
        "CHANGES_REQUESTED" => Some((tr("cambios solicitados", "changes requested"), c_error())),
        "REVIEW_REQUIRED" => Some((tr("falta revisión", "review required"), c_attention())),
        _ => None,
    }
}

/// One symbol summarising a set of checks.
fn check_mark(checks: &[Check], tick: u64) -> (&'static str, Color) {
    let (ok, failed, running, _) = tally(checks);
    if failed > 0 {
        ("✗", c_error())
    } else if running > 0 {
        (spinner(tick), c_running())
    } else if ok > 0 {
        ("✔", c_ok())
    } else {
        ("·", c_dim())
    }
}

fn check_icon(state: CheckState, tick: u64) -> (&'static str, Color) {
    match state {
        CheckState::Ok => ("✔", c_ok()),
        CheckState::Failed => ("✗", c_error()),
        CheckState::Running => (spinner(tick), c_running()),
        CheckState::Skipped => ("⊘", c_dim()),
    }
}

/// Segmented bar: passed, failed, running, skipped.
fn progress(checks: &[Check], width: usize) -> Vec<Span<'static>> {
    let (ok, failed, running, skipped) = tally(checks);
    let total = checks.len().max(1);
    let mut done = 0;
    let mut used = 0;
    [
        (ok, c_ok()),
        (failed, c_error()),
        (running, c_running()),
        (skipped, c_border()),
    ]
    .into_iter()
    .map(|(n, color)| {
        done += n;
        let end = done * width / total;
        let span = Span::styled("█".repeat(end - used), fg(color));
        used = end;
        span
    })
    .collect()
}

fn merge_color(pr: &Pr) -> Color {
    if pr.state == "MERGED" {
        c_purple()
    } else if pr.blocker().is_some() || tally(&pr.checks).1 > 0 {
        if pr.draft { c_border() } else { c_error() }
    } else if pr.warnings().is_empty() {
        c_ok()
    } else {
        c_attention()
    }
}

fn status_row(icon: &str, color: Color, text: String) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!(" {icon} "), bold(color)),
        Span::styled(text, fg(c_fg())),
    ])
}

/// GitHub-style summary: checks, review and mergeability.
fn merge_box(pr: &Pr, tick: u64, width: usize) -> Vec<Line<'static>> {
    let mut out = vec![];
    if pr.checks.is_empty() {
        out.push(status_row(
            "·",
            c_dim(),
            tr("Sin checks", "No checks").into(),
        ));
    } else {
        let (ok, failed, running, skipped) = tally(&pr.checks);
        let (icon, color) = check_mark(&pr.checks, tick);
        let mut parts = vec![format!(
            "{ok}/{} {}",
            pr.checks.len() - skipped,
            tr("ok", "passed")
        )];
        if failed > 0 {
            parts.push(format!("{failed} {}", tr("fallando", "failing")));
        }
        if running > 0 {
            parts.push(format!("{running} {}", tr("en curso", "in progress")));
        }
        if skipped > 0 {
            parts.push(format!("{skipped} {}", tr("omitidos", "skipped")));
        }
        let mut line = status_row(icon, color, format!("Checks: {}  ", parts.join(" · ")));
        let room = width.saturating_sub(line.width() + 1).min(30);
        line.spans.extend(progress(&pr.checks, room));
        out.push(line);
    }
    let reviewers = pr
        .reviewers
        .iter()
        .map(|(name, state)| {
            let icon = match state.as_str() {
                "APPROVED" => "✔",
                "CHANGES_REQUESTED" => "✗",
                "REQUESTED" => "◌",
                _ => "…",
            };
            format!("{icon} {name}")
        })
        .collect::<Vec<_>>()
        .join("  ");
    let (label, color) = review_label(&pr.review).unwrap_or((tr("revisiones", "reviews"), c_dim()));
    let icon = match pr.review.as_str() {
        "APPROVED" => "✔",
        "CHANGES_REQUESTED" => "✗",
        _ => "◌",
    };
    let who = if reviewers.is_empty() {
        tr("nadie todavía", "nobody yet").to_string()
    } else {
        reviewers
    };
    out.push(status_row(
        icon,
        color,
        trunc(&format!("{label}: {who}"), width.saturating_sub(4)),
    ));
    let (icon, color, text) = match (pr.state.as_str(), pr.mergeable.as_str()) {
        ("MERGED", _) => ("⇄", c_purple(), tr("Fusionado", "Merged")),
        ("CLOSED", _) => (
            "✗",
            c_error(),
            tr("Cerrado sin fusionar", "Closed without merging"),
        ),
        (_, "CONFLICTING") => (
            "✗",
            c_error(),
            tr(
                "Conflictos con la rama base",
                "Conflicts with the base branch",
            ),
        ),
        _ if pr.draft => ("◌", c_dim(), tr("Todavía es un borrador", "Still a draft")),
        _ if pr.merge_state == "BLOCKED" => (
            "!",
            c_attention(),
            tr("Bloqueado por reglas de la rama", "Blocked by branch rules"),
        ),
        _ if pr.merge_state == "BEHIND" => (
            "!",
            c_attention(),
            tr(
                "La rama está atrasada respecto a la base",
                "The branch is behind the base",
            ),
        ),
        (_, "MERGEABLE") => (
            "✔",
            c_ok(),
            tr(
                "Sin conflictos con la base",
                "No conflicts with the base branch",
            ),
        ),
        _ => (
            "…",
            c_dim(),
            tr("Calculando si se puede fusionar", "Checking mergeability"),
        ),
    };
    out.push(status_row(icon, color, text.into()));
    out
}

fn body_lines(src: &str, width: usize) -> Vec<Line<'static>> {
    markdown::render(src)
        .iter()
        .flat_map(|l| markdown::wrap(l, width))
        .collect()
}

fn conversation(pr: &Pr, width: usize) -> Vec<Line<'static>> {
    let now = now_unix_secs();
    let mut out = if pr.body.is_empty() {
        vec![Line::styled(
            tr("Sin descripción.", "No description."),
            fg(c_dim()),
        )]
    } else {
        body_lines(&pr.body, width)
    };
    for (author, when, verdict, body) in &pr.comments {
        let verb = match verdict.as_str() {
            "APPROVED" => tr(" · ✔ aprobó", " · ✔ approved"),
            "CHANGES_REQUESTED" => tr(" · ✗ pidió cambios", " · ✗ requested changes"),
            _ => "",
        };
        let head = format!("── {author}{verb} · {} ", format_age(when, now));
        let rule = "─".repeat(width.saturating_sub(head.width()));
        out.push(Line::default());
        out.push(Line::styled(format!("{head}{rule}"), bold(c_accent())));
        out.extend(body_lines(body, width));
    }
    out
}

fn duration(secs: i64) -> String {
    if secs >= 60 {
        format!("{}m{:02}s", secs / 60, secs % 60)
    } else {
        format!("{}s", secs.max(0))
    }
}

fn checks_tab(checks: &[Check], width: usize, tick: u64) -> Vec<Line<'static>> {
    if checks.is_empty() {
        return vec![Line::styled(
            tr("Este PR no tiene checks.", "This PR has no checks."),
            fg(c_dim()),
        )];
    }
    let now = now_unix_secs();
    let mut sorted: Vec<&Check> = checks.iter().collect();
    // Failures first, then what is still running.
    sorted.sort_by_key(|c| match c.state {
        CheckState::Failed => 0,
        CheckState::Running => 1,
        CheckState::Ok => 2,
        CheckState::Skipped => 3,
    });
    sorted
        .into_iter()
        .map(|c| {
            let (icon, color) = check_icon(c.state, tick);
            let took = match (c.state, c.started, c.completed) {
                (CheckState::Skipped, ..) => tr("omitido", "skipped").to_string(),
                (CheckState::Running, Some(s), _) => duration(now - s),
                (CheckState::Running, None, _) => tr("en cola", "queued").to_string(),
                (_, Some(s), Some(e)) => duration(e - s),
                _ => String::new(),
            };
            let name = if c.workflow.is_empty() {
                c.name.clone()
            } else {
                format!("{} / {}", c.workflow, c.name)
            };
            let name = trunc(&name, width.saturating_sub(took.width() + 5));
            let pad = width.saturating_sub(name.width() + took.width() + 4);
            Line::from(vec![
                Span::styled(format!(" {icon} "), bold(color)),
                Span::styled(name, fg(c_fg())),
                Span::raw(" ".repeat(pad)),
                Span::styled(took, fg(c_dim())),
            ])
        })
        .collect()
}

/// One file of a unified diff.
struct FileDiff<'a> {
    path: String,
    added: usize,
    deleted: usize,
    lines: Vec<&'a str>,
}

/// Splits `gh pr diff` output into files, dropping the git header lines before the first hunk.
fn split_diff(diff: &str) -> Vec<FileDiff<'_>> {
    let mut out: Vec<FileDiff> = vec![];
    let mut in_hunk = false;
    for line in diff.lines() {
        if let Some(names) = line.strip_prefix("diff --git ") {
            let name = names.rsplit_once(" b/").map_or(names, |(_, n)| n);
            out.push(FileDiff {
                path: clean(name),
                added: 0,
                deleted: 0,
                lines: vec![],
            });
            in_hunk = false;
            continue;
        }
        let Some(f) = out.last_mut() else { continue };
        if line.starts_with("@@") {
            in_hunk = true;
        } else if !in_hunk {
            // Renames, mode changes and binary files have no hunk to show.
            if ["rename ", "Binary ", "new file", "deleted file"]
                .iter()
                .any(|p| line.starts_with(p))
            {
                f.lines.push(line);
            }
            continue;
        } else if line.starts_with('+') {
            f.added += 1;
        } else if line.starts_with('-') {
            f.deleted += 1;
        }
        f.lines.push(line);
    }
    out
}

/// `@@ -12,7 +14,9 @@` → `(12, 14)`.
fn hunk_start(line: &str) -> Option<(usize, usize)> {
    let mut parts = line.split_whitespace().skip(1);
    let mut start = |sign| {
        let range = parts.next()?.strip_prefix(sign)?;
        range.split(',').next()?.parse().ok()
    };
    Some((start('-')?, start('+')?))
}

/// The changed lines of one file, with old/new line numbers and long lines wrapped.
fn diff_lines(file: &FileDiff, width: usize) -> Vec<Line<'static>> {
    const GUTTER: usize = 10;
    let (mut old, mut new) = (0, 0);
    let mut out = vec![];
    for raw in file.lines.iter().take(MAX_DIFF_LINES) {
        let line = clean(raw);
        let num = |n: usize| format!("{n:>4}");
        let blank = "    ".to_string();
        let (a, b) =
            if let Some((o, n)) = line.starts_with("@@").then(|| hunk_start(&line)).flatten() {
                (old, new) = (o, n);
                (blank.clone(), blank.clone())
            } else if line.starts_with('+') {
                new += 1;
                (blank.clone(), num(new - 1))
            } else if line.starts_with('-') {
                old += 1;
                (num(old - 1), blank.clone())
            } else if line.starts_with(' ') || line.is_empty() {
                old += 1;
                new += 1;
                (num(old - 1), num(new - 1))
            } else {
                (blank.clone(), blank.clone())
            };
        // Inside a hunk `+++`/`---` are changed lines, not file headers.
        let styled = if line.starts_with('+') {
            Line::styled(line, fg(c_ok()))
        } else if line.starts_with('-') {
            Line::styled(line, fg(c_error()))
        } else {
            super::git::style_diff_line(&line)
        };
        let rows = markdown::wrap(&styled, width.saturating_sub(GUTTER));
        for (i, row) in rows.into_iter().enumerate() {
            let gutter = if i == 0 {
                format!("{a} {b} ")
            } else {
                " ".repeat(GUTTER)
            };
            let style = row.spans.first().map_or(row.style, |s| s.style);
            let mut spans = vec![Span::styled(gutter, fg(c_dim()))];
            spans.extend(
                row.spans
                    .into_iter()
                    .map(|s| Span::styled(s.content, style)),
            );
            out.push(Line::from(spans));
        }
    }
    if file.lines.len() > MAX_DIFF_LINES {
        out.push(Line::styled(
            tr(
                "… diff truncado (o para verlo en el navegador)",
                "… diff truncated (o to see it in the browser)",
            ),
            fg(c_attention()),
        ));
    }
    out
}

/// A row of the file list: path on the left, `+a −d` on the right.
fn file_row(path: &str, added: usize, deleted: usize, width: usize, sel: bool) -> Line<'static> {
    let stats = format!("+{added} −{deleted}");
    let path = trunc_start(path, width.saturating_sub(stats.width() + 3));
    let pad = width.saturating_sub(path.width() + stats.width() + 2);
    let line = Line::from(vec![
        Span::styled(if sel { "▌" } else { " " }, fg(c_accent())),
        Span::styled(path, if sel { bold(c_accent()) } else { fg(c_fg()) }),
        Span::raw(" ".repeat(pad + 1)),
        Span::styled(format!("+{added}"), fg(c_ok())),
        Span::styled(format!(" −{deleted}"), fg(c_error())),
    ]);
    if sel {
        line.style(fg(c_fg()).bg(c_surface()))
    } else {
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    fn sample(draft: bool) -> Pr {
        let mut pr = parse_pr(&json!({
            "number": 7, "title": "Add viewer", "state": "OPEN", "isDraft": draft,
            "body": "<!-- marker -->\nHello **world**",
            "url": "https://github.com/o/r/pull/7", "author": {"login": "ana"},
            "baseRefName": "master", "headRefName": "feat/x", "headRefOid": "abc123",
            "additions": 3, "deletions": 1, "changedFiles": 1,
            "files": [{"path": "src/a.rs", "additions": 3, "deletions": 1}],
            "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN",
            "reviewRequests": [{"login": "bo"}],
            "reviews": [{"author": {"login": "cy"}, "state": "COMMENTED", "body": ""}],
            "statusCheckRollup": [
                {"__typename": "CheckRun", "name": "build", "status": "COMPLETED",
                 "conclusion": "SUCCESS"},
                {"__typename": "CheckRun", "name": "test", "status": "IN_PROGRESS",
                 "completedAt": "0001-01-01T00:00:00Z"},
                {"__typename": "StatusContext", "context": "lint", "state": "FAILURE"}
            ]
        }));
        pr.methods = vec![Method::Merge, Method::Squash];
        pr
    }

    const URL: &str = "https://github.com/o/r/pull/7";

    fn view(pr: Pr) -> View {
        let (mut v, _) = View::open(vec![PathBuf::from("/tmp")], vec![PathBuf::from("/tmp")]);
        v.detail = Some(Detail {
            dir: PathBuf::from("/tmp"),
            url: URL.into(),
            pr: Some(Box::new(pr)),
            tab: Tab::Conversation,
            scroll: 0,
            file: 0,
            diff: None,
            diff_req: 0,
        });
        v.loading = false;
        v
    }

    fn screen(v: &mut View, w: u16, h: u16) -> String {
        let mut term = match Terminal::new(TestBackend::new(w, h)) {
            Ok(t) => t,
            Err(e) => panic!("{e}"),
        };
        term.draw(|f| v.draw(f, f.area(), 0)).unwrap();
        let buf = term.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn parses_gh_json() {
        let pr = sample(false);
        assert_eq!(tally(&pr.checks), (1, 1, 1, 0));
        assert_eq!(pr.body, "Hello **world**");
        assert_eq!(pr.reviewers, [("bo".to_string(), "REQUESTED".to_string())]);
        assert!(pr.comments.is_empty());
        assert_eq!(pr.checks[1].completed, None);
        assert_eq!(pr.warnings().len(), 2);
        assert_eq!(repo_of(URL).as_deref(), Some("github.com/o/r"));
    }

    #[test]
    fn renders_header_checks_and_merge_box() {
        let mut v = view(sample(true));
        let s = screen(&mut v, 90, 28);
        for want in [
            "PR #7",
            tr("Borrador", "Draft"),
            "feat/x → master",
            "Checks: 1/3",
            "Hello world",
            tr("t Listo para revisión", "t Ready for review"),
        ] {
            assert!(s.contains(want), "missing {want:?} in\n{s}");
        }
        // Tiny areas must not panic.
        screen(&mut v, 30, 8);
    }

    #[test]
    fn draft_toggle_needs_confirmation() {
        let mut v = view(sample(true));
        assert!(matches!(v.on_key(KeyCode::Char('t')), Action::None));
        assert!(matches!(v.on_key(KeyCode::Char('n')), Action::None));
        assert!(!v.busy);
        v.on_key(KeyCode::Char('t'));
        let Action::Run { op, url, .. } = v.on_key(KeyCode::Char('y')) else {
            panic!("expected a gh action");
        };
        assert_eq!(op_args(&op, &url), ["pr", "ready", url.as_str()]);
        assert!(v.busy);
    }

    #[test]
    fn merge_is_refused_for_drafts_and_pins_the_head_commit() {
        let mut v = view(sample(true));
        v.on_key(KeyCode::Char('m'));
        assert!(!v.asking());
        assert!(v.notice.is_some());

        let mut v = view(sample(false));
        v.on_key(KeyCode::Char('m'));
        // Rebase is not allowed by this repository: the question stays.
        v.on_key(KeyCode::Char('r'));
        assert_eq!(v.ask, Some(Ask::Method));
        v.on_key(KeyCode::Char('s'));
        let Action::Run { op, url, .. } = v.on_key(KeyCode::Char('y')) else {
            panic!("expected a gh action");
        };
        assert_eq!(
            op_args(&op, &url),
            [
                "pr",
                "merge",
                url.as_str(),
                "--squash",
                "--match-head-commit",
                "abc123"
            ]
        );
    }

    #[test]
    fn new_commits_cancel_a_pending_merge() {
        let mut v = view(sample(false));
        v.on_key(KeyCode::Char('m'));
        v.on_key(KeyCode::Char('m'));
        v.req = 99;
        let mut newer = sample(false);
        newer.head_oid = "def456".into();
        v.on_loaded(Loaded::Pr(99, Ok(Box::new(newer))));
        assert!(!v.asking());
    }

    const DIFF: &str = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -10,2 +10,2 @@ fn x()\n keep\n-old line\n+new line\ndiff --git a/b.md b/b.md\n--- a/b.md\n+++ b/b.md\n@@ -0,0 +1 @@\n+second file\n";

    #[test]
    fn diff_tab_shows_file_list_and_numbered_changes() {
        let files = split_diff(DIFF);
        assert_eq!(files.len(), 2);
        assert_eq!((files[0].added, files[0].deleted), (1, 1));
        assert_eq!(hunk_start("@@ -0,0 +1 @@"), Some((0, 1)));

        let mut v = view(sample(false));
        assert!(screen(&mut v, 100, 28).contains(tr("3 Ver diff", "3 View diff")));
        v.on_key(KeyCode::Char('3'));
        v.on_loaded(Loaded::Diff(
            v.detail.as_ref().map_or(0, |d| d.diff_req),
            Ok(DIFF.into()),
        ));
        for width in [100, 60] {
            let s = screen(&mut v, width, 28);
            for want in [
                "src/a.rs",
                "b.md",
                "  11      -old line",
                "       11 +new line",
            ] {
                assert!(s.contains(want), "missing {want:?} in\n{s}");
            }
            assert!(!s.contains("second file"));
        }
        v.on_key(KeyCode::Char('n'));
        v.on_key(KeyCode::Char('n'));
        assert!(screen(&mut v, 100, 28).contains("+second file"));
    }

    fn entries(repo: &str, prs: &[(u64, &str)]) -> Vec<Entry> {
        let v: Vec<Value> = prs
            .iter()
            .map(|(n, branch)| {
                json!({"number": n, "title": "t", "headRefName": branch,
                       "url": format!("https://github.com/o/{n}/pull/{n}")})
            })
            .collect();
        parse_list(Path::new(repo), repo, &Value::Array(v))
    }

    #[test]
    fn several_repos_mark_current_branches_and_list_each_pr_once() {
        let mut out = vec![];
        add_entries(&mut out, entries("main", &[(1, "feat/a")]), Some("master"));
        // A second worktree of the same repository has the branch checked out.
        add_entries(&mut out, entries("wt", &[(1, "feat/a")]), Some("feat/a"));
        assert_eq!(out.len(), 1);
        assert!(out[0].current && out[0].repo == "wt");

        // Only one checked-out PR: open it. Two: let the user pick.
        let (mut v, _) = View::open(vec![PathBuf::from("/tmp")], vec![PathBuf::from("/tmp")]);
        add_entries(&mut out, entries("web", &[(2, "feat/b")]), Some("feat/b"));
        v.on_loaded(Loaded::List(v.req, Ok((out.clone(), vec![]))));
        assert!(v.detail.is_none());
        let s = screen(&mut v, 90, 20);
        assert!(s.contains("wt · ") && s.contains("web · "), "{s}");

        let (mut v, _) = View::open(vec![PathBuf::from("/tmp")], vec![PathBuf::from("/tmp")]);
        v.on_loaded(Loaded::List(
            v.req,
            Ok((out[..1].to_vec(), vec!["x: no".into()])),
        ));
        assert!(v.detail.is_some());
    }
}
