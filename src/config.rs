//! Project list from a TOML file: `[[projects]]` with `name`, `path` and optional
//! `group`, `allow_all`, `model`, `db-name` and `[projects.agent_models]` (see docs/config.example.toml).
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Deserialize)]
pub struct Project {
    pub name: String,
    pub path: PathBuf,
    /// Optional group: the tab bar shows one group at a time (`{`/`}` switch group).
    pub group: Option<String>,
    /// Start the session with ACP `allow_all` on (dangerous; off by default).
    #[serde(default)]
    pub allow_all: bool,
    /// Model applied at startup through `session/set_config_option`.
    pub model: Option<String>,
    /// Mandatory subagent models, written to the Copilot user settings at startup.
    #[serde(default)]
    pub agent_models: BTreeMap<String, String>,
    /// Database name prefilled when adding a DB connection for this project.
    #[serde(rename = "db-name", alias = "db_name")]
    pub db_name: Option<String>,
    /// Key holding the DB user in the `secret-command` output; `{env}` expands to dev/test/prod.
    #[serde(rename = "db-user-key")]
    pub db_user_key: Option<String>,
    /// Key holding the DB password in the `secret-command` output; same `{env}` placeholder.
    #[serde(rename = "db-password-key")]
    pub db_password_key: Option<String>,
    /// Shell command printing a JSON object with those keys (`{env}` allowed), run on first use
    /// and when the database rejects the stored credentials.
    #[serde(rename = "secret-command")]
    pub secret_command: Option<String>,
}

#[derive(Deserialize)]
struct Config {
    /// Start only the focused tab's session; the others start when first shown (default false).
    #[serde(default)]
    lazy_start: bool,
    /// ntfy topic URL (e.g. `https://ntfy.sh/my-private-topic`); enables the per-tab `N` push toggle.
    ntfy_url: Option<String>,
    /// Defaults for every project that does not set its own (see `Project`).
    #[serde(rename = "db-user-key")]
    db_user_key: Option<String>,
    #[serde(rename = "db-password-key")]
    db_password_key: Option<String>,
    #[serde(rename = "secret-command")]
    secret_command: Option<String>,
    projects: Vec<Project>,
}

static NTFY_URL: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Configured ntfy topic URL, if any.
pub fn ntfy_url() -> Option<&'static str> {
    NTFY_URL.get().and_then(|u| u.as_deref())
}

pub fn default_path() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".config/copilot-hive/projects.toml"))
}

pub fn parse(text: &str) -> Result<(Vec<Project>, bool)> {
    let c: Config = toml::from_str(text).context("invalid projects config")?;
    if c.projects.is_empty() {
        bail!("config has no projects");
    }
    let _ = NTFY_URL.set(c.ntfy_url.filter(|u| !u.trim().is_empty()));
    let mut projects = c.projects;
    for p in &mut projects {
        p.db_user_key = p.db_user_key.take().or_else(|| c.db_user_key.clone());
        p.db_password_key = p
            .db_password_key
            .take()
            .or_else(|| c.db_password_key.clone());
        p.secret_command = p.secret_command.take().or_else(|| c.secret_command.clone());
    }
    Ok((projects, c.lazy_start))
}

/// Adds the current directory as a project unless a configured one already points to it.
/// Returns the index of that project.
pub fn add_cwd(projects: &mut Vec<Project>) -> Result<usize> {
    let cwd = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .context("cannot resolve current directory")?;
    if let Some(i) = projects
        .iter()
        .position(|p| std::fs::canonicalize(&p.path).is_ok_and(|x| x == cwd))
    {
        return Ok(i);
    }
    let name = cwd
        .file_name()
        .map_or_else(|| "cwd".into(), |n| n.to_string_lossy().into_owned());
    projects.push(Project {
        name,
        path: cwd,
        group: None,
        allow_all: false,
        model: None,
        agent_models: BTreeMap::new(),
        db_name: None,
        db_user_key: None,
        db_password_key: None,
        secret_command: None,
    });
    Ok(projects.len() - 1)
}

pub fn load(path: &std::path::Path) -> Result<(Vec<Project>, bool)> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("cannot read config {}", path.display()))?;
    parse(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_projects_and_rejects_empty() {
        let (p, _) = parse("[[projects]]\nname = \"a\"\npath = \"/x\"\n").unwrap();
        assert_eq!((p[0].name.as_str(), p[0].path.to_str()), ("a", Some("/x")));
        assert!(parse("projects = []").is_err());
        assert!(parse("[[projects]]\nname = \"a\"").is_err());
    }

    #[test]
    fn parses_optional_safety_and_model_fields() {
        let (p, _) = parse("[[projects]]\nname=\"a\"\npath=\"/x\"\nallow_all=true\nmodel=\"m\"\n[projects.agent_models]\nexplore=\"h\"\n").unwrap();
        assert!(p[0].allow_all);
        assert_eq!(p[0].model.as_deref(), Some("m"));
        assert_eq!(p[0].agent_models["explore"], "h");
        let (p, _) = parse("[[projects]]\nname=\"a\"\npath=\"/x\"").unwrap();
        assert!(!p[0].allow_all && p[0].model.is_none() && p[0].agent_models.is_empty());
    }

    #[test]
    fn parses_optional_db_name() {
        let (p, _) = parse("[[projects]]\nname=\"a\"\npath=\"/x\"\ndb-name=\"styles\"\n[[projects]]\nname=\"b\"\npath=\"/y\"\ndb_name=\"orders\"\n[[projects]]\nname=\"c\"\npath=\"/z\"").unwrap();
        assert_eq!(p[0].db_name.as_deref(), Some("styles"));
        assert_eq!(p[1].db_name.as_deref(), Some("orders"));
        assert!(p[2].db_name.is_none());
    }

    #[test]
    fn parses_secret_settings() {
        let (p, _) = parse("[[projects]]\nname=\"a\"\npath=\"/x\"\ndb-user-key=\"u-{env}\"\ndb-password-key=\"p-{env}\"\nsecret-command=\"get {env}\"").unwrap();
        assert_eq!(p[0].db_user_key.as_deref(), Some("u-{env}"));
        assert_eq!(p[0].secret_command.as_deref(), Some("get {env}"));
    }

    #[test]
    fn top_level_secret_settings_are_defaults_for_projects() {
        let (p, _) = parse("db-user-key=\"u-{env}\"\nsecret-command=\"s\"\n[[projects]]\nname=\"a\"\npath=\"/x\"\n[[projects]]\nname=\"b\"\npath=\"/y\"\ndb-user-key=\"own\"").unwrap();
        assert_eq!(p[0].db_user_key.as_deref(), Some("u-{env}"));
        assert_eq!(p[1].db_user_key.as_deref(), Some("own"));
        assert!(p[0].secret_command.is_some() && p[1].secret_command.is_some());
        assert!(p[0].db_password_key.is_none());
    }

    #[test]
    fn lazy_start_defaults_to_false() {
        assert!(!parse("[[projects]]\nname=\"a\"\npath=\"/x\"").unwrap().1);
        assert!(
            parse("lazy_start = true\n[[projects]]\nname=\"a\"\npath=\"/x\"")
                .unwrap()
                .1
        );
    }

    #[test]
    fn add_cwd_appends_once() {
        let mut p = vec![];
        assert_eq!(add_cwd(&mut p).unwrap(), 0);
        assert_eq!(add_cwd(&mut p).unwrap(), 0);
        assert_eq!(p.len(), 1);
    }

    #[test]
    fn parses_optional_group() {
        let (p, _) = parse("[[projects]]\nname=\"a\"\npath=\"/x\"\ngroup=\"Core\"\n[[projects]]\nname=\"b\"\npath=\"/y\"").unwrap();
        assert_eq!(p[0].group.as_deref(), Some("Core"));
        assert!(p[1].group.is_none());
    }

    #[test]
    fn rejects_empty_and_malformed_toml() {
        assert!(parse("").is_err());
        assert!(parse("[[projects").is_err());
    }
}
