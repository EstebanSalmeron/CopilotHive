//! Reads DB credentials from a user-configured command (`secret-command`) that prints a JSON object
//! on stdout (e.g. any secret manager CLI). Values are returned to the caller and never printed or logged.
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
}
