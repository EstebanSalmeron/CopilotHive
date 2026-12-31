//! Push notifications to a phone through ntfy: a personal server run in docker by the app
//! (or a `ntfy_url` from the config), published to with plain HTTP POSTs via `curl`.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;

const CONTAINER: &str = "copilot-hive-ntfy";
const IMAGE: &str = "binwiederhier/ntfy";
const PORT: u16 = 8088;

#[derive(Serialize, Deserialize, Clone)]
pub struct Server {
    /// Address the phone must use (LAN IP of this machine).
    pub base: String,
    pub topic: String,
}

static SAVED: Mutex<Option<Server>> = Mutex::new(None);

fn file() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config/copilot-hive/ntfy.json"))
}

fn saved() -> Option<Server> {
    let mut g = SAVED.lock().ok()?;
    if g.is_none() {
        let text = std::fs::read_to_string(file()?).ok()?;
        *g = serde_json::from_str(&text).ok();
    }
    g.clone()
}

/// Topic URL to publish to: the configured `ntfy_url`, else the app's own server.
pub fn url() -> Option<String> {
    if let Some(u) = crate::config::ntfy_url() {
        return Some(u.to_string());
    }
    saved().map(|s| format!("http://localhost:{PORT}/{}", s.topic))
}

fn run(cmd: &mut Command) -> Result<String> {
    let out = cmd.stdin(Stdio::null()).output()?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn lan_host() -> String {
    ["en0", "en1"]
        .iter()
        .find_map(|i| run(Command::new("ipconfig").args(["getifaddr", i])).ok())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "localhost".into())
}

fn random_topic() -> String {
    use std::hash::{BuildHasher, Hasher};
    let n = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    format!("hive-{n:016x}")
}

/// Starts (or reuses) the docker container, waits until it answers and remembers the topic.
/// Blocking: the first run pulls the image.
pub fn setup() -> Result<Server> {
    run(Command::new("docker").arg("info")).context("docker is not available or not running")?;
    let server = saved().unwrap_or_else(|| Server {
        base: format!("http://{}:{PORT}", lan_host()),
        topic: random_topic(),
    });
    let exists = run(Command::new("docker").args([
        "ps",
        "-a",
        "--filter",
        &format!("name=^{CONTAINER}$"),
        "--format",
        "{{.Names}}",
    ]))?;
    if exists.is_empty() {
        run(Command::new("docker").args([
            "run",
            "-d",
            "--name",
            CONTAINER,
            "--restart",
            "unless-stopped",
            "-p",
            &format!("{PORT}:80"),
            "-e",
            &format!("NTFY_BASE_URL={}", server.base),
            "-e",
            "NTFY_UPSTREAM_BASE_URL=https://ntfy.sh",
            IMAGE,
            "serve",
        ]))
        .context("cannot start the ntfy container")?;
    } else {
        run(Command::new("docker").args(["start", CONTAINER]))?;
    }
    let health = format!("http://localhost:{PORT}/v1/health");
    let ready = (0..30).any(|_| {
        std::thread::sleep(std::time::Duration::from_secs(1));
        run(Command::new("curl").args(["-fs", "-m", "2", &health])).is_ok()
    });
    if !ready {
        bail!("the ntfy server did not become ready");
    }
    if let Some(f) = file() {
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        std::fs::write(&f, serde_json::to_string(&server)?).context("cannot save ntfy.json")?;
    }
    if let Ok(mut g) = SAVED.lock() {
        *g = Some(server.clone());
    }
    Ok(server)
}

/// Fire-and-forget: publishes `text` to the topic. Errors are ignored on purpose.
pub fn publish(url: &str, text: &str) {
    let mut cmd = tokio::process::Command::new("curl");
    cmd.args(["-fsS", "-m", "10", "-H", "Title: Copilot Hive", "-d"])
        .arg(text)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(mut child) = cmd.spawn() {
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
    }
}
