//! Fuzzy file finder (Ctrl+P): searches the files of every folder in the session.
use super::code::SKIP_DIRS;
use super::multi::fuzzy;
use super::settings::tr;
use super::theme::*;
use super::widgets::{block, centered, trunc};
use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Padding, Paragraph};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

const MAX_FILES: usize = 20_000;
const ROWS: usize = 12;

struct File {
    root: PathBuf,
    path: PathBuf,
    display: String,
    name: String,
}

pub(super) enum Action {
    None,
    Close,
    /// `(project root, file)`
    Open(PathBuf, PathBuf),
}

pub(super) struct Finder {
    files: Vec<File>,
    rx: Option<Receiver<Vec<File>>>,
    query: String,
    vis: Vec<usize>,
    sel: usize,
}

fn walk(roots: &[PathBuf]) -> Vec<File> {
    let multi = roots.len() > 1;
    let mut out = vec![];
    for root in roots {
        let tag = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_dir() {
                    if !name.starts_with('.') && !SKIP_DIRS.contains(&name.as_str()) {
                        stack.push(e.path());
                    }
                } else if ft.is_file() && !name.starts_with('.') && out.len() < MAX_FILES {
                    let path = e.path();
                    let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy();
                    let display = if multi {
                        format!("{tag}/{rel}")
                    } else {
                        rel.into_owned()
                    };
                    out.push(File {
                        root: root.clone(),
                        path,
                        display,
                        name,
                    });
                }
            }
        }
    }
    out.sort_by(|a, b| a.display.cmp(&b.display));
    out
}

/// Keeps the tail of `s` (the folders closest to the file), cutting the start with `…`.
fn head_trunc(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n <= w {
        return s.to_string();
    }
    let tail: String = s.chars().skip(n - (w - 1)).collect();
    format!("…{tail}")
}

impl Finder {
    pub(super) fn new(roots: Vec<PathBuf>) -> Self {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(walk(&roots));
        });
        Finder {
            files: vec![],
            rx: Some(rx),
            query: String::new(),
            vis: vec![],
            sel: 0,
        }
    }

    pub(super) fn loading(&self) -> bool {
        self.rx.is_some()
    }

    fn poll(&mut self) {
        if let Some(rx) = &self.rx
            && let Ok(files) = rx.try_recv()
        {
            self.files = files;
            self.rx = None;
            self.refilter();
        }
    }

    fn refilter(&mut self) {
        let q = self.query.as_str();
        let mut hits: Vec<(i32, usize)> = self
            .files
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                // A match in the file name outranks one spread over the path.
                let by_name = fuzzy(q, &f.name).map(|s| s + 1000);
                by_name.or_else(|| fuzzy(q, &f.display)).map(|s| (s, i))
            })
            .collect();
        hits.sort_by_key(|&(s, _)| std::cmp::Reverse(s));
        self.vis = hits.into_iter().map(|(_, i)| i).collect();
        self.sel = 0;
    }

    pub(super) fn on_key(&mut self, code: KeyCode) -> Action {
        let last = self.vis.len().saturating_sub(1);
        match code {
            KeyCode::Esc if !self.query.is_empty() => {
                self.query.clear();
                self.refilter();
            }
            KeyCode::Esc => return Action::Close,
            KeyCode::Enter => {
                if let Some(f) = self.vis.get(self.sel).map(|&i| &self.files[i]) {
                    return Action::Open(f.root.clone(), f.path.clone());
                }
            }
            KeyCode::Up | KeyCode::BackTab => self.sel = self.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => self.sel = (self.sel + 1).min(last),
            KeyCode::PageUp => self.sel = self.sel.saturating_sub(ROWS),
            KeyCode::PageDown => self.sel = (self.sel + ROWS).min(last),
            KeyCode::Backspace => {
                self.query.pop();
                self.refilter();
            }
            KeyCode::Char(c) => {
                self.query.push(c);
                self.refilter();
            }
            _ => {}
        }
        Action::None
    }

    pub(super) fn draw(&mut self, f: &mut Frame, area: Rect) {
        self.poll();
        let h = (ROWS as u16 + 4).min(area.height.saturating_sub(2));
        let rows = h.saturating_sub(4) as usize;
        let r = centered(area, area.width.min(90), h);
        let w = r.width.saturating_sub(4) as usize;
        let off = self
            .sel
            .saturating_sub(rows.saturating_sub(1))
            .min(self.vis.len().saturating_sub(rows));
        let mut lines: Vec<Line<'static>> = self
            .vis
            .iter()
            .enumerate()
            .skip(off)
            .take(rows)
            .map(|(row, &i)| {
                let file = &self.files[i];
                let name = trunc(&file.name, w.saturating_sub(2));
                let dir = file
                    .display
                    .strip_suffix(file.name.as_str())
                    .unwrap_or("")
                    .trim_end_matches('/');
                let room = w.saturating_sub(name.chars().count() + 4);
                let dir = if room >= 4 {
                    head_trunc(dir, room)
                } else {
                    String::new()
                };
                let on = row == self.sel;
                let (name_st, dir_st) = if on {
                    (bold(c_bg()).bg(c_accent()), fg(c_bg()).bg(c_accent()))
                } else {
                    (bold(c_fg()), fg(c_dim()))
                };
                Line::from(vec![
                    Span::styled(if on { "▶ " } else { "  " }, name_st),
                    Span::styled(name, name_st),
                    Span::styled(
                        if dir.is_empty() {
                            String::new()
                        } else {
                            format!("  {dir}")
                        },
                        dir_st,
                    ),
                ])
            })
            .collect();
        if lines.is_empty() {
            lines.push(Line::styled(
                if self.loading() {
                    tr("indexando archivos…", "indexing files…")
                } else {
                    tr("(sin coincidencias)", "(no matches)")
                },
                fg(c_dim()),
            ));
        }
        while lines.len() < rows.max(1) {
            lines.push(Line::default());
        }
        lines.push(Line::from(vec![
            Span::styled(tr("archivo: ", "file: "), bold(c_accent())),
            Span::styled(format!("{}▏", self.query), fg(c_fg())),
        ]));
        lines.push(Line::styled(
            tr(
                "Enter abrir en el visor de código · ↑↓ mover · Esc limpiar/cerrar",
                "Enter open in the code viewer · ↑↓ move · Esc clear/close",
            ),
            fg(c_dim()),
        ));
        f.render_widget(Clear, r);
        f.render_widget(
            Paragraph::new(lines).block(
                block(
                    Line::styled(tr(" Ir a archivo ", " Go to file "), bold(c_accent())),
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

    #[test]
    fn long_paths_keep_their_tail() {
        assert_eq!(head_trunc("a/b/c/d", 20), "a/b/c/d");
        assert_eq!(head_trunc("aaaa/bbbb/cccc", 8), "…bb/cccc");
    }

    #[test]
    fn walks_all_roots_skips_junk_and_prefers_file_name_matches() {
        let base = std::env::temp_dir().join(format!("hive-finder-{}", std::process::id()));
        let (a, b) = (base.join("alpha"), base.join("beta"));
        for d in [a.join("src"), a.join("target"), b.join("src")] {
            std::fs::create_dir_all(d).unwrap();
        }
        for f in [
            a.join("src/main.rs"),
            a.join("target/main.rs"),
            b.join("src/mainframe_notes.txt"),
        ] {
            std::fs::write(f, "x").unwrap();
        }
        let mut fi = Finder::new(vec![a.clone(), b.clone()]);
        while fi.loading() {
            fi.poll();
        }
        let shown: Vec<_> = fi.files.iter().map(|f| f.display.as_str()).collect();
        assert!(
            shown.contains(&"alpha/src/main.rs") && shown.contains(&"beta/src/mainframe_notes.txt")
        );
        assert!(!shown.iter().any(|d| d.contains("target")));
        for c in "main".chars() {
            fi.on_key(KeyCode::Char(c));
        }
        let Action::Open(root, path) = fi.on_key(KeyCode::Enter) else {
            panic!("expected open");
        };
        assert_eq!((root.as_path(), path), (a.as_path(), a.join("src/main.rs")));
        assert!(matches!(fi.on_key(KeyCode::Esc), Action::None));
        assert!(matches!(fi.on_key(KeyCode::Esc), Action::Close));
        std::fs::remove_dir_all(&base).unwrap();
    }
}
