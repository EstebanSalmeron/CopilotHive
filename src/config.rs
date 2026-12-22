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
    /// Vault key holding the DB user; `{env}` expands to dev/test/prod (e.g. `ai-postgres-{env}-instance-3-user`).
    #[serde(rename = "db-user-key")]
    pub db_user_key: Option<String>,
    /// Vault key holding the DB password; same `{env}` placeholder.
    #[serde(rename = "db-password-key")]
    pub db_password_key: Option<String>,
    /// Vault KV secret (UI URL) with those keys: one URL (`{env}` allowed) or a table per env.
    #[serde(rename = "vault-secret")]
    pub vault_secret: Option<VaultSecret>,
}

#[derive(Deserialize, Clone)]
#[serde(untagged)]
pub enum VaultSecret {
    One(String),
    PerEnv(BTreeMap<String, String>),
}

impl VaultSecret {
    pub fn url_for(&self, env: &str) -> Option<String> {
        match self {
            VaultSecret::One(u) => Some(u.replace("{env}", env)),
            VaultSecret::PerEnv(m) => m.get(env).cloned(),
        }
    }
}

#[derive(Deserialize)]
struct Config {
    /// Start only the focused tab's session; the others start when first shown (default false).
    #[serde(default)]
    lazy_start: bool,
    /// Defaults for every project that does not set its own (see `Project`).
    #[serde(rename = "db-user-key")]
    db_user_key: Option<String>,
    #[serde(rename = "db-password-key")]
    db_password_key: Option<String>,
    #[serde(rename = "vault-secret")]
    vault_secret: Option<VaultSecret>,
    projects: Vec<Project>,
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
    let mut projects = c.projects;
    for p in &mut projects {
        p.db_user_key = p.db_user_key.take().or_else(|| c.db_user_key.clone());
        p.db_password_key = p
            .db_password_key
            .take()
            .or_else(|| c.db_password_key.clone());
        p.vault_secret = p.vault_secret.take().or_else(|| c.vault_secret.clone());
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
        vault_secret: None,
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
    fn parses_vault_settings() {
        let (p, _) = parse("[[projects]]\nname=\"a\"\npath=\"/x\"\ndb-user-key=\"u-{env}\"\ndb-password-key=\"p-{env}\"\nvault-secret=\"https://v/ui/vault/secrets/M/kv/a%2F{env}/details\"\n[[projects]]\nname=\"b\"\npath=\"/y\"\n[projects.vault-secret]\ndev=\"d\"\ntest=\"t\"").unwrap();
        assert_eq!(p[0].db_user_key.as_deref(), Some("u-{env}"));
        let one = p[0].vault_secret.as_ref().unwrap();
        assert!(one.url_for("test").unwrap().contains("a%2Ftest"));
        let per = p[1].vault_secret.as_ref().unwrap();
        assert_eq!(per.url_for("dev").as_deref(), Some("d"));
        assert!(per.url_for("prod").is_none());
    }

    #[test]
    fn top_level_vault_settings_are_defaults_for_projects() {
        let (p, _) = parse("db-user-key=\"u-{env}\"\nvault-secret=\"s\"\n[[projects]]\nname=\"a\"\npath=\"/x\"\n[[projects]]\nname=\"b\"\npath=\"/y\"\ndb-user-key=\"own\"").unwrap();
        assert_eq!(p[0].db_user_key.as_deref(), Some("u-{env}"));
        assert_eq!(p[1].db_user_key.as_deref(), Some("own"));
        assert!(p[0].vault_secret.is_some() && p[1].vault_secret.is_some());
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
