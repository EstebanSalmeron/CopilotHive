//! Modal for ACP `elicitation/create` form requests (e.g. `ask_user` choices and text prompts).
use super::clipboard;
use super::input::Editor;
use super::markdown::wrap;
use super::settings::tr;
use super::theme::*;
use super::widgets::{block, centered, trunc};
use crate::acp::Elicit;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Padding, Paragraph};
use serde_json::{Map, Value};
use tokio::sync::oneshot;

pub(super) enum Action {
    None,
    Cancel,
    /// Accepted and sent; carries a short summary note for the transcript.
    Submit(String),
}

#[derive(Clone, Copy, PartialEq)]
enum TextKind {
    String,
    Integer,
    Number,
}

enum FieldKind {
    Choice {
        /// `(json value, display label)`
        options: Vec<(Value, String)>,
        sel: usize,
    },
    Text {
        editor: Editor,
        kind: TextKind,
    },
}

struct Field {
    key: String,
    label: String,
    required: bool,
    kind: FieldKind,
}

pub(super) struct Prompt {
    message: String,
    fields: Vec<Field>,
    focus: usize,
    error: Option<String>,
    reply: Option<oneshot::Sender<Option<Value>>>,
}

impl Prompt {
    pub(super) fn new(elicit: Elicit) -> Self {
        let message = elicit.params["message"]
            .as_str()
            .unwrap_or(tr("Pregunta del agente", "Agent question"))
            .to_string();
        let schema = &elicit.params["requestedSchema"];
        let required: Vec<&str> = schema["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let fields = schema["properties"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, prop)| parse_field(key, prop, required.contains(&key.as_str())))
            .collect();
        Self {
            message,
            fields,
            focus: 0,
            error: None,
            reply: Some(elicit.reply),
        }
    }

    /// Several fields: Tab/Shift+Tab move between them instead of switching project tabs.
    #[cfg(test)]
    pub(super) fn focus_idx(&self) -> usize {
        self.focus
    }

    pub(super) fn is_form(&self) -> bool {
        self.fields.len() > 1
    }

    pub(super) fn wants_text(&self) -> bool {
        matches!(
            self.fields.get(self.focus).map(|f| &f.kind),
            Some(FieldKind::Text { .. })
        )
    }

    pub(super) fn on_paste(&mut self, text: &str) -> bool {
        let Some(Field {
            kind: FieldKind::Text { editor, .. },
            ..
        }) = self.fields.get_mut(self.focus)
        else {
            return false;
        };
        let clean = clipboard::sanitize(text).replace('\n', " ");
        if clean.is_empty() {
            return false;
        }
        editor.insert_str(&clean);
        self.error = None;
        true
    }

    pub(super) fn on_key(&mut self, k: KeyEvent) -> Action {
        let (code, mods) = (k.code, k.modifiers);
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let alt = mods.contains(KeyModifiers::ALT);
        match code {
            KeyCode::Esc => return Action::Cancel,
            KeyCode::Tab if self.fields.len() > 1 => {
                self.focus = (self.focus + 1) % self.fields.len();
                return Action::None;
            }
            KeyCode::BackTab if self.fields.len() > 1 => {
                self.focus = (self.focus + self.fields.len() - 1) % self.fields.len();
                return Action::None;
            }
            KeyCode::Enter => {
                if self.focus + 1 < self.fields.len() {
                    self.focus += 1;
                    return Action::None;
                }
                return self.submit();
            }
            _ => {}
        }
        let Some(field) = self.fields.get_mut(self.focus) else {
            return Action::None;
        };
        self.error = None;
        match &mut field.kind {
            FieldKind::Choice { options, sel } => match code {
                KeyCode::Up | KeyCode::Char('k') => *sel = sel.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    *sel = (*sel + 1).min(options.len().saturating_sub(1));
                }
                KeyCode::Char(d @ '1'..='9') => {
                    let i = d as usize - '1' as usize;
                    if i < options.len() {
                        *sel = i;
                    }
                }
                _ => {}
            },
            FieldKind::Text { editor, .. } => match code {
                KeyCode::Char('w') if ctrl => editor.kill_word(),
                KeyCode::Char('u') if ctrl => editor.kill_line(),
                KeyCode::Char(c) if !ctrl && !alt => editor.insert(c),
                KeyCode::Backspace => editor.backspace(),
                KeyCode::Delete => editor.delete(),
                KeyCode::Left => editor.left(),
                KeyCode::Right => editor.right(),
                KeyCode::Home => editor.home(),
                KeyCode::End => editor.end(),
                _ => {}
            },
        }
        Action::None
    }

    fn submit(&mut self) -> Action {
        let mut map = Map::new();
        let mut shown = Vec::new();
        for (i, f) in self.fields.iter().enumerate() {
            match &f.kind {
                FieldKind::Choice { options, sel } => {
                    if let Some((v, label)) = options.get(*sel) {
                        map.insert(f.key.clone(), v.clone());
                        shown.push(label.clone());
                    }
                }
                FieldKind::Text { editor, kind } => {
                    let raw = editor.text.trim();
                    if raw.is_empty() {
                        if f.required {
                            self.focus = i;
                            self.error = Some(
                                tr("este campo es obligatorio", "this field is required").into(),
                            );
                            return Action::None;
                        }
                        continue;
                    }
                    let val = match kind {
                        TextKind::String => Value::String(raw.to_string()),
                        TextKind::Integer => match raw.parse::<i64>() {
                            Ok(n) => Value::from(n),
                            Err(_) => {
                                self.focus = i;
                                self.error =
                                    Some(tr("escribe un número entero", "enter an integer").into());
                                return Action::None;
                            }
                        },
                        TextKind::Number => match raw.parse::<f64>() {
                            Ok(n) if n.is_finite() => Value::from(n),
                            _ => {
                                self.focus = i;
                                self.error = Some(
                                    tr("escribe un número válido", "enter a valid number").into(),
                                );
                                return Action::None;
                            }
                        },
                    };
                    map.insert(f.key.clone(), val);
                    shown.push(raw.to_string());
                }
            }
        }
        if let Some(tx) = self.reply.take() {
            let _ = tx.send(Some(Value::Object(map)));
        }
        let ans = if shown.is_empty() {
            tr("confirmado", "confirmed").to_string()
        } else {
            shown.join(", ")
        };
        Action::Submit(format!("? {} → {ans}", self.message.trim()))
    }

    /// Draws the modal; returns the cursor position when focused on a text field.
    pub(super) fn draw(
        &self,
        tab_name: &str,
        f: &mut Frame,
        area: Rect,
        tick: u64,
        others: usize,
    ) -> Option<(u16, u16)> {
        let c = if blink_on(tick) {
            c_attention()
        } else {
            c_accent()
        };
        let w_outer = area.width.min(80);
        let w = w_outer.saturating_sub(4) as usize;
        let mut lines: Vec<Line<'static>> = Vec::new();
        for l in self.message.lines() {
            lines.extend(wrap(&Line::styled(l.to_string(), bold(c_fg())), w));
        }
        lines.push(Line::default());

        let mut cursor_rel: Option<(usize, usize)> = None;
        let mut active_span = (0, 0);
        let show_labels = self.fields.len() > 1;
        for (fi, field) in self.fields.iter().enumerate() {
            let active = fi == self.focus;
            let field_start = lines.len();
            if show_labels {
                let st = if active {
                    bold(c_accent())
                } else {
                    fg(c_dim())
                };
                lines.push(Line::styled(trunc(&field.label, w), st));
            }
            match &field.kind {
                FieldKind::Choice { options, sel } => {
                    for (oi, (_, label)) in options.iter().enumerate() {
                        let picked = oi == *sel;
                        let marker = if picked { "▸ " } else { "  " };
                        let num = if oi < 9 {
                            format!("{}. ", oi + 1)
                        } else {
                            String::new()
                        };
                        let st = if picked && active {
                            bold(c_bg()).bg(c_accent())
                        } else if picked {
                            bold(c_accent())
                        } else {
                            fg(c_fg())
                        };
                        lines.push(Line::styled(trunc(&format!("{marker}{num}{label}"), w), st));
                    }
                }
                FieldKind::Text { editor, .. } => {
                    let prefix = "› ";
                    let avail = w.saturating_sub(2).max(1);
                    let (rows, (cr, cc)) = editor.layout(avail);
                    let base = lines.len();
                    if editor.is_empty() {
                        lines.push(Line::from(vec![
                            Span::styled(prefix, bold(if active { c_ok() } else { c_dim() })),
                            Span::styled(
                                trunc(tr("escribe tu respuesta…", "type your answer…"), avail),
                                fg(c_dim()),
                            ),
                        ]));
                        if active {
                            cursor_rel = Some((base, 2));
                        }
                    } else {
                        for (ri, row) in rows.into_iter().enumerate() {
                            let p = if ri == 0 { prefix } else { "  " };
                            lines.push(Line::from(vec![
                                Span::styled(p, bold(if active { c_ok() } else { c_dim() })),
                                Span::styled(row, fg(c_fg())),
                            ]));
                        }
                        if active {
                            cursor_rel = Some((base + cr, 2 + cc));
                        }
                    }
                }
            }
            if active {
                active_span = (field_start, lines.len());
            }
            lines.push(Line::default());
        }

        if let Some(err) = &self.error {
            lines.push(Line::styled(trunc(&format!("✖ {err}"), w), fg(c_error())));
        }
        let hint = if self.fields.len() > 1 {
            tr(
                "Tab/Enter siguiente campo (Enter en el último responde) · ↑↓ elegir · Esc cancelar",
                "Tab/Enter next field (Enter on the last submits) · ↑↓ pick · Esc cancel",
            )
        } else if self.wants_text() {
            tr(
                "Enter responder · Esc cancelar",
                "Enter submit · Esc cancel",
            )
        } else {
            tr(
                "↑↓ / 1-9 elegir · Enter responder · Esc cancelar",
                "↑↓ / 1-9 pick · Enter submit · Esc cancel",
            )
        };
        lines.push(Line::styled(trunc(hint, w), fg(c_dim())));
        if others > 0 {
            lines.push(Line::styled(
                tr_fmt!(
                    "{others} proyecto(s) más esperan atención (!)",
                    "{others} more project(s) waiting for attention (!)"
                ),
                fg(c_dim()),
            ));
        }

        let h = (lines.len() as u16 + 2)
            .min(area.height.saturating_sub(2))
            .max(7);
        let r = centered(area, w_outer, h);
        let inner = Rect::new(
            r.x + 2,
            r.y + 1,
            r.width.saturating_sub(4),
            r.height.saturating_sub(2),
        );
        // Keep the focused field on screen when the form is taller than the terminal.
        let visible = inner.height as usize;
        let off = active_span.1.saturating_sub(visible).min(active_span.0);
        f.render_widget(Clear, r);
        f.render_widget(
            Paragraph::new(lines).scroll((off as u16, 0)).block(
                block(
                    Line::styled(
                        tr_fmt!(" ? Pregunta · {} ", " ? Question · {} ", tab_name),
                        bold(c),
                    ),
                    c,
                )
                .padding(Padding::horizontal(1)),
            ),
            r,
        );
        cursor_rel.and_then(|(row, col)| {
            let row = u16::try_from(row.checked_sub(off)?).ok()?;
            let col = u16::try_from(col).ok()?;
            (row < inner.height).then_some((inner.x + col, inner.y + row))
        })
    }
}

fn parse_field(key: &str, prop: &Value, required: bool) -> Field {
    let label = prop["title"]
        .as_str()
        .or_else(|| prop["description"].as_str())
        .unwrap_or(key)
        .to_string();
    let default = prop.get("default");

    let choices: Option<Vec<(Value, String)>> = if let Some(arr) = prop["enum"].as_array() {
        let names = prop["enumNames"].as_array();
        Some(
            arr.iter()
                .enumerate()
                .map(|(i, v)| {
                    let lbl = names
                        .and_then(|n| n.get(i))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| value_label(v));
                    (v.clone(), lbl)
                })
                .collect(),
        )
    } else if let Some(arr) = prop["oneOf"].as_array() {
        let opts: Vec<(Value, String)> = arr
            .iter()
            .filter_map(|o| {
                let v = o.get("const")?.clone();
                let lbl = o["title"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| value_label(&v));
                Some((v, lbl))
            })
            .collect();
        (!opts.is_empty()).then_some(opts)
    } else if prop["type"] == "boolean" {
        Some(vec![
            (Value::Bool(true), tr("Sí", "Yes").into()),
            (Value::Bool(false), tr("No", "No").into()),
        ])
    } else {
        None
    };

    let kind = match choices {
        Some(options) if !options.is_empty() => {
            let sel = default
                .and_then(|d| options.iter().position(|(v, _)| v == d))
                .unwrap_or(0);
            FieldKind::Choice { options, sel }
        }
        _ => {
            let mut editor = Editor::default();
            if let Some(d) = default {
                let s = value_label(d);
                if !s.is_empty() {
                    editor.insert_str(&s);
                }
            }
            let kind = match prop["type"].as_str() {
                Some("integer") => TextKind::Integer,
                Some("number") => TextKind::Number,
                _ => TextKind::String,
            };
            FieldKind::Text { editor, kind }
        }
    };

    Field {
        key: key.to_string(),
        label,
        required,
        kind,
    }
}

fn value_label(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn tall_form_scrolls_to_the_focused_field() {
        let (reply, _rx) = tokio::sync::oneshot::channel();
        let mut p = Prompt::new(crate::acp::Elicit {
            params: json!({"message":"Setup","requestedSchema":{"type":"object","properties":{
                "a":{"title":"FIRST","type":"string","enum":["A1","A2","A3","A4"]},
                "b":{"title":"SECOND","type":"string","enum":["B1","B2","B3","B4"]},
                "c":{"title":"THIRD","type":"string","enum":["C1","C2","C3","C4"]}}}}),
            reply,
        });
        let shown = |p: &Prompt| {
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 12)).unwrap();
            term.draw(|f| {
                p.draw("t", f, f.area(), 0, 0);
            })
            .unwrap();
            format!("{}", term.backend())
        };
        p.on_key(key(KeyCode::Tab));
        p.on_key(key(KeyCode::Tab));
        let out = shown(&p);
        assert!(out.contains("THIRD") && out.contains("C4"), "{out}");
    }

    #[test]
    fn choice_picks_option_and_sends_accept_content() {
        let (reply, mut rx) = oneshot::channel();
        let mut p = Prompt::new(Elicit {
            params: json!({
                "mode": "form",
                "message": "Pick a fruit:",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "choice": {"type": "string", "enum": ["Apple", "Banana"]}
                    }
                }
            }),
            reply,
        });
        assert!(!p.wants_text());
        assert!(matches!(p.on_key(key(KeyCode::Char('2'))), Action::None));
        let Action::Submit(note) = p.on_key(key(KeyCode::Enter)) else {
            panic!("expected submit");
        };
        assert!(note.contains("Banana"));
        assert_eq!(rx.try_recv().unwrap(), Some(json!({"choice": "Banana"})));
    }

    #[test]
    fn freeform_text_and_cancel_work() {
        let (reply, mut rx) = oneshot::channel();
        let mut p = Prompt::new(Elicit {
            params: json!({
                "mode": "form",
                "message": "Your name?",
                "requestedSchema": {
                    "type": "object",
                    "properties": {"name": {"type": "string"}},
                    "required": ["name"]
                }
            }),
            reply,
        });
        assert!(p.wants_text());
        // Required empty blocks submit
        assert!(matches!(p.on_key(key(KeyCode::Enter)), Action::None));
        assert!(p.error.is_some());
        assert!(p.on_paste("Esteban\n"));
        assert!(matches!(p.on_key(key(KeyCode::Enter)), Action::Submit(_)));
        assert_eq!(rx.try_recv().unwrap(), Some(json!({"name": "Esteban"})));

        // Esc cancels (dropping Prompt closes sender)
        let (reply2, rx2) = oneshot::channel();
        let mut p2 = Prompt::new(Elicit {
            params: json!({"mode": "form", "message": "Hi?", "requestedSchema": {}}),
            reply: reply2,
        });
        assert!(matches!(p2.on_key(key(KeyCode::Esc)), Action::Cancel));
        drop(p2);
        assert!(rx2.blocking_recv().is_err());
    }

    #[test]
    fn multi_field_form_advances_with_enter_and_tab_before_submitting() {
        let (reply, mut rx) = oneshot::channel();
        let mut p = Prompt::new(Elicit {
            params: json!({
                "mode": "form",
                "message": "Setup",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "a": {"type": "string", "enum": ["X", "Y"]},
                        "b": {"type": "string"},
                        "c": {"type": "string", "enum": ["P", "Q"]}
                    }
                }
            }),
            reply,
        });
        assert!(p.is_form());
        p.on_key(key(KeyCode::Char('2')));
        assert!(matches!(p.on_key(key(KeyCode::Enter)), Action::None));
        assert_eq!(p.focus, 1);
        p.on_paste("hello");
        assert!(matches!(p.on_key(key(KeyCode::Tab)), Action::None));
        assert_eq!(p.focus, 2);
        p.on_key(key(KeyCode::BackTab));
        assert_eq!(p.focus, 1);
        p.on_key(key(KeyCode::Enter));
        assert!(matches!(p.on_key(key(KeyCode::Enter)), Action::Submit(_)));
        assert_eq!(
            rx.try_recv().unwrap(),
            Some(json!({"a": "Y", "b": "hello", "c": "P"}))
        );
    }
}
