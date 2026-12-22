//! Startup animation: a galaxy of micro-drones implodes, blasts and builds a 3D HIVE logo over an
//! animated nebula, city and honeycomb floor. Enter or Esc skips it.
//! Everything is a pure function of the time `t` in seconds, so slow terminals drop frames
//! instead of playing in slow motion.

use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::crossterm::cursor;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use ratatui::style::{Color, Style};
use std::f32::consts::TAU;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

type V3 = [f32; 3];
type Rgb = [f32; 3];

/// Frame cap for fast terminals.
const FRAME: Duration = Duration::from_millis(16);
/// Slower frames than this lower the color detail.
const SLOW_FRAME: f32 = 0.022;
const BANNER_TEXT: &str = "   By E.Salmeron and N.Kruk   ";

// The cuts land on bar lines of the 150 BPM chiptune (1.6 s per bar).
const BEAT: f32 = 0.4;
const IMPLODE: f32 = 2.2;
const BLAST: f32 = 3.2;
const LOCK: f32 = 4.8;

/// Distance from the camera to the logo, in world units.
const DIST: f32 = 30.0;
/// Half the thickness of the extruded logo.
const THICK: f32 = 1.7;
const DRONES: usize = 9000;
const STARS: usize = 700;
const EMBERS: usize = 400;
const ROBOTS: usize = 10;

const RAMP: [char; 20] = [
    ' ', '.', '\'', '`', ',', ':', ';', '-', '~', '+', '=', '*', 'o', 'x', 'X', '%', '&', '#', '8',
    '@',
];

const WHITE: Rgb = [1.0, 1.0, 1.0];
const INK: Rgb = [0.03, 0.01, 0.07];
const CYAN: Rgb = [0.25, 0.92, 1.0];
const MAGENTA: Rgb = [1.0, 0.25, 0.82];
const VIOLET: Rgb = [0.45, 0.2, 0.95];
const GOLD: Rgb = [1.0, 0.78, 0.2];
const ORANGE: Rgb = [1.0, 0.42, 0.12];
const ROBOT_COLORS: [Rgb; 4] = [
    [0.3, 0.85, 0.45],
    [0.35, 0.7, 1.0],
    [0.75, 0.55, 1.0],
    [1.0, 0.6, 0.3],
];

/// The header's robot at four sizes: left half, center column last; `sprite_char` mirrors the rest.
/// `B` body, `E` ear, `x` screen, `*` antenna spark, `h` blush. In the eyes `q`, `j`, `v`, `w` are
/// golden `d`, `b`, `Y`, `P` corners, `o` and `u` the lids, `H` the sides and `p` the space around
/// the pupil. The last two rows are the feet of each step of the dance.
const ROBOT_XL: &[&str] = &[
    "            (*",
    "             |",
    "     dBBBBBBBB",
    "   dBBBBBBBBBB",
    "  dBBBxxxxxxxx",
    "dEBBxxxqojxxxx",
    "EEBBxxHp●pHxxx",
    "EEBBxxxvuwxxxx",
    "YEBBxhhxxxx╰──",
    "  YBBBxxxxxxxx",
    "   YBBBBBBBBBB",
    "     YBBBBBBBB",
    "     dBBBBb   ",
    "   dBBBBb     ",
];
const ROBOT_L: &[&str] = &[
    "        (*",
    "         |",
    "   dBBBBBB",
    " dBBBBBBBB",
    "EBBxqojxxx",
    "EBxHp●pHxx",
    "EBxxvuwxxx",
    "EBBhhxxx╰─",
    " YBBBBBBBB",
    "   YBBBBBB",
    "   dBBb   ",
    "  dBBb    ",
];
const ROBOT_M: &[&str] = &["    *", " dBBB", "EBx◉x", " YBBB", "  BB ", " BB  "];
const ROBOT_S: &[&str] = &["  *", "dBB", "B◉x", "YBB", " ╯ ", " ╰ "];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
    fn uniform(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.next()
    }
}

fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let u = ((x - a) / (b - a)).clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

fn mix(a: V3, b: V3, u: f32) -> V3 {
    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * u)
}

fn scale(a: V3, s: f32) -> V3 {
    a.map(|v| v * s)
}

/// `a + b * s`
fn add(a: V3, b: V3, s: f32) -> V3 {
    std::array::from_fn(|k| a[k] + b[k] * s)
}

fn hash(x: i32, y: i32) -> f32 {
    let mut n = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
    n = (n ^ (n >> 15)).wrapping_mul(0x2C1B_3C6D);
    n = (n ^ (n >> 12)).wrapping_mul(0x297A_2D39);
    ((n ^ (n >> 15)) >> 8) as f32 / (1u32 << 24) as f32
}

fn noise(x: f32, y: f32) -> f32 {
    let (ix, iy) = (x.floor(), y.floor());
    let (fx, fy) = (x - ix, y - iy);
    let (ux, uy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (i, j) = (ix as i32, iy as i32);
    let top = hash(i, j) + (hash(i + 1, j) - hash(i, j)) * ux;
    let bottom = hash(i, j + 1) + (hash(i + 1, j + 1) - hash(i, j + 1)) * ux;
    top + (bottom - top) * uy
}

fn fbm(x: f32, y: f32, octaves: i32) -> f32 {
    let (mut sum, mut amp, mut freq) = (0.0, 0.5, 1.0);
    for k in 0..octaves {
        sum += amp * noise(x * freq + k as f32 * 17.3, y * freq - k as f32 * 9.1);
        amp *= 0.5;
        freq *= 2.1;
    }
    sum
}

/// Unit honeycomb: distance to the nearest edge (0..0.5) and the center of the containing cell.
fn hex(x: f32, y: f32) -> (f32, f32, f32) {
    const H: f32 = 1.732_050_8;
    let near = |ox: f32, oy: f32| {
        (
            (x - ox).rem_euclid(1.0) - 0.5,
            (y - oy).rem_euclid(H) - H * 0.5,
        )
    };
    let (a, b) = (near(0.0, 0.0), near(0.5, H * 0.5));
    let g = if a.0 * a.0 + a.1 * a.1 < b.0 * b.0 + b.1 * b.1 {
        a
    } else {
        b
    };
    let d = g.0.abs().max(g.0.abs() * 0.5 + g.1.abs() * (H * 0.5));
    (0.5 - d, x - g.0, y - g.1)
}

/// Whether a point of the logo plane (x in -18.5..18.5, y in -5..5) is inside the word HIVE.
fn in_logo(x: f32, y: f32) -> bool {
    if y.abs() > 5.0 || x.abs() > 18.5 {
        return false;
    }
    if x < -9.0 {
        return !(-15.5..=-12.0).contains(&x) || y.abs() < 1.35;
    }
    if x < -3.5 {
        return x > -6.75;
    }
    if x < 9.2 {
        let arm = (y + 5.0) * 0.39;
        return ((x - 3.6).abs() - arm).abs() < 1.7;
    }
    x > 10.7 && (x < 13.8 || y.abs() > 2.7 || (y.abs() < 1.2 && x < 17.2))
}

/// Rotation of the logo: a fast entry spin that settles into a gentle sway.
fn logo_angles(t: f32) -> (f32, f32) {
    let settle = 1.0 - smooth(BLAST, LOCK + 0.3, t);
    (
        (t * 0.9).sin() * 0.3 + settle * 2.2,
        (t * 0.63).cos() * 0.13 - 0.05,
    )
}

fn rotate(p: V3, (yaw, pitch): (f32, f32)) -> V3 {
    let (cy, sy, cp, sp) = (yaw.cos(), yaw.sin(), pitch.cos(), pitch.sin());
    let (y, z) = (p[1] * cp - p[2] * sp, p[1] * sp + p[2] * cp);
    [p[0] * cy + z * sy, y, -p[0] * sy + z * cy]
}

fn unrotate(p: V3, (yaw, pitch): (f32, f32)) -> V3 {
    let (cy, sy, cp, sp) = (yaw.cos(), yaw.sin(), pitch.cos(), pitch.sin());
    let (x, z) = (p[0] * cy - p[2] * sy, p[0] * sy + p[2] * cy);
    [x, p[1] * cp + z * sp, -p[1] * sp + z * cp]
}

struct Drone {
    radius: f32,
    angle: f32,
    height: f32,
    dir: V3,
    delay: f32,
    /// Point on the logo, or `None` for the drones that end up in the ring around it.
    target: Option<V3>,
    col: Rgb,
    seed: f32,
}

impl Drone {
    fn pos(&self, t: f32) -> V3 {
        if t < BLAST {
            let pull = ((t - IMPLODE) / (BLAST - IMPLODE)).clamp(0.0, 1.0).powi(2);
            let r = self.radius * (1.0 - 0.97 * pull) * smooth(-0.6, 0.9, t);
            let a = self.angle + t * (0.5 + 9.0 / (self.radius + 4.0)) + pull * 7.0;
            let disc = [a.cos() * r, self.height * (1.0 - pull), a.sin() * r];
            return rotate(disc, (0.0, -0.5 + 0.12 * (t * 0.8).sin()));
        }
        let age = t - BLAST;
        let burst = scale(self.dir, 1.0 - (-3.5 * age).exp());
        let home = match self.target {
            Some(p) => rotate(p, logo_angles(t)),
            None => {
                let a = self.angle + age * (0.35 + self.seed * 0.25);
                let r = 0.85 + 0.25 * self.seed;
                let z = a.sin() * 13.0 * r;
                [a.cos() * 30.0 * r, z * 0.62 + self.height * 0.3, z]
            }
        };
        mix(burst, home, smooth(self.delay, self.delay + 0.9, age))
    }
}

struct Anim {
    drones: Vec<Drone>,
    /// Random unit triples that seed stars, embers and robots.
    seeds: Vec<V3>,
}

impl Anim {
    fn new() -> Self {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let drones = (0..DRONES)
            .map(|i| {
                let radius = 1.0 + 27.0 * rng.next().powf(0.8);
                let arm = (i % 3) as f32 * TAU / 3.0;
                let spread = rng.next() * rng.next() * 1.6;
                let (theta, up) = (rng.uniform(0.0, TAU), rng.uniform(-1.0, 1.0));
                let flat = (1.0 - up * up).sqrt();
                let reach = rng.uniform(8.0, 34.0);
                let target = (i % 5 < 3).then(|| {
                    loop {
                        let (x, y) = (rng.uniform(-18.5, 18.5), rng.uniform(-5.0, 5.0));
                        if in_logo(x, y) {
                            let z = if rng.next() < 0.7 {
                                -1.0
                            } else {
                                rng.uniform(-1.0, 1.0)
                            };
                            return [x, y, z * (THICK + 0.1)];
                        }
                    }
                });
                let heat = radius / 28.0;
                let col = if heat < 0.35 {
                    mix(WHITE, GOLD, heat / 0.35)
                } else if heat < 0.65 {
                    mix(GOLD, MAGENTA, (heat - 0.35) / 0.3)
                } else {
                    mix(MAGENTA, CYAN, (heat - 0.65) / 0.35)
                };
                Drone {
                    radius,
                    angle: arm - radius * 0.2 + spread,
                    height: rng.uniform(-1.0, 1.0) * (0.6 + 40.0 / (radius * radius + 14.0)),
                    dir: [
                        theta.cos() * flat * reach * 1.3,
                        up * reach * 0.6,
                        theta.sin() * flat * reach * 0.7,
                    ],
                    delay: rng.uniform(0.15, 0.7),
                    target,
                    col,
                    seed: rng.next(),
                }
            })
            .collect();
        let seeds = (0..STARS.max(EMBERS).max(ROBOTS))
            .map(|_| [rng.next(), rng.next(), rng.next()])
            .collect();
        Anim { drones, seeds }
    }

    fn robot_pos(&self, i: usize, t: f32) -> V3 {
        let [a, b, c] = self.seeds[i];
        let ang = a * TAU + t * (0.8 + b * 0.7);
        let rad = 9.0 + c * 21.0;
        let wild = [
            ang.cos() * rad * 1.25,
            (b - 0.5) * 20.0 + (t * 2.1 + a * 9.0).sin() * 2.5,
            ang.sin() * rad * 0.8,
        ];
        let pull = ((t - IMPLODE) / (BLAST - IMPLODE)).clamp(0.0, 1.0).powi(2);
        if t < BLAST {
            // Fall back while being pulled, so the core stays in view.
            return add(scale(wild, 1.0 - 0.6 * pull), [0.0, 0.0, 1.0], pull * 14.0);
        }
        let age = t - BLAST;
        let thrown = scale(wild, 0.3 + 1.3 * (1.0 - (-3.0 * age).exp()));
        let home = if i < 2 {
            // Two sentinels flank the banner.
            let side = if i == 0 { -1.0 } else { 1.0 };
            [
                side * (13.6 + (t * 1.1 + a * 6.0).sin() * 0.4),
                -9.2 + (t * 2.3 + b * 6.0).sin() * 0.5,
                -3.0,
            ]
        } else {
            // Fly far away over the logo or close under it, not behind it.
            let (lane, depth, reach) = if i.is_multiple_of(3) {
                (16.5 + b, 40.0, 2.0)
            } else {
                (-14.0 - 6.0 * b, 15.0, 1.0)
            };
            let orbit = a * TAU + t * (0.18 + b * 0.22);
            [
                orbit.cos() * (22.0 + c * 22.0) * reach,
                lane + (t * 1.7 + c * 9.0).sin() * 0.9,
                depth + orbit.sin() * 9.0 / reach,
            ]
        };
        mix(thrown, home, smooth(0.4, 1.9, age))
    }
}

#[derive(Clone, Copy)]
struct Cell {
    ch: char,
    fg: Rgb,
    bg: Rgb,
    z: f32,
    /// Braille mask of the particles in the cell, and their brightest color.
    dots: u8,
    dot: Rgb,
    /// Part of a robot: particles would punch holes in it.
    sprite: bool,
}

struct Canvas {
    w: usize,
    h: usize,
    cells: Vec<Cell>,
}

impl Canvas {
    fn cell(&mut self, x: i32, y: i32) -> Option<&mut Cell> {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h {
            return None;
        }
        self.cells.get_mut(y as usize * self.w + x as usize)
    }

    /// Lights one braille dot (2x4 per cell) unless something nearer covers the cell.
    fn splat(&mut self, (x, y, z): (f32, f32, f32), col: Rgb) {
        const BITS: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
        let (sx, sy) = ((x * 2.0).floor() as i32, (y * 4.0).floor() as i32);
        if let Some(c) = self.cell(sx.div_euclid(2), sy.div_euclid(4))
            && z < c.z
            && !c.sprite
        {
            c.dots |= BITS[sy.rem_euclid(4) as usize][sx.rem_euclid(2) as usize];
            c.dot = std::array::from_fn(|k| c.dot[k].max(col[k]));
        }
    }

    fn text(&mut self, x: usize, y: usize, text: &str, fg: Rgb) {
        for (i, ch) in text.chars().enumerate() {
            if let Some(c) = self.cell((x + i) as i32, y as i32) {
                *c = Cell {
                    ch,
                    fg,
                    bg: INK,
                    z: 0.0,
                    dots: 0,
                    dot: INK,
                    sprite: false,
                };
            }
        }
    }
}

/// Screen layout and projection for one frame.
struct View {
    t: f32,
    w: f32,
    h: f32,
    /// Rows per world unit at the logo plane.
    s: f32,
    /// Row of the logo center.
    cy: f32,
    horizon: f32,
    beat: f32,
    angles: (f32, f32),
}

impl View {
    fn new(t: f32, w: usize, h: usize) -> Self {
        let (w, h) = (w as f32, h as f32);
        View {
            t,
            w,
            h,
            s: (w * 0.78 / 74.0).min(h * 0.038),
            cy: h * 0.34,
            horizon: (h * 0.66).round(),
            beat: (-(t.rem_euclid(BEAT)) * 7.0).exp(),
            angles: logo_angles(t),
        }
    }

    fn project(&self, p: V3) -> Option<(f32, f32, f32)> {
        let z = p[2] + DIST;
        if z <= 1.5 {
            return None;
        }
        let k = self.s * DIST / z;
        // Terminal cells are ~2x taller than wide.
        Some((self.w * 0.5 + p[0] * k * 2.0, self.cy - p[1] * k, z))
    }

    /// Color and depth of the logo at a screen point.
    fn logo(&self, sx: f32, sy: f32) -> Option<(Rgb, f32)> {
        let solid = smooth(BLAST + 0.75, LOCK, self.t);
        let (px, py) = (
            (sx - self.w * 0.5) / (2.0 * self.s),
            (self.cy - sy) / self.s,
        );
        if solid <= 0.0 || px.abs() > 25.0 || py.abs() > 9.0 {
            return None;
        }
        let o = unrotate([0.0, 0.0, -DIST], self.angles);
        let d = unrotate([px, py, DIST], self.angles);
        if d[2].abs() < 1e-3 {
            return None;
        }
        // The entry spin can show the logo from behind: march from whichever face is nearer.
        let front = -THICK * d[2].signum();
        const STEPS: i32 = 12;
        for k in 0..=STEPS {
            let z = front * (1.0 - 2.0 * k as f32 / STEPS as f32);
            let l = (z - o[2]) / d[2];
            let (x, y) = (o[0] + d[0] * l, o[1] + d[1] * l);
            if !in_logo(x, y) {
                continue;
            }
            let grain = noise(x * 1.3 + 40.0, y * 1.3 + z);
            if grain > solid * 1.05 {
                return None;
            }
            let up = (y + 5.0) / 10.0;
            let mut col = if up > 0.5 {
                mix(GOLD, [1.0, 0.97, 0.7], (up - 0.5) * 2.0)
            } else {
                mix(MAGENTA, GOLD, smooth(0.0, 1.0, up * 2.0))
            };
            if k > 0 {
                let depth = k as f32 / STEPS as f32;
                let rib = if (z * 2.4).rem_euclid(1.0) < 0.35 {
                    0.6
                } else {
                    1.0
                };
                col = scale(
                    mix([0.75, 0.2, 0.6], VIOLET, depth),
                    (0.75 - 0.4 * depth) * rib,
                );
            } else if !in_logo(x - 0.32, y) || !in_logo(x, y + 0.42) {
                col = mix(col, WHITE, 0.75);
            } else if !in_logo(x + 0.32, y) || !in_logo(x, y - 0.42) {
                col = scale(col, 0.4);
            } else {
                let (edge, cx, cy) = hex(x / 1.5, y / 1.5);
                let id = hash((cx * 2.0).round() as i32, (cy * 2.0).round() as i32);
                let glow = (self.t * (1.5 + id * 3.0) + id * TAU).sin() * 0.5 + 0.5;
                col = scale(col, if edge < 0.1 { 0.42 } else { 0.8 + 0.25 * glow });
                let sweep = (x + y * 0.8 + 30.0 - (self.t - LOCK) * 32.0).rem_euclid(103.0);
                col = mix(
                    col,
                    WHITE,
                    (1.0 - (sweep - 4.0).abs() / 4.0).max(0.0) * 0.85,
                );
                col = scale(col, 1.0 + self.beat * 0.18);
            }
            let forming =
                smooth(0.12, 0.0, solid * 1.05 - grain) * (1.0 - smooth(0.97, 1.0, solid));
            return Some((mix(col, WHITE, forming), l * DIST));
        }
        None
    }

    fn sky(&self, x: f32, y: f32) -> Rgb {
        // Slow gas needs no 30 fps; stepping it leaves most sky cells unchanged between frames.
        let t = (self.t * 10.0).floor() / 10.0;
        let (u, v) = (x / self.h * 1.6, y / self.h * 3.2);
        let warp = fbm(u * 1.3 + t * 0.10, v * 1.3 - t * 0.06, 3);
        let n = fbm(
            u * 1.8 + warp * 2.6 - t * 0.13,
            v * 1.8 + warp * 1.9 + t * 0.05,
            4,
        );
        let m = noise(u * 0.9 - t * 0.09 + 30.0, v * 0.9 + warp * 2.0);
        let gas = smooth(0.25, 0.7, n);
        let hue = if m < 0.5 {
            mix([0.12, 0.25, 0.95], VIOLET, m * 2.0)
        } else {
            mix(VIOLET, MAGENTA, (m - 0.5) * 2.0)
        };
        let mut col = add([0.07, 0.045, 0.19], hue, gas * 1.05);
        col = add(col, CYAN, smooth(0.55, 0.8, n) * 0.7);
        // Dark filaments give the gas its fine detail.
        col = scale(col, 0.55 + 0.45 * smooth(0.0, 0.09, (warp - 0.45).abs()));
        let low = (y / self.horizon).clamp(0.0, 1.0);
        add(col, mix(MAGENTA, ORANGE, low.powi(8)), low.powi(5) * 0.55)
    }

    /// Two parallax layers of towers with flickering windows.
    fn city(&self, x: usize, y: usize) -> Option<(char, Rgb, Rgb)> {
        let up = self.horizon - 1.0 - y as f32;
        for (layer, width, tall, speed) in [(0, 9.0, 0.15, 2.4), (1, 6.0, 0.25, 1.1)] {
            let u = x as f32 + (self.t * speed).floor() + 500.0;
            let id = (u / width).floor() as i32;
            let seed = hash(id, 70 + layer);
            let top = (self.h * tall * (0.3 + 0.7 * seed) + self.beat * seed * 1.6).floor();
            let col = u.rem_euclid(width) as i32;
            if up > top {
                let mast = seed > 0.55 && col == width as i32 / 2 && up <= top + 2.0;
                if mast {
                    let blink = (self.t * 2.0 + seed * 9.0).sin() > 0.0;
                    let tip = up > top + 1.0;
                    let fg = if tip && blink {
                        [1.0, 0.2, 0.25]
                    } else {
                        VIOLET
                    };
                    return Some((if tip { '•' } else { '│' }, fg, INK));
                }
                continue;
            }
            let wall = if layer == 0 {
                [0.05, 0.02, 0.13]
            } else {
                [0.13, 0.05, 0.25]
            };
            let neon = [CYAN, MAGENTA, GOLD][(seed * 47.0) as usize % 3];
            let dim = if layer == 0 { 1.0 } else { 0.55 };
            if up == top {
                return Some(('▀', scale(neon, dim), wall));
            }
            if col == 0 {
                return Some(('▌', scale(neon, 0.35 * dim), wall));
            }
            let pane = hash(u.floor() as i32 * 31 + layer, up as i32);
            let on = pane > 0.4 && noise(pane * 900.0, self.t * 0.7) > 0.35;
            let ch = [':', '=', '▪', '"', '¦'][(pane * 73.0) as usize % 5];
            let light = if pane > 0.8 { neon } else { [1.0, 0.72, 0.38] };
            return Some((
                ch,
                scale(if on { light } else { VIOLET }, if on { dim } else { 0.35 }),
                wall,
            ));
        }
        None
    }

    /// Honeycomb floor: scrolling cells, beat waves and the mirrored logo.
    fn floor(&self, x: f32, y: f32) -> Rgb {
        let below = y + 0.6 - self.horizon;
        let z = self.h * 0.9 / below;
        let wx = (x - self.w * 0.5) / self.h * z * 1.1;
        let (edge, cx, cz) = hex(wx * 0.5, z * 0.5 + self.t * 1.3);
        let id = hash((cx * 2.0).round() as i32, (cz * 2.0).round() as i32);
        let near = smooth(26.0, 3.0, z);
        let tone = mix(
            MAGENTA,
            CYAN,
            (0.5 + 0.5 * (cx * 0.35 + self.t * 0.7).sin()) * near,
        );
        let line = smooth(0.07 + z * 0.008, 0.02, edge);
        let mut col = add([0.07, 0.02, 0.14], tone, line * (0.35 + 0.65 * near));
        let dist = (cx * cx + (cz - self.t * 1.3 - 3.0).powi(2)).sqrt();
        let wave = (dist * 0.22 - self.t / BEAT * 0.5).rem_euclid(1.0);
        col = add(col, tone, wave.powi(4) * 0.4 * (0.3 + id));
        let lit = smooth(0.72, 1.0, noise(id * 300.0, self.t * 1.4));
        col = add(
            col,
            mix(ORANGE, GOLD, id),
            lit * 0.8 * smooth(0.02, 0.2, edge),
        );
        let mirror = self.horizon + 0.35 * self.h * 0.1;
        let ripple = (y * 1.7 + self.t * 5.0).sin() * (0.4 + below * 0.12);
        if let Some((c, _)) = self.logo(x + ripple, self.cy + 5.6 * self.s - (y - mirror) * 1.15) {
            col = add(col, c, 0.42 * smooth(self.h * 0.34, 0.0, below));
        }
        add(
            col,
            mix(MAGENTA, ORANGE, 0.5),
            smooth(4.0, 0.0, below) * 0.5,
        )
    }

    /// Light from the core, the blast flash and the shockwaves, added to the scenery.
    fn light(&self, x: f32, y: f32) -> Rgb {
        let (dx, dy) = ((x - self.w * 0.5) / (2.0 * self.s), (y - self.cy) / self.s);
        let r = (dx * dx + dy * dy).sqrt();
        let mut col = [0.0; 3];
        let core = if self.t < BLAST {
            0.25 + 0.1 * self.beat + 1.4 * smooth(IMPLODE, BLAST, self.t)
        } else {
            1.6 * (-(self.t - BLAST) * 1.8).exp()
        };
        if core > 0.01 {
            let a = dy.atan2(dx);
            let ray = noise((a + TAU) * 6.0 + self.t * 0.8, self.t * 1.5).powi(2);
            col = add(col, [1.0, 0.85, 0.6], core * 1.3 * (-r * r / 14.0).exp());
            col = add(
                col,
                mix(ORANGE, MAGENTA, (r / 20.0).min(1.0)),
                core * ray * (-r / 13.0).exp(),
            );
        }
        for (start, speed, gain) in [
            (BLAST, 34.0, 1.3),
            (BLAST + 0.2, 26.0, 0.8),
            (LOCK, 30.0, 0.9),
        ] {
            let age = self.t - start;
            if (0.0..2.0).contains(&age) {
                let d = (r - age * speed) / (1.0 + age * 2.0);
                let ring = (-d * d).exp() * gain * (1.0 - age / 2.0);
                col = add(col, mix(CYAN, WHITE, ring.min(1.0)), ring);
            }
        }
        if self.t >= BLAST {
            col = add(col, WHITE, 1.5 * (-(self.t - BLAST) * 9.0).exp());
        }
        if self.t >= LOCK {
            col = add(col, GOLD, 0.5 * (-(self.t - LOCK) * 7.0).exp());
        }
        col
    }

    fn backdrop(&self, x: usize, y: usize) -> Cell {
        let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
        let light = self.light(fx, fy);
        // Static dither: breaks the glyph ramp out of flat bands.
        let grain = hash(x as i32, y as i32);
        let mut cell = if fy > self.horizon {
            shade(add(self.floor(fx, fy), light, 0.4), 0.3, grain)
        } else if let Some((ch, fg, bg)) = self.city(x, y) {
            Cell {
                ch,
                fg: add(fg, light, 0.6),
                bg: add(bg, light, 0.25),
                z: 1e9,
                dots: 0,
                dot: [0.0; 3],
                sprite: false,
            }
        } else {
            let mut sky = self.sky(fx, fy);
            // A darker halo keeps the finished logo readable.
            let (dx, dy) = (
                (fx - self.w * 0.5) / (46.0 * self.s),
                (fy - self.cy) / (9.0 * self.s),
            );
            let halo = smooth(1.2, 0.5, (dx * dx + dy * dy).sqrt()) * smooth(BLAST, LOCK, self.t);
            sky = scale(sky, 1.0 - 0.6 * halo);
            shade(add(sky, light, 1.0), 0.36, grain)
        };

        // 2x2 supersampling: full cells get an ASCII texture, borders a matching quadrant block.
        const QUADS: [char; 16] = [
            ' ', '▘', '▝', '▀', '▖', '▌', '▞', '▛', '▗', '▚', '▐', '▜', '▄', '▙', '▟', '█',
        ];
        let (mut mask, mut sum, mut z) = (0usize, [0.0; 3], 1e9f32);
        for (k, (ox, oy)) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)]
            .into_iter()
            .enumerate()
        {
            if let Some((c, d)) = self.logo(x as f32 + ox, y as f32 + oy) {
                mask |= 1 << k;
                sum = add(sum, c, 1.0);
                z = z.min(d);
            }
        }
        if mask != 0 {
            let col = scale(sum, 1.0 / mask.count_ones() as f32);
            cell = if mask == 15 {
                let mut c = shade(col, 0.72, grain);
                c.fg = add(scale(c.fg, 1.15), WHITE, 0.08);
                c
            } else {
                Cell {
                    ch: QUADS[mask],
                    fg: col,
                    ..cell
                }
            };
            cell.z = z;
        }
        cell
    }
}

/// Turns a color into a glyph of matching density over a dimmed background.
fn shade(col: Rgb, bg: f32, grain: f32) -> Cell {
    let lum = (col[0] * 0.35 + col[1] * 0.45 + col[2] * 0.2 + (grain - 0.5) * 0.09).clamp(0.0, 1.0);
    let i = (lum.powf(0.62) * 1.12 * (RAMP.len() - 1) as f32) as usize;
    Cell {
        ch: RAMP[i.clamp(1, RAMP.len() - 1)],
        fg: scale(col, 1.25),
        bg: scale(col, bg),
        z: 1e9,
        dots: 0,
        dot: [0.0; 3],
        sprite: false,
    }
}

fn sprite_char(row: &[char], x: usize) -> char {
    if x < row.len() {
        return row[x];
    }
    match row[2 * row.len() - 2 - x] {
        'd' => 'b',
        'b' => 'd',
        '(' => ')',
        'Y' => 'P',
        'q' => 'j',
        'j' => 'q',
        'v' => 'w',
        'w' => 'v',
        '╯' => '╰',
        '╰' => '╯',
        ch => ch,
    }
}

fn draw_robot(c: &mut Canvas, v: &View, i: usize, p: V3) {
    let Some((x, y, z)) = v.project(p) else {
        return;
    };
    let sprite = match 6.0 * v.s * DIST / z {
        r if r >= 13.0 => ROBOT_XL,
        r if r >= 7.5 => ROBOT_L,
        r if r >= 4.2 => ROBOT_M,
        _ => ROBOT_S,
    };
    let step = ((v.t / BEAT) as usize + i) % 2;
    let blink = (v.t * 0.4 + i as f32 * 0.37).fract() < 0.05;
    let fog = smooth(24.0, 62.0, z) * 0.35;
    let body = ROBOT_COLORS[i % ROBOT_COLORS.len()];
    let rows = sprite.len() - 1;
    let sprite: Vec<Vec<char>> = (0..rows)
        .map(|ry| {
            let row = sprite[if ry == rows - 1 { ry + step } else { ry }];
            let half: Vec<char> = row.chars().collect();
            (0..half.len() * 2 - 1)
                .map(|x| sprite_char(&half, x))
                .collect()
        })
        .collect();
    let cols = sprite[0].len();
    let left = x as i32 - cols as i32 / 2;
    let top = y as i32 - rows as i32 / 2;
    let is_screen = |ch: char| !matches!(ch, ' ' | 'B' | 'E' | 'd' | 'b' | 'Y' | 'P');

    // Cast shadow, down and to the right of the light.
    for (ry, row) in sprite.iter().enumerate().skip(1) {
        for (rx, _) in row.iter().enumerate().filter(|(_, ch)| **ch != ' ') {
            if let Some(cell) = c.cell(left + rx as i32 + 2, top + ry as i32 + 1)
                && z < cell.z
            {
                cell.fg = scale(cell.fg, 0.4);
                cell.bg = scale(cell.bg, 0.4);
            }
        }
    }

    for (ry, row) in sprite.iter().enumerate() {
        let down = ry as f32 / (rows - 1) as f32;
        let glass = mix(INK, scale(body, 0.3), down * down);
        for (rx, &part) in row.iter().enumerate() {
            // Round volume lit from the top left, with a bevel around the screen.
            let (across, tall) = (rx as f32 / (cols - 1) as f32 * 2.0 - 1.0, down * 2.0 - 1.0);
            let mut lum = 0.68 - 0.24 * across * across.abs() - 0.32 * tall;
            if ry > 2 && is_screen(sprite[ry - 1][rx]) {
                lum += 0.25;
            }
            if ry > 1 && ry + 1 < rows && is_screen(sprite[ry + 1][rx]) {
                lum -= 0.2;
            }
            if part == 'E' {
                lum -= 0.15;
            }
            if (rx as f32 + ry as f32 * 2.0 - v.t * 16.0).rem_euclid(64.0) < 3.0 {
                lum += 0.4;
            }
            // Glyphs dither the light; colors go in few bands because they are what costs.
            let grain = hash(rx as i32 + i as i32 * 64, ry as i32);
            let weave = RAMP[(9.0 + lum.clamp(0.0, 1.0) * 8.0 + grain * 2.9) as usize];
            let band = (lum * 5.0).round().clamp(0.0, 5.0) / 5.0;
            let shell = if band < 0.5 {
                mix(scale(VIOLET, 0.6), body, band * 2.0)
            } else {
                mix(body, WHITE, (band - 0.5) * 0.9)
            };
            let eye_top = mix(GOLD, WHITE, 0.45);
            let eye_low = mix(GOLD, ORANGE, 0.75);
            let (ch, col, bg) = match part {
                ' ' => continue,
                'B' | 'E' => (
                    weave,
                    scale(shell, 1.2),
                    Some(scale(shell, 0.3 + 0.4 * band)),
                ),
                'h' => ('/', MAGENTA, Some(glass)),
                '*' => (['*', '⌁'][step], mix(GOLD, WHITE, v.beat), None),
                '(' | ')' => (part, scale(GOLD, 0.35 + 0.65 * v.beat), None),
                'q' | 'j' | 'v' | 'w' | 'o' | 'u' if blink => (' ', INK, Some(glass)),
                'H' | 'p' | '●' | '◉' if blink => ('-', GOLD, Some(glass)),
                'x' | 'p' => (' ', INK, Some(glass)),
                'q' => ('d', eye_top, Some(glass)),
                'j' => ('b', eye_top, Some(glass)),
                'o' => ('8', eye_top, Some(glass)),
                'v' => ('Y', eye_low, Some(glass)),
                'w' => ('P', eye_low, Some(glass)),
                'u' => ('8', eye_low, Some(glass)),
                'H' => ('8', GOLD, Some(glass)),
                '●' | '◉' => (part, GOLD, Some(glass)),
                '╰' | '╯' | '─' if ry < rows - 1 => (part, GOLD, Some(glass)),
                edge => (edge, shell, None),
            };
            if let Some(cell) = c.cell(left + rx as i32, top + ry as i32)
                && z < cell.z
            {
                cell.ch = ch;
                cell.fg = mix(col, VIOLET, fog);
                cell.bg = bg.map_or(scale(cell.bg, 0.6), |bg| mix(bg, INK, fog));
                cell.z = z;
                cell.sprite = true;
            }
        }
    }
}

fn draw_particles(c: &mut Canvas, a: &Anim, v: &View) {
    let t = v.t;
    // Star field in warp; the blast kicks it forward.
    let travel = t * 9.0 + 45.0 * smooth(BLAST, BLAST + 1.8, t);
    let streak = 0.4 + 7.0 * smooth(IMPLODE, BLAST, t) * (1.0 - smooth(BLAST + 0.3, LOCK, t));
    for (i, [a0, b0, c0]) in a.seeds.iter().take(STARS).enumerate() {
        let z = (c0 * 70.0 - travel).rem_euclid(70.0) - DIST + 2.0;
        let (x, y) = ((a0 - 0.5) * 130.0, (b0 - 0.35) * 60.0);
        let tint = [WHITE, CYAN, [1.0, 0.8, 0.95]][i % 3];
        let glow = (1.25 - (z + DIST) / 75.0) * (0.7 + 0.3 * (t * 5.0 + a0 * 40.0).sin());
        for k in 0..6 {
            let tail = k as f32 / 6.0;
            if let Some(p) = v.project([x, y, z + tail * streak])
                && p.1 < v.horizon
            {
                c.splat(p, scale(tint, glow * (1.0 - tail * 0.7)));
            }
        }
    }
    // Embers rising from the floor.
    for [a0, b0, c0] in a.seeds.iter().take(EMBERS) {
        let life = (b0 + t * (0.12 + c0 * 0.2)).fract();
        let x = v.w * (a0 + 0.015 * (t * 2.0 + c0 * 20.0).sin());
        let y = v.h * (1.0 - life * (0.35 + 0.35 * c0));
        c.splat(
            (x, y, 60.0),
            scale(mix(GOLD, ORANGE, life), 1.2 * (1.0 - life)),
        );
    }

    for i in 0..ROBOTS {
        for k in 1..14 {
            let back = k as f32 * 0.022;
            if let Some(p) = v.project(a.robot_pos(i, t - back)) {
                let col = if i % 2 == 0 { CYAN } else { MAGENTA };
                c.splat((p.0, p.1, p.2 + 1.0), scale(col, 1.0 - k as f32 / 15.0));
            }
        }
    }

    let count = (c.w * c.h * 9 / 10).clamp(1500, DRONES);
    let flying = t > IMPLODE && t < LOCK;
    for d in a.drones.iter().take(count) {
        let twinkle = 0.65 + 0.35 * (t * 6.0 + d.seed * 50.0).sin();
        // Once the logo is solid its drones only glint now and then.
        if t > LOCK && d.target.is_some() && (t * 0.6 + d.seed * 31.0).fract() > 0.05 {
            continue;
        }
        for k in 0..if flying { 3 } else { 1 } {
            let past = t - k as f32 * 0.02;
            if let Some(p) = v.project(d.pos(past)) {
                let near = (40.0 / p.2).clamp(0.5, 1.4);
                c.splat(p, scale(d.col, twinkle * near * (1.0 - k as f32 * 0.3)));
            }
        }
    }
}

/// ASCII stand-in for a braille mask, by height for lone dots and by density for the rest.
fn ascii_dots(dots: u8) -> char {
    match (dots.count_ones(), dots) {
        (1, 0x01 | 0x08) => '\'',
        (1, 0x40 | 0x80) => '.',
        (1, _) => '-',
        (n, _) => [':', '+', '*', 'x', '%', '#', '@'][n as usize - 2],
    }
}

fn render(a: &Anim, t: f32, w: usize, h: usize, braille: bool, hint: Option<&str>) -> Canvas {
    let v = View::new(t, w, h);
    let mut c = Canvas {
        w,
        h,
        cells: (0..w * h).map(|i| v.backdrop(i % w, i / w)).collect(),
    };
    for i in 0..ROBOTS {
        draw_robot(&mut c, &v, i, a.robot_pos(i, t));
    }
    draw_particles(&mut c, a, &v);
    for cell in &mut c.cells {
        if cell.dots != 0 {
            cell.ch = match char::from_u32(0x2800 + cell.dots as u32) {
                Some(ch) if braille => ch,
                _ => ascii_dots(cell.dots),
            };
            cell.fg = cell.dot;
            cell.bg = add(cell.bg, cell.dot, 0.02 * cell.dots.count_ones() as f32);
        }
    }

    let version = concat!("v", env!("CARGO_PKG_VERSION"));
    let inner = BANNER_TEXT.chars().count().max(version.len() + 6);
    if t >= LOCK && h >= 7 && w >= inner + 2 {
        let bar = "═".repeat(inner);
        let bx = (w - (inner + 2)) / 2;
        let logo_bottom = (v.cy + 6.4 * v.s) as usize + 1;
        let bottom_pad = if hint.is_some() { 3 } else { 2 };
        let by = (logo_bottom + 2).min(h.saturating_sub(5 + bottom_pad));
        let border = mix(MAGENTA, WHITE, v.beat * 0.5);
        let rows = [
            (format!("╔{bar}╗"), border),
            (format!("║{BANNER_TEXT:^inner$}║"), CYAN),
            (format!("║{:inner$}║", ""), border),
            (format!("║{version:^inner$}║"), GOLD),
            (format!("╚{bar}╝"), border),
        ];
        for (ro, (row, fg)) in rows.iter().enumerate() {
            c.text(bx, by + ro, row, *fg);
            c.text(
                bx,
                by + ro,
                &row.chars().take(1).collect::<String>(),
                border,
            );
            c.text(
                bx + inner + 1,
                by + ro,
                &row.chars().skip(inner + 1).collect::<String>(),
                border,
            );
        }
        let prompt = super::settings::tr(
            " ▶  PULSA ENTER PARA EMPEZAR  ◀ ",
            " ▶  PRESS ENTER TO START  ◀ ",
        );
        let plen = prompt.chars().count();
        let py = by + 6;
        if t >= LOCK + 0.4 && py < h - usize::from(hint.is_some()) && w > plen {
            let fg = mix(
                ORANGE,
                [1.0, 0.95, 0.5],
                0.5 + 0.5 * (t * TAU / (BEAT * 2.0)).cos(),
            );
            c.text((w - plen) / 2, py, prompt, fg);
        }
    }
    if let Some(hint) = hint {
        let text = format!(" {hint} ");
        let len = text.chars().count();
        if h > 0 && w > len {
            c.text((w - len) / 2, h - 1, &text, GOLD);
        }
    }
    c
}

/// Share of the cell its glyph covers, i.e. how much its foreground color shows.
fn ink(ch: char) -> f32 {
    match ch {
        ' ' => 0.0,
        '\u{2800}'..='\u{28ff}' => (ch as u32 & 0xff).count_ones() as f32 * 0.08,
        _ => RAMP
            .iter()
            .position(|&r| r == ch)
            .map_or(1.0, |i| 0.08 + i as f32 * 0.022),
    }
}

/// Gives neighboring cells of similar color one shared color, so the frame has at most about
/// `budget` color changes. Glyphs are nearly free for a terminal but color changes are not:
/// Terminal.app needs ~100 ms for a 200x55 frame that changes color in every cell.
fn merge_colors(c: &mut Canvas, budget: usize) {
    let inks: Vec<f32> = c.cells.iter().map(|c| ink(c.ch)).collect();
    let far = |a: Rgb, b: Rgb| {
        (0..3)
            .map(|k| (a[k].min(1.0) - b[k].min(1.0)).abs())
            .fold(0.0, f32::max)
    };
    let mut runs: Vec<(usize, Rgb, Rgb)> = Vec::with_capacity(c.cells.len());
    let mut tolerance = 0.03;
    loop {
        runs.clear();
        for (y, row) in c.cells.chunks(c.w.max(1)).enumerate() {
            let (mut len, mut weight, mut fg, mut bg) = (0usize, 0.0, [0.0; 3], [0.0; 3]);
            let mut sprite = false;
            for (cell, &ink) in row.iter().zip(&inks[y * c.w..]) {
                // The background is invisible behind a full block.
                let bare = if cell.ch == '█' { 0.0 } else { 1.0 };
                // Robots keep crisp edges and flat colors.
                let tolerance = if cell.sprite { 0.05 } else { tolerance };
                let fits = cell.sprite == sprite
                    && far(cell.fg, fg) * ink.min(weight * 1e3) <= tolerance
                    && far(cell.bg, bg) * bare * 1.4 <= tolerance;
                if len > 0 && !fits {
                    runs.push((len, fg, bg));
                    (len, weight) = (0, 0.0);
                }
                sprite = cell.sprite;
                len += 1;
                weight += ink;
                if ink > 0.0 {
                    fg = mix(fg, cell.fg, ink / weight);
                }
                if len == 1 || bare > 0.0 {
                    bg = mix(bg, cell.bg, 1.0 / len as f32);
                }
            }
            runs.push((len, fg, bg));
        }
        if runs.len() <= budget || tolerance > 0.6 {
            break;
        }
        tolerance *= 1.3;
    }
    let mut cells = c.cells.iter_mut();
    for (len, fg, bg) in runs {
        for cell in cells.by_ref().take(len) {
            (cell.fg, cell.bg) = (fg, bg);
        }
    }
}

/// Coarse steps keep neighboring cells equal, which cuts the escape codes sent per frame.
fn color(c: Rgb, truecolor: bool) -> Color {
    if truecolor {
        let [r, g, b] = c
            .map(|v| (v.clamp(0.0, 1.0) * 32.0).round() as u8)
            .map(|v| v.saturating_mul(8));
        return Color::Rgb(r, g, b);
    }
    // xterm's 6x6x6 cube jumps from 0 to 95 and then goes up in steps of 40.
    let [r, g, b] = c.map(|v| match v.clamp(0.0, 1.0) * 255.0 {
        v if v < 48.0 => 0,
        v => ((v - 55.0) / 40.0).round().max(1.0) as u8,
    });
    Color::Indexed(16 + 36 * r + 6 * g + b)
}

const SYNTH_SR: usize = 22_050;
const LOOP_SAMPLES: usize = 64 * 4 * (SYNTH_SR / 10);
/// Extra samples at both ends of the file that cross-fade consecutive copies.
const FADE_SAMPLES: usize = SYNTH_SR / 5;

struct Audio {
    children: Vec<Child>,
    path: PathBuf,
    next_at: Instant,
}

impl Audio {
    /// Starts the next copy `LOOP_SAMPLES` after the previous one, so its fade-in overlaps the
    /// previous copy's fade-out tail instead of waiting for the player to exit.
    fn keep_looping(&mut self) {
        self.children
            .retain_mut(|c| c.try_wait().ok().flatten().is_none());
        if Instant::now() >= self.next_at {
            self.next_at += Duration::from_secs_f64(LOOP_SAMPLES as f64 / SYNTH_SR as f64);
            self.children.extend(spawn_player(&self.path, "0.20"));
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn encode_wav(samples: &[i16], sr: usize) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&(sr as u32).to_le_bytes());
    wav.extend_from_slice(&((sr * 2) as u32).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

/// Synthesizes a seamless looping retro keygen chiptune (pulse lead + fast SID arpeggio +
/// triangle bass + drums) into a 16-bit mono 22050 Hz WAV buffer with zero external dependencies.
fn synth_keygen_wav() -> Vec<u8> {
    const SR: usize = SYNTH_SR;
    const STEP_SAMPLES: usize = SR / 10; // 150 BPM -> 100 ms per 16th note
    const LOOP_STEPS: usize = 64; // 4 bars = 6.4 s
    const TOTAL: usize = LOOP_SAMPLES + FADE_SAMPLES;

    let midi_hz = |m: u8| 440.0_f64 * 2.0_f64.powf((m as f64 - 69.0) / 12.0);
    // 8 half-bars: Am, F, C, G, Am, F, G, E7 (loops cleanly back to Am)
    const CHORDS: [[u8; 3]; 8] = [
        [57, 60, 64], // Am
        [53, 57, 60], // F
        [48, 52, 55], // C
        [55, 59, 62], // G
        [57, 60, 64], // Am
        [53, 57, 60], // F
        [55, 59, 62], // G
        [52, 56, 59], // E
    ];
    const BASS: [u8; 8] = [45, 41, 36, 43, 45, 41, 43, 40];
    #[rustfmt::skip]
    const LEAD: [u8; LOOP_STEPS] = [
        // Bar 0: Am -> F
        69,  0, 72,  0, 76,  0, 72, 76,  77,  0, 76,  0, 72,  0, 71,  0,
        // Bar 1: C -> G
        72,  0, 76, 79, 84,  0, 79,  0,  79, 76, 74,  0, 79,  0, 74, 71,
        // Bar 2: Am -> F
        72,  0, 69, 72, 76,  0, 81, 79,  77,  0, 76, 72, 77,  0, 76, 72,
        // Bar 3: G -> E7 turnaround back to Am
        74,  0, 79, 76, 74, 71, 67, 71,  76, 79, 80,  0, 83,  0, 80, 76,
    ];

    let mut samples = Vec::with_capacity(TOTAL);
    let (mut lead_ph, mut arp_ph, mut bass_ph, mut kick_ph) = (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
    let mut lfsr: u32 = 0xACE1;

    for i in 0..TOTAL {
        let step = (i / STEP_SAMPLES) % LOOP_STEPS;
        let in_step = i % STEP_SAMPLES;
        let st_t = in_step as f64 / STEP_SAMPLES as f64;
        let bar_slot = step / 8;

        // 1. Pulse lead (25% duty) with subtle vibrato and crisp envelope.
        let lead_note = LEAD[step];
        let lead = if lead_note > 0 {
            let vib =
                1.0 + 0.004 * (2.0 * std::f64::consts::PI * 6.5 * (i as f64 / SR as f64)).sin();
            lead_ph = (lead_ph + midi_hz(lead_note) * vib / SR as f64).fract();
            let env = (1.0 - st_t * 0.72).max(0.0);
            (if lead_ph < 0.25 { 1.0 } else { -1.0 }) * env * 0.28
        } else {
            0.0
        };

        // 2. Classic SID/keygen rapid 3-note chord arpeggio (12.5% thin pulse).
        let chord = CHORDS[bar_slot];
        let arp_note = chord[(i / (SR / 33)) % 3] + 12;
        arp_ph = (arp_ph + midi_hz(arp_note) / SR as f64).fract();
        let arp = (if arp_ph < 0.125 { 1.0 } else { -1.0 }) * 0.14;

        // 3. Driving octave-pumping triangle bass.
        let bass_note = BASS[bar_slot] + if step % 2 == 1 { 12 } else { 0 };
        bass_ph = (bass_ph + midi_hz(bass_note) / SR as f64).fract();
        let tri = 4.0 * (bass_ph - 0.5).abs() - 1.0;
        let bass = tri * (1.0 - st_t * 0.45).max(0.0) * 0.30;

        // 4. Drums: pitch-sweep kick, LFSR noise snare, crisp off-beat hi-hat.
        let bit = (lfsr ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
        lfsr = (lfsr >> 1) | (bit << 15);
        let noise = if lfsr & 1 == 1 { 1.0 } else { -1.0 };

        let mut drums = 0.0;
        if step.is_multiple_of(4) {
            let kt = in_step as f64 / (SR as f64 * 0.065);
            if kt < 1.0 {
                let khz = 155.0 * (1.0 - kt) + 42.0;
                kick_ph = (kick_ph + khz / SR as f64).fract();
                drums += (2.0 * std::f64::consts::PI * kick_ph).sin() * (1.0 - kt) * 0.32;
            }
        }
        if step % 8 == 4 {
            let sn = in_step as f64 / (SR as f64 * 0.075);
            if sn < 1.0 {
                drums += noise * (1.0 - sn).powi(2) * 0.22;
            }
        } else if step % 2 == 1 {
            let hh = in_step as f64 / (SR as f64 * 0.018);
            if hh < 1.0 {
                drums += noise * (1.0 - hh) * 0.09;
            }
        }

        let mut mix = ((lead + arp + bass + drums) * 0.50).clamp(-0.95, 0.95);
        // The tail continues the loop, so fading it out while the next copy fades in is seamless.
        if i < FADE_SAMPLES {
            mix *= i as f64 / FADE_SAMPLES as f64;
        } else if i >= LOOP_SAMPLES {
            mix *= (TOTAL - i) as f64 / FADE_SAMPLES as f64;
        }
        samples.push((mix * i16::MAX as f64) as i16);
    }

    encode_wav(&samples, SR)
}

/// Cues played on agent/PR events (only audible when Sound is on in the settings).
#[derive(Clone, Copy)]
pub(super) enum Sfx {
    Done,
    Question,
    Merged,
}

impl Sfx {
    pub(super) const ALL: [Sfx; 3] = [Sfx::Done, Sfx::Question, Sfx::Merged];

    fn notes(self) -> &'static [(f64, usize)] {
        const SR: usize = 22_050;
        match self {
            // C6 -> E6
            Sfx::Done => &[(1046.5, SR / 11), (1318.5, SR / 8)],
            // G5 -> D6, rising like a question
            Sfx::Question => &[(784.0, SR / 9), (1174.7, SR / 5)],
            // C5 E5 G5 C6 E6 arpeggio, held last note
            Sfx::Merged => &[
                (523.3, SR / 9),
                (659.3, SR / 9),
                (784.0, SR / 9),
                (1046.5, SR / 9),
                (1318.5, SR / 2),
            ],
        }
    }
}

fn synth_sfx_wav(sfx: Sfx) -> Vec<u8> {
    const SR: usize = 22_050;
    let notes = sfx.notes();
    let total: usize = notes.iter().map(|(_, n)| *n).sum();
    let mut samples = Vec::with_capacity(total);
    for &(hz, len) in notes {
        for i in 0..len {
            let t = i as f64 / len as f64;
            let attack = (i as f64 / (SR as f64 * 0.008)).min(1.0);
            let env = attack * (1.0 - t).powf(1.6);
            let ph = (i as f64 * hz / SR as f64).fract();
            let sine = (2.0 * std::f64::consts::PI * ph).sin();
            let tri = 4.0 * (ph - 0.5).abs() - 1.0;
            let s = (sine * 0.7 + tri * 0.3) * env * 0.32;
            samples.push((s * i16::MAX as f64) as i16);
        }
    }
    encode_wav(&samples, SR)
}

fn spawn_player(path: &std::path::Path, mac_vol: &str) -> Option<Child> {
    let run = |bin: &str, args: &[&str]| {
        Command::new(bin)
            .args(args)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()
    };
    #[cfg(target_os = "macos")]
    {
        run("afplay", &["-v", mac_vol])
    }
    #[cfg(target_os = "linux")]
    {
        let _ = mac_vol;
        run("paplay", &[]).or_else(|| run("aplay", &["-q"]))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (path, mac_vol, run);
        None
    }
}

/// Plays a cue in the background, only if Sound is on.
pub(super) fn play_sfx(sfx: Sfx) {
    if super::settings::sound() {
        play_sfx_forced(sfx);
    }
}

/// Plays a cue regardless of the Sound setting (used by the settings sound test).
pub(super) fn play_sfx_forced(sfx: Sfx) {
    if cfg!(test) {
        return;
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "copilot-hive-notify-{}-{n}.wav",
        std::process::id()
    ));
    std::thread::spawn(move || {
        if std::fs::write(&path, synth_sfx_wav(sfx)).is_ok()
            && let Some(mut child) = spawn_player(&path, "0.35")
        {
            let _ = child.wait();
        }
        let _ = std::fs::remove_file(&path);
    });
}

fn start_chiptune() -> Option<Audio> {
    if !super::settings::sound() {
        return None;
    }
    let path = std::env::temp_dir().join(format!("copilot-hive-splash-{}.wav", std::process::id()));
    std::fs::write(&path, synth_keygen_wav()).ok()?;
    let child = spawn_player(&path, "0.20");
    if let Some(child) = child {
        let period = Duration::from_secs_f64(LOOP_SAMPLES as f64 / SYNTH_SR as f64);
        Some(Audio {
            children: vec![child],
            path,
            next_at: Instant::now() + period,
        })
    } else {
        let _ = std::fs::remove_file(&path);
        None
    }
}

/// Plays the animation and stays on the HIVE screen until the user presses Enter (or Esc).
/// `update` delivers the newer release tag, if any, to advertise on the last row.
pub fn play(term: &mut DefaultTerminal, update: &Receiver<String>) -> Result<()> {
    let size = term.size()?;
    if size.width < 40 || size.height < 14 {
        return Ok(());
    }
    let mut audio = start_chiptune();
    let truecolor =
        std::env::var("COLORTERM").is_ok_and(|v| v.contains("truecolor") || v.contains("24bit"));
    // Terminal.app draws braille ~5x slower than ASCII.
    let braille = !std::env::var("TERM_PROGRAM").is_ok_and(|v| v == "Apple_Terminal");
    let anim = Anim::new();
    let clock = Instant::now();
    let mut hint = None;
    let (mut answers, mut pace) = (true, SLOW_FRAME);
    let mut budget = size.width as f32 * size.height as f32 / 5.0;
    loop {
        if let Some(a) = &mut audio {
            a.keep_looping();
        }
        if let Ok(tag) = update.try_recv() {
            hint = Some(tr_fmt!(
                "Nueva versión {tag} disponible: pulsa Shift+U para actualizar",
                "New version {tag} available: press Shift+U to update"
            ));
        }
        let start = Instant::now();
        let t = clock.elapsed().as_secs_f32();
        execute!(std::io::stdout(), BeginSynchronizedUpdate)?;
        let drawn = term.draw(|f| {
            let area = f.area();
            let (w, h) = (area.width as usize, area.height as usize);
            let mut c = render(&anim, t, w, h, braille, hint.as_deref());
            let cells = (w * h) as f32;
            budget = budget.clamp(cells / 10.0, cells);
            merge_colors(&mut c, budget as usize);
            for (cell, out) in c.cells.iter().zip(&mut f.buffer_mut().content) {
                out.set_char(cell.ch).set_style(
                    Style::reset()
                        .fg(color(cell.fg, truecolor))
                        .bg(color(cell.bg, truecolor)),
                );
            }
        });
        execute!(std::io::stdout(), EndSynchronizedUpdate)?;
        drawn?;
        // Terminals buffer output, so only their answer tells that the frame was really processed.
        // Waiting for it measures their speed and keeps late frames from piling up.
        answers = answers && cursor::position().is_ok();
        pace += (start.elapsed().as_secs_f32() - pace) * 0.2;
        budget *= (SLOW_FRAME / pace).clamp(0.94, 1.02);
        // Polling doubles as the frame timer; a late frame still checks the keyboard.
        while event::poll(FRAME.saturating_sub(start.elapsed()))? {
            if let Event::Key(k) = event::read()?
                && k.kind != KeyEventKind::Release
                && matches!(k.code, KeyCode::Enter | KeyCode::Esc)
            {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(c: &Canvas) -> String {
        c.cells.iter().map(|c| c.ch).collect()
    }

    #[test]
    fn drones_build_the_logo_and_the_banner_shows() {
        let a = Anim::new();
        let t = LOCK + 1.0;
        for d in &a.drones {
            if let Some(p) = d.target {
                let q = unrotate(d.pos(t), logo_angles(t));
                assert!((0..3).all(|k| (p[k] - q[k]).abs() < 0.01), "{p:?} {q:?}");
            }
        }
        let s = text(&render(&a, t, 80, 24, true, Some("update hint")));
        for want in ["By E.Salmeron and N.Kruk", "ENTER", "update hint"] {
            assert!(s.contains(want), "missing {want}");
        }
        assert!(!text(&render(&a, 1.0, 80, 24, true, None)).contains("ENTER"));
    }

    #[test]
    fn every_phase_fills_the_screen_at_any_size() {
        let a = Anim::new();
        for t in [0.0, 1.0, 2.9, BLAST, 3.6, 4.4, LOCK, 9.0, 600.0] {
            for (w, h) in [(0, 0), (1, 1), (40, 14), (120, 40), (300, 20)] {
                let c = render(&a, t, w, h, false, Some("hint"));
                let blank = c.cells.iter().filter(|c| c.ch == ' ').count();
                assert!(
                    w * h < 2 || blank * 5 <= w * h,
                    "t={t} {w}x{h}: {blank} blank cells"
                );
            }
        }
    }

    #[test]
    fn merging_colors_respects_the_budget_and_the_glyphs() {
        let a = Anim::new();
        for t in [1.0, 2.9, 3.4, 6.0] {
            let mut c = render(&a, t, 200, 55, true, None);
            let before = text(&c);
            merge_colors(&mut c, 2200);
            let runs: usize = c
                .cells
                .chunks(200)
                .map(|r| {
                    1 + r
                        .windows(2)
                        .filter(|p| (p[0].fg, p[0].bg) != (p[1].fg, p[1].bg))
                        .count()
                })
                .sum();
            assert!(runs <= 2200, "t={t}: {runs}");
            assert_eq!(before, text(&c));
        }
    }

    #[test]
    fn colors_fall_back_to_the_xterm_cube() {
        assert_eq!(color([0.0; 3], false), Color::Indexed(16));
        assert_eq!(color(scale(WHITE, 2.0), false), Color::Indexed(231));
        assert_eq!(color([1.0, 0.0, 0.0], false), Color::Indexed(196));
        assert_eq!(color(WHITE, true), Color::Rgb(255, 255, 255));
    }

    #[test]
    fn chiptune_wav_has_valid_header_and_signal() {
        let wav = synth_keygen_wav();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert!(wav.len() > 44 + 22_050 * 2);
        let peak = wav[44..]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs())
            .max()
            .unwrap_or(0);
        assert!(
            peak > 5_000,
            "expected audible chiptune signal, got peak {peak}"
        );
    }

    #[test]
    fn sfx_wavs_are_short_and_audible() {
        for sfx in Sfx::ALL {
            let wav = synth_sfx_wav(sfx);
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(&wav[8..12], b"WAVE");
            assert!(wav.len() > 44 && wav.len() < 44 + 22_050 * 2);
            let peak = wav[44..]
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs())
                .max()
                .unwrap_or(0);
            assert!(peak > 2_000, "expected audible chime, got peak {peak}");
        }
    }
}
