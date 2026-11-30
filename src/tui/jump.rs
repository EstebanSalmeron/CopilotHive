//! Fuzzy project switcher (`/`): type to filter the open tabs and jump to one.
use super::multi::fuzzy;
use super::settings::tr;
use super::theme::*;
use super::widgets::{block, centered, trunc};
use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Clear, Padding, Paragraph};

/// What `Enter` does: switch to an open tab, or open a folder that only has past sessions.
#[derive(Clone)]
pub(super) enum Target {
    Tab(usize),
    Folder(String),
}

pub(super) struct Item {
    pub(super) target: Target,
    pub(super) name: String,
    pub(super) group: Option<String>,
}

pub(super) enum Action {
    None,
    Close,
    Go(Target),
}

pub(super) struct Jump {
    items: Vec<Item>,
    query: String,
    vis: Vec<usize>,
    sel: usize,
    recent: bool,
}

impl Jump {
    pub(super) fn new(items: Vec<Item>) -> Self {
        let mut j = Jump {
            items,
            query: String::new(),
            vis: vec![],
            sel: 0,
            recent: false,
        };
        j.refilter();
        j
    }

    /// Items must already be ordered most recent first; an empty query keeps that order.
    pub(super) fn recent(items: Vec<Item>) -> Self {
        let mut j = Self::new(items);
        j.recent = true;
        j
    }

    fn refilter(&mut self) {
        let mut hits: Vec<(i32, usize)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| {
                let hay = format!("{} {}", it.name, it.group.as_deref().unwrap_or(""));
                fuzzy(&self.query, &hay).map(|s| (s, i))
            })
            .collect();
        // Stable sort: ties keep tab order.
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
                if let Some(&i) = self.vis.get(self.sel) {
                    return Action::Go(self.items[i].target.clone());
                }
            }
            KeyCode::Up | KeyCode::BackTab => self.sel = self.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => self.sel = (self.sel + 1).min(last),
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

    pub(super) fn draw(&self, f: &mut Frame, area: Rect) {
        let h = (self.items.len() as u16 + 4).min(area.height.saturating_sub(2));
        let rows = h.saturating_sub(4) as usize;
        let r = centered(area, area.width.min(72), h);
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
                let it = &self.items[i];
                let group = it.group.as_deref().unwrap_or("");
                let name_w = w.saturating_sub(group.chars().count() + 3).max(8);
                let text = format!("{:<name_w$} {group}", trunc(&it.name, name_w));
                if row == self.sel {
                    Line::styled(format!("▶ {text}"), bold(c_bg()).bg(c_accent()))
                } else {
                    Line::styled(format!("  {text}"), fg(c_fg()))
                }
            })
            .collect();
        if self.vis.is_empty() {
            lines.push(Line::styled(
                tr("(sin coincidencias)", "(no matches)"),
                fg(c_dim()),
            ));
        }
        while lines.len() < rows.max(1) {
            lines.push(Line::default());
        }
        lines.push(Line::from(vec![
            ratatui::text::Span::styled(tr("ir a: ", "go to: "), bold(c_accent())),
            ratatui::text::Span::styled(format!("{}▏", self.query), fg(c_fg())),
        ]));
        lines.push(Line::styled(
            tr(
                "Enter abrir · ↺ = reanudar sesión pasada · ↑↓ mover · Esc limpiar/cerrar",
                "Enter open · ↺ = resume past session · ↑↓ move · Esc clear/close",
            ),
            fg(c_dim()),
        ));
        f.render_widget(Clear, r);
        f.render_widget(
            Paragraph::new(lines).block(
                block(
                    Line::styled(
                        if self.recent {
                            tr(" Proyectos recientes ", " Recent projects ")
                        } else {
                            tr(" Ir a proyecto ", " Jump to project ")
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

    fn jump() -> Jump {
        let it = |tab, n: &str| Item {
            target: Target::Tab(tab),
            name: n.into(),
            group: None,
        };
        Jump::new(vec![
            it(0, "sales-core"),
            it(1, "claims-bff"),
            it(2, "invoicing"),
        ])
    }

    #[test]
    fn filters_and_goes_to_best_match() {
        let mut j = jump();
        for c in "cbf".chars() {
            j.on_key(KeyCode::Char(c));
        }
        assert!(matches!(
            j.on_key(KeyCode::Enter),
            Action::Go(Target::Tab(1))
        ));
    }

    #[test]
    fn esc_clears_then_closes_and_no_match_does_nothing() {
        let mut j = jump();
        j.on_key(KeyCode::Char('z'));
        assert!(matches!(j.on_key(KeyCode::Enter), Action::None));
        assert!(matches!(j.on_key(KeyCode::Esc), Action::None));
        assert_eq!(j.vis.len(), 3);
        assert!(matches!(j.on_key(KeyCode::Esc), Action::Close));
    }
}
