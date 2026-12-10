//! Tiny dependency-free syntax highlighter: per-char token kinds for the code viewer.
use super::theme::*;
use ratatui::style::Style;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Plain,
    Keyword,
    Str,
    Comment,
    Number,
    Key,
}

impl Kind {
    pub(super) fn style(self) -> Option<Style> {
        Some(match self {
            Kind::Plain => return None,
            Kind::Keyword => fg(c_purple()),
            Kind::Str => fg(c_ok()),
            Kind::Comment => fg(c_dim()),
            Kind::Number => fg(c_orange()),
            Kind::Key => fg(c_accent()),
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Lang {
    kw: &'static [&'static str],
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    quotes: &'static str,
    triple: bool,
    nocase: bool,
    yaml: bool,
}

const C_LIKE: Lang = Lang {
    kw: &[],
    line: &["//"],
    block: Some(("/*", "*/")),
    quotes: "\"'",
    triple: false,
    nocase: false,
    yaml: false,
};

const JS: Lang = Lang {
    kw: &[
        "abstract",
        "as",
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "declare",
        "default",
        "delete",
        "do",
        "else",
        "enum",
        "export",
        "extends",
        "false",
        "finally",
        "for",
        "from",
        "function",
        "if",
        "implements",
        "import",
        "in",
        "instanceof",
        "interface",
        "keyof",
        "let",
        "namespace",
        "new",
        "null",
        "of",
        "private",
        "protected",
        "public",
        "readonly",
        "return",
        "static",
        "super",
        "switch",
        "this",
        "throw",
        "true",
        "try",
        "type",
        "typeof",
        "undefined",
        "var",
        "void",
        "while",
        "yield",
    ],
    quotes: "\"'`",
    ..C_LIKE
};

const JAVA: Lang = Lang {
    kw: &[
        "abstract",
        "assert",
        "boolean",
        "break",
        "byte",
        "case",
        "catch",
        "char",
        "class",
        "const",
        "continue",
        "default",
        "do",
        "double",
        "else",
        "enum",
        "extends",
        "false",
        "final",
        "finally",
        "float",
        "for",
        "if",
        "implements",
        "import",
        "instanceof",
        "int",
        "interface",
        "long",
        "new",
        "null",
        "package",
        "private",
        "protected",
        "public",
        "record",
        "return",
        "short",
        "static",
        "super",
        "switch",
        "this",
        "throw",
        "throws",
        "true",
        "try",
        "var",
        "void",
        "volatile",
        "while",
    ],
    ..C_LIKE
};

const RUST: Lang = Lang {
    kw: &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
        "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true",
        "type", "unsafe", "use", "where", "while",
    ],
    ..C_LIKE
};

const GO: Lang = Lang {
    kw: &[
        "break",
        "case",
        "chan",
        "const",
        "continue",
        "default",
        "defer",
        "else",
        "false",
        "for",
        "func",
        "go",
        "if",
        "import",
        "interface",
        "map",
        "nil",
        "package",
        "range",
        "return",
        "select",
        "struct",
        "switch",
        "true",
        "type",
        "var",
    ],
    quotes: "\"'`",
    ..C_LIKE
};

const PY: Lang = Lang {
    kw: &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import",
        "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True",
        "try", "while", "with", "yield",
    ],
    line: &["#"],
    block: None,
    triple: true,
    ..C_LIKE
};

const YAML: Lang = Lang {
    kw: &["true", "false", "null", "yes", "no"],
    line: &["#"],
    block: None,
    yaml: true,
    ..C_LIKE
};

const DOCKER: Lang = Lang {
    kw: &[
        "FROM",
        "RUN",
        "CMD",
        "LABEL",
        "EXPOSE",
        "ENV",
        "ADD",
        "COPY",
        "ENTRYPOINT",
        "VOLUME",
        "USER",
        "WORKDIR",
        "ARG",
        "ONBUILD",
        "STOPSIGNAL",
        "HEALTHCHECK",
        "SHELL",
        "AS",
    ],
    line: &["#"],
    block: None,
    ..C_LIKE
};

const SQL: Lang = Lang {
    kw: &[
        "add",
        "all",
        "alter",
        "and",
        "as",
        "asc",
        "between",
        "by",
        "case",
        "constraint",
        "create",
        "cross",
        "database",
        "default",
        "delete",
        "desc",
        "distinct",
        "drop",
        "else",
        "end",
        "exists",
        "foreign",
        "from",
        "full",
        "group",
        "having",
        "in",
        "index",
        "inner",
        "insert",
        "into",
        "is",
        "join",
        "key",
        "left",
        "like",
        "limit",
        "not",
        "null",
        "offset",
        "on",
        "or",
        "order",
        "outer",
        "primary",
        "references",
        "right",
        "select",
        "set",
        "table",
        "then",
        "union",
        "unique",
        "update",
        "values",
        "view",
        "when",
        "where",
        "with",
    ],
    line: &["--"],
    nocase: true,
    ..C_LIKE
};

const SHELL: Lang = Lang {
    kw: &[
        "case", "do", "done", "elif", "else", "esac", "fi", "for", "function", "if", "in", "then",
        "while",
    ],
    line: &["#"],
    block: None,
    ..C_LIKE
};

pub(super) fn lang_for(path: &Path) -> Option<Lang> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    if name.starts_with("dockerfile") || name.ends_with(".dockerfile") {
        return Some(DOCKER);
    }
    Some(match name.rsplit_once('.')?.1 {
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => JS,
        "py" => PY,
        "yaml" | "yml" => YAML,
        "java" | "kt" | "cs" | "scala" | "dart" | "swift" | "php" => JAVA,
        "sql" => SQL,
        "rs" => RUST,
        "go" => GO,
        "sh" | "bash" | "zsh" => SHELL,
        "c" | "h" | "cpp" | "hpp" | "zig" => C_LIKE,
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Normal,
    Block,
    Triple(char),
}

fn starts(c: &[char], i: usize, pat: &str) -> bool {
    pat.chars()
        .enumerate()
        .all(|(k, p)| c.get(i + k) == Some(&p))
}

fn ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Token kind for every char of every line; block comments and triple-quoted strings carry over lines.
pub(super) fn classify(lines: &[String], lang: Lang) -> Vec<Vec<Kind>> {
    let mut state = State::Normal;
    lines
        .iter()
        .map(|l| {
            let c: Vec<char> = l.chars().collect();
            let mut k = vec![Kind::Plain; c.len()];
            let mut i = 0;
            if lang.yaml && state == State::Normal {
                i = yaml_key(&c, &mut k);
            }
            while i < c.len() {
                match state {
                    State::Block => {
                        let end = lang.block.map_or("", |b| b.1);
                        let stop = (i..c.len()).find(|&j| starts(&c, j, end));
                        let to = stop.map_or(c.len(), |j| j + end.chars().count());
                        k[i..to].fill(Kind::Comment);
                        if stop.is_some() {
                            state = State::Normal;
                        }
                        i = to;
                    }
                    State::Triple(q) => {
                        let end = String::from_iter([q; 3]);
                        let mut j = i;
                        while j < c.len() && !starts(&c, j, &end) {
                            j += if c[j] == '\\' { 2 } else { 1 };
                        }
                        let to = if j < c.len() { j + 3 } else { c.len() };
                        k[i..to].fill(Kind::Str);
                        if j < c.len() {
                            state = State::Normal;
                        }
                        i = to;
                    }
                    State::Normal => i = normal(&c, &mut k, i, lang, &mut state),
                }
            }
            k
        })
        .collect()
}

fn yaml_key(c: &[char], k: &mut [Kind]) -> usize {
    let mut s = 0;
    while s < c.len() && (c[s] == ' ' || c[s] == '-') {
        s += 1;
    }
    let mut e = s;
    while e < c.len() && (ident(c[e]) || matches!(c[e], '.' | '-' | '/')) {
        e += 1;
    }
    if e > s && c.get(e) == Some(&':') && c.get(e + 1).is_none_or(|x| *x == ' ') {
        k[s..e].fill(Kind::Key);
        return e;
    }
    0
}

fn normal(c: &[char], k: &mut [Kind], i: usize, lang: Lang, state: &mut State) -> usize {
    let ch = c[i];
    let at_word = i == 0 || !ident(c[i - 1]);
    let hash_ok = i == 0 || c[i - 1].is_whitespace();
    for p in lang.line {
        if starts(c, i, p) && (*p != "#" || hash_ok) {
            k[i..].fill(Kind::Comment);
            return c.len();
        }
    }
    if let Some((open, _)) = lang.block
        && starts(c, i, open)
    {
        *state = State::Block;
        k[i..i + open.len()].fill(Kind::Comment);
        return i + open.len();
    }
    if lang.quotes.contains(ch) {
        if lang.triple && starts(c, i, &String::from_iter([ch; 3])) {
            *state = State::Triple(ch);
            k[i..i + 3].fill(Kind::Str);
            return i + 3;
        }
        let mut j = i + 1;
        while j < c.len() && c[j] != ch {
            j += if c[j] == '\\' { 2 } else { 1 };
        }
        let end = (j + 1).min(c.len());
        k[i..end].fill(Kind::Str);
        return end;
    }
    if ch.is_ascii_digit() && at_word {
        let mut j = i;
        while j < c.len() && (c[j].is_alphanumeric() || matches!(c[j], '.' | '_')) {
            j += 1;
        }
        k[i..j].fill(Kind::Number);
        return j;
    }
    if ident(ch) {
        let mut j = i;
        while j < c.len() && ident(c[j]) {
            j += 1;
        }
        let w: String = c[i..j].iter().collect();
        let hit = if lang.nocase {
            lang.kw.contains(&w.to_ascii_lowercase().as_str())
        } else {
            lang.kw.contains(&w.as_str())
        };
        if hit {
            k[i..j].fill(Kind::Keyword);
        }
        return j;
    }
    i + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str, lang: Lang) -> Vec<Vec<Kind>> {
        let lines: Vec<String> = src.lines().map(String::from).collect();
        classify(&lines, lang)
    }

    #[test]
    fn picks_language_from_name() {
        assert!(lang_for(Path::new("a/Dockerfile")).is_some());
        assert!(lang_for(Path::new("x.yml")).is_some());
        assert!(lang_for(Path::new("x.txt")).is_none());
    }

    #[test]
    fn highlights_keywords_strings_comments() {
        let k = kinds("const a = \"x\"; // hi", JS);
        assert_eq!(k[0][0], Kind::Keyword);
        assert_eq!(k[0][6], Kind::Plain);
        assert_eq!(k[0][10], Kind::Str);
        assert_eq!(k[0][15], Kind::Comment);
    }

    #[test]
    fn block_comment_spans_lines() {
        let k = kinds("/* a\nb */ int", JAVA);
        assert_eq!(k[0][0], Kind::Comment);
        assert_eq!(k[1][0], Kind::Comment);
        assert_eq!(k[1][6], Kind::Keyword);
    }

    #[test]
    fn python_triple_quotes_span_lines() {
        let k = kinds("x = \"\"\"a\nif b\n\"\"\"\nif", PY);
        assert_eq!(k[1][0], Kind::Str);
        assert_eq!(k[2][2], Kind::Str);
        assert_eq!(k[3][0], Kind::Keyword);
    }

    #[test]
    fn yaml_keys_and_sql_case() {
        assert_eq!(kinds("- name: true", YAML)[0][2], Kind::Key);
        assert_eq!(kinds("SeLeCt 1", SQL)[0][0], Kind::Keyword);
        assert_eq!(kinds("url: http://x # c", YAML)[0][5], Kind::Plain);
    }
}
