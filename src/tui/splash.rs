//! Startup animation: a 3D ASCII robot swarm that locks into the word HIVE.
//! Any key skips it. Ported from the standalone `ascii3d/swarm.py` prototype.

use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::style::{Color, Modifier, Style};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

type V3 = [f64; 3];
/// (xterm-256 color index, bold); `None` means the terminal default.
type Col = Option<(u8, bool)>;

const SPRITES: [(f64, &[&str]); 3] = [
    (
        20.0,
        &[
            "____~____",
            "_d#####d_",
            "##O   O##",
            "#########",
            "_t#t_t#t_",
        ],
    ),
    (27.5, &["___~___", "_d###d_", "#O   O#", "_t#_t#_"]),
    (999.0, &["d###d", "#O O#", "t#t#t"]),
];
const HIVE_SPRITE: &[&str] = &["#####", "#O O#", "#####"];
const HIVE_PATTERN: [&str; 5] = [
    "#..#   ###   #...#   ###",
    "#..#   .#.   #...#   #..",
    "####   .#.   #...#   ###",
    "#..#   .#.   .#.#.   #..",
    "#..#   ###   ..#..   ###",
];

const SWARM_DURATION: f64 = 6.5;
const BANNER_TEXT: &str = "   By E.Salmeron and N.kruk   ";
/// Simulated seconds shown: the swarm phase plus the locked-in HIVE with its banner.
const END_T: f64 = 26.0;
const DT: f64 = 0.095;
const FRAME: Duration = Duration::from_millis(28);

const FLOOR: Col = Some((53, false));
const GRID: Col = Some((127, false));
const GRID_SCAN: Col = Some((201, true));
const CYAN: Col = Some((51, false));
const MAGENTA: Col = Some((207, false));
const HIVE_BODY: Col = Some((155, true));
const HIVE_EYE: Col = Some((215, true));
const FLASH_BODY: Col = Some((15, true));
const FLASH_EYE: Col = Some((14, true));
const BANNER: Col = Some((51, true));
const SCOUT_NEAR: Col = Some((69, false));
const SCOUT_FAR: Col = Some((61, false));
const SCOUT_EYE: Col = Some((213, false));
const SPARK: Col = Some((221, true));

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn uniform(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.next()
    }
}

struct Particle {
    pos: V3,
    vy: f64,
    glyph: char,
    col: Col,
}

struct Robot {
    pos: V3,
    vel: V3,
}

struct Anim {
    swarm: Vec<Robot>,
    particles: Vec<Particle>,
    hive: Vec<(f64, f64)>,
}

fn camera_angle(t: f64) -> f64 {
    t.clamp(0.0, SWARM_DURATION) * 0.42
}

impl Anim {
    fn new() -> Self {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let swarm = (0..56)
            .map(|_| Robot {
                pos: [
                    rng.uniform(-16.0, 16.0),
                    rng.uniform(-6.0, 7.0),
                    rng.uniform(-16.0, 16.0),
                ],
                vel: [
                    rng.uniform(-3.0, 3.0),
                    rng.uniform(-1.5, 1.5),
                    rng.uniform(-3.0, 3.0),
                ],
            })
            .collect();
        let glyphs = ['.', ':', '\'', '+', '*', '`'];
        let particles = (0..180)
            .map(|_| {
                let pos = [
                    rng.uniform(-22.0, 22.0),
                    rng.uniform(-7.5, 12.0),
                    rng.uniform(-22.0, 22.0),
                ];
                let sign = if rng.next() < 0.5 { -1.0 } else { 1.0 };
                Particle {
                    pos,
                    vy: rng.uniform(1.5, 4.5) * sign,
                    glyph: glyphs[(rng.next() * glyphs.len() as f64) as usize % glyphs.len()],
                    col: if rng.next() < 0.5 { CYAN } else { MAGENTA },
                }
            })
            .collect();
        let width = HIVE_PATTERN[0].len() as f64;
        let hive = HIVE_PATTERN
            .iter()
            .enumerate()
            .flat_map(|(r, row)| {
                row.chars()
                    .enumerate()
                    .filter(|&(_, ch)| ch == '#')
                    .map(move |(c, _)| {
                        (
                            (c as f64 - (width - 1.0) * 0.5) * 1.45,
                            (2.0 - r as f64) * 2.15,
                        )
                    })
            })
            .collect();
        Anim {
            swarm,
            particles,
            hive,
        }
    }

    fn step(&mut self, t: f64) {
        if t >= SWARM_DURATION {
            let ang = camera_angle(t);
            let (ca, sa) = (ang.cos(), ang.sin());
            let n_hive = self.hive.len();
            for (i, r) in self.swarm.iter_mut().enumerate() {
                let (target, gain) = if i < n_hive {
                    let (hx, hy) = self.hive[i];
                    let bob = (t * 3.0 + hx * 0.2).sin() * 0.18;
                    ([hx * ca, hy + bob, -hx * sa], 8.5)
                } else {
                    let orbit = t * 0.45 + i as f64 * 0.9;
                    let rx = orbit.cos() * 24.0;
                    let ry = (orbit * 0.9 + i as f64).sin() * 8.5;
                    let rz = orbit.sin() * 6.0 + 14.0;
                    ([rx * ca + rz * sa, ry, -rx * sa + rz * ca], 3.5)
                };
                for k in 0..3 {
                    r.vel[k] = (r.vel[k] + (target[k] - r.pos[k]) * gain * DT) * 0.78;
                    r.pos[k] += r.vel[k] * DT;
                }
            }
            return;
        }
        let target = [
            (t * 0.8).sin() * 11.0,
            (t * 1.15).sin() * 4.5,
            (t * 0.65).cos() * 11.0,
        ];
        let mut next = Vec::with_capacity(self.swarm.len());
        for (i, r) in self.swarm.iter().enumerate() {
            let (mut sep, mut ali, mut coh) = ([0.0; 3], [0.0; 3], [0.0; 3]);
            let mut n = 0.0;
            for (j, o) in self.swarm.iter().enumerate() {
                if i == j {
                    continue;
                }
                let d = [
                    o.pos[0] - r.pos[0],
                    o.pos[1] - r.pos[1],
                    o.pos[2] - r.pos[2],
                ];
                let d2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
                if d2 < 36.0 {
                    n += 1.0;
                    for k in 0..3 {
                        ali[k] += o.vel[k];
                        coh[k] += o.pos[k];
                        if d2 < 20.0 && d2 > 1e-6 {
                            sep[k] -= d[k] / d2;
                        }
                    }
                }
            }
            let mut v = [0.0; 3];
            for k in 0..3 {
                let w = if k == 1 { 0.28 } else { 0.24 };
                let mut a = (target[k] - r.pos[k]) * w + sep[k] * 9.0;
                if n > 0.0 {
                    a += (ali[k] / n - r.vel[k]) * 0.45 + (coh[k] / n - r.pos[k]) * 0.1;
                }
                v[k] = r.vel[k] + a * DT;
            }
            let speed = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            if speed > 1e-6 && !(4.5..=11.5).contains(&speed) {
                let s = speed.clamp(4.5, 11.5) / speed;
                v = [v[0] * s, v[1] * s, v[2] * s];
            }
            next.push(v);
        }
        for (r, v) in self.swarm.iter_mut().zip(next) {
            r.vel = v;
            for k in 0..3 {
                r.pos[k] += v[k] * DT;
            }
        }
    }
}

struct Canvas {
    w: usize,
    h: usize,
    ch: Vec<char>,
    col: Vec<Col>,
    z: Vec<f64>,
}

impl Canvas {
    fn put(&mut self, x: i32, y: i32, z: f64, ch: char, col: Col) {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h {
            return;
        }
        let i = y as usize * self.w + x as usize;
        if z < self.z[i] {
            self.z[i] = z;
            self.ch[i] = ch;
            self.col[i] = col;
        }
    }
}

struct Cam {
    ang: f64,
    dist: f64,
    w: f64,
    h: f64,
    fov: f64,
}

impl Cam {
    fn project(&self, p: V3) -> Option<(i32, i32, f64)> {
        let (ca, sa) = (self.ang.cos(), self.ang.sin());
        let rx = p[0] * ca - p[2] * sa;
        let rz = p[0] * sa + p[2] * ca + self.dist;
        if rz <= 1.5 {
            return None;
        }
        let scale = self.fov / rz;
        // Terminal cells are ~2x taller than wide.
        let sx = (self.w * 0.5 + rx * scale * 2.0) as i32;
        let sy = (self.h * 0.5 - p[1] * scale) as i32;
        Some((sx, sy, rz))
    }
}

fn render(a: &Anim, t: f64, w: usize, h: usize, hint: Option<&str>) -> Canvas {
    let mut c = Canvas {
        w,
        h,
        ch: vec![' '; w * h],
        col: vec![None; w * h],
        z: vec![1e9; w * h],
    };
    let cam = Cam {
        ang: camera_angle(t),
        dist: 30.0,
        w: w as f64,
        h: h as f64,
        fov: (w as f64 * 0.45).min(h as f64 * 0.95),
    };
    let (ca, sa) = (cam.ang.cos(), cam.ang.sin());
    let scan_z = (t * 8.0).rem_euclid(44.0) - 22.0;
    let (half_w, half_h) = (w as f64 * 0.5, h as f64 * 0.5);
    let inv_2fov = 1.0 / (cam.fov * 2.0);
    for sy in (half_h as usize + 1)..h {
        let rz = 8.0 * cam.fov / (sy as f64 - half_h);
        if rz > 62.0 {
            continue;
        }
        let rz_rel = rz - cam.dist;
        for sx in 0..w {
            let rx = (sx as f64 - half_w) * rz * inv_2fov;
            let wx = rx * ca + rz_rel * sa;
            let wz = -rx * sa + rz_rel * ca;
            let on_x = ((wx.rem_euclid(3.5)) - 1.75).abs() > 1.55;
            let on_z = ((wz.rem_euclid(3.5)) - 1.75).abs() > 1.55;
            let scan = (wz - scan_z).abs() < 2.0;
            let line = if scan { GRID_SCAN } else { GRID };
            let (ch, col) = match (on_x, on_z) {
                (true, true) => ('+', line),
                (false, true) => ('=', line),
                (true, false) => ('|', line),
                _ if scan => (':', GRID_SCAN),
                _ => (if rz < 26.0 { ':' } else { '.' }, FLOOR),
            };
            let i = sy * w + sx;
            c.z[i] = rz;
            c.ch[i] = ch;
            c.col[i] = col;
        }
    }

    let swarming = t < SWARM_DURATION;
    let hive_age = t - SWARM_DURATION;
    let flashing = (2.6..3.1).contains(&hive_age) || (3.4..3.8).contains(&hive_age);
    for p in &a.particles {
        let y = (p.pos[1] + t * p.vy + 7.5).rem_euclid(19.5) - 7.5;
        if let Some((x, y, z)) = cam.project([p.pos[0], y, p.pos[2]])
            && (swarming || z > cam.dist + 1.5)
        {
            c.put(x, y, z, if z < 38.0 { p.glyph } else { '.' }, p.col);
        }
    }

    let n_hive = a.hive.len();
    for (idx, r) in a.swarm.iter().enumerate() {
        let is_hive = idx < n_hive;
        if swarming || !is_hive {
            for (k, ch) in [(0.16, ':'), (0.32, '.'), (0.48, '\'')] {
                let tp = [
                    r.pos[0] - r.vel[0] * k,
                    r.pos[1] - r.vel[1] * k,
                    r.pos[2] - r.vel[2] * k,
                ];
                if let Some((x, y, z)) = cam.project(tp) {
                    c.put(x, y, z + 0.8, ch, CYAN);
                }
            }
        }
        let Some((cx, cy, rz)) = cam.project(r.pos) else {
            continue;
        };
        let sprite = if is_hive && !swarming && rz > 26.0 {
            HIVE_SPRITE
        } else {
            SPRITES
                .iter()
                .find(|(m, _)| rz < *m)
                .map_or(SPRITES[2].1, |s| s.1)
        };
        let (body, eye) = if is_hive {
            if flashing {
                (FLASH_BODY, FLASH_EYE)
            } else {
                (HIVE_BODY, HIVE_EYE)
            }
        } else {
            (if rz < 34.0 { SCOUT_NEAR } else { SCOUT_FAR }, SCOUT_EYE)
        };
        let (sh, sw) = (sprite.len() as i32, sprite[0].len() as i32);
        let (top, left) = (cy - sh / 2, cx - sw / 2);
        for (ry, row) in sprite.iter().enumerate() {
            for (rx, ch) in row.chars().enumerate() {
                let (out, col) = match ch {
                    '_' => continue,
                    '~' => (
                        if !(idx + (t * 4.0) as usize).is_multiple_of(3)
                            && (t * 10.0) as i64 % 2 != 0
                        {
                            '✧'
                        } else {
                            '✦'
                        },
                        SPARK,
                    ),
                    'O' => (if rz < 34.0 { '●' } else { '•' }, eye),
                    '#' => ('█', body),
                    'd' => ('▄', body),
                    't' => ('▀', body),
                    _ => (' ', None),
                };
                c.put(left + rx as i32, top + ry as i32, rz, out, col);
            }
        }
    }

    let version = concat!("v", env!("CARGO_PKG_VERSION"));
    let inner = BANNER_TEXT.chars().count().max(version.len() + 6);
    if hive_age >= 2.6 && h >= 7 && w >= inner + 2 {
        let bar = "═".repeat(inner);
        let box_rows = [
            format!("╔{bar}╗"),
            format!("║{:^inner$}║", BANNER_TEXT),
            format!("║{:inner$}║", ""),
            format!("║{version:^inner$}║"),
            format!("╚{bar}╝"),
        ];
        let bx = (w - (inner + 2)) / 2;
        let hive_bottom = (half_h + 4.3 * cam.fov / cam.dist) as usize + 2;
        let by = (hive_bottom + 6).min(h - box_rows.len() - 1);
        let (border, text, ver) = if flashing {
            (FLASH_BODY, FLASH_BODY, FLASH_BODY)
        } else {
            (MAGENTA, BANNER, HIVE_EYE)
        };
        for (ro, row) in box_rows.iter().enumerate() {
            for (co, ch) in row.chars().enumerate() {
                let i = (by + ro) * w + bx + co;
                c.ch[i] = ch;
                c.col[i] = match ro {
                    1 | 3 if co > 0 && co <= inner => {
                        if ro == 3 {
                            ver
                        } else {
                            text
                        }
                    }
                    _ => border,
                };
            }
        }
    }
    if let Some(hint) = hint {
        let text = format!(" {hint} ");
        let len = text.chars().count();
        if h > 0 && w > len {
            let (x0, y) = ((w - len) / 2, h - 1);
            for (i, ch) in text.chars().enumerate() {
                c.ch[y * w + x0 + i] = ch;
                c.col[y * w + x0 + i] = HIVE_EYE;
            }
        }
    }
    c
}

/// Plays the animation; returns early on any key press.
/// `update` delivers the newer release tag, if any, to advertise on the last row.
pub fn play(term: &mut DefaultTerminal, update: &Receiver<String>) -> Result<()> {
    let size = term.size()?;
    if size.width < 40 || size.height < 14 {
        return Ok(());
    }
    let mut anim = Anim::new();
    let mut t = 0.0;
    let mut hint = None;
    while t < END_T {
        if let Ok(tag) = update.try_recv() {
            hint = Some(tr_fmt!(
                "Nueva versión {tag} disponible: pulsa Shift+U para actualizar",
                "New version {tag} available: press Shift+U to update"
            ));
        }
        let start = Instant::now();
        anim.step(t);
        term.draw(|f| {
            let area = f.area();
            let c = render(
                &anim,
                t,
                area.width as usize,
                area.height as usize,
                hint.as_deref(),
            );
            let buf = f.buffer_mut();
            for y in 0..c.h {
                for x in 0..c.w {
                    let i = y * c.w + x;
                    let mut style = Style::reset();
                    if let Some((n, bold)) = c.col[i] {
                        style = style.fg(Color::Indexed(n));
                        if bold {
                            style = style.add_modifier(Modifier::BOLD);
                        }
                    }
                    if let Some(cell) = buf.cell_mut((area.x + x as u16, area.y + y as u16)) {
                        cell.set_char(c.ch[i]).set_style(style);
                    }
                }
            }
        })?;
        t += DT;
        // Polling doubles as the frame timer.
        while let Some(left) = FRAME.checked_sub(start.elapsed()) {
            if event::poll(left)? {
                if let Event::Key(k) = event::read()?
                    && k.kind != KeyEventKind::Release
                {
                    return Ok(());
                }
            } else {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swarm_locks_into_hive_and_shows_banner() {
        let mut a = Anim::new();
        let mut t = 0.0;
        while t < END_T {
            a.step(t);
            t += DT;
        }
        for (r, (hx, hy)) in a.swarm.iter().zip(&a.hive) {
            assert!(r.pos.iter().all(|c| c.is_finite()));
            assert!((r.pos[1] - hy).abs() < 1.0 && r.pos[0].abs() <= hx.abs() + 1.0);
        }
        let c = render(&a, END_T - DT, 80, 24, Some("update hint"));
        let text: String = c.ch.iter().collect();
        assert!(text.contains("By E.Salmeron and N.kruk"));
        assert!(text.contains("update hint"));
    }
}
