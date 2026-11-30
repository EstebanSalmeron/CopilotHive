use serde_json::Value;
use std::process::Command;

const API: &str = "https://api.github.com/repos/EstebanSalmeron/CopilotHive/releases/latest";

fn parse(v: &str) -> Option<Vec<u64>> {
    v.trim_start_matches('v')
        .split('.')
        .map(|p| p.parse().ok())
        .collect()
}

/// Returns the latest release tag if it is newer than this build.
/// Uses `curl` to avoid an HTTP/TLS dependency; any failure means "no news".
pub fn newer_release() -> Option<String> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "5",
            "-H",
            "User-Agent: copilot-hive",
            API,
        ])
        .output()
        .ok()?;
    let tag = serde_json::from_slice::<Value>(&out.stdout).ok()?["tag_name"]
        .as_str()?
        .to_string();
    (parse(&tag)? > parse(env!("CARGO_PKG_VERSION"))?).then_some(tag)
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn compares_numerically() {
        assert!(parse("v0.10.0") > parse("0.9.9"));
        assert!(parse("v0.1.0") <= parse("0.1.0"));
    }
}
