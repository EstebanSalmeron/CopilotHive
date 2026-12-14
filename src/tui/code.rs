//! Read-only code browser (`c`): folder list plus a viewer whose identifiers jump to their definition on click.
use super::open::{self, Entry};
use super::settings::tr;
use super::syntax::{self, Kind};
use super::theme::*;
use super::widgets::{block, trunc};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

const MAX_FILES: usize = 5000;
const MAX_INDEX_BYTES: u64 = 1 << 20;
const MAX_OPEN_BYTES: u64 = 5 << 20;
pub(super) const SKIP_DIRS: [&str; 8] = [
    "target",
    "node_modules",
    "dist",
    "build",
    "vendor",
    "__pycache__",
    "venv",
    "out",
];
const EXTS: [&str; 24] = [
    "rs", "py", "js", "jsx", "ts", "tsx", "java", "kt", "go", "c", "h", "cpp", "hpp", "cs", "rb",
    "php", "swift", "scala", "lua", "zig", "sh", "dart", "vue", "mjs",
];
const MODS: [&str; 23] = [
    "pub",
    "crate",
    "super",
    "self",
    "in",
    "async",
    "unsafe",
    "extern",
    "export",
    "default",
    "public",
    "private",
    "protected",
    "internal",
    "abstract",
    "final",
    "sealed",
    "open",
    "data",
    "partial",
    "declare",
    "mut",
    "ref",
];
const CONTROL: [&str; 12] = [
    "return", "else", "new", "throw", "if", "while", "for", "switch", "catch", "case", "delete",
    "await",
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Def {
    path: PathBuf,
    line: usize,
}

type Index = HashMap<String, Vec<Def>>;

struct Opened {
    path: PathBuf,
    lines: Vec<String>,
    kinds: Vec<Vec<Kind>>,
    changed: HashSet<usize>,
    top: usize,
    hl: Option<usize>,
}

struct Loc {
    path: PathBuf,
    top: usize,
    hl: Option<usize>,
}

pub(super) enum Key {
    Unhandled,
    Handled,
    /// Give the focus back to the transcript.
    Blur,
}

pub(super) struct Browser {
    root: PathBuf,
    dir: PathBuf,
    entries: Vec<Entry>,
    sel: usize,
    list_top: usize,
    file: Option<Opened>,
    back: Vec<Loc>,
    index: Option<Index>,
    rx: Option<Receiver<Index>>,
    msg: Option<String>,
    head: Rect,
    body: Rect,
    gutter: usize,
    text_w: usize,
    wrap: bool,
    /// The list shows the files changed on the current branch instead of a folder.
    changed: bool,
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn ident_runs(s: &str) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut start = None;
    for (i, c) in s.char_indices() {
        match (is_ident(c), start) {
            (true, None) => start = Some(i),
            (false, Some(st)) => {
                out.push((st, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(st) = start {
        out.push((st, s.len()));
    }
    out
}

fn valid_name(n: &str) -> bool {
    n.chars().next().is_some_and(|c| !c.is_ascii_digit())
}

fn keywords(ext: &str) -> &'static [&'static str] {
    match ext {
        "rs" => &[
            "fn",
            "struct",
            "enum",
            "trait",
            "type",
            "const",
            "static",
            "mod",
            "union",
            "macro_rules",
        ],
        "py" => &["def", "class"],
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "vue" => &[
            "function",
            "class",
            "interface",
            "type",
            "const",
            "enum",
            "namespace",
        ],
        "go" => &["func", "type"],
        "c" | "h" | "cpp" | "hpp" => &["class", "struct", "enum", "union", "namespace"],
        _ => &[
            "class",
            "interface",
            "enum",
            "struct",
            "trait",
            "record",
            "object",
            "fun",
            "func",
            "def",
            "function",
            "namespace",
            "module",
            "protocol",
            "type",
        ],
    }
}

/// C-family method declarations have no keyword: `<modifiers/type> name(...) {`.
fn method_name(t: &str) -> Option<String> {
    if !t.starts_with(char::is_alphabetic) || !(t.ends_with('{') || t.ends_with(')')) {
        return None;
    }
    let before = t[..t.find('(')?].trim_end();
    let (s, _) = *ident_runs(before).last()?;
    let (name, prefix) = (&before[s..], before[..s].trim());
    let first = prefix.split_whitespace().next()?;
    let bad = prefix.contains(['=', '.', '(', ':']) && !prefix.contains("::");
    (!bad && !CONTROL.contains(&first) && !CONTROL.contains(&name) && valid_name(name))
        .then(|| name.to_string())
}

/// Name declared on `line`, if it looks like a definition for the language given by `ext`.
fn def_name(line: &str, ext: &str) -> Option<String> {
    let t = line.trim_start();
    if t.starts_with("//") || t.starts_with('*') || t.starts_with("/*") {
        return None;
    }
    let kws = keywords(ext);
    for (s, e) in ident_runs(t).into_iter().take(6) {
        let w = &t[s..e];
        if !kws.contains(&w) {
            if MODS.contains(&w) {
                continue;
            }
            break;
        }
        let mut rest = t[e..].trim_start();
        if let Some(r) = rest.strip_prefix("mut ") {
            rest = r.trim_start();
        }
        if ext == "rs" {
            rest = rest.strip_prefix('!').unwrap_or(rest).trim_start();
        }
        if ext == "go" && rest.starts_with('(') {
            rest = rest.split_once(')').map_or("", |(_, r)| r.trim_start());
        }
        let name: String = rest.chars().take_while(|c| is_ident(*c)).collect();
        if valid_name(&name) && !kws.contains(&name.as_str()) && !MODS.contains(&name.as_str()) {
            return Some(name);
        }
    }
    if matches!(ext, "java" | "cs" | "c" | "cpp" | "h" | "hpp") {
        return method_name(t);
    }
    None
}

fn build_index(root: &Path) -> Index {
    let mut files = vec![];
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if !name.starts_with('.') && !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push(path);
                }
            } else if ft.is_file()
                && path
                    .extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| EXTS.contains(&x))
                && files.len() < MAX_FILES
            {
                files.push(path);
            }
        }
    }
    let mut idx = Index::new();
    for path in files {
        let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("");
        let small = std::fs::metadata(&path).is_ok_and(|m| m.len() <= MAX_INDEX_BYTES);
        let Ok(text) = std::fs::read_to_string(&path)
            .map_err(|_| ())
            .and_then(|t| if small { Ok(t) } else { Err(()) })
        else {
            continue;
        };
        for (line, l) in text.lines().enumerate() {
            if let Some(name) = def_name(l, ext) {
                idx.entry(name).or_default().push(Def {
                    path: path.clone(),
                    line,
                });
            }
        }
    }
    for v in idx.values_mut() {
        v.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
    }
    idx
}

fn run_git(root: &Path, args: &[&str]) -> Result<String, String> {
    let o = std::process::Command::new("git")
        .args(["-c", "core.quotepath=false"])
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(tr("no es un repositorio git", "not a git repository").to_string())
    }
}

/// Merge-base of `HEAD` with the default branch, or `HEAD` when none is found.
fn branch_base(root: &Path) -> String {
    [
        "origin/HEAD",
        "origin/main",
        "origin/master",
        "main",
        "master",
    ]
    .iter()
    .find_map(|b| run_git(root, &["merge-base", "HEAD", b]).ok())
    .map_or_else(|| "HEAD".to_string(), |s| s.trim().to_string())
}

/// 0-based lines of `path` added or changed vs. the branch base (every line if untracked).
fn changed_lines(root: &Path, path: &Path, total: usize) -> HashSet<usize> {
    let mut set = HashSet::new();
    let Ok(rel) = path.strip_prefix(root) else {
        return set;
    };
    let rel = rel.to_string_lossy();
    let base = branch_base(root);
    let Ok(diff) = run_git(root, &["diff", "-U0", "--no-color", &base, "--", &rel]) else {
        return set;
    };
    for l in diff.lines().filter(|l| l.starts_with("@@")) {
        let Some(plus) = l.split(' ').find(|t| t.starts_with('+')) else {
            continue;
        };
        let (start, len) = plus[1..].split_once(',').unwrap_or((&plus[1..], "1"));
        if let (Ok(start), Ok(len)) = (start.parse::<usize>(), len.parse::<usize>()) {
            set.extend((start.max(1) - 1)..(start.max(1) - 1 + len));
        }
    }
    if set.is_empty()
        && run_git(
            root,
            &["ls-files", "--others", "--exclude-standard", "--", &rel],
        )
        .is_ok_and(|o| !o.trim().is_empty())
    {
        set.extend(0..total);
    }
    set
}

/// Files differing from the merge-base with the default branch (committed or not) plus untracked ones.
fn changed_files(root: &Path) -> Result<Vec<Entry>, String> {
    let base = branch_base(root);
    let git = |args: &[&str]| run_git(root, args);
    let tracked = git(&["diff", "--name-status", "--no-renames", "--relative", &base])?;
    let untracked = git(&["ls-files", "--others", "--exclude-standard"])?;
    let mut out: Vec<Entry> = vec![];
    let rows = tracked
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(st, _)| *st != "D")
        .map(|(st, p)| (st.to_string(), p))
        .chain(untracked.lines().map(|p| ("?".to_string(), p)));
    for (st, p) in rows {
        let path = root.join(p);
        if path.is_file() {
            out.push(Entry {
                name: format!("{st} {p}"),
                path,
                is_dir: false,
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// Identifier under character column `col`, if any.
fn word_at(line: &str, col: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    if !chars.get(col).copied().is_some_and(is_ident) {
        return None;
    }
    let mut s = col;
    while s > 0 && is_ident(chars[s - 1]) {
        s -= 1;
    }
    let mut e = col;
    while e < chars.len() && is_ident(chars[e]) {
        e += 1;
    }
    let w: String = chars[s..e].iter().collect();
    valid_name(&w).then_some(w)
}

fn highlight(
    text: &str,
    width: usize,
    index: Option<&Index>,
    base: Style,
    kinds: &[Kind],
) -> Vec<Span<'static>> {
    let chars: Vec<char> = text.chars().take(width).collect();
    let link = Style::new()
        .fg(c_accent())
        .add_modifier(Modifier::UNDERLINED);
    let mut out = vec![];
    let mut i = 0;
    while i < chars.len() {
        let word = is_ident(chars[i]);
        let mut j = i;
        let kind = kinds.get(i).copied().unwrap_or(Kind::Plain);
        while j < chars.len()
            && is_ident(chars[j]) == word
            && kinds.get(j).copied().unwrap_or(Kind::Plain) == kind
        {
            j += 1;
        }
        let seg: String = chars[i..j].iter().collect();
        let style = if word && valid_name(&seg) && index.is_some_and(|x| x.contains_key(&seg)) {
            link.patch(Style::new().bg(base.bg.unwrap_or(c_bg())))
        } else {
            kind.style().map_or(base, |k| base.patch(k))
        };
        out.push(Span::styled(seg, style));
        i = j;
    }
    out
}

/// Splits styled spans into rows of at most `w` characters (always at least one row).
fn split_spans(spans: Vec<Span<'static>>, w: usize) -> Vec<Vec<Span<'static>>> {
    let mut rows = vec![vec![]];
    let mut used = 0;
    for sp in spans {
        let mut chars = sp.content.chars().peekable();
        while chars.peek().is_some() {
            if used == w {
                rows.push(vec![]);
                used = 0;
            }
            let part: String = chars.by_ref().take(w - used).collect();
            used += part.chars().count();
            if let Some(r) = rows.last_mut() {
                r.push(Span::styled(part, sp.style));
            }
        }
    }
    rows
}

impl Browser {
    pub(super) fn open(root: PathBuf) -> Self {
        let (tx, rx) = channel();
        let r = root.clone();
        std::thread::spawn(move || {
            let _ = tx.send(build_index(&r));
        });
        let mut b = Browser {
            dir: root.clone(),
            root,
            entries: vec![],
            sel: 0,
            list_top: 0,
            file: None,
            back: vec![],
            index: None,
            rx: Some(rx),
            msg: None,
            head: Rect::default(),
            body: Rect::default(),
            gutter: 0,
            text_w: usize::MAX,
            wrap: true,
            changed: false,
        };
        let d = b.dir.clone();
        b.load_dir(d);
        b
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Shows `path` (inside the root) with its folder listed behind it.
    pub(super) fn show(&mut self, path: PathBuf) {
        if let Some(d) = path.parent() {
            self.load_dir(d.to_path_buf());
            if let Some(i) = self.entries.iter().position(|e| e.path == path) {
                self.sel = i;
            }
        }
        self.back.clear();
        self.open_file(path, 0, None);
    }

    pub(super) fn indexing(&self) -> bool {
        self.rx.is_some()
    }

    fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.root)
            .unwrap_or(p)
            .to_string_lossy()
            .into_owned()
    }

    /// Lists files changed on this branch (vs. its base, plus uncommitted and untracked).
    fn load_changed(&mut self) {
        match changed_files(&self.root) {
            Ok(e) => {
                self.msg = e
                    .is_empty()
                    .then(|| tr("sin cambios", "no changes").to_string());
                self.entries = e;
                self.dir = self.root.clone();
                self.sel = 0;
                self.list_top = 0;
                self.changed = true;
            }
            Err(e) => self.msg = Some(e),
        }
    }

    fn load_dir(&mut self, dir: PathBuf) {
        self.changed = false;
        match open::read_dir(&dir, false) {
            Ok(mut e) => {
                if dir == self.root {
                    e.retain(|x| x.name != "..");
                }
                self.entries = e;
                self.dir = dir;
                self.sel = 0;
                self.list_top = 0;
                self.msg = None;
            }
            Err(e) => self.msg = Some(e),
        }
    }

    fn open_file(&mut self, path: PathBuf, top: usize, hl: Option<usize>) {
        let big = std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_OPEN_BYTES);
        let text = if big {
            Err(tr("archivo demasiado grande", "file too large").to_string())
        } else {
            std::fs::read_to_string(&path)
                .map_err(|_| tr("no es texto UTF-8", "not UTF-8 text").to_string())
        };
        match text {
            Ok(t) => {
                let lines: Vec<String> = t.lines().map(|l| l.replace('\t', "    ")).collect();
                let kinds = syntax::lang_for(&path)
                    .map(|lang| syntax::classify(&lines, lang))
                    .unwrap_or_default();
                let changed = changed_lines(&self.root, &path, lines.len());
                self.file = Some(Opened {
                    path,
                    lines,
                    kinds,
                    changed,
                    top,
                    hl,
                });
                self.msg = None;
            }
            Err(e) => self.msg = Some(e),
        }
    }

    fn here(&self) -> Option<Loc> {
        self.file.as_ref().map(|f| Loc {
            path: f.path.clone(),
            top: f.top,
            hl: f.hl,
        })
    }

    fn goto(&mut self, path: PathBuf, line: usize) {
        let prev = self.here();
        let top = line.saturating_sub(self.body.height as usize / 3);
        let same = self.file.as_ref().is_some_and(|f| f.path == path);
        if same {
            if let Some(f) = &mut self.file {
                f.top = top;
                f.hl = Some(line);
            }
        } else {
            self.open_file(path, top, Some(line));
            if self.file.is_none() {
                return;
            }
        }
        self.back.extend(prev);
    }

    fn go_back(&mut self) {
        if let Some(l) = self.back.pop() {
            if self.file.as_ref().is_some_and(|f| f.path == l.path) {
                if let Some(f) = &mut self.file {
                    f.top = l.top;
                    f.hl = l.hl;
                }
            } else {
                self.open_file(l.path, l.top, l.hl);
            }
        } else {
            self.file = None;
            self.msg = None;
        }
    }

    fn activate(&mut self, i: usize) {
        let Some(e) = self.entries.get(i).cloned() else {
            return;
        };
        if e.is_dir {
            self.load_dir(e.path);
        } else {
            self.back.clear();
            self.open_file(e.path, 0, None);
        }
    }

    fn parent(&mut self) {
        if self.dir != self.root
            && let Some(p) = self.dir.parent().map(Path::to_path_buf)
        {
            let name = self
                .dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            self.load_dir(p);
            if let Some(n) = name
                && let Some(i) = self.entries.iter().position(|e| e.name == n)
            {
                self.sel = i;
            }
        }
    }

    fn click_symbol(&mut self, col: u16, row: u16) {
        let Some(f) = &self.file else { return };
        let target = (row - self.body.y) as usize;
        let mut acc = 0;
        let mut hit = None;
        for (n, l) in f.lines.iter().enumerate().skip(f.top) {
            let r = self.rows_of(l);
            if target < acc + r {
                hit = Some((n, target - acc));
                break;
            }
            acc += r;
        }
        let c = (col - self.body.x) as usize;
        let Some((line, sub)) = hit.filter(|_| c >= self.gutter) else {
            return;
        };
        let wrapped = if self.wrap { sub * self.text_w } else { 0 };
        let Some(word) = word_at(&f.lines[line], wrapped + c - self.gutter) else {
            return;
        };
        let Some(idx) = &self.index else {
            self.msg = Some(tr("indexando símbolos…", "indexing symbols…").into());
            return;
        };
        let Some(defs) = idx.get(&word) else {
            self.msg = Some(tr_fmt!(
                "sin definición para `{}`",
                "no definition for `{}`",
                word
            ));
            return;
        };
        let mut cands: Vec<&Def> = defs.iter().collect();
        cands.sort_by_key(|d| d.path != f.path);
        let at = cands
            .iter()
            .position(|d| d.path == f.path && Some(d.line) == f.hl);
        let i = at.map_or(0, |p| (p + 1) % cands.len());
        let (def, n) = (cands[i].clone(), cands.len());
        self.msg = Some(if n > 1 {
            format!("`{word}` {}/{n}", i + 1)
        } else if at.is_some() {
            tr_fmt!("`{}`: única definición", "`{}`: only definition", word)
        } else {
            String::new()
        })
        .filter(|m| !m.is_empty());
        self.goto(def.path, def.line);
    }

    pub(super) fn on_key(&mut self, code: KeyCode) -> Key {
        match code {
            KeyCode::Esc => {
                if self.file.take().is_some() {
                    self.back.clear();
                    self.msg = None;
                    Key::Handled
                } else {
                    Key::Blur
                }
            }
            KeyCode::Char('w') if self.file.is_some() => {
                self.wrap = !self.wrap;
                Key::Handled
            }
            KeyCode::Char('m') => {
                self.file = None;
                self.back.clear();
                if self.changed {
                    self.load_dir(self.root.clone());
                } else {
                    self.load_changed();
                }
                Key::Handled
            }
            KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h' | 'b') => {
                if self.file.is_some() {
                    self.go_back();
                } else if self.changed {
                    self.load_dir(self.root.clone());
                } else {
                    self.parent();
                }
                Key::Handled
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') if self.file.is_none() => {
                self.activate(self.sel);
                Key::Handled
            }
            _ => Key::Unhandled,
        }
    }

    /// Screen rows `line` takes with the current wrap setting.
    fn rows_of(&self, line: &str) -> usize {
        if self.wrap {
            line.chars().count().max(1).div_ceil(self.text_w.max(1))
        } else {
            1
        }
    }

    /// Highest first line that still fills the viewport.
    fn max_top(&self) -> usize {
        let Some(f) = &self.file else { return 0 };
        let h = self.body.height.max(1) as usize;
        let mut rows = 0;
        for (i, l) in f.lines.iter().enumerate().rev() {
            rows += self.rows_of(l);
            if rows >= h {
                return i;
            }
        }
        0
    }

    pub(super) fn scroll(&mut self, delta: isize) {
        let step = |v: usize, max: usize| {
            if delta < 0 {
                v.saturating_sub(delta.unsigned_abs())
            } else {
                v.saturating_add(delta as usize).min(max)
            }
        };
        let max = self.max_top();
        if let Some(f) = &mut self.file {
            f.top = step(f.top, max);
        } else {
            self.sel = step(self.sel, self.entries.len().saturating_sub(1));
        }
    }

    pub(super) fn edge(&mut self, top: bool) {
        self.scroll(if top { isize::MIN / 2 } else { isize::MAX / 2 });
    }

    pub(super) fn page(&self) -> usize {
        (self.body.height as usize).saturating_sub(1).max(1)
    }

    pub(super) fn on_mouse(&mut self, m: MouseEvent) -> bool {
        match m.kind {
            MouseEventKind::ScrollUp => self.scroll(-3),
            MouseEventKind::ScrollDown => self.scroll(3),
            MouseEventKind::Down(MouseButton::Right) => self.go_back(),
            MouseEventKind::Down(MouseButton::Left) => {
                let pos = Position::new(m.column, m.row);
                if self.head.contains(pos) {
                    if self.file.is_some() && m.column < self.head.x + 3 {
                        self.go_back();
                    } else if self.file.is_none() && m.column < self.head.x + 3 {
                        self.parent();
                    }
                } else if self.body.contains(pos) {
                    if self.file.is_some() {
                        self.click_symbol(m.column, m.row);
                    } else {
                        let i = self.list_top + (m.row - self.body.y) as usize;
                        if i < self.entries.len() {
                            self.sel = i;
                            self.activate(i);
                        }
                    }
                }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn draw(&mut self, f: &mut Frame, area: Rect, focused: bool) {
        if let Some(rx) = &self.rx
            && let Ok(idx) = rx.try_recv()
        {
            self.index = Some(idx);
            self.rx = None;
        }
        let title = format!(
            " {} · {} ",
            tr("código", "code"),
            self.root.file_name().map_or_else(
                || self.root.to_string_lossy().into_owned(),
                |n| n.to_string_lossy().into_owned()
            )
        );
        let blk = block(title, if focused { c_accent() } else { c_border() });
        let inner = blk.inner(area);
        f.render_widget(blk, area);
        let [head, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
        self.head = head;
        self.body = body;
        let w = inner.width as usize;
        let h = body.height as usize;
        let mut hint = self.msg.clone().unwrap_or_default();
        if hint.is_empty() && self.rx.is_some() {
            hint = tr("indexando…", "indexing…").into();
        }
        let msg_style = fg(c_attention());
        if let Some(file) = &self.file {
            self.gutter = file.lines.len().to_string().len() + 2;
            self.text_w = w.saturating_sub(self.gutter).max(1);
        }
        let max_top = self.max_top();
        if let Some(file) = &mut self.file {
            file.top = file.top.min(max_top);
        }
        let mut lines = vec![];
        let header;
        if let Some(file) = &self.file {
            header = Line::from(vec![
                Span::styled("‹ ", bold(c_accent())),
                Span::styled(
                    trunc(
                        &self.rel(&file.path),
                        w.saturating_sub(hint.chars().count() + 12),
                    ),
                    bold(c_fg()),
                ),
                Span::styled(
                    format!("  {}/{}", file.hl.unwrap_or(file.top) + 1, file.lines.len()),
                    fg(c_dim()),
                ),
                Span::styled(format!("  {hint}"), msg_style),
            ]);
            let gw = self.gutter - 2;
            let text_w = self.text_w;
            for (n, l) in file.lines.iter().enumerate().skip(file.top) {
                if lines.len() >= h {
                    break;
                }
                let on = file.hl == Some(n);
                let base = if on {
                    Style::new().fg(c_fg()).bg(c_surface())
                } else if file.kinds.is_empty() && l.trim_start().starts_with("//") {
                    fg(c_dim())
                } else {
                    fg(c_fg())
                };
                let spans = highlight(
                    l,
                    usize::MAX,
                    self.index.as_ref(),
                    base,
                    file.kinds.get(n).map_or(&[], |k| k.as_slice()),
                );
                let mut rows = split_spans(spans, text_w);
                if !self.wrap {
                    rows.truncate(1);
                }
                for (k, row) in rows.into_iter().enumerate() {
                    if lines.len() >= h {
                        break;
                    }
                    let (num, mark) = if k == 0 {
                        (format!("{:>gw$}", n + 1), if on { "▶" } else { " " })
                    } else {
                        (" ".repeat(gw), " ")
                    };
                    let (mark, mark_st) = if file.changed.contains(&n) && mark == " " {
                        (if k == 0 { "▎" } else { "▏" }, fg(c_ok()))
                    } else {
                        (mark, fg(c_dim()))
                    };
                    let mut spans = vec![
                        Span::styled(num, fg(c_dim())),
                        Span::styled(mark, mark_st),
                        Span::raw(" "),
                    ];
                    spans.extend(row);
                    lines.push(Line::from(spans));
                }
            }
        } else {
            let at = if self.changed {
                tr("cambios en la rama", "branch changes").to_string()
            } else {
                format!("{}/", self.rel(&self.dir))
            };
            header = Line::from(vec![
                Span::styled(
                    if self.dir == self.root && !self.changed {
                        "  "
                    } else {
                        "‹ "
                    },
                    bold(c_accent()),
                ),
                Span::styled(at, bold(c_fg())),
                Span::styled(format!("  {hint}"), msg_style),
            ]);
            self.gutter = 0;
            if self.sel < self.list_top {
                self.list_top = self.sel;
            } else if h > 0 && self.sel >= self.list_top + h {
                self.list_top = self.sel + 1 - h;
            }
            for (i, e) in self.entries.iter().enumerate().skip(self.list_top).take(h) {
                let (icon, name) = if e.is_dir {
                    ("▸ ", format!("{}/", e.name))
                } else {
                    ("  ", e.name.clone())
                };
                let mut st = if e.is_dir { fg(c_accent()) } else { fg(c_fg()) };
                if i == self.sel {
                    st = st.bg(c_surface()).add_modifier(Modifier::BOLD);
                }
                lines.push(Line::styled(
                    format!("{icon}{}", trunc(&name, w.saturating_sub(2))),
                    st,
                ));
            }
        }
        f.render_widget(Paragraph::new(header), head);
        f.render_widget(Paragraph::new(lines), body);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyModifiers;

    #[test]
    fn detects_definitions_per_language() {
        assert_eq!(
            def_name("pub(crate) async fn load_it<T>(x: T)", "rs").as_deref(),
            Some("load_it")
        );
        assert_eq!(
            def_name("    pub const fn make() -> u8 {", "rs").as_deref(),
            Some("make")
        );
        assert_eq!(
            def_name("static mut COUNT: u8 = 0;", "rs").as_deref(),
            Some("COUNT")
        );
        assert_eq!(
            def_name("macro_rules! tr_fmt {", "rs").as_deref(),
            Some("tr_fmt")
        );
        assert_eq!(def_name("    // fn nope()", "rs"), None);
        assert_eq!(
            def_name("async def run(self):", "py").as_deref(),
            Some("run")
        );
        assert_eq!(
            def_name("func (s *Srv) Start() error {", "go").as_deref(),
            Some("Start")
        );
        assert_eq!(
            def_name("export default class App {", "ts").as_deref(),
            Some("App")
        );
        assert_eq!(
            def_name("public static void main(String[] a) {", "java").as_deref(),
            Some("main")
        );
        assert_eq!(def_name("return compute(x);", "java"), None);
        assert_eq!(def_name("} else if (x) {", "java"), None);
        assert_eq!(def_name("let x = compute(1);", "rs"), None);
    }

    #[test]
    fn splits_spans_into_rows() {
        let sp = vec![Span::raw("abcd"), Span::raw("efg")];
        let rows = split_spans(sp, 3);
        let txt: Vec<String> = rows
            .iter()
            .map(|r| r.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(txt, ["abc", "def", "g"]);
        assert_eq!(split_spans(vec![], 3).len(), 1);
    }

    #[test]
    fn click_on_wrapped_continuation_row_finds_symbol() {
        let dir = std::env::temp_dir().join(format!("hive-wrap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let long = format!("// {}\nfn x() {{ helper(); }}\n", "z".repeat(60));
        std::fs::write(dir.join("a.rs"), long).unwrap();
        std::fs::write(dir.join("b.rs"), "pub fn helper() {}\n").unwrap();
        let mut b = Browser::open(dir.clone());
        b.index = Some(build_index(&dir));
        b.rx = None;
        b.show(dir.join("a.rs"));
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 12)).unwrap();
        term.draw(|f| b.draw(f, f.area(), true)).unwrap();
        // Width 40 → inner 38, gutter 3 → 35 text cols: the 63-char comment takes 2 rows,
        // so `fn x() ...` starts on body row 2 and `helper` sits at text col 9.
        let (x, y) = (b.body.x + b.gutter as u16 + 9, b.body.y + 2);
        click(&mut b, x, y);
        assert_eq!(b.file.as_ref().unwrap().path, dir.join("b.rs"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lists_branch_changes_and_toggles_back() {
        let dir = std::env::temp_dir().join(format!("hive-chg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let g = |a: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(a)
                .current_dir(&dir)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "{a:?}");
        };
        g(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a.rs"), "1\n").unwrap();
        g(&["add", "."]);
        g(&["commit", "-qm", "a"]);
        g(&["checkout", "-qb", "feat"]);
        std::fs::write(dir.join("b.rs"), "2\n").unwrap();
        g(&["add", "."]);
        g(&["commit", "-qm", "b"]);
        std::fs::write(dir.join("a.rs"), "changed\n").unwrap();
        std::fs::write(dir.join("c.rs"), "new\n").unwrap();
        let mut b = Browser::open(dir.clone());
        b.on_key(KeyCode::Char('m'));
        let names: Vec<_> = b.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["M a.rs", "A b.rs", "? c.rs"]);
        let lines = |f: &str| {
            let mut v: Vec<_> = changed_lines(&dir, &dir.join(f), 1).into_iter().collect();
            v.sort();
            v
        };
        assert_eq!((lines("a.rs"), lines("c.rs")), (vec![0], vec![0]));
        b.on_key(KeyCode::Char('m'));
        assert!(!b.changed && b.entries.len() == 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_word_under_column() {
        assert_eq!(word_at("let foo_bar = 1;", 6).as_deref(), Some("foo_bar"));
        assert_eq!(word_at("let foo_bar = 1;", 3), None);
        assert_eq!(word_at("x = 123", 5), None);
    }

    fn click(b: &mut Browser, col: u16, row: u16) {
        b.on_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }

    #[test]
    fn click_on_symbol_jumps_and_back_returns() {
        let dir = std::env::temp_dir().join(format!("hive-code-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn main() {\n    helper();\n}\n").unwrap();
        std::fs::write(dir.join("b.rs"), "// lib\n\npub fn helper() {}\n").unwrap();
        let mut b = Browser::open(dir.clone());
        b.index = Some(build_index(&dir));
        b.rx = None;
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 12)).unwrap();
        let mut draw = |b: &mut Browser| {
            term.draw(|f| b.draw(f, f.area(), true)).unwrap();
        };
        draw(&mut b);
        let a = b.entries.iter().position(|e| e.name == "a.rs").unwrap();
        let (x, y) = (b.body.x + 2, b.body.y + a as u16);
        click(&mut b, x, y);
        draw(&mut b);
        assert_eq!(b.file.as_ref().unwrap().path, dir.join("a.rs"));
        // Row 1 is `    helper();`; gutter is `1▶ ` style (3 cols) + 4 spaces.
        let (x, y) = (b.body.x + b.gutter as u16 + 5, b.body.y + 1);
        click(&mut b, x, y);
        draw(&mut b);
        let f = b.file.as_ref().unwrap();
        assert_eq!((f.path.clone(), f.hl), (dir.join("b.rs"), Some(2)));
        b.on_key(KeyCode::Backspace);
        assert_eq!(b.file.as_ref().unwrap().path, dir.join("a.rs"));
        b.on_key(KeyCode::Backspace);
        assert!(b.file.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
