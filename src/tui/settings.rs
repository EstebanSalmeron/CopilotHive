//! UI settings (theme, palette, language): process-wide state, persistence and the settings menu.
use super::theme::*;
use super::widgets::{block, centered};
use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Clear, Padding, Paragraph};
use serde::Deserialize;
use std::cell::Cell;
use std::path::PathBuf;

// Thread-local: all drawing happens on the UI thread, and tests stay isolated.
thread_local! {
    static LIGHT: Cell<bool> = const { Cell::new(false) };
    static CATPPUCCIN: Cell<bool> = const { Cell::new(false) };
    static EN: Cell<bool> = const { Cell::new(false) };
    static LAZY: Cell<bool> = const { Cell::new(false) };
    static OPEN_RECENT: Cell<bool> = const { Cell::new(false) };
    static SOUND: Cell<bool> = const { Cell::new(true) };
    static GROUP_NAV: Cell<bool> = const { Cell::new(true) };
    static KAMIKAZE: Cell<bool> = const { Cell::new(false) };
    static SKIP_INTRO: Cell<bool> = const { Cell::new(false) };
    static TOOL_STYLE: Cell<ToolStyle> = const { Cell::new(ToolStyle::Dim) };
}

/// Look of tool call lines (bash, reads, edits...) in the transcript.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolStyle {
    Dim,
    DimItalic,
    Amber,
    Cyan,
    Purple,
    Orange,
}

impl ToolStyle {
    const ALL: [ToolStyle; 6] = [
        ToolStyle::Dim,
        ToolStyle::DimItalic,
        ToolStyle::Amber,
        ToolStyle::Cyan,
        ToolStyle::Purple,
        ToolStyle::Orange,
    ];

    fn key(self) -> &'static str {
        match self {
            ToolStyle::Dim => "dim",
            ToolStyle::DimItalic => "dim-italic",
            ToolStyle::Amber => "amber",
            ToolStyle::Cyan => "cyan",
            ToolStyle::Purple => "purple",
            ToolStyle::Orange => "orange",
        }
    }

    fn from_key(s: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|t| t.key() == s)
            .unwrap_or(ToolStyle::Dim)
    }

    fn label(self) -> &'static str {
        match self {
            ToolStyle::Dim => tr("Gris", "Dim gray"),
            ToolStyle::DimItalic => tr("Gris cursiva", "Dim italic"),
            ToolStyle::Amber => tr("Ámbar", "Amber"),
            ToolStyle::Cyan => tr("Cian", "Cyan"),
            ToolStyle::Purple => tr("Púrpura", "Purple"),
            ToolStyle::Orange => tr("Naranja", "Orange"),
        }
    }

    fn step(self, delta: isize) -> Self {
        let i = Self::ALL.iter().position(|t| *t == self).unwrap_or(0) as isize;
        Self::ALL[(i + delta).rem_euclid(Self::ALL.len() as isize) as usize]
    }

    pub fn style(self) -> Style {
        match self {
            ToolStyle::Dim => fg(c_dim()),
            ToolStyle::DimItalic => fg(c_dim()).add_modifier(Modifier::ITALIC),
            ToolStyle::Amber => fg(c_attention()),
            ToolStyle::Cyan => fg(c_running()),
            ToolStyle::Purple => fg(c_purple()),
            ToolStyle::Orange => fg(c_orange()),
        }
    }
}

/// Tab/Shift+Tab and `{`/`}` switch projects and groups (on by default).
pub fn group_nav() -> bool {
    GROUP_NAV.get()
}

/// Kamikaze mode: agent permission requests are approved without asking (off by default).
/// The SQL console's write guards stay on.
pub fn kamikaze() -> bool {
    KAMIKAZE.get()
}

#[cfg(test)]
pub fn set_kamikaze(on: bool) {
    KAMIKAZE.set(on);
}

/// Skips the animated startup screen (off by default).
pub fn skip_intro() -> bool {
    SKIP_INTRO.get()
}

pub fn tool_style() -> ToolStyle {
    TOOL_STYLE.get()
}

pub fn sound() -> bool {
    SOUND.get()
}

/// Disables sound for the current process (used by `--no-sound`, does not overwrite settings.toml).
pub fn disable_sound() {
    SOUND.set(false);
}

/// Lazy start: only the focused tab starts its session at launch (applies on next launch).
pub fn lazy() -> bool {
    LAZY.get()
}

/// Open at launch the project with the most recent real session instead of the first one.
pub fn open_recent() -> bool {
    OPEN_RECENT.get()
}

pub fn light() -> bool {
    LIGHT.get()
}

pub fn catppuccin() -> bool {
    CATPPUCCIN.get()
}

/// Identifies the active palette so render caches can invalidate on change.
pub fn theme_key() -> u8 {
    u8::from(light()) | (u8::from(catppuccin()) << 1) | ((tool_style() as u8) << 2)
}

pub fn is_en() -> bool {
    EN.get()
}

/// Spanish / English literal by current language.
pub fn tr(es: &'static str, en: &'static str) -> &'static str {
    if is_en() { en } else { es }
}

#[derive(Deserialize, Default)]
struct Saved {
    theme: Option<String>,
    palette: Option<String>,
    lang: Option<String>,
    lazy_start: Option<bool>,
    sound: Option<bool>,
    open_recent: Option<bool>,
    group_nav: Option<bool>,
    tool_style: Option<String>,
    kamikaze: Option<bool>,
    skip_intro: Option<bool>,
}

fn path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config/copilot-hive/settings.toml"))
}

/// `lazy_default` comes from the projects config; a saved setting overrides it.
pub fn load(lazy_default: bool) {
    let saved: Saved = path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| toml::from_str(&t).ok())
        .unwrap_or_default();
    LIGHT.set(saved.theme.as_deref() == Some("light"));
    CATPPUCCIN.set(saved.palette.as_deref() == Some("catppuccin"));
    EN.set(saved.lang.as_deref() == Some("en"));
    LAZY.set(saved.lazy_start.unwrap_or(lazy_default));
    SOUND.set(saved.sound.unwrap_or(true));
    OPEN_RECENT.set(saved.open_recent.unwrap_or(false));
    GROUP_NAV.set(saved.group_nav.unwrap_or(true));
    KAMIKAZE.set(saved.kamikaze.unwrap_or(false));
    SKIP_INTRO.set(saved.skip_intro.unwrap_or(false));
    TOOL_STYLE.set(ToolStyle::from_key(
        saved.tool_style.as_deref().unwrap_or_default(),
    ));
}

fn save() -> std::io::Result<()> {
    let Some(p) = path().filter(|_| !cfg!(test)) else {
        return Ok(());
    };
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let theme = if light() { "light" } else { "dark" };
    let lang = if is_en() { "en" } else { "es" };
    let palette = if catppuccin() { "catppuccin" } else { "tokyo" };
    std::fs::write(
        p,
        format!(
            "theme = \"{theme}\"\npalette = \"{palette}\"\nlang = \"{lang}\"\nlazy_start = {}\nsound = {}\nopen_recent = {}\ngroup_nav = {}\ntool_style = \"{}\"\nkamikaze = {}\nskip_intro = {}\n",
            lazy(),
            sound(),
            open_recent(),
            group_nav(),
            tool_style().key(),
            kamikaze(),
            skip_intro()
        ),
    )
}

const ROWS: usize = 10;

pub(super) struct Menu {
    sel: usize,
    /// Last save error.
    error: Option<String>,
}

impl Menu {
    pub(super) fn new() -> Self {
        Menu {
            sel: 0,
            error: None,
        }
    }

    /// Returns true to close the menu.
    pub(super) fn on_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Esc | KeyCode::Char('q' | 'S') => return true,
            KeyCode::Char(c @ '1'..='3') => {
                super::splash::play_sfx_forced(super::splash::Sfx::ALL[c as usize - '1' as usize]);
            }
            KeyCode::Up | KeyCode::Char('k') => self.sel = self.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.sel = (self.sel + 1).min(ROWS - 1),
            KeyCode::Enter | KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => {
                let delta = if code == KeyCode::Left { -1 } else { 1 };
                match self.sel {
                    5 => TOOL_STYLE.set(tool_style().step(delta)),
                    7 => GROUP_NAV.set(!group_nav()),
                    6 => OPEN_RECENT.set(!open_recent()),
                    0 => LIGHT.set(!light()),
                    1 => EN.set(!is_en()),
                    2 => CATPPUCCIN.set(!catppuccin()),
                    3 => LAZY.set(!lazy()),
                    4 => SOUND.set(!sound()),
                    8 => KAMIKAZE.set(!kamikaze()),
                    9 => SKIP_INTRO.set(!skip_intro()),
                    _ => {}
                }
                self.error = save().err().map(|e| e.to_string());
            }
            _ => {}
        }
        false
    }

    pub(super) fn draw(&self, f: &mut Frame, area: Rect) {
        let value = |s: &'static str| format!("‹ {s} ›");
        let rows = [
            (
                tr("Tema", "Theme"),
                value(if light() {
                    tr("Claro", "Light")
                } else {
                    tr("Oscuro", "Dark")
                }),
            ),
            (
                tr("Idioma", "Language"),
                value(if is_en() { "English" } else { "Español" }),
            ),
            (
                tr("Paleta", "Palette"),
                value(if catppuccin() {
                    "Catppuccin"
                } else {
                    "Tokyo Night"
                }),
            ),
            (
                tr("Inicio", "Startup"),
                value(if lazy() {
                    tr("Perezoso", "Lazy")
                } else {
                    tr("Todo", "All")
                }),
            ),
            (
                tr("Sonido", "Sound"),
                value(if sound() {
                    tr("Sí", "On")
                } else {
                    tr("No", "Off")
                }),
            ),
            (tr("Comandos", "Tools"), value(tool_style().label())),
            (
                tr("Abrir", "Open"),
                value(if open_recent() {
                    tr("Reciente", "Most recent")
                } else {
                    tr("Primero", "First")
                }),
            ),
            (
                tr("Grupos", "Groups"),
                value(if group_nav() {
                    tr("Tab y { }", "Tab and { }")
                } else {
                    tr("Sin atajos", "No keys")
                }),
            ),
            (
                "Kamikaze",
                value(if kamikaze() { tr("Sí", "Yes") } else { "No" }),
            ),
            (
                tr("Intro", "Intro"),
                value(if skip_intro() {
                    tr("Omitir", "Skip")
                } else {
                    tr("Mostrar", "Show")
                }),
            ),
        ];
        let mut lines: Vec<Line<'static>> = rows
            .iter()
            .enumerate()
            .map(|(i, (k, v))| {
                let text = format!("{k:<10}{v}");
                if i == self.sel {
                    Line::styled(format!("▶ {text}"), bold(c_bg()).bg(c_accent()))
                } else {
                    Line::styled(format!("  {text}"), fg(c_fg()))
                }
            })
            .collect();
        lines.push(Line::default());
        if kamikaze() {
            lines.push(Line::styled(
                tr(
                    "⚠ El agente no pide permisos",
                    "⚠ The agent asks no permission",
                ),
                bold(c_error()),
            ));
        }
        lines.push(Line::styled(
            tr(
                "Probar: 1 fin · 2 pregunta · 3 PR fusionado",
                "Test: 1 done · 2 question · 3 PR merged",
            ),
            fg(c_dim()),
        ));
        lines.push(Line::styled(
            tr(
                "↑↓ elegir · Enter/←→ cambiar · Esc cerrar",
                "↑↓ select · Enter/←→ change · Esc close",
            ),
            fg(c_dim()),
        ));
        if let Some(e) = &self.error {
            lines.push(Line::styled(format!("✖ {e}"), fg(c_error())));
        }
        let r = centered(area, 52, lines.len() as u16 + 2);
        f.render_widget(Clear, r);
        f.render_widget(
            Paragraph::new(lines).block(
                block(
                    Line::styled(format!(" {} ", tr("Ajustes", "Settings")), bold(c_accent())),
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
    use ratatui::style::Color;

    #[test]
    fn sixth_row_cycles_tool_style() {
        let mut m = Menu::new();
        for _ in 0..5 {
            m.on_key(KeyCode::Down);
        }
        let s = tool_style();
        let key = theme_key();
        m.on_key(KeyCode::Enter);
        assert_ne!(tool_style(), s);
        assert_ne!(theme_key(), key);
        m.on_key(KeyCode::Left);
        assert_eq!(tool_style(), s);
        assert_eq!(ToolStyle::from_key("bogus"), ToolStyle::Dim);
    }

    #[test]
    fn tenth_row_toggles_skip_intro() {
        let mut m = Menu::new();
        assert!(!skip_intro());
        for _ in 0..9 {
            m.on_key(KeyCode::Down);
        }
        m.on_key(KeyCode::Enter);
        assert!(skip_intro());
        m.on_key(KeyCode::Enter);
        assert!(!skip_intro());
    }

    #[test]
    fn seventh_row_toggles_open_recent() {
        let mut m = Menu::new();
        let o = open_recent();
        for _ in 0..6 {
            m.on_key(KeyCode::Down);
        }
        m.on_key(KeyCode::Enter);
        assert_eq!(open_recent(), !o);
        m.on_key(KeyCode::Enter);
        assert_eq!(open_recent(), o);
    }

    #[test]
    fn eighth_row_toggles_group_nav() {
        let mut m = Menu::new();
        assert!(group_nav());
        for _ in 0..7 {
            m.on_key(KeyCode::Down);
        }
        m.on_key(KeyCode::Enter);
        assert!(!group_nav());
        m.on_key(KeyCode::Enter);
        assert!(group_nav());
    }

    #[test]
    fn ninth_row_toggles_kamikaze_which_is_off_by_default() {
        let mut m = Menu::new();
        assert!(!kamikaze());
        for _ in 0..8 {
            m.on_key(KeyCode::Down);
        }
        m.on_key(KeyCode::Enter);
        assert!(kamikaze());
        m.on_key(KeyCode::Enter);
        assert!(!kamikaze());
    }

    #[test]
    fn fifth_row_toggles_sound() {
        let mut m = Menu::new();
        let s = sound();
        for _ in 0..4 {
            m.on_key(KeyCode::Down);
        }
        m.on_key(KeyCode::Enter);
        assert_eq!(sound(), !s);
        m.on_key(KeyCode::Enter);
        assert_eq!(sound(), s);
    }

    #[test]
    fn fourth_row_toggles_lazy_start() {
        let mut m = Menu::new();
        let l = lazy();
        for _ in 0..3 {
            m.on_key(KeyCode::Down);
        }
        m.on_key(KeyCode::Enter);
        assert_eq!(lazy(), !l);
    }

    #[test]
    fn rows_toggle_theme_and_language() {
        let mut m = Menu::new();
        let (l, e) = (light(), is_en());
        m.on_key(KeyCode::Enter);
        assert_eq!((light(), is_en()), (!l, e));
        m.on_key(KeyCode::Down);
        m.on_key(KeyCode::Right);
        assert_eq!((light(), is_en()), (!l, !e));
        m.on_key(KeyCode::Enter);
        m.on_key(KeyCode::Up);
        m.on_key(KeyCode::Enter);
        assert_eq!((light(), is_en()), (l, e));
        assert!(m.on_key(KeyCode::Esc));
    }

    #[test]
    fn palette_row_switches_to_catppuccin() {
        let mut m = Menu::new();
        let (c, key) = (catppuccin(), theme_key());
        m.on_key(KeyCode::Down);
        m.on_key(KeyCode::Down);
        m.on_key(KeyCode::Enter);
        assert_eq!(catppuccin(), !c);
        assert_ne!(theme_key(), key);
        assert_eq!(c_bg(), Color::Rgb(0x30, 0x34, 0x46));
        m.on_key(KeyCode::Enter);
        assert_eq!(catppuccin(), c);
    }
}
