//! Local MCP server (`copilot-hive mcp`): read-only access to the project databases configured in
//! the Hive (`databases.toml`, passwords in the macOS Keychain). JSON-RPC over stdio, one message per line.
use crate::config::Project;
use crate::db::{self, Conn, Env, Running, Session, Table};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::time::Duration;

const PROTOCOL: &str = "2025-03-26";
const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_ROWS: usize = 100;
const MAX_TEXT: usize = 100_000;

pub fn serve(projects: Vec<Project>) -> Result<()> {
    let srv = Server { projects };
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => srv.handle(&msg),
            Err(_) => Some(error(Value::Null, -32700, "parse error")),
        };
        if let Some(r) = reply {
            writeln!(out, "{r}")?;
            out.flush()?;
        }
    }
    Ok(())
}

struct Server {
    projects: Vec<Project>,
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn tool(name: &str, description: &str, extra: Value, required: &[&str]) -> Value {
    let mut props = json!({
        "project": {"type":"string","description":"Hive project name; defaults to the project whose folder is the current directory"},
        "env": {"type":"string","enum":["dev","test","prod"],"description":"Environment (default dev)"},
        "connection": {"type":"string","description":"Connection name, only needed when the project has several for that env"}
    });
    if let (Some(p), Some(e)) = (props.as_object_mut(), extra.as_object()) {
        p.extend(e.clone());
    }
    json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":props,"required":required}})
}

fn tools() -> Value {
    json!([
        {
            "name": "list_connections",
            "description": "List the configured database connections (never includes passwords).",
            "inputSchema": {"type":"object","properties":{"project":{"type":"string","description":"Only this project"}}}
        },
        tool("list_tables", "List tables and views of a project database.", json!({}), &[]),
        tool(
            "describe_table",
            "Show the columns of a table (optionally `schema.table`).",
            json!({"table":{"type":"string"}}),
            &["table"],
        ),
        tool(
            "run_query",
            "Run ONE read-only SQL statement (select/with/show/explain). Writes are refused.",
            json!({
                "sql":{"type":"string"},
                "max_rows":{"type":"integer","description":"Rows to return (default 100, max 1000)"}
            }),
            &["sql"],
        )
    ])
}

fn arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_env(s: Option<&str>) -> Result<Env> {
    match s {
        None | Some("dev") => Ok(Env::Dev),
        Some("test") => Ok(Env::Test),
        Some("prod") => Ok(Env::Prod),
        Some(o) => bail!("unknown env '{o}' (dev, test or prod)"),
    }
}

/// Picks the single connection matching `env`/`name`; the project's `db-name` breaks ties.
fn pick(conns: &[Conn], name: Option<&str>, env: Env, db_name: Option<&str>) -> Result<Conn> {
    let mut found: Vec<&Conn> = conns
        .iter()
        .filter(|c| c.env == env && name.is_none_or(|n| c.name == n))
        .collect();
    if found.len() > 1
        && let Some(d) = db_name
    {
        let narrowed: Vec<&Conn> = found.iter().copied().filter(|c| c.db_name == d).collect();
        if !narrowed.is_empty() {
            found = narrowed;
        }
    }
    match found.as_slice() {
        [c] => Ok((*c).clone()),
        [] => bail!(
            "no {} connection found{}; use list_connections",
            env.label(),
            name.map_or(String::new(), |n| format!(" named '{n}'"))
        ),
        many => bail!(
            "several {} connections ({}); pass `connection`",
            env.label(),
            many.iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// One statement only: the session read-only flag could otherwise be switched off by a second statement.
fn check_query(sql: &str) -> Result<()> {
    let body = sql.trim().trim_end_matches(';').trim_end();
    if body.is_empty() {
        bail!("empty query");
    }
    if body.contains(';') {
        bail!("only one statement per call (no ';' inside the query)");
    }
    if !db::is_read_only(body) {
        bail!("only read-only statements (select, with, show, explain) are allowed");
    }
    let low = body.to_ascii_lowercase();
    if low.contains("into outfile") || low.contains("into dumpfile") {
        bail!("writing to files is not allowed");
    }
    Ok(())
}

fn ident(s: &str) -> Result<&str> {
    if s.is_empty()
        || !s
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
    {
        bail!("invalid table name '{s}'");
    }
    Ok(s)
}

fn describe_sql(kind: db::Kind, table: &str) -> Result<String> {
    let (schema, name) = match table.split_once('.') {
        Some((s, n)) => (Some(ident(s)?), ident(n)?),
        None => (None, ident(table)?),
    };
    Ok(match kind {
        db::Kind::Postgres => format!(
            "select table_schema, column_name, data_type, is_nullable, column_default \
             from information_schema.columns where table_name = '{name}' \
             and table_schema not in ('pg_catalog','information_schema'){} \
             order by table_schema, ordinal_position",
            schema.map_or(String::new(), |s| format!(" and table_schema = '{s}'"))
        ),
        db::Kind::Mysql => format!(
            "select table_schema, column_name, data_type, is_nullable, column_default \
             from information_schema.columns where table_name = '{name}' and table_schema = {} \
             order by ordinal_position",
            schema.map_or("database()".to_string(), |s| format!("'{s}'"))
        ),
    })
}

fn table_json(t: &Table, max_rows: usize) -> String {
    let more = t.rows.len() > max_rows;
    let mut v = json!({
        "columns": t.cols,
        "rows": t.rows.iter().take(max_rows).collect::<Vec<_>>(),
        "truncated": t.truncated || more,
    });
    let mut text = v.to_string();
    // Keep the answer within a size an agent can digest.
    while text.len() > MAX_TEXT {
        let n = v["rows"].as_array().map_or(0, Vec::len) / 2;
        if let Some(rows) = v["rows"].as_array_mut() {
            rows.truncate(n);
        }
        v["truncated"] = json!(true);
        text = v.to_string();
    }
    text
}

impl Server {
    fn handle(&self, msg: &Value) -> Option<Value> {
        let id = msg.get("id")?.clone();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => json!({
                "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "copilot-hive-db", "version": env!("CARGO_PKG_VERSION")},
            }),
            "ping" => json!({}),
            "tools/list" => json!({"tools": tools()}),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                let (text, is_error) = match self.call(name, &args) {
                    Ok(t) => (t, false),
                    Err(e) => (format!("{e:#}"), true),
                };
                json!({"content":[{"type":"text","text":text}],"isError":is_error})
            }
            _ => return Some(error(id, -32601, "method not found")),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }

    fn call(&self, name: &str, args: &Value) -> Result<String> {
        match name {
            "list_connections" => self.list_connections(arg(args, "project")),
            "list_tables" => {
                let (conn, objs) =
                    self.with_conn(args, |c, pw| Ok((c.clone(), db::list_objects(c, pw)?)))?;
                let rows: Vec<Value> = objs
                    .iter()
                    .map(|o| json!({"schema":o.schema,"name":o.name,"kind":o.kind}))
                    .collect();
                Ok(
                    json!({"connection":conn.name,"env":conn.env.label(),"objects":rows})
                        .to_string(),
                )
            }
            "describe_table" => {
                let table = arg(args, "table").context("`table` is required")?;
                let t = self.with_conn(args, |c, pw| {
                    let sql = describe_sql(c.kind, table)?;
                    db::run_read_only(c, pw, &sql, &Running::default())
                })?;
                Ok(table_json(&t, db::MAX_ROWS))
            }
            "run_query" => {
                let sql = arg(args, "sql").context("`sql` is required")?;
                check_query(sql)?;
                let max = args
                    .get("max_rows")
                    .and_then(Value::as_u64)
                    .map_or(DEFAULT_ROWS, |n| (n as usize).clamp(1, db::MAX_ROWS));
                let t = self.with_conn(args, |c, pw| {
                    let running = Running::default();
                    let watchdog = running.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(QUERY_TIMEOUT);
                        db::cancel(&watchdog);
                    });
                    db::run_read_only(c, pw, sql, &running)
                })?;
                Ok(table_json(&t, max))
            }
            o => bail!("unknown tool '{o}'"),
        }
    }

    fn list_connections(&self, project: Option<&str>) -> Result<String> {
        let names: Vec<String> = match project {
            Some(p) => vec![p.to_string()],
            None => self.projects.iter().map(|p| p.name.clone()).collect(),
        };
        let rows: Vec<Value> = db::load(&names)?
            .iter()
            .map(|c| {
                json!({
                    "project": c.project, "connection": c.name, "env": c.env.label(),
                    "engine": c.kind.label(), "db_name": c.db_name, "db_user": c.db_user, "port": c.port,
                })
            })
            .collect();
        Ok(json!({"connections": rows}).to_string())
    }

    fn project_name(&self, args: &Value) -> Result<String> {
        if let Some(p) = arg(args, "project") {
            return Ok(p.to_string());
        }
        let cwd = std::env::current_dir().and_then(std::fs::canonicalize)?;
        self.projects
            .iter()
            .find(|p| std::fs::canonicalize(&p.path).is_ok_and(|x| x == cwd))
            .map(|p| p.name.clone())
            .context("`project` is required (the current directory is not a configured project)")
    }

    /// Resolves the connection and makes sure it is reachable, starting its forward command if
    /// needed. The tunnel lives only as long as the returned `Target`.
    fn connect(&self, args: &Value) -> Result<Target> {
        let project = self.project_name(args)?;
        let env = parse_env(arg(args, "env"))?;
        let cfg = self.projects.iter().find(|p| p.name == project);
        let db_name = cfg.and_then(|p| p.db_name.as_deref()).unwrap_or(&project);
        let secrets = cfg.and_then(|p| SecretKeys::of(p, env));
        let conns = db::load(std::slice::from_ref(&project))?;
        let mut conn = pick(&conns, arg(args, "connection"), env, Some(db_name))?;
        let password = match &secrets {
            Some(v) => {
                let (user, password) = v.credentials(&conn)?;
                conn.db_user = user;
                password
            }
            None => db::keychain_get(&conn.account())?,
        };
        for _ in 0..20 {
            if !db::port_open(conn.port) {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        let session = if conn.forward.is_empty() {
            if !db::port_open(conn.port) {
                bail!(
                    "nothing listens on port {} (no forward command set)",
                    conn.port
                );
            }
            None
        } else if db::port_open(conn.port) {
            bail!(
                "port {} is already in use (another tunnel, maybe the Hive DB panel). Stop it so the right {} tunnel can start.",
                conn.port,
                conn.env.label()
            );
        } else {
            let t = db::Tunnel::start(&conn.forward)?;
            // Built before waiting so a failed start still stops the tunnel on drop.
            let s = Session {
                conn: conn.clone(),
                password: password.clone(),
                tunnel: Some(t.clone()),
                objs: vec![],
            };
            t.wait_ready(conn.port, Duration::from_secs(45))?;
            Some(s)
        };
        Ok(Target {
            conn,
            password,
            secrets,
            session,
        })
    }

    /// Runs `f` on a fresh connection and closes the tunnel right after, so nothing stays open
    /// between calls. If the database rejects the login and the project keeps its credentials via
    /// a secret command, refreshes them from the secret command once and retries.
    fn with_conn<T>(&self, args: &Value, f: impl Fn(&Conn, &str) -> Result<T>) -> Result<T> {
        let target = self.connect(args)?;
        let first = f(&target.conn, &target.password);
        let Err(e) = &first else {
            target.release();
            return first;
        };
        let msg = format!("{e:#}");
        let Some(v) = target.secrets.as_ref().filter(|_| is_auth_error(&msg)) else {
            target.release();
            return first;
        };
        let (user, password) = v.fetch()?;
        if (user.as_str(), password.as_str())
            == (target.conn.db_user.as_str(), target.password.as_str())
        {
            target.release();
            bail!(
                "{msg} (the secret command returned the same credentials: the user may lack access)"
            );
        }
        v.store(&target.conn, &user, &password)?;
        target.release();
        let target = self.connect(args)?;
        let second = f(&target.conn, &target.password);
        target.release();
        second
    }
}

struct Target {
    conn: Conn,
    password: String,
    secrets: Option<SecretKeys>,
    /// Owns the tunnel (if any); dropping it interrupts the forward command.
    session: Option<Session>,
}

impl Target {
    /// Stops the tunnel and waits (briefly) until its port is free again.
    fn release(self) {
        let port = self.conn.port;
        let tunneled = self.session.is_some();
        drop(self);
        for _ in 0..20 {
            if !tunneled || !db::port_open(port) {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// A project's secret-command settings resolved for one environment.
struct SecretKeys {
    command: String,
    user_key: String,
    password_key: String,
}

fn is_auth_error(e: &str) -> bool {
    let e = e.to_ascii_lowercase();
    e.contains("password authentication failed") || e.contains("access denied for user")
}

impl SecretKeys {
    fn of(p: &Project, env: Env) -> Option<SecretKeys> {
        let e = env.label();
        Some(SecretKeys {
            command: p.secret_command.as_ref()?.replace("{env}", e),
            user_key: p.db_user_key.as_ref()?.replace("{env}", e),
            password_key: p.db_password_key.as_ref()?.replace("{env}", e),
        })
    }

    fn user_account(c: &Conn) -> String {
        format!("{}/user", c.account())
    }

    fn fetch(&self) -> Result<(String, String)> {
        let mut v = crate::secrets::fetch(&self.command, &[&self.user_key, &self.password_key])?;
        let password = v.pop().context("missing password")?;
        let user = v.pop().context("missing user")?;
        Ok((user, password))
    }

    fn store(&self, c: &Conn, user: &str, password: &str) -> Result<()> {
        db::keychain_set(&Self::user_account(c), user)?;
        db::keychain_set(&c.account(), password)
    }

    /// `(user, password)` from the Keychain; the first time (or if missing) they come from the secret command.
    fn credentials(&self, c: &Conn) -> Result<(String, String)> {
        if let (Ok(u), Ok(p)) = (
            db::keychain_get(&Self::user_account(c)),
            db::keychain_get(&c.account()),
        ) {
            return Ok((u, p));
        }
        let (user, password) = self.fetch()?;
        self.store(c, &user, &password)?;
        Ok((user, password))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(name: &str, env: Env, db_name: &str) -> Conn {
        Conn {
            project: "p".into(),
            name: name.into(),
            env,
            kind: db::Kind::Postgres,
            db_name: db_name.into(),
            db_user: "u".into(),
            port: 1,
            forward: String::new(),
        }
    }

    fn server() -> Server {
        Server { projects: vec![] }
    }

    #[test]
    fn pick_filters_by_env_name_and_db_name() {
        let cs = [
            conn("a", Env::Dev, "styles"),
            conn("b", Env::Dev, "orders"),
            conn("a", Env::Prod, "styles"),
        ];
        assert_eq!(
            pick(&cs, Some("b"), Env::Dev, None).unwrap().db_name,
            "orders"
        );
        assert_eq!(pick(&cs, None, Env::Prod, None).unwrap().env, Env::Prod);
        assert!(pick(&cs, None, Env::Dev, None).is_err());
        assert_eq!(pick(&cs, None, Env::Dev, Some("orders")).unwrap().name, "b");
        assert!(pick(&cs, None, Env::Test, None).is_err());
    }

    #[test]
    fn check_query_allows_only_one_read_statement() {
        assert!(check_query("select 1;").is_ok());
        assert!(check_query("with x as (select 1) select * from x").is_ok());
        assert!(check_query("select 1; select 2").is_err());
        assert!(check_query("set default_transaction_read_only = off; delete from t").is_err());
        assert!(check_query("delete from t").is_err());
        assert!(check_query("select * into outfile '/tmp/x' from t").is_err());
        assert!(check_query("  ;").is_err());
    }

    #[test]
    fn describe_rejects_injection() {
        assert!(describe_sql(db::Kind::Postgres, "public.users").is_ok());
        assert!(describe_sql(db::Kind::Mysql, "users").is_ok());
        assert!(describe_sql(db::Kind::Postgres, "x' or '1'='1").is_err());
        assert!(describe_sql(db::Kind::Postgres, "a.b.c").is_err());
    }

    #[test]
    fn protocol_basics() {
        let s = server();
        let init = s
            .handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}))
            .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
        assert!(
            s.handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
                .is_none()
        );
        let list = s
            .handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
            .unwrap();
        assert_eq!(list["result"]["tools"].as_array().map(Vec::len), Some(4));
        let bad = s
            .handle(&json!({"jsonrpc":"2.0","id":3,"method":"nope"}))
            .unwrap();
        assert_eq!(bad["error"]["code"], -32601);
        let call = s
            .handle(&json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"run_query","arguments":{"sql":"delete from t"}}}))
            .unwrap();
        assert_eq!(call["result"]["isError"], true);
    }

    #[test]
    fn secret_keys_expand_env_and_detect_auth_errors() {
        let (p, _) = crate::config::parse(
            "[[projects]]\nname=\"a\"\npath=\"/x\"\ndb-user-key=\"u-{env}\"\ndb-password-key=\"p-{env}\"\nsecret-command=\"get s/{env}\"\n[[projects]]\nname=\"b\"\npath=\"/y\"\nsecret-command=\"x\"",
        )
        .unwrap();
        let k = SecretKeys::of(&p[0], Env::Test).unwrap();
        assert_eq!(
            (k.user_key.as_str(), k.password_key.as_str()),
            ("u-test", "p-test")
        );
        assert_eq!(k.command, "get s/test");
        assert!(SecretKeys::of(&p[1], Env::Dev).is_none());
        assert!(is_auth_error(
            "FATAL: password authentication failed for user \"x\""
        ));
        assert!(is_auth_error("ERROR 1045: Access denied for user 'x'"));
        assert!(!is_auth_error("relation does not exist"));
    }

    #[test]
    fn table_json_caps_rows() {
        let t = Table {
            cols: vec!["a".into()],
            rows: (0..5).map(|i| vec![i.to_string()]).collect(),
            truncated: false,
        };
        let v: Value = serde_json::from_str(&table_json(&t, 2)).unwrap();
        assert_eq!(v["rows"].as_array().map(Vec::len), Some(2));
        assert_eq!(v["truncated"], true);
    }
}
