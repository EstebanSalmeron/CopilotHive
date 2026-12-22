//! Right-hand DB console (`D` / `/db`): connections + objects on the left, SQL console and results on the right.
use super::clipboard;
use super::input::Editor;
use super::settings::tr;
use super::theme::*;
use super::widgets::{block, centered, trunc};
use crate::db::{self, Conn, Env, Kind, Obj, Session, Table};
use crate::secrets::{self, Keys};
use anyhow::Context;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Color;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

pub(super) enum Key {
    Handled,
    Blur,
    Close,
    Unhandled,
}

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Nav,
    Console,
    Results,
}

/// Objects, schema text and, if refreshed from the secret command, the `(user, password)` to keep.
type Ready = (Vec<Obj>, String, Option<(String, String)>);

enum Reply {
    Ready(Result<Ready, String>),
    Query(Result<Table, String>),
}

struct Field {
    label: &'static str,
    value: String,
    secret: bool,
}

struct Form {
    projects: Vec<String>,
    /// Project name -> `db-name` from the config, used to prefill `db_name`.
    db_names: HashMap<String, String>,
    proj: usize,
    env: usize,
    kind: usize,
    fields: Vec<Field>,
    idx: usize,
    /// Connection being edited; `None` when adding a new one.
    editing: Option<Conn>,
}

const F_PROJ: usize = 0;
const F_ENV: usize = 1;
const F_NAME: usize = 3;
const F_DB: usize = 4;
const F_USER: usize = 5;
const F_PW: usize = 6;
const F_PORT: usize = 7;
const F_FWD: usize = 8;
const CHOICE_FIELDS: usize = 3;

impl Form {
    fn new(projects: &[String], db_names: &HashMap<String, String>) -> Form {
        let f = |label, value: &str, secret| Field {
            label,
            value: value.into(),
            secret,
        };
        let mut form = Form {
            projects: projects.to_vec(),
            db_names: db_names.clone(),
            proj: 0,
            env: 0,
            kind: 0,
            fields: vec![
                f("project", "", false),
                f("environment", "", false),
                f("engine", "", false),
                f("name", "", false),
                f("db_name", "", false),
                f("db_user", "", false),
                f("db_password", "", true),
                f("port", "5433", false),
                f("forward cmd", "", false),
            ],
            idx: 0,
            editing: None,
        };
        form.fields[F_DB].value = form.default_db(0).into();
        form.fields[F_USER].value = db::DEFAULT_DB_USER.into();
        form
    }

    /// The project's `db-name`, or the project name itself (databases usually match the repo name).
    fn default_db(&self, proj: usize) -> &str {
        self.projects.get(proj).map_or("", |p| {
            self.db_names.get(p).map_or(p.as_str(), String::as_str)
        })
    }

    /// Switches project, replacing `db_name` only while it is empty or still the old default.
    fn cycle_project(&mut self, next: usize) {
        let old = self.default_db(self.proj).to_string();
        let cur = self.fields[F_DB].value.trim();
        if cur.is_empty() || cur == old {
            self.fields[F_DB].value = self.default_db(next).into();
        }
        self.proj = next;
    }

    fn edit(projects: &[String], db_names: &HashMap<String, String>, c: &Conn) -> Form {
        let mut f = Form::new(projects, db_names);
        f.proj = projects.iter().position(|p| *p == c.project).unwrap_or(0);
        f.env = Env::ALL.iter().position(|e| *e == c.env).unwrap_or(0);
        f.kind = Kind::ALL.iter().position(|k| *k == c.kind).unwrap_or(0);
        f.fields[F_NAME].value = c.name.clone();
        f.fields[F_DB].value = c.db_name.clone();
        f.fields[F_USER].value = c.db_user.clone();
        f.fields[F_PORT].value = c.port.to_string();
        f.fields[F_FWD].value = c.forward.clone();
        f.idx = F_NAME;
        f.editing = Some(c.clone());
        f
    }

    fn value(&self, i: usize) -> &str {
        self.fields[i].value.trim()
    }

    fn build(&self) -> Result<(Conn, String), String> {
        let port: u16 = self
            .value(F_PORT)
            .parse()
            .map_err(|_| "port must be a number")?;
        if self.value(F_DB).is_empty()
            || self.value(F_USER).is_empty()
            || (self.editing.is_none() && self.fields[F_PW].value.is_empty())
        {
            return Err("db_name, db_user and db_password are required".into());
        }
        let name = if self.value(F_NAME).is_empty() {
            self.value(F_DB)
        } else {
            self.value(F_NAME)
        };
        let conn = Conn {
            project: self.projects[self.proj].clone(),
            name: name.into(),
            env: Env::ALL[self.env],
            kind: Kind::ALL[self.kind],
            db_name: self.value(F_DB).into(),
            db_user: self.value(F_USER).into(),
            port,
            forward: self.value(F_FWD).into(),
        };
        Ok((conn, self.fields[F_PW].value.clone()))
    }
}

pub(super) struct Panel {
    projects: Vec<String>,
    db_names: HashMap<String, String>,
    keys: HashMap<String, Keys>,
    conns: Vec<Conn>,
    sel: usize,
    obj_sel: usize,
    /// Fuzzy filter over the tables/views list; `filtering` = the box has the keyboard.
    filter: String,
    filtering: bool,
    session: Option<Session>,
    pending: Option<Session>,
    rx: Option<Receiver<Reply>>,
    focus: Focus,
    editor: Editor,
    result: Option<Table>,
    row_top: usize,
    col_off: usize,
    form: Option<Form>,
    confirm_sql: Option<String>,
    del_armed: bool,
    msg: Option<(bool, String)>,
    running: db::Running,
    cancelled: bool,
    /// Console text width/height from the last draw (for cursor row moves).
    console_dim: std::cell::Cell<(usize, usize)>,
    /// Question waiting for the connection (`/db <question>`).
    ask: Option<String>,
    ask_ready: Option<(String, String)>,
    /// `/db @` popup: pending question and highlighted connection.
    chooser: Option<(Option<String>, usize)>,
    tick: u64,
    copied: Option<std::time::Instant>,
}

fn env_color(e: Env) -> Color {
    match e {
        Env::Dev => c_ok(),
        Env::Test => c_attention(),
        Env::Prod => c_error(),
    }
}

fn prompt_for(c: &Conn, question: &str, schema: &str) -> (String, String) {
    let engine = match c.kind {
        Kind::Postgres => "PostgreSQL",
        Kind::Mysql => "MySQL",
    };
    let full = format!(
        "Database request ({engine}, {} environment). Tables and columns:\n{schema}\n\
         Write ONE read-only SQL query for the request below. Reply with only a single ```sql fenced block, no tools, no explanation.\n\
         Request: {question}",
        c.env.label()
    );
    (format!("/db {question}"), full)
}

fn pad(s: &str, w: usize) -> String {
    let t = trunc(s, w);
    let fill = w.saturating_sub(t.width());
    format!("{t}{}", " ".repeat(fill))
}

impl Panel {
    /// `projects`: the tab's project, or every member project of a group session.
    pub(super) fn open(
        projects: Vec<String>,
        db_names: HashMap<String, String>,
        keys: HashMap<String, Keys>,
    ) -> Panel {
        let (conns, msg) = match db::load(&projects) {
            Ok(c) => (c, None),
            Err(e) => (vec![], Some((true, format!("{e:#}")))),
        };
        Panel {
            form: conns.is_empty().then(|| Form::new(&projects, &db_names)),
            projects,
            db_names,
            keys,
            conns,
            sel: 0,
            obj_sel: 0,
            filter: String::new(),
            filtering: false,
            session: None,
            pending: None,
            rx: None,
            focus: Focus::Nav,
            editor: Editor::default(),
            result: None,
            row_top: 0,
            col_off: 0,
            confirm_sql: None,
            del_armed: false,
            msg,
            running: db::Running::default(),
            cancelled: false,
            console_dim: std::cell::Cell::new((40, 4)),
            ask: None,
            ask_ready: None,
            chooser: None,
            tick: 0,
            copied: None,
        }
    }

    /// Copies the error (or status) message, or the result table as TSV when there is no error.
    fn copy(&mut self) {
        let text = match (&self.msg, &self.result) {
            (Some((true, m)), _) => m.clone(),
            (_, Some(t)) => std::iter::once(&t.cols)
                .chain(&t.rows)
                .map(|r| r.join("\t"))
                .collect::<Vec<_>>()
                .join("\n"),
            (Some((_, m)), None) => m.clone(),
            _ => return,
        };
        match clipboard::write_text(&text) {
            Ok(()) => self.copied = Some(std::time::Instant::now()),
            Err(e) => self.note(true, format!("{e:#}")),
        }
    }

    /// `/db [@conn] [question]`: connects (`None` = the only dev connection, else a picker;
    /// `Some("")` = picker)
    /// and, with a question, queues it for the agent once the connection is ready.
    pub(super) fn ask(
        &mut self,
        spec: Option<&str>,
        question: Option<String>,
    ) -> Result<(), String> {
        if self.form.is_some() {
            return Err(tr("termina el formulario primero", "finish the form first").into());
        }
        let i = match spec {
            Some("") => {
                if self.conns.is_empty() {
                    return Err(tr(
                        "no hay conexiones configuradas",
                        "no connections configured",
                    )
                    .into());
                }
                self.chooser = Some((question, self.sel.min(self.conns.len() - 1)));
                return Ok(());
            }
            Some(spec) => self.resolve(spec)?,
            None => {
                let devs: Vec<usize> = (0..self.conns.len())
                    .filter(|&i| self.conns[i].env == Env::Dev)
                    .collect();
                if devs.len() == 1 {
                    devs[0]
                } else {
                    return self.ask(Some(""), question);
                }
            }
        };
        self.connect_to(i, question)
    }

    /// Finds a connection by `name`, `name:env` or `name/env`; without an env prefers dev.
    fn resolve(&self, spec: &str) -> Result<usize, String> {
        // A bare environment (`@test`) picks that env's connection unless a connection has that name.
        if let Some(e) = Env::ALL
            .iter()
            .find(|x| x.label().eq_ignore_ascii_case(spec))
            && !self.conns.iter().any(|c| c.name.eq_ignore_ascii_case(spec))
            && let Some(i) = self.conns.iter().position(|c| c.env == *e)
        {
            return Ok(i);
        }
        let (name, env) = match spec.rsplit_once([':', '/']) {
            Some((n, e)) => match Env::ALL.iter().find(|x| x.label().eq_ignore_ascii_case(e)) {
                Some(x) => (n, Some(*x)),
                None => (spec, None),
            },
            None => (spec, None),
        };
        let exact: Vec<usize> = (0..self.conns.len())
            .filter(|&i| self.conns[i].name.eq_ignore_ascii_case(name))
            .collect();
        let cands = if exact.is_empty() {
            let mut f: Vec<(i32, usize)> = (0..self.conns.len())
                .filter_map(|i| super::multi::fuzzy(name, &self.conns[i].name).map(|s| (s, i)))
                .collect();
            f.sort_by_key(|&(s, i)| (std::cmp::Reverse(s), i));
            let best = f.first().map(|x| self.conns[x.1].name.clone());
            f.into_iter()
                .filter(|&(_, i)| Some(&self.conns[i].name) == best.as_ref())
                .map(|x| x.1)
                .collect()
        } else {
            exact
        };
        let pick = match env {
            Some(e) => cands.iter().find(|&&i| self.conns[i].env == e),
            None => cands
                .iter()
                .find(|&&i| self.conns[i].env == Env::Dev)
                .or(cands.first()),
        };
        pick.copied().ok_or_else(|| {
            format!(
                "{} “{spec}”",
                tr("no hay ninguna conexión llamada", "no connection named")
            )
        })
    }

    fn connect_to(&mut self, i: usize, question: Option<String>) -> Result<(), String> {
        self.focus = Focus::Nav;
        self.ask = question;
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.conn == self.conns[i])
        {
            if self.ask.is_none() {
                return Ok(());
            }
            self.refresh();
        } else {
            self.sel = i;
            self.connect();
        }
        if self.rx.is_none() {
            self.ask = None;
            return Err(self.msg.as_ref().map_or_else(String::new, |m| m.1.clone()));
        }
        Ok(())
    }

    fn chooser_key(&mut self, code: KeyCode) {
        let Some((_, sel)) = &mut self.chooser else {
            return;
        };
        let last = self.conns.len().saturating_sub(1);
        match code {
            KeyCode::Down | KeyCode::Char('j') => *sel = (*sel + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') => *sel = sel.saturating_sub(1),
            KeyCode::Esc | KeyCode::Char('q') => self.chooser = None,
            KeyCode::Enter => {
                if let Some((q, i)) = self.chooser.take()
                    && let Err(e) = self.connect_to(i, q)
                {
                    self.note(true, e);
                }
            }
            _ => {}
        }
    }

    fn draw_chooser(&self, f: &mut Frame, area: Rect) {
        let Some((q, sel)) = &self.chooser else {
            return;
        };
        let h = (self.conns.len() as u16 + 4).min(area.height);
        let r = centered(area, area.width.min(56), h);
        f.render_widget(Clear, r);
        let b = block(tr(" Elegir conexión ", " Choose connection "), c_accent());
        let inner = b.inner(r);
        f.render_widget(b, r);
        let mut lines: Vec<Line> = self
            .conns
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut st = fg(env_color(c.env));
                if i == *sel {
                    st = st
                        .bg(c_surface())
                        .add_modifier(ratatui::style::Modifier::BOLD);
                }
                let owner = if self.projects.len() > 1 {
                    format!(" · {}", c.project)
                } else {
                    String::new()
                };
                Line::styled(
                    trunc(
                        &format!("● {} [{}]{owner}", c.name, c.env.label()),
                        inner.width as usize,
                    ),
                    st,
                )
            })
            .collect();
        lines.push(Line::styled(
            trunc(
                if q.is_some() {
                    tr(
                        "Enter: conectar y preguntar · Esc",
                        "Enter: connect and ask · Esc",
                    )
                } else {
                    tr("Enter: conectar · Esc", "Enter: connect · Esc")
                },
                inner.width as usize,
            ),
            fg(c_dim()),
        ));
        let top = (*sel + 2).saturating_sub(inner.height as usize);
        f.render_widget(Paragraph::new(lines).scroll((top as u16, 0)), inner);
    }

    /// Advances background work and returns the (shown, full) prompt once the connection is ready.
    pub(super) fn tick(&mut self) -> Option<(String, String)> {
        self.poll();
        self.ask_ready.take()
    }

    /// Puts the agent's SQL in the console; runs it when it only reads.
    pub(super) fn suggest(&mut self, sql: &str) {
        self.editor = Editor::default();
        self.editor.insert_str(sql);
        self.focus = Focus::Console;
        if db::is_read_only(sql) {
            self.run(sql.to_string());
        } else {
            self.note(
                true,
                tr(
                    "la consulta modifica datos: revísala y pulsa Enter",
                    "query writes data: review it and press Enter",
                ),
            );
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.rx.is_some()
    }

    fn active(&self) -> Option<&Conn> {
        self.session
            .as_ref()
            .or(self.pending.as_ref())
            .map(|s| &s.conn)
    }

    pub(super) fn note_error(&mut self, m: &str) {
        self.note(true, m);
    }

    fn note(&mut self, err: bool, m: impl Into<String>) {
        self.msg = Some((err, m.into()));
    }

    fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        let Ok(reply) = rx.try_recv() else { return };
        self.rx = None;
        let cancelled = std::mem::take(&mut self.cancelled);
        match reply {
            Reply::Ready(Ok((objs, schema, creds))) => {
                if let Some(mut s) = self.pending.take() {
                    if let Some((user, password)) = creds {
                        s.conn.db_user = user;
                        s.password = password;
                    }
                    s.objs = objs;
                    if let Some(q) = self.ask.take() {
                        self.ask_ready = Some(prompt_for(&s.conn, &q, &schema));
                    }
                    self.note(false, format!("connected · {} objects", s.objs.len()));
                    self.session = Some(s);
                    self.obj_sel = 0;
                    self.focus = Focus::Console;
                }
            }
            Reply::Ready(Err(e)) => {
                self.pending = None;
                self.ask = None;
                self.note(true, e);
            }
            Reply::Query(Err(_)) if cancelled => {
                self.note(false, tr("cancelado", "cancelled"));
            }
            Reply::Query(Ok(t)) => {
                let n = t.rows.len();
                self.note(
                    false,
                    format!(
                        "{n} row{}{}",
                        if n == 1 { "" } else { "s" },
                        if t.truncated { " (truncated)" } else { "" }
                    ),
                );
                self.result = Some(t);
                self.row_top = 0;
                self.col_off = 0;
            }
            Reply::Query(Err(e)) => {
                self.result = None;
                self.note(true, e);
            }
        }
    }

    fn connect(&mut self) {
        let Some(conn) = self.conns.get(self.sel).cloned() else {
            return;
        };
        if self.rx.is_some() {
            return;
        }
        self.session = None;
        let keys = self.keys.get(&conn.project).map(|k| k.for_env(conn.env));
        let password = if keys.is_some() {
            String::new()
        } else {
            match db::keychain_get(&conn.account()) {
                Ok(p) => p,
                Err(e) => return self.note(true, format!("{e:#}")),
            }
        };
        let tunnel = if conn.forward.is_empty() {
            None
        } else if db::port_open(conn.port) {
            return self.note(
                true,
                format!(
                    "port {} is already in use (another tunnel?). Stop it so the right {} tunnel can start.",
                    conn.port,
                    conn.env.label()
                ),
            );
        } else {
            match db::Tunnel::start(&conn.forward) {
                Ok(t) => Some(t),
                Err(e) => return self.note(true, format!("{e:#}")),
            }
        };
        let want_schema = self.ask.is_some();
        let (tx, rx) = channel();
        let (mut c, mut pw, tn) = (conn.clone(), password.clone(), tunnel.clone());
        std::thread::spawn(move || {
            let res = (|| {
                let mut creds = None;
                if let Some(k) = &keys {
                    let (user, password) = k.credentials(&c)?;
                    c.db_user = user;
                    pw = password;
                    creds = Some((c.db_user.clone(), pw.clone()));
                }
                match &tn {
                    Some(t) => t.wait_ready(c.port, Duration::from_secs(45))?,
                    None if !db::port_open(c.port) => {
                        anyhow::bail!(
                            "nothing listens on port {} (no forward command set)",
                            c.port
                        )
                    }
                    None => {}
                }
                let objs = match db::list_objects(&c, &pw) {
                    Err(e) if keys.is_some() && secrets::is_auth_error(&format!("{e:#}")) => {
                        // The stored credentials were rotated: refresh them once.
                        let k = keys.as_ref().context("no secret settings")?;
                        let (user, password) = k.fetch()?;
                        k.store(&c, &user, &password)?;
                        c.db_user = user;
                        pw = password;
                        creds = Some((c.db_user.clone(), pw.clone()));
                        db::list_objects(&c, &pw)?
                    }
                    other => other?,
                };
                let schema = if want_schema {
                    db::schema_text(&c, &pw).unwrap_or_default()
                } else {
                    String::new()
                };
                Ok((objs, schema, creds))
            })()
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Reply::Ready(res));
        });
        self.rx = Some(rx);
        self.note(false, tr("conectando…", "connecting…"));
        self.pending = Some(Session {
            conn,
            password,
            tunnel,
            objs: vec![],
        });
    }

    /// Ctrl+C: aborts a connect in progress or a running query.
    fn cancel(&mut self) {
        if self.rx.is_none() {
            return;
        }
        if self.pending.is_some() {
            self.disconnect();
            self.note(false, tr("cancelado", "cancelled"));
        } else {
            self.cancelled = true;
            db::cancel(&self.running);
            self.note(false, tr("cancelando…", "cancelling…"));
        }
    }

    fn disconnect(&mut self) {
        self.filter.clear();
        self.filtering = false;
        self.session = None;
        self.pending = None;
        self.rx = None;
        self.result = None;
        self.focus = Focus::Nav;
        self.note(false, tr("desconectado", "disconnected"));
    }

    fn run(&mut self, sql: String) {
        let Some(s) = &self.session else {
            return self.note(
                true,
                tr(
                    "conéctate primero (Enter en la lista)",
                    "connect first (Enter on a connection)",
                ),
            );
        };
        if self.rx.is_some() || sql.trim().is_empty() {
            return;
        }
        let (c, pw) = (s.conn.clone(), s.password.clone());
        let running = self.running.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(Reply::Query(
                db::run(&c, &pw, &sql, &running).map_err(|e| format!("{e:#}")),
            ));
        });
        self.rx = Some(rx);
        self.note(false, tr("ejecutando…", "running…"));
    }

    fn submit_console(&mut self) {
        let sql = self.editor.text.clone();
        let prod = self.active().is_some_and(|c| c.env == Env::Prod);
        if prod && !db::is_read_only(&sql) {
            self.note(
                true,
                "PROD · write statement — press y to run, anything else cancels",
            );
            self.confirm_sql = Some(sql);
        } else {
            self.run(sql);
        }
    }

    /// Indices into the object list that match the filter, best match first.
    fn visible(&self) -> Vec<usize> {
        let Some(s) = &self.session else {
            return vec![];
        };
        if self.filter.trim().is_empty() {
            return (0..s.objs.len()).collect();
        }
        let mut scored: Vec<(i32, usize)> = s
            .objs
            .iter()
            .enumerate()
            .filter_map(|(i, o)| {
                super::multi::fuzzy(&self.filter, &format!("{}.{}", o.schema, o.name))
                    .map(|sc| (sc, i))
            })
            .collect();
        scored.sort_by_key(|&(sc, i)| (std::cmp::Reverse(sc), i));
        scored.into_iter().map(|(_, i)| i).collect()
    }

    fn filter_key(&mut self, code: KeyCode, mods: KeyModifiers) -> Key {
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let len = self.visible().len();
        match code {
            KeyCode::Esc => {
                self.filter.clear();
                self.filtering = false;
                self.obj_sel = 0;
            }
            KeyCode::Enter => {
                self.filtering = false;
                self.open_object();
            }
            KeyCode::Down => self.obj_sel = (self.obj_sel + 1).min(len.saturating_sub(1)),
            KeyCode::Up => self.obj_sel = self.obj_sel.saturating_sub(1),
            KeyCode::Tab => {
                self.filtering = false;
                self.focus = Focus::Console;
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.obj_sel = 0;
            }
            KeyCode::Char('u') if ctrl => {
                self.filter.clear();
                self.obj_sel = 0;
            }
            KeyCode::Char(c) if !ctrl => {
                self.filter.push(c);
                self.obj_sel = 0;
            }
            _ => {}
        }
        Key::Handled
    }

    fn open_object(&mut self) {
        let Some(s) = &self.session else { return };
        let idx = self.visible().get(self.obj_sel).copied();
        if let Some(o) = idx.and_then(|i| s.objs.get(i)) {
            let sql = o.select_all(s.conn.kind);
            self.editor = Editor::default();
            self.editor.insert_str(&sql);
            self.run(sql);
        }
    }

    fn refresh(&mut self) {
        let Some(s) = &self.session else { return };
        if self.rx.is_some() {
            return;
        }
        let (c, pw) = (s.conn.clone(), s.password.clone());
        let want_schema = self.ask.is_some();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let res = db::list_objects(&c, &pw).map(|o| {
                let schema = if want_schema {
                    db::schema_text(&c, &pw).unwrap_or_default()
                } else {
                    String::new()
                };
                (o, schema, None)
            });
            let _ = tx.send(Reply::Ready(res.map_err(|e| format!("{e:#}"))));
        });
        self.rx = Some(rx);
        self.pending = self.session.take();
    }

    pub(super) fn on_key(&mut self, code: KeyCode, mods: KeyModifiers) -> Key {
        if code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
            self.cancel();
            return Key::Handled;
        }
        if self.chooser.is_some() {
            self.chooser_key(code);
            return Key::Handled;
        }
        if self.form.is_some() {
            self.form_key(code);
            return Key::Handled;
        }
        if let Some(sql) = self.confirm_sql.take() {
            if code == KeyCode::Char('y') {
                self.run(sql);
            } else {
                self.note(false, tr("cancelado", "cancelled"));
            }
            return Key::Handled;
        }
        match self.focus {
            Focus::Nav => self.nav_key(code, mods),
            Focus::Console => self.console_key(code, mods),
            Focus::Results => self.results_key(code),
        }
    }

    pub(super) fn on_paste(&mut self, text: &str) -> bool {
        if let Some(f) = &mut self.form {
            if f.idx >= CHOICE_FIELDS {
                let clean: String = text.trim_matches(['\r', '\n']).replace(['\r', '\n'], "");
                f.fields[f.idx].value.push_str(&clean);
            }
            return true;
        }
        if self.focus == Focus::Console && self.confirm_sql.is_none() {
            self.editor
                .insert_str(&text.replace("\r\n", "\n").replace('\r', "\n"));
            return true;
        }
        false
    }

    fn form_key(&mut self, code: KeyCode) {
        let Some(f) = &mut self.form else { return };
        let last = f.fields.len() - 1;
        match code {
            KeyCode::Esc => {
                self.form = None;
            }
            KeyCode::Tab | KeyCode::Down => f.idx = (f.idx + 1) % f.fields.len(),
            KeyCode::BackTab | KeyCode::Up => f.idx = (f.idx + f.fields.len() - 1) % f.fields.len(),
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if f.idx < CHOICE_FIELDS => {
                let (cur, n) = match f.idx {
                    F_PROJ => (f.proj, f.projects.len()),
                    F_ENV => (f.env, Env::ALL.len()),
                    _ => (f.kind, Kind::ALL.len()),
                };
                let next = if code == KeyCode::Left {
                    (cur + n - 1) % n
                } else {
                    (cur + 1) % n
                };
                match f.idx {
                    F_PROJ => f.cycle_project(next),
                    F_ENV => f.env = next,
                    _ => f.kind = next,
                }
            }
            KeyCode::Enter if f.idx < last => f.idx += 1,
            KeyCode::Enter => match f.build() {
                Err(e) => self.note(true, e),
                Ok((conn, pw)) => match match &f.editing {
                    Some(old) => db::update(old, &conn, &pw),
                    None => db::save(&conn, &pw),
                } {
                    Err(e) => self.note(true, format!("{e:#}")),
                    Ok(()) => {
                        self.conns = db::load(&self.projects).unwrap_or_default();
                        self.sel = self.conns.iter().position(|c| *c == conn).unwrap_or(0);
                        self.form = None;
                        self.note(
                            false,
                            tr(
                                "guardada (contraseña en el llavero)",
                                "saved (password in Keychain)",
                            ),
                        );
                    }
                },
            },
            KeyCode::Backspace if f.idx >= CHOICE_FIELDS => {
                f.fields[f.idx].value.pop();
            }
            KeyCode::Char(c) if f.idx >= CHOICE_FIELDS => f.fields[f.idx].value.push(c),
            _ => {}
        }
    }

    fn nav_key(&mut self, code: KeyCode, mods: KeyModifiers) -> Key {
        if self.session.is_some() {
            if self.filtering {
                return self.filter_key(code, mods);
            }
            match code {
                KeyCode::Char('/') => {
                    self.filtering = true;
                    return Key::Handled;
                }
                KeyCode::Esc if !self.filter.is_empty() => {
                    self.filter.clear();
                    self.obj_sel = 0;
                    return Key::Handled;
                }
                _ => {}
            }
        }
        let len = match &self.session {
            Some(_) => self.visible().len(),
            None => self.conns.len(),
        };
        let cur = if self.session.is_some() {
            &mut self.obj_sel
        } else {
            &mut self.sel
        };
        let was_armed = std::mem::take(&mut self.del_armed);
        match code {
            KeyCode::Down | KeyCode::Char('j') => *cur = (*cur + 1).min(len.saturating_sub(1)),
            KeyCode::Up | KeyCode::Char('k') => *cur = cur.saturating_sub(1),
            KeyCode::PageDown => *cur = (*cur + 10).min(len.saturating_sub(1)),
            KeyCode::PageUp => *cur = cur.saturating_sub(10),
            KeyCode::Home => *cur = 0,
            KeyCode::End => *cur = len.saturating_sub(1),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                if self.session.is_some() {
                    self.open_object();
                } else {
                    self.connect();
                }
            }
            KeyCode::Tab => self.focus = Focus::Console,
            KeyCode::BackTab => self.focus = Focus::Results,
            KeyCode::Char('a') => self.form = Some(Form::new(&self.projects, &self.db_names)),
            KeyCode::Char('e') if self.session.is_none() && !self.conns.is_empty() => {
                self.form = Some(Form::edit(
                    &self.projects,
                    &self.db_names,
                    &self.conns[self.sel],
                ));
            }
            KeyCode::Char('x') => self.disconnect(),
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Char('y') => self.copy(),
            KeyCode::Char('d') if self.session.is_none() && !self.conns.is_empty() => {
                if was_armed {
                    let c = self.conns.remove(self.sel);
                    let m = match db::remove(&c) {
                        Ok(()) => (false, format!("deleted {} [{}]", c.name, c.env.label())),
                        Err(e) => (true, format!("{e:#}")),
                    };
                    self.msg = Some(m);
                    self.sel = self.sel.min(self.conns.len().saturating_sub(1));
                } else {
                    self.del_armed = true;
                    self.note(
                        true,
                        tr(
                            "pulsa d otra vez para borrar la conexión",
                            "press d again to delete this connection",
                        ),
                    );
                }
            }
            KeyCode::Esc => return Key::Blur,
            KeyCode::Char('D') | KeyCode::Char('q') => return Key::Close,
            _ => return Key::Unhandled,
        }
        Key::Handled
    }

    fn console_key(&mut self, code: KeyCode, mods: KeyModifiers) -> Key {
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let e = &mut self.editor;
        match code {
            KeyCode::Esc => self.focus = Focus::Nav,
            KeyCode::Tab => self.focus = Focus::Results,
            KeyCode::BackTab => self.focus = Focus::Nav,
            KeyCode::Enter
                if mods.contains(KeyModifiers::ALT) || mods.contains(KeyModifiers::SHIFT) =>
            {
                e.insert('\n')
            }
            KeyCode::Enter => self.submit_console(),
            KeyCode::Char('j') if ctrl => e.insert('\n'),
            KeyCode::Char('y') if ctrl => self.copy(),
            KeyCode::Char('l') if ctrl => {
                e.take();
            }
            KeyCode::Char('u') if ctrl => e.kill_line(),
            KeyCode::Char('w') if ctrl => e.kill_word(),
            KeyCode::Char(c) if !ctrl => e.insert(c),
            KeyCode::Backspace => e.backspace(),
            KeyCode::Delete => e.delete(),
            KeyCode::Left => e.left(),
            KeyCode::Right => e.right(),
            KeyCode::Home => e.home(),
            KeyCode::End => e.end(),
            KeyCode::Up => self.move_console(-1),
            KeyCode::Down => self.move_console(1),
            KeyCode::PageUp => self.move_console(-(self.console_dim.get().1 as isize)),
            KeyCode::PageDown => self.move_console(self.console_dim.get().1 as isize),
            _ => {}
        }
        Key::Handled
    }

    fn results_key(&mut self, code: KeyCode) -> Key {
        match code {
            KeyCode::Down | KeyCode::Char('j') => self.scroll(1),
            KeyCode::Up | KeyCode::Char('k') => self.scroll(-1),
            KeyCode::PageDown => self.scroll(10),
            KeyCode::PageUp => self.scroll(-10),
            KeyCode::Home | KeyCode::Char('g') => self.edge(true),
            KeyCode::End | KeyCode::Char('G') => self.edge(false),
            KeyCode::Right | KeyCode::Char('l') => {
                let last = self
                    .result
                    .as_ref()
                    .map_or(0, |t| t.cols.len().saturating_sub(1));
                self.col_off = (self.col_off + 1).min(last);
            }
            KeyCode::Left | KeyCode::Char('h') => self.col_off = self.col_off.saturating_sub(1),
            KeyCode::Char('y') => self.copy(),
            KeyCode::Tab => self.focus = Focus::Nav,
            KeyCode::BackTab => self.focus = Focus::Console,
            KeyCode::Esc => self.focus = Focus::Console,
            _ => return Key::Unhandled,
        }
        Key::Handled
    }

    fn move_console(&mut self, rows: isize) {
        self.editor.move_rows(self.console_dim.get().0, rows);
    }

    pub(super) fn scroll(&mut self, delta: isize) {
        if self.focus == Focus::Console {
            return self.move_console(delta);
        }
        let n = self.result.as_ref().map_or(0, |t| t.rows.len());
        let top = self.row_top as isize + delta;
        self.row_top = top.clamp(0, n.saturating_sub(1) as isize) as usize;
    }

    pub(super) fn edge(&mut self, top: bool) {
        self.row_top = if top {
            0
        } else {
            self.result
                .as_ref()
                .map_or(0, |t| t.rows.len().saturating_sub(1))
        };
    }

    pub(super) fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if self.form.is_some() {
            return vec![
                ("Tab/↑↓", tr("campo", "field")),
                ("←→", tr("elegir", "choose")),
                ("Enter", tr("siguiente/guardar", "next/save")),
                ("Esc", tr("cancelar", "cancel")),
            ];
        }
        if self.chooser.is_some() {
            return vec![
                ("↑↓", tr("mover", "move")),
                ("Enter", tr("elegir", "choose")),
                ("Esc", tr("cancelar", "cancel")),
            ];
        }
        if self.busy() {
            return vec![("Ctrl+C", tr("cancelar", "cancel"))];
        }
        match self.focus {
            Focus::Nav if self.filtering => vec![
                ("Enter", tr("abrir", "open")),
                ("↑↓", tr("mover", "move")),
                ("Esc", tr("limpiar", "clear")),
            ],
            Focus::Nav if self.session.is_some() => vec![
                ("Enter", tr("abrir", "open")),
                ("/", tr("buscar", "search")),
                ("y", tr("copiar", "copy")),
                ("x", tr("desconectar", "disconnect")),
                ("r", tr("refrescar", "refresh")),
                ("Tab", tr("consola", "console")),
                ("Esc", tr("salir", "leave")),
                ("q", tr("cerrar", "close")),
            ],
            Focus::Nav => vec![
                ("Enter", tr("conectar/abrir", "connect/open")),
                ("a", tr("añadir", "add")),
                ("e", tr("editar", "edit")),
                ("y", tr("copiar", "copy")),
                ("d d", tr("borrar", "delete")),
                ("x", tr("desconectar", "disconnect")),
                ("r", tr("refrescar", "refresh")),
                ("Tab", tr("consola", "console")),
                ("Esc", tr("salir", "leave")),
                ("q", tr("cerrar", "close")),
            ],
            Focus::Console => vec![
                ("Enter", tr("ejecutar", "run")),
                ("Alt+Enter", tr("nueva línea", "newline")),
                ("Ctrl+Y", tr("copiar", "copy")),
                ("Ctrl+L", tr("limpiar", "clear")),
                ("Tab", tr("resultados", "results")),
                ("Esc", tr("lista", "list")),
            ],
            Focus::Results => vec![
                ("↑↓ PgUp/Dn", tr("filas", "rows")),
                ("←→", tr("columnas", "columns")),
                ("y", tr("copiar", "copy")),
                ("Tab", tr("lista", "list")),
                ("Esc", tr("consola", "console")),
            ],
        }
    }

    pub(super) fn draw(&mut self, f: &mut Frame, area: Rect, focused: bool) {
        self.poll();
        self.tick = self.tick.wrapping_add(1);
        let env = self.active().or(self.conns.get(self.sel)).map(|c| c.env);
        let color = env.map_or(c_border(), env_color);
        let mut title = vec![Span::styled(
            format!(" DB · {} ", self.projects.join(" + ")),
            bold(c_fg()),
        )];
        if let Some(c) = self.active().or(self.conns.get(self.sel)) {
            title.push(Span::styled(
                format!("{} [{}] ", c.name, c.env.label().to_uppercase()),
                bold(color),
            ));
        }
        let outer = block(Line::from(title), color);
        let inner = outer.inner(area);
        f.render_widget(outer, area);
        if inner.width < 30 || inner.height < 8 {
            return;
        }
        if self.form.is_some() {
            return self.draw_form(f, inner);
        }
        let nav_w = (inner.width / 3).clamp(18, 34);
        let [nav, right] =
            Layout::horizontal([Constraint::Length(nav_w), Constraint::Min(10)]).areas(inner);
        let [console, results] = Layout::vertical([
            Constraint::Length((inner.height / 3).clamp(4, 9)),
            Constraint::Min(3),
        ])
        .areas(right);
        self.draw_nav(f, nav, focused && self.focus == Focus::Nav);
        self.draw_console(f, console, focused && self.focus == Focus::Console);
        self.draw_results(f, results, focused && self.focus == Focus::Results);
        self.draw_chooser(f, inner);
    }

    fn draw_nav(&self, f: &mut Frame, area: Rect, on: bool) {
        let b = block(
            tr(" Conexiones ", " Connections "),
            if on { c_accent() } else { c_border() },
        );
        let inner = b.inner(area);
        f.render_widget(b, area);
        let w = inner.width as usize;
        let h = inner.height as usize;
        let mut lines = vec![];
        if let Some(s) = &self.session {
            lines.push(Line::styled(
                trunc(&format!("▾ {} [{}]", s.conn.name, s.conn.env.label()), w),
                bold(env_color(s.conn.env)),
            ));
            let show_filter = self.filtering || !self.filter.is_empty();
            if show_filter {
                let cursor = if self.filtering { "▏" } else { "" };
                lines.push(Line::styled(
                    trunc(&format!("/ {}{cursor}", self.filter), w),
                    fg(if self.filtering { c_accent() } else { c_dim() }),
                ));
            }
            let rows = h.saturating_sub(1 + usize::from(show_filter));
            let top = self.obj_sel.saturating_sub(rows.saturating_sub(1));
            let vis = self.visible();
            for (i, o) in vis
                .iter()
                .filter_map(|&k| s.objs.get(k))
                .enumerate()
                .skip(top)
                .take(rows)
            {
                let icon = if o.kind == "table" { "▦" } else { "◇" };
                let label = if s.conn.kind == Kind::Postgres && o.schema != "public" {
                    format!("{}.{}", o.schema, o.name)
                } else {
                    o.name.clone()
                };
                let mut st = fg(if o.kind == "table" {
                    c_fg()
                } else {
                    c_purple()
                });
                if i == self.obj_sel {
                    st = st
                        .bg(c_surface())
                        .add_modifier(ratatui::style::Modifier::BOLD);
                }
                lines.push(Line::styled(trunc(&format!("{icon} {label}"), w), st));
            }
        } else {
            let top = self.sel.saturating_sub(h.saturating_sub(1));
            for (i, c) in self.conns.iter().enumerate().skip(top).take(h) {
                let mut st = fg(env_color(c.env));
                if i == self.sel {
                    st = st
                        .bg(c_surface())
                        .add_modifier(ratatui::style::Modifier::BOLD);
                }
                let owner = if self.projects.len() > 1 {
                    format!(" · {}", c.project)
                } else {
                    String::new()
                };
                lines.push(Line::styled(
                    trunc(&format!("● {} [{}]{owner}", c.name, c.env.label()), w),
                    st,
                ));
            }
            if self.conns.is_empty() {
                lines.push(Line::styled(
                    tr("a: añadir conexión", "a: add connection"),
                    fg(c_dim()),
                ));
            }
        }
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn draw_console(&self, f: &mut Frame, area: Rect, on: bool) {
        let b = block(" SQL ", if on { c_accent() } else { c_border() });
        let inner = b.inner(area);
        f.render_widget(b, area);
        let (lines, (cy, cx)) = self.editor.layout(inner.width.saturating_sub(1) as usize);
        let h = inner.height as usize;
        self.console_dim
            .set((inner.width.saturating_sub(1) as usize, h.max(1)));
        let top = (cy + 1).saturating_sub(h);
        let shown: Vec<Line> = lines
            .iter()
            .skip(top)
            .take(h)
            .map(|l| Line::styled(l.clone(), fg(c_fg())))
            .collect();
        f.render_widget(Paragraph::new(shown), inner);
        if on {
            f.set_cursor_position((inner.x + cx as u16, inner.y + (cy - top) as u16));
        }
    }

    fn draw_results(&self, f: &mut Frame, area: Rect, on: bool) {
        let (err, msg) = self.msg.clone().unwrap_or((false, String::new()));
        let mut t = vec![
            Span::raw(" "),
            Span::styled(tr("Resultados", "Results"), bold(c_fg())),
            Span::raw(" "),
        ];
        if !msg.is_empty() {
            let clean = msg.split_whitespace().collect::<Vec<_>>().join(" ");
            let shown = trunc(&clean, (area.width as usize).saturating_sub(16));
            t.push(Span::styled(
                format!("· {shown} "),
                fg(if err { c_error() } else { c_dim() }),
            ));
        }
        if self
            .copied
            .is_some_and(|c| c.elapsed() < Duration::from_secs(2))
        {
            t.push(Span::styled("✓ copied ", fg(c_ok())));
        }
        let b = block(Line::from(t), if on { c_accent() } else { c_border() });
        let inner = b.inner(area);
        f.render_widget(b, area);
        if self.rx.is_some() {
            f.render_widget(
                Paragraph::new(format!(
                    "{} {}",
                    spinner(self.tick / 2),
                    tr("trabajando…", "working…")
                ))
                .style(fg(c_running())),
                inner,
            );
            return;
        }
        let Some(tab) = &self.result else {
            if err {
                f.render_widget(
                    Paragraph::new(msg)
                        .style(fg(c_error()))
                        .wrap(ratatui::widgets::Wrap { trim: true }),
                    inner,
                );
            }
            return;
        };
        if tab.cols.is_empty() {
            f.render_widget(Paragraph::new("OK").style(fg(c_ok())), inner);
            return;
        }
        let widths: Vec<usize> = (0..tab.cols.len())
            .map(|i| {
                tab.rows
                    .iter()
                    .take(200)
                    .filter_map(|r| r.get(i))
                    .map(|c| c.width())
                    .chain([tab.cols[i].width()])
                    .max()
                    .unwrap_or(1)
                    .clamp(1, 40)
            })
            .collect();
        let first = self.col_off.min(tab.cols.len().saturating_sub(1));
        let w = inner.width as usize;
        let row_line = |cells: &dyn Fn(usize) -> String, st| {
            let mut s = String::new();
            for (i, cw) in widths.iter().enumerate().skip(first) {
                if s.width() + cw > w && i > first {
                    break;
                }
                s.push_str(&pad(&cells(i), *cw));
                s.push_str(" │ ");
            }
            Line::styled(s, st)
        };
        let mut lines = vec![row_line(&|i| tab.cols[i].clone(), bold(c_accent()))];
        lines.push(Line::styled("─".repeat(w), fg(c_border())));
        for r in tab
            .rows
            .iter()
            .skip(self.row_top)
            .take((inner.height as usize).saturating_sub(2))
        {
            lines.push(row_line(
                &|i| {
                    r.get(i)
                        .map_or(String::new(), |c| c.replace(['\n', '\r'], " "))
                },
                fg(c_fg()),
            ));
        }
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn draw_form(&self, f: &mut Frame, area: Rect) {
        let Some(form) = &self.form else { return };
        let mut lines = vec![Line::styled(
            format!(
                "{} · {}",
                if form.editing.is_some() {
                    tr("Editar conexión", "Edit connection")
                } else {
                    tr("Nueva conexión", "New connection")
                },
                self.projects.join(" + ")
            ),
            bold(c_accent()),
        )];
        lines.push(Line::default());
        let mut cursor = None;
        for (i, fl) in form.fields.iter().enumerate() {
            let on = i == form.idx;
            let (val, st) = match i {
                F_PROJ => (format!("‹ {} ›", form.projects[form.proj]), fg(c_fg())),
                F_ENV => (
                    format!("‹ {} ›", Env::ALL[form.env].label()),
                    fg(env_color(Env::ALL[form.env])),
                ),
                2 => (format!("‹ {} ›", Kind::ALL[form.kind].label()), fg(c_fg())),
                F_PW if form.editing.is_some() && fl.value.is_empty() => (
                    tr("(vacío = conservar)", "(empty = keep current)").into(),
                    fg(c_dim()),
                ),
                _ if fl.secret => ("•".repeat(fl.value.chars().count()), fg(c_fg())),
                _ => (fl.value.clone(), fg(c_fg())),
            };
            let label = format!("{} {:<12} ", if on { "▸" } else { " " }, fl.label);
            if on && i >= CHOICE_FIELDS {
                cursor = Some((
                    area.x + (label.width() + val.width()) as u16,
                    area.y + lines.len() as u16,
                ));
            }
            lines.push(Line::from(vec![
                Span::styled(label, if on { bold(c_accent()) } else { fg(c_dim()) }),
                Span::styled(val, st),
            ]));
        }
        lines.push(Line::default());
        lines.push(Line::styled(
            tr(
                "La contraseña se guarda en el llavero de macOS, no en el archivo de config.",
                "The password goes to the macOS Keychain, not to the config file.",
            ),
            fg(c_dim()),
        ));
        if let Some((true, m)) = &self.msg {
            lines.push(Line::styled(trunc(m, area.width as usize), fg(c_error())));
        }
        f.render_widget(Paragraph::new(lines), area);
        if let Some(c) = cursor {
            f.set_cursor_position(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_in(p: &mut Panel, text: &str) {
        for c in text.chars() {
            p.on_key(KeyCode::Char(c), KeyModifiers::NONE);
        }
    }

    #[test]
    fn form_prefills_db_name_and_user_from_project() {
        let names = HashMap::from([("a".to_string(), "styles".to_string())]);
        let mut f = Form::new(&["a".to_string(), "b".to_string()], &names);
        assert_eq!(f.value(F_DB), "styles");
        assert_eq!(f.value(F_USER), "mcp_readonly_user");
        f.cycle_project(1);
        assert_eq!(f.value(F_DB), "b");
        f.cycle_project(0);
        f.fields[F_DB].value = "custom".into();
        f.cycle_project(1);
        assert_eq!(f.value(F_DB), "custom");
    }

    #[test]
    fn form_validates_and_builds_connection() {
        let mut f = Form::new(&["p".to_string()], &HashMap::new());
        f.fields[F_USER].value.clear();
        assert!(f.build().is_err());
        f.fields[F_DB].value = "styles".into();
        f.fields[F_USER].value = "app".into();
        f.fields[F_PW].value = "secret".into();
        f.env = 2;
        f.fields[F_FWD].value = "d1".into();
        let (c, pw) = f.build().unwrap();
        assert_eq!(
            (c.name.as_str(), c.env, c.port, pw.as_str()),
            ("styles", Env::Prod, 5433, "secret")
        );
        f.fields[F_PORT].value = "x".into();
        assert!(f.build().is_err());
    }

    #[test]
    fn edit_form_prefills_and_keeps_password() {
        let old = Conn {
            project: "p".into(),
            name: "n".into(),
            env: Env::Prod,
            kind: Kind::ALL[0],
            db_name: "db".into(),
            db_user: "u".into(),
            port: 6000,
            forward: "d1".into(),
        };
        let f = Form::edit(&["a".to_string(), "p".to_string()], &HashMap::new(), &old);
        let (c, pw) = f.build().unwrap();
        assert_eq!((c, pw.as_str()), (old, ""));
    }

    #[test]
    fn empty_panel_opens_form_and_walks_fields() {
        let mut p = Panel::open(
            vec!["proj-without-connections".into()],
            HashMap::new(),
            HashMap::new(),
        );
        assert!(p.form.is_some());
        p.on_key(KeyCode::Tab, KeyModifiers::NONE);
        p.on_key(KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(p.form.as_ref().map(|f| f.env), Some(1));
        p.on_key(KeyCode::Tab, KeyModifiers::NONE);
        p.on_key(KeyCode::Tab, KeyModifiers::NONE);
        type_in(&mut p, "db1");
        assert_eq!(
            p.form.as_ref().map(|f| f.fields[F_NAME].value.as_str()),
            Some("db1")
        );
        p.on_key(KeyCode::Esc, KeyModifiers::NONE);
        assert!(p.form.is_none());
    }

    #[test]
    fn tab_cycle_is_closed_in_both_directions() {
        let mut p = Panel::open(vec!["x".into()], HashMap::new(), HashMap::new());
        p.form = None;
        p.focus = Focus::Nav;
        assert!(matches!(
            p.on_key(KeyCode::BackTab, KeyModifiers::NONE),
            Key::Handled
        ));
        assert!(matches!(p.focus, Focus::Results));
    }

    #[test]
    fn paste_fills_the_focused_form_field() {
        let mut p = Panel::open(
            vec!["proj-without-connections".into()],
            HashMap::new(),
            HashMap::new(),
        );
        p.on_key(KeyCode::Tab, KeyModifiers::NONE);
        p.on_key(KeyCode::Tab, KeyModifiers::NONE);
        p.on_key(KeyCode::Tab, KeyModifiers::NONE);
        assert!(p.on_paste("my_db\n"));
        assert_eq!(
            p.form.as_ref().map(|f| f.fields[3].value.as_str()),
            Some("my_db")
        );
    }

    #[test]
    fn resolves_connection_by_name_and_env() {
        let mut p = Panel::open(vec!["x".into()], HashMap::new(), HashMap::new());
        p.form = None;
        let c = |n: &str, env| Conn {
            project: "x".into(),
            name: n.into(),
            env,
            kind: Kind::Postgres,
            db_name: "d".into(),
            db_user: "u".into(),
            port: 1,
            forward: String::new(),
        };
        p.conns = vec![
            c("listing", Env::Prod),
            c("listing", Env::Dev),
            c("sales", Env::Test),
        ];
        assert_eq!(p.resolve("listing"), Ok(1));
        assert_eq!(p.resolve("listing:prod"), Ok(0));
        assert_eq!(p.resolve("sal"), Ok(2));
        assert!(p.resolve("nope").is_err());
        assert!(p.ask(Some(""), None).is_ok() && p.chooser.is_some());
        p.on_key(KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(p.chooser.as_ref().map(|c| c.1), Some(1));
        p.on_key(KeyCode::Esc, KeyModifiers::NONE);
        assert!(p.chooser.is_none());
    }

    #[test]
    fn slash_filters_objects_fuzzily() {
        let mut p = Panel::open(vec!["x".into()], HashMap::new(), HashMap::new());
        p.form = None;
        let obj = |n: &str| Obj {
            schema: "public".into(),
            name: n.into(),
            kind: "table".into(),
        };
        p.session = Some(Session {
            conn: Conn {
                project: "x".into(),
                name: "n".into(),
                env: Env::Dev,
                kind: Kind::Postgres,
                db_name: "d".into(),
                db_user: "u".into(),
                port: 1,
                forward: String::new(),
            },
            password: String::new(),
            tunnel: None,
            objs: vec![obj("orders"), obj("brand"), obj("brand_alias")],
        });
        p.on_key(KeyCode::Char('/'), KeyModifiers::NONE);
        type_in(&mut p, "bra");
        assert_eq!(p.visible(), vec![1, 2]);
        p.on_key(KeyCode::Esc, KeyModifiers::NONE);
        assert!(!p.filtering && p.visible().len() == 3);
    }

    #[test]
    fn prod_write_needs_confirmation() {
        let mut p = Panel::open(vec!["x".into()], HashMap::new(), HashMap::new());
        p.form = None;
        p.session = Some(Session {
            conn: Conn {
                project: "x".into(),
                name: "n".into(),
                env: Env::Prod,
                kind: Kind::Postgres,
                db_name: "d".into(),
                db_user: "u".into(),
                port: 1,
                forward: String::new(),
            },
            password: String::new(),
            tunnel: None,
            objs: vec![],
        });
        p.focus = Focus::Console;
        type_in(&mut p, "delete from t");
        p.on_key(KeyCode::Enter, KeyModifiers::NONE);
        assert!(p.confirm_sql.is_some());
        p.on_key(KeyCode::Char('n'), KeyModifiers::NONE);
        assert!(p.confirm_sql.is_none() && p.rx.is_none());
        // Kamikaze mode does not lift the prod guard, for typed or agent-written SQL.
        crate::tui::settings::set_kamikaze(true);
        p.on_key(KeyCode::Enter, KeyModifiers::NONE);
        assert!(p.confirm_sql.is_some() && p.rx.is_none());
        p.on_key(KeyCode::Char('n'), KeyModifiers::NONE);
        p.suggest("delete from t");
        assert!(p.rx.is_none());
        crate::tui::settings::set_kamikaze(false);
    }

    #[test]
    fn ctrl_l_clears_console() {
        let mut p = Panel::open(vec!["x".into()], HashMap::new(), HashMap::new());
        p.form = None;
        p.focus = Focus::Console;
        type_in(&mut p, "select 1");
        p.on_key(KeyCode::Char('j'), KeyModifiers::CONTROL);
        type_in(&mut p, "from t");
        assert!(!p.editor.is_empty());
        p.on_key(KeyCode::Char('l'), KeyModifiers::CONTROL);
        assert!(p.editor.is_empty());
    }
}
