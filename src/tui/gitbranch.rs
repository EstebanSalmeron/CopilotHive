//! Current git branch of a project folder, read from `.git/HEAD` (no `git` process).
use std::path::{Path, PathBuf};

/// Branch name, or the short commit hash when HEAD is detached; `None` outside a repository.
pub(super) fn current(cwd: &str) -> Option<String> {
    if cwd.is_empty() {
        return None;
    }
    let head = git_dir(Path::new(cwd))?.join("HEAD");
    parse_head(&std::fs::read_to_string(head).ok()?)
}

/// Walks up from `start` to the first `.git`; a `.git` file (worktree/submodule) points to the real dir.
fn git_dir(start: &Path) -> Option<PathBuf> {
    for dir in start.ancestors() {
        let g = dir.join(".git");
        if g.is_dir() {
            return Some(g);
        }
        if g.is_file() {
            let text = std::fs::read_to_string(&g).ok()?;
            let target = text.trim().strip_prefix("gitdir:")?.trim();
            return Some(dir.join(target));
        }
    }
    None
}

fn parse_head(head: &str) -> Option<String> {
    let head = head.trim();
    match head.strip_prefix("ref: ") {
        Some(r) => Some(r.strip_prefix("refs/heads/").unwrap_or(r).to_string()),
        None if head.len() >= 7 => Some(format!("{}…", &head[..7])),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_branch_and_detached_head() {
        assert_eq!(
            parse_head("ref: refs/heads/feature/x\n").as_deref(),
            Some("feature/x")
        );
        assert_eq!(
            parse_head("0123456789abcdef\n").as_deref(),
            Some("0123456…")
        );
        assert_eq!(parse_head(""), None);
    }

    #[test]
    fn reads_repo_and_worktree_file() {
        let base = std::env::temp_dir().join(format!("hive-gb-{}", std::process::id()));
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let wt = base.join("wt");
        std::fs::create_dir_all(wt.join("sub")).unwrap();
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: {}\n", repo.join(".git").display()),
        )
        .unwrap();
        assert_eq!(current(repo.to_str().unwrap()).as_deref(), Some("main"));
        assert_eq!(
            current(wt.join("sub").to_str().unwrap()).as_deref(),
            Some("main")
        );
        assert_eq!(current(base.to_str().unwrap()), None);
        let _ = std::fs::remove_dir_all(&base);
    }
}
