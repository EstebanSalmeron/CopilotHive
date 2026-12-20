//! Right-hand Kubernetes viewer (`K`): contexts/namespaces, Pods, Services, streaming logs and port-forwards.
use super::multi::fuzzy;
use super::settings::tr;
use super::theme::*;
use super::widgets::{block, centered, trunc};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{SystemTime, UNIX_EPOCH};
use unicode_width::UnicodeWidthStr;

const MAX_LOG_LINES: usize = 5000;
const LOG_TAIL: &str = "200";

pub(super) enum Key {
    Handled,
    Blur,
    Close,
    Unhandled,
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(super) enum Ns {
    #[default]
    Default,
    All,
    Named(String),
}

impl Ns {
    fn label(&self) -> &str {
        match self {
            Ns::Default => "default",
            Ns::All => "*",
            Ns::Named(s) => s.as_str(),
        }
    }
}

/// Per-tab remembered cluster/namespace selection (kept in memory for the session).
#[derive(Clone, Default, Debug)]
pub(super) struct Memory {
    pub(super) context: Option<String>,
    pub(super) namespace: Ns,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    Pods,
    Services,
    Forwards,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Pod {
    name: String,
    namespace: String,
    status: String,
    ready: String,
    restarts: u64,
    age: String,
    containers: Vec<String>,
    ports: Vec<(u16, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Service {
    name: String,
    namespace: String,
    kind: String,
    cluster_ip: String,
    ports_summary: String,
    ports: Vec<(u16, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FwdState {
    Running,
    Stopped,
    Failed(String),
}

struct Forward {
    id: u64,
    context: String,
    namespace: String,
    target: String,
    local: u16,
    remote: u16,
    child: Option<Child>,
    state: FwdState,
    err_rx: Option<Receiver<String>>,
}

impl Forward {
    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.err_rx = None;
        if self.state == FwdState::Running {
            self.state = FwdState::Stopped;
        }
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.stop();
    }
}

/// App-wide active port-forwards; they survive closing the K8s panel or switching tabs.
#[derive(Default)]
pub(super) struct Forwards {
    next_id: u64,
    items: Vec<Forward>,
}

impl Forwards {
    pub(super) fn active_count(&self) -> usize {
        self.items
            .iter()
            .filter(|f| f.state == FwdState::Running)
            .count()
    }

    pub(super) fn poll(&mut self) -> bool {
        let mut changed = false;
        for f in &mut self.items {
            if let Some(rx) = &f.err_rx {
                while let Ok(line) = rx.try_recv() {
                    if !line.trim().is_empty() && f.state == FwdState::Running {
                        let low = line.to_ascii_lowercase();
                        if low.contains("error") || low.contains("unable") || low.contains("failed")
                        {
                            f.state = FwdState::Failed(line.trim().to_string());
                            changed = true;
                        }
                    }
                }
            }
            if let Some(c) = &mut f.child
                && let Ok(Some(st)) = c.try_wait()
            {
                let mut err_msg = String::new();
                if let Some(rx) = &f.err_rx {
                    while let Ok(l) = rx.try_recv() {
                        if !l.trim().is_empty() {
                            err_msg = l.trim().to_string();
                        }
                    }
                }
                f.child = None;
                f.err_rx = None;
                if f.state == FwdState::Running {
                    f.state = if st.success() {
                        FwdState::Stopped
                    } else if !err_msg.is_empty() {
                        FwdState::Failed(err_msg)
                    } else {
                        FwdState::Failed(format!("exit {}", st.code().unwrap_or(-1)))
                    };
                }
                changed = true;
            }
        }
        changed
    }

    fn start(
        &mut self,
        context: &str,
        namespace: &str,
        target: &str,
        local: u16,
        remote: u16,
    ) -> Result<(), String> {
        if self
            .items
            .iter()
            .any(|f| f.state == FwdState::Running && f.local == local)
        {
            return Err(format!(
                "{} {local}",
                tr(
                    "ya hay un port-forward en el puerto",
                    "port-forward already active on port"
                )
            ));
        }
        if TcpListener::bind(("127.0.0.1", local)).is_err() {
            return Err(format!(
                "{} {local}",
                tr("puerto local ocupado:", "local port already in use:")
            ));
        }
        let mut cmd = Command::new("kubectl");
        if !context.is_empty() {
            cmd.args(["--context", context]);
        }
        if !namespace.is_empty() {
            cmd.args(["-n", namespace]);
        }
        cmd.args(["port-forward", target, &format!("{local}:{remote}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("kubectl: {e}"))?;
        let err_rx = child.stderr.take().map(|stderr| {
            let (tx, rx) = channel();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
            rx
        });
        let id = self.next_id;
        self.next_id += 1;
        self.items.push(Forward {
            id,
            context: context.to_string(),
            namespace: namespace.to_string(),
            target: target.to_string(),
            local,
            remote,
            child: Some(child),
            state: FwdState::Running,
            err_rx,
        });
        Ok(())
    }

    fn stop_and_remove(&mut self, id: u64) {
        if let Some(i) = self.items.iter().position(|f| f.id == id) {
            let mut f = self.items.remove(i);
            f.stop();
        }
    }
}

struct LogView {
    pod: String,
    namespace: String,
    containers: Vec<String>,
    container_idx: usize,
    previous: bool,
    lines: Vec<String>,
    scroll: usize,
    follow: bool,
    child: Option<Child>,
    rx: Receiver<String>,
}

impl LogView {
    fn open(
        context: Option<&str>,
        pod: String,
        namespace: String,
        containers: Vec<String>,
        container_idx: usize,
        previous: bool,
    ) -> Self {
        let (tx, rx) = channel();
        let container = containers.get(container_idx).cloned();
        let mut cmd = Command::new("kubectl");
        if let Some(ctx) = context
            && !ctx.is_empty()
        {
            cmd.args(["--context", ctx]);
        }
        if !namespace.is_empty() {
            cmd.args(["-n", &namespace]);
        }
        cmd.args(["logs", &pod, "--tail", LOG_TAIL]);
        if previous {
            cmd.arg("--previous");
        } else {
            cmd.arg("-f");
        }
        if let Some(c) = &container {
            cmd.args(["-c", c]);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut lines = vec![];
        let child = match cmd.spawn() {
            Ok(mut c) => {
                if let Some(out) = c.stdout.take() {
                    let tx = tx.clone();
                    std::thread::spawn(move || {
                        for l in BufReader::new(out).lines().map_while(Result::ok) {
                            if tx.send(l).is_err() {
                                break;
                            }
                        }
                    });
                }
                if let Some(err) = c.stderr.take() {
                    std::thread::spawn(move || {
                        for l in BufReader::new(err).lines().map_while(Result::ok) {
                            if tx.send(format!("[stderr] {l}")).is_err() {
                                break;
                            }
                        }
                    });
                }
                Some(c)
            }
            Err(e) => {
                lines.push(format!("kubectl: {e}"));
                None
            }
        };
        LogView {
            pod,
            namespace,
            containers,
            container_idx,
            previous,
            lines,
            scroll: 0,
            follow: true,
            child,
            rx,
        }
    }

    fn drain(&mut self) -> bool {
        let mut got = false;
        while let Ok(line) = self.rx.try_recv() {
            self.lines.push(line.replace('\t', "    "));
            got = true;
        }
        if self.lines.len() > MAX_LOG_LINES {
            let excess = self.lines.len() - MAX_LOG_LINES;
            self.lines.drain(0..excess);
            self.scroll = self.scroll.saturating_sub(excess);
        }
        got
    }

    fn streaming(&mut self) -> bool {
        if let Some(c) = &mut self.child
            && c.try_wait().ok().flatten().is_some()
        {
            self.child = None;
        }
        self.child.is_some()
    }
}

impl Drop for LogView {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

enum Detail {
    Logs(LogView),
    Describe {
        title: String,
        lines: Vec<String>,
        scroll: usize,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickKind {
    Context,
    Namespace,
}

enum Overlay {
    Picker {
        kind: PickKind,
        items: Vec<String>,
        query: String,
        sel: usize,
        top: usize,
    },
    PortForward {
        target: String,
        namespace: String,
        ports: Vec<(u16, String)>,
        port_idx: usize,
        local: String,
        remote: String,
        focus_remote: bool,
        err: Option<String>,
    },
}

enum Reply {
    Init(u64, Result<String, String>),
    Contexts(u64, Result<Vec<String>, String>),
    Namespaces(u64, Result<Vec<String>, String>),
    Pods(u64, Result<Vec<Pod>, String>),
    Services(u64, Result<Vec<Service>, String>),
    Describe(u64, String, Result<String, String>),
}

pub(super) struct Panel {
    context: Option<String>,
    namespace: Ns,
    section: Section,
    pods: Vec<Pod>,
    services: Vec<Service>,
    sel: usize,
    list_top: usize,
    filter: String,
    filtering: bool,
    detail: Option<Detail>,
    overlay: Option<Overlay>,
    rx: Option<Receiver<Reply>>,
    req: u64,
    loading: bool,
    err: Option<String>,
    body_h: usize,
}

impl Panel {
    pub(super) fn open(mem: &Memory) -> Self {
        let mut p = Panel {
            context: mem.context.clone(),
            namespace: mem.namespace.clone(),
            section: Section::Pods,
            pods: vec![],
            services: vec![],
            sel: 0,
            list_top: 0,
            filter: String::new(),
            filtering: false,
            detail: None,
            overlay: None,
            rx: None,
            req: 0,
            loading: false,
            err: None,
            body_h: 20,
        };
        if p.context.is_some() {
            p.refresh();
        } else {
            p.load_current_context();
        }
        p
    }

    pub(super) fn memory(&self) -> Memory {
        Memory {
            context: self.context.clone(),
            namespace: self.namespace.clone(),
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.loading || matches!(self.detail, Some(Detail::Logs(_)))
    }

    pub(super) fn poll(&mut self) -> bool {
        let mut dirty = false;
        if let Some(rx) = &self.rx {
            let mut replies = vec![];
            while let Ok(r) = rx.try_recv() {
                replies.push(r);
            }
            for r in replies {
                dirty = true;
                self.handle_reply(r);
            }
        }
        if let Some(Detail::Logs(l)) = &mut self.detail {
            if l.drain() {
                dirty = true;
            }
            l.streaming();
        }
        dirty
    }

    fn next_req(&mut self) -> u64 {
        self.req += 1;
        self.req
    }

    fn spawn_job(&mut self, f: impl FnOnce(u64) -> Reply + Send + 'static) {
        let req = self.next_req();
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.loading = true;
        self.err = None;
        std::thread::spawn(move || {
            let _ = tx.send(f(req));
        });
    }

    fn load_current_context(&mut self) {
        self.spawn_job(|req| {
            let res = run_kubectl(None, &["config", "current-context"])
                .map(|s| s.trim().to_string())
                .and_then(|s| {
                    if s.is_empty() {
                        Err(tr("sin contexto activo", "no active context").to_string())
                    } else {
                        Ok(s)
                    }
                });
            Reply::Init(req, res)
        });
    }

    fn refresh(&mut self) {
        let ctx = self.context.clone();
        let ns = self.namespace.clone();
        match self.section {
            Section::Pods => self.spawn_job(move |req| {
                let mut args = vec!["get", "pods", "-o", "json"];
                push_ns_args(&mut args, &ns);
                let res = run_kubectl(ctx.as_deref(), &args).and_then(|o| parse_pods(&o));
                Reply::Pods(req, res)
            }),
            Section::Services => self.spawn_job(move |req| {
                let mut args = vec!["get", "services", "-o", "json"];
                push_ns_args(&mut args, &ns);
                let res = run_kubectl(ctx.as_deref(), &args).and_then(|o| parse_services(&o));
                Reply::Services(req, res)
            }),
            Section::Forwards => {
                self.loading = false;
                self.err = None;
            }
        }
    }

    fn open_context_picker(&mut self) {
        self.spawn_job(|req| {
            let res = run_kubectl(None, &["config", "get-contexts", "-o", "name"])
                .map(|o| parse_lines(&o));
            Reply::Contexts(req, res)
        });
    }

    fn open_namespace_picker(&mut self) {
        let ctx = self.context.clone();
        self.spawn_job(move |req| {
            let res = run_kubectl(
                ctx.as_deref(),
                &[
                    "get",
                    "namespaces",
                    "-o",
                    "jsonpath={.items[*].metadata.name}",
                ],
            )
            .map(|o| parse_namespaces(&o));
            Reply::Namespaces(req, res)
        });
    }

    fn open_describe(&mut self, kind: &'static str, name: String, ns: String) {
        let ctx = self.context.clone();
        let title = format!("{kind}/{name}");
        self.spawn_job(move |req| {
            let mut args = vec!["describe", kind, &name];
            if !ns.is_empty() {
                args.extend(["-n", &ns]);
            }
            let res = run_kubectl(ctx.as_deref(), &args);
            Reply::Describe(req, title, res)
        });
    }

    fn handle_reply(&mut self, r: Reply) {
        let req = match &r {
            Reply::Init(q, _)
            | Reply::Contexts(q, _)
            | Reply::Namespaces(q, _)
            | Reply::Pods(q, _)
            | Reply::Services(q, _)
            | Reply::Describe(q, _, _) => *q,
        };
        if req != self.req {
            return;
        }
        self.loading = false;
        self.rx = None;
        match r {
            Reply::Init(_, Ok(ctx)) => {
                self.context = Some(ctx);
                self.refresh();
            }
            Reply::Init(_, Err(e)) => self.err = Some(e),
            Reply::Contexts(_, Ok(items)) => {
                let sel = self
                    .context
                    .as_deref()
                    .and_then(|c| items.iter().position(|x| x == c))
                    .unwrap_or(0);
                self.overlay = Some(Overlay::Picker {
                    kind: PickKind::Context,
                    items,
                    query: String::new(),
                    sel,
                    top: 0,
                });
            }
            Reply::Contexts(_, Err(e)) => self.err = Some(e),
            Reply::Namespaces(_, Ok(mut items)) => {
                items.insert(0, "*".into());
                let cur = self.namespace.label();
                let sel = items.iter().position(|x| x == cur).unwrap_or(0);
                self.overlay = Some(Overlay::Picker {
                    kind: PickKind::Namespace,
                    items,
                    query: String::new(),
                    sel,
                    top: 0,
                });
            }
            Reply::Namespaces(_, Err(e)) => self.err = Some(e),
            Reply::Pods(_, Ok(pods)) => {
                self.pods = pods;
                self.sel = self.sel.min(self.pods.len().saturating_sub(1));
            }
            Reply::Pods(_, Err(e)) => self.err = Some(e),
            Reply::Services(_, Ok(services)) => {
                self.services = services;
                self.sel = self.sel.min(self.services.len().saturating_sub(1));
            }
            Reply::Services(_, Err(e)) => self.err = Some(e),
            Reply::Describe(_, title, Ok(text)) => {
                let lines = text.lines().map(|l| l.replace('\t', "    ")).collect();
                self.detail = Some(Detail::Describe {
                    title,
                    lines,
                    scroll: 0,
                });
            }
            Reply::Describe(_, _, Err(e)) => self.err = Some(e),
        }
    }

    fn filtered_pods(&self) -> Vec<usize> {
        if self.filter.is_empty() {
            return (0..self.pods.len()).collect();
        }
        let mut scored: Vec<(i32, usize)> = self
            .pods
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let hay = format!("{} {} {}", p.namespace, p.name, p.status);
                fuzzy(&self.filter, &hay).map(|s| (s, i))
            })
            .collect();
        scored.sort_by_key(|&(sc, i)| (std::cmp::Reverse(sc), i));
        scored.into_iter().map(|(_, i)| i).collect()
    }

    fn filtered_services(&self) -> Vec<usize> {
        if self.filter.is_empty() {
            return (0..self.services.len()).collect();
        }
        let mut scored: Vec<(i32, usize)> = self
            .services
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                let hay = format!("{} {} {}", s.namespace, s.name, s.ports_summary);
                fuzzy(&self.filter, &hay).map(|sc| (sc, i))
            })
            .collect();
        scored.sort_by_key(|&(sc, i)| (std::cmp::Reverse(sc), i));
        scored.into_iter().map(|(_, i)| i).collect()
    }

    fn list_len(&self, fwds: &Forwards) -> usize {
        match self.section {
            Section::Pods => self.filtered_pods().len(),
            Section::Services => self.filtered_services().len(),
            Section::Forwards => fwds.items.len(),
        }
    }

    fn open_logs_for_selected(&mut self) {
        let vis = self.filtered_pods();
        let Some(&idx) = vis.get(self.sel) else {
            return;
        };
        let p = &self.pods[idx];
        let view = LogView::open(
            self.context.as_deref(),
            p.name.clone(),
            p.namespace.clone(),
            p.containers.clone(),
            0,
            false,
        );
        self.detail = Some(Detail::Logs(view));
    }

    fn open_pf_for_selected(&mut self) {
        match self.section {
            Section::Pods => {
                let vis = self.filtered_pods();
                let Some(&idx) = vis.get(self.sel) else {
                    return;
                };
                let p = &self.pods[idx];
                let first = p
                    .ports
                    .first()
                    .map(|(n, _)| n.to_string())
                    .unwrap_or_default();
                self.overlay = Some(Overlay::PortForward {
                    target: format!("pod/{}", p.name),
                    namespace: p.namespace.clone(),
                    ports: p.ports.clone(),
                    port_idx: 0,
                    local: first.clone(),
                    remote: first,
                    focus_remote: false,
                    err: None,
                });
            }
            Section::Services => {
                let vis = self.filtered_services();
                let Some(&idx) = vis.get(self.sel) else {
                    return;
                };
                let s = &self.services[idx];
                let first = s
                    .ports
                    .first()
                    .map(|(n, _)| n.to_string())
                    .unwrap_or_default();
                self.overlay = Some(Overlay::PortForward {
                    target: format!("svc/{}", s.name),
                    namespace: s.namespace.clone(),
                    ports: s.ports.clone(),
                    port_idx: 0,
                    local: first.clone(),
                    remote: first,
                    focus_remote: false,
                    err: None,
                });
            }
            Section::Forwards => {}
        }
    }

    pub(super) fn on_key(&mut self, code: KeyCode, mods: KeyModifiers, fwds: &mut Forwards) -> Key {
        if self.overlay.is_some() {
            return self.on_overlay_key(code, mods, fwds);
        }
        if self.detail.is_some() {
            return self.on_detail_key(code);
        }
        if self.filtering {
            match code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.filtering = false;
                    self.sel = 0;
                    self.list_top = 0;
                }
                KeyCode::Enter => self.filtering = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.sel = 0;
                    self.list_top = 0;
                }
                KeyCode::Char(c) if !mods.contains(KeyModifiers::CONTROL) => {
                    self.filter.push(c);
                    self.sel = 0;
                    self.list_top = 0;
                }
                _ => {}
            }
            return Key::Handled;
        }
        match code {
            KeyCode::Char('K') => Key::Close,
            KeyCode::Esc => {
                if !self.filter.is_empty() {
                    self.filter.clear();
                    self.sel = 0;
                    self.list_top = 0;
                    Key::Handled
                } else {
                    Key::Blur
                }
            }
            KeyCode::Char('1') => {
                self.switch_section(Section::Pods);
                Key::Handled
            }
            KeyCode::Char('2') => {
                self.switch_section(Section::Services);
                Key::Handled
            }
            KeyCode::Char('3') => {
                self.switch_section(Section::Forwards);
                Key::Handled
            }
            KeyCode::Char('c') => {
                self.open_context_picker();
                Key::Handled
            }
            KeyCode::Char('n') => {
                self.open_namespace_picker();
                Key::Handled
            }
            KeyCode::Char('/') if self.section != Section::Forwards => {
                self.filtering = true;
                Key::Handled
            }
            KeyCode::Char('r') => {
                self.refresh();
                Key::Handled
            }
            KeyCode::Char('l') if self.section == Section::Pods => {
                self.open_logs_for_selected();
                Key::Handled
            }
            KeyCode::Enter => {
                match self.section {
                    Section::Pods => self.open_logs_for_selected(),
                    Section::Services => self.open_pf_for_selected(),
                    Section::Forwards => {}
                }
                Key::Handled
            }
            KeyCode::Char('d') if self.section != Section::Forwards => {
                match self.section {
                    Section::Pods => {
                        let vis = self.filtered_pods();
                        if let Some(&idx) = vis.get(self.sel) {
                            let p = &self.pods[idx];
                            self.open_describe("pod", p.name.clone(), p.namespace.clone());
                        }
                    }
                    Section::Services => {
                        let vis = self.filtered_services();
                        if let Some(&idx) = vis.get(self.sel) {
                            let s = &self.services[idx];
                            self.open_describe("service", s.name.clone(), s.namespace.clone());
                        }
                    }
                    Section::Forwards => {}
                }
                Key::Handled
            }
            KeyCode::Char('f') if self.section != Section::Forwards => {
                self.open_pf_for_selected();
                Key::Handled
            }
            KeyCode::Char('x') if self.section == Section::Forwards => {
                if let Some(id) = fwds.items.get(self.sel).map(|f| f.id) {
                    fwds.stop_and_remove(id);
                    self.sel = self.sel.min(fwds.items.len().saturating_sub(1));
                }
                Key::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll(-1, fwds);
                Key::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll(1, fwds);
                Key::Handled
            }
            KeyCode::PageUp => {
                let step = self.page() as isize;
                self.scroll(-step, fwds);
                Key::Handled
            }
            KeyCode::PageDown => {
                let step = self.page() as isize;
                self.scroll(step, fwds);
                Key::Handled
            }
            KeyCode::Home => {
                self.edge(true, fwds);
                Key::Handled
            }
            KeyCode::End => {
                self.edge(false, fwds);
                Key::Handled
            }
            _ => Key::Unhandled,
        }
    }

    fn switch_section(&mut self, sec: Section) {
        if self.section == sec {
            return;
        }
        self.section = sec;
        self.sel = 0;
        self.list_top = 0;
        self.filter.clear();
        self.filtering = false;
        self.refresh();
    }

    fn on_detail_key(&mut self, code: KeyCode) -> Key {
        match code {
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('q') => {
                self.detail = None;
                Key::Handled
            }
            KeyCode::Char('K') => Key::Close,
            KeyCode::Char('p') if matches!(self.detail, Some(Detail::Logs(_))) => {
                if let Some(Detail::Logs(old)) = self.detail.take() {
                    self.detail = Some(Detail::Logs(LogView::open(
                        self.context.as_deref(),
                        old.pod.clone(),
                        old.namespace.clone(),
                        old.containers.clone(),
                        old.container_idx,
                        !old.previous,
                    )));
                }
                Key::Handled
            }
            KeyCode::Tab if matches!(self.detail, Some(Detail::Logs(_))) => {
                if let Some(Detail::Logs(old)) = self.detail.take() {
                    let next = if old.containers.is_empty() {
                        0
                    } else {
                        (old.container_idx + 1) % old.containers.len()
                    };
                    self.detail = Some(Detail::Logs(LogView::open(
                        self.context.as_deref(),
                        old.pod.clone(),
                        old.namespace.clone(),
                        old.containers.clone(),
                        next,
                        old.previous,
                    )));
                }
                Key::Handled
            }
            KeyCode::Char('r') if matches!(self.detail, Some(Detail::Logs(_))) => {
                if let Some(Detail::Logs(old)) = self.detail.take() {
                    self.detail = Some(Detail::Logs(LogView::open(
                        self.context.as_deref(),
                        old.pod.clone(),
                        old.namespace.clone(),
                        old.containers.clone(),
                        old.container_idx,
                        old.previous,
                    )));
                }
                Key::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll_detail(-1);
                Key::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll_detail(1);
                Key::Handled
            }
            KeyCode::PageUp => {
                let step = self.page() as isize;
                self.scroll_detail(-step);
                Key::Handled
            }
            KeyCode::PageDown => {
                let step = self.page() as isize;
                self.scroll_detail(step);
                Key::Handled
            }
            KeyCode::Home => {
                self.edge_detail(true);
                Key::Handled
            }
            KeyCode::End => {
                self.edge_detail(false);
                Key::Handled
            }
            _ => Key::Unhandled,
        }
    }

    fn on_overlay_key(&mut self, code: KeyCode, mods: KeyModifiers, fwds: &mut Forwards) -> Key {
        match self.overlay.as_mut() {
            Some(Overlay::Picker {
                kind,
                items,
                query,
                sel,
                top,
            }) => {
                let matches = picker_matches(items, query);
                match code {
                    KeyCode::Esc => {
                        if !query.is_empty() {
                            query.clear();
                            *sel = 0;
                            *top = 0;
                        } else {
                            self.overlay = None;
                        }
                    }
                    KeyCode::Up => *sel = sel.saturating_sub(1),
                    KeyCode::Down => *sel = (*sel + 1).min(matches.len().saturating_sub(1)),
                    KeyCode::Backspace => {
                        query.pop();
                        *sel = 0;
                        *top = 0;
                    }
                    KeyCode::Enter => {
                        let chosen = matches.get(*sel).and_then(|&i| items.get(i)).cloned();
                        let k = *kind;
                        self.overlay = None;
                        if let Some(val) = chosen {
                            match k {
                                PickKind::Context => {
                                    self.context = Some(val);
                                    self.pods.clear();
                                    self.services.clear();
                                }
                                PickKind::Namespace => {
                                    self.namespace =
                                        if val == "*" { Ns::All } else { Ns::Named(val) };
                                }
                            }
                            self.sel = 0;
                            self.list_top = 0;
                            self.refresh();
                        }
                    }
                    KeyCode::Char(c) if !mods.contains(KeyModifiers::CONTROL) => {
                        query.push(c);
                        *sel = 0;
                        *top = 0;
                    }
                    _ => {}
                }
                Key::Handled
            }
            Some(Overlay::PortForward {
                target,
                namespace,
                ports,
                port_idx,
                local,
                remote,
                focus_remote,
                err,
            }) => {
                match code {
                    KeyCode::Esc => self.overlay = None,
                    KeyCode::Tab | KeyCode::Left | KeyCode::Right => {
                        *focus_remote = !*focus_remote;
                    }
                    KeyCode::Up | KeyCode::Down if ports.len() > 1 => {
                        let n = ports.len();
                        *port_idx = if code == KeyCode::Up {
                            (*port_idx + n - 1) % n
                        } else {
                            (*port_idx + 1) % n
                        };
                        let p = ports[*port_idx].0.to_string();
                        *local = p.clone();
                        *remote = p;
                        *err = None;
                    }
                    KeyCode::Backspace => {
                        let f = if *focus_remote { remote } else { local };
                        f.pop();
                        *err = None;
                    }
                    KeyCode::Char(c) if c.is_ascii_digit() => {
                        let f = if *focus_remote { remote } else { local };
                        if f.len() < 5 {
                            f.push(c);
                        }
                        *err = None;
                    }
                    KeyCode::Enter => match parse_port_pair(local, remote) {
                        Ok((lp, rp)) => {
                            let ctx = self.context.as_deref().unwrap_or("");
                            match fwds.start(ctx, namespace, target, lp, rp) {
                                Ok(()) => {
                                    self.overlay = None;
                                    self.section = Section::Forwards;
                                    self.sel = fwds.items.len().saturating_sub(1);
                                    self.list_top = 0;
                                }
                                Err(e) => *err = Some(e),
                            }
                        }
                        Err(e) => *err = Some(e),
                    },
                    _ => {}
                }
                Key::Handled
            }
            None => Key::Unhandled,
        }
    }

    pub(super) fn page(&self) -> usize {
        self.body_h.saturating_sub(1).max(1)
    }

    fn scroll_detail(&mut self, delta: isize) {
        let h = self.body_h.max(1);
        match &mut self.detail {
            Some(Detail::Logs(l)) => {
                let max = l.lines.len().saturating_sub(h);
                if delta < 0 {
                    l.follow = false;
                    l.scroll = l.scroll.saturating_sub(delta.unsigned_abs());
                } else {
                    l.scroll = l.scroll.saturating_add(delta as usize).min(max);
                    if l.scroll >= max {
                        l.follow = true;
                    }
                }
            }
            Some(Detail::Describe { lines, scroll, .. }) => {
                let max = lines.len().saturating_sub(h);
                *scroll = step_usize(*scroll, delta, max);
            }
            None => {}
        }
    }

    fn edge_detail(&mut self, top: bool) {
        let h = self.body_h.max(1);
        match &mut self.detail {
            Some(Detail::Logs(l)) => {
                if top {
                    l.follow = false;
                    l.scroll = 0;
                } else {
                    l.follow = true;
                    l.scroll = l.lines.len().saturating_sub(h);
                }
            }
            Some(Detail::Describe { lines, scroll, .. }) => {
                *scroll = if top {
                    0
                } else {
                    lines.len().saturating_sub(h)
                };
            }
            None => {}
        }
    }

    pub(super) fn scroll(&mut self, delta: isize, fwds: &Forwards) {
        if self.detail.is_some() {
            self.scroll_detail(delta);
            return;
        }
        let max = self.list_len(fwds).saturating_sub(1);
        self.sel = step_usize(self.sel, delta, max);
    }

    pub(super) fn edge(&mut self, top: bool, fwds: &Forwards) {
        if self.detail.is_some() {
            self.edge_detail(top);
            return;
        }
        self.sel = if top {
            0
        } else {
            self.list_len(fwds).saturating_sub(1)
        };
    }

    pub(super) fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if let Some(Overlay::Picker { .. }) = &self.overlay {
            return vec![
                ("↑↓", tr("elegir", "pick")),
                ("Enter", tr("seleccionar", "select")),
                ("Esc", tr("cerrar", "close")),
            ];
        }
        if let Some(Overlay::PortForward { .. }) = &self.overlay {
            return vec![
                ("Tab", tr("local/remoto", "local/remote")),
                ("↑↓", tr("puerto", "port")),
                ("Enter", tr("iniciar", "start")),
                ("Esc", tr("cancelar", "cancel")),
            ];
        }
        if let Some(Detail::Logs(_)) = &self.detail {
            return vec![
                ("p", "--previous"),
                ("Tab", tr("contenedor", "container")),
                ("End", "follow"),
                ("r", tr("reiniciar", "restart")),
                ("Esc", tr("volver", "back")),
            ];
        }
        if let Some(Detail::Describe { .. }) = &self.detail {
            return vec![("↑↓ PgUp/Dn", "scroll"), ("Esc", tr("volver", "back"))];
        }
        let mut h = vec![
            ("1/2/3", "Pods/Svc/Fwd"),
            ("c", "cluster"),
            ("n", "namespace"),
        ];
        match self.section {
            Section::Pods => h.extend([
                ("l", "logs"),
                ("f", "port-fwd"),
                ("d", "describe"),
                ("/", tr("filtrar", "filter")),
                ("r", tr("refrescar", "refresh")),
            ]),
            Section::Services => h.extend([
                ("f", "port-fwd"),
                ("d", "describe"),
                ("/", tr("filtrar", "filter")),
                ("r", tr("refrescar", "refresh")),
            ]),
            Section::Forwards => h.push(("x", tr("parar", "stop"))),
        }
        h.extend([("[]", tr("panel", "pane")), ("K", tr("cerrar", "close"))]);
        h
    }

    pub(super) fn draw(
        &mut self,
        f: &mut Frame,
        area: Rect,
        focused: bool,
        fwds: &Forwards,
        tick: u64,
    ) {
        let ctx_str = self.context.as_deref().unwrap_or("…");
        let title = format!(" k8s · {ctx_str} · ns:{} ", self.namespace.label());
        let border = context_border_color(self.context.as_deref(), focused);
        let blk = block(title, border);
        let inner = blk.inner(area);
        f.render_widget(blk, area);
        if inner.height < 3 || inner.width < 10 {
            return;
        }
        let [head, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
        self.body_h = body.height as usize;

        if let Some(detail) = &mut self.detail {
            draw_detail(detail, f, head, body, tick);
        } else {
            self.draw_list(f, head, body, fwds, tick);
        }
        if let Some(ov) = &mut self.overlay {
            draw_overlay(ov, f, area);
        }
    }

    fn draw_list(&mut self, f: &mut Frame, head: Rect, body: Rect, fwds: &Forwards, tick: u64) {
        let active_pf = fwds.active_count();
        let tab_span = |sec: Section, label: String| {
            if self.section == sec {
                Span::styled(format!(" {label} "), bold(c_bg()).bg(c_accent()))
            } else {
                Span::styled(format!(" {label} "), fg(c_dim()))
            }
        };
        let mut hspans = vec![
            tab_span(Section::Pods, format!("1:Pods({})", self.pods.len())),
            Span::raw(" "),
            tab_span(Section::Services, format!("2:Svc({})", self.services.len())),
            Span::raw(" "),
            tab_span(Section::Forwards, format!("3:Fwd({active_pf})")),
        ];
        if self.loading {
            hspans.push(Span::styled(
                format!("  {} {}", spinner(tick), tr("cargando…", "loading…")),
                fg(c_running()),
            ));
        } else if self.filtering || !self.filter.is_empty() {
            let cur = if self.filtering { "▌" } else { "" };
            hspans.push(Span::styled(
                format!("  /{}{cur}", self.filter),
                bold(c_attention()),
            ));
        }
        f.render_widget(Paragraph::new(Line::from(hspans)), head);

        let w = body.width as usize;
        let h = body.height as usize;
        if let Some(e) = &self.err {
            f.render_widget(
                Paragraph::new(Line::styled(trunc(e, w), fg(c_error()))),
                body,
            );
            return;
        }
        if h < 2 {
            return;
        }
        let rows_h = h - 1;
        let len = self.list_len(fwds);
        self.sel = self.sel.min(len.saturating_sub(1));
        if self.sel < self.list_top {
            self.list_top = self.sel;
        } else if rows_h > 0 && self.sel >= self.list_top + rows_h {
            self.list_top = self.sel + 1 - rows_h;
        }

        let mut lines: Vec<Line<'static>> = Vec::with_capacity(h);
        match self.section {
            Section::Pods => {
                let show_ns = self.namespace == Ns::All;
                let name_w = w.saturating_sub(if show_ns { 44 } else { 30 }).max(12);
                let col_head = if show_ns {
                    format!(
                        "{:<13} {:<name_w$} {:<14} {:>5} {:>4} {:>5}",
                        "NS", "POD", "STATUS", "RDY", "RST", "AGE"
                    )
                } else {
                    format!(
                        "{:<name_w$} {:<14} {:>5} {:>4} {:>5}",
                        "POD", "STATUS", "RDY", "RST", "AGE"
                    )
                };
                lines.push(Line::styled(trunc(&col_head, w), fg(c_dim())));
                let vis = self.filtered_pods();
                if vis.is_empty() && !self.loading {
                    lines.push(Line::styled(tr("  (sin pods)", "  (no pods)"), fg(c_dim())));
                }
                for (row_i, &idx) in vis.iter().enumerate().skip(self.list_top).take(rows_h) {
                    let p = &self.pods[idx];
                    let text = if show_ns {
                        format!(
                            "{:<13} {:<name_w$} {:<14} {:>5} {:>4} {:>5}",
                            trunc(&p.namespace, 13),
                            trunc(&p.name, name_w),
                            trunc(&p.status, 14),
                            p.ready,
                            p.restarts,
                            p.age
                        )
                    } else {
                        format!(
                            "{:<name_w$} {:<14} {:>5} {:>4} {:>5}",
                            trunc(&p.name, name_w),
                            trunc(&p.status, 14),
                            p.ready,
                            p.restarts,
                            p.age
                        )
                    };
                    let mut st = fg(pod_status_color(&p.status));
                    if row_i == self.sel {
                        st = st.bg(c_surface()).add_modifier(Modifier::BOLD);
                    }
                    lines.push(Line::styled(trunc(&text, w), st));
                }
            }
            Section::Services => {
                let show_ns = self.namespace == Ns::All;
                let name_w = w.saturating_sub(if show_ns { 48 } else { 34 }).max(12);
                let col_head = if show_ns {
                    format!(
                        "{:<13} {:<name_w$} {:<12} {:<15} {}",
                        "NS", "SERVICE", "TYPE", "CLUSTER-IP", "PORTS"
                    )
                } else {
                    format!(
                        "{:<name_w$} {:<12} {:<15} {}",
                        "SERVICE", "TYPE", "CLUSTER-IP", "PORTS"
                    )
                };
                lines.push(Line::styled(trunc(&col_head, w), fg(c_dim())));
                let vis = self.filtered_services();
                if vis.is_empty() && !self.loading {
                    lines.push(Line::styled(
                        tr("  (sin services)", "  (no services)"),
                        fg(c_dim()),
                    ));
                }
                for (row_i, &idx) in vis.iter().enumerate().skip(self.list_top).take(rows_h) {
                    let s = &self.services[idx];
                    let text = if show_ns {
                        format!(
                            "{:<13} {:<name_w$} {:<12} {:<15} {}",
                            trunc(&s.namespace, 13),
                            trunc(&s.name, name_w),
                            trunc(&s.kind, 12),
                            trunc(&s.cluster_ip, 15),
                            s.ports_summary
                        )
                    } else {
                        format!(
                            "{:<name_w$} {:<12} {:<15} {}",
                            trunc(&s.name, name_w),
                            trunc(&s.kind, 12),
                            trunc(&s.cluster_ip, 15),
                            s.ports_summary
                        )
                    };
                    let mut st = fg(c_fg());
                    if row_i == self.sel {
                        st = st.bg(c_surface()).add_modifier(Modifier::BOLD);
                    }
                    lines.push(Line::styled(trunc(&text, w), st));
                }
            }
            Section::Forwards => {
                lines.push(Line::styled(
                    trunc("STATE  LOCAL->REMOTE  TARGET (NS @ CTX)", w),
                    fg(c_dim()),
                ));
                if fwds.items.is_empty() {
                    lines.push(Line::styled(
                        tr(
                            "  (sin port-forwards; pulsa f en un Pod o Service)",
                            "  (no port-forwards; press f on a Pod or Service)",
                        ),
                        fg(c_dim()),
                    ));
                }
                for (row_i, fwd) in fwds
                    .items
                    .iter()
                    .enumerate()
                    .skip(self.list_top)
                    .take(rows_h)
                {
                    let (badge, col, extra) = match &fwd.state {
                        FwdState::Running => ("● RUN ", c_ok(), String::new()),
                        FwdState::Stopped => ("○ STOP", c_dim(), String::new()),
                        FwdState::Failed(e) => ("✖ ERR ", c_error(), format!(" · {e}")),
                    };
                    let text = format!(
                        "{badge} {:>5}->{:<5}  {} ({} @ {}){extra}",
                        fwd.local, fwd.remote, fwd.target, fwd.namespace, fwd.context
                    );
                    let mut st = fg(col);
                    if row_i == self.sel {
                        st = st.bg(c_surface()).add_modifier(Modifier::BOLD);
                    }
                    lines.push(Line::styled(trunc(&text, w), st));
                }
            }
        }
        f.render_widget(Paragraph::new(lines), body);
    }
}

fn draw_detail(detail: &mut Detail, f: &mut Frame, head: Rect, body: Rect, tick: u64) {
    let w = body.width as usize;
    let h = body.height as usize;
    match detail {
        Detail::Logs(l) => {
            let max = l.lines.len().saturating_sub(h);
            if l.follow {
                l.scroll = max;
            } else {
                l.scroll = l.scroll.min(max);
            }
            let c_name = l.containers.get(l.container_idx).map_or("", String::as_str);
            let mut spans = vec![
                Span::styled("‹ ", bold(c_accent())),
                Span::styled(format!("logs {}", l.pod), bold(c_fg())),
            ];
            if !c_name.is_empty() {
                spans.push(Span::styled(format!(" [{c_name}]"), fg(c_accent())));
            }
            if l.previous {
                spans.push(Span::styled(" --previous", bold(c_attention())));
            }
            if l.follow {
                spans.push(Span::styled(
                    format!("  {} follow", spinner(tick)),
                    fg(c_ok()),
                ));
            } else {
                spans.push(Span::styled(
                    format!("  {}/{}", l.scroll + 1, l.lines.len()),
                    fg(c_dim()),
                ));
            }
            f.render_widget(Paragraph::new(Line::from(spans)), head);
            let lines: Vec<Line<'static>> = if l.lines.is_empty() {
                vec![Line::styled(
                    tr("  (esperando logs…)", "  (waiting for logs…)"),
                    fg(c_dim()),
                )]
            } else {
                l.lines
                    .iter()
                    .skip(l.scroll)
                    .take(h)
                    .map(|line| {
                        let st = if line.starts_with("[stderr]") {
                            fg(c_error())
                        } else {
                            fg(c_fg())
                        };
                        Line::styled(trunc(line, w), st)
                    })
                    .collect()
            };
            f.render_widget(Paragraph::new(lines), body);
        }
        Detail::Describe {
            title,
            lines,
            scroll,
        } => {
            let max = lines.len().saturating_sub(h);
            *scroll = (*scroll).min(max);
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("‹ ", bold(c_accent())),
                    Span::styled(format!("describe {title}"), bold(c_fg())),
                    Span::styled(format!("  {}/{}", *scroll + 1, lines.len()), fg(c_dim())),
                ])),
                head,
            );
            let shown: Vec<Line<'static>> = lines
                .iter()
                .skip(*scroll)
                .take(h)
                .map(|l| Line::styled(trunc(l, w), fg(c_fg())))
                .collect();
            f.render_widget(Paragraph::new(shown), body);
        }
    }
}

/// Keeps both ends of long names (e.g. cluster ARNs) so they stay distinguishable.
fn trunc_mid(s: &str, w: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if s.width() <= w || w < 5 {
        return trunc(s, w);
    }
    let tail = (w - 1) / 2;
    let head = w - 1 - tail;
    let h: String = chars.iter().take(head).collect();
    let t: String = chars[chars.len() - tail..].iter().collect();
    format!("{h}…{t}")
}

fn draw_overlay(ov: &mut Overlay, f: &mut Frame, area: Rect) {
    match ov {
        Overlay::Picker {
            kind,
            items,
            query,
            sel,
            top,
        } => {
            let longest = items.iter().map(|i| i.width()).max().unwrap_or(0);
            let want = (longest + 4).max(54).min(area.width as usize);
            let r = centered(area, want as u16, area.height.min(18));
            f.render_widget(Clear, r);
            let title = match kind {
                PickKind::Context => tr(" elegir cluster (context) ", " pick cluster (context) "),
                PickKind::Namespace => tr(" elegir namespace ", " pick namespace "),
            };
            let blk = block(Line::styled(title, bold(c_accent())), c_accent());
            let inner = blk.inner(r);
            f.render_widget(blk, r);
            if inner.height < 2 {
                return;
            }
            let [q_area, list_area] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("/ ", bold(c_accent())),
                    Span::styled(format!("{query}▌"), fg(c_fg())),
                ])),
                q_area,
            );
            let matches = picker_matches(items, query);
            let h = list_area.height as usize;
            *sel = (*sel).min(matches.len().saturating_sub(1));
            if *sel < *top {
                *top = *sel;
            } else if h > 0 && *sel >= *top + h {
                *top = *sel + 1 - h;
            }
            let w = list_area.width as usize;
            let lines: Vec<Line<'static>> = matches
                .iter()
                .enumerate()
                .skip(*top)
                .take(h)
                .map(|(row_i, &idx)| {
                    let name = &items[idx];
                    let label = if *kind == PickKind::Namespace && name == "*" {
                        tr("* (todos los namespaces)", "* (all namespaces)").to_string()
                    } else {
                        name.clone()
                    };
                    let mut st = fg(c_fg());
                    if row_i == *sel {
                        st = st.bg(c_surface()).add_modifier(Modifier::BOLD);
                    }
                    Line::styled(trunc_mid(&label, w), st)
                })
                .collect();
            f.render_widget(Paragraph::new(lines), list_area);
        }
        Overlay::PortForward {
            target,
            namespace,
            ports,
            port_idx,
            local,
            remote,
            focus_remote,
            err,
        } => {
            let r = centered(area, area.width.min(54), 10);
            f.render_widget(Clear, r);
            let blk = block(Line::styled(" port-forward ", bold(c_accent())), c_accent());
            let inner = blk.inner(r);
            f.render_widget(blk, r);
            let w = inner.width as usize;
            let field = |label: &str, val: &str, active: bool| {
                let cur = if active { "▌" } else { "" };
                Line::from(vec![
                    Span::styled(format!(" {label:<12}"), fg(c_dim())),
                    Span::styled(
                        format!(" {val}{cur} "),
                        if active {
                            Style::new()
                                .fg(c_fg())
                                .bg(c_surface())
                                .add_modifier(Modifier::BOLD)
                        } else {
                            fg(c_fg())
                        },
                    ),
                ])
            };
            let detected = if ports.is_empty() {
                tr("ninguno detectado", "none detected").to_string()
            } else {
                let (p, desc) = &ports[*port_idx];
                if ports.len() > 1 {
                    format!("{p} ({desc})  [{}/{} ↑↓]", *port_idx + 1, ports.len())
                } else {
                    format!("{p} ({desc})")
                }
            };
            let mut lines = vec![
                Line::styled(
                    trunc(&format!(" {target}  (ns: {namespace})"), w),
                    bold(c_fg()),
                ),
                Line::styled(
                    trunc(&format!(" {}: {detected}", tr("detectado", "detected")), w),
                    fg(c_dim()),
                ),
                Line::default(),
                field(tr("local", "local"), local, !*focus_remote),
                field(tr("remoto", "remote"), remote, *focus_remote),
                Line::default(),
            ];
            if let Some(e) = err {
                lines.push(Line::styled(trunc(&format!(" {e}"), w), fg(c_error())));
            }
            f.render_widget(Paragraph::new(lines), inner);
        }
    }
}

fn picker_matches(items: &[String], query: &str) -> Vec<usize> {
    if query.is_empty() {
        return (0..items.len()).collect();
    }
    let mut scored: Vec<(i32, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, s)| fuzzy(query, s).map(|sc| (sc, i)))
        .collect();
    scored.sort_by_key(|&(sc, i)| (std::cmp::Reverse(sc), i));
    scored.into_iter().map(|(_, i)| i).collect()
}

fn step_usize(v: usize, delta: isize, max: usize) -> usize {
    if delta < 0 {
        v.saturating_sub(delta.unsigned_abs())
    } else {
        v.saturating_add(delta as usize).min(max)
    }
}

fn parse_port_pair(local: &str, remote: &str) -> Result<(u16, u16), String> {
    let parse = |s: &str, name: &str| -> Result<u16, String> {
        let p: u16 = s
            .trim()
            .parse()
            .map_err(|_| format!("{name}: {}", tr("puerto inválido", "invalid port")))?;
        if p == 0 {
            return Err(format!("{name}: {}", tr("puerto inválido", "invalid port")));
        }
        Ok(p)
    };
    Ok((parse(local, "local")?, parse(remote, "remote")?))
}

fn push_ns_args<'a>(args: &mut Vec<&'a str>, ns: &'a Ns) {
    match ns {
        Ns::Default => {}
        Ns::All => args.push("-A"),
        Ns::Named(s) => {
            args.push("-n");
            args.push(s.as_str());
        }
    }
}

fn run_kubectl(context: Option<&str>, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("kubectl");
    if let Some(ctx) = context
        && !ctx.is_empty()
    {
        cmd.args(["--context", ctx]);
    }
    let out = cmd
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("kubectl: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("kubectl failed ({})", out.status)
        } else {
            err
        })
    }
}

fn parse_lines(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_namespaces(out: &str) -> Vec<String> {
    out.split_whitespace().map(str::to_string).collect()
}

pub(super) fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn parse_pods(json: &str) -> Result<Vec<Pod>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("kubectl json: {e}"))?;
    let now = now_unix_secs();
    let Some(items) = v["items"].as_array() else {
        return Ok(vec![]);
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let meta = &item["metadata"];
        let name = meta["name"].as_str().unwrap_or("").to_string();
        let namespace = meta["namespace"].as_str().unwrap_or("default").to_string();
        let age = meta["creationTimestamp"]
            .as_str()
            .map(|ts| format_age(ts, now))
            .unwrap_or_default();

        let mut containers = vec![];
        let mut ports = vec![];
        if let Some(cs) = item["spec"]["containers"].as_array() {
            for c in cs {
                let cname = c["name"].as_str().unwrap_or("").to_string();
                if let Some(ps) = c["ports"].as_array() {
                    for p in ps {
                        if let Some(num) = p["containerPort"]
                            .as_u64()
                            .and_then(|n| u16::try_from(n).ok())
                        {
                            let label = p["name"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .unwrap_or(&cname)
                                .to_string();
                            ports.push((num, label));
                        }
                    }
                }
                if !cname.is_empty() {
                    containers.push(cname);
                }
            }
        }

        let statuses = item["status"]["containerStatuses"].as_array();
        let total = containers.len().max(statuses.map_or(0, Vec::len));
        let mut ready_n = 0usize;
        let mut restarts = 0u64;
        let mut reason: Option<String> = None;
        if let Some(cs) = statuses {
            for cs_item in cs {
                if cs_item["ready"].as_bool().unwrap_or(false) {
                    ready_n += 1;
                }
                restarts = restarts.saturating_add(cs_item["restartCount"].as_u64().unwrap_or(0));
                if reason.is_none() {
                    if let Some(r) = cs_item["state"]["waiting"]["reason"].as_str() {
                        reason = Some(r.to_string());
                    } else if let Some(r) = cs_item["state"]["terminated"]["reason"].as_str()
                        && cs_item["state"]["terminated"]["exitCode"].as_i64() != Some(0)
                    {
                        reason = Some(r.to_string());
                    }
                }
            }
        }
        let status = if meta["deletionTimestamp"].is_string() {
            "Terminating".to_string()
        } else if let Some(r) = reason {
            r
        } else {
            item["status"]["phase"]
                .as_str()
                .unwrap_or("Unknown")
                .to_string()
        };

        out.push(Pod {
            name,
            namespace,
            status,
            ready: format!("{ready_n}/{total}"),
            restarts,
            age,
            containers,
            ports,
        });
    }
    Ok(out)
}

fn parse_services(json: &str) -> Result<Vec<Service>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("kubectl json: {e}"))?;
    let Some(items) = v["items"].as_array() else {
        return Ok(vec![]);
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let meta = &item["metadata"];
        let spec = &item["spec"];
        let name = meta["name"].as_str().unwrap_or("").to_string();
        let namespace = meta["namespace"].as_str().unwrap_or("default").to_string();
        let kind = spec["type"].as_str().unwrap_or("ClusterIP").to_string();
        let cluster_ip = spec["clusterIP"].as_str().unwrap_or("-").to_string();
        let mut ports = vec![];
        let mut parts = vec![];
        if let Some(ps) = spec["ports"].as_array() {
            for p in ps {
                if let Some(num) = p["port"].as_u64().and_then(|n| u16::try_from(n).ok()) {
                    let proto = p["protocol"].as_str().unwrap_or("TCP");
                    let pname = p["name"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(proto);
                    ports.push((num, pname.to_string()));
                    if let Some(np) = p["nodePort"].as_u64() {
                        parts.push(format!("{num}:{np}/{proto}"));
                    } else {
                        parts.push(format!("{num}/{proto}"));
                    }
                }
            }
        }
        out.push(Service {
            name,
            namespace,
            kind,
            cluster_ip,
            ports_summary: if parts.is_empty() {
                "-".into()
            } else {
                parts.join(",")
            },
            ports,
        });
    }
    Ok(out)
}

fn pod_status_color(status: &str) -> Color {
    match status {
        "Running" | "Succeeded" | "Completed" => c_ok(),
        "Pending" | "ContainerCreating" | "PodInitializing" | "Terminating" => c_attention(),
        _ => c_error(),
    }
}

fn context_border_color(ctx: Option<&str>, focused: bool) -> Color {
    if let Some(c) = ctx {
        let low = c.to_ascii_lowercase();
        if low.contains("prod") || low.contains("prd") {
            return c_error();
        }
        if low.contains("test")
            || low.contains("stg")
            || low.contains("stag")
            || low.contains("pre")
            || low.contains("qa")
        {
            return c_attention();
        }
        if low.contains("dev")
            || low.contains("local")
            || low.contains("minikube")
            || low.contains("kind")
            || low.contains("docker-desktop")
        {
            return c_ok();
        }
    }
    if focused { c_accent() } else { c_border() }
}

/// Formats an RFC3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) as compact k8s age (`5m`, `3h`, `12d`).
pub(super) fn format_age(ts: &str, now_secs: i64) -> String {
    let Some(created) = parse_rfc3339_utc(ts) else {
        return String::new();
    };
    let secs = (now_secs - created).max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

pub(super) fn parse_rfc3339_utc(ts: &str) -> Option<i64> {
    let b = ts.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let y: i64 = ts[0..4].parse().ok()?;
    let m: i64 = ts[5..7].parse().ok()?;
    let d: i64 = ts[8..10].parse().ok()?;
    let hh: i64 = ts[11..13].parse().ok()?;
    let mm: i64 = ts[14..16].parse().ok()?;
    let ss: i64 = ts[17..19].parse().ok()?;
    // Howard Hinnant's civil-from-days inverse for UTC epoch seconds.
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pods_status_ports_and_restarts() {
        let json = r#"{
          "items": [
            {
              "metadata": {"name": "api-0", "namespace": "app", "creationTimestamp": "2026-01-01T00:00:00Z"},
              "spec": {"containers": [
                {"name": "api", "ports": [{"containerPort": 8080, "name": "http"}]},
                {"name": "sidecar", "ports": [{"containerPort": 9090}]}
              ]},
              "status": {
                "phase": "Running",
                "containerStatuses": [
                  {"ready": true, "restartCount": 1, "state": {"running": {}}},
                  {"ready": false, "restartCount": 3, "state": {"waiting": {"reason": "CrashLoopBackOff"}}}
                ]
              }
            }
          ]
        }"#;
        let pods = parse_pods(json).unwrap();
        assert_eq!(pods.len(), 1);
        let p = &pods[0];
        assert_eq!(p.name, "api-0");
        assert_eq!(p.status, "CrashLoopBackOff");
        assert_eq!(p.ready, "1/2");
        assert_eq!(p.restarts, 4);
        assert_eq!(p.containers, vec!["api", "sidecar"]);
        assert_eq!(
            p.ports,
            vec![(8080, "http".to_string()), (9090, "sidecar".to_string())]
        );
    }

    #[test]
    fn parses_services_and_auto_detected_ports() {
        let json = r#"{
          "items": [
            {
              "metadata": {"name": "postgres", "namespace": "db"},
              "spec": {
                "type": "ClusterIP",
                "clusterIP": "10.0.0.5",
                "ports": [{"name": "pg", "port": 5432, "protocol": "TCP"}]
              }
            }
          ]
        }"#;
        let svcs = parse_services(json).unwrap();
        assert_eq!(svcs.len(), 1);
        assert_eq!(svcs[0].ports, vec![(5432, "pg".to_string())]);
        assert_eq!(svcs[0].ports_summary, "5432/TCP");
    }

    #[test]
    fn formats_rfc3339_age_and_context_colors() {
        let base = parse_rfc3339_utc("2026-01-01T00:00:00Z").unwrap();
        assert_eq!(format_age("2026-01-01T00:00:00Z", base + 45), "45s");
        assert_eq!(format_age("2026-01-01T00:00:00Z", base + 300), "5m");
        assert_eq!(format_age("2026-01-01T00:00:00Z", base + 7200), "2h");
        assert_eq!(format_age("2026-01-01T00:00:00Z", base + 259_200), "3d");

        assert_eq!(context_border_color(Some("eu-prod-01"), true), c_error());
        assert_eq!(
            context_border_color(Some("staging-aks"), false),
            c_attention()
        );
        assert_eq!(context_border_color(Some("dev-cluster"), false), c_ok());
    }

    #[test]
    fn validates_port_pairs() {
        assert_eq!(parse_port_pair("8080", "80").unwrap(), (8080, 80));
        assert!(parse_port_pair("0", "80").is_err());
        assert!(parse_port_pair("abc", "80").is_err());
    }
}
