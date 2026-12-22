//! Reads DB credentials from a user-configured command (`secret-command`) that prints a JSON object
//! on stdout (e.g. any secret manager CLI). Values are returned to the caller and never printed or logged.
use crate::config::Project;
use crate::db::{self, Conn, Env};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Picks `keys` (in order) out of a flat JSON object, or one nested under `data` / `data.data`
/// (the shape of KV-style secret stores).
pub fn extract(doc: &Value, keys: &[&str]) -> Result<Vec<String>> {
    let data = doc
        .pointer("/data/data")
        .or_else(|| doc.get("data"))
        .filter(|v| v.is_object())
        .unwrap_or(doc)
        .as_object()
        .context("the secret command did not print a JSON object")?;
    keys.iter()
        .map(|k| {
            data.get(*k)
                .and_then(Value::as_str)
                .map(str::to_string)
                .with_context(|| format!("key '{k}' not found in the secret command output"))
        })
        .collect()
}

fn path() -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    std::env::join_paths(dirs).unwrap_or_default()
}

/// Runs `command` through `sh -c` and returns the values of `keys` from its JSON output.
pub fn fetch(command: &str, keys: &[&str]) -> Result<Vec<String>> {
    let out = Command::new("sh")
        .args(["-c", command])
        .env("PATH", path())
        .stdin(Stdio::null())
        .output()
        .context("could not run the secret command")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let first = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        bail!(
            "the secret command failed ({}). Are you logged in to your secret manager?",
            first.trim()
        );
    }
    let doc: Value =
        serde_json::from_slice(&out.stdout).context("the secret command did not print JSON")?;
    extract(&doc, keys)
}

/// A project's `secret-command` settings; the key names and command may contain `{env}`.
#[derive(Clone)]
pub struct Keys {
    command: String,
    user_key: String,
    password_key: String,
}

pub fn is_auth_error(e: &str) -> bool {
    let e = e.to_ascii_lowercase();
    e.contains("password authentication failed") || e.contains("access denied for user")
}

impl Keys {
    pub fn of(p: &Project) -> Option<Keys> {
        Some(Keys {
            command: p.secret_command.clone()?,
            user_key: p.db_user_key.clone()?,
            password_key: p.db_password_key.clone()?,
        })
    }

    pub fn for_env(&self, env: Env) -> Keys {
        let e = env.label();
        Keys {
            command: self.command.replace("{env}", e),
            user_key: self.user_key.replace("{env}", e),
            password_key: self.password_key.replace("{env}", e),
        }
    }

    fn user_account(c: &Conn) -> String {
        format!("{}/user", c.account())
    }

    /// Runs the secret command and returns `(user, password)`.
    pub fn fetch(&self) -> Result<(String, String)> {
        let mut v = fetch(&self.command, &[&self.user_key, &self.password_key])?;
        let password = v.pop().context("missing password")?;
        let user = v.pop().context("missing user")?;
        Ok((user, password))
    }

    pub fn store(&self, c: &Conn, user: &str, password: &str) -> Result<()> {
        db::keychain_set(&Self::user_account(c), user)?;
        db::keychain_set(&c.account(), password)
    }

    /// `(user, password)` from the Keychain; the first time (or if missing) they come from the secret command.
    pub fn credentials(&self, c: &Conn) -> Result<(String, String)> {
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
    use serde_json::json;

    #[test]
    fn extracts_keys_without_leaking_values_in_errors() {
        let doc = json!({"data":{"data":{"u":"alice","p":"s3cret"}}});
        assert_eq!(extract(&doc, &["u", "p"]).unwrap(), ["alice", "s3cret"]);
        let e = format!("{:#}", extract(&doc, &["u", "missing"]).unwrap_err());
        assert!(e.contains("missing") && !e.contains("s3cret"));
        assert_eq!(extract(&json!({"data":{"u":"x"}}), &["u"]).unwrap(), ["x"]);
        assert_eq!(extract(&json!({"u":"y"}), &["u"]).unwrap(), ["y"]);
    }

    #[test]
    fn fetch_runs_the_command() {
        let got = fetch(r#"echo '{"u":"a","p":"b"}'"#, &["p", "u"]).unwrap();
        assert_eq!(got, ["b", "a"]);
        assert!(fetch("exit 3", &["u"]).is_err());
        assert!(fetch("echo nope", &["u"]).is_err());
    }

    #[test]
    fn keys_expand_env_and_detect_auth_errors() {
        let (p, _) = crate::config::parse(
            "[[projects]]\nname=\"a\"\npath=\"/x\"\ndb-user-key=\"u-{env}\"\ndb-password-key=\"p-{env}\"\nsecret-command=\"get s/{env}\"\n[[projects]]\nname=\"b\"\npath=\"/y\"\nsecret-command=\"x\"",
        )
        .unwrap();
        let k = Keys::of(&p[0]).unwrap().for_env(Env::Test);
        assert_eq!(
            (k.user_key.as_str(), k.password_key.as_str()),
            ("u-test", "p-test")
        );
        assert_eq!(k.command, "get s/test");
        assert!(Keys::of(&p[1]).is_none());
        assert!(is_auth_error(
            "FATAL: password authentication failed for user \"x\""
        ));
        assert!(is_auth_error("ERROR 1045: Access denied for user 'x'"));
        assert!(!is_auth_error("relation does not exist"));
    }
}
