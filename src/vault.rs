//! Reads specific keys of a HashiCorp Vault KV secret through the `vault` CLI (the user's own login).
//! Values are returned to the caller and never printed or logged.
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

/// Where a Vault UI URL points: server address, KV mount and secret path.
#[derive(Debug, PartialEq)]
pub struct Secret {
    pub addr: String,
    pub mount: String,
    pub path: String,
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len())
            .then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok())
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses `https://host/ui/vault/secrets/<mount>/kv/<path>[/details][?version=N]`.
pub fn parse_url(url: &str) -> Result<Secret> {
    let (origin, rest) = url
        .split_once("/ui/vault/secrets/")
        .with_context(|| format!("not a Vault UI secret URL: {url}"))?;
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (mount, rest) = rest
        .split_once("/kv/")
        .context("only KV secrets are supported (…/secrets/<mount>/kv/<path>)")?;
    let path = percent_decode(rest);
    let path = path.trim_end_matches("/details").trim_matches('/');
    if origin.is_empty() || mount.is_empty() || path.is_empty() {
        bail!("incomplete Vault URL: {url}");
    }
    Ok(Secret {
        addr: origin.into(),
        mount: percent_decode(mount),
        path: path.into(),
    })
}

fn program() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    dirs.into_iter()
        .map(|d| d.join("vault"))
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("vault"))
}

/// Picks `keys` (in order) out of a `vault kv get -format=json` document (KV v2 or v1).
pub fn extract(doc: &Value, keys: &[&str]) -> Result<Vec<String>> {
    let data = doc
        .pointer("/data/data")
        .or_else(|| doc.get("data"))
        .and_then(Value::as_object)
        .context("unexpected Vault response")?;
    keys.iter()
        .map(|k| {
            data.get(*k)
                .and_then(Value::as_str)
                .map(str::to_string)
                .with_context(|| format!("key '{k}' not found in the Vault secret"))
        })
        .collect()
}

/// Fetches the latest version of the secret and returns the values of `keys`.
pub fn fetch(url: &str, keys: &[&str]) -> Result<Vec<String>> {
    let s = parse_url(url)?;
    let out = Command::new(program())
        .args(["kv", "get", "-format=json"])
        .arg(format!("-address={}", s.addr))
        .arg(format!("-mount={}", s.mount))
        .arg(&s.path)
        .stdin(std::process::Stdio::null())
        .output()
        .context("could not run `vault` (brew install vault)")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let first = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        bail!(
            "vault failed ({}). Are you logged in? Run: VAULT_ADDR={} vault login -method=oidc",
            first.trim(),
            s.addr
        );
    }
    let doc: Value = serde_json::from_slice(&out.stdout).context("invalid Vault response")?;
    extract(&doc, keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_ui_url() {
        let s = parse_url("https://vault.example.com/ui/vault/secrets/BESTONE-SALES/kv/shared-local-secrets%2Flocal/details?version=9").unwrap();
        assert_eq!(
            s,
            Secret {
                addr: "https://vault.example.com".into(),
                mount: "BESTONE-SALES".into(),
                path: "shared-local-secrets/local".into()
            }
        );
        assert!(parse_url("https://x/other").is_err());
        assert!(parse_url("https://x/ui/vault/secrets/M/list/p").is_err());
    }

    #[test]
    fn extracts_keys_without_leaking_values_in_errors() {
        let doc = json!({"data":{"data":{"u":"alice","p":"s3cret"}}});
        assert_eq!(extract(&doc, &["u", "p"]).unwrap(), ["alice", "s3cret"]);
        let e = format!("{:#}", extract(&doc, &["u", "missing"]).unwrap_err());
        assert!(e.contains("missing") && !e.contains("s3cret"));
        assert_eq!(extract(&json!({"data":{"u":"x"}}), &["u"]).unwrap(), ["x"]);
    }
}
