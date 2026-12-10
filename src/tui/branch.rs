//! Branch picker for the Git view (`b`): fuzzy-switch to a local or remote branch, or create one.
use super::multi::fuzzy;
use super::settings::tr;
use super::theme::*;
use super::widgets::{block, centered, trunc};
use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Padding, Paragraph};
use std::path::Path;
use std::process::Command;

const ROWS: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Branch {
    pub(super) name: String,
    pub(super) current: bool,
    /// Exists only as a remote-tracking branch: switching creates a local tracking branch.
    pub(super) remote_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Switch(String),
    Create(String),
}

pub(super) enum Action {
    None,
    Close,
    Pick(Choice),
}

#[derive(Clone, Copy)]
enum Row {
    Existing(usize),
    Create,
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg: Vec<&str> = err
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        Err(msg.into_iter().take(3).collect::<Vec<_>>().join(" "))
    }
}

/// Local branches (current first, then alphabetical) followed by remote-only ones.
pub(super) fn list_blocking(root: &Path) -> Result<Vec<Branch>, String> {
    let out = git(
        root,
        &[
            "for-each-ref",
            "--format=%(HEAD)|%(refname)",
            "refs/heads",
            "refs/remotes",
        ],
    )?;
    let mut local = vec![];
    let mut remote: Vec<String> = vec![];
    for line in out.lines() {
        let Some((head, name)) = line.split_once('|') else {
            continue;
        };
        if let Some(n) = name.strip_prefix("refs/heads/") {
            local.push(Branch {
                name: n.to_string(),
                current: head == "*",
                remote_only: false,
            });
        } else if let Some(r) = name.strip_prefix("refs/remotes/")
            && let Some((_, n)) = r.split_once('/')
            && n != "HEAD"
        {
            remote.push(n.to_string());
        }
    }
    local.sort_by(|a, b| b.current.cmp(&a.current).then_with(|| a.name.cmp(&b.name)));
    remote.sort();
    remote.dedup();
    for n in remote {
        if !local.iter().any(|b| b.name == n) {
            local.push(Branch {
                name: n,
                current: false,
                remote_only: true,
            });
        }
    }
    Ok(local)
}

/// Switches to `name`, creating it from the current HEAD when `create` is set.
/// Git itself refuses when local changes would be overwritten; its message is returned.
pub(super) fn switch_blocking(root: &Path, name: &str, create: bool) -> Result<(), String> {
    if create {
        git(root, &["check-ref-format", "--branch", name]).map_err(|_| {
            tr_fmt!(
                "nombre de rama no válido: {}",
                "invalid branch name: {}",
                name
            )
        })?;
        git(root, &["switch", "-c", name]).map(|_| ())
    } else {
        git(root, &["switch", name]).map(|_| ())
    }
}

pub(super) struct Picker {
    branches: Vec<Branch>,
    query: String,
    vis: Vec<Row>,
    sel: usize,
    loading: bool,
    busy: bool,
    error: Option<String>,
}

impl Picker {
    pub(super) fn new() -> Self {
        Picker {
            branches: vec![],
            query: String::new(),
            vis: vec![],
            sel: 0,
            loading: true,
            busy: false,
            error: None,
        }
    }

    pub(super) fn on_branches(&mut self, res: Result<Vec<Branch>, String>) {
        self.loading = false;
        match res {
            Ok(b) => {
                self.branches = b;
                self.refilter();
            }
            Err(e) => self.error = Some(e),
        }
    }

    pub(super) fn on_switched(&mut self, res: Result<(), String>) -> bool {
        self.busy = false;
        match res {
            Ok(()) => true,
            Err(e) => {
                self.error = Some(e);
                false
            }
        }
    }

    fn refilter(&mut self) {
        let q = self.query.trim();
        let mut hits: Vec<(i32, usize)> = self
            .branches
            .iter()
            .enumerate()
            .filter_map(|(i, b)| fuzzy(q, &b.name).map(|s| (s, i)))
            .collect();
        hits.sort_by_key(|&(s, i)| (std::cmp::Reverse(s), i));
        self.vis = hits.into_iter().map(|(_, i)| Row::Existing(i)).collect();
        if !q.is_empty() && !self.branches.iter().any(|b| b.name == q) {
            self.vis.push(Row::Create);
        }
        self.sel = 0;
    }

    pub(super) fn on_key(&mut self, code: KeyCode) -> Action {
        if self.busy {
            return Action::None;
        }
        let last = self.vis.len().saturating_sub(1);
        match code {
            KeyCode::Esc if !self.query.is_empty() => {
                self.query.clear();
                self.error = None;
                self.refilter();
            }
            KeyCode::Esc => return Action::Close,
            KeyCode::Enter => match self.vis.get(self.sel).copied() {
                Some(Row::Existing(i)) => {
                    let b = &self.branches[i];
                    if !b.current {
                        self.busy = true;
                        self.error = None;
                        return Action::Pick(Choice::Switch(b.name.clone()));
                    }
                }
                Some(Row::Create) => {
                    self.busy = true;
                    self.error = None;
                    return Action::Pick(Choice::Create(self.query.trim().to_string()));
                }
                None => {}
            },
            KeyCode::Up | KeyCode::BackTab => self.sel = self.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => self.sel = (self.sel + 1).min(last),
            KeyCode::PageUp => self.sel = self.sel.saturating_sub(ROWS),
            KeyCode::PageDown => self.sel = (self.sel + ROWS).min(last),
            KeyCode::Backspace => {
                self.query.pop();
                self.error = None;
                self.refilter();
            }
            KeyCode::Char(c) => {
                self.query.push(c);
                self.error = None;
                self.refilter();
            }
            _ => {}
        }
        Action::None
    }

    pub(super) fn draw(&self, f: &mut Frame, area: Rect) {
        let h = (ROWS as u16 + 5).min(area.height.saturating_sub(2));
        let rows = h.saturating_sub(5).max(1) as usize;
        let r = centered(area, area.width.min(70), h);
        let w = r.width.saturating_sub(4) as usize;
        let off = self
            .sel
            .saturating_sub(rows - 1)
            .min(self.vis.len().saturating_sub(rows));
        let mut lines: Vec<Line<'static>> = self
            .vis
            .iter()
            .enumerate()
            .skip(off)
            .take(rows)
            .map(|(i, row)| {
                let (text, tag) = match *row {
                    Row::Existing(b) => {
                        let b = &self.branches[b];
                        let tag = if b.current {
                            tr("actual", "current")
                        } else if b.remote_only {
                            "remote"
                        } else {
                            ""
                        };
                        (trunc(&b.name, w.saturating_sub(12)), tag.to_string())
                    }
                    Row::Create => (
                        tr_fmt!(
                            "＋ crear «{}» desde HEAD",
                            "＋ create “{}” from HEAD",
                            trunc(self.query.trim(), w.saturating_sub(24))
                        ),
                        String::new(),
                    ),
                };
                let on = i == self.sel;
                let st = if on {
                    bold(c_bg()).bg(c_accent())
                } else if matches!(row, Row::Create) {
                    bold(c_ok())
                } else {
                    fg(c_fg())
                };
                let pad = w.saturating_sub(2 + text.chars().count() + tag.chars().count());
                Line::from(vec![
                    Span::styled(if on { "▶ " } else { "  " }, st),
                    Span::styled(format!("{text}{}{tag}", " ".repeat(pad)), st),
                ])
            })
            .collect();
        if lines.is_empty() {
            lines.push(Line::styled(
                if self.loading {
                    tr("cargando ramas…", "loading branches…")
                } else {
                    tr("(sin coincidencias)", "(no matches)")
                },
                fg(c_dim()),
            ));
        }
        while lines.len() < rows {
            lines.push(Line::default());
        }
        lines.push(match (&self.error, self.busy) {
            (_, true) => Line::styled(
                tr("cambiando de rama…", "switching branch…"),
                fg(c_running()),
            ),
            (Some(e), _) => Line::styled(trunc(e, w), bold(c_error())),
            _ => Line::default(),
        });
        lines.push(Line::from(vec![
            Span::styled(tr("rama: ", "branch: "), bold(c_accent())),
            Span::styled(format!("{}▏", self.query), fg(c_fg())),
        ]));
        lines.push(Line::styled(
            tr(
                "Enter cambiar/crear · ↑↓ mover · Esc limpiar/cerrar",
                "Enter switch/create · ↑↓ move · Esc clear/close",
            ),
            fg(c_dim()),
        ));
        f.render_widget(Clear, r);
        f.render_widget(
            Paragraph::new(lines).block(
                block(
                    Line::styled(tr(" Ramas ", " Branches "), bold(c_accent())),
                    c_accent(),
                )
                .padding(Padding::horizontal(1)),
            ),
            r,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn lists_switches_and_creates_branches() {
        let dir = std::env::temp_dir().join(format!("hive-branch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        sh(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("f"), "x").unwrap();
        sh(&dir, &["add", "."]);
        sh(&dir, &["commit", "-q", "-m", "init"]);
        sh(&dir, &["branch", "dev"]);

        let list = list_blocking(&dir).unwrap();
        let names: Vec<_> = list.iter().map(|b| (b.name.as_str(), b.current)).collect();
        assert_eq!(names, [("main", true), ("dev", false)]);

        let mut p = Picker::new();
        p.on_branches(Ok(list));
        for c in "dev".chars() {
            p.on_key(KeyCode::Char(c));
        }
        let Action::Pick(Choice::Switch(n)) = p.on_key(KeyCode::Enter) else {
            panic!("expected switch");
        };
        switch_blocking(&dir, &n, false).unwrap();
        assert!(
            list_blocking(&dir)
                .unwrap()
                .iter()
                .any(|b| b.name == "dev" && b.current)
        );

        // A name that matches nothing offers creation, which git validates.
        let mut p = Picker::new();
        p.on_branches(list_blocking(&dir));
        for c in "feature/x".chars() {
            p.on_key(KeyCode::Char(c));
        }
        let Action::Pick(Choice::Create(n)) = p.on_key(KeyCode::Enter) else {
            panic!("expected create");
        };
        switch_blocking(&dir, &n, true).unwrap();
        assert!(switch_blocking(&dir, "bad name", true).is_err());
        assert!(
            list_blocking(&dir)
                .unwrap()
                .iter()
                .any(|b| b.name == "feature/x" && b.current)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dirty_conflicting_switch_reports_git_error() {
        let dir = std::env::temp_dir().join(format!("hive-branch-dirty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        sh(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("f"), "1").unwrap();
        sh(&dir, &["add", "."]);
        sh(&dir, &["commit", "-q", "-m", "a"]);
        sh(&dir, &["switch", "-q", "-c", "dev"]);
        std::fs::write(dir.join("f"), "2").unwrap();
        sh(&dir, &["commit", "-qam", "b"]);
        sh(&dir, &["switch", "-q", "main"]);
        std::fs::write(dir.join("f"), "dirty").unwrap();
        let err = switch_blocking(&dir, "dev", false).unwrap_err();
        assert!(
            err.contains("overwritten") || err.contains("local changes"),
            "{err}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
