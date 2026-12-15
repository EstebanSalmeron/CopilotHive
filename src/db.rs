//! Database adapter: saved connections, Keychain passwords, port-forward tunnels and a
//! `psql`/`mysql` CLI runner. No UI here; see `tui/dbpanel.rs`.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const KEYCHAIN_SERVICE: &str = "copilot-hive-db";
const MAX_OUTPUT: u64 = 8 << 20;
pub const MAX_ROWS: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Env {
    Dev,
    Test,
    Prod,
}

impl Env {
    pub const ALL: [Env; 3] = [Env::Dev, Env::Test, Env::Prod];

    pub fn label(self) -> &'static str {
        match self {
            Env::Dev => "dev",
            Env::Test => "test",
            Env::Prod => "prod",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Postgres,
    Mysql,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Postgres, Kind::Mysql];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Postgres => "postgres",
            Kind::Mysql => "mysql",
        }
    }
}

/// One database in one environment. The password lives in the macOS Keychain, never here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Conn {
    /// Project (tab) that owns the connection; group sessions aggregate their members' connections.
    pub project: String,
    pub name: String,
    pub env: Env,
    pub kind: Kind,
    pub db_name: String,
    pub db_user: String,
    pub port: u16,
    /// Shell command that opens the tunnel to `localhost:<port>` (e.g. `d1`); empty = already reachable.
    #[serde(default)]
    pub forward: String,
    /// Expected kubectl context once the forward command has run; empty = no check.
    #[serde(default)]
    pub kube_context: String,
}

impl Conn {
    pub fn account(&self) -> String {
        format!("{}/{}/{}", self.project, self.name, self.env.label())
    }
}

fn current_kube_context() -> Result<String> {
    let out = Command::new("kubectl")
        .args(["config", "current-context"])
        .stdin(Stdio::null())
        .output()
        .context("could not run kubectl")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[derive(Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    connections: Vec<Conn>,
}

fn store_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config/copilot-hive/databases.toml"))
}

fn read_store(path: &Path) -> Result<Store> {
    match std::fs::read_to_string(path) {
        Ok(t) => toml::from_str(&t).context("invalid databases.toml"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Store::default()),
        Err(e) => Err(e.into()),
    }
}

fn write_store(path: &Path, s: &Store) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(path, toml::to_string_pretty(s)?)?;
    Ok(())
}

/// Connections of all `projects`, in project order (then name, then dev/test/prod).
pub fn load(projects: &[String]) -> Result<Vec<Conn>> {
    let Some(p) = store_path() else {
        return Ok(vec![]);
    };
    let mut v: Vec<Conn> = read_store(&p)?
        .connections
        .into_iter()
        .filter(|c| projects.contains(&c.project))
        .collect();
    let rank = |c: &Conn| projects.iter().position(|p| *p == c.project);
    v.sort_by(|a, b| (rank(a), &a.name, a.env as u8).cmp(&(rank(b), &b.name, b.env as u8)));
    Ok(v)
}

fn same(a: &Conn, b: &Conn) -> bool {
    a.project == b.project && a.name == b.name && a.env == b.env
}

/// Saves the connection (replacing one with the same project+name+env) and its password.
pub fn save(conn: &Conn, password: &str) -> Result<()> {
    keychain_set(&conn.account(), password)?;
    let Some(p) = store_path() else {
        return Ok(());
    };
    let mut s = read_store(&p)?;
    s.connections.retain(|x| !same(x, conn));
    s.connections.push(conn.clone());
    write_store(&p, &s)
}

pub fn remove(conn: &Conn) -> Result<()> {
    keychain_delete(&conn.account());
    let Some(p) = store_path() else {
        return Ok(());
    };
    let mut s = read_store(&p)?;
    s.connections.retain(|x| !same(x, conn));
    write_store(&p, &s)
}

fn keychain_set(account: &str, password: &str) -> Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    if password.contains(['\n', '\r']) {
        bail!("password cannot contain line breaks");
    }
    // Interactive mode reads the command from stdin so the secret never shows up in `ps`.
    let quote = |v: &str| format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""));
    let line = format!(
        "add-generic-password -U -s {} -a {} -w {}\n",
        quote(KEYCHAIN_SERVICE),
        quote(account),
        quote(password)
    );
    let mut child = Command::new("security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not run `security` (macOS Keychain only)")?;
    if let Some(mut i) = child.stdin.take() {
        i.write_all(line.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    let err = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() || !err.trim().is_empty() {
        bail!("Keychain: {}", err.trim());
    }
    Ok(())
}

pub fn keychain_get(account: &str) -> Result<String> {
    let out = Command::new("security")
        .args(["find-generic-password", "-s", KEYCHAIN_SERVICE, "-a"])
        .arg(account)
        .arg("-w")
        .output()
        .context("could not run `security` (macOS Keychain only)")?;
    if !out.status.success() {
        bail!("no password in Keychain for {account}");
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn keychain_delete(account: &str) {
    if cfg!(test) {
        return;
    }
    let _ = Command::new("security")
        .args(["delete-generic-password", "-s", KEYCHAIN_SERVICE, "-a"])
        .arg(account)
        .output();
}

pub fn port_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
}

#[cfg(unix)]
unsafe extern "C" {
    fn setsid() -> i32;
}

/// Appends everything read from `r` to `sink`, keeping only the last ~2000 bytes.
fn capture(mut r: impl Read + Send + 'static, sink: Arc<Mutex<String>>) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 1024];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            if let Ok(mut s) = sink.lock() {
                s.push_str(&String::from_utf8_lossy(&buf[..n]));
                let cut = s.floor_char_boundary(s.len().saturating_sub(2000));
                s.drain(..cut);
            }
        }
    });
}

/// A running port-forward script, in its own process group so it can be interrupted as a whole.
#[derive(Clone)]
pub struct Tunnel {
    child: Arc<Mutex<Child>>,
    err: Arc<Mutex<String>>,
}

impl Tunnel {
    pub fn start(cmd_line: &str) -> Result<Tunnel> {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
        let mut cmd = Command::new(shell);
        cmd.args(["-ic", cmd_line])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // A new session (so also its own process group) detaches from our terminal; an
        // interactive shell left in a background group of the TUI's tty gets stopped.
        // SAFETY: setsid is async-signal-safe and touches no Rust state between fork and exec.
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                setsid();
                Ok(())
            });
        }
        let mut child = cmd.spawn().context("could not start the forward command")?;
        let err = Arc::new(Mutex::new(String::new()));
        if let Some(e) = child.stderr.take() {
            capture(e, err.clone());
        }
        if let Some(o) = child.stdout.take() {
            capture(o, err.clone());
        }
        Ok(Tunnel {
            child: Arc::new(Mutex::new(child)),
            err,
        })
    }

    /// Waits until `port` accepts connections; fails if the script exits first or on timeout.
    pub fn wait_ready(&self, port: u16, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        loop {
            if port_open(port) {
                return Ok(());
            }
            let exited = self
                .child
                .lock()
                .ok()
                .and_then(|mut c| c.try_wait().ok().flatten());
            if let Some(st) = exited {
                let e = self
                    .err
                    .lock()
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                bail!(
                    "forward command exited ({st}){}",
                    if e.is_empty() {
                        String::new()
                    } else {
                        format!(": {e}")
                    }
                );
            }
            if start.elapsed() > timeout {
                let e = self
                    .err
                    .lock()
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                bail!(
                    "timed out waiting for port {port}{}",
                    if e.is_empty() {
                        String::new()
                    } else {
                        format!(" — script output: {e}")
                    }
                );
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    /// Fails (and stops the tunnel) unless kubectl's current context is `expected`; empty = skip.
    pub fn verify_context(&self, expected: &str, env: Env) -> Result<()> {
        if expected.is_empty() {
            return Ok(());
        }
        let actual = current_kube_context();
        match actual {
            Ok(a) if a == expected => Ok(()),
            other => {
                self.stop();
                let got = other.unwrap_or_else(|e| format!("<unknown: {e:#}>"));
                bail!(
                    "wrong kube context for {}: expected `{expected}`, active `{got}`. Tunnel stopped; nothing was queried.",
                    env.label()
                )
            }
        }
    }

    /// Interrupts the script (its trap cleans up) and force-kills it if it lingers.
    pub fn stop(&self) {
        let child = self.child.clone();
        let pid = child.lock().map(|c| c.id()).unwrap_or(0);
        if pid == 0 {
            return;
        }
        let group = format!("-{pid}");
        let _ = Command::new("kill").args(["-INT", "--", &group]).output();
        std::thread::spawn(move || {
            for _ in 0..30 {
                if child
                    .lock()
                    .is_ok_and(|mut c| c.try_wait().ok().flatten().is_some())
                {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = Command::new("kill").args(["-KILL", "--", &group]).output();
            if let Ok(mut c) = child.lock() {
                let _ = c.wait();
            }
        });
    }
}

/// An open connection; dropping it interrupts the tunnel it started.
pub struct Session {
    pub conn: Conn,
    pub password: String,
    pub tunnel: Option<Tunnel>,
    pub objs: Vec<Obj>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(t) = &self.tunnel {
            t.stop();
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    pub cols: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub truncated: bool,
}

/// Finds a client on PATH, then in Homebrew locations where keg-only packages live.
fn program(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    for root in ["/opt/homebrew", "/usr/local"] {
        for pkg in [
            "libpq",
            "postgresql@17",
            "postgresql@16",
            "postgresql@15",
            "mysql-client",
            "mysql",
        ] {
            dirs.push(PathBuf::from(format!("{root}/opt/{pkg}/bin")));
        }
    }
    dirs.into_iter()
        .map(|d| d.join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn command(c: &Conn, password: &str, sql: &str) -> Command {
    let port = c.port.to_string();
    match c.kind {
        Kind::Postgres => {
            let mut cmd = Command::new(program("psql"));
            cmd.args(["-X", "-q", "-h", "127.0.0.1", "-p", &port, "-U", &c.db_user])
                .args([
                    "-d",
                    &c.db_name,
                    "--csv",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-c",
                    sql,
                ])
                .env("PGPASSWORD", password)
                .env("PGCONNECT_TIMEOUT", "10");
            cmd
        }
        Kind::Mysql => {
            let mut cmd = Command::new(program("mysql"));
            cmd.args([
                "-h",
                "127.0.0.1",
                "-P",
                &port,
                "--protocol=TCP",
                "-u",
                &c.db_user,
            ])
            .args([
                "-D",
                &c.db_name,
                "--batch",
                "--connect-timeout=10",
                "-e",
                sql,
            ])
            .env("MYSQL_PWD", password);
            cmd
        }
    }
}

/// Pid of the running client (0 when idle); lets another thread interrupt it.
pub type Running = Arc<AtomicU32>;

/// Interrupts the client (psql/mysql then cancel the server-side query) and force-kills it if it lingers.
pub fn cancel(running: &Running) {
    let pid = running.load(Ordering::SeqCst);
    if pid == 0 {
        return;
    }
    let _ = Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .output();
    let running = running.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        if running.load(Ordering::SeqCst) == pid {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .output();
        }
    });
}

pub fn run(c: &Conn, password: &str, sql: &str, running: &Running) -> Result<Table> {
    let mut child = command(c, password, sql)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| match c.kind {
            Kind::Postgres => "`psql` not found: brew install libpq (it is keg-only; Hive also looks in /opt/homebrew/opt/libpq/bin)",
            Kind::Mysql => "`mysql` not found: brew install mysql-client (Hive also looks in /opt/homebrew/opt/mysql-client/bin)",
        })?;
    running.store(child.id(), Ordering::SeqCst);
    let mut err = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = &mut err {
            let _ = e.take(64 << 10).read_to_string(&mut s);
        }
        s
    });
    let mut raw = Vec::new();
    if let Some(o) = child.stdout.take() {
        let mut limited = o.take(MAX_OUTPUT);
        limited.read_to_end(&mut raw)?;
        if raw.len() as u64 >= MAX_OUTPUT {
            let _ = child.kill();
        }
    }
    let status = child.wait();
    running.store(0, Ordering::SeqCst);
    let status = status?;
    let err = err_thread.join().unwrap_or_default();
    let capped = raw.len() as u64 >= MAX_OUTPUT;
    if !status.success() && !capped {
        bail!("{}", err.trim());
    }
    let text = String::from_utf8_lossy(&raw);
    let mut rows = match c.kind {
        Kind::Postgres => parse_csv(&text),
        Kind::Mysql => parse_tsv(&text),
    };
    if rows.is_empty() {
        return Ok(Table::default());
    }
    let cols = rows.remove(0);
    let truncated = capped || rows.len() > MAX_ROWS;
    rows.truncate(MAX_ROWS);
    Ok(Table {
        cols,
        rows,
        truncated,
    })
}

pub fn parse_csv(s: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut field) = (vec![], vec![], String::new());
    let (mut quoted, mut any) = (false, false);
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        any = true;
        match (ch, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            ('"', _) => quoted = !quoted,
            (',', false) => row.push(std::mem::take(&mut field)),
            ('\r', false) => {}
            ('\n', false) => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                any = false;
            }
            (c, _) => field.push(c),
        }
    }
    if any {
        row.push(field);
        rows.push(row);
    }
    rows
}

pub fn parse_tsv(s: &str) -> Vec<Vec<String>> {
    s.lines()
        .map(|l| l.split('\t').map(unescape_mysql).collect())
        .collect()
}

fn unescape_mysql(f: &str) -> String {
    let mut out = String::new();
    let mut it = f.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some('\\') => out.push('\\'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct Obj {
    pub schema: String,
    pub name: String,
    pub kind: String,
}

impl Obj {
    pub fn select_all(&self, k: Kind) -> String {
        match k {
            Kind::Postgres => format!(
                "select * from \"{}\".\"{}\" limit 100",
                self.schema, self.name
            ),
            Kind::Mysql => format!("select * from `{}` limit 100", self.name),
        }
    }
}

pub fn list_objects(c: &Conn, password: &str) -> Result<Vec<Obj>> {
    let sql = match c.kind {
        Kind::Postgres => {
            "select n.nspname, c.relname, case c.relkind when 'v' then 'view' when 'm' then 'matview' when 'f' then 'foreign' else 'table' end \
             from pg_class c join pg_namespace n on n.oid = c.relnamespace \
             where c.relkind in ('r','p','v','m','f') and n.nspname not in ('pg_catalog','information_schema') and n.nspname not like 'pg_toast%' \
             order by 1, 2"
        }
        Kind::Mysql => {
            "select table_schema, table_name, case table_type when 'VIEW' then 'view' else 'table' end \
             from information_schema.tables where table_schema = database() order by 2"
        }
    };
    let t = run(c, password, sql, &Running::default())?;
    Ok(t.rows
        .into_iter()
        .filter(|r| r.len() >= 3)
        .map(|r| Obj {
            schema: r[0].clone(),
            name: r[1].clone(),
            kind: r[2].clone(),
        })
        .collect())
}

/// Compact `table(col, col, …)` listing (one line per table) to give an agent schema context.
pub fn schema_text(c: &Conn, password: &str) -> Result<String> {
    let sql = match c.kind {
        Kind::Postgres => {
            "select table_schema || '.' || table_name, string_agg(column_name, ', ' order by ordinal_position) \
             from information_schema.columns where table_schema not in ('pg_catalog','information_schema') \
             group by 1 order by 1"
        }
        Kind::Mysql => {
            "select table_name, group_concat(column_name order by ordinal_position separator ', ') \
             from information_schema.columns where table_schema = database() group by table_name order by 1"
        }
    };
    let t = run(c, password, sql, &Running::default())?;
    let mut out = String::new();
    for r in t.rows.iter().filter(|r| r.len() >= 2) {
        let line = format!("{}({})\n", r[0], r[1]);
        if out.len() + line.len() > 20_000 {
            out.push_str("…\n");
            break;
        }
        out.push_str(&line);
    }
    Ok(out)
}

/// Last fenced code block of an agent reply, preferring ```sql blocks.
pub fn extract_sql(text: &str) -> Option<String> {
    let mut blocks: Vec<(bool, String)> = vec![];
    let mut cur: Option<(bool, String)> = None;
    for line in text.lines() {
        let t = line.trim();
        match (&mut cur, t.strip_prefix("```")) {
            (None, Some(lang)) => {
                cur = Some((lang.trim().eq_ignore_ascii_case("sql"), String::new()))
            }
            (Some(_), Some(_)) => blocks.extend(cur.take()),
            (Some((_, body)), None) => {
                body.push_str(line);
                body.push('\n');
            }
            _ => {}
        }
    }
    let pick = blocks
        .iter()
        .rev()
        .find(|b| b.0)
        .or_else(|| blocks.last())?;
    let sql = pick.1.trim();
    (!sql.is_empty()).then(|| sql.to_string())
}

/// True for statements that cannot modify data (guard for prod).
pub fn is_read_only(sql: &str) -> bool {
    sql.split(';').filter(|s| !s.trim().is_empty()).all(|s| {
        let w = s
            .trim_start()
            .split(|c: char| !c.is_alphanumeric())
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        matches!(
            w.as_str(),
            "select" | "show" | "explain" | "describe" | "desc" | "values" | "table"
        ) || (w == "with"
            && !s
                .to_ascii_lowercase()
                .split_whitespace()
                .any(|x| matches!(x, "insert" | "update" | "delete" | "merge")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_csv_with_quotes_and_newlines() {
        let r = parse_csv("a,b\n1,\"x,\"\"y\"\"\nz\"\n,\n");
        assert_eq!(r[0], ["a", "b"]);
        assert_eq!(r[1], ["1", "x,\"y\"\nz"]);
        assert_eq!(r[2], ["", ""]);
        assert_eq!(r.len(), 3);
    }

    #[test]
    fn parses_mysql_batch_output() {
        let r = parse_tsv("id\tnote\n1\ta\\tb\\nc\n");
        assert_eq!(r[1], ["1", "a\tb\nc"]);
    }

    #[test]
    fn tunnel_reports_early_exit_with_output() {
        let t = Tunnel::start("echo boom >&2; exit 3").unwrap();
        let e = t.wait_ready(1, Duration::from_secs(10)).unwrap_err();
        assert!(format!("{e}").contains("exited"));
    }

    #[test]
    fn empty_expected_context_skips_check() {
        let t = Tunnel::start("sleep 0").unwrap();
        assert!(t.verify_context("", Env::Dev).is_ok());
    }

    #[test]
    fn read_only_guard() {
        assert!(is_read_only("select 1; select 2"));
        assert!(is_read_only("  WITH x AS (select 1) select * from x"));
        assert!(!is_read_only("select 1; delete from t"));
        assert!(!is_read_only("with x as (select 1) delete from t"));
        assert!(!is_read_only("update t set a=1"));
    }

    #[test]
    fn extracts_last_sql_block() {
        let t = "intro\n```sql\nselect 1;\n```\nmore\n```sql\nselect *\nfrom brand\nwhere name like 'AR%';\n```\n";
        assert_eq!(
            extract_sql(t).as_deref(),
            Some("select *\nfrom brand\nwhere name like 'AR%';")
        );
        assert_eq!(
            extract_sql("```\nselect 2\n```").as_deref(),
            Some("select 2")
        );
        assert_eq!(extract_sql("no code"), None);
    }

    #[test]
    fn connection_account_is_unique_per_env() {
        let c = Conn {
            project: "proj".into(),
            name: "style".into(),
            env: Env::Prod,
            kind: Kind::Postgres,
            db_name: "d".into(),
            db_user: "u".into(),
            port: 5433,
            forward: String::new(),
            kube_context: String::new(),
        };
        assert_eq!(c.account(), "proj/style/prod");
    }
}
