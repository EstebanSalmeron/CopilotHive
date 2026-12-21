//! Read-only Git commit graph and diff viewer (`v`).
use super::settings::tr;
use super::theme::*;
use super::widgets::{block, trunc, trunc_start};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use unicode_width::UnicodeWidthStr;

const MAX_COMMITS: usize = 200;
const MAX_UNTRACKED_BYTES: usize = 64 * 1024;
const MAX_UNTRACKED_LINES: usize = 1000;
const MAX_DIFF_LINES: usize = 5000;
const MAX_DISCOVER_DEPTH: usize = 2;
const SKIP_DIRS: &[&str] = &["node_modules", "target", "vendor", "dist", "build"];

static NEXT_REQ: AtomicU64 = AtomicU64::new(1);

fn next_req() -> u64 {
    NEXT_REQ.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Panel {
    Repos,
    Graph,
    Files,
    Diff,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct RepoEntry {
    pub(super) name: String,
    pub(super) path: PathBuf,
    pub(super) branch: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum RefKind {
    Head,
    Local,
    Remote,
    Tag,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct RefBadge {
    pub(super) kind: RefKind,
    pub(super) label: String,
}

#[derive(Clone, Debug)]
pub(super) struct Commit {
    pub(super) hash: String,
    pub(super) short: String,
    pub(super) parents: Vec<String>,
    pub(super) refs: Vec<RefBadge>,
    pub(super) is_head: bool,
    pub(super) author: String,
    pub(super) rel_date: String,
    pub(super) subject: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct StatusFile {
    pub(super) xy: [char; 2],
    pub(super) path: String,
    pub(super) display: String,
    pub(super) untracked: bool,
}

#[derive(Clone, Debug)]
pub(super) struct ChangedFile {
    pub(super) status: String,
    pub(super) path: String,
    pub(super) display: String,
    pub(super) added: Option<usize>,
    pub(super) deleted: Option<usize>,
}

#[derive(Clone, Debug)]
pub(super) struct CommitDetail {
    pub(super) hash: String,
    pub(super) author: String,
    pub(super) date: String,
    pub(super) message: String,
    pub(super) files: Vec<ChangedFile>,
}

#[derive(Clone, Debug)]
pub(super) enum DiffTarget {
    Commit { hash: String, path: String },
    Worktree { path: String, untracked: bool },
}

pub(super) enum RepoData {
    NotARepo,
    Loaded {
        root: PathBuf,
        worktree: Vec<StatusFile>,
        commits: Vec<Commit>,
    },
    Error(String),
}

pub(super) enum Loaded {
    Discovered(u64, Vec<RepoEntry>),
    Repo(u64, RepoData),
    Commit(u64, Result<CommitDetail, String>),
    Diff(u64, Result<String, String>),
    Branches(Result<Vec<super::branch::Branch>, String>),
    Switched(Result<(), String>),
}

pub(super) enum Action {
    None,
    Close,
    Discover {
        req: u64,
        dirs: Vec<PathBuf>,
    },
    LoadRepo {
        req: u64,
        cwd: PathBuf,
        all_branches: bool,
    },
    LoadCommit {
        req: u64,
        root: PathBuf,
        hash: String,
    },
    LoadDiff {
        req: u64,
        root: PathBuf,
        target: DiffTarget,
    },
    ListBranches {
        root: PathBuf,
    },
    Switch {
        root: PathBuf,
        name: String,
        create: bool,
    },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct GraphCell {
    pub(super) ch: char,
    pub(super) color: usize,
}

#[derive(Clone, Debug)]
pub(super) struct GraphRow {
    pub(super) cells: Vec<GraphCell>,
}

fn lane_palette() -> [Color; 7] {
    [
        c_accent(),
        c_ok(),
        c_purple(),
        c_orange(),
        c_running(),
        c_attention(),
        c_error(),
    ]
}

fn lane_color(idx: usize) -> Color {
    let p = lane_palette();
    p[idx % p.len()]
}

/// Computes SourceTree-style colored graph cells for commits in `--topo-order`.
pub(super) fn layout_graph(commits: &[Commit]) -> Vec<GraphRow> {
    let mut lanes: Vec<Option<String>> = vec![];
    let mut colors: Vec<usize> = vec![];
    let mut next_color: usize = 0;
    let mut rows = Vec::with_capacity(commits.len());

    for c in commits {
        let matches: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter_map(|(i, h)| (h.as_deref() == Some(c.hash.as_str())).then_some(i))
            .collect();

        let (col, col_color, converging) = if let Some(&first) = matches.first() {
            let conv: Vec<(usize, usize)> = matches[1..].iter().map(|&m| (m, colors[m])).collect();
            (first, colors[first], conv)
        } else {
            let slot = alloc_lane(&mut lanes, &mut colors, &mut next_color);
            (slot, colors[slot], vec![])
        };

        // Snapshot lanes active before this commit row (excluding `col` and converging lanes).
        let mut active_before: Vec<Option<usize>> = lanes
            .iter()
            .enumerate()
            .map(|(i, h)| h.as_ref().map(|_| colors[i]))
            .collect();
        active_before[col] = None;
        for &(m, _) in &converging {
            lanes[m] = None;
            active_before[m] = None;
        }

        // Update lane for first parent, and allocate/link lanes for additional (merge) parents.
        let mut extra_targets: Vec<(usize, usize, bool)> = vec![]; // (lane, color, was_existing)
        if let Some(p0) = c.parents.first() {
            lanes[col] = Some(p0.clone());
        } else {
            lanes[col] = None;
        }
        for p in c.parents.iter().skip(1) {
            if let Some(existing) = lanes.iter().position(|h| h.as_deref() == Some(p.as_str())) {
                if existing != col {
                    extra_targets.push((existing, colors[existing], true));
                }
            } else {
                let slot = alloc_lane(&mut lanes, &mut colors, &mut next_color);
                lanes[slot] = Some(p.clone());
                extra_targets.push((slot, colors[slot], false));
            }
        }

        let num_lanes = lanes
            .len()
            .max(active_before.len())
            .max(col + 1)
            .max(converging.iter().map(|(m, _)| m + 1).max().unwrap_or(0))
            .max(
                extra_targets
                    .iter()
                    .map(|(t, _, _)| t + 1)
                    .max()
                    .unwrap_or(0),
            );

        // Horizontal connector ranges: converging lanes (always > col) and extra parent targets.
        let max_conv = converging.iter().map(|(m, _)| *m).max();
        let min_extra = extra_targets.iter().map(|(t, _, _)| *t).min();
        let max_extra = extra_targets.iter().map(|(t, _, _)| *t).max();
        let h_left = min_extra.map_or(col, |m| m.min(col));
        let h_right = [max_conv, max_extra]
            .into_iter()
            .flatten()
            .max()
            .map_or(col, |m| m.max(col));

        let node_ch = if c.is_head {
            '◉'
        } else if c.parents.len() > 1 {
            '◆'
        } else {
            '●'
        };

        let mut cells = Vec::with_capacity(num_lanes * 2);
        for i in 0..num_lanes {
            let conv_col = converging.iter().find(|(m, _)| *m == i).map(|(_, c)| *c);
            let extra_col = extra_targets.iter().find(|(t, _, _)| *t == i);
            let pass = active_before.get(i).copied().flatten();

            let cell = if i == col {
                GraphCell {
                    ch: node_ch,
                    color: col_color,
                }
            } else if let Some(&(t, tc, existed)) = extra_col {
                let ch = if t > col {
                    if conv_col.is_some() {
                        if Some(t) < max_extra || Some(t) < max_conv {
                            '┼'
                        } else {
                            '┤'
                        }
                    } else if existed {
                        '┤'
                    } else if Some(t) == max_extra {
                        '╮'
                    } else {
                        '┬'
                    }
                } else if existed {
                    '├'
                } else if Some(t) == min_extra {
                    '╭'
                } else {
                    '┬'
                };
                GraphCell { ch, color: tc }
            } else if let Some(cc) = conv_col {
                let ch = if Some(i) == max_conv { '╯' } else { '┴' };
                GraphCell { ch, color: cc }
            } else if let Some(pc) = pass {
                GraphCell {
                    ch: '│', color: pc
                }
            } else if i > h_left && i < h_right {
                let hc = horiz_color(i, col, &converging, &extra_targets, col_color);
                GraphCell {
                    ch: '─', color: hc
                }
            } else {
                GraphCell { ch: ' ', color: 0 }
            };
            cells.push(cell);

            if i + 1 < num_lanes {
                if i >= h_left && i < h_right {
                    let hc = horiz_color(i + 1, col, &converging, &extra_targets, col_color);
                    cells.push(GraphCell {
                        ch: '─', color: hc
                    });
                } else {
                    cells.push(GraphCell { ch: ' ', color: 0 });
                }
            }
        }
        rows.push(GraphRow { cells });

        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
            colors.pop();
        }
    }
    rows
}

fn alloc_lane(
    lanes: &mut Vec<Option<String>>,
    colors: &mut Vec<usize>,
    next_color: &mut usize,
) -> usize {
    let color = *next_color;
    *next_color = next_color.wrapping_add(1);
    if let Some(slot) = lanes.iter().position(Option::is_none) {
        colors[slot] = color;
        slot
    } else {
        lanes.push(None);
        colors.push(color);
        lanes.len() - 1
    }
}

fn horiz_color(
    lane: usize,
    col: usize,
    converging: &[(usize, usize)],
    extra_targets: &[(usize, usize, bool)],
    fallback: usize,
) -> usize {
    if lane > col {
        extra_targets
            .iter()
            .find(|(t, _, _)| *t >= lane)
            .map(|(_, c, _)| *c)
            .or_else(|| converging.iter().find(|(m, _)| *m >= lane).map(|(_, c)| *c))
            .unwrap_or(fallback)
    } else {
        extra_targets
            .iter()
            .rev()
            .find(|(t, _, _)| *t <= lane)
            .map(|(_, c, _)| *c)
            .unwrap_or(fallback)
    }
}

/// Parses `%D` decoration list into typed badges.
pub(super) fn parse_refs(raw: &str, remotes: &[String]) -> (Vec<RefBadge>, bool) {
    let mut badges = vec![];
    let mut is_head = false;
    for part in raw.split(", ").map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(branch) = part.strip_prefix("HEAD -> ") {
            is_head = true;
            badges.push(RefBadge {
                kind: RefKind::Head,
                label: format!("HEAD -> {branch}"),
            });
        } else if part == "HEAD" {
            is_head = true;
            badges.push(RefBadge {
                kind: RefKind::Head,
                label: "HEAD".into(),
            });
        } else if let Some(tag) = part.strip_prefix("tag: ") {
            badges.push(RefBadge {
                kind: RefKind::Tag,
                label: tag.into(),
            });
        } else if is_remote_ref(part, remotes) {
            badges.push(RefBadge {
                kind: RefKind::Remote,
                label: part.into(),
            });
        } else {
            badges.push(RefBadge {
                kind: RefKind::Local,
                label: part.into(),
            });
        }
    }
    (badges, is_head)
}

fn is_remote_ref(name: &str, remotes: &[String]) -> bool {
    if !remotes.is_empty() {
        return remotes
            .iter()
            .any(|r| name.starts_with(r.as_str()) && name.as_bytes().get(r.len()) == Some(&b'/'));
    }
    name.starts_with("origin/") || name.starts_with("upstream/")
}

/// Parses `git status --porcelain=v1 -uall` output.
pub(super) fn parse_porcelain(out: &str) -> Vec<StatusFile> {
    let mut files = vec![];
    for line in out.lines() {
        let mut chars = line.chars();
        let Some(x) = chars.next() else { continue };
        let Some(y) = chars.next() else { continue };
        if chars.next() != Some(' ') {
            continue;
        }
        let rest = chars.as_str();
        if rest.is_empty() {
            continue;
        }
        let (path, display) = if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            if let Some((old, new)) = rest.split_once(" -> ") {
                let old = unquote_git_path(old);
                let new = unquote_git_path(new);
                let disp = format!("{old} -> {new}");
                (new, disp)
            } else {
                let p = unquote_git_path(rest);
                (p.clone(), p)
            }
        } else {
            let p = unquote_git_path(rest);
            (p.clone(), p)
        };
        files.push(StatusFile {
            xy: [x, y],
            path,
            display,
            untracked: x == '?' && y == '?',
        });
    }
    files
}

fn unquote_git_path(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return s.to_string();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_log(out: &str, remotes: &[String]) -> Vec<Commit> {
    let mut commits = vec![];
    for rec in out.split('\x1e') {
        let rec = rec.trim_start_matches(['\n', '\r']);
        if rec.is_empty() {
            continue;
        }
        let parts: Vec<&str> = rec.split('\x1f').collect();
        if parts.len() < 7 {
            continue;
        }
        let parents = parts[2]
            .split_whitespace()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let (refs, is_head) = parse_refs(parts[3], remotes);
        commits.push(Commit {
            hash: parts[0].to_string(),
            short: parts[1].to_string(),
            parents,
            refs,
            is_head,
            author: parts[4].to_string(),
            rel_date: parts[5].to_string(),
            subject: parts[6].to_string(),
        });
    }
    commits
}

fn run_git(dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("git")
        .args(["-c", "core.quotepath=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("git: {e}"))
}

/// Discovers Git repositories across the given root directories (and subfolders up to depth 2).
pub(super) fn discover_repos(roots: &[PathBuf]) -> Vec<RepoEntry> {
    let base = roots
        .first()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()));
    let mut raw_paths = Vec::new();
    for root in roots {
        if let Ok(o) = run_git(root, &["rev-parse", "--show-toplevel"])
            && o.status.success()
        {
            let top = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if !top.is_empty() {
                raw_paths.push(PathBuf::from(top));
            }
        }
        // Also scan below: a repo root may contain nested repos.
        scan_repos(root, 0, &mut raw_paths);
    }

    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for p in raw_paths {
        let canon = std::fs::canonicalize(&p).unwrap_or(p);
        if !seen.insert(canon.clone()) {
            continue;
        }
        let name = base
            .as_deref()
            .and_then(|b| canon.strip_prefix(b).ok())
            .filter(|rel| !rel.as_os_str().is_empty())
            .map(|rel| rel.to_string_lossy().into_owned())
            .or_else(|| canon.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| canon.display().to_string());
        let branch = canon.to_str().and_then(super::gitbranch::current);
        entries.push(RepoEntry {
            name,
            path: canon,
            branch,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
    entries
}

fn scan_repos(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth >= MAX_DISCOVER_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') || SKIP_DIRS.contains(&name_str.as_ref()) {
            continue;
        }
        let path = entry.path();
        if path.join(".git").exists() {
            out.push(path);
        } else {
            scan_repos(&path, depth + 1, out);
        }
    }
}

pub(super) fn load_repo_blocking(cwd: &Path, all_branches: bool) -> RepoData {
    let top = match run_git(cwd, &["rev-parse", "--show-toplevel"]) {
        Ok(o) if o.status.success() => {
            PathBuf::from(String::from_utf8_lossy(&o.stdout).trim().to_string())
        }
        Ok(_) => return RepoData::NotARepo,
        Err(e) => return RepoData::Error(e),
    };

    let remotes: Vec<String> = run_git(&top, &["remote"])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let worktree = match run_git(&top, &["status", "--porcelain=v1", "-uall"]) {
        Ok(o) if o.status.success() => parse_porcelain(&String::from_utf8_lossy(&o.stdout)),
        _ => vec![],
    };

    let limit = MAX_COMMITS.to_string();
    let mut log_args = vec!["log"];
    if all_branches {
        log_args.push("--all");
    }
    log_args.extend([
        "--topo-order",
        "-n",
        &limit,
        "--format=%H%x1f%h%x1f%P%x1f%D%x1f%an%x1f%ar%x1f%s%x1e",
    ]);

    let commits = match run_git(&top, &log_args) {
        Ok(o) if o.status.success() => parse_log(&String::from_utf8_lossy(&o.stdout), &remotes),
        // Unborn branch / repo without commits yet.
        Ok(_) => vec![],
        Err(e) => return RepoData::Error(e),
    };

    RepoData::Loaded {
        root: top,
        worktree,
        commits,
    }
}

pub(super) fn load_commit_blocking(root: &Path, hash: &str) -> Result<CommitDetail, String> {
    let meta = run_git(
        root,
        &[
            "show",
            "--no-patch",
            "--date=format:%Y-%m-%d %H:%M",
            "--format=%an%x1f%ad%x1f%B",
            hash,
        ],
    )?;
    if !meta.status.success() {
        return Err(String::from_utf8_lossy(&meta.stderr).trim().to_string());
    }
    let meta_str = String::from_utf8_lossy(&meta.stdout);
    let mut parts = meta_str.splitn(3, '\x1f');
    let author = parts.next().unwrap_or_default().to_string();
    let date = parts.next().unwrap_or_default().to_string();
    let message = parts.next().unwrap_or_default().trim_end().to_string();

    let mut stats: HashMap<String, (Option<usize>, Option<usize>)> = HashMap::new();
    if let Ok(ns) = run_git(
        root,
        &[
            "diff-tree",
            "--no-commit-id",
            "-r",
            "--root",
            "-m",
            "--first-parent",
            "-M",
            "-z",
            "--numstat",
            hash,
        ],
    ) && ns.status.success()
    {
        let out = String::from_utf8_lossy(&ns.stdout);
        let mut iter = out.split('\0');
        while let Some(rec) = iter.next() {
            if rec.is_empty() {
                continue;
            }
            let cols: Vec<&str> = rec.split('\t').collect();
            if cols.len() < 3 {
                continue;
            }
            let add = cols[0].parse::<usize>().ok();
            let del = cols[1].parse::<usize>().ok();
            // With `-z`, renames have an empty 3rd field followed by `\0old\0new`.
            let path = if cols[2].is_empty() {
                let _old = iter.next();
                match iter.next() {
                    Some(new) => new.to_string(),
                    None => continue,
                }
            } else {
                cols[2].to_string()
            };
            stats.insert(path, (add, del));
        }
    }

    let files = if let Ok(st) = run_git(
        root,
        &[
            "diff-tree",
            "--no-commit-id",
            "-r",
            "--root",
            "-m",
            "--first-parent",
            "-M",
            "-z",
            "--name-status",
            hash,
        ],
    ) && st.status.success()
    {
        parse_name_status_z(&String::from_utf8_lossy(&st.stdout), &stats)
    } else {
        vec![]
    };

    Ok(CommitDetail {
        hash: hash.to_string(),
        author,
        date,
        message,
        files,
    })
}

fn parse_name_status_z(
    raw: &str,
    stats: &HashMap<String, (Option<usize>, Option<usize>)>,
) -> Vec<ChangedFile> {
    let mut files = vec![];
    let mut iter = raw.split('\0');
    while let Some(status) = iter.next() {
        if status.is_empty() {
            continue;
        }
        let code = status.chars().next().unwrap_or('M');
        let Some(first) = iter.next() else {
            break;
        };
        let (path, display) = if matches!(code, 'R' | 'C') {
            let Some(second) = iter.next() else {
                break;
            };
            (second.to_string(), format!("{first} -> {second}"))
        } else {
            (first.to_string(), first.to_string())
        };
        let (added, deleted) = stats
            .get(&path)
            .or_else(|| stats.get(&display))
            .copied()
            .unwrap_or((None, None));
        files.push(ChangedFile {
            status: code.to_string(),
            path,
            display,
            added,
            deleted,
        });
    }
    files
}

pub(super) fn load_diff_blocking(root: &Path, target: &DiffTarget) -> Result<String, String> {
    let raw = match target {
        DiffTarget::Commit { hash, path } => {
            let out = run_git(
                root,
                &[
                    "show",
                    "--format=",
                    "--patch",
                    "-m",
                    "--first-parent",
                    hash,
                    "--",
                    path,
                ],
            )?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
            }
            String::from_utf8_lossy(&out.stdout).into_owned()
        }
        DiffTarget::Worktree { path, untracked } => {
            if *untracked {
                return read_untracked_diff(root, path);
            }
            // Prefer diff against HEAD; fall back to staged/unstaged if HEAD is unborn or empty.
            if let Ok(o) = run_git(root, &["diff", "HEAD", "--", path])
                && o.status.success()
                && !o.stdout.is_empty()
            {
                String::from_utf8_lossy(&o.stdout).into_owned()
            } else if let Ok(o) = run_git(root, &["diff", "--cached", "--", path])
                && o.status.success()
                && !o.stdout.is_empty()
            {
                String::from_utf8_lossy(&o.stdout).into_owned()
            } else {
                let o = run_git(root, &["diff", "--", path])?;
                String::from_utf8_lossy(&o.stdout).into_owned()
            }
        }
    };
    Ok(cap_diff_lines(raw))
}

fn cap_diff_lines(raw: String) -> String {
    let mut lines = raw.lines();
    let mut out = String::new();
    for (i, line) in lines.by_ref().enumerate() {
        if i >= MAX_DIFF_LINES {
            out.push_str(tr(
                "… (diff truncado a 5000 líneas)\n",
                "… (diff truncated to 5000 lines)\n",
            ));
            return out;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn read_untracked_diff(root: &Path, rel: &str) -> Result<String, String> {
    use std::io::Read;
    let full = root.join(rel);
    let f = std::fs::File::open(&full).map_err(|e| format!("{rel}: {e}"))?;
    let mut bytes = Vec::new();
    f.take((MAX_UNTRACKED_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{rel}: {e}"))?;
    let truncated_bytes = bytes.len() > MAX_UNTRACKED_BYTES;
    let slice = &bytes[..bytes.len().min(MAX_UNTRACKED_BYTES)];
    if slice.contains(&0) {
        return Ok(format!(
            "--- /dev/null\n+++ b/{rel}\n{}\n",
            tr("(archivo binario)", "(binary file)")
        ));
    }
    let text = String::from_utf8_lossy(slice);
    let mut out = format!("--- /dev/null\n+++ b/{rel}\n@@ -0,0 +1 @@\n");
    for (i, line) in text.lines().enumerate() {
        if i >= MAX_UNTRACKED_LINES {
            out.push_str(tr(
                "… (truncado a 1000 líneas)\n",
                "… (truncated to 1000 lines)\n",
            ));
            return Ok(out);
        }
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if truncated_bytes {
        out.push_str(tr("… (truncado a 64 KiB)\n", "… (truncated to 64 KiB)\n"));
    }
    Ok(out)
}

pub(super) struct View {
    dirs: Vec<PathBuf>,
    repos: Vec<RepoEntry>,
    repo_sel: usize,
    repo_off: usize,
    root: Option<PathBuf>,
    all_branches: bool,
    not_a_repo: bool,
    error: Option<String>,
    worktree: Vec<StatusFile>,
    commits: Vec<Commit>,
    graph: Vec<GraphRow>,
    focus: Panel,
    graph_sel: usize,
    graph_off: usize,
    detail: Option<CommitDetail>,
    detail_err: Option<String>,
    file_sel: usize,
    file_off: usize,
    diff_text: String,
    diff_err: Option<String>,
    diff_off: usize,
    diff_max: usize,
    loading_discover: Option<u64>,
    preserve_on_discover: bool,
    loading_repo: Option<u64>,
    loading_commit: Option<u64>,
    loading_diff: Option<u64>,
    repos_area: Rect,
    graph_area: Rect,
    files_area: Rect,
    diff_area: Rect,
    picker: Option<super::branch::Picker>,
}

impl View {
    pub(super) fn open(dirs: Vec<PathBuf>) -> (Self, Action) {
        let req = next_req();
        let action = Action::Discover {
            req,
            dirs: dirs.clone(),
        };
        (
            View {
                dirs,
                repos: vec![],
                repo_sel: 0,
                repo_off: 0,
                root: None,
                all_branches: true,
                not_a_repo: false,
                error: None,
                worktree: vec![],
                commits: vec![],
                graph: vec![],
                focus: Panel::Graph,
                graph_sel: 0,
                graph_off: 0,
                detail: None,
                detail_err: None,
                file_sel: 0,
                file_off: 0,
                diff_text: String::new(),
                diff_err: None,
                diff_off: 0,
                diff_max: 0,
                loading_discover: Some(req),
                preserve_on_discover: false,
                loading_repo: None,
                loading_commit: None,
                loading_diff: None,
                repos_area: Rect::default(),
                graph_area: Rect::default(),
                files_area: Rect::default(),
                diff_area: Rect::default(),
                picker: None,
            },
            action,
        )
    }

    pub(super) fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    pub(super) fn cwd(&self) -> &Path {
        self.dirs
            .first()
            .map(PathBuf::as_path)
            .unwrap_or(Path::new(""))
    }

    pub(super) fn loading(&self) -> bool {
        self.loading_discover.is_some()
            || self.loading_repo.is_some()
            || self.loading_commit.is_some()
            || self.loading_diff.is_some()
    }

    fn has_multi_repos(&self) -> bool {
        self.repos.len() > 1
    }

    pub(super) fn switch_dirs(&mut self, dirs: Vec<PathBuf>) -> Action {
        self.dirs = dirs;
        self.repos.clear();
        self.repo_sel = 0;
        self.repo_off = 0;
        self.not_a_repo = false;
        self.focus = Panel::Graph;
        self.reset_repo_view();
        self.reload_discover(false)
    }

    fn reset_repo_view(&mut self) {
        self.root = None;
        self.worktree.clear();
        self.commits.clear();
        self.graph.clear();
        self.graph_sel = 0;
        self.graph_off = 0;
        self.detail = None;
        self.detail_err = None;
        self.file_sel = 0;
        self.file_off = 0;
        self.diff_text.clear();
        self.diff_err = None;
        self.diff_off = 0;
        self.diff_max = 0;
    }

    fn reload_discover(&mut self, preserve: bool) -> Action {
        let req = next_req();
        self.loading_discover = Some(req);
        self.preserve_on_discover = preserve;
        self.loading_repo = None;
        self.loading_commit = None;
        self.loading_diff = None;
        self.error = None;
        self.detail_err = None;
        self.diff_err = None;
        Action::Discover {
            req,
            dirs: self.dirs.clone(),
        }
    }

    fn select_repo(&mut self, idx: usize) -> Action {
        self.repo_sel = idx;
        self.reset_repo_view();
        self.load_active_repo()
    }

    fn load_active_repo(&mut self) -> Action {
        let Some(entry) = self.repos.get(self.repo_sel) else {
            return Action::None;
        };
        let req = next_req();
        self.loading_repo = Some(req);
        self.loading_commit = None;
        self.loading_diff = None;
        self.error = None;
        self.detail_err = None;
        self.diff_err = None;
        Action::LoadRepo {
            req,
            cwd: entry.path.clone(),
            all_branches: self.all_branches,
        }
    }

    fn has_worktree_row(&self) -> bool {
        !self.worktree.is_empty()
    }

    fn total_rows(&self) -> usize {
        self.commits.len() + usize::from(self.has_worktree_row())
    }

    fn is_worktree_selected(&self) -> bool {
        self.has_worktree_row() && self.graph_sel == 0
    }

    fn selected_commit(&self) -> Option<&Commit> {
        let offset = usize::from(self.has_worktree_row());
        self.graph_sel
            .checked_sub(offset)
            .and_then(|i| self.commits.get(i))
    }

    fn files_len(&self) -> usize {
        if self.is_worktree_selected() {
            self.worktree.len()
        } else {
            self.detail.as_ref().map_or(0, |d| d.files.len())
        }
    }

    pub(super) fn on_loaded(&mut self, ev: Loaded) -> Action {
        match ev {
            Loaded::Discovered(req, repos) if self.loading_discover == Some(req) => {
                self.loading_discover = None;
                let prev_path = self
                    .preserve_on_discover
                    .then(|| self.repos.get(self.repo_sel).map(|r| r.path.clone()))
                    .flatten();
                let preserve = self.preserve_on_discover;
                self.preserve_on_discover = false;
                self.repos = repos;

                if self.repos.is_empty() {
                    self.not_a_repo = true;
                    self.repo_sel = 0;
                    self.repo_off = 0;
                    self.root = None;
                    self.worktree.clear();
                    self.commits.clear();
                    self.graph.clear();
                    self.reset_repo_view();
                    if self.focus == Panel::Repos {
                        self.focus = Panel::Graph;
                    }
                    return Action::None;
                }

                self.not_a_repo = false;
                if let Some(prev) = prev_path
                    && let Some(idx) = self.repos.iter().position(|r| r.path == prev)
                {
                    self.repo_sel = idx;
                } else {
                    self.repo_sel = 0;
                    self.repo_off = 0;
                    self.reset_repo_view();
                }

                if self.repos.len() > 1 {
                    if !preserve {
                        self.focus = Panel::Repos;
                    }
                } else if self.focus == Panel::Repos {
                    self.focus = Panel::Graph;
                }

                self.load_active_repo()
            }
            Loaded::Repo(req, data) if self.loading_repo == Some(req) => {
                self.loading_repo = None;
                match data {
                    RepoData::NotARepo => {
                        if self.has_multi_repos() {
                            self.error = Some(
                                tr(
                                    "No es un repositorio Git válido",
                                    "Not a valid Git repository",
                                )
                                .into(),
                            );
                        } else {
                            self.not_a_repo = true;
                        }
                        self.reset_repo_view();
                        Action::None
                    }
                    RepoData::Error(e) => {
                        self.not_a_repo = false;
                        self.error = Some(e);
                        self.reset_repo_view();
                        Action::None
                    }
                    RepoData::Loaded {
                        root,
                        worktree,
                        commits,
                    } => {
                        self.not_a_repo = false;
                        self.error = None;
                        self.root = Some(root);
                        self.worktree = worktree;
                        self.graph = layout_graph(&commits);
                        self.commits = commits;
                        self.graph_sel = self.graph_sel.min(self.total_rows().saturating_sub(1));
                        self.file_sel = 0;
                        self.file_off = 0;
                        self.diff_off = 0;
                        self.load_selected_row()
                    }
                }
            }
            Loaded::Commit(req, res) if self.loading_commit == Some(req) => {
                self.loading_commit = None;
                match res {
                    Ok(detail) => {
                        self.detail = Some(detail);
                        self.detail_err = None;
                        self.file_sel = 0;
                        self.file_off = 0;
                        self.diff_off = 0;
                        self.load_selected_diff()
                    }
                    Err(e) => {
                        self.detail = None;
                        self.detail_err = Some(e);
                        self.diff_text.clear();
                        Action::None
                    }
                }
            }
            Loaded::Diff(req, res) if self.loading_diff == Some(req) => {
                self.loading_diff = None;
                self.diff_off = 0;
                match res {
                    Ok(text) => {
                        self.diff_text = text;
                        self.diff_err = None;
                    }
                    Err(e) => {
                        self.diff_text.clear();
                        self.diff_err = Some(e);
                    }
                }
                Action::None
            }
            Loaded::Branches(res) => {
                if let Some(p) = self.picker.as_mut() {
                    p.on_branches(res);
                }
                Action::None
            }
            Loaded::Switched(res) => {
                if self.picker.as_mut().is_some_and(|p| p.on_switched(res)) {
                    self.picker = None;
                    return self.load_active_repo();
                }
                Action::None
            }
            _ => Action::None,
        }
    }

    fn load_selected_row(&mut self) -> Action {
        let Some(root) = self.root.clone() else {
            return Action::None;
        };
        self.file_sel = 0;
        self.file_off = 0;
        self.diff_off = 0;
        self.diff_text.clear();
        self.diff_err = None;
        if self.is_worktree_selected() {
            self.detail = None;
            self.detail_err = None;
            self.loading_commit = None;
            return self.load_selected_diff();
        }
        let Some(c) = self.selected_commit() else {
            self.detail = None;
            return Action::None;
        };
        let hash = c.hash.clone();
        let req = next_req();
        self.loading_commit = Some(req);
        self.loading_diff = None;
        Action::LoadCommit { req, root, hash }
    }

    fn load_selected_diff(&mut self) -> Action {
        let Some(root) = self.root.clone() else {
            return Action::None;
        };
        self.diff_off = 0;
        self.diff_err = None;
        let target = if self.is_worktree_selected() {
            let Some(f) = self.worktree.get(self.file_sel) else {
                self.diff_text.clear();
                return Action::None;
            };
            DiffTarget::Worktree {
                path: f.path.clone(),
                untracked: f.untracked,
            }
        } else {
            let Some(d) = &self.detail else {
                self.diff_text.clear();
                return Action::None;
            };
            let Some(f) = d.files.get(self.file_sel) else {
                self.diff_text.clear();
                return Action::None;
            };
            DiffTarget::Commit {
                hash: d.hash.clone(),
                path: f.path.clone(),
            }
        };
        let req = next_req();
        self.loading_diff = Some(req);
        Action::LoadDiff { req, root, target }
    }

    pub(super) fn picker_open(&self) -> bool {
        self.picker.is_some()
    }

    pub(super) fn on_key(&mut self, code: KeyCode) -> Action {
        if let Some(p) = self.picker.as_mut() {
            return match p.on_key(code) {
                super::branch::Action::None => Action::None,
                super::branch::Action::Close => {
                    self.picker = None;
                    Action::None
                }
                super::branch::Action::Pick(c) => match (self.root.clone(), c) {
                    (Some(root), super::branch::Choice::Switch(name)) => Action::Switch {
                        root,
                        name,
                        create: false,
                    },
                    (Some(root), super::branch::Choice::Create(name)) => Action::Switch {
                        root,
                        name,
                        create: true,
                    },
                    _ => Action::None,
                },
            };
        }
        let multi = self.has_multi_repos();
        match code {
            KeyCode::Char('v') => return Action::Close,
            KeyCode::Esc => {
                if matches!(self.focus, Panel::Graph | Panel::Repos) {
                    return Action::Close;
                }
                self.focus = Panel::Graph;
                return Action::None;
            }
            KeyCode::Char('r') => return self.reload_discover(true),
            KeyCode::Char('b') => {
                if let Some(root) = self.root.clone() {
                    self.picker = Some(super::branch::Picker::new());
                    return Action::ListBranches { root };
                }
                return Action::None;
            }
            KeyCode::Char('a') => {
                self.all_branches = !self.all_branches;
                self.graph_sel = 0;
                self.graph_off = 0;
                return self.load_active_repo();
            }
            KeyCode::Char(']' | 'l') | KeyCode::Right => {
                self.focus = match self.focus {
                    Panel::Repos => Panel::Graph,
                    Panel::Graph => Panel::Files,
                    Panel::Files => Panel::Diff,
                    Panel::Diff if multi => Panel::Repos,
                    Panel::Diff => Panel::Graph,
                };
                return Action::None;
            }
            KeyCode::Char('[' | 'h') | KeyCode::Left => {
                self.focus = match self.focus {
                    Panel::Repos => Panel::Diff,
                    Panel::Graph if multi => Panel::Repos,
                    Panel::Graph => Panel::Diff,
                    Panel::Files => Panel::Graph,
                    Panel::Diff => Panel::Files,
                };
                return Action::None;
            }
            KeyCode::Enter => {
                match self.focus {
                    Panel::Repos => self.focus = Panel::Graph,
                    Panel::Graph if self.files_len() > 0 => self.focus = Panel::Files,
                    Panel::Files => self.focus = Panel::Diff,
                    _ => {}
                }
                return Action::None;
            }
            _ => {}
        }

        let page_h = |r: Rect| r.height.saturating_sub(3).max(1) as usize;
        match self.focus {
            Panel::Repos => {
                let last = self.repos.len().saturating_sub(1);
                let prev = self.repo_sel;
                let next = match code {
                    KeyCode::Up | KeyCode::Char('k') => self.repo_sel.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => (self.repo_sel + 1).min(last),
                    KeyCode::PageUp => self.repo_sel.saturating_sub(page_h(self.repos_area)),
                    KeyCode::PageDown => (self.repo_sel + page_h(self.repos_area)).min(last),
                    KeyCode::Home => 0,
                    KeyCode::End => last,
                    _ => return Action::None,
                };
                if next != prev {
                    return self.select_repo(next);
                }
            }
            Panel::Graph => {
                let last = self.total_rows().saturating_sub(1);
                let prev = self.graph_sel;
                match code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.graph_sel = self.graph_sel.saturating_sub(1)
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.graph_sel = (self.graph_sel + 1).min(last)
                    }
                    KeyCode::PageUp => {
                        self.graph_sel = self.graph_sel.saturating_sub(page_h(self.graph_area))
                    }
                    KeyCode::PageDown => {
                        self.graph_sel = (self.graph_sel + page_h(self.graph_area)).min(last)
                    }
                    KeyCode::Home => self.graph_sel = 0,
                    KeyCode::End => self.graph_sel = last,
                    _ => return Action::None,
                }
                if self.graph_sel != prev {
                    return self.load_selected_row();
                }
            }
            Panel::Files => {
                let last = self.files_len().saturating_sub(1);
                let prev = self.file_sel;
                match code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.file_sel = self.file_sel.saturating_sub(1)
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.file_sel = (self.file_sel + 1).min(last)
                    }
                    KeyCode::PageUp => {
                        self.file_sel = self.file_sel.saturating_sub(page_h(self.files_area))
                    }
                    KeyCode::PageDown => {
                        self.file_sel = (self.file_sel + page_h(self.files_area)).min(last)
                    }
                    KeyCode::Home => self.file_sel = 0,
                    KeyCode::End => self.file_sel = last,
                    _ => return Action::None,
                }
                if self.file_sel != prev {
                    return self.load_selected_diff();
                }
            }
            Panel::Diff => {
                let step = page_h(self.diff_area);
                match code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.diff_off = self.diff_off.saturating_sub(1)
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.diff_off = (self.diff_off + 1).min(self.diff_max)
                    }
                    KeyCode::PageUp => self.diff_off = self.diff_off.saturating_sub(step),
                    KeyCode::PageDown => self.diff_off = (self.diff_off + step).min(self.diff_max),
                    KeyCode::Home => self.diff_off = 0,
                    KeyCode::End => self.diff_off = self.diff_max,
                    _ => {}
                }
            }
        }
        Action::None
    }

    pub(super) fn on_mouse(&mut self, m: MouseEvent) -> (bool, Action) {
        if self.picker.is_some() {
            return (true, Action::None);
        }
        let pos = Position::new(m.column, m.row);
        let hit = if self.repos_area.contains(pos) {
            Some(Panel::Repos)
        } else if self.graph_area.contains(pos) {
            Some(Panel::Graph)
        } else if self.files_area.contains(pos) {
            Some(Panel::Files)
        } else if self.diff_area.contains(pos) {
            Some(Panel::Diff)
        } else {
            None
        };
        let Some(panel) = hit else {
            return (false, Action::None);
        };
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let changed = self.focus != panel;
                self.focus = panel;
                match panel {
                    Panel::Repos => {
                        if m.row > self.repos_area.y
                            && m.row < self.repos_area.y + self.repos_area.height.saturating_sub(1)
                        {
                            let idx = self.repo_off + (m.row - self.repos_area.y - 1) as usize;
                            if idx < self.repos.len() && idx != self.repo_sel {
                                return (true, self.select_repo(idx));
                            }
                        }
                    }
                    Panel::Graph => {
                        if m.row > self.graph_area.y
                            && m.row < self.graph_area.y + self.graph_area.height.saturating_sub(1)
                        {
                            let idx = self.graph_off + (m.row - self.graph_area.y - 1) as usize;
                            if idx < self.total_rows() && idx != self.graph_sel {
                                self.graph_sel = idx;
                                return (true, self.load_selected_row());
                            }
                        }
                    }
                    Panel::Files => {
                        if m.row > self.files_area.y
                            && m.row < self.files_area.y + self.files_area.height.saturating_sub(1)
                        {
                            let idx = self.file_off + (m.row - self.files_area.y - 1) as usize;
                            if idx < self.files_len() && idx != self.file_sel {
                                self.file_sel = idx;
                                return (true, self.load_selected_diff());
                            }
                        }
                    }
                    Panel::Diff => {}
                }
                (changed, Action::None)
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = matches!(m.kind, MouseEventKind::ScrollUp);
                match panel {
                    Panel::Repos => {
                        let last = self.repos.len().saturating_sub(1);
                        let prev = self.repo_sel;
                        let next = if up {
                            self.repo_sel.saturating_sub(3)
                        } else {
                            (self.repo_sel + 3).min(last)
                        };
                        if next != prev {
                            return (true, self.select_repo(next));
                        }
                        (false, Action::None)
                    }
                    Panel::Graph => {
                        let last = self.total_rows().saturating_sub(1);
                        let prev = self.graph_sel;
                        self.graph_sel = if up {
                            self.graph_sel.saturating_sub(3)
                        } else {
                            (self.graph_sel + 3).min(last)
                        };
                        if self.graph_sel != prev {
                            return (true, self.load_selected_row());
                        }
                        (false, Action::None)
                    }
                    Panel::Files => {
                        let last = self.files_len().saturating_sub(1);
                        let prev = self.file_sel;
                        self.file_sel = if up {
                            self.file_sel.saturating_sub(3)
                        } else {
                            (self.file_sel + 3).min(last)
                        };
                        if self.file_sel != prev {
                            return (true, self.load_selected_diff());
                        }
                        (false, Action::None)
                    }
                    Panel::Diff => {
                        let prev = self.diff_off;
                        self.diff_off = if up {
                            self.diff_off.saturating_sub(3)
                        } else {
                            (self.diff_off + 3).min(self.diff_max)
                        };
                        (self.diff_off != prev, Action::None)
                    }
                }
            }
            _ => (false, Action::None),
        }
    }

    pub(super) fn draw(&mut self, f: &mut Frame, area: Rect, tick: u64) {
        if self.not_a_repo {
            self.repos_area = Rect::default();
            self.graph_area = area;
            self.files_area = Rect::default();
            self.diff_area = Rect::default();
            let title = Line::styled(" Git ", bold(c_accent()));
            let blk = block(title, c_border());
            let inner = blk.inner(area);
            f.render_widget(blk, area);
            let lines = vec![
                Line::default(),
                Line::styled(
                    tr(
                        "Este directorio no es un repositorio Git (ni contiene repos en subcarpetas)",
                        "This directory is not a Git repository (and no repos found in subfolders)",
                    ),
                    bold(c_attention()),
                ),
                Line::styled(self.cwd().display().to_string(), fg(c_dim())),
            ];
            f.render_widget(Paragraph::new(lines).alignment(Alignment::Center), inner);
            return;
        }

        let show_repos = self.has_multi_repos() && (area.width >= 88 || self.focus == Panel::Repos);
        let main_area = if show_repos {
            let side_w = if area.width >= 88 {
                24
            } else {
                (area.width / 3).clamp(16, 24)
            };
            let [repos_r, rest] =
                Layout::horizontal([Constraint::Length(side_w), Constraint::Min(0)]).areas(area);
            self.repos_area = repos_r;
            self.draw_repos(f, repos_r, tick);
            rest
        } else {
            self.repos_area = Rect::default();
            area
        };

        let [top, bottom] =
            Layout::vertical([Constraint::Percentage(55), Constraint::Percentage(45)])
                .areas(main_area);
        let [files_r, diff_r] =
            Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)])
                .areas(bottom);
        self.graph_area = top;
        self.files_area = files_r;
        self.diff_area = diff_r;

        self.draw_graph(f, top, tick);
        self.draw_files(f, files_r, tick);
        self.draw_diff(f, diff_r, tick);
        if let Some(p) = &self.picker {
            p.draw(f, area);
        }
    }

    fn draw_repos(&mut self, f: &mut Frame, area: Rect, tick: u64) {
        let focused = self.focus == Panel::Repos;
        let mut title = vec![Span::styled(
            format!(" Repos ({}) ", self.repos.len()),
            bold(if focused { c_accent() } else { c_fg() }),
        )];
        if self.loading_discover.is_some() {
            title.push(Span::styled(
                format!("{} ", spinner(tick)),
                bold(c_running()),
            ));
        }
        let blk = block(
            Line::from(title),
            if focused { c_accent() } else { c_border() },
        );
        let inner = blk.inner(area);
        f.render_widget(blk, area);

        let h = inner.height as usize;
        if h == 0 || self.repos.is_empty() {
            return;
        }
        self.repo_sel = self.repo_sel.min(self.repos.len() - 1);
        if self.repo_sel < self.repo_off {
            self.repo_off = self.repo_sel;
        } else if self.repo_sel >= self.repo_off + h {
            self.repo_off = self.repo_sel + 1 - h;
        }

        let w = inner.width as usize;
        let mut lines = Vec::with_capacity(h);
        for (idx, repo) in self.repos.iter().enumerate().skip(self.repo_off).take(h) {
            let selected = idx == self.repo_sel;
            let bg = selected.then(c_surface);
            let name_st = style_bg(
                if selected {
                    bold(c_accent())
                } else {
                    fg(c_fg())
                },
                bg,
            );
            let branch_st = style_bg(fg(c_dim()), bg);

            let mut spans = Vec::new();
            let used = if let Some(br) = &repo.branch {
                let suffix = format!(" ⎇ {br}");
                let (name_s, br_s) = if repo.name.width() + suffix.width() <= w {
                    (repo.name.clone(), suffix)
                } else {
                    let min_name = (w / 2).max(1);
                    let name_w = repo.name.width().min(w.saturating_sub(4).max(min_name));
                    let name_t = trunc(&repo.name, name_w);
                    let rem = w.saturating_sub(name_t.width());
                    let br_t = if rem >= 4 {
                        trunc(&suffix, rem)
                    } else {
                        String::new()
                    };
                    (name_t, br_t)
                };
                let u = name_s.width() + br_s.width();
                spans.push(Span::styled(name_s, name_st));
                if !br_s.is_empty() {
                    spans.push(Span::styled(br_s, branch_st));
                }
                u
            } else {
                let name_t = trunc(&repo.name, w);
                let u = name_t.width();
                spans.push(Span::styled(name_t, name_st));
                u
            };
            if selected && used < w {
                spans.push(Span::styled(
                    " ".repeat(w - used),
                    style_bg(Style::default(), bg),
                ));
            }
            lines.push(Line::from(spans));
        }
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn draw_graph(&mut self, f: &mut Frame, area: Rect, tick: u64) {
        let focused = self.focus == Panel::Graph;
        let scope = if self.all_branches {
            tr("todas las ramas", "all branches")
        } else {
            "HEAD"
        };
        let repo_name = self
            .repos
            .get(self.repo_sel)
            .map(|r| r.name.as_str())
            .or_else(|| {
                self.root
                    .as_deref()
                    .and_then(Path::file_name)
                    .and_then(|s| s.to_str())
            })
            .unwrap_or("Git");
        let idx_tag = if self.has_multi_repos() && self.repos_area.width == 0 {
            format!("[{}/{}] ", self.repo_sel + 1, self.repos.len())
        } else {
            String::new()
        };
        let mut title = vec![
            Span::styled(format!(" ⎇ Git · {idx_tag}{repo_name} "), bold(c_accent())),
            Span::styled(format!("({scope}) "), fg(c_dim())),
        ];
        if self.loading_discover.is_some() || self.loading_repo.is_some() {
            title.push(Span::styled(
                format!("{} ", spinner(tick)),
                bold(c_running()),
            ));
        }
        let blk = block(
            Line::from(title),
            if focused { c_accent() } else { c_border() },
        );
        let inner = blk.inner(area);
        f.render_widget(blk, area);

        if let Some(err) = &self.error {
            f.render_widget(
                Paragraph::new(Line::styled(err.clone(), fg(c_error()))),
                inner,
            );
            return;
        }
        let total = self.total_rows();
        if total == 0 {
            let msg = if self.loading_discover.is_some() || self.loading_repo.is_some() {
                tr("Cargando repositorio…", "Loading repository…")
            } else {
                tr(
                    "Repositorio Git vacío (sin commits ni cambios)",
                    "Empty Git repository (no commits or changes)",
                )
            };
            f.render_widget(
                Paragraph::new(Line::styled(msg, fg(c_dim()))).alignment(Alignment::Center),
                inner,
            );
            return;
        }

        let h = inner.height as usize;
        if h == 0 {
            return;
        }
        self.graph_sel = self.graph_sel.min(total - 1);
        if self.graph_sel < self.graph_off {
            self.graph_off = self.graph_sel;
        } else if self.graph_sel >= self.graph_off + h {
            self.graph_off = self.graph_sel + 1 - h;
        }

        let w = inner.width as usize;
        let has_wt = self.has_worktree_row();
        let mut lines = Vec::with_capacity(h);
        for row_idx in self.graph_off..(self.graph_off + h).min(total) {
            let selected = row_idx == self.graph_sel;
            let bg = selected.then(c_surface);
            let mut spans: Vec<Span<'static>> = vec![];
            let mut used = 0usize;

            if has_wt && row_idx == 0 {
                let g = Span::styled("◌ ", style_bg(bold(c_attention()), bg));
                used += g.width();
                spans.push(g);
                let label = tr_fmt!(
                    "Cambios sin commitear ({})",
                    "Uncommitted changes ({})",
                    self.worktree.len()
                );
                let txt = trunc(&label, w.saturating_sub(used));
                used += txt.width();
                spans.push(Span::styled(txt, style_bg(bold(c_attention()), bg)));
            } else {
                let ci = row_idx - usize::from(has_wt);
                if let (Some(c), Some(gr)) = (self.commits.get(ci), self.graph.get(ci)) {
                    for cell in &gr.cells {
                        let st = if cell.ch == ' ' {
                            style_bg(Style::default(), bg)
                        } else {
                            let col = lane_color(cell.color);
                            let base = if matches!(cell.ch, '●' | '◉' | '◆') {
                                bold(col)
                            } else {
                                fg(col)
                            };
                            style_bg(base, bg)
                        };
                        spans.push(Span::styled(cell.ch.to_string(), st));
                        used += 1;
                    }
                    spans.push(Span::styled(" ", style_bg(Style::default(), bg)));
                    used += 1;

                    // Meta suffix: author · rel_date  short_hash
                    let meta = format!(" {} · {}  {}", c.author, c.rel_date, c.short);
                    let show_meta = w > used + meta.width() + 18;
                    let avail = if show_meta {
                        w.saturating_sub(used + meta.width())
                    } else {
                        w.saturating_sub(used)
                    };

                    // Ref badges
                    let mut left_used = 0usize;
                    for b in &c.refs {
                        let text = match b.kind {
                            RefKind::Tag => format!("🏷 {} ", b.label),
                            _ => format!("[{}] ", b.label),
                        };
                        if left_used + text.width() + 4 > avail {
                            break;
                        }
                        let st = match b.kind {
                            RefKind::Head => bold(c_running()),
                            RefKind::Local => bold(c_ok()),
                            RefKind::Remote => fg(c_purple()),
                            RefKind::Tag => bold(c_attention()),
                        };
                        left_used += text.width();
                        spans.push(Span::styled(text, style_bg(st, bg)));
                    }

                    let subj_w = avail.saturating_sub(left_used);
                    let subj = trunc(&c.subject, subj_w);
                    let subj_st = if c.is_head { bold(c_fg()) } else { fg(c_fg()) };
                    used += left_used + subj.width();
                    spans.push(Span::styled(subj, style_bg(subj_st, bg)));

                    if show_meta {
                        let pad = w.saturating_sub(used + meta.width());
                        if pad > 0 {
                            spans.push(Span::styled(
                                " ".repeat(pad),
                                style_bg(Style::default(), bg),
                            ));
                            used += pad;
                        }
                        spans.push(Span::styled(
                            format!(" {} · {} ", c.author, c.rel_date),
                            style_bg(fg(c_dim()), bg),
                        ));
                        spans.push(Span::styled(
                            format!(" {}", c.short),
                            style_bg(fg(c_accent()), bg),
                        ));
                        used += meta.width();
                    }
                }
            }

            if selected && used < w {
                spans.push(Span::styled(
                    " ".repeat(w - used),
                    style_bg(Style::default(), bg),
                ));
            }
            lines.push(Line::from(spans));
        }
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn draw_files(&mut self, f: &mut Frame, area: Rect, tick: u64) {
        let focused = self.focus == Panel::Files;
        let count = self.files_len();
        let mut title = vec![Span::styled(
            tr_fmt!(" Archivos ({count}) ", " Files ({count}) "),
            bold(if focused { c_accent() } else { c_fg() }),
        )];
        if self.loading_commit.is_some() {
            title.push(Span::styled(
                format!("{} ", spinner(tick)),
                bold(c_running()),
            ));
        }
        let blk = block(
            Line::from(title),
            if focused { c_accent() } else { c_border() },
        );
        let inner = blk.inner(area);
        f.render_widget(blk, area);

        if let Some(err) = &self.detail_err {
            f.render_widget(
                Paragraph::new(Line::styled(err.clone(), fg(c_error()))),
                inner,
            );
            return;
        }
        let h = inner.height as usize;
        if h == 0 {
            return;
        }
        if count == 0 {
            let msg = if self.loading_commit.is_some() {
                tr("Cargando archivos…", "Loading files…")
            } else {
                tr("Sin archivos modificados", "No changed files")
            };
            f.render_widget(Paragraph::new(Line::styled(msg, fg(c_dim()))), inner);
            return;
        }

        self.file_sel = self.file_sel.min(count - 1);
        if self.file_sel < self.file_off {
            self.file_off = self.file_sel;
        } else if self.file_sel >= self.file_off + h {
            self.file_off = self.file_sel + 1 - h;
        }

        let w = inner.width as usize;
        let mut lines = Vec::with_capacity(h);
        if self.is_worktree_selected() {
            for (idx, sf) in self.worktree.iter().enumerate().skip(self.file_off).take(h) {
                let selected = idx == self.file_sel;
                let bg = selected.then(c_surface);
                let badge = format!("{}{} ", sf.xy[0], sf.xy[1]);
                let badge_c = worktree_status_color(sf.xy);
                let path = trunc_start(&sf.display, w.saturating_sub(badge.width()));
                let used = badge.width() + path.width();
                let mut spans = vec![
                    Span::styled(badge, style_bg(bold(badge_c), bg)),
                    Span::styled(path, style_bg(fg(c_fg()), bg)),
                ];
                if selected && used < w {
                    spans.push(Span::styled(
                        " ".repeat(w - used),
                        style_bg(Style::default(), bg),
                    ));
                }
                lines.push(Line::from(spans));
            }
        } else if let Some(detail) = &self.detail {
            for (idx, cf) in detail.files.iter().enumerate().skip(self.file_off).take(h) {
                let selected = idx == self.file_sel;
                let bg = selected.then(c_surface);
                let badge = format!("{} ", cf.status);
                let badge_c = commit_status_color(&cf.status);
                let stat_add = cf.added.map(|n| format!(" +{n}")).unwrap_or_default();
                let stat_del = cf.deleted.map(|n| format!(" -{n}")).unwrap_or_default();
                let stat_w = stat_add.width() + stat_del.width();
                let path = trunc_start(&cf.display, w.saturating_sub(badge.width() + stat_w));
                let mut used = badge.width() + path.width() + stat_w;
                let mut spans = vec![
                    Span::styled(badge, style_bg(bold(badge_c), bg)),
                    Span::styled(path, style_bg(fg(c_fg()), bg)),
                ];
                let pad = w.saturating_sub(used);
                if pad > 0 {
                    spans.push(Span::styled(
                        " ".repeat(pad),
                        style_bg(Style::default(), bg),
                    ));
                    used += pad;
                }
                if !stat_add.is_empty() {
                    spans.push(Span::styled(stat_add, style_bg(fg(c_ok()), bg)));
                }
                if !stat_del.is_empty() {
                    spans.push(Span::styled(stat_del, style_bg(fg(c_error()), bg)));
                }
                if selected && used < w {
                    spans.push(Span::styled(
                        " ".repeat(w - used),
                        style_bg(Style::default(), bg),
                    ));
                }
                lines.push(Line::from(spans));
            }
        }
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn draw_diff(&mut self, f: &mut Frame, area: Rect, tick: u64) {
        let focused = self.focus == Panel::Diff;
        let selected_file = if self.is_worktree_selected() {
            self.worktree.get(self.file_sel).map(|f| f.display.as_str())
        } else {
            self.detail
                .as_ref()
                .and_then(|d| d.files.get(self.file_sel))
                .map(|f| f.display.as_str())
        };
        let mut title = vec![Span::styled(
            match selected_file {
                Some(p) => format!(
                    " Diff · {} ",
                    trunc_start(p, area.width.saturating_sub(14) as usize)
                ),
                None => " Diff ".into(),
            },
            bold(if focused { c_accent() } else { c_fg() }),
        )];
        if self.loading_diff.is_some() {
            title.push(Span::styled(
                format!("{} ", spinner(tick)),
                bold(c_running()),
            ));
        }
        let blk = block(
            Line::from(title),
            if focused { c_accent() } else { c_border() },
        );
        let inner = blk.inner(area);
        f.render_widget(blk, area);

        let h = inner.height as usize;
        if h == 0 {
            return;
        }
        let w = inner.width as usize;
        let mut header: Vec<Line<'static>> = vec![];

        // Commit / worktree header
        if self.is_worktree_selected() {
            header.push(Line::styled(
                tr_fmt!(
                    "Cambios sin commitear ({} archivo(s))",
                    "Uncommitted changes ({} file(s))",
                    self.worktree.len()
                ),
                bold(c_attention()),
            ));
            header.push(Line::styled("─".repeat(w.min(60)), fg(c_border())));
        } else if let Some(d) = &self.detail {
            header.push(Line::from(vec![
                Span::styled(
                    d.hash.chars().take(12).collect::<String>(),
                    bold(c_accent()),
                ),
                Span::styled(format!("  {} · {}", d.author, d.date), fg(c_dim())),
            ]));
            for ml in d.message.lines() {
                header.push(Line::styled(ml.to_string(), fg(c_fg())));
            }
            header.push(Line::styled("─".repeat(w.min(60)), fg(c_border())));
        }

        let body_len = if self.diff_err.is_some() || self.diff_text.is_empty() {
            1
        } else {
            self.diff_text.lines().count()
        };
        let total = header.len() + body_len;
        self.diff_max = total.saturating_sub(h);
        self.diff_off = self.diff_off.min(self.diff_max);

        let mut visible: Vec<Line<'static>> = Vec::with_capacity(h);
        let hdr_len = header.len();
        if self.diff_off < hdr_len {
            visible.extend(header.into_iter().skip(self.diff_off).take(h));
        }
        let rem = h.saturating_sub(visible.len());
        if rem > 0 {
            let body_skip = self.diff_off.saturating_sub(hdr_len);
            if let Some(err) = &self.diff_err {
                if body_skip == 0 {
                    visible.push(Line::styled(err.clone(), fg(c_error())));
                }
            } else if self.loading_diff.is_some() && self.diff_text.is_empty() {
                if body_skip == 0 {
                    visible.push(Line::styled(
                        tr("Cargando diff…", "Loading diff…"),
                        fg(c_dim()),
                    ));
                }
            } else if self.diff_text.is_empty() {
                if body_skip == 0 {
                    visible.push(Line::styled(
                        tr("(sin cambios de texto)", "(no text diff)"),
                        fg(c_dim()),
                    ));
                }
            } else {
                visible.extend(
                    self.diff_text
                        .lines()
                        .skip(body_skip)
                        .take(rem)
                        .map(style_diff_line),
                );
            }
        }
        f.render_widget(Paragraph::new(visible), inner);
    }
}

fn style_bg(st: Style, bg: Option<Color>) -> Style {
    match bg {
        Some(c) => st.bg(c),
        None => st,
    }
}

fn worktree_status_color(xy: [char; 2]) -> Color {
    if xy == ['?', '?'] {
        c_attention()
    } else if xy[0] == 'D' || xy[1] == 'D' {
        c_error()
    } else if xy[0] == 'A' {
        c_ok()
    } else if xy[0] == 'R' || xy[0] == 'C' {
        c_purple()
    } else {
        c_orange()
    }
}

fn commit_status_color(s: &str) -> Color {
    match s {
        "A" => c_ok(),
        "D" => c_error(),
        "R" | "C" => c_purple(),
        _ => c_orange(),
    }
}

pub(super) fn style_diff_line(line: &str) -> Line<'static> {
    let st = if line.starts_with("+++")
        || line.starts_with("---")
        || line.starts_with("diff --git")
        || line.starts_with("index ")
    {
        fg(c_dim())
    } else if line.starts_with("@@") {
        bold(c_accent())
    } else if line.starts_with('+') {
        fg(c_ok())
    } else if line.starts_with('-') {
        fg(c_error())
    } else {
        fg(c_fg())
    };
    Line::styled(line.to_string(), st)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(hash: &str, parents: &[&str], is_head: bool) -> Commit {
        Commit {
            hash: hash.into(),
            short: hash.chars().take(7).collect(),
            parents: parents.iter().map(|s| (*s).into()).collect(),
            refs: vec![],
            is_head,
            author: "dev".into(),
            rel_date: "1h ago".into(),
            subject: hash.into(),
        }
    }

    fn row_chars(r: &GraphRow) -> String {
        r.cells.iter().map(|c| c.ch).collect()
    }

    #[test]
    fn graph_linear_history() {
        let commits = vec![
            commit("c3", &["c2"], true),
            commit("c2", &["c1"], false),
            commit("c1", &[], false),
        ];
        let rows = layout_graph(&commits);
        assert_eq!(row_chars(&rows[0]), "◉");
        assert_eq!(row_chars(&rows[1]), "●");
        assert_eq!(row_chars(&rows[2]), "●");
        assert_eq!(rows[0].cells[0].color, rows[1].cells[0].color);
        assert_eq!(rows[1].cells[0].color, rows[2].cells[0].color);
    }

    #[test]
    fn graph_branch_and_merge() {
        let commits = vec![
            commit("m", &["a", "b"], true),
            commit("b", &["a"], false),
            commit("a", &["root"], false),
            commit("root", &[], false),
        ];
        let rows = layout_graph(&commits);
        assert_eq!(row_chars(&rows[0]), "◉─╮");
        assert_eq!(row_chars(&rows[1]), "│ ●");
        assert_eq!(row_chars(&rows[2]), "●─╯");
        assert_eq!(row_chars(&rows[3]), "●");
        // Merge branch gets a distinct color from main lane.
        assert_ne!(rows[1].cells[0].color, rows[1].cells[2].color);
    }

    #[test]
    fn graph_multiple_concurrent_branches() {
        // Two independent branch tips converging on a shared base.
        let commits = vec![
            commit("tip_a", &["base"], true),
            commit("tip_b", &["base"], false),
            commit("base", &[], false),
        ];
        let rows = layout_graph(&commits);
        assert_eq!(row_chars(&rows[0]), "◉");
        assert_eq!(row_chars(&rows[1]), "│ ●");
        assert_eq!(row_chars(&rows[2]), "●─╯");
        assert_ne!(rows[1].cells[0].color, rows[1].cells[2].color);
    }

    #[test]
    fn parses_git_status_porcelain() {
        let sample = concat!(
            " M src/main.rs\n",
            "A  src/new.rs\n",
            "MM src/both.rs\n",
            "R  old.rs -> new.rs\n",
            "?? \"path with spaces/a.txt\"\n",
        );
        let files = parse_porcelain(sample);
        assert_eq!(files.len(), 5);
        assert_eq!(files[0].xy, [' ', 'M']);
        assert_eq!(files[0].path, "src/main.rs");
        assert!(!files[0].untracked);

        assert_eq!(files[1].xy, ['A', ' ']);
        assert_eq!(files[2].xy, ['M', 'M']);

        assert_eq!(files[3].xy, ['R', ' ']);
        assert_eq!(files[3].path, "new.rs");
        assert_eq!(files[3].display, "old.rs -> new.rs");

        assert_eq!(files[4].xy, ['?', '?']);
        assert_eq!(files[4].path, "path with spaces/a.txt");
        assert!(files[4].untracked);
    }

    #[test]
    fn parses_ref_decorations() {
        let remotes = vec!["origin".to_string()];
        let (refs, is_head) = parse_refs(
            "HEAD -> feature/git, origin/master, tag: v1.2.1, local/branch",
            &remotes,
        );
        assert!(is_head);
        assert_eq!(
            refs,
            vec![
                RefBadge {
                    kind: RefKind::Head,
                    label: "HEAD -> feature/git".into()
                },
                RefBadge {
                    kind: RefKind::Remote,
                    label: "origin/master".into()
                },
                RefBadge {
                    kind: RefKind::Tag,
                    label: "v1.2.1".into()
                },
                RefBadge {
                    kind: RefKind::Local,
                    label: "local/branch".into()
                },
            ]
        );

        let (detached, is_head2) = parse_refs("HEAD, origin/main", &remotes);
        assert!(is_head2);
        assert_eq!(detached[0].kind, RefKind::Head);
        assert_eq!(detached[1].kind, RefKind::Remote);
    }

    fn open_single_repo(path: &str) -> (View, u64) {
        let p = PathBuf::from(path);
        let (mut v, act) = View::open(vec![p.clone()]);
        let dreq = match act {
            Action::Discover { req, .. } => req,
            _ => panic!("expected Discover"),
        };
        let next = v.on_loaded(Loaded::Discovered(
            dreq,
            vec![RepoEntry {
                name: p
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.into()),
                path: p,
                branch: Some("main".into()),
            }],
        ));
        let req = match next {
            Action::LoadRepo { req, .. } => req,
            _ => panic!("expected LoadRepo"),
        };
        (v, req)
    }

    #[test]
    fn esc_returns_to_graph_before_closing() {
        let (mut v, _) = View::open(vec![PathBuf::from("/tmp")]);
        v.focus = Panel::Diff;
        assert!(matches!(v.on_key(KeyCode::Esc), Action::None));
        assert_eq!(v.focus, Panel::Graph);
        assert!(matches!(v.on_key(KeyCode::Esc), Action::Close));

        v.focus = Panel::Files;
        assert!(matches!(v.on_key(KeyCode::Char('v')), Action::Close));
    }

    #[test]
    fn renders_not_a_repo_and_populated_view() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let (mut v, act) = View::open(vec![PathBuf::from("/tmp/not-git")]);
        let req = match act {
            Action::Discover { req, .. } => req,
            _ => panic!("expected Discover"),
        };
        v.on_loaded(Loaded::Discovered(req, vec![]));
        assert!(v.not_a_repo);
        term.draw(|f| v.draw(f, f.area(), 0)).unwrap();

        let (mut v2, req2) = open_single_repo("/tmp/repo");
        let next = v2.on_loaded(Loaded::Repo(
            req2,
            RepoData::Loaded {
                root: PathBuf::from("/tmp/repo"),
                worktree: vec![StatusFile {
                    xy: [' ', 'M'],
                    path: "src/lib.rs".into(),
                    display: "src/lib.rs".into(),
                    untracked: false,
                }],
                commits: vec![commit("abc1234", &[], true)],
            },
        ));
        assert!(matches!(next, Action::LoadDiff { .. }));
        if let Action::LoadDiff { req, .. } = next {
            v2.on_loaded(Loaded::Diff(
                req,
                Ok("--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n".into()),
            ));
        }
        term.draw(|f| v2.draw(f, f.area(), 0)).unwrap();
    }

    #[test]
    fn graph_edge_cases_empty_octopus_and_left_merge() {
        assert!(layout_graph(&[]).is_empty());

        // Octopus merge with 3 parents.
        let octo = vec![
            commit("m", &["p1", "p2", "p3"], true),
            commit("p3", &["base"], false),
            commit("p2", &["base"], false),
            commit("p1", &["base"], false),
            commit("base", &[], false),
        ];
        let rows = layout_graph(&octo);
        assert_eq!(row_chars(&rows[0]), "◉─┬─╮");
        assert_ne!(rows[0].cells[0].color, rows[0].cells[2].color);
        assert_ne!(rows[0].cells[2].color, rows[0].cells[4].color);
        assert_eq!(row_chars(&rows[4]), "●─┴─╯");

        // Merge on lane 1 whose 2nd parent already lives on lane 0 (t < col).
        let left = vec![
            commit("a", &["shared"], true),
            commit("b", &["b_prev", "shared"], false),
            commit("b_prev", &["shared"], false),
            commit("shared", &[], false),
        ];
        let lrows = layout_graph(&left);
        assert_eq!(row_chars(&lrows[1]), "├─◆");
        assert_eq!(row_chars(&lrows[3]), "●─╯");
    }

    #[test]
    fn loads_real_git_repo_unborn_renames_binary_non_ascii_and_diffs() {
        let dir = std::env::temp_dir().join(format!(
            "copilot-hive-git-test-{}-{}",
            std::process::id(),
            next_req()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let o = Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&o.stderr)
            );
        };

        // Before `git init`, directory is not a repo (temp_dir is outside git).
        if !Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(&dir)
            .output()
            .unwrap()
            .status
            .success()
        {
            assert!(matches!(load_repo_blocking(&dir, true), RepoData::NotARepo));
        }

        run(&["init"]);
        run(&["config", "user.name", "Tester"]);
        run(&["config", "user.email", "tester@example.com"]);

        // Empty repo (unborn HEAD) with staged spaces, untracked non-ASCII, untracked binary.
        std::fs::write(dir.join("hello world.txt"), "line1\n").unwrap();
        run(&["add", "hello world.txt"]);
        std::fs::write(dir.join("café.txt"), "áéíóú\n").unwrap();
        std::fs::write(dir.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();

        let root = match load_repo_blocking(&dir, true) {
            RepoData::Loaded {
                root,
                worktree,
                commits,
            } => {
                assert!(commits.is_empty());
                assert!(
                    worktree
                        .iter()
                        .any(|f| f.path == "hello world.txt" && !f.untracked)
                );
                assert!(worktree.iter().any(|f| f.path == "café.txt" && f.untracked));
                assert!(worktree.iter().any(|f| f.path == "bin.dat" && f.untracked));
                root
            }
            _ => panic!("expected RepoData::Loaded on unborn HEAD"),
        };

        // Unborn HEAD staged diff falls back to --cached.
        let staged_diff = load_diff_blocking(
            &root,
            &DiffTarget::Worktree {
                path: "hello world.txt".into(),
                untracked: false,
            },
        )
        .unwrap();
        assert!(staged_diff.contains("+line1"));

        // Untracked non-ASCII text and binary diffs.
        let text_diff = load_diff_blocking(
            &root,
            &DiffTarget::Worktree {
                path: "café.txt".into(),
                untracked: true,
            },
        )
        .unwrap();
        assert!(text_diff.contains("+áéíóú"));
        let bin_diff = load_diff_blocking(
            &root,
            &DiffTarget::Worktree {
                path: "bin.dat".into(),
                untracked: true,
            },
        )
        .unwrap();
        assert!(bin_diff.contains("binar"));

        // Root commit with binary + non-ASCII + spaces.
        run(&["add", "-A"]);
        run(&["commit", "-m", "initial commit"]);
        let root_hash = match load_repo_blocking(&dir, true) {
            RepoData::Loaded {
                worktree, commits, ..
            } => {
                assert!(worktree.is_empty());
                assert_eq!(commits.len(), 1);
                assert!(commits[0].parents.is_empty());
                commits[0].hash.clone()
            }
            _ => panic!("expected Loaded after initial commit"),
        };
        let detail = load_commit_blocking(&root, &root_hash).unwrap();
        let bin = detail.files.iter().find(|f| f.path == "bin.dat").unwrap();
        assert_eq!((bin.added, bin.deleted), (None, None));
        let cafe = detail.files.iter().find(|f| f.path == "café.txt").unwrap();
        assert_eq!((cafe.added, cafe.deleted), (Some(1), Some(0)));

        // Rename file with spaces and verify diff-tree parsing + commit diff.
        run(&["mv", "hello world.txt", "renamed file.txt"]);
        run(&["commit", "-m", "rename file"]);
        let ren_hash = match load_repo_blocking(&dir, true) {
            RepoData::Loaded { commits, .. } => commits[0].hash.clone(),
            _ => panic!("expected Loaded after rename"),
        };
        let ren_detail = load_commit_blocking(&root, &ren_hash).unwrap();
        assert_eq!(ren_detail.files.len(), 1);
        assert_eq!(ren_detail.files[0].status, "R");
        assert_eq!(ren_detail.files[0].path, "renamed file.txt");
        assert_eq!(
            ren_detail.files[0].display,
            "hello world.txt -> renamed file.txt"
        );
        let ren_diff = load_diff_blocking(
            &root,
            &DiffTarget::Commit {
                hash: ren_hash,
                path: "renamed file.txt".into(),
            },
        )
        .unwrap();
        assert!(ren_diff.contains("renamed file.txt"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_tiny_terminal_and_handles_mouse() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::crossterm::event::KeyModifiers;

        let (mut v, req) = open_single_repo("/tmp/repo");
        let _ = v.on_loaded(Loaded::Repo(
            req,
            RepoData::Loaded {
                root: PathBuf::from("/tmp/repo"),
                worktree: vec![
                    StatusFile {
                        xy: [' ', 'M'],
                        path: "a.rs".into(),
                        display: "a.rs".into(),
                        untracked: false,
                    },
                    StatusFile {
                        xy: ['?', '?'],
                        path: "b.rs".into(),
                        display: "b.rs".into(),
                        untracked: true,
                    },
                ],
                commits: vec![commit("c2", &["c1"], true), commit("c1", &[], false)],
            },
        ));

        // Tiny terminal does not panic.
        let mut tiny = Terminal::new(TestBackend::new(10, 5)).unwrap();
        tiny.draw(|f| v.draw(f, f.area(), 0)).unwrap();

        // Standard small terminal (60x18) populates panel rects and supports mouse click/scroll.
        let mut small = Terminal::new(TestBackend::new(60, 18)).unwrap();
        small.draw(|f| v.draw(f, f.area(), 0)).unwrap();

        let click = |col, row| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        };
        // Click 2nd row inside Files panel -> focuses Files and selects b.rs.
        let (dirty, act) = v.on_mouse(click(v.files_area.x + 1, v.files_area.y + 2));
        assert!(dirty);
        assert_eq!(v.focus, Panel::Files);
        assert_eq!(v.file_sel, 1);
        assert!(matches!(act, Action::LoadDiff { .. }));

        // Click 2nd row inside Graph panel -> focuses Graph and selects commit c2.
        let (dirty, act) = v.on_mouse(click(v.graph_area.x + 1, v.graph_area.y + 2));
        assert!(dirty);
        assert_eq!(v.focus, Panel::Graph);
        assert_eq!(v.graph_sel, 1);
        assert!(matches!(act, Action::LoadCommit { .. }));
    }

    #[test]
    fn switch_cwd_resets_graph_scroll_and_error_clears_stale_data() {
        let (mut v, req) = open_single_repo("/tmp/repo-a");
        let _ = v.on_loaded(Loaded::Repo(
            req,
            RepoData::Loaded {
                root: PathBuf::from("/tmp/repo-a"),
                worktree: vec![StatusFile {
                    xy: [' ', 'M'],
                    path: "a.rs".into(),
                    display: "a.rs".into(),
                    untracked: false,
                }],
                commits: vec![commit("c2", &["c1"], true), commit("c1", &[], false)],
            },
        ));
        v.detail = Some(CommitDetail {
            hash: "c2".into(),
            author: "dev".into(),
            date: "2026-01-01".into(),
            message: "msg".into(),
            files: vec![],
        });
        v.diff_text = "stale diff".into();
        v.graph_sel = 2;
        v.graph_off = 1;

        let dreq2 = match v.switch_dirs(vec![PathBuf::from("/tmp/repo-b")]) {
            Action::Discover { req, .. } => req,
            _ => panic!("expected Discover"),
        };
        assert_eq!((v.graph_sel, v.graph_off), (0, 0));

        let req2 = match v.on_loaded(Loaded::Discovered(
            dreq2,
            vec![RepoEntry {
                name: "repo-b".into(),
                path: PathBuf::from("/tmp/repo-b"),
                branch: Some("main".into()),
            }],
        )) {
            Action::LoadRepo { req, .. } => req,
            _ => panic!("expected LoadRepo"),
        };

        v.on_loaded(Loaded::Repo(req2, RepoData::Error("git failed".into())));
        assert_eq!(v.error.as_deref(), Some("git failed"));
        assert!(v.root.is_none());
        assert!(v.worktree.is_empty());
        assert!(v.commits.is_empty());
        assert!(v.graph.is_empty());
        assert!(v.detail.is_none());
        assert!(v.diff_text.is_empty());
    }

    #[test]
    fn parses_name_status_z_with_special_chars_and_renames() {
        let special = r#"dir/"quoted"\file.txt"#;
        let raw = format!("M\0{special}\0R100\0old\"a.rs\0new\\b.rs\0C090\0src.rs\0dst.rs\0");
        let stats = HashMap::from([
            (special.to_string(), (Some(3), Some(1))),
            ("new\\b.rs".to_string(), (Some(2), Some(0))),
            ("dst.rs".to_string(), (Some(5), Some(0))),
        ]);
        let files = parse_name_status_z(&raw, &stats);
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].status, "M");
        assert_eq!(files[0].path, special);
        assert_eq!((files[0].added, files[0].deleted), (Some(3), Some(1)));

        assert_eq!(files[1].status, "R");
        assert_eq!(files[1].path, "new\\b.rs");
        assert_eq!(files[1].display, "old\"a.rs -> new\\b.rs");
        assert_eq!((files[1].added, files[1].deleted), (Some(2), Some(0)));

        assert_eq!(files[2].status, "C");
        assert_eq!(files[2].path, "dst.rs");
        assert_eq!(files[2].display, "src.rs -> dst.rs");
        assert_eq!((files[2].added, files[2].deleted), (Some(5), Some(0)));
    }

    #[test]
    fn graph_reused_converging_lane_uses_t_junction_or_cross() {
        // Rightmost converging lane reused by a merge's 2nd parent -> `┤`.
        let rows = layout_graph(&[
            commit("t1", &["m"], true),
            commit("t2", &["m"], false),
            commit("m", &["p1", "p2"], false),
            commit("p2", &["base"], false),
            commit("p1", &["base"], false),
            commit("base", &[], false),
        ]);
        assert_eq!(row_chars(&rows[2]), "◆─┤");

        // Converging lane reused while another extra parent extends further right -> `┼`.
        let rows2 = layout_graph(&[
            commit("t1", &["m"], true),
            commit("t2", &["m"], false),
            commit("m", &["p1", "p2", "p3"], false),
            commit("p3", &["base"], false),
            commit("p2", &["base"], false),
            commit("p1", &["base"], false),
            commit("base", &[], false),
        ]);
        assert_eq!(row_chars(&rows2[2]), "◆─┼─╮");
    }

    #[test]
    fn discovers_nested_repos_below_a_repo_root() {
        let root = std::env::temp_dir().join(format!(
            "copilot-hive-nested-test-{}-{}",
            std::process::id(),
            next_req()
        ));
        for p in [root.clone(), root.join("bff")] {
            std::fs::create_dir_all(p.join(".git/objects")).unwrap();
            std::fs::create_dir_all(p.join(".git/refs")).unwrap();
            std::fs::write(p.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        }
        let repos = discover_repos(std::slice::from_ref(&root));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(repos.len(), 2, "{repos:?}");
    }

    #[test]
    fn discovers_multiple_repos_in_workspace_folder() {
        let base = std::env::temp_dir().join(format!(
            "copilot-hive-ws-test-{}-{}",
            std::process::id(),
            next_req()
        ));
        let ws = base.join("ws");
        let extra = base.join("external-lib");
        let make_repo = |p: &Path, branch: &str| {
            std::fs::create_dir_all(p.join(".git/objects")).unwrap();
            std::fs::create_dir_all(p.join(".git/refs")).unwrap();
            std::fs::write(p.join(".git/HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();
        };

        // Depth 1 repo (with a nested repo inside it that must NOT be descended into).
        make_repo(&ws.join("api"), "main");
        make_repo(&ws.join("api/nested"), "ignored-nested");

        // Depth 2 repo (with `.git` file like a worktree/submodule).
        let wt_gitdir = base.join("wt-gitdir");
        std::fs::create_dir_all(&wt_gitdir).unwrap();
        std::fs::write(wt_gitdir.join("HEAD"), "ref: refs/heads/feat/wt\n").unwrap();
        let web = ws.join("apps/web");
        std::fs::create_dir_all(&web).unwrap();
        std::fs::write(
            web.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .unwrap();

        // Depth 3 repo (beyond depth 2 limit, must be ignored).
        make_repo(&ws.join("a/b/too-deep"), "deep");

        // Hidden and heavy directories (must be ignored).
        make_repo(&ws.join(".hidden/repo"), "hidden");
        make_repo(&ws.join("node_modules/pkg"), "nm");
        make_repo(&ws.join("target/sub"), "tgt");

        // Extra dir repo (outside ws) + duplicate root.
        make_repo(&extra, "dev");

        let repos = discover_repos(&[ws.clone(), extra.clone(), ws.clone()]);
        let names: Vec<(&str, Option<&str>)> = repos
            .iter()
            .map(|r| (r.name.as_str(), r.branch.as_deref()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("api", Some("main")),
                ("apps/web", Some("feat/wt")),
                ("external-lib", Some("dev")),
            ]
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn multi_repo_view_navigation_refresh_and_render() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::crossterm::event::KeyModifiers;

        let repos = vec![
            RepoEntry {
                name: "alpha".into(),
                path: PathBuf::from("/tmp/ws/alpha"),
                branch: Some("main".into()),
            },
            RepoEntry {
                name: "beta".into(),
                path: PathBuf::from("/tmp/ws/beta"),
                branch: Some("dev".into()),
            },
        ];

        let (mut v, act) = View::open(vec![PathBuf::from("/tmp/ws")]);
        let dreq = match act {
            Action::Discover { req, .. } => req,
            _ => panic!("expected Discover"),
        };
        let next = v.on_loaded(Loaded::Discovered(dreq, repos.clone()));
        assert_eq!(v.focus, Panel::Repos);
        assert_eq!(v.repo_sel, 0);
        let req1 = match next {
            Action::LoadRepo { req, cwd, .. } => {
                assert_eq!(cwd, PathBuf::from("/tmp/ws/alpha"));
                req
            }
            _ => panic!("expected LoadRepo for first repo"),
        };

        // Populate state for first repo.
        let _ = v.on_loaded(Loaded::Repo(
            req1,
            RepoData::Loaded {
                root: PathBuf::from("/tmp/ws/alpha"),
                worktree: vec![],
                commits: vec![commit("c2", &["c1"], true), commit("c1", &[], false)],
            },
        ));
        v.graph_sel = 1;
        v.graph_off = 1;
        v.detail = Some(CommitDetail {
            hash: "c1".into(),
            author: "dev".into(),
            date: "2026-01-01".into(),
            message: "old".into(),
            files: vec![],
        });
        v.diff_text = "old diff".into();

        // Render wide (>= 88): Repos panel is visible.
        let mut wide = Terminal::new(TestBackend::new(100, 24)).unwrap();
        wide.draw(|f| v.draw(f, f.area(), 0)).unwrap();
        assert!(v.repos_area.width >= 20);
        let buf_str: String = wide
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(buf_str.contains("Repos (2)"));
        assert!(buf_str.contains("alpha"));
        assert!(buf_str.contains("beta"));

        // Moving down in Repos resets state and loads the second repo.
        match v.on_key(KeyCode::Down) {
            Action::LoadRepo { cwd, .. } => assert_eq!(cwd, PathBuf::from("/tmp/ws/beta")),
            _ => panic!("expected LoadRepo for beta"),
        }
        assert_eq!(v.repo_sel, 1);
        assert_eq!((v.graph_sel, v.graph_off), (0, 0));
        assert!(v.detail.is_none());
        assert!(v.diff_text.is_empty());

        // Enter in Repos moves focus to Graph.
        assert!(matches!(v.on_key(KeyCode::Enter), Action::None));
        assert_eq!(v.focus, Panel::Graph);

        // Render narrow (< 88) while focused on Graph: Repos panel omitted and [2/2] shown.
        let mut narrow = Terminal::new(TestBackend::new(72, 20)).unwrap();
        narrow.draw(|f| v.draw(f, f.area(), 0)).unwrap();
        assert_eq!(v.repos_area.width, 0);
        let narrow_str: String = narrow
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(narrow_str.contains("[2/2] beta"));

        // Panel cycle includes Repos.
        assert!(matches!(v.on_key(KeyCode::Char('[')), Action::None));
        assert_eq!(v.focus, Panel::Repos);
        assert!(matches!(v.on_key(KeyCode::Char(']')), Action::None));
        assert_eq!(v.focus, Panel::Graph);

        // Refresh (`r`) preserves selected repo and focus.
        let rreq = match v.on_key(KeyCode::Char('r')) {
            Action::Discover { req, .. } => req,
            _ => panic!("expected Discover on refresh"),
        };
        let reload = v.on_loaded(Loaded::Discovered(rreq, repos));
        assert_eq!(v.focus, Panel::Graph);
        assert_eq!(v.repo_sel, 1);
        assert!(matches!(
            reload,
            Action::LoadRepo { ref cwd, .. } if cwd == &PathBuf::from("/tmp/ws/beta")
        ));

        // Mouse click on 1st row of Repos panel selects alpha and loads it.
        wide.draw(|f| v.draw(f, f.area(), 0)).unwrap();
        let (dirty, act) = v.on_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: v.repos_area.x + 1,
            row: v.repos_area.y + 1,
            modifiers: KeyModifiers::NONE,
        });
        assert!(dirty);
        assert_eq!(v.focus, Panel::Repos);
        assert_eq!(v.repo_sel, 0);
        assert!(matches!(
            act,
            Action::LoadRepo { ref cwd, .. } if cwd == &PathBuf::from("/tmp/ws/alpha")
        ));

        // Esc from Repos closes the view directly.
        assert!(matches!(v.on_key(KeyCode::Esc), Action::Close));
    }

    #[test]
    fn discover_repos_handles_symlinks_missing_and_unreadable_dirs() {
        let base = std::env::temp_dir().join(format!(
            "copilot-hive-ws-edge-{}-{}",
            std::process::id(),
            next_req()
        ));
        let ws = base.join("ws");
        let repo = ws.join("svc");
        std::fs::create_dir_all(repo.join(".git/objects")).unwrap();
        std::fs::create_dir_all(repo.join(".git/refs")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

        // Missing directory returns empty.
        assert!(discover_repos(&[base.join("does-not-exist")]).is_empty());

        // Symlink to the same repo in extra_dirs deduplicates via canonicalize.
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};

            let link = base.join("svc-link");
            symlink(&repo, &link).unwrap();

            // Unreadable sibling subfolder is skipped without breaking discovery.
            let locked = ws.join("locked");
            std::fs::create_dir_all(locked.join("hidden-repo/.git")).unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

            let repos = discover_repos(&[ws.clone(), link, base.join("missing")]);
            // Restore permissions before assertions so cleanup always succeeds.
            let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));

            assert_eq!(repos.len(), 1);
            assert_eq!(repos[0].name, "svc");
            assert_eq!(repos[0].branch.as_deref(), Some("main"));
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn multi_repo_stale_responses_errors_deleted_on_refresh_and_narrow_mouse() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::crossterm::event::KeyModifiers;

        let alpha = RepoEntry {
            name: "alpha".into(),
            path: PathBuf::from("/tmp/ws/alpha"),
            branch: Some("main".into()),
        };
        let beta = RepoEntry {
            name: "beta".into(),
            path: PathBuf::from("/tmp/ws/beta"),
            branch: Some("dev".into()),
        };

        // 1. Stale Discover response from previous tab is discarded.
        let (mut v, act1) = View::open(vec![PathBuf::from("/tmp/ws-old")]);
        let dreq1 = match act1 {
            Action::Discover { req, .. } => req,
            _ => panic!("expected Discover"),
        };
        let dreq2 = match v.switch_dirs(vec![PathBuf::from("/tmp/ws")]) {
            Action::Discover { req, .. } => req,
            _ => panic!("expected Discover"),
        };
        assert!(matches!(
            v.on_loaded(Loaded::Discovered(dreq1, vec![alpha.clone()])),
            Action::None
        ));
        assert!(v.repos.is_empty());

        let rreq1 = match v.on_loaded(Loaded::Discovered(dreq2, vec![alpha.clone(), beta.clone()]))
        {
            Action::LoadRepo { req, .. } => req,
            _ => panic!("expected LoadRepo"),
        };

        // 2. Rapid repo switch discards stale LoadRepo for alpha.
        let rreq2 = match v.on_key(KeyCode::Down) {
            Action::LoadRepo { req, cwd, .. } => {
                assert_eq!(cwd, beta.path);
                req
            }
            _ => panic!("expected LoadRepo for beta"),
        };
        assert!(matches!(
            v.on_loaded(Loaded::Repo(
                rreq1,
                RepoData::Loaded {
                    root: alpha.path.clone(),
                    worktree: vec![],
                    commits: vec![commit("stale", &[], true)],
                },
            )),
            Action::None
        ));
        assert!(v.commits.is_empty());

        // 3. RepoData::NotARepo in multi-repo mode shows an error without hiding Repos.
        let _ = v.on_loaded(Loaded::Repo(rreq2, RepoData::NotARepo));
        assert!(!v.not_a_repo);
        assert!(v.error.is_some());
        assert_eq!(v.repos.len(), 2);

        // 4. Narrow terminal (< 88 cols): Repos shown when focused, mouse wheel switches repo,
        //    clicking Graph collapses Repos on next draw.
        let mut narrow = Terminal::new(TestBackend::new(72, 20)).unwrap();
        assert_eq!(v.focus, Panel::Repos);
        narrow.draw(|f| v.draw(f, f.area(), 0)).unwrap();
        assert!(v.repos_area.width >= 16);

        let wheel_up = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: v.repos_area.x + 1,
            row: v.repos_area.y + 1,
            modifiers: KeyModifiers::NONE,
        };
        let (dirty, act) = v.on_mouse(wheel_up);
        assert!(dirty);
        assert_eq!(v.repo_sel, 0);
        assert!(matches!(
            act,
            Action::LoadRepo { ref cwd, .. } if cwd == &alpha.path
        ));

        let click_graph = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: v.graph_area.x + 1,
            row: v.graph_area.y + 1,
            modifiers: KeyModifiers::NONE,
        };
        let (dirty, _) = v.on_mouse(click_graph);
        assert!(dirty);
        assert_eq!(v.focus, Panel::Graph);
        narrow.draw(|f| v.draw(f, f.area(), 0)).unwrap();
        assert_eq!(v.repos_area.width, 0);

        // Clicking left edge while Repos is hidden hits Graph, not Repos.
        let click_left = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        let _ = v.on_mouse(click_left);
        assert_eq!(v.focus, Panel::Graph);

        // 5. Refresh (`r`) when selected repo disappears: drops to single repo and moves focus.
        v.focus = Panel::Repos;
        v.repo_sel = 1; // beta
        let ref_req = match v.on_key(KeyCode::Char('r')) {
            Action::Discover { req, .. } => req,
            _ => panic!("expected Discover"),
        };
        let next = v.on_loaded(Loaded::Discovered(ref_req, vec![alpha.clone()]));
        assert_eq!(v.repo_sel, 0);
        assert_eq!(v.focus, Panel::Graph);
        assert!(matches!(
            next,
            Action::LoadRepo { ref cwd, .. } if cwd == &alpha.path
        ));

        // Refresh when all repos disappear -> not_a_repo = true.
        let ref_req2 = match v.on_key(KeyCode::Char('r')) {
            Action::Discover { req, .. } => req,
            _ => panic!("expected Discover"),
        };
        assert!(matches!(
            v.on_loaded(Loaded::Discovered(ref_req2, vec![])),
            Action::None
        ));
        assert!(v.not_a_repo);
        assert_eq!(v.focus, Panel::Graph);
    }
}
