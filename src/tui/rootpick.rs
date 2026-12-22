//! Small chooser for which project of a multi-project session the code browser (`c`) or the
//! pull request view (`P`) works on.
use super::settings::tr;
use super::theme::*;
use super::widgets::{block, centered};
use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Padding, Paragraph};
use std::path::PathBuf;

pub(super) enum Action {
    None,
    Close,
    Pick(PathBuf),
    /// Every project of the session (pull requests only).
    All,
}

pub(super) struct RootPicker {
    /// `None` is the "all projects" entry.
    items: Vec<Option<PathBuf>>,
    sel: usize,
    pr: bool,
}

fn label(p: &std::path::Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

impl RootPicker {
    pub(super) fn new(dirs: Vec<PathBuf>) -> Self {
        Self {
            items: dirs.into_iter().map(Some).collect(),
            sel: 0,
            pr: false,
        }
    }

    /// Picker for the pull request view: "all projects" comes first.
    pub(super) fn for_prs(dirs: Vec<PathBuf>) -> Self {
        let items = std::iter::once(None)
            .chain(dirs.into_iter().map(Some))
            .collect();
        Self {
            items,
            sel: 0,
            pr: true,
        }
    }

    pub(super) fn is_pr(&self) -> bool {
        self.pr
    }

    fn pick(&self, i: usize) -> Option<Action> {
        self.items
            .get(i)
            .map(|it| it.clone().map_or(Action::All, Action::Pick))
    }

    pub(super) fn on_key(&mut self, code: KeyCode) -> Action {
        let last = self.items.len().saturating_sub(1);
        match code {
            KeyCode::Esc | KeyCode::Char('q') => Action::Close,
            KeyCode::Up | KeyCode::Char('k') => {
                self.sel = self.sel.saturating_sub(1);
                Action::None
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                self.sel = (self.sel + 1).min(last);
                Action::None
            }
            KeyCode::Char(c @ '1'..='9') => {
                self.pick(c as usize - '1' as usize).unwrap_or(Action::None)
            }
            KeyCode::Enter => self.pick(self.sel).unwrap_or(Action::Close),
            _ => Action::None,
        }
    }

    pub(super) fn draw(&self, f: &mut Frame, area: Rect) {
        let h = (self.items.len() as u16 + 4).min(area.height);
        let r = centered(area, area.width.min(70), h);
        let mut lines: Vec<Line<'static>> = self
            .items
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let on = i == self.sel;
                let st = if on {
                    bold(c_bg()).bg(c_accent())
                } else {
                    bold(c_fg())
                };
                let (name, path) = match d {
                    Some(d) => (label(d), format!("  {}", d.display())),
                    None => (
                        tr("Todos los proyectos", "All projects").to_string(),
                        String::new(),
                    ),
                };
                Line::from(vec![
                    Span::styled(if on { "▶ " } else { "  " }, st),
                    Span::styled(format!("{} ", i + 1), st),
                    Span::styled(name, st),
                    Span::styled(path, fg(c_dim())),
                ])
            })
            .collect();
        lines.push(Line::default());
        lines.push(Line::styled(
            tr(
                "Enter/1-9 elegir · ↑↓ mover · Esc cerrar",
                "Enter/1-9 pick · ↑↓ move · Esc close",
            ),
            fg(c_dim()),
        ));
        f.render_widget(Clear, r);
        f.render_widget(
            Paragraph::new(lines).block(
                block(
                    Line::styled(
                        match self.pr {
                            true => tr(" ¿Proyecto de los PRs? ", " Project for pull requests "),
                            false => tr(" ¿Proyecto a explorar? ", " Project to browse "),
                        },
                        bold(c_accent()),
                    ),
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
    fn picks_by_number_and_enter() {
        let mut p = RootPicker::new(vec!["/a".into(), "/b".into()]);
        assert!(
            matches!(p.on_key(KeyCode::Char('2')), Action::Pick(d) if d.as_path() == std::path::Path::new("/b"))
        );
        p.on_key(KeyCode::Down);
        assert!(
            matches!(p.on_key(KeyCode::Enter), Action::Pick(d) if d.as_path() == std::path::Path::new("/b"))
        );
        assert!(matches!(p.on_key(KeyCode::Esc), Action::Close));
    }
}
