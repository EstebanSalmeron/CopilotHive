//! Dark/light palettes (Tokyo Night, Catppuccin) and animation helpers.
use ratatui::style::{Color, Modifier, Style};

macro_rules! palette {
    ($($n:ident: $d:expr, $l:expr, $cd:expr, $cl:expr;)*) => {$(
        pub fn $n() -> Color {
            let (r, g, b): (u8, u8, u8) =
                match (super::settings::catppuccin(), super::settings::light()) {
                    (false, false) => $d,
                    (false, true) => $l,
                    (true, false) => $cd,
                    (true, true) => $cl,
                };
            Color::Rgb(r, g, b)
        }
    )*};
}

// Columns: Tokyo Night dark, Tokyo Night Day, Catppuccin Frappé, Catppuccin Latte.
palette! {
    c_bg: (0x1a, 0x1b, 0x26), (0xd2, 0xd5, 0xe3), (0x30, 0x34, 0x46), (0xef, 0xf1, 0xf5);
    c_surface: (0x24, 0x28, 0x3b), (0xc2, 0xc7, 0xda), (0x41, 0x45, 0x59), (0xcc, 0xd0, 0xda);
    c_border: (0x3b, 0x42, 0x61), (0x9a, 0xa0, 0xbd), (0x51, 0x57, 0x6d), (0xac, 0xb0, 0xbe);
    c_fg: (0xc0, 0xca, 0xf5), (0x2a, 0x4a, 0x96), (0xc6, 0xd0, 0xf5), (0x4c, 0x4f, 0x69);
    c_dim: (0x56, 0x5f, 0x89), (0x4a, 0x52, 0x78), (0x73, 0x79, 0x94), (0x6c, 0x6f, 0x85);
    c_accent: (0x7a, 0xa2, 0xf7), (0x1e, 0x60, 0xc4), (0x8c, 0xaa, 0xee), (0x1e, 0x66, 0xf5);
    c_running: (0x7d, 0xcf, 0xff), (0x00, 0x6c, 0x90), (0x99, 0xd1, 0xdb), (0x17, 0x92, 0x99);
    c_ok: (0x9e, 0xce, 0x6a), (0x50, 0x6b, 0x34), (0xa6, 0xd1, 0x89), (0x40, 0xa0, 0x2b);
    c_attention: (0xe0, 0xaf, 0x68), (0x7b, 0x5f, 0x36), (0xe5, 0xc8, 0x90), (0xdf, 0x8e, 0x1d);
    c_orange: (0xff, 0x9e, 0x64), (0x9b, 0x50, 0x00), (0xef, 0x9f, 0x76), (0xfe, 0x64, 0x0b);
    c_error: (0xf7, 0x76, 0x8e), (0xbf, 0x19, 0x50), (0xe7, 0x82, 0x84), (0xd2, 0x0f, 0x39);
    c_purple: (0xbb, 0x9a, 0xf7), (0x7c, 0x44, 0xc5), (0xca, 0x9e, 0xe6), (0x88, 0x39, 0xef);
}

pub const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Ticks are ~100ms: the spinner advances every tick, blinking toggles every 500ms.
pub fn spinner(tick: u64) -> &'static str {
    SPINNER[(tick % 10) as usize]
}

pub fn blink_on(tick: u64) -> bool {
    (tick / 5).is_multiple_of(2)
}

pub fn fg(c: Color) -> Style {
    Style::new().fg(c)
}

pub fn bold(c: Color) -> Style {
    fg(c).add_modifier(Modifier::BOLD)
}

/// Green → amber → red as a fraction fills up.
pub fn gauge_color(pct: u64) -> Color {
    match pct {
        0..=59 => c_ok(),
        60..=84 => c_attention(),
        _ => c_error(),
    }
}

/// `12345` → `12.3k`, `1_500_000` → `1.5M`.
pub fn human(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// AI credits (1 credit = $0.01 USD) split into `(credits, usd)` strings.
pub fn cost_parts(credits: f64) -> (String, String) {
    let usd = credits * 0.01;
    let d = if usd < 1.0 { 3 } else { 2 };
    (format!("{credits:.2} cr"), format!("${usd:.d$}"))
}

/// AI credits (1 credit = $0.01 USD): `2.50 cr · $0.025`.
pub fn cost(credits: f64) -> String {
    let (cr, usd) = cost_parts(credits);
    format!("{cr} · {usd}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_counts() {
        assert_eq!(cost_parts(2.5), ("2.50 cr".into(), "$0.025".into()));
        assert_eq!(cost_parts(250.0), ("250.00 cr".into(), "$2.50".into()));
        assert_eq!(cost(2.5), "2.50 cr · $0.025");
        assert_eq!(cost(250.0), "250.00 cr · $2.50");
        assert_eq!(human(999), "999");
        assert_eq!(human(12_345), "12.3k");
        assert_eq!(human(1_500_000), "1.5M");
        assert_eq!(gauge_color(10), c_ok());
        assert_eq!(gauge_color(70), c_attention());
        assert_eq!(gauge_color(95), c_error());
    }
}
