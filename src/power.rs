//! v0.2 power features: aggressive compression, code/log/JSON compaction,
//! diff-only context, prompt-cache structure, model budgets, config,
//! benchmarks, and a smarter chat summarizer. Pure std, local only.

use crate::{compress, estimate_tokens};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Safe,
    Aggressive,
}
impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s.to_ascii_lowercase().as_str() {
            "safe" => Some(Mode::Safe),
            "aggressive" | "aggro" | "max" => Some(Mode::Aggressive),
            _ => None,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Mode::Safe => "safe",
            Mode::Aggressive => "aggressive",
        }
    }
}

const AGGRESSIVE_PHRASES: &[(&str, &str)] = &[
    ("please ", ""),
    ("Please ", ""),
    ("thank you", ""),
    ("thanks in advance", ""),
    ("I want you to", ""),
    ("I need you to", ""),
    ("make sure to", ""),
    ("be sure to", ""),
    ("it should be noted that", ""),
    ("as mentioned earlier", ""),
    ("as mentioned above", ""),
    ("for example", "e.g."),
    ("For example", "E.g."),
    ("that is to say", "i.e."),
    ("in other words", "i.e."),
    ("approximately", "~"),
    ("around about", "~"),
    ("a number of", "several"),
    ("the majority of", "most"),
    ("in the near future", "soon"),
    ("at the present time", "now"),
    ("has the ability to", "can"),
    ("is in a position to", "can"),
    ("in the absence of", "without"),
    ("with the exception of", "except"),
    ("on a daily basis", "daily"),
    ("on a regular basis", "regularly"),
    ("in a timely manner", "promptly"),
    ("give consideration to", "consider"),
    ("come to a conclusion", "conclude"),
    ("in the process of", "while"),
    ("owing to the fact that", "because"),
    ("in light of the fact that", "since"),
    ("regardless of the fact that", "although"),
    ("first and foremost", "first"),
    ("each and every", "every"),
    ("any and all", "all"),
    ("one and the same", "same"),
    ("full and complete", "complete"),
    ("various different", "various"),
    ("past history", "history"),
    ("future plans", "plans"),
    ("end result", "result"),
    ("final outcome", "outcome"),
    ("joint collaboration", "collaboration"),
    ("repeat again", "repeat"),
    ("return back", "return"),
    ("advance planning", "planning"),
    ("free gift", "gift"),
    ("true fact", "fact"),
    ("whether or not", "whether"),
    ("in order for", "for"),
    ("so as to", "to"),
    ("in spite of", "despite"),
    ("by means of", "by"),
    ("in accordance with", "per"),
    ("with reference to", "re"),
    ("in relation to", "re"),
];

const FILLER_WORDS: &[&str] = &[
    "basically",
    "actually",
    "literally",
    "simply",
    "just",
    "really",
    "very",
    "quite",
    "essentially",
    "generally",
    "typically",
    "obviously",
    "clearly",
    "definitely",
    "certainly",
    "probably",
    "perhaps",
    "maybe",
    "somewhat",
    "rather",
    "pretty",
    "fairly",
];

fn strip_filler(line: &str) -> String {
    line.split_whitespace()
        .filter(|w| {
            let bare = w
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_ascii_lowercase();
            !FILLER_WORDS.contains(&bare.as_str())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn aggressive_prose(text: &str) -> String {
    let mut out = Vec::new();
    for line in compress(text).lines() {
        let mut l = line.to_string();
        for (from, to) in AGGRESSIVE_PHRASES {
            if l.contains(from) {
                l = l.replace(from, to);
            }
        }
        // Don't strip filler from headings (they are structure) or short lines.
        if !l.starts_with('#') && l.split_whitespace().count() > 4 {
            l = strip_filler(&l);
        }
        let l = l.split_whitespace().collect::<Vec<_>>().join(" ");
        // Drop pure-politeness / empty lines.
        let bare = l
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_ascii_lowercase();
        if bare.is_empty() && !line.trim().is_empty() {
            continue;
        }
        if matches!(
            bare.as_str(),
            "thanks" | "thankyou" | "please" | "hi" | "hello" | "hey"
        ) {
            continue;
        }
        out.push(l);
    }
    let mut s = out.join("\n");
    if !s.is_empty() {
        s.push('\n');
    }
    s
}

/// Compress with a mode. Safe = v0.1 behaviour (code untouched).
/// Aggressive = safe + filler/verbose stripping + code-aware minification
/// of fenced blocks (comments/blank lines removed, strings preserved).
pub fn compress_with_mode(text: &str, mode: Mode) -> String {
    if mode == Mode::Safe {
        return compress(text);
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::new();
    let mut prose = String::new();
    let mut code = String::new();
    let mut in_code = false;
    let mut lang = String::new();
    let flush_prose = |prose: &mut String, out: &mut String| {
        if !prose.trim().is_empty() {
            out.push_str(&aggressive_prose(prose));
        }
        prose.clear();
    };
    for line in normalized.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            if in_code {
                out.push_str(&format!("```{}\n{}```\n", lang, minify_code(&code, &lang)));
                code.clear();
                lang.clear();
                in_code = false;
            } else {
                flush_prose(&mut prose, &mut out);
                lang = t.trim_start_matches('`').trim().to_string();
                in_code = true;
            }
            continue;
        }
        if in_code {
            code.push_str(line);
            code.push('\n');
        } else {
            prose.push_str(line);
            prose.push('\n');
        }
    }
    if in_code {
        out.push_str(&format!("```{}\n{}```\n", lang, minify_code(&code, &lang)));
    }
    flush_prose(&mut prose, &mut out);
    out
}

/// True when a `/` after `prev` (output so far on this line) can start
/// a JS/TS regex literal rather than division: after an operator,
/// opener or keyword, but not after an identifier, number, string or
/// closing bracket. Languages without regex literals never write a
/// bare `/` in a regex position, so this is safe for them too.
fn regex_can_start(prev: &str) -> bool {
    let prev = prev.trim_end();
    let Some(last) = prev.chars().last() else {
        return true;
    };
    if last.is_ascii_alphanumeric() || last == '_' || last == '$' {
        let word: String = prev
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return matches!(
            word.as_str(),
            "return"
                | "typeof"
                | "case"
                | "delete"
                | "void"
                | "in"
                | "instanceof"
                | "new"
                | "yield"
                | "await"
                | "else"
                | "do"
        );
    }
    !matches!(last, ')' | ']' | '}' | '"' | '\'' | '`')
}

/// End index (exclusive, including flags) of the regex literal
/// starting at `start` in `chars`, or the line end if unterminated.
fn regex_end(chars: &[char], start: usize) -> usize {
    let mut i = start + 1;
    let mut in_class = false;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '[' => {
                in_class = true;
                // A `]` right after `[` or `[^` is a literal member.
                if chars.get(i + 1) == Some(&'^') {
                    i += 1;
                }
                if chars.get(i + 1) == Some(&']') {
                    i += 1;
                }
            }
            ']' => in_class = false,
            '/' if !in_class => {
                i += 1;
                while i < chars.len() && chars[i].is_ascii_alphabetic() {
                    i += 1;
                }
                return i;
            }
            _ => {}
        }
        i += 1;
    }
    chars.len()
}

/// One frame of an open JS/TS template literal: literal text, a
/// `${...}` hole (brace depth), or a `/* ... */` comment inside a
/// hole. The stack persists across lines, so a hole spanning lines
/// (or containing a nested template) is still scanned as code.
#[derive(Clone, Copy)]
enum JsTemplateFrame {
    Text,
    Hole(usize),
    BlockComment,
}

/// Scan JS/TS template-literal content in `chars` from `start`
/// with `stack` holding the open frames (top last). Returns the
/// index just past the closing backtick of the outermost template,
/// or the line end if it is still open (stack then carries the
/// state to the next line). `${...}` holes are code: nested
/// templates/strings/regexes/comments inside one must not close
/// the outer template, or a `//` inside the hole truncates the
/// line. A `//` comment inside a hole runs to the line end.
fn js_template_scan(chars: &[char], start: usize, stack: &mut Vec<JsTemplateFrame>) -> usize {
    let mut i = start;
    while i < chars.len() {
        match *stack.last().unwrap() {
            JsTemplateFrame::Text => match chars[i] {
                '\\' => i += 2,
                '`' => {
                    stack.pop();
                    i += 1;
                    if stack.is_empty() {
                        return i;
                    }
                }
                '$' if chars.get(i + 1) == Some(&'{') => {
                    stack.push(JsTemplateFrame::Hole(1));
                    i += 2;
                }
                _ => i += 1,
            },
            JsTemplateFrame::BlockComment => {
                if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    stack.pop();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            JsTemplateFrame::Hole(depth) => match chars[i] {
                '"' | '\'' => {
                    let q = chars[i];
                    i += 1;
                    while i < chars.len() && chars[i] != q {
                        if chars[i] == '\\' {
                            i += 1;
                        }
                        i += 1;
                    }
                    i = (i + 1).min(chars.len());
                }
                '`' => {
                    stack.push(JsTemplateFrame::Text);
                    i += 1;
                }
                '{' => {
                    *stack.last_mut().unwrap() = JsTemplateFrame::Hole(depth + 1);
                    i += 1;
                }
                '}' => {
                    if depth == 1 {
                        stack.pop();
                    } else {
                        *stack.last_mut().unwrap() = JsTemplateFrame::Hole(depth - 1);
                    }
                    i += 1;
                }
                '/' if chars.get(i + 1) == Some(&'/') => return chars.len(),
                '/' if chars.get(i + 1) == Some(&'*') => {
                    stack.push(JsTemplateFrame::BlockComment);
                    i += 2;
                }
                '/' if regex_can_start(&chars[..i].iter().collect::<String>()) => {
                    i = regex_end(chars, i);
                }
                _ => i += 1,
            },
        }
    }
    chars.len()
}

/// End (exclusive) of a JS/TS template literal whose body starts
/// at `start` (just past the opening backtick), or None if it
/// does not close on this line.
fn js_template_end(chars: &[char], start: usize) -> Option<usize> {
    let mut stack = vec![JsTemplateFrame::Text];
    let end = js_template_scan(chars, start, &mut stack);
    stack.is_empty().then_some(end)
}

/// If a Python string prefix (`f`, `rf`, `rb`, `u`, …) starts at
/// `i`, return (is_fstring, is_raw, quote index). A prefix glued
/// to an identifier (`xf"…"`) is not a string opener.
fn python_string_prefix(chars: &[char], i: usize) -> Option<(bool, bool, usize)> {
    if i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_') {
        return None;
    }
    let (mut is_f, mut is_raw, mut j) = (false, false, i);
    while j < chars.len() && j - i < 3 {
        match chars[j] {
            'f' | 'F' => is_f = true,
            'r' | 'R' => is_raw = true,
            'b' | 'B' | 'u' | 'U' => {}
            _ => break,
        }
        j += 1;
    }
    (j > i && matches!(chars.get(j), Some('"' | '\''))).then_some((is_f, is_raw, j))
}

/// Scan a Python string whose opening quote is at `start`, return
/// the index just past its close (or `chars.len()` if it does not
/// close on this line). F-string `{...}` holes are scanned as code
/// (Python 3.12 allows the outer quote inside a hole:
/// `f"{d["a # b"]}"`), with nested strings/f-strings, `{{`/`}}`
/// literals and a format-spec tail after a top-level `:` where
/// quotes are literal. `depth` caps nesting so pathological input
/// keeps the rest of the line instead of overflowing the stack.
fn python_string_end(
    chars: &[char],
    start: usize,
    is_f: bool,
    is_raw: bool,
    depth: usize,
) -> usize {
    let q = chars[start];
    let triple = chars.get(start + 1) == Some(&q) && chars.get(start + 2) == Some(&q);
    let mut i = start + if triple { 3 } else { 1 };
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && (!is_raw || chars.get(i + 1) == Some(&q)) {
            i += 2;
            continue;
        }
        if triple {
            if c == q && chars.get(i + 1) == Some(&q) && chars.get(i + 2) == Some(&q) {
                return i + 3;
            }
        } else if c == q {
            return i + 1;
        }
        if is_f && (c == '{' || c == '}') {
            if chars.get(i + 1) == Some(&c) {
                i += 2;
                continue;
            }
            if c == '}' {
                i += 1;
                continue;
            }
            // Replacement field: scan as code to its matching `}`.
            if depth >= 64 {
                return chars.len();
            }
            let (mut braces, mut brackets, mut in_spec) = (1usize, 0usize, false);
            i += 1;
            while i < chars.len() && braces > 0 {
                let h = chars[i];
                if in_spec {
                    // Format spec: quotes are literal, only a
                    // nested `{...}` field or the closing `}`
                    // is syntax.
                    match h {
                        '{' => {
                            braces += 1;
                            in_spec = false;
                        }
                        '}' => braces -= 1,
                        _ => {}
                    }
                    i += 1;
                    continue;
                }
                if let Some((nf, nr, nq)) = python_string_prefix(chars, i) {
                    i = python_string_end(chars, nq, nf, nr, depth + 1);
                    continue;
                }
                match h {
                    '"' | '\'' => {
                        i = python_string_end(chars, i, false, false, depth + 1);
                        continue;
                    }
                    '{' => braces += 1,
                    '}' => braces -= 1,
                    '(' | '[' => brackets += 1,
                    ')' | ']' => brackets = brackets.saturating_sub(1),
                    ':' if braces == 1
                        && brackets == 0
                        && chars.get(i + 1) != Some(&'=')
                        && chars.get(i + 1) != Some(&':') =>
                    {
                        in_spec = true;
                    }
                    _ => {}
                }
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    chars.len()
}

/// Strip Julia comments from one line: `#` line comments and
/// nested `#= ... =#` block comments (`depth` carries across
/// lines), keeping `#=`/`=#` inside strings and `"""..."""`
/// bodies (`triple` state). A removed block leaves a space so
/// tokens either side are not glued together.
fn strip_julia_comments(
    line: &str,
    depth: &mut usize,
    triple: &mut Option<(char, bool)>,
) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut quote: Option<char> = None;
    let mut skip_ws = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if skip_ws && c.is_whitespace() {
            i += 1;
            continue;
        }
        skip_ws = false;
        if *depth > 0 {
            if c == '#' && chars.get(i + 1) == Some(&'=') {
                *depth += 1;
                i += 2;
            } else if c == '=' && chars.get(i + 1) == Some(&'#') {
                *depth -= 1;
                i += 2;
                if *depth == 0 {
                    if out.trim().is_empty() {
                        out.clear();
                        skip_ws = true;
                    } else {
                        out.push(' ');
                    }
                }
            } else {
                i += 1;
            }
            continue;
        }
        if triple.is_some() {
            if c == '\\' {
                out.push(c);
                if let Some(n) = chars.get(i + 1) {
                    out.push(*n);
                }
                i += 2;
                continue;
            }
            if c == '"' && chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"') {
                *triple = None;
                out.push_str("\"\"\"");
                i += 3;
                continue;
            }
            out.push(c);
            i += 1;
            continue;
        }
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.get(i + 1) {
                    out.push(*n);
                }
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '"' && chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"') {
            *triple = Some(('"', false));
            out.push_str("\"\"\"");
            i += 3;
            continue;
        }
        if c == '"' || c == '\'' {
            quote = Some(c);
            out.push(c);
            i += 1;
            continue;
        }
        if c == '#' {
            if chars.get(i + 1) == Some(&'=') {
                *depth = 1;
                i += 2;
                continue;
            }
            break;
        }
        out.push(c);
        i += 1;
    }
    out.trim_end().to_string()
}

/// End index (past the closing quote, or end of line) of a
/// PowerShell single-quoted string opening at `i`; `''` is an
/// escaped quote and backslashes are literal.
fn ps_single_end(chars: &[char], i: usize) -> usize {
    let mut j = i + 1;
    while j < chars.len() {
        if chars[j] == '\'' {
            if chars.get(j + 1) == Some(&'\'') {
                j += 2;
                continue;
            }
            return j + 1;
        }
        j += 1;
    }
    chars.len()
}

/// End index of a PowerShell double-quoted string opening at
/// `i`: backtick escapes the next char, `""` is an escaped
/// quote, and `$(...)` subexpressions are code whose nested
/// strings must not close the outer string early.
fn ps_double_end(chars: &[char], i: usize) -> usize {
    let mut j = i + 1;
    while j < chars.len() {
        match chars[j] {
            '`' => j += 2,
            '"' if chars.get(j + 1) == Some(&'"') => j += 2,
            '"' => return j + 1,
            '$' if chars.get(j + 1) == Some(&'(') => {
                let (mut depth, mut k) = (1usize, j + 2);
                while k < chars.len() && depth > 0 {
                    match chars[k] {
                        '`' => k += 2,
                        '\'' => k = ps_single_end(chars, k),
                        '"' => k = ps_double_end(chars, k),
                        '<' if chars.get(k + 1) == Some(&'#') => {
                            k += 2;
                            while k < chars.len()
                                && !(chars[k] == '#' && chars.get(k + 1) == Some(&'>'))
                            {
                                k += 1;
                            }
                            k = (k + 2).min(chars.len());
                        }
                        '(' => {
                            depth += 1;
                            k += 1;
                        }
                        ')' => {
                            depth -= 1;
                            k += 1;
                        }
                        _ => k += 1,
                    }
                }
                j = k;
            }
            _ => j += 1,
        }
    }
    chars.len()
}

/// Strip PowerShell comments from one line: `#` line comments
/// and `<# ... #>` block comments (`in_block` carries across
/// lines; blocks do not nest), keeping `#`/`<#` inside strings.
/// A here-string opener (`@"`/`@'` as the last thing on the
/// line) sets `here` to its quote; the caller keeps body lines
/// verbatim until the closing `"@`/`'@` at column 0. A removed
/// block leaves a space so tokens are not glued together.
fn strip_powershell_comments(line: &str, in_block: &mut bool, here: &mut Option<char>) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut skip_ws = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if skip_ws && c.is_whitespace() {
            i += 1;
            continue;
        }
        skip_ws = false;
        if *in_block {
            if c == '#' && chars.get(i + 1) == Some(&'>') {
                *in_block = false;
                i += 2;
                if out.trim().is_empty() {
                    out.clear();
                    skip_ws = true;
                } else {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if c == '`' {
            // Backtick escapes the next char in code too.
            out.push(c);
            if let Some(n) = chars.get(i + 1) {
                out.push(*n);
            }
            i += 2;
            continue;
        }
        if c == '@'
            && matches!(chars.get(i + 1), Some('"') | Some('\''))
            && chars[i + 2..].iter().all(|c| c.is_whitespace())
        {
            *here = chars.get(i + 1).copied();
            out.push(c);
            out.push(chars[i + 1]);
            break;
        }
        if c == '\'' {
            let end = ps_single_end(&chars, i);
            out.extend(&chars[i..end]);
            i = end;
            continue;
        }
        if c == '"' {
            let end = ps_double_end(&chars, i);
            out.extend(&chars[i..end]);
            i = end;
            continue;
        }
        if c == '<' && chars.get(i + 1) == Some(&'#') {
            *in_block = true;
            i += 2;
            continue;
        }
        if c == '#'
            && (i == 0
                || chars[i - 1].is_whitespace()
                || matches!(chars[i - 1], ';' | '{' | '}' | '(' | ')' | '|' | '&'))
        {
            break;
        }
        out.push(c);
        i += 1;
    }
    out.trim_end().to_string()
}

/// Index just past an Elixir interpolation hole; `i` is at the
/// `{` of `#{`. Nested strings/sigils/char literals are scanned
/// as code so a `}` or `#` inside them does not end the hole.
fn elixir_hole_end(chars: &[char], i: usize) -> usize {
    let (mut depth, mut j) = (0usize, i);
    while j < chars.len() {
        match chars[j] {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return j + 1;
                }
            }
            '"' | '\'' => {
                j = elixir_string_end(chars, j, chars[j]);
                continue;
            }
            '~' => {
                if let Some((end, _)) = elixir_sigil_end(chars, j) {
                    j = end;
                    continue;
                }
            }
            '?' if j + 1 < chars.len() => {
                j += 2;
                continue;
            }
            _ => {}
        }
        j += 1;
    }
    chars.len()
}

/// Index just past an Elixir string/charlist starting at `i`
/// (quote `q`), honouring `\` escapes and `#{...}` holes.
fn elixir_string_end(chars: &[char], i: usize, q: char) -> usize {
    let mut j = i + 1;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            '#' if chars.get(j + 1) == Some(&'{') => {
                j = elixir_hole_end(chars, j + 1);
            }
            c if c == q => return j + 1,
            _ => j += 1,
        }
    }
    chars.len()
}

/// If an Elixir sigil (`~s(...)`, `~S"..."`, `~r/.../i`,
/// `~HTML"""..."""`) opens at `i`, return (index just past it,
/// heredoc quote when it is a triple-quote sigil whose body
/// continues on the next lines). Lowercase sigils interpolate
/// and honour escapes; uppercase ones are raw. Paired
/// delimiters nest.
fn elixir_sigil_end(chars: &[char], i: usize) -> Option<(usize, Option<char>)> {
    if chars[i] != '~' {
        return None;
    }
    let mut j = i + 1;
    while chars.get(j).is_some_and(|c| c.is_ascii_alphabetic()) {
        j += 1;
    }
    if j == i + 1 {
        return None;
    }
    let raw = chars[i + 1].is_ascii_uppercase();
    let open = *chars.get(j)?;
    let close = match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '<' => '>',
        '/' | '|' | '"' | '\'' => open,
        _ => return None,
    };
    if (open == '"' || open == '\'')
        && chars.get(j + 1) == Some(&open)
        && chars.get(j + 2) == Some(&open)
    {
        // Heredoc sigil: body starts on the next line unless a
        // closing triple is already on this one.
        let mut k = j + 3;
        while k + 2 < chars.len() {
            if chars[k] == open && chars[k + 1] == open && chars[k + 2] == open {
                return Some((k + 3, None));
            }
            k += 1;
        }
        return Some((chars.len(), Some(open)));
    }
    let paired = open != close;
    let (mut depth, mut k) = (1usize, j + 1);
    while k < chars.len() {
        match chars[k] {
            '\\' if !raw => k += 2,
            '#' if !raw && chars.get(k + 1) == Some(&'{') => {
                k = elixir_hole_end(chars, k + 1);
            }
            c if paired && c == open => {
                depth += 1;
                k += 1;
            }
            c if c == close => {
                depth -= 1;
                k += 1;
                if depth == 0 {
                    // Trailing modifier letters (e.g. ~r/.../i).
                    while chars.get(k).is_some_and(|c| c.is_ascii_alphabetic()) {
                        k += 1;
                    }
                    return Some((k, None));
                }
            }
            _ => k += 1,
        }
    }
    Some((chars.len(), None))
}

/// Strip a trailing `#` comment from an Elixir line, keeping
/// `#` inside strings, charlists, sigils and `?#` char
/// literals. A triple-quote heredoc opener (plain or sigil)
/// sets `heredoc`; the caller keeps body lines verbatim until
/// the closing triple. Anything unterminated keeps the rest.
fn strip_elixir_comments(line: &str, heredoc: &mut Option<char>) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '~' {
            if let Some((end, open_heredoc)) = elixir_sigil_end(&chars, i) {
                if open_heredoc.is_some() {
                    *heredoc = open_heredoc;
                }
                i = end;
                continue;
            }
        }
        if (c == '"' || c == '\'') && chars.get(i + 1) == Some(&c) && chars.get(i + 2) == Some(&c) {
            // Heredoc opener, unless it also closes on this line.
            let mut k = i + 3;
            let mut closed = None;
            while k + 2 < chars.len() {
                if chars[k] == c && chars[k + 1] == c && chars[k + 2] == c {
                    closed = Some(k + 3);
                    break;
                }
                k += 1;
            }
            match closed {
                Some(end) => i = end,
                None => {
                    *heredoc = Some(c);
                    i = chars.len();
                }
            }
            continue;
        }
        if c == '"' || c == '\'' {
            i = elixir_string_end(&chars, i, c);
            continue;
        }
        if c == '?'
            && i > 0
            && i + 1 < chars.len()
            && !chars[i - 1].is_alphanumeric()
            && !matches!(chars[i - 1], '_' | '?' | '!')
        {
            // Char literal (?#, ?", ?\\): the next char is data.
            // (i == 0 cannot happen for a real char literal at
            // line start in practice, but guard anyway below.)
            i += 2;
            continue;
        }
        if c == '?' && i == 0 && i + 1 < chars.len() {
            i += 2;
            continue;
        }
        if c == '#' {
            return chars[..i].iter().collect::<String>().trim_end().to_string();
        }
        i += 1;
    }
    line.to_string()
}

/// Index just past an Erlang string/quoted atom starting at `i`
/// (quote `q`), honouring `\` escapes.
fn erlang_string_end(chars: &[char], i: usize, q: char) -> usize {
    let mut j = i + 1;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            c if c == q => return j + 1,
            _ => j += 1,
        }
    }
    chars.len()
}

/// If an Erlang sigil (`~"..."`, `~s(...)`, `~b"..."`,
/// `~s"""..."""`) opens at `i`, return (index just past it,
/// true when it is a triple-quote sigil whose body continues
/// on the next lines). Paired delimiters nest; uppercase
/// sigils are verbatim (no escapes).
fn erlang_sigil_end(chars: &[char], i: usize) -> Option<(usize, bool)> {
    if chars[i] != '~' {
        return None;
    }
    let mut j = i + 1;
    let mut raw = false;
    if chars.get(j).is_some_and(|c| c.is_ascii_alphabetic()) {
        raw = chars[j].is_ascii_uppercase();
        j += 1;
    }
    let open = *chars.get(j)?;
    let close = match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '<' => '>',
        '/' | '|' | '"' | '\'' | '`' | '#' => open,
        _ => return None,
    };
    if open == '"' && chars.get(j + 1) == Some(&'"') && chars.get(j + 2) == Some(&'"') {
        let mut k = j + 3;
        while k + 2 < chars.len() {
            if chars[k] == '"' && chars[k + 1] == '"' && chars[k + 2] == '"' {
                return Some((k + 3, false));
            }
            k += 1;
        }
        return Some((chars.len(), true));
    }
    let paired = open != close;
    let (mut depth, mut k) = (1usize, j + 1);
    while k < chars.len() {
        match chars[k] {
            '\\' if !raw => k += 2,
            c if paired && c == open => {
                depth += 1;
                k += 1;
            }
            c if c == close => {
                depth -= 1;
                k += 1;
                if depth == 0 {
                    return Some((k, false));
                }
            }
            _ => k += 1,
        }
    }
    Some((chars.len(), false))
}

/// Strip a trailing `%` comment from an Erlang line, keeping
/// `%` inside strings, quoted atoms, sigils and `$%` char
/// literals. A triple-quote opener (plain or sigil) sets
/// `triple`; the caller keeps body lines verbatim until the
/// closing triple. Anything unterminated keeps the rest.
fn strip_erlang_comments(line: &str, triple: &mut bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '~' {
            if let Some((end, open_triple)) = erlang_sigil_end(&chars, i) {
                if open_triple {
                    *triple = true;
                }
                i = end;
                continue;
            }
        }
        if c == '"' && chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"') {
            let mut k = i + 3;
            let mut closed = None;
            while k + 2 < chars.len() {
                if chars[k] == '"' && chars[k + 1] == '"' && chars[k + 2] == '"' {
                    closed = Some(k + 3);
                    break;
                }
                k += 1;
            }
            match closed {
                Some(end) => i = end,
                None => {
                    *triple = true;
                    i = chars.len();
                }
            }
            continue;
        }
        if c == '"' || c == '\'' {
            i = erlang_string_end(&chars, i, c);
            continue;
        }
        if c == '$' && i + 1 < chars.len() {
            // Char literal ($%, $", $\n): the next char (or
            // escape) is data, never a comment/string start.
            i += if chars[i + 1] == '\\' { 3 } else { 2 };
            continue;
        }
        if c == '%' {
            return chars[..i].iter().collect::<String>().trim_end().to_string();
        }
        i += 1;
    }
    line.to_string()
}

/// End index (just past the closing quote) of a Nim string body
/// starting at `i` (the opening `"`). Raw/generalized strings
/// escape a quote by doubling it (`""`); plain strings use
/// backslash escapes.
fn nim_string_end(chars: &[char], i: usize, raw: bool) -> usize {
    let mut j = i + 1;
    while j < chars.len() {
        match chars[j] {
            '\\' if !raw => j += 2,
            '"' if raw && chars.get(j + 1) == Some(&'"') => j += 2,
            '"' => return j + 1,
            _ => j += 1,
        }
    }
    chars.len()
}

/// Strip Nim comments from a line: `#` line comments and nested
/// `#[ ... ]#` / `##[ ... ]##` block comments (state in
/// `block` = (depth, doc)). `#` inside strings (plain, raw
/// `r"..."`, generalized `fmt"..."`), char literals (`'#'`)
/// and backtick identifiers is content. A `"""` opener sets
/// `triple`; the caller keeps body lines verbatim until the
/// closing triple. Anything unterminated keeps the rest.
fn strip_nim_comments(line: &str, block: &mut (usize, bool), triple: &mut bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if block.0 > 0 {
            if chars[i] == '#' && chars.get(i + 1) == Some(&'[') {
                block.0 += 1;
                i += 2;
            } else if chars[i] == ']' && chars.get(i + 1) == Some(&'#') {
                block.0 -= 1;
                i += 2;
                if block.0 == 0 && block.1 && chars.get(i) == Some(&'#') {
                    i += 1;
                }
                if block.0 == 0 {
                    block.1 = false;
                    // Do not glue tokens either side of the block.
                    let prev_ok = out
                        .last()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_');
                    let next_ok = chars
                        .get(i)
                        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_');
                    if prev_ok && next_ok {
                        out.push(' ');
                    }
                }
            } else {
                i += 1;
            }
            continue;
        }
        let c = chars[i];
        if c == '#' {
            if chars.get(i + 1) == Some(&'[') {
                *block = (1, false);
                i += 2;
                continue;
            }
            if chars.get(i + 1) == Some(&'#') && chars.get(i + 2) == Some(&'[') {
                *block = (1, true);
                i += 3;
                continue;
            }
            break;
        }
        if c == '"' && chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"') {
            let mut k = i + 3;
            let mut closed = None;
            while k + 2 < chars.len() {
                if chars[k] == '"' && chars[k + 1] == '"' && chars[k + 2] == '"' {
                    closed = Some(k + 3);
                    break;
                }
                k += 1;
            }
            match closed {
                Some(end) => {
                    out.extend(&chars[i..end]);
                    i = end;
                }
                None => {
                    *triple = true;
                    out.extend(&chars[i..]);
                    i = chars.len();
                }
            }
            continue;
        }
        if c == '"' {
            let end = nim_string_end(&chars, i, false);
            out.extend(&chars[i..end]);
            i = end;
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            // Identifier; one glued to a quote is a generalized
            // string literal (`r"..."`, `fmt"..."`, `re"""..."""`).
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            out.extend(&chars[start..i]);
            if chars.get(i) == Some(&'"') {
                let raw = chars[start..i].iter().collect::<String>() == "r"
                    || chars[start..i].iter().collect::<String>() == "R";
                if chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"') {
                    let mut k = i + 3;
                    let mut closed = None;
                    while k + 2 < chars.len() {
                        if chars[k] == '"' && chars[k + 1] == '"' && chars[k + 2] == '"' {
                            closed = Some(k + 3);
                            break;
                        }
                        k += 1;
                    }
                    match closed {
                        Some(end) => {
                            out.extend(&chars[i..end]);
                            i = end;
                        }
                        None => {
                            *triple = true;
                            out.extend(&chars[i..]);
                            i = chars.len();
                        }
                    }
                } else {
                    let end = nim_string_end(&chars, i, raw);
                    out.extend(&chars[i..end]);
                    i = end;
                }
            }
            continue;
        }
        if c == '\'' || c == '`' {
            // Char literal ('#', '\'') or backtick identifier.
            let mut j = i + 1;
            while j < chars.len() {
                match chars[j] {
                    '\\' if c == '\'' => j += 2,
                    x if x == c => {
                        j += 1;
                        break;
                    }
                    _ => j += 1,
                }
            }
            out.extend(&chars[i..j.min(chars.len())]);
            i = j;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Cross-line state for D: nested `/+ ... +/` depth, a plain
/// `/* ... */` block, `q{ ... }` token-string brace depth, an
/// unterminated backtick (WYSIWYG) string, and a `q"EOS` heredoc
/// delimiter awaiting its closing line.
#[derive(Default)]
struct DState {
    plus: usize,
    star: bool,
    token: usize,
    backtick: bool,
    heredoc: Option<String>,
}

impl DState {
    fn verbatim(&self) -> bool {
        self.token > 0 || self.backtick || self.heredoc.is_some()
    }
}

/// End index (exclusive) of a D quoted run starting at `i`
/// (`chars[i] == quote`); backslash escapes only when `escapes`.
fn d_quoted_end(chars: &[char], i: usize, quote: char, escapes: bool) -> usize {
    let mut j = i + 1;
    while j < chars.len() {
        match chars[j] {
            '\\' if escapes => j += 2,
            c if c == quote => return j + 1,
            _ => j += 1,
        }
    }
    chars.len()
}

/// Strip D comments from a line: `//`, `/* ... */` (does not
/// nest) and nested `/+ ... +/`. Comment markers inside strings
/// (`"..."`, WYSIWYG `` `...` `` and `r"..."`, hex `x"..."`,
/// delimited `q"..."`), char literals and `q{ ... }` token
/// strings are content; token-string and backtick bodies may
/// span lines verbatim, as may a `q"EOS` heredoc. Anything
/// unterminated keeps the rest.
fn strip_d_comments(line: &str, st: &mut DState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    if let Some(delim) = st.heredoc.clone() {
        let trimmed: String = chars.iter().collect();
        if let Some(rest) = trimmed.strip_prefix(&format!("{delim}\"")) {
            st.heredoc = None;
            out.extend(delim.chars());
            out.push('"');
            let rest_chars: Vec<char> = rest.chars().collect();
            // Re-scan the remainder as code by recursing on it.
            let tail = strip_d_comments(rest, st);
            let _ = rest_chars;
            out.extend(tail.chars());
            return out.iter().collect::<String>().trim_end().to_string();
        }
        return line.to_string();
    }
    while i < chars.len() {
        if st.plus > 0 {
            if chars[i] == '/' && chars.get(i + 1) == Some(&'+') {
                st.plus += 1;
                i += 2;
            } else if chars[i] == '+' && chars.get(i + 1) == Some(&'/') {
                st.plus -= 1;
                i += 2;
                if st.plus == 0 {
                    d_no_glue(&chars, i, &mut out);
                }
            } else {
                i += 1;
            }
            continue;
        }
        if st.star {
            if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                st.star = false;
                i += 2;
                d_no_glue(&chars, i, &mut out);
            } else {
                i += 1;
            }
            continue;
        }
        if st.backtick {
            // WYSIWYG body verbatim until the closing backtick.
            match chars[i..].iter().position(|&c| c == '`') {
                Some(pos) => {
                    out.extend(&chars[i..=i + pos]);
                    i += pos + 1;
                    st.backtick = false;
                }
                None => {
                    out.extend(&chars[i..]);
                    i = chars.len();
                }
            }
            continue;
        }
        if st.token > 0 {
            // Token-string content verbatim; braces nest, but
            // braces inside nested strings/chars/comments do not
            // count. Comments are content here, kept whole.
            let c = chars[i];
            match c {
                '"' | '`' => {
                    let end = d_quoted_end(&chars, i, c, c == '"');
                    out.extend(&chars[i..end]);
                    i = end;
                }
                '\'' => {
                    let end = d_quoted_end(&chars, i, '\'', true);
                    out.extend(&chars[i..end]);
                    i = end;
                }
                '/' if chars.get(i + 1) == Some(&'/') => {
                    out.extend(&chars[i..]);
                    i = chars.len();
                }
                '/' if chars.get(i + 1) == Some(&'*') => {
                    let mut j = i + 2;
                    while j + 1 < chars.len() && !(chars[j] == '*' && chars[j + 1] == '/') {
                        j += 1;
                    }
                    let end = (j + 2).min(chars.len());
                    out.extend(&chars[i..end]);
                    i = end;
                }
                '/' if chars.get(i + 1) == Some(&'+') => {
                    let mut depth = 1usize;
                    let mut j = i + 2;
                    while j < chars.len() && depth > 0 {
                        if chars[j] == '/' && chars.get(j + 1) == Some(&'+') {
                            depth += 1;
                            j += 2;
                        } else if chars[j] == '+' && chars.get(j + 1) == Some(&'/') {
                            depth -= 1;
                            j += 2;
                        } else {
                            j += 1;
                        }
                    }
                    out.extend(&chars[i..j]);
                    i = j;
                }
                '{' => {
                    st.token += 1;
                    out.push(c);
                    i += 1;
                }
                '}' => {
                    st.token -= 1;
                    out.push(c);
                    i += 1;
                }
                _ => {
                    out.push(c);
                    i += 1;
                }
            }
            continue;
        }
        let c = chars[i];
        if c == '/' {
            match chars.get(i + 1) {
                Some('/') => break,
                Some('*') => {
                    st.star = true;
                    i += 2;
                    continue;
                }
                Some('+') => {
                    st.plus = 1;
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        if c == '"' {
            let end = d_quoted_end(&chars, i, '"', true);
            out.extend(&chars[i..end]);
            i = end;
            continue;
        }
        if c == '`' {
            let end = d_quoted_end(&chars, i, '`', false);
            out.extend(&chars[i..end]);
            if end == chars.len() && !(end > i + 1 && chars[end - 1] == '`') {
                st.backtick = true;
            }
            i = end;
            continue;
        }
        if c == '\'' {
            let end = d_quoted_end(&chars, i, '\'', true);
            out.extend(&chars[i..end]);
            i = end;
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            out.extend(&chars[start..i]);
            if ident == "q" && chars.get(i) == Some(&'{') {
                st.token = 1;
                out.push('{');
                i += 1;
                continue;
            }
            if (ident == "r" || ident == "x") && chars.get(i) == Some(&'"') {
                // WYSIWYG / hex string: no escapes.
                let end = d_quoted_end(&chars, i, '"', false);
                out.extend(&chars[i..end]);
                i = end;
                continue;
            }
            if ident == "q" && chars.get(i) == Some(&'"') {
                // Delimited string q"(...)" / q"[..]" / q"<..>" /
                // q"{..}" (brackets nest), or heredoc q"EOS with
                // the delimiter alone after the quote.
                match chars.get(i + 1) {
                    Some(&open @ ('(' | '[' | '<' | '{')) => {
                        let close = match open {
                            '(' => ')',
                            '[' => ']',
                            '<' => '>',
                            _ => '}',
                        };
                        let mut depth = 0usize;
                        let mut j = i + 1;
                        while j < chars.len() {
                            if chars[j] == open {
                                depth += 1;
                            } else if chars[j] == close {
                                depth -= 1;
                                if depth == 0 {
                                    j += 1;
                                    break;
                                }
                            }
                            j += 1;
                        }
                        // Closing quote after the bracket.
                        if chars.get(j) == Some(&'"') {
                            j += 1;
                        }
                        out.extend(&chars[i..j.min(chars.len())]);
                        i = j;
                        continue;
                    }
                    Some(&d) if d.is_ascii_alphabetic() || d == '_' => {
                        let mut j = i + 1;
                        while j < chars.len()
                            && (chars[j].is_ascii_alphanumeric() || chars[j] == '_')
                        {
                            j += 1;
                        }
                        if j == chars.len() {
                            st.heredoc = Some(chars[i + 1..j].iter().collect());
                            out.extend(&chars[i..j]);
                            i = j;
                            continue;
                        }
                        // Same-line delimited form is not valid D;
                        // fall through and keep the quote as a
                        // plain string start.
                        let end = d_quoted_end(&chars, i, '"', false);
                        out.extend(&chars[i..end]);
                        i = end;
                        continue;
                    }
                    _ => {}
                }
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Leave a space where a removed D block comment sat between two
/// identifier characters, so tokens are not glued together.
fn d_no_glue(chars: &[char], i: usize, out: &mut Vec<char>) {
    let prev_ok = out
        .last()
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_');
    let next_ok = chars
        .get(i)
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_');
    if prev_ok && next_ok {
        out.push(' ');
    }
}

/// End index (exclusive) of a Crystal `#{...}` interpolation hole
/// whose body starts at `j`; nested strings, char literals,
/// %-literals and braces are scanned as code.
fn crystal_hole_end(chars: &[char], mut j: usize) -> usize {
    let mut depth = 1usize;
    while j < chars.len() {
        match chars[j] {
            '"' => j = crystal_string_end(chars, j),
            '\'' | '`' => j = crystal_quoted_end(chars, j, chars[j]),
            '%' => match crystal_percent_end(chars, j, true) {
                Some(end) => j = end,
                None => j += 1,
            },
            '{' => {
                depth += 1;
                j += 1;
            }
            '}' => {
                depth -= 1;
                j += 1;
                if depth == 0 {
                    return j;
                }
            }
            _ => j += 1,
        }
    }
    chars.len()
}

/// End index (exclusive) of a Crystal double-quoted string
/// starting at `i`; `\` escapes and `#{...}` holes (whose nested
/// strings may reuse the quote) are honoured.
fn crystal_string_end(chars: &[char], i: usize) -> usize {
    let mut j = i + 1;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            '#' if chars.get(j + 1) == Some(&'{') => j = crystal_hole_end(chars, j + 2),
            '"' => return j + 1,
            _ => j += 1,
        }
    }
    chars.len()
}

/// End index (exclusive) of a Crystal char literal (`'#'`) or
/// backtick command starting at `i`; backslash escapes apply and
/// backticks interpolate like strings.
fn crystal_quoted_end(chars: &[char], i: usize, quote: char) -> usize {
    let mut j = i + 1;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            '#' if quote == '`' && chars.get(j + 1) == Some(&'{') => {
                j = crystal_hole_end(chars, j + 2)
            }
            c if c == quote => return j + 1,
            _ => j += 1,
        }
    }
    chars.len()
}

/// End index (exclusive) of a Crystal %-literal at `i`
/// (`%w(...)`, `%q{...}`, `%r/.../`, `%(...)`), or None when the
/// `%` is the modulo operator. Paired delimiters nest, `\`
/// escapes, and interpolating forms (`%Q`, `%r`, bare `%`) scan
/// `#{...}` holes as code. A bare-delimiter form needs an
/// operator/opening before it, so `a % (b)` stays modulo.
fn crystal_percent_end(chars: &[char], i: usize, in_hole: bool) -> Option<usize> {
    let (interp, open_at) = match chars.get(i + 1) {
        Some(c @ ('q' | 'w' | 'i')) => {
            let _ = c;
            (false, i + 2)
        }
        Some('Q' | 'r' | 'x') => (true, i + 2),
        Some(_) => (true, i + 1),
        None => return None,
    };
    let open = *chars.get(open_at)?;
    if open.is_ascii_alphanumeric() || open == ' ' || open == '=' {
        return None;
    }
    if open_at == i + 1 && !in_hole {
        // Bare form: only a literal after an operator/opening or
        // at line start, never after a value (modulo).
        let prev = chars[..i].iter().rev().find(|c| **c != ' ' && **c != '\t');
        match prev {
            None => {}
            Some(c)
                if !(c.is_ascii_alphanumeric()
                    || matches!(c, '_' | ')' | ']' | '}' | '"' | '\'')) => {}
            Some(_) => return None,
        }
    }
    let close = match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '<' => '>',
        c => c,
    };
    let mut depth = 1usize;
    let mut j = open_at + 1;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            '#' if interp && chars.get(j + 1) == Some(&'{') => j = crystal_hole_end(chars, j + 2),
            c if c == open && open != close => {
                depth += 1;
                j += 1;
            }
            c if c == close => {
                depth -= 1;
                j += 1;
                if depth == 0 {
                    // Regex modifiers trail a %r literal.
                    if chars.get(i + 1) == Some(&'r') {
                        while chars.get(j).is_some_and(|c| c.is_ascii_alphabetic()) {
                            j += 1;
                        }
                    }
                    return Some(j);
                }
            }
            _ => j += 1,
        }
    }
    Some(chars.len())
}

/// Strip a Crystal `#` comment from a line, keeping `#` inside
/// strings (with `#{...}` holes), char literals, backtick
/// commands, %-literals and regex literals. A `<<-EOS`/`<<~EOS`
/// heredoc opener (optionally quoted) queues its label in
/// `heredocs` so the caller keeps the body verbatim; `<<` shifts
/// (`arr << item`, `a <<-1`) queue nothing. Anything
/// unterminated keeps the rest of the line.
fn strip_crystal_comments(line: &str, heredocs: &mut Vec<(String, bool)>) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '#' {
            return chars[..i].iter().collect::<String>().trim_end().to_string();
        }
        if c == '"' {
            i = crystal_string_end(&chars, i);
            continue;
        }
        if c == '\'' || c == '`' {
            i = crystal_quoted_end(&chars, i, c);
            continue;
        }
        if c == '%' {
            if let Some(end) = crystal_percent_end(&chars, i, false) {
                i = end;
                continue;
            }
        }
        if c == '/' {
            // Regex literal only where a value cannot precede it
            // (after an operator/opening/keyword or at line
            // start); otherwise `/` is division.
            let prev = chars[..i].iter().rev().find(|c| **c != ' ' && **c != '\t');
            let prev_word: String = chars[..i]
                .iter()
                .rev()
                .skip_while(|c| **c == ' ' || **c == '\t')
                .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let regex_pos = match prev {
                None => true,
                Some(c) if c.is_ascii_alphanumeric() || *c == '_' => matches!(
                    prev_word.as_str(),
                    "return"
                        | "if"
                        | "unless"
                        | "while"
                        | "until"
                        | "when"
                        | "case"
                        | "and"
                        | "or"
                        | "not"
                ),
                Some(c) => !matches!(c, ')' | ']' | '}' | '"' | '\''),
            };
            if regex_pos {
                let mut j = i + 1;
                let mut in_class = false;
                while j < chars.len() {
                    match chars[j] {
                        '\\' => j += 2,
                        '#' if chars.get(j + 1) == Some(&'{') => {
                            j = crystal_hole_end(&chars, j + 2)
                        }
                        '[' => {
                            in_class = true;
                            j += 1;
                        }
                        ']' => {
                            in_class = false;
                            j += 1;
                        }
                        '/' if !in_class => {
                            j += 1;
                            while chars.get(j).is_some_and(|c| c.is_ascii_alphabetic()) {
                                j += 1;
                            }
                            break;
                        }
                        _ => j += 1,
                    }
                }
                i = j.min(chars.len());
                continue;
            }
        }
        if c == '<' && chars.get(i + 1) == Some(&'<') {
            // Heredoc opener: <<-IDENT / <<~IDENT, optionally
            // quoted. The identifier must start with a letter or
            // underscore, so `a <<-1` (shift) queues nothing.
            let mut j = i + 2;
            if matches!(chars.get(j), Some('-' | '~')) {
                j += 1;
                let quote = match chars.get(j) {
                    Some(q @ ('"' | '\'')) => {
                        j += 1;
                        Some(*q)
                    }
                    _ => None,
                };
                let start = j;
                while chars
                    .get(j)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
                {
                    j += 1;
                }
                if j > start
                    && (chars[start].is_ascii_alphabetic() || chars[start] == '_')
                    && quote.is_none_or(|q| chars.get(j) == Some(&q))
                {
                    heredocs.push((chars[start..j].iter().collect(), true));
                    i = if quote.is_some() { j + 1 } else { j };
                    continue;
                }
            }
        }
        i += 1;
    }
    line.to_string()
}

/// Strip a trailing `#` comment from a hash-language line, keeping
/// `#` inside quotes and `#` glued to a word (URL fragments, shell
/// `${var#pat}`). `triple` carries Python/Julia `"""`/`'''` state
/// across lines so docstring contents are never touched; the bool
/// marks a Python f-string triple, whose holes are code. Anything
/// ambiguous (unterminated quote) keeps the rest of the line.
fn strip_hash_comment(line: &str, triple: &mut Option<(char, bool)>, python: bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some((q, is_f)) = *triple {
            if python && is_f {
                // Resume the f-string scan from a synthetic opener
                // state: scan the rest as string body by checking
                // for holes/close directly.
                if c == '\\' {
                    i += 2;
                    continue;
                }
                if c == q && chars.get(i + 1) == Some(&q) && chars.get(i + 2) == Some(&q) {
                    *triple = None;
                    i += 3;
                    continue;
                }
                if c == '{' && chars.get(i + 1) != Some(&'{') {
                    // Hole on a continuation line: reuse the string
                    // scanner on a wrapped view is overkill; scan
                    // braces with nested strings inline.
                    let (mut braces, mut j) = (1usize, i + 1);
                    while j < chars.len() && braces > 0 {
                        if let Some((nf, nr, nq)) = python_string_prefix(&chars, j) {
                            j = python_string_end(&chars, nq, nf, nr, 1);
                            continue;
                        }
                        match chars[j] {
                            '"' | '\'' => {
                                j = python_string_end(&chars, j, false, false, 1);
                                continue;
                            }
                            '{' => braces += 1,
                            '}' => braces -= 1,
                            _ => {}
                        }
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                i += 1;
                continue;
            }
            if c == q && chars.get(i + 1) == Some(&q) && chars.get(i + 2) == Some(&q) {
                *triple = None;
                i += 3;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(q) = quote {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if python {
            if let Some((is_f, is_raw, q_at)) = python_string_prefix(&chars, i) {
                let q = chars[q_at];
                let is_triple = chars.get(q_at + 1) == Some(&q) && chars.get(q_at + 2) == Some(&q);
                let end = python_string_end(&chars, q_at, is_f, is_raw, 0);
                if is_triple && end >= chars.len() {
                    // Unterminated triple: body continues next line
                    // (unless it closed exactly at end of line,
                    // which the scan cannot distinguish; a closing
                    // triple at EOL is the common case, so check).
                    let closes_at_eol = chars.len() >= 3
                        && chars[chars.len() - 3..] == [q, q, q]
                        && chars.len() > q_at + 3;
                    if !closes_at_eol {
                        *triple = Some((q, is_f));
                    }
                }
                i = end;
                continue;
            }
        }
        if (c == '"' || c == '\'') && chars.get(i + 1) == Some(&c) && chars.get(i + 2) == Some(&c) {
            *triple = Some((c, false));
            i += 3;
            continue;
        }
        if c == '"' || c == '\'' {
            quote = Some(c);
            i += 1;
            continue;
        }
        if c == '#' && (i == 0 || chars[i - 1].is_whitespace()) {
            return chars[..i].iter().collect::<String>().trim_end().to_string();
        }
        i += 1;
    }
    line.to_string()
}

/// If a Rust raw string (`r"…"`, `r#"…"#`, `br##"…"##`, `cr#"…"#`)
/// opens at `i`, return (hash count, index just past the opening
/// quote). `prev` is the last output char: a prefix glued to an
/// identifier (`or#"…"#`) is not a raw string. Raw identifiers
/// (`r#fn`) have no quote after the hashes, so they never match.
fn rust_raw_open(chars: &[char], i: usize, prev: Option<char>) -> Option<(usize, usize)> {
    if prev.is_some_and(|p| p.is_alphanumeric() || p == '_') {
        return None;
    }
    let mut j = match chars[i] {
        'r' => i + 1,
        'b' | 'c' if chars.get(i + 1) == Some(&'r') => i + 2,
        _ => return None,
    };
    let hashes_start = j;
    while chars.get(j) == Some(&'#') {
        j += 1;
    }
    if chars.get(j) == Some(&'"') {
        Some((j - hashes_start, j + 1))
    } else {
        None
    }
}

/// Does a Rust raw string with `hashes` hashes close at `i`
/// (a quote followed by exactly that many `#`)?
fn rust_raw_closes(chars: &[char], i: usize, hashes: usize) -> bool {
    chars[i] == '"' && (0..hashes).all(|k| chars.get(i + 1 + k) == Some(&'#'))
}

/// If a Swift raw string (`#"…"#`, `##"…"##`, `#"""…"""#`) opens
/// at `i`, return (hash count, index just past the opening
/// quote(s), is-multiline). Inside, quotes and `//` are content
/// and backslashes are literal; only a quote (or `"""`) followed
/// by the same number of `#` closes it. `#available`, `#if` etc.
/// have no quote after the hashes, so they never match.
fn swift_raw_open(chars: &[char], i: usize) -> Option<(usize, usize, bool)> {
    if chars[i] != '#' {
        return None;
    }
    let mut j = i;
    while chars.get(j) == Some(&'#') {
        j += 1;
    }
    if chars.get(j) != Some(&'"') {
        return None;
    }
    let multiline = chars.get(j + 1) == Some(&'"') && chars.get(j + 2) == Some(&'"');
    Some((j - i, if multiline { j + 3 } else { j + 1 }, multiline))
}

/// Length of the Swift raw-string closing delimiter at `i`
/// (quote(s) plus `hashes` hashes), if one starts there.
fn swift_raw_close_len(chars: &[char], i: usize, hashes: usize, multiline: bool) -> Option<usize> {
    let quotes = if multiline { 3 } else { 1 };
    if (0..quotes).all(|k| chars.get(i + k) == Some(&'"'))
        && (0..hashes).all(|k| chars.get(i + quotes + k) == Some(&'#'))
    {
        Some(quotes + hashes)
    } else {
        None
    }
}

/// If a Swift extended-delimiter regex literal (`#/…/#`,
/// `##/…/##`) opens at `i`, return (hash count, index just past
/// the opening slash). Inside, unescaped `/` and `//` are
/// pattern, spaces are significant, and only `/` plus the same
/// number of `#` closes it; the body may span lines. `#if`,
/// `#"…"#` etc. have no slash after the hashes, so never match.
fn swift_regex_open(chars: &[char], i: usize) -> Option<(usize, usize)> {
    if chars[i] != '#' {
        return None;
    }
    let mut j = i;
    while chars.get(j) == Some(&'#') {
        j += 1;
    }
    if chars.get(j) == Some(&'/') {
        Some((j - i, j + 1))
    } else {
        None
    }
}

/// Length of the Swift extended-regex closing delimiter at `i`
/// (slash plus `hashes` hashes), if one starts there.
fn swift_regex_close_len(chars: &[char], i: usize, hashes: usize) -> Option<usize> {
    if chars[i] == '/' && (0..hashes).all(|k| chars.get(i + 1 + k) == Some(&'#')) {
        Some(1 + hashes)
    } else {
        None
    }
}

/// End index (exclusive) of a bare Swift regex literal `/…/`
/// starting at `start`, or `None` if it does not close on this
/// line (then the slash is division). Unlike JS there are no
/// flag letters to consume after the closing slash.
fn swift_bare_regex_end(chars: &[char], start: usize) -> Option<usize> {
    let mut i = start + 1;
    let mut in_class = false;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '[' => {
                in_class = true;
                if chars.get(i + 1) == Some(&'^') {
                    i += 1;
                }
                if chars.get(i + 1) == Some(&']') {
                    i += 1;
                }
            }
            ']' => in_class = false,
            '/' if !in_class => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    None
}

/// End (exclusive) of a Swift string body starting just past its
/// opening quote(s) at `start`, or None if it does not close on
/// this line. `hashes` is the raw-string hash count (0 for a plain
/// string); `multiline` selects the `"""` close. Interpolation
/// holes (`\(...)`, or `\#(...)` in a raw string) are scanned as
/// code: nested strings inside a hole must not end the string
/// early — treating the first inner quote as the close used to
/// truncate `"url \(dict["a // b"]) end"` at the `//`. In a raw
/// string a bare `\(` is literal text, not a hole.
fn swift_string_end(chars: &[char], start: usize, hashes: usize, multiline: bool) -> Option<usize> {
    let mut j = start;
    while j < chars.len() {
        if let Some(len) = swift_raw_close_len(chars, j, hashes, multiline) {
            return Some(j + len);
        }
        if chars[j] == '\\' {
            // Interpolation: `\` + `hashes` hashes + `(`.
            if (0..hashes).all(|k| chars.get(j + 1 + k) == Some(&'#'))
                && chars.get(j + 1 + hashes) == Some(&'(')
            {
                j = swift_interpolation_end(chars, j + 2 + hashes)?;
                continue;
            }
            if hashes == 0 {
                // Plain escape: the next char is content.
                j += 2;
                continue;
            }
            if (0..hashes).all(|k| chars.get(j + 1 + k) == Some(&'#'))
                && j + 1 + hashes < chars.len()
            {
                // Raw escape `\#n` etc.: content, not a close.
                j += 2 + hashes;
                continue;
            }
        }
        j += 1;
    }
    None
}

/// End (exclusive) of a Swift interpolation hole starting just
/// past its `\(` at `start`, or None if it does not close on this
/// line. Nested strings/raw strings/extended regexes and nested
/// block comments inside the hole are skipped whole, so quotes,
/// parens and `//` inside them do not affect the depth. A `//`
/// comment inside a hole comments out the rest of the line, so
/// the string cannot close here.
fn swift_interpolation_end(chars: &[char], start: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut j = start;
    while j < chars.len() {
        if let Some((hashes, content_start, multiline)) = swift_raw_open(chars, j) {
            j = swift_string_end(chars, content_start, hashes, multiline)?;
        } else if let Some((hashes, content_start)) = swift_regex_open(chars, j) {
            let mut k = content_start;
            loop {
                if k >= chars.len() {
                    return None;
                }
                if chars[k] == '\\' {
                    k += 2;
                } else if let Some(len) = swift_regex_close_len(chars, k, hashes) {
                    k += len;
                    break;
                } else {
                    k += 1;
                }
            }
            j = k;
        } else if chars[j] == '"' {
            let multiline = chars.get(j + 1) == Some(&'"') && chars.get(j + 2) == Some(&'"');
            let content_start = if multiline { j + 3 } else { j + 1 };
            j = swift_string_end(chars, content_start, 0, multiline)?;
        } else if chars[j] == '/' && chars.get(j + 1) == Some(&'*') {
            // Nested block comment: quotes/parens inside are text.
            let mut block = 1usize;
            j += 2;
            while j < chars.len() && block > 0 {
                if chars[j] == '/' && chars.get(j + 1) == Some(&'*') {
                    block += 1;
                    j += 2;
                } else if chars[j] == '*' && chars.get(j + 1) == Some(&'/') {
                    block -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            if block > 0 {
                return None;
            }
        } else if chars[j] == '/' && chars.get(j + 1) == Some(&'/') {
            return None;
        } else {
            match chars[j] {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j + 1);
                    }
                }
                _ => {}
            }
            j += 1;
        }
    }
    None
}

/// End (exclusive) of a Kotlin/Scala/Dart string body starting
/// just past its opening quote at `start`, or None if it does
/// not close on this line. `kind`: 0 Kotlin, 1 Scala, 2 Dart.
/// `${...}` interpolation holes are scanned as code: a nested
/// string inside a hole must not end the string early — treating
/// the first inner quote as the close used to truncate
/// `"url ${dict["a // b"]} end"` at the `//`. `$$` is a literal
/// dollar in Scala interpolators.
fn dollar_string_end(chars: &[char], start: usize, quote: char, kind: u8) -> Option<usize> {
    let mut j = start;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            '$' if chars.get(j + 1) == Some(&'{') => {
                j = dollar_hole_end(chars, j + 2, kind)?;
            }
            '$' if kind == 1 && chars.get(j + 1) == Some(&'$') => j += 2,
            c if c == quote => return Some(j + 1),
            _ => j += 1,
        }
    }
    None
}

/// End (exclusive) of a triple-quoted Kotlin/Scala/Dart string
/// body starting just past its opening triple at `start` (only
/// reached inside a `${...}` hole on one line), or None if it
/// does not close here. Holes inside are scanned as code too.
fn dollar_triple_end(chars: &[char], start: usize, quote: char, kind: u8) -> Option<usize> {
    let mut j = start;
    while j < chars.len() {
        // Dart (non-raw) triple bodies honour backslash escapes,
        // so `\'''` is content, not a close; Kotlin/Scala raw
        // bodies do not. `$$` is a literal dollar in Scala.
        if kind == 2 && chars[j] == '\\' {
            j += 2;
        } else if chars[j] == quote
            && chars.get(j + 1) == Some(&quote)
            && chars.get(j + 2) == Some(&quote)
        {
            return Some(j + 3);
        } else if chars[j] == '$' && chars.get(j + 1) == Some(&'{') {
            j = dollar_hole_end(chars, j + 2, kind)?;
        } else if kind == 1 && chars[j] == '$' && chars.get(j + 1) == Some(&'$') {
            j += 2;
        } else {
            j += 1;
        }
    }
    None
}

/// Does a triple-quoted body interpolate `${...}` holes? Kotlin
/// and Dart (non-raw) always do; Scala only with an interpolator
/// identifier glued to the opener (`s"""..."""`), a plain
/// `"""..."""` body is literal.
fn dollar_triple_interpolated(prev: &str, kind: u8) -> bool {
    kind != 1
        || prev
            .chars()
            .last()
            .is_some_and(|p| p.is_ascii_alphanumeric() || p == '_')
}

/// End (exclusive) of a `${...}` interpolation hole starting
/// just past its `{` at `start`, or None if it does not close
/// on this line. Nested strings (including triple-quoted and
/// Dart raw), char literals and block comments (nested in
/// Kotlin/Scala) inside the hole are skipped whole, so quotes,
/// braces and `//` inside them do not affect the depth. A `//`
/// comment inside a hole comments out the rest of the line, so
/// the string cannot close here.
fn dollar_hole_end(chars: &[char], start: usize, kind: u8) -> Option<usize> {
    let mut depth = 1usize;
    let mut j = start;
    while j < chars.len() {
        let c = chars[j];
        let triple = (c == '"' || (kind == 2 && c == '\''))
            && chars.get(j + 1) == Some(&c)
            && chars.get(j + 2) == Some(&c);
        // Dart raw string `r'...'`/`r"..."`: no escapes, no holes.
        let dart_raw = kind == 2
            && c == 'r'
            && matches!(chars.get(j + 1), Some('"' | '\''))
            && !matches!(chars.get(j.wrapping_sub(1)), Some(p) if j > 0 && (p.is_alphanumeric() || *p == '_' || *p == '$'));
        if triple {
            j = dollar_triple_end(chars, j + 3, c, kind)?;
        } else if dart_raw {
            let q = chars[j + 1];
            if chars.get(j + 2) == Some(&q) && chars.get(j + 3) == Some(&q) {
                // Raw triple: verbatim until the closing triple.
                let mut k = j + 4;
                loop {
                    if k + 2 >= chars.len() {
                        return None;
                    }
                    if chars[k] == q && chars[k + 1] == q && chars[k + 2] == q {
                        k += 3;
                        break;
                    }
                    k += 1;
                }
                j = k;
            } else {
                let mut k = j + 2;
                while k < chars.len() && chars[k] != q {
                    k += 1;
                }
                if k >= chars.len() {
                    return None;
                }
                j = k + 1;
            }
        } else if c == '"' || (kind == 2 && c == '\'') {
            j = dollar_string_end(chars, j + 1, c, kind)?;
        } else if c == '\'' {
            // Kotlin/Scala char literal: escapes honoured, a
            // quote or brace inside is content.
            let mut k = j + 1;
            loop {
                match chars.get(k) {
                    None => return None,
                    Some('\\') => k += 2,
                    Some('\'') => {
                        k += 1;
                        break;
                    }
                    Some(_) => k += 1,
                }
            }
            j = k;
        } else if c == '/' && chars.get(j + 1) == Some(&'*') {
            let mut block = 1usize;
            j += 2;
            while j < chars.len() && block > 0 {
                if kind != 2 && chars[j] == '/' && chars.get(j + 1) == Some(&'*') {
                    block += 1;
                    j += 2;
                } else if chars[j] == '*' && chars.get(j + 1) == Some(&'/') {
                    block -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            if block > 0 {
                return None;
            }
        } else if c == '/' && chars.get(j + 1) == Some(&'/') {
            return None;
        } else {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j + 1);
                    }
                }
                _ => {}
            }
            j += 1;
        }
    }
    None
}

/// One frame of an interpolation hole inside a triple-quoted
/// body that spans lines: hole code (brace depth for
/// Kotlin/Scala/Dart `${...}`, paren depth for Swift `\(...)`),
/// a nested string, or a block comment. The stack persists
/// across lines, so a nested triple-quoted string inside a
/// multi-line hole cannot close the outer body early.
#[derive(Clone, Copy)]
enum TextHoleFrame {
    Code(usize),
    Triple(char, bool),
    Single(char, bool),
    SwiftRaw(usize, bool),
    BlockComment(usize),
}

/// Scan interpolation-hole content in `chars` from `start`,
/// updating `stack`; returns the index where the outermost hole
/// closed, or `chars.len()` if it is still open at line end
/// (state carries to the next line). Everything scanned is
/// string content copied verbatim by the caller; this only
/// tracks state. `swift` selects `\(...)` holes, otherwise
/// `kind` is the dollar kind (0 Kotlin, 1 Scala, 2 Dart). A
/// `//` comment in hole code runs to the line end.
fn text_hole_scan(
    chars: &[char],
    start: usize,
    stack: &mut Vec<TextHoleFrame>,
    swift: bool,
    kind: u8,
) -> usize {
    let mut j = start;
    while j < chars.len() && !stack.is_empty() {
        let c = chars[j];
        let next = chars.get(j + 1).copied();
        match *stack.last().unwrap() {
            TextHoleFrame::BlockComment(depth) => {
                if (swift || kind != 2) && c == '/' && next == Some('*') {
                    *stack.last_mut().unwrap() = TextHoleFrame::BlockComment(depth + 1);
                    j += 2;
                } else if c == '*' && next == Some('/') {
                    if depth == 1 {
                        stack.pop();
                    } else {
                        *stack.last_mut().unwrap() = TextHoleFrame::BlockComment(depth - 1);
                    }
                    j += 2;
                } else {
                    j += 1;
                }
            }
            TextHoleFrame::Triple(q, raw) => {
                if !raw
                    && ((swift && c == '\\' && next == Some('('))
                        || (!swift && c == '$' && next == Some('{')))
                {
                    stack.push(TextHoleFrame::Code(1));
                    j += 2;
                } else if (!swift && kind == 1 && c == '$' && next == Some('$'))
                    || (!raw && (swift || kind == 2) && c == '\\')
                {
                    j += 2;
                } else if c == q && next == Some(q) && chars.get(j + 2) == Some(&q) {
                    stack.pop();
                    j += 3;
                } else {
                    j += 1;
                }
            }
            TextHoleFrame::Single(q, raw) => {
                if !raw
                    && ((swift && c == '\\' && next == Some('('))
                        || (!swift && c == '$' && next == Some('{')))
                {
                    stack.push(TextHoleFrame::Code(1));
                    j += 2;
                } else if (!swift && kind == 1 && c == '$' && next == Some('$'))
                    || (!raw && c == '\\')
                {
                    j += 2;
                } else if c == q {
                    stack.pop();
                    j += 1;
                } else {
                    j += 1;
                }
            }
            TextHoleFrame::SwiftRaw(hashes, multiline) => {
                // Raw hole is `\` + hashes + `(`; a bare `\(`
                // is literal text.
                let hole = c == '\\'
                    && (0..hashes).all(|k| chars.get(j + 1 + k) == Some(&'#'))
                    && chars.get(j + 1 + hashes) == Some(&'(');
                if hole {
                    stack.push(TextHoleFrame::Code(1));
                    j += 2 + hashes;
                } else if let Some(len) = swift_raw_close_len(chars, j, hashes, multiline) {
                    stack.pop();
                    j += len;
                } else {
                    j += 1;
                }
            }
            TextHoleFrame::Code(depth) => {
                if c == '/' && next == Some('/') {
                    return chars.len();
                } else if c == '/' && next == Some('*') {
                    stack.push(TextHoleFrame::BlockComment(1));
                    j += 2;
                } else if swift {
                    if let Some((hashes, content_start, multiline)) = swift_raw_open(chars, j) {
                        match swift_string_end(chars, content_start, hashes, multiline) {
                            Some(end) => j = end,
                            None => {
                                stack.push(TextHoleFrame::SwiftRaw(hashes, multiline));
                                j = content_start;
                            }
                        }
                    } else if c == '"' {
                        let multiline = next == Some('"') && chars.get(j + 2) == Some(&'"');
                        let content_start = if multiline { j + 3 } else { j + 1 };
                        match swift_string_end(chars, content_start, 0, multiline) {
                            Some(end) => j = end,
                            None if multiline => {
                                stack.push(TextHoleFrame::Triple('"', false));
                                j = content_start;
                            }
                            None => {
                                stack.push(TextHoleFrame::Single('"', false));
                                j = content_start;
                            }
                        }
                    } else if c == '(' {
                        *stack.last_mut().unwrap() = TextHoleFrame::Code(depth + 1);
                        j += 1;
                    } else if c == ')' {
                        if depth == 1 {
                            stack.pop();
                        } else {
                            *stack.last_mut().unwrap() = TextHoleFrame::Code(depth - 1);
                        }
                        j += 1;
                    } else {
                        j += 1;
                    }
                } else {
                    let triple = (c == '"' || (kind == 2 && c == '\''))
                        && next == Some(c)
                        && chars.get(j + 2) == Some(&c);
                    let dart_raw = kind == 2
                        && c == 'r'
                        && matches!(next, Some('"' | '\''))
                        && !matches!(chars.get(j.wrapping_sub(1)), Some(p) if j > 0 && (p.is_alphanumeric() || *p == '_' || *p == '$'));
                    if triple {
                        match dollar_triple_end(chars, j + 3, c, kind) {
                            Some(end) => j = end,
                            None => {
                                stack.push(TextHoleFrame::Triple(c, false));
                                j += 3;
                            }
                        }
                    } else if dart_raw {
                        let q = next.unwrap();
                        if chars.get(j + 2) == Some(&q) && chars.get(j + 3) == Some(&q) {
                            stack.push(TextHoleFrame::Triple(q, true));
                            j += 4;
                        } else {
                            stack.push(TextHoleFrame::Single(q, true));
                            j += 2;
                        }
                    } else if c == '"' || (kind == 2 && c == '\'') {
                        match dollar_string_end(chars, j + 1, c, kind) {
                            Some(end) => j = end,
                            None => {
                                stack.push(TextHoleFrame::Single(c, false));
                                j += 1;
                            }
                        }
                    } else if c == '\'' {
                        // Kotlin/Scala char literal, skipped whole
                        // when it closes on this line.
                        let mut k = j + 1;
                        loop {
                            match chars.get(k) {
                                None => break,
                                Some('\\') => k += 2,
                                Some('\'') => {
                                    k += 1;
                                    break;
                                }
                                Some(_) => k += 1,
                            }
                        }
                        j = if k > j + 1 && chars.get(k - 1) == Some(&'\'') {
                            k
                        } else {
                            j + 1
                        };
                    } else if c == '{' {
                        *stack.last_mut().unwrap() = TextHoleFrame::Code(depth + 1);
                        j += 1;
                    } else if c == '}' {
                        if depth == 1 {
                            stack.pop();
                        } else {
                            *stack.last_mut().unwrap() = TextHoleFrame::Code(depth - 1);
                        }
                        j += 1;
                    } else {
                        j += 1;
                    }
                }
            }
        }
    }
    j
}

/// Is the `'` at `i` a Rust lifetime/label (`'a`, `'static`,
/// `'outer:`) rather than a char literal (`'a'`, `'\n'`)? A
/// lifetime is an identifier not followed by a closing quote;
/// treating it as a quote start used to swallow the rest of the
/// line (comments after `&'a str` were kept).
fn rust_lifetime(chars: &[char], i: usize) -> bool {
    let mut j = i + 1;
    if !chars.get(j).is_some_and(|c| c.is_alphabetic() || *c == '_') {
        return false;
    }
    while chars
        .get(j)
        .is_some_and(|c| c.is_alphanumeric() || *c == '_')
    {
        j += 1;
    }
    chars.get(j) != Some(&'\'')
}

/// End index (exclusive) of a CSS `url(...)` starting at `i`, or
/// `None` if `i` does not start one. Unquoted URLs are not strings,
/// so `url(http://…)` used to be truncated at the `//` as if it
/// were a comment. Scans quote- and escape-aware with paren depth
/// (data URIs may contain parentheses); an unterminated `url(`
/// keeps the rest of the line rather than truncating it.
fn css_url_end(chars: &[char], i: usize, prev: Option<char>) -> Option<usize> {
    if prev.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-') {
        return None;
    }
    let name: String = chars.get(i..i + 4)?.iter().collect();
    if !name.eq_ignore_ascii_case("url(") {
        return None;
    }
    let mut depth = 1usize;
    let mut quote: Option<char> = None;
    let mut j = i + 4;
    while j < chars.len() {
        let c = chars[j];
        if let Some(q) = quote {
            if c == '\\' {
                j += 1;
            } else if c == q {
                quote = None;
            }
        } else {
            match c {
                '\\' => j += 1,
                '"' | '\'' => quote = Some(c),
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j + 1);
                    }
                }
                _ => {}
            }
        }
        j += 1;
    }
    Some(chars.len())
}

/// PHP heredoc/nowdoc opener at `i`: `<<<LABEL`, `<<<'LABEL'` or
/// `<<<"LABEL"` with nothing after the label on the line. Returns
/// the label whose line closes the string.
fn php_heredoc_label(bytes: &[char], i: usize) -> Option<String> {
    if bytes.get(i) != Some(&'<')
        || bytes.get(i + 1) != Some(&'<')
        || bytes.get(i + 2) != Some(&'<')
    {
        return None;
    }
    let mut j = i + 3;
    while matches!(bytes.get(j), Some(' ') | Some('\t')) {
        j += 1;
    }
    let quote = match bytes.get(j) {
        Some(q @ ('\'' | '"')) => {
            j += 1;
            Some(*q)
        }
        _ => None,
    };
    let start = j;
    match bytes.get(j) {
        Some(c) if c.is_ascii_alphabetic() || *c == '_' => j += 1,
        _ => return None,
    }
    while matches!(bytes.get(j), Some(c) if c.is_ascii_alphanumeric() || *c == '_') {
        j += 1;
    }
    if let Some(q) = quote {
        if bytes.get(j) != Some(&q) {
            return None;
        }
        j += 1;
    }
    if bytes[j..].iter().any(|c| !c.is_whitespace()) {
        return None;
    }
    Some(
        bytes[start..j - usize::from(quote.is_some())]
            .iter()
            .collect(),
    )
}

/// Shell heredoc openers on one line: `<<LABEL`, `<<-LABEL`,
/// `<<'LABEL'`, `<<"LABEL"` or `<<\LABEL` (several may queue on
/// one line; bodies follow in order). Returns (label, strip_tabs)
/// per opener. `<<<` herestrings, `<<` inside quotes/comments and
/// `<<` shifts inside `((...))` arithmetic are not heredocs.
fn shell_heredoc_labels(line: &str) -> Vec<(String, bool)> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut quote: Option<char> = None;
    let mut arith = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            if c == '\\' && q == '"' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            '\\' => i += 2,
            '\'' | '"' => {
                quote = Some(c);
                i += 1;
            }
            '#' if i == 0 || chars[i - 1].is_whitespace() => break,
            '(' if chars.get(i + 1) == Some(&'(') => {
                arith += 1;
                i += 2;
            }
            ')' if arith > 0 && chars.get(i + 1) == Some(&')') => {
                arith -= 1;
                i += 2;
            }
            '<' if arith == 0 && chars.get(i + 1) == Some(&'<') => {
                if chars.get(i + 2) == Some(&'<') {
                    i += 3; // herestring, no body follows
                    continue;
                }
                let mut j = i + 2;
                let strip_tabs = chars.get(j) == Some(&'-');
                if strip_tabs {
                    j += 1;
                }
                while matches!(chars.get(j), Some(' ') | Some('\t')) {
                    j += 1;
                }
                let label_quote = match chars.get(j) {
                    Some(q @ ('\'' | '"')) => {
                        j += 1;
                        Some(*q)
                    }
                    Some('\\') => {
                        j += 1;
                        None
                    }
                    _ => None,
                };
                let start = j;
                if matches!(chars.get(j), Some(c) if c.is_ascii_alphabetic() || *c == '_') {
                    j += 1;
                    while matches!(chars.get(j), Some(c) if c.is_ascii_alphanumeric() || *c == '_')
                    {
                        j += 1;
                    }
                    if label_quote.is_none() || chars.get(j) == label_quote.as_ref() {
                        out.push((chars[start..j].iter().collect(), strip_tabs));
                        i = j + usize::from(label_quote.is_some());
                        continue;
                    }
                }
                i += 2;
            }
            _ => i += 1,
        }
    }
    out
}

/// Ruby heredoc labels opened on a line, in order. Only the
/// unambiguous forms count: `<<~LABEL`, `<<-LABEL` and quoted
/// `<<"LABEL"`/`<<'LABEL'`/`` <<`LABEL` `` (bare labels must start
/// uppercase or `_`, so `a<<~flags` shift-of-negation and plain
/// `arr << item` start nothing). Quoted strings on the line are
/// skipped, so `"<<~SQL"` starts nothing either.
fn ruby_heredoc_labels(line: &str) -> Vec<(String, bool)> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            '\\' => i += 2,
            '\'' | '"' | '`' => {
                quote = Some(c);
                i += 1;
            }
            '<' if chars.get(i + 1) == Some(&'<') => {
                let mut j = i + 2;
                let squiggly = matches!(chars.get(j), Some('~') | Some('-'));
                if squiggly {
                    j += 1;
                }
                let label_quote = match chars.get(j) {
                    Some(q @ ('\'' | '"' | '`')) => {
                        j += 1;
                        Some(*q)
                    }
                    _ => None,
                };
                let start = j;
                let first_ok = match chars.get(j) {
                    Some(c) if label_quote.is_some() => c.is_ascii_alphabetic() || *c == '_',
                    Some(c) => c.is_ascii_uppercase() || *c == '_',
                    None => false,
                };
                if (squiggly || label_quote.is_some()) && first_ok {
                    j += 1;
                    while matches!(chars.get(j), Some(c) if c.is_ascii_alphanumeric() || *c == '_')
                    {
                        j += 1;
                    }
                    if label_quote.is_none() || chars.get(j) == label_quote.as_ref() {
                        out.push((chars[start..j].iter().collect(), squiggly));
                        i = j + usize::from(label_quote.is_some());
                        continue;
                    }
                }
                i += 2;
            }
            _ => i += 1,
        }
    }
    out
}

/// Perl heredoc labels opened on a line, in order, with whether
/// the closing label may be indented (`<<~`). Only the
/// unambiguous forms count: `<<LABEL` / `<<~LABEL` with an
/// uppercase-or-`_` bare label, and quoted `<<"LABEL"` /
/// `<<'LABEL'` / `` <<`LABEL` `` / `<<\LABEL` (also `<<~` forms),
/// so shifts (`$a << 2`, `$a<<~flags`) start nothing. Quoted
/// strings on the line are skipped, so `"<<EOF"` starts nothing.
fn perl_heredoc_labels(line: &str) -> Vec<(String, bool)> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            '\\' => i += 2,
            '\'' | '"' | '`' => {
                quote = Some(c);
                i += 1;
            }
            '<' if chars.get(i + 1) == Some(&'<') => {
                let mut j = i + 2;
                let squiggly = chars.get(j) == Some(&'~');
                if squiggly {
                    j += 1;
                }
                let label_quote = match chars.get(j) {
                    Some(q @ ('\'' | '"' | '`')) => {
                        j += 1;
                        Some(*q)
                    }
                    Some('\\') => {
                        j += 1;
                        Some('\\')
                    }
                    _ => None,
                };
                let start = j;
                let first_ok = match chars.get(j) {
                    Some(c) if label_quote.is_some() => c.is_ascii_alphabetic() || *c == '_',
                    Some(c) => c.is_ascii_uppercase() || *c == '_',
                    None => false,
                };
                if first_ok {
                    j += 1;
                    while matches!(chars.get(j), Some(c) if c.is_ascii_alphanumeric() || *c == '_')
                    {
                        j += 1;
                    }
                    let closes = match label_quote {
                        Some('\\') | None => true,
                        Some(q) => chars.get(j) == Some(&q),
                    };
                    if closes {
                        out.push((chars[start..j].iter().collect(), squiggly));
                        i = j + usize::from(matches!(label_quote, Some('\'' | '"' | '`')));
                        continue;
                    }
                }
                i += 2;
            }
            _ => i += 1,
        }
    }
    out
}

/// The POD directive word if `line` is one at column 0
/// (`=head1 Title`, `=cut`, ...), else None. POD is documentation,
/// not code: a block runs from its first directive to `=cut`.
fn perl_pod_directive(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('=')?;
    let word_len = rest
        .chars()
        .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .map(char::len_utf8)
        .sum::<usize>();
    let (word, tail) = rest.split_at(word_len);
    if !tail.is_empty() && !tail.starts_with([' ', '\t']) {
        return None;
    }
    matches!(
        word,
        "pod"
            | "head1"
            | "head2"
            | "head3"
            | "head4"
            | "over"
            | "item"
            | "back"
            | "begin"
            | "end"
            | "for"
            | "encoding"
            | "cut"
    )
    .then_some(word)
}

/// A C# string opener at `i`: verbatim `@"..."`, interpolated
/// verbatim `$@"..."`/`@$"...` (F# shares both), raw
/// `"""..."""` (3+ quotes, optional `$` prefix), or interpolated
/// `$"..."`. Returns (kind, opener length, raw quote count, `$`
/// count). Kind: 0 verbatim, 1 raw, 2 interpolated, 5 interpolated
/// verbatim, 6 interpolated raw (one or more `$`s: that many
/// braces open a hole, fewer are literal text), 7 F# interpolated
/// triple-quoted `$"""..."""` (single `$`, `{{`/`}}` literal).
fn csharp_string_open(chars: &[char], i: usize, fsharp: bool) -> Option<(u8, usize, usize, usize)> {
    // Verbatim, optionally interpolated.
    if chars[i] == '@' && chars.get(i + 1) == Some(&'"') {
        return Some((0, 2, 0, 0));
    }
    if ((chars[i] == '$' && chars.get(i + 1) == Some(&'@'))
        || (chars[i] == '@' && chars.get(i + 1) == Some(&'$')))
        && chars.get(i + 2) == Some(&'"')
    {
        return Some((5, 3, 0, 0));
    }
    // Raw: optional `$`s then 3+ quotes.
    let mut j = i;
    while chars.get(j) == Some(&'$') {
        j += 1;
    }
    let dollars = j - i;
    let quotes = chars[j..].iter().take_while(|c| **c == '"').count();
    if quotes >= 3 {
        let kind = if fsharp && dollars == 1 && quotes == 3 {
            7
        } else if dollars > 0 {
            6
        } else {
            1
        };
        return Some((kind, j - i + quotes, quotes, dollars));
    }
    // Interpolated regular string.
    if chars[i] == '$' && chars.get(i + 1) == Some(&'"') {
        return Some((2, 2, 0, 0));
    }
    None
}

/// End (exclusive) of a same-line C# string body starting just past
/// its opener at `start`, or None if it does not close on this line.
/// `kind`/`quotes` come from `csharp_string_open`; kind 3 is a plain
/// `"..."` string and kind 4 a `'...'` char literal (both appear
/// inside interpolation holes).
fn csharp_string_end(
    chars: &[char],
    start: usize,
    kind: u8,
    quotes: usize,
    fsharp: bool,
    dollars: usize,
) -> Option<usize> {
    let mut j = start;
    match kind {
        0 => {
            // Verbatim: `""` is an escaped quote, backslashes literal.
            while j < chars.len() {
                if chars[j] == '"' {
                    if chars.get(j + 1) == Some(&'"') {
                        j += 2;
                    } else {
                        return Some(j + 1);
                    }
                } else {
                    j += 1;
                }
            }
            None
        }
        1 => {
            // Raw: a run of at least `quotes` quotes closes.
            while j < chars.len() {
                if chars[j] == '"' {
                    let run = chars[j..].iter().take_while(|c| **c == '"').count();
                    if run >= quotes {
                        return Some(j + run);
                    }
                    j += run;
                } else {
                    j += 1;
                }
            }
            None
        }
        2 => csharp_interpolated_end(chars, start, false, fsharp),
        5 => csharp_interpolated_end(chars, start, true, fsharp),
        6 => csharp_raw_interpolated_end(chars, start, quotes, dollars, fsharp),
        7 => fsharp_triple_interpolated_end(chars, start),
        _ => {
            let q = if kind == 4 { '\'' } else { '"' };
            while j < chars.len() {
                match chars[j] {
                    '\\' => j += 2,
                    c if c == q => return Some(j + 1),
                    _ => j += 1,
                }
            }
            None
        }
    }
}

/// End (exclusive) of a C#/F# interpolation hole whose code starts
/// at `start` (just past the opening `{`), or None if it does not
/// close on this line. Nested strings/chars and comments inside
/// the hole are skipped whole (see `csharp_interpolated_end`).
fn csharp_hole_end(
    chars: &[char],
    start: usize,
    fsharp: bool,
    close_braces: usize,
) -> Option<usize> {
    // Interpolation hole: scan code to its closing brace run
    // (`close_braces` `}`s; 1 for `$"..."`, the `$` count for a
    // raw interpolated string). Inner `{...}` pairs nest.
    let mut depth = 0usize;
    let mut j = start;
    while j < chars.len() {
        if let Some((kind, open_len, quotes, dollars)) = csharp_string_open(chars, j, fsharp) {
            j = csharp_string_end(chars, j + open_len, kind, quotes, fsharp, dollars)?;
        } else if chars[j] == '"' {
            j = csharp_string_end(chars, j + 1, 3, 0, fsharp, 0)?;
        } else if chars[j] == '\'' {
            j = csharp_string_end(chars, j + 1, 4, 0, fsharp, 0)?;
        } else if fsharp
            && chars[j] == '('
            && chars.get(j + 1) == Some(&'*')
            && chars.get(j + 2) != Some(&')')
        {
            // Nested F# `(* ... *)` comment inside the
            // hole: skip whole so a quote/`}` inside
            // cannot desync the hole scan.
            let mut comment_depth = 1usize;
            j += 2;
            while j < chars.len() && comment_depth > 0 {
                if chars[j] == '(' && chars.get(j + 1) == Some(&'*') {
                    comment_depth += 1;
                    j += 2;
                } else if chars[j] == '*' && chars.get(j + 1) == Some(&')') {
                    comment_depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            if comment_depth > 0 {
                return None;
            }
        } else if chars[j] == '/' && chars.get(j + 1) == Some(&'*') {
            let mut k = j + 2;
            while k + 1 < chars.len() && !(chars[k] == '*' && chars[k + 1] == '/') {
                k += 1;
            }
            j = (k + 2).min(chars.len());
        } else if chars[j] == '/' && chars.get(j + 1) == Some(&'/') {
            return None;
        } else if chars[j] == '{' {
            depth += 1;
            j += 1;
        } else if chars[j] == '}' && depth > 0 {
            depth -= 1;
            j += 1;
        } else if chars[j] == '}' {
            // Closing run: consume exactly `close_braces`; any
            // extra `}`s are literal text after the hole. A
            // shorter run cannot close it (literal/invalid).
            let run = chars[j..].iter().take_while(|c| **c == '}').count();
            if run >= close_braces {
                return Some(j + close_braces);
            }
            j += run;
        } else {
            j += 1;
        }
    }
    None
}

/// End (exclusive) of a C# interpolated raw string body starting
/// just past its opener at `start`, or None if it does not close
/// on this line. Text closes on a run of at least `quotes`
/// quotes; a run of at least `dollars` `{`s opens a hole scanned
/// as code, so a raw string inside the hole cannot close the
/// outer body at its first quote run — treating it as text used
/// to truncate the line at a `//` inside the hole. Shorter
/// brace runs are literal text.
fn csharp_raw_interpolated_end(
    chars: &[char],
    start: usize,
    quotes: usize,
    dollars: usize,
    fsharp: bool,
) -> Option<usize> {
    let mut j = start;
    while j < chars.len() {
        if chars[j] == '"' {
            let run = chars[j..].iter().take_while(|c| **c == '"').count();
            if run >= quotes {
                return Some(j + run);
            }
            j += run;
        } else if chars[j] == '{' {
            let run = chars[j..].iter().take_while(|c| **c == '{').count();
            if run >= dollars {
                j = csharp_hole_end(chars, j + run, fsharp, dollars)?;
            } else {
                j += run;
            }
        } else {
            j += 1;
        }
    }
    None
}

/// End (exclusive) of an F# interpolated triple-quoted string
/// `$"""..."""` whose text starts at `start`, or None if it
/// does not close on this line. Text is verbatim (no escapes) and
/// closes at the first `"""`; `{{`/`}}` are literal braces and
/// a `{...}` hole is scanned as code, so a triple-quoted string
/// inside a hole cannot close the outer body at its first `"""`
/// — treating the body as plain text truncated the line at a
/// `//` inside the hole.
fn fsharp_triple_interpolated_end(chars: &[char], start: usize) -> Option<usize> {
    let mut j = start;
    while j < chars.len() {
        if chars[j] == '"' && chars.get(j + 1) == Some(&'"') && chars.get(j + 2) == Some(&'"') {
            return Some(j + 3);
        } else if (chars[j] == '{' && chars.get(j + 1) == Some(&'{'))
            || (chars[j] == '}' && chars.get(j + 1) == Some(&'}'))
        {
            j += 2;
        } else if chars[j] == '{' {
            j = csharp_hole_end(chars, j + 1, true, 1)?;
        } else {
            j += 1;
        }
    }
    None
}

/// End (exclusive) of a C#/F# interpolated string whose text starts
/// at `start` (just past the opener), or None if it does not close
/// on this line. Holes `{...}` are scanned as code: nested
/// strings/chars and comments inside a hole must not end the string
/// early — treating the first inner quote as the close used to
/// truncate `$"{dict["a // b"]}"` at the `//`. `{{`/`}}` are
/// literal braces. With `verbatim` (`$@"..."`/`@$"...`) the text
/// follows verbatim rules instead: `""` is an escaped quote and
/// backslashes are literal. In F# a hole may also contain nested
/// `(* ... *)` comments: a quote or `}` inside one is comment
/// text, not a string close or the end of the hole — scanning it
/// as code desynced the hole and kept the trailing `//` comment.
fn csharp_interpolated_end(
    chars: &[char],
    start: usize,
    verbatim: bool,
    fsharp: bool,
) -> Option<usize> {
    let mut j = start;
    while j < chars.len() {
        match chars[j] {
            '\\' if !verbatim => j += 2,
            '"' if verbatim && chars.get(j + 1) == Some(&'"') => j += 2,
            '"' => return Some(j + 1),
            '{' if chars.get(j + 1) == Some(&'{') => j += 2,
            '}' if chars.get(j + 1) == Some(&'}') => j += 2,
            '{' => {
                j = csharp_hole_end(chars, j + 1, fsharp, 1)?;
            }
            _ => j += 1,
        }
    }
    None
}

/// One frame of a C#/F# interpolation hole that spans lines
/// inside a verbatim/raw/triple-quoted body: hole code, a nested
/// string body, a char literal, or a comment. The stack persists
/// across lines, so a nested string closing on a later line
/// cannot close the outer body early and desync following lines.
#[derive(Clone, Copy)]
enum CsHoleFrame {
    Code {
        depth: usize,
        close_braces: usize,
        fsharp: bool,
    },
    Verbatim {
        interpolated: bool,
        fsharp: bool,
    },
    Raw {
        quotes: usize,
        dollars: usize,
        fsharp: bool,
    },
    TripleFs {
        interpolated: bool,
    },
    Regular {
        interpolated: bool,
        fsharp: bool,
    },
    Char,
    BlockComment,
    ParenComment(usize),
}

/// Scan C#/F# hole content in `chars` from `start`, updating
/// `stack`; returns where the outermost hole closed, or
/// `chars.len()` if still open at line end. Everything scanned
/// is copied verbatim by the caller; this only tracks state.
/// A `//` comment in hole code runs to the line end.
fn cs_hole_scan(chars: &[char], start: usize, stack: &mut Vec<CsHoleFrame>) -> usize {
    let mut j = start;
    while j < chars.len() && !stack.is_empty() {
        let c = chars[j];
        let next = chars.get(j + 1).copied();
        match *stack.last().unwrap() {
            CsHoleFrame::BlockComment => {
                if c == '*' && next == Some('/') {
                    stack.pop();
                    j += 2;
                } else {
                    j += 1;
                }
            }
            CsHoleFrame::ParenComment(depth) => {
                if c == '(' && next == Some('*') {
                    *stack.last_mut().unwrap() = CsHoleFrame::ParenComment(depth + 1);
                    j += 2;
                } else if c == '*' && next == Some(')') {
                    if depth == 1 {
                        stack.pop();
                    } else {
                        *stack.last_mut().unwrap() = CsHoleFrame::ParenComment(depth - 1);
                    }
                    j += 2;
                } else {
                    j += 1;
                }
            }
            CsHoleFrame::Verbatim {
                interpolated,
                fsharp,
            } => {
                if interpolated
                    && ((c == '{' && next == Some('{')) || (c == '}' && next == Some('}')))
                {
                    j += 2;
                } else if interpolated && c == '{' {
                    stack.push(CsHoleFrame::Code {
                        depth: 0,
                        close_braces: 1,
                        fsharp,
                    });
                    j += 1;
                } else if c == '"' && next == Some('"') {
                    j += 2;
                } else if c == '"' {
                    stack.pop();
                    j += 1;
                } else {
                    j += 1;
                }
            }
            CsHoleFrame::Raw {
                quotes,
                dollars,
                fsharp,
            } => {
                if dollars > 0 && c == '{' {
                    let run = chars[j..].iter().take_while(|c| **c == '{').count();
                    if run >= dollars {
                        stack.push(CsHoleFrame::Code {
                            depth: run - dollars,
                            close_braces: dollars,
                            fsharp,
                        });
                    }
                    j += run;
                } else if c == '"' {
                    let run = chars[j..].iter().take_while(|c| **c == '"').count();
                    if run >= quotes {
                        stack.pop();
                    }
                    j += run;
                } else {
                    j += 1;
                }
            }
            CsHoleFrame::TripleFs { interpolated } => {
                if interpolated
                    && ((c == '{' && next == Some('{')) || (c == '}' && next == Some('}')))
                {
                    j += 2;
                } else if interpolated && c == '{' {
                    stack.push(CsHoleFrame::Code {
                        depth: 0,
                        close_braces: 1,
                        fsharp: true,
                    });
                    j += 1;
                } else if c == '"' && next == Some('"') && chars.get(j + 2) == Some(&'"') {
                    stack.pop();
                    j += 3;
                } else {
                    j += 1;
                }
            }
            CsHoleFrame::Regular {
                interpolated,
                fsharp,
            } => {
                if c == '\\'
                    || (interpolated
                        && ((c == '{' && next == Some('{')) || (c == '}' && next == Some('}'))))
                {
                    j += 2;
                } else if interpolated && c == '{' {
                    stack.push(CsHoleFrame::Code {
                        depth: 0,
                        close_braces: 1,
                        fsharp,
                    });
                    j += 1;
                } else if c == '"' {
                    stack.pop();
                    j += 1;
                } else {
                    j += 1;
                }
            }
            CsHoleFrame::Char => {
                if c == '\\' {
                    j += 2;
                } else if c == '\'' {
                    stack.pop();
                    j += 1;
                } else {
                    j += 1;
                }
            }
            CsHoleFrame::Code {
                depth,
                close_braces,
                fsharp,
            } => {
                if c == '/' && next == Some('/') {
                    return chars.len();
                } else if c == '/' && next == Some('*') {
                    stack.push(CsHoleFrame::BlockComment);
                    j += 2;
                } else if fsharp && c == '(' && next == Some('*') && chars.get(j + 2) != Some(&')')
                {
                    stack.push(CsHoleFrame::ParenComment(1));
                    j += 2;
                } else if let Some((kind, open_len, quotes, dollars)) =
                    csharp_string_open(chars, j, fsharp)
                {
                    match csharp_string_end(chars, j + open_len, kind, quotes, fsharp, dollars) {
                        Some(end) => j = end,
                        None => {
                            stack.push(match kind {
                                0 => CsHoleFrame::Verbatim {
                                    interpolated: false,
                                    fsharp,
                                },
                                5 => CsHoleFrame::Verbatim {
                                    interpolated: true,
                                    fsharp,
                                },
                                7 => CsHoleFrame::TripleFs { interpolated: true },
                                2 => CsHoleFrame::Regular {
                                    interpolated: true,
                                    fsharp,
                                },
                                _ => CsHoleFrame::Raw {
                                    quotes,
                                    dollars,
                                    fsharp,
                                },
                            });
                            j += open_len;
                        }
                    }
                } else if c == '"' {
                    match csharp_string_end(chars, j + 1, 3, 0, fsharp, 0) {
                        Some(end) => j = end,
                        None => {
                            stack.push(CsHoleFrame::Regular {
                                interpolated: false,
                                fsharp,
                            });
                            j += 1;
                        }
                    }
                } else if c == '\'' && !(fsharp && rust_lifetime(chars, j)) {
                    match csharp_string_end(chars, j + 1, 4, 0, fsharp, 0) {
                        Some(end) => j = end,
                        None => {
                            stack.push(CsHoleFrame::Char);
                            j += 1;
                        }
                    }
                } else if c == '{' {
                    *stack.last_mut().unwrap() = CsHoleFrame::Code {
                        depth: depth + 1,
                        close_braces,
                        fsharp,
                    };
                    j += 1;
                } else if c == '}' && depth > 0 {
                    *stack.last_mut().unwrap() = CsHoleFrame::Code {
                        depth: depth - 1,
                        close_braces,
                        fsharp,
                    };
                    j += 1;
                } else if c == '}' {
                    let run = chars[j..].iter().take_while(|c| **c == '}').count();
                    if run >= close_braces {
                        stack.pop();
                        j += close_braces;
                    } else {
                        j += run;
                    }
                } else {
                    j += 1;
                }
            }
        }
    }
    j
}

/// Scan a Vim double-quoted string starting at `chars[i] == '"'`,
/// appending it to `out` and returning the index just past it.
/// Backslash escapes the next char. With `interp` (Vim9 `$"..."`),
/// `{...}` holes are code: quotes inside a hole start nested
/// strings instead of closing this one, and `{{`/`}}` are literal.
fn scan_vim_dq(chars: &[char], mut i: usize, out: &mut Vec<char>, interp: bool) -> usize {
    out.push('"');
    i += 1;
    let mut hole = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if hole > 0 {
            match c {
                '"' => {
                    i = scan_vim_dq(chars, i, out, false);
                    continue;
                }
                '\'' => {
                    i = scan_vim_sq(chars, i, out);
                    continue;
                }
                '{' => hole += 1,
                '}' => hole -= 1,
                _ => {}
            }
            out.push(c);
            i += 1;
            continue;
        }
        match c {
            '\\' if i + 1 < chars.len() => {
                out.push(c);
                out.push(chars[i + 1]);
                i += 2;
            }
            '"' => {
                out.push(c);
                return i + 1;
            }
            '{' if interp && chars.get(i + 1) == Some(&'{') => {
                out.push('{');
                out.push('{');
                i += 2;
            }
            '}' if interp && chars.get(i + 1) == Some(&'}') => {
                out.push('}');
                out.push('}');
                i += 2;
            }
            '{' if interp => {
                hole = 1;
                out.push(c);
                i += 1;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    i
}

/// Scan a Vim single-quoted string starting at `chars[i] == '\''`
/// (`''` is an escaped quote; backslashes are literal).
fn scan_vim_sq(chars: &[char], mut i: usize, out: &mut Vec<char>) -> usize {
    out.push('\'');
    i += 1;
    while i < chars.len() {
        out.push(chars[i]);
        if chars[i] == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                out.push('\'');
                i += 2;
            } else {
                return i + 1;
            }
        } else {
            i += 1;
        }
    }
    i
}

/// Strip a Vimscript line comment: legacy `"` (Vim9 `#` when
/// `vim9`), keeping markers inside `"..."`/`'...'` strings. A
/// quote only starts a string where an expression is expected
/// (after an operator, `(`, `,`, `echo`, `return`, ...); after a
/// complete value/command and whitespace it is the comment. That
/// is what separates `echo "hi"` from `set number " show them`.
/// Mapping/abbreviation/menu/`normal`/substitute lines are kept
/// verbatim: their right-hand side is literal keystrokes or a
/// pattern, and a `"` there is never a comment. `@"` is the
/// unnamed register, `'<,'>` range marks are not strings, and
/// `==#`/`=~#` comparison modifiers keep expecting an operand.
/// Returns the stripped line plus a heredoc `(marker, trim)` when
/// the line opens one (`let x =<< trim EOF`, `lua << EOF`); the
/// caller keeps the body verbatim until the marker line.
fn strip_vim_comments(line: &str, vim9: bool) -> (String, Option<(String, bool)>) {
    // Verbatim-command check: skip modifiers and any range/count
    // prefix, then look at the command word.
    let trimmed = line.trim_start().trim_start_matches(':');
    let mut rest = trimmed;
    loop {
        let word_end = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        let word = &rest[..word_end];
        if matches!(
            word,
            "silent"
                | "verbose"
                | "noautocmd"
                | "keepalt"
                | "keepjumps"
                | "keepmarks"
                | "keeppatterns"
                | "lockmarks"
                | "aboveleft"
                | "belowright"
                | "topleft"
                | "botright"
                | "vertical"
                | "tab"
                | "confirm"
                | "hide"
        ) {
            rest = rest[word_end..].trim_start_matches('!').trim_start();
        } else {
            break;
        }
    }
    // Range/count prefix: digits, %, $, ., ,, ;, +, -, marks.
    let mut cmd = rest;
    {
        let cs: Vec<char> = rest.chars().collect();
        let mut j = 0;
        while j < cs.len()
            && (cs[j].is_ascii_digit()
                || matches!(cs[j], '%' | '$' | '.' | ',' | ';' | '+' | '-' | ' ' | '\t'))
        {
            j += 1;
        }
        // '<,'> style marks inside a range.
        while j + 1 < cs.len() && (cs[j] == '\'' || cs[j] == '`') && !cs[j + 1].is_whitespace() {
            j += 2;
            while j < cs.len()
                && (cs[j].is_ascii_digit() || matches!(cs[j], ',' | ';' | '+' | '-' | ' ' | '\t'))
            {
                j += 1;
            }
        }
        if j > 0 && j < cs.len() {
            cmd = &rest[rest.char_indices().nth(j).map_or(rest.len(), |(b, _)| b)..];
        }
    }
    let cmd_word_end = cmd
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(cmd.len());
    let cmd_word = &cmd[..cmd_word_end];
    let after_cmd = cmd[cmd_word_end..].trim_start_matches('!');
    let verbatim_cmd = matches!(
        cmd_word,
        "map"
            | "noremap"
            | "nmap"
            | "nnoremap"
            | "vmap"
            | "vnoremap"
            | "xmap"
            | "xnoremap"
            | "smap"
            | "snoremap"
            | "omap"
            | "onoremap"
            | "imap"
            | "inoremap"
            | "cmap"
            | "cnoremap"
            | "lmap"
            | "lnoremap"
            | "tmap"
            | "tnoremap"
            | "normal"
            | "abbreviate"
            | "ab"
            | "noreabbrev"
            | "iabbrev"
            | "inoreabbrev"
            | "cabbrev"
            | "cnoreabbrev"
            | "menu"
            | "nmenu"
            | "vmenu"
            | "xmenu"
            | "smenu"
            | "omenu"
            | "imenu"
            | "cmenu"
            | "amenu"
            | "anoremenu"
            | "noremenu"
            | "nnoremenu"
            | "vnoremenu"
            | "inoremenu"
    ) || (matches!(
        cmd_word,
        "s" | "substitute" | "smagic" | "snomagic" | "g" | "global" | "v" | "vglobal"
    ) && after_cmd
        .chars()
        .next()
        .is_some_and(|c| !c.is_alphanumeric() && c != '_' && c != ' ' && c != '\t'))
        || (matches!(cmd_word, "syn" | "syntax")
            && matches!(
                after_cmd.split_whitespace().next(),
                Some("match" | "region")
            ));
    if verbatim_cmd {
        return (line.trim_end().to_string(), None);
    }

    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    // A continuation line (`\ ...`) resumes an expression.
    let mut expect_expr = line.trim_start().starts_with('\\');
    let mut prev_word = String::new();
    let mut heredoc: Option<(String, bool)> = None;
    let heredoc_cmd = matches!(
        cmd_word,
        "lua" | "python" | "python3" | "py" | "py3" | "ruby" | "perl" | "tcl" | "mzscheme"
    );
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            out.push(c);
            i += 1;
            continue;
        }
        let preceded_ws = i == 0 || chars[i - 1].is_whitespace();
        let prev_sig = out.iter().rev().find(|ch| !ch.is_whitespace()).copied();
        // Heredoc opener: `=<< [trim] MARKER` or `lua << MARKER`.
        if c == '<' && chars.get(i + 1) == Some(&'<') && (prev_sig == Some('=') || heredoc_cmd) {
            let mut j = i + 2;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let mut trim = false;
            let word_at = |from: usize| -> (String, usize) {
                let mut k = from;
                while k < chars.len() && (chars[k].is_alphanumeric() || chars[k] == '_') {
                    k += 1;
                }
                (chars[from..k].iter().collect(), k)
            };
            let (mut marker, mut after) = word_at(j);
            if marker == "trim" {
                trim = true;
                j = after;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                (marker, after) = word_at(j);
            }
            let tail: String = chars[after..].iter().collect();
            let tail = tail.trim();
            if !marker.is_empty()
                && marker
                    .chars()
                    .next()
                    .is_some_and(|m| m.is_alphabetic() || m == '_')
                && (tail.is_empty() || tail.starts_with('"') || (vim9 && tail.starts_with('#')))
            {
                heredoc = Some((marker, trim));
                out.extend(&chars[i..after]);
                break;
            }
        }
        match c {
            '"' => {
                if !vim9 && !expect_expr && preceded_ws {
                    break;
                }
                i = scan_vim_dq(&chars, i, &mut out, false);
                expect_expr = false;
            }
            '\'' => {
                // Range marks ('<,'>) are not strings.
                let is_mark = matches!(prev_sig, None | Some(':' | ',' | '%' | '$'))
                    && chars.get(i + 1).is_some_and(|n| !n.is_whitespace())
                    && chars.get(i + 2) != Some(&'\'');
                if expect_expr && !is_mark {
                    i = scan_vim_sq(&chars, i, &mut out);
                    expect_expr = false;
                } else {
                    out.push(c);
                    i += 1;
                    expect_expr = false;
                }
            }
            '$' if chars.get(i + 1) == Some(&'"') && expect_expr => {
                out.push('$');
                i = scan_vim_dq(&chars, i + 1, &mut out, true);
                expect_expr = false;
            }
            '@' => {
                out.push(c);
                i += 1;
                if chars.get(i) == Some(&'=') {
                    out.push('=');
                    i += 1;
                    expect_expr = true;
                } else if let Some(&reg) = chars.get(i) {
                    if !reg.is_whitespace() {
                        out.push(reg);
                        i += 1;
                    }
                    expect_expr = false;
                }
            }
            '#' => {
                if vim9 && preceded_ws && chars.get(i + 1) != Some(&'{') {
                    break;
                }
                out.push(c);
                i += 1;
                // `==#`/`=~#`/`is#`: comparison modifier, an
                // operand still follows.
                expect_expr = !preceded_ws
                    && (matches!(prev_sig, Some('=' | '!' | '<' | '>' | '~'))
                        || matches!(prev_word.as_str(), "is" | "isnot"));
            }
            _ if c.is_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_alphanumeric()
                        || chars[i] == '_'
                        || (chars[i] == '#'
                            && chars
                                .get(i + 1)
                                .is_some_and(|n| n.is_alphanumeric() || *n == '_')))
                {
                    i += 1;
                }
                prev_word = chars[start..i].iter().collect();
                out.extend(&chars[start..i]);
                expect_expr = matches!(
                    prev_word.as_str(),
                    "echo"
                        | "echom"
                        | "echomsg"
                        | "echoerr"
                        | "echon"
                        | "return"
                        | "throw"
                        | "execute"
                        | "exec"
                        | "if"
                        | "elseif"
                        | "while"
                        | "in"
                        | "is"
                        | "isnot"
                        | "import"
                );
            }
            _ if c.is_ascii_digit() => {
                while i < chars.len() && chars[i].is_ascii_digit() {
                    out.push(chars[i]);
                    i += 1;
                }
                if chars.get(i) == Some(&'.')
                    && chars.get(i + 1).is_some_and(|n| n.is_ascii_digit())
                {
                    out.push('.');
                    i += 1;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        out.push(chars[i]);
                        i += 1;
                    }
                }
                expect_expr = false;
            }
            '&' | '|' if chars.get(i + 1) == Some(&c) => {
                out.push(c);
                out.push(c);
                i += 2;
                expect_expr = true;
            }
            '\\' => {
                // Continuation marker or escaped char in a value:
                // expression expectation is unchanged.
                out.push(c);
                i += 1;
            }
            _ => {
                out.push(c);
                i += 1;
                expect_expr = matches!(
                    c,
                    '=' | '<'
                        | '>'
                        | '!'
                        | '~'
                        | '+'
                        | '-'
                        | '*'
                        | '/'
                        | '%'
                        | '^'
                        | '?'
                        | ':'
                        | '.'
                        | ','
                        | '('
                        | '['
                        | '{'
                );
            }
        }
    }
    (
        out.iter().collect::<String>().trim_end().to_string(),
        heredoc,
    )
}

/// Strip a trailing `--` comment from an Ada line, keeping `--`
/// inside string literals (`""` is an escaped quote; backslashes
/// are literal) and character literals (`'-'`, `'''`). A tick
/// after an identifier or `)` is an attribute/qualified
/// expression (`X'Length`, `T'(...)`), never a char literal, so
/// a comment after one is still stripped. Anything unterminated
/// Strip VHDL `--` line comments and `/* ... */` block comments
/// (VHDL-2008; `in_block` carries multi-line state), keeping
/// markers inside `"..."` strings (`""` is an escaped quote),
/// character literals and extended identifiers
/// (`\my -- name\`). A `'` after a name is an attribute tick
/// (`clk'event`), not a char literal, so a trailing comment
/// after it is still stripped. Removing a block must not glue
/// tokens together. Anything unterminated keeps the rest.
fn strip_vhdl_comments(line: &str, in_block: &mut bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut skip_spaces = false;
    while i < chars.len() {
        if *in_block {
            if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                *in_block = false;
                i += 2;
                if out.iter().all(|c| c.is_whitespace())
                    || out.last().is_some_and(|c| c.is_whitespace())
                {
                    skip_spaces = true;
                } else if out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if skip_spaces {
            if chars[i].is_whitespace() {
                i += 1;
                continue;
            }
            skip_spaces = false;
        }
        match chars[i] {
            '-' if chars.get(i + 1) == Some(&'-') => break,
            '/' if chars.get(i + 1) == Some(&'*') => {
                *in_block = true;
                i += 2;
            }
            '"' => {
                out.push('"');
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    if chars[i] == '"' {
                        if chars.get(i + 1) == Some(&'"') {
                            out.push('"');
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            '\\' => {
                out.push('\\');
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '\\' {
                        break;
                    }
                }
            }
            '\'' => {
                let prev_is_name = out
                    .iter()
                    .rev()
                    .find(|c| !c.is_whitespace())
                    .is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == ')' || *c == ']');
                if !prev_is_name && i + 2 < chars.len() && chars[i + 2] == '\'' {
                    out.extend(&chars[i..i + 3]);
                    i += 3;
                } else {
                    out.push('\'');
                    i += 1;
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// keeps the rest of the line.
fn strip_ada_comments(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '"' => {
                i += 1;
                while i < chars.len() {
                    if chars[i] == '"' {
                        if chars.get(i + 1) == Some(&'"') {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            '\'' => {
                let prev_is_name = chars[..i]
                    .iter()
                    .rev()
                    .find(|c| !c.is_whitespace())
                    .is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == ')' || *c == ']');
                if !prev_is_name && i + 2 < chars.len() && chars[i + 2] == '\'' {
                    i += 3;
                } else {
                    i += 1;
                }
            }
            '-' if chars.get(i + 1) == Some(&'-') => {
                return chars[..i].iter().collect::<String>().trim_end().to_string();
            }
            _ => i += 1,
        }
    }
    line.to_string()
}

/// Strip COBOL comments from one line: floating `*>` comments
/// and fixed-format comment lines (`*` or `/` in column 7,
/// after a sequence area of digits/spaces). Markers inside
/// `'...'`/`"..."` literals (doubled quote is an escaped quote,
/// so `X"..."` hex literals are covered too) and inside
/// `COPY ... REPLACING ==pseudo-text==` (which may span lines;
/// `in_pseudo` carries that state) are content. Compiler
/// directives (`>>SOURCE ...`) and fixed-format debug lines
/// (`D` in column 7) stay verbatim. A glued `*>` after a name
/// is left alone, so nothing that could be code is dropped.
fn strip_cobol_comments(line: &str, in_pseudo: &mut bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    if !*in_pseudo {
        if line.trim_start().starts_with(">>") {
            return line.to_string();
        }
        if chars.len() >= 7
            && chars[..6].iter().all(|c| c.is_ascii_digit() || *c == ' ')
            && matches!(chars[6], '*' | '/')
        {
            return String::new();
        }
    }
    let mut i = 0;
    while i < chars.len() {
        if *in_pseudo {
            if chars[i] == '=' && chars.get(i + 1) == Some(&'=') {
                *in_pseudo = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        match chars[i] {
            '"' | '\'' => {
                let quote = chars[i];
                i += 1;
                while i < chars.len() {
                    if chars[i] == quote {
                        if chars.get(i + 1) == Some(&quote) {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            '=' if chars.get(i + 1) == Some(&'=') => {
                *in_pseudo = true;
                i += 2;
            }
            '*' if chars.get(i + 1) == Some(&'>')
                && (i == 0
                    || chars[i - 1].is_whitespace()
                    || matches!(chars[i - 1], '.' | ')' | ']' | '"' | '\'')) =>
            {
                return chars[..i].iter().collect::<String>().trim_end().to_string();
            }
            _ => i += 1,
        }
    }
    line.to_string()
}

/// Skip an ABAP `'...'` character literal or `` `...` `` string
/// literal starting at `i` (doubled quote is an escaped quote).
/// Returns the index just past the closing quote, or the line
/// length when unterminated (the rest of the line is content).
fn abap_quoted_end(chars: &[char], mut i: usize) -> usize {
    let quote = chars[i];
    i += 1;
    while i < chars.len() {
        if chars[i] == quote {
            if chars.get(i + 1) == Some(&quote) {
                i += 2;
            } else {
                return i + 1;
            }
        } else {
            i += 1;
        }
    }
    i
}

/// Scan an ABAP string template `|...|` starting at `i`.
/// `\{`, `\}`, `\|` and `\\` are escapes; `{ ... }` holes are
/// code and may hold literals and nested templates. Returns
/// the index just past the closing `|`, or `None` when the
/// template continues on a later line, with the hole depth
/// reached so the caller can carry it across lines.
fn abap_template_scan(chars: &[char], mut i: usize, hole: &mut usize) -> Option<usize> {
    // i points just past the opening `|` (or at line start when
    // resuming a template from a previous line).
    while i < chars.len() {
        match chars[i] {
            '\\' if *hole == 0 => i += 2,
            '{' => {
                *hole += 1;
                i += 1;
            }
            '}' if *hole > 0 => {
                *hole -= 1;
                i += 1;
            }
            '|' if *hole == 0 => return Some(i + 1),
            '\'' | '`' if *hole > 0 => i = abap_quoted_end(chars, i),
            '|' if *hole > 0 => {
                let mut nested = 0usize;
                i = abap_template_scan(chars, i + 1, &mut nested)?;
            }
            _ => i += 1,
        }
    }
    None
}

/// Strip ABAP comments from one line: a `*` in column 1 makes
/// the whole line a comment (an indented `*` is multiplication
/// and stays), and `"` starts a comment anywhere else. Markers
/// inside `'...'` character literals, `` `...` `` string
/// literals and `|...|` string templates (which may span
/// lines; `in_template` carries the hole depth, body verbatim)
/// are content. `##pragma` pseudo-comments are compiler hints,
/// not comments, and stay.
fn strip_abap_comments(line: &str, in_template: &mut Option<usize>) -> String {
    if in_template.is_none() && line.starts_with('*') {
        return String::new();
    }
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    if let Some(hole) = in_template.as_mut() {
        match abap_template_scan(&chars, 0, hole) {
            Some(end) => {
                *in_template = None;
                i = end;
            }
            None => return line.to_string(),
        }
    }
    while i < chars.len() {
        match chars[i] {
            '\'' | '`' => i = abap_quoted_end(&chars, i),
            '|' => {
                let mut hole = 0usize;
                match abap_template_scan(&chars, i + 1, &mut hole) {
                    Some(end) => i = end,
                    None => {
                        *in_template = Some(hole);
                        return line.to_string();
                    }
                }
            }
            '"' => {
                return chars[..i].iter().collect::<String>().trim_end().to_string();
            }
            _ => i += 1,
        }
    }
    line.to_string()
}

/// Strip Smalltalk `"..."` comments from one line. Comments may
/// span lines (`in_comment` carries that state, body dropped)
/// and have no escape: the next `"` ends one. Markers inside
/// `'...'` strings (which may also span lines; `in_string`
/// carries that state, body verbatim, `''` is an escaped
/// quote), `#'...'` quoted symbols and `$x` character literals
/// (`$"`, `$'`) are content. Removing a comment must not glue
/// tokens together.
fn strip_smalltalk_comments(line: &str, in_comment: &mut bool, in_string: &mut bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut pending_space = false;
    while i < chars.len() {
        if *in_comment {
            if chars[i] == '"' {
                *in_comment = false;
                pending_space = true;
            }
            i += 1;
            continue;
        }
        if *in_string {
            out.push(chars[i]);
            if chars[i] == '\'' {
                if chars.get(i + 1) == Some(&'\'') {
                    out.push('\'');
                    i += 2;
                    continue;
                }
                *in_string = false;
            }
            i += 1;
            continue;
        }
        match chars[i] {
            '"' => {
                *in_comment = true;
                i += 1;
            }
            '\'' => {
                if pending_space && out.last().is_some_and(|c| !c.is_whitespace()) {
                    out.push(' ');
                }
                pending_space = false;
                *in_string = true;
                out.push(chars[i]);
                i += 1;
            }
            '$' => {
                if pending_space && out.last().is_some_and(|c| !c.is_whitespace()) {
                    out.push(' ');
                }
                pending_space = false;
                out.push('$');
                if i + 1 < chars.len() {
                    out.push(chars[i + 1]);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            c => {
                if pending_space
                    && !c.is_whitespace()
                    && out.last().is_some_and(|p| !p.is_whitespace())
                {
                    out.push(' ');
                }
                pending_space = false;
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip Self `"..."` comments from one line. Comments may
/// span lines (`in_comment` carries that state, body dropped)
/// and have no escape: the next `"` ends one. Markers inside
/// `'...'` strings (which may also span lines; `in_string`
/// carries that state, body verbatim, backslash escapes the
/// next character, so `\'` does not end the string and `''`
/// is the empty string) are content. Removing a comment must
/// not glue tokens together.
fn strip_self_comments(line: &str, in_comment: &mut bool, in_string: &mut bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut pending_space = false;
    while i < chars.len() {
        if *in_comment {
            if chars[i] == '"' {
                *in_comment = false;
                pending_space = true;
            }
            i += 1;
            continue;
        }
        if *in_string {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if chars[i] == '\'' {
                *in_string = false;
            }
            i += 1;
            continue;
        }
        match chars[i] {
            '"' => {
                *in_comment = true;
                i += 1;
            }
            '\'' => {
                if pending_space && out.last().is_some_and(|c| !c.is_whitespace()) {
                    out.push(' ');
                }
                pending_space = false;
                *in_string = true;
                out.push(chars[i]);
                i += 1;
            }
            c => {
                if pending_space
                    && !c.is_whitespace()
                    && out.last().is_some_and(|p| !p.is_whitespace())
                {
                    out.push(' ');
                }
                pending_space = false;
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip APL `⍝` line comments from one line, keeping `⍝`
/// inside `'...'` character vectors (`''` is an escaped
/// quote). An unterminated string keeps the rest of the line.
fn strip_apl_comments(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '⍝' => break,
            '\'' => {
                out.push(chars[i]);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '\'' {
                        if chars.get(i) == Some(&'\'') {
                            out.push('\'');
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip a J `NB.` line comment, keeping `NB.` inside `'...'`
/// character strings (`''` is an escaped quote). `NB.` only
/// starts a comment at a word boundary, so a name like `aNB`
/// (or `NBx`) is kept. An unterminated string keeps the rest
/// of the line.
fn strip_j_comments(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == 'N'
            && chars.get(i + 1) == Some(&'B')
            && chars.get(i + 2) == Some(&'.')
            && out
                .last()
                .is_none_or(|c| !(c.is_alphanumeric() || *c == '_'))
        {
            break;
        }
        if chars[i] == '\'' {
            out.push(chars[i]);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                i += 1;
                if chars[i - 1] == '\'' {
                    if chars.get(i) == Some(&'\'') {
                        out.push('\'');
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// True when a stripped J line opens a literal noun body whose
/// lines are content until a lone `)`: `0 : 0`, `noun define`,
/// `Note '...'` and friends. Verb/adverb/conjunction bodies
/// (`3 : 0` etc.) are code, so they are not literal.
fn j_opens_noun_body(stripped: &str) -> bool {
    let t = stripped.trim();
    let squashed: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    squashed.ends_with("0:0")
        || t.ends_with("noun define")
        || t == "Note"
        || t.starts_with("Note ")
        || t.starts_with("Note'")
}

/// Strip a BQN `#` line comment, keeping `#` inside
/// `"..."` strings (`""` is an escaped quote, so `""` alone
/// is the empty string) and `'x'` character literals.
/// An unterminated string keeps the rest of the line.
fn strip_bqn_comments(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '#' => break,
            '"' => {
                out.push(chars[i]);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '"' {
                        if chars.get(i) == Some(&'"') {
                            out.push('"');
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            '\'' if chars.get(i + 2) == Some(&'\'') => {
                out.extend_from_slice(&chars[i..i + 3]);
                i += 3;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip an Icon `#` line comment. Markers inside `"..."`
/// strings and `'...'` cset literals (both with backslash
/// escapes) are content. An unterminated literal keeps the
/// rest of the line.
fn strip_icon_comments(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '#' => break,
            '"' | '\'' => {
                out.push(c);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '\\' && i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                    } else if chars[i - 1] == c {
                        break;
                    }
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip a SNOBOL comment: `*` in column 1 comments the
/// whole line, and `;*` (a `;` statement separator followed
/// by `*`) comments the rest of the line. Markers inside
/// `'...'`/`"..."` strings (no escapes in SNOBOL) are
/// content, and a `*` elsewhere is multiplication. An
/// unterminated string keeps the rest of the line.
fn strip_snobol_comments(line: &str) -> String {
    if line.starts_with('*') {
        return String::new();
    }
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            ';' => {
                let mut j = i + 1;
                while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
                    j += 1;
                }
                if j < chars.len() && chars[j] == '*' {
                    break;
                }
                out.push(c);
                i += 1;
            }
            '"' | '\'' => {
                out.push(c);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == c {
                        break;
                    }
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip a MUMPS `;` line comment. Markers inside
/// `"..."` strings (`""` is an escaped quote) are content.
/// An unterminated string keeps the rest of the line.
fn strip_mumps_comments(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            ';' => break,
            '"' => {
                out.push(c);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '"' {
                        if i < chars.len() && chars[i] == '"' {
                            out.push(chars[i]);
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip a BASIC/VB comment: `'` to end of line, and a
/// `REM` statement (at line start, after a line number, or
/// after a `:` statement separator) to end of line. Markers
/// inside `"..."` strings (`""` is an escaped quote) are
/// content, and `REM` inside a name (`REMARK`, `x = rem + 1`)
/// is code. An unterminated string keeps the rest of the line.
fn strip_basic_comments(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    // True where a statement can start: line start, after a
    // leading line number, or after `:`.
    let mut stmt_start = true;
    while i < chars.len() {
        let c = chars[i];
        if stmt_start {
            // Skip a leading line number: `10 REM ...`.
            let mut j = i;
            while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
                j += 1;
            }
            let num_start = j;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j > num_start && j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
                // Only treat digits as a line number when what
                // follows could start a statement; the digits
                // themselves are kept either way.
                let mut k = j;
                while k < chars.len() && (chars[k] == ' ' || chars[k] == '\t') {
                    k += 1;
                }
                if is_basic_rem(&chars, k) {
                    out.extend_from_slice(&chars[i..k]);
                    break;
                }
            } else if is_basic_rem(&chars, j) {
                out.extend_from_slice(&chars[i..j]);
                break;
            }
            stmt_start = false;
        }
        match c {
            '\'' => break,
            ':' => {
                out.push(c);
                i += 1;
                stmt_start = true;
            }
            '"' => {
                out.push(c);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '"' {
                        if i < chars.len() && chars[i] == '"' {
                            out.push(chars[i]);
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// True when `REM` (any case) starts at `i` as a whole word:
/// followed by a space, tab, `:` or end of line, so names
/// like `REMARK` do not count.
fn is_basic_rem(chars: &[char], i: usize) -> bool {
    i + 2 < chars.len()
        && chars[i].eq_ignore_ascii_case(&'r')
        && chars[i + 1].eq_ignore_ascii_case(&'e')
        && chars[i + 2].eq_ignore_ascii_case(&'m')
        && (i + 3 == chars.len() || matches!(chars[i + 3], ' ' | '\t' | ':'))
}

/// ALGOL comment state carried across lines: ALGOL 60
/// `comment ... ;` and `end <text> ;`/`else` comments, or
/// ALGOL 68 `co ... co`, `comment ... comment` and
/// `# ... #` comments.
#[derive(Clone, Copy, PartialEq)]
enum AlgolComment {
    Semi,
    End,
    Co,
    Word,
    Hash,
}

/// True when `word` (any case) starts at `i` as a whole
/// word, so names like `commentx` do not count.
fn is_algol_word(chars: &[char], i: usize, word: &str) -> bool {
    let w: Vec<char> = word.chars().collect();
    i + w.len() <= chars.len()
        && (i == 0 || !(chars[i - 1].is_alphanumeric() || chars[i - 1] == '_'))
        && w.iter()
            .enumerate()
            .all(|(k, c)| chars[i + k].eq_ignore_ascii_case(c))
        && (i + w.len() == chars.len()
            || !(chars[i + w.len()].is_alphanumeric() || chars[i + w.len()] == '_'))
}

/// Strip ALGOL/Simula comments. ALGOL 60 and Simula:
/// `comment ... ;` (may
/// span lines) and the text after `end` up to `;`, `end`
/// or `else`. ALGOL 68: `co ... co`, `comment ...
/// comment` and `# ... #` (may span lines). Markers
/// inside `"..."` strings (`""` is an escaped quote) and,
/// in ALGOL 60, `` `...' `` strings and in Simula
/// `'x'` character constants are content; Simula also
/// has `! ... ;` as an equivalent of `comment`. An
/// unterminated string/comment keeps/drops the rest.
fn strip_algol_comments(
    line: &str,
    algol68: bool,
    simula: bool,
    state: &mut Option<AlgolComment>,
) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    // After a removed comment, drop a space that would
    // double an existing one or lead the line.
    let mut just_removed = false;
    while i < chars.len() {
        let c = chars[i];
        if let Some(kind) = *state {
            match kind {
                AlgolComment::Semi => {
                    i += 1;
                    if c == ';' {
                        *state = None;
                        just_removed = true;
                    }
                }
                AlgolComment::End => {
                    if c == ';' {
                        i += 1;
                        *state = None;
                        just_removed = true;
                    } else if is_algol_word(&chars, i, "end") || is_algol_word(&chars, i, "else") {
                        *state = None;
                    } else {
                        i += 1;
                    }
                }
                AlgolComment::Co if is_algol_word(&chars, i, "co") => {
                    i += 2;
                    *state = None;
                    just_removed = true;
                }
                AlgolComment::Word if is_algol_word(&chars, i, "comment") => {
                    i += 7;
                    *state = None;
                    just_removed = true;
                }
                AlgolComment::Hash if c == '#' || c == '\u{00a2}' => {
                    i += 1;
                    *state = None;
                    just_removed = true;
                }
                _ => i += 1,
            }
            continue;
        }
        if just_removed
            && (c == ' ' || c == '\t')
            && (out.is_empty() || matches!(out.last(), Some(' ' | '\t')))
        {
            i += 1;
            continue;
        }
        if c != ' ' && c != '\t' {
            just_removed = false;
        }
        if simula && c == '\'' && chars.get(i + 2) == Some(&'\'') {
            // Simula character constant, e.g. `'!'`.
            out.extend_from_slice(&chars[i..i + 3]);
            i += 3;
        } else if c == '"' || (c == '`' && !algol68 && !simula) {
            let close = if c == '"' { '"' } else { '\'' };
            out.push(c);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                i += 1;
                if chars[i - 1] == close {
                    if close == '"' && i < chars.len() && chars[i] == '"' {
                        out.push(chars[i]);
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
        } else if algol68 && (c == '#' || c == '\u{00a2}') {
            if matches!(out.last(), Some(d) if d.is_alphanumeric() || *d == '_') {
                out.push(' ');
            }
            i += 1;
            *state = Some(AlgolComment::Hash);
        } else if algol68 && is_algol_word(&chars, i, "co") {
            i += 2;
            *state = Some(AlgolComment::Co);
        } else if simula && c == '!' {
            if matches!(out.last(), Some(d) if d.is_alphanumeric() || *d == '_') {
                out.push(' ');
            }
            i += 1;
            *state = Some(AlgolComment::Semi);
        } else if is_algol_word(&chars, i, "comment") {
            i += 7;
            *state = Some(if algol68 {
                AlgolComment::Word
            } else {
                AlgolComment::Semi
            });
        } else if !algol68 && is_algol_word(&chars, i, "end") {
            out.extend_from_slice(&chars[i..i + 3]);
            i += 3;
            let mut j = i;
            while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
                j += 1;
            }
            // Text after `end` is a comment until `;`, `end`
            // or `else`; a bare `end` at line end may still
            // be followed by that text on the next line.
            if j == chars.len()
                || (chars[j] != ';'
                    && chars[j] != '.'
                    && !is_algol_word(&chars, j, "end")
                    && !is_algol_word(&chars, j, "else"))
            {
                out.push(' ');
                *state = Some(AlgolComment::End);
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip Modula-2/Oberon comments: `(* ... *)` blocks nest
/// (unlike Pascal, where the first `*)` closes), markers
/// inside `'...'`/`"..."` strings are content (either quote
/// may appear inside the other; there are no escapes, so a
/// string ends at its own quote), and ISO Modula-2 pragmas
/// `<* ... *>` are compiler input, kept verbatim. Removing
/// a comment does not glue tokens together. `depth` carries
/// an open block across lines.
fn strip_wirth_comments(line: &str, depth: &mut usize) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut skip_spaces = false;
    while i < chars.len() {
        if *depth > 0 {
            if chars[i] == '(' && chars.get(i + 1) == Some(&'*') {
                *depth += 1;
                i += 2;
            } else if chars[i] == '*' && chars.get(i + 1) == Some(&')') {
                *depth -= 1;
                i += 2;
                if *depth == 0 {
                    if out.last().is_none_or(|c| c.is_whitespace()) {
                        skip_spaces = true;
                    } else if out.last().is_some_and(|c| !c.is_whitespace())
                        && chars.get(i).is_some_and(|c| !c.is_whitespace())
                    {
                        out.push(' ');
                    }
                }
            } else {
                i += 1;
            }
            continue;
        }
        if skip_spaces {
            if chars[i].is_whitespace() {
                i += 1;
                continue;
            }
            skip_spaces = false;
        }
        if chars[i] == '<' && chars.get(i + 1) == Some(&'*') {
            // Pragma: keep through `*>` verbatim.
            while i < chars.len() {
                let closes = chars[i] == '*' && chars.get(i + 1) == Some(&'>');
                out.push(chars[i]);
                i += 1;
                if closes {
                    out.push('>');
                    i += 1;
                    break;
                }
            }
            continue;
        }
        match chars[i] {
            '(' if chars.get(i + 1) == Some(&'*') => {
                *depth = 1;
                i += 2;
            }
            '\'' | '"' => {
                let quote = chars[i];
                out.push(quote);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == quote {
                        break;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip Turing comments: `%` to end of line and
/// `/* ... */` blocks (may span lines, carried in
/// `block`). Markers inside `"..."` strings (backslash
/// escapes) and `'x'` character literals are content;
/// `mod` is the remainder operator, so a bare `%` is
/// never an operator. Removing a block does not glue
/// tokens together. An unterminated string keeps the
/// rest of the line.
/// Strip a Factor `!` line comment. The `!` must be a
/// standalone token (start of line or after whitespace,
/// followed by whitespace or end of line), so words like
/// `set!` stay code; a leading `#!` shebang line is a
/// comment too. Markers inside `"..."` strings (backslash
/// escapes), `"""..."""` multiline strings (`triple`
/// carries that state) and `CHAR: !` character literals
/// are content. An unterminated string keeps the rest.
fn strip_factor_comments(line: &str, triple: &mut bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    if *triple {
        // Verbatim until the closing `"""`, then scan on.
        while i < chars.len() {
            if chars[i..].starts_with(&['"', '"', '"']) {
                out.extend_from_slice(&chars[i..i + 3]);
                i += 3;
                *triple = false;
                break;
            }
            out.push(chars[i]);
            i += 1;
        }
        if *triple {
            return out.iter().collect();
        }
    }
    // A `#!` shebang as the first token comments the line.
    let first = chars.iter().position(|c| !c.is_whitespace());
    if first.is_some_and(|f| chars[f..].starts_with(&['#', '!'])) {
        return String::new();
    }
    while i < chars.len() {
        let at_token = i == 0 || chars[i - 1].is_whitespace();
        if at_token && chars[i] == '!' && chars.get(i + 1).is_none_or(|c| c.is_whitespace()) {
            break;
        }
        if at_token
            && chars[i..].starts_with(&['C', 'H', 'A', 'R', ':'])
            && chars.get(i + 5).is_some_and(|c| c.is_whitespace())
        {
            // `CHAR: !` is a character literal, not a comment:
            // copy the word, the gap and the next token whole.
            let mut j = i + 5;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            while j < chars.len() && !chars[j].is_whitespace() {
                j += 1;
            }
            out.extend_from_slice(&chars[i..j]);
            i = j;
            continue;
        }
        if chars[i] == '"' {
            if chars[i..].starts_with(&['"', '"', '"']) {
                // Multiline string: keep to its closing `"""`
                // on this line, else carry the state over.
                match (i + 3..chars.len().saturating_sub(2))
                    .find(|&k| chars[k..].starts_with(&['"', '"', '"']))
                {
                    Some(k) => {
                        out.extend_from_slice(&chars[i..k + 3]);
                        i = k + 3;
                    }
                    None => {
                        out.extend_from_slice(&chars[i..]);
                        *triple = true;
                        i = chars.len();
                    }
                }
                continue;
            }
            out.push('"');
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                i += 1;
                if chars[i - 1] == '\\' && i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                } else if chars[i - 1] == '"' {
                    break;
                }
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip Io `#` and `//` line comments and `/* ... */`
/// block comments (carried in `block`). Markers inside
/// `"..."` strings (backslash escapes) and
/// `"""..."""` triple-quoted strings (may span lines,
/// carried in `triple`, bodies verbatim) are content.
/// Removing a block comment does not glue tokens.
fn strip_io_comments(line: &str, block: &mut bool, triple: &mut bool) -> String {
    let started_block = *block;
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    if *triple {
        while i < chars.len() {
            if chars[i..].starts_with(&['"', '"', '"']) {
                out.extend_from_slice(&chars[i..i + 3]);
                i += 3;
                *triple = false;
                break;
            }
            out.push(chars[i]);
            i += 1;
        }
        if *triple {
            return out.iter().collect();
        }
    }
    while i < chars.len() {
        if *block {
            if chars[i..].starts_with(&['*', '/']) {
                i += 2;
                *block = false;
                if out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if chars[i] == '#' || chars[i..].starts_with(&['/', '/']) {
            break;
        }
        if chars[i..].starts_with(&['/', '*']) {
            *block = true;
            i += 2;
            continue;
        }
        if chars[i] == '"' {
            if chars[i..].starts_with(&['"', '"', '"']) {
                match (i + 3..chars.len().saturating_sub(2))
                    .find(|&k| chars[k..].starts_with(&['"', '"', '"']))
                {
                    Some(k) => {
                        out.extend_from_slice(&chars[i..k + 3]);
                        i = k + 3;
                    }
                    None => {
                        out.extend_from_slice(&chars[i..]);
                        *triple = true;
                        i = chars.len();
                    }
                }
                continue;
            }
            out.push('"');
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                i += 1;
                if chars[i - 1] == '\\' && i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                } else if chars[i - 1] == '"' {
                    break;
                }
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    let text: String = out.iter().collect();
    if started_block {
        text.trim().to_string()
    } else {
        text.trim_end().to_string()
    }
}

/// Strip Oz `%` line comments and `/* ... */` block
/// comments (carried in `block`). Markers inside
/// `"..."` strings and `'...'` quoted atoms (backslash
/// escapes) and `&x` character literals are content.
/// Removing a block comment does not glue tokens.
fn strip_oz_comments(line: &str, block: &mut bool) -> String {
    let started_block = *block;
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if *block {
            if chars[i..].starts_with(&['*', '/']) {
                i += 2;
                *block = false;
                if out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if chars[i] == '%' {
            break;
        }
        if chars[i..].starts_with(&['/', '*']) {
            *block = true;
            i += 2;
            continue;
        }
        if chars[i] == '&' && i + 1 < chars.len() {
            // Character literal: &% , &\\n , &\\x41; etc.
            out.push('&');
            i += 1;
            if chars[i] == '\\' {
                while i < chars.len() {
                    out.push(chars[i]);
                    let done =
                        chars[i] == ';' || !chars[i].is_ascii_alphanumeric() && chars[i] != '\\';
                    i += 1;
                    if done {
                        break;
                    }
                }
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if chars[i] == '"' || chars[i] == '\'' {
            let quote = chars[i];
            out.push(quote);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                i += 1;
                if chars[i - 1] == '\\' && i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                } else if chars[i - 1] == quote {
                    break;
                }
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    let text: String = out.iter().collect();
    if started_block {
        text.trim().to_string()
    } else {
        text.trim_end().to_string()
    }
}

/// Strip Newspeak nested `(* ... *)` comments (depth in
/// `block`). Markers inside `'...'` strings (`''` is an
/// escaped quote, may span lines, carried in `in_string`),
/// `#'...'` quoted symbols and `$x` character literals
/// are content. Removing a comment does not glue tokens.
fn strip_newspeak_comments(line: &str, block: &mut usize, in_string: &mut bool) -> String {
    let started_block = *block > 0;
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if *block > 0 {
            if chars[i..].starts_with(&['(', '*']) {
                *block += 1;
                i += 2;
            } else if chars[i..].starts_with(&['*', ')']) {
                *block -= 1;
                i += 2;
                if *block == 0
                    && out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if *in_string {
            out.push(chars[i]);
            i += 1;
            if chars[i - 1] == '\'' {
                if chars.get(i) == Some(&'\'') {
                    out.push('\'');
                    i += 1;
                } else {
                    *in_string = false;
                }
            }
            continue;
        }
        if chars[i..].starts_with(&['(', '*']) {
            *block = 1;
            i += 2;
            continue;
        }
        if chars[i] == '$' && i + 1 < chars.len() {
            out.push('$');
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if chars[i] == '\'' || (chars[i] == '#' && chars.get(i + 1) == Some(&'\'')) {
            if chars[i] == '#' {
                out.push('#');
                i += 1;
            }
            out.push('\'');
            i += 1;
            *in_string = true;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    let text: String = out.iter().collect();
    if started_block && !*in_string {
        text.trim().to_string()
    } else {
        text.trim_end().to_string()
    }
}

/// Strip Agda comments: `--` line comments and nested
/// `{- ... -}` block comments (may span lines). A `--`
/// only starts a comment at a token boundary (start of
/// line or after whitespace) when followed by whitespace,
/// another `-` (separator lines) or end of line, so
/// operators/names like `-->`, `_--_` and `--comment`
/// stay code. `{-# ... #-}` pragmas are compiler input
/// and kept verbatim (may span lines); markers inside
/// `"..."` strings (backslash escapes, may span lines)
/// and `'x'` character literals are content, and a `'`
/// glued to a name (`x'`) is part of the name.
fn strip_agda_comments(
    line: &str,
    block: &mut usize,
    in_string: &mut bool,
    in_pragma: &mut bool,
) -> String {
    let started_block = *block > 0;
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut block_before_code = false;
    while i < chars.len() {
        if *in_pragma {
            if chars[i..].starts_with(&['#', '-', '}']) {
                out.extend(['#', '-', '}']);
                i += 3;
                *in_pragma = false;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if *block > 0 {
            if chars[i..].starts_with(&['{', '-']) {
                *block += 1;
                i += 2;
            } else if chars[i..].starts_with(&['-', '}']) {
                *block -= 1;
                i += 2;
                if *block == 0
                    && out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if *in_string {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if chars[i] == '"' {
                *in_string = false;
            }
            i += 1;
            continue;
        }
        if chars[i..].starts_with(&['{', '-', '#']) {
            out.extend(['{', '-', '#']);
            i += 3;
            *in_pragma = true;
            continue;
        }
        if chars[i..].starts_with(&['{', '-']) {
            if out.iter().all(|c| c.is_whitespace()) {
                block_before_code = true;
            }
            *block = 1;
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&['-', '-'])
            && (i == 0 || chars[i - 1].is_whitespace())
            && chars
                .get(i + 2)
                .is_none_or(|c| c.is_whitespace() || *c == '-')
        {
            break;
        }
        if chars[i] == '"' {
            out.push('"');
            i += 1;
            *in_string = true;
            continue;
        }
        if chars[i] == '\''
            && out
                .last()
                .is_none_or(|c| !(c.is_alphanumeric() || *c == '_' || *c == '\''))
        {
            // Character literal `'x'` / `'\n'`; a prime glued
            // to a name (`x'`) never reaches here.
            let close = if chars.get(i + 1) == Some(&'\\') {
                (i + 2..usize::min(i + 12, chars.len()))
                    .find(|&j| chars[j] == '\'' && !chars[j - 1].is_whitespace())
            } else if chars.get(i + 2) == Some(&'\'') && chars.get(i + 1) != Some(&'\'') {
                Some(i + 2)
            } else {
                None
            };
            if let Some(close) = close {
                out.extend(&chars[i..=close]);
                i = close + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    let text: String = out.iter().collect();
    if started_block && !*in_string && !*in_pragma {
        text.trim().to_string()
    } else if block_before_code && !*in_string && !*in_pragma && !text.trim().is_empty() {
        // `{- c -} y = 1`: keep the line's own indent,
        // not the space that followed the comment.
        let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
        format!("{}{}", indent, text.trim_start())
    } else {
        text.trim_end().to_string()
    }
}

/// Strip Idris comments: `|||` doc comments (only as the
/// first token on a line, so a `|||` operator elsewhere
/// stays code), `--` line comments and nested `{- ... -}`
/// block comments (may span lines). A `--` only starts a
/// comment at a token boundary when the dash run is not
/// followed by an operator character, so `-->` and a
/// glued `a--b` stay code while `--comment` and dash
/// separator lines strip. `%` directives (`%default`,
/// `%hide`, ...) are compiler input and kept. Markers
/// inside `"..."` strings (backslash escapes),
/// `"""..."""` multi-line strings (verbatim, carried in
/// `string_state` 2) and `'x'` character literals are
/// content, and a `'` glued to a name (`x'`) is part of
/// the name. `string_state`: 0 none, 1 plain, 2 triple.
fn strip_idris_comments(line: &str, block: &mut usize, string_state: &mut u8) -> String {
    let started_block = *block > 0;
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut block_before_code = false;
    // Doc comment: `|||` as first non-whitespace token.
    if *block == 0 && *string_state == 0 {
        let first = chars.iter().position(|c| !c.is_whitespace());
        if let Some(f) = first {
            if chars[f..].starts_with(&['|', '|', '|']) {
                return String::new();
            }
        }
    }
    while i < chars.len() {
        if *block > 0 {
            if chars[i..].starts_with(&['{', '-']) {
                *block += 1;
                i += 2;
            } else if chars[i..].starts_with(&['-', '}']) {
                *block -= 1;
                i += 2;
                if *block == 0
                    && out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if *string_state == 2 {
            if chars[i..].starts_with(&['"', '"', '"']) {
                out.extend(['"', '"', '"']);
                i += 3;
                *string_state = 0;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if *string_state == 1 {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if chars[i] == '"' {
                *string_state = 0;
            }
            i += 1;
            continue;
        }
        if chars[i..].starts_with(&['{', '-']) {
            if out.iter().all(|c| c.is_whitespace()) {
                block_before_code = true;
            }
            *block = 1;
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&['-', '-'])
            && (i == 0
                || chars[i - 1].is_whitespace()
                || matches!(chars[i - 1], '(' | '[' | '{' | ',' | ';'))
        {
            // Dash run followed by an operator character is
            // an operator (`-->`); otherwise a comment.
            let mut j = i;
            while j < chars.len() && chars[j] == '-' {
                j += 1;
            }
            let operator = chars.get(j).is_some_and(|c| {
                matches!(
                    c,
                    '!' | '#'
                        | '$'
                        | '%'
                        | '&'
                        | '*'
                        | '+'
                        | '.'
                        | '/'
                        | '<'
                        | '='
                        | '>'
                        | '?'
                        | '@'
                        | '\\'
                        | '^'
                        | '|'
                        | '~'
                        | ':'
                )
            });
            if !operator {
                break;
            }
        }
        if chars[i..].starts_with(&['"', '"', '"']) {
            out.extend(['"', '"', '"']);
            i += 3;
            *string_state = 2;
            continue;
        }
        if chars[i] == '"' {
            out.push('"');
            i += 1;
            *string_state = 1;
            continue;
        }
        if chars[i] == '\''
            && out
                .last()
                .is_none_or(|c| !(c.is_alphanumeric() || *c == '_' || *c == '\''))
        {
            // Character literal `'x'` / `'\n'`; a prime glued
            // to a name (`x'`) never reaches here.
            let close = if chars.get(i + 1) == Some(&'\\') {
                (i + 2..usize::min(i + 12, chars.len()))
                    .find(|&j| chars[j] == '\'' && !chars[j - 1].is_whitespace())
            } else if chars.get(i + 2) == Some(&'\'') && chars.get(i + 1) != Some(&'\'') {
                Some(i + 2)
            } else {
                None
            };
            if let Some(close) = close {
                out.extend(&chars[i..=close]);
                i = close + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    // A plain Idris string cannot span lines; do not let an
    // unterminated one swallow the rest of the file.
    if *string_state == 1 {
        *string_state = 0;
    }
    let text: String = out.iter().collect();
    if started_block && *string_state == 0 {
        text.trim().to_string()
    } else if block_before_code && *string_state == 0 && !text.trim().is_empty() {
        let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
        format!("{}{}", indent, text.trim_start())
    } else {
        text.trim_end().to_string()
    }
}

/// Strip PureScript comments: `--` line comments (`--|`
/// doc comments too) and nested `{- ... -}` block
/// comments (may span lines, `{-| ... -}` doc blocks
/// included). A `--` only starts a comment at a token
/// boundary when the dash run is not followed by an
/// operator character, so a glued `a--b` stays code.
/// Markers inside `"..."` strings (backslash escapes),
/// `"""..."""` multi-line strings (verbatim, carried in
/// `string_state` 2) and `'x'` character literals are
/// content, and a `'` glued to a name (`x'`) is part of
/// the name. `string_state`: 0 none, 1 plain, 2 triple.
fn strip_purescript_comments(line: &str, block: &mut usize, string_state: &mut u8) -> String {
    let started_block = *block > 0;
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut block_before_code = false;
    while i < chars.len() {
        if *block > 0 {
            if chars[i..].starts_with(&['{', '-']) {
                *block += 1;
                i += 2;
            } else if chars[i..].starts_with(&['-', '}']) {
                *block -= 1;
                i += 2;
                if *block == 0
                    && out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if *string_state == 2 {
            if chars[i..].starts_with(&['"', '"', '"']) {
                out.extend(['"', '"', '"']);
                i += 3;
                *string_state = 0;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if *string_state == 1 {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if chars[i] == '"' {
                *string_state = 0;
            }
            i += 1;
            continue;
        }
        if chars[i..].starts_with(&['{', '-']) {
            if out.iter().all(|c| c.is_whitespace()) {
                block_before_code = true;
            }
            *block = 1;
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&['-', '-'])
            && (i == 0
                || chars[i - 1].is_whitespace()
                || matches!(chars[i - 1], '(' | '[' | '{' | ',' | ';'))
        {
            // Dash run followed by an operator character is
            // an operator; `--|` is a doc comment, so `|`
            // still starts a comment.
            let mut j = i;
            while j < chars.len() && chars[j] == '-' {
                j += 1;
            }
            let operator = chars.get(j).is_some_and(|c| {
                matches!(
                    c,
                    '!' | '#'
                        | '$'
                        | '%'
                        | '&'
                        | '*'
                        | '+'
                        | '.'
                        | '/'
                        | '<'
                        | '='
                        | '>'
                        | '?'
                        | '@'
                        | '\\'
                        | '^'
                        | '~'
                        | ':'
                )
            });
            if !operator {
                break;
            }
        }
        if chars[i..].starts_with(&['"', '"', '"']) {
            out.extend(['"', '"', '"']);
            i += 3;
            *string_state = 2;
            continue;
        }
        if chars[i] == '"' {
            out.push('"');
            i += 1;
            *string_state = 1;
            continue;
        }
        if chars[i] == '\''
            && out
                .last()
                .is_none_or(|c| !(c.is_alphanumeric() || *c == '_' || *c == '\''))
        {
            // Character literal `'x'` / `'\n'`; a prime glued
            // to a name (`x'`) never reaches here.
            let close = if chars.get(i + 1) == Some(&'\\') {
                (i + 2..usize::min(i + 12, chars.len()))
                    .find(|&j| chars[j] == '\'' && !chars[j - 1].is_whitespace())
            } else if chars.get(i + 2) == Some(&'\'') && chars.get(i + 1) != Some(&'\'') {
                Some(i + 2)
            } else {
                None
            };
            if let Some(close) = close {
                out.extend(&chars[i..=close]);
                i = close + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    // A plain PureScript string cannot span lines; do not
    // let an unterminated one swallow the rest of the file.
    if *string_state == 1 {
        *string_state = 0;
    }
    let text: String = out.iter().collect();
    if started_block && *string_state == 0 {
        text.trim().to_string()
    } else if block_before_code && *string_state == 0 && !text.trim().is_empty() {
        let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
        format!("{}{}", indent, text.trim_start())
    } else {
        text.trim_end().to_string()
    }
}

/// Strip Lean 4 comments: `--` line comments and nested
/// `/- ... -/` block comments (may span lines; `/-! ... -/`
/// module docs and `/-- ... -/` doc comments included, as
/// both open with `/-`). Markers inside `"..."` strings
/// (backslash escapes, may span lines, carried in
/// `string_state` 1), raw strings `r"..."` / `r#"..."#`
/// (state 2, closing hashes counted in `raw_hashes`),
/// `'x'` character literals and `«quoted idents»` are
/// content, and a `'` glued to a name (`x'`) is part of
/// the name. In Lean `--` starts a comment even glued
/// (`a--b` comments out `b`), so no boundary check.
fn strip_lean_comments(
    line: &str,
    block: &mut usize,
    string_state: &mut u8,
    raw_hashes: &mut usize,
) -> String {
    let started_block = *block > 0;
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut block_before_code = false;
    while i < chars.len() {
        if *block > 0 {
            if chars[i..].starts_with(&['/', '-']) {
                *block += 1;
                i += 2;
            } else if chars[i..].starts_with(&['-', '/']) {
                *block -= 1;
                i += 2;
                if *block == 0
                    && out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if *string_state == 2 {
            // Raw string closes with `"` + same # count.
            if chars[i] == '"' && (0..*raw_hashes).all(|k| chars.get(i + 1 + k) == Some(&'#')) {
                out.push('"');
                out.extend(std::iter::repeat_n('#', *raw_hashes));
                i += 1 + *raw_hashes;
                *string_state = 0;
                *raw_hashes = 0;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if *string_state == 1 {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if chars[i] == '"' {
                *string_state = 0;
            }
            i += 1;
            continue;
        }
        if chars[i..].starts_with(&['/', '-']) {
            if out.iter().all(|c| c.is_whitespace()) {
                block_before_code = true;
            }
            *block = 1;
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&['-', '-']) {
            break;
        }
        if chars[i] == 'r'
            && out
                .last()
                .is_none_or(|c| !(c.is_alphanumeric() || *c == '_' || *c == '\''))
        {
            // Raw string `r"..."` / `r#"..."#`.
            let mut j = i + 1;
            while chars.get(j) == Some(&'#') {
                j += 1;
            }
            if chars.get(j) == Some(&'"') {
                out.extend(&chars[i..=j]);
                *raw_hashes = j - i - 1;
                *string_state = 2;
                i = j + 1;
                continue;
            }
        }
        if chars[i] == '"' {
            out.push('"');
            i += 1;
            *string_state = 1;
            continue;
        }
        if chars[i] == '«' {
            // Quoted identifier: verbatim to `»`.
            while i < chars.len() {
                out.push(chars[i]);
                i += 1;
                if chars[i - 1] == '»' {
                    break;
                }
            }
            continue;
        }
        if chars[i] == '\''
            && out
                .last()
                .is_none_or(|c| !(c.is_alphanumeric() || *c == '_' || *c == '\''))
        {
            // Character literal `'x'` / `'\n'`; a prime glued
            // to a name (`x'`) never reaches here.
            let close = if chars.get(i + 1) == Some(&'\\') {
                (i + 2..usize::min(i + 12, chars.len()))
                    .find(|&j| chars[j] == '\'' && !chars[j - 1].is_whitespace())
            } else if chars.get(i + 2) == Some(&'\'') && chars.get(i + 1) != Some(&'\'') {
                Some(i + 2)
            } else {
                None
            };
            if let Some(close) = close {
                out.extend(&chars[i..=close]);
                i = close + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    let text: String = out.iter().collect();
    if started_block && *string_state == 0 {
        text.trim().to_string()
    } else if block_before_code && *string_state == 0 && !text.trim().is_empty() {
        let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
        format!("{}{}", indent, text.trim_start())
    } else {
        text.trim_end().to_string()
    }
}

/// Strip Coq/Rocq nested `(* ... *)` comments (depth in
/// `block`, may span lines). Markers inside `"..."`
/// strings are content; a doubled `""` is an escaped
/// quote, and strings may span lines (carried in
/// `in_string`). Identifiers may end in primes (`x'`).
fn strip_coq_comments(line: &str, block: &mut usize, in_string: &mut bool) -> String {
    let started_block = *block > 0;
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut block_before_code = false;
    while i < chars.len() {
        if *block > 0 {
            if chars[i..].starts_with(&['(', '*']) {
                *block += 1;
                i += 2;
            } else if chars[i..].starts_with(&['*', ')']) {
                *block -= 1;
                i += 2;
                if *block == 0
                    && out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if *in_string {
            out.push(chars[i]);
            if chars[i] == '"' {
                if chars.get(i + 1) == Some(&'"') {
                    out.push('"');
                    i += 2;
                    continue;
                }
                *in_string = false;
            }
            i += 1;
            continue;
        }
        if chars[i..].starts_with(&['(', '*']) {
            if out.iter().all(|c| c.is_whitespace()) {
                block_before_code = true;
            }
            *block = 1;
            i += 2;
            continue;
        }
        if chars[i] == '"' {
            out.push('"');
            i += 1;
            *in_string = true;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    let text: String = out.iter().collect();
    if started_block && !*in_string {
        text.trim().to_string()
    } else if block_before_code && !*in_string && !text.trim().is_empty() {
        let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
        format!("{}{}", indent, text.trim_start())
    } else {
        text.trim_end().to_string()
    }
}

/// Strip Isabelle nested `(* ... *)` comments (depth in
/// `block`, may span lines). Markers inside `"..."`
/// strings (backslash escapes, may span lines, carried
/// in `in_string`), `\<open>...\<close>` cartouches
/// (nesting depth in `cartouche`) and old `{* ... *}`
/// verbatim text (carried in `verbatim`) are content.
fn strip_isabelle_comments(
    line: &str,
    block: &mut usize,
    in_string: &mut bool,
    cartouche: &mut usize,
    verbatim: &mut bool,
) -> String {
    let started_block = *block > 0;
    let chars: Vec<char> = line.chars().collect();
    let open: Vec<char> = "\\<open>".chars().collect();
    let close: Vec<char> = "\\<close>".chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut block_before_code = false;
    while i < chars.len() {
        if *block > 0 {
            if chars[i..].starts_with(&['(', '*']) {
                *block += 1;
                i += 2;
            } else if chars[i..].starts_with(&['*', ')']) {
                *block -= 1;
                i += 2;
                if *block == 0
                    && out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if *in_string {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if chars[i] == '"' {
                *in_string = false;
            }
            i += 1;
            continue;
        }
        if *cartouche > 0 {
            if chars[i..].starts_with(&open) {
                *cartouche += 1;
                out.extend(&open);
                i += open.len();
            } else if chars[i..].starts_with(&close) {
                *cartouche -= 1;
                out.extend(&close);
                i += close.len();
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if *verbatim {
            if chars[i..].starts_with(&['*', '}']) {
                out.extend(['*', '}']);
                i += 2;
                *verbatim = false;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if chars[i..].starts_with(&['(', '*']) {
            if out.iter().all(|c| c.is_whitespace()) {
                block_before_code = true;
            }
            *block = 1;
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&open) {
            out.extend(&open);
            i += open.len();
            *cartouche = 1;
            continue;
        }
        if chars[i..].starts_with(&['{', '*']) {
            out.extend(['{', '*']);
            i += 2;
            *verbatim = true;
            continue;
        }
        if chars[i] == '"' {
            out.push('"');
            i += 1;
            *in_string = true;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    let verbatim_now = *in_string || *cartouche > 0 || *verbatim;
    let text: String = out.iter().collect();
    if started_block && !verbatim_now {
        text.trim().to_string()
    } else if block_before_code && !verbatim_now && !text.trim().is_empty() {
        let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
        format!("{}{}", indent, text.trim_start())
    } else {
        text.trim_end().to_string()
    }
}

/// Strip Standard ML nested `(* ... *)` comments (depth
/// in `block`, may span lines). Markers inside `"..."`
/// strings and `#"..."` character literals (backslash
/// escapes; a `\ ... \` string gap may span lines,
/// carried in `in_string`) are content. Identifiers may
/// contain primes (`x'`).
fn strip_sml_comments(line: &str, block: &mut usize, in_string: &mut bool) -> String {
    let started_block = *block > 0;
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut block_before_code = false;
    while i < chars.len() {
        if *block > 0 {
            if chars[i..].starts_with(&['(', '*']) {
                *block += 1;
                i += 2;
            } else if chars[i..].starts_with(&['*', ')']) {
                *block -= 1;
                i += 2;
                if *block == 0
                    && out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if *in_string {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if chars[i] == '"' {
                *in_string = false;
            }
            i += 1;
            continue;
        }
        if chars[i..].starts_with(&['(', '*']) {
            if out.iter().all(|c| c.is_whitespace()) {
                block_before_code = true;
            }
            *block = 1;
            i += 2;
            continue;
        }
        if chars[i] == '"' {
            out.push('"');
            i += 1;
            *in_string = true;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    let text: String = out.iter().collect();
    if started_block && !*in_string {
        text.trim().to_string()
    } else if block_before_code && !*in_string && !text.trim().is_empty() {
        let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
        format!("{}{}", indent, text.trim_start())
    } else {
        text.trim_end().to_string()
    }
}

/// Strip a GDScript `#` line comment (including `##` doc
/// comments; GDScript has no block comments). Markers inside
/// `"..."` / `'...'` strings (backslash escapes), raw
/// `r"..."` / `r'...'` strings (no escapes, so a trailing
/// backslash does not hide the closing quote), `&"..."`
/// StringNames and `^"..."` NodePaths are content, as are
/// triple-quoted strings (either quote) whose bodies span
/// lines verbatim (carried in `triple` as (quote, raw)).
/// `$Node` / `%Unique` paths and `@export` annotations are
/// code and stay. An unterminated string keeps the rest of
/// the line.
fn strip_gdscript_comments(line: &str, triple: &mut Option<(char, bool)>) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some((quote, raw)) = *triple {
            if !raw && chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i]);
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if chars[i..].starts_with(&[quote, quote, quote]) {
                out.extend([quote, quote, quote]);
                i += 3;
                *triple = None;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        match chars[i] {
            '#' => break,
            'r' if i + 1 < chars.len()
                && matches!(chars[i + 1], '"' | '\'')
                && (i == 0 || !(chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_')) =>
            {
                // Raw string prefix; the quote is handled
                // next with escapes disabled.
                out.push('r');
                i += 1;
                let quote = chars[i];
                if chars[i..].starts_with(&[quote, quote, quote]) {
                    out.extend([quote, quote, quote]);
                    i += 3;
                    *triple = Some((quote, true));
                } else {
                    out.push(quote);
                    i += 1;
                    while i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                        if chars[i - 1] == quote {
                            break;
                        }
                    }
                }
            }
            '"' | '\'' => {
                let quote = chars[i];
                if chars[i..].starts_with(&[quote, quote, quote]) {
                    out.extend([quote, quote, quote]);
                    i += 3;
                    *triple = Some((quote, false));
                } else {
                    out.push(quote);
                    i += 1;
                    while i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                        if chars[i - 1] == '\\' && i < chars.len() {
                            out.push(chars[i]);
                            i += 1;
                        } else if chars[i - 1] == quote {
                            break;
                        }
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Jinja template state carried across lines: inside a
/// `{# ... #}` comment, inside a `{% raw %}` (or Django
/// `{% verbatim %}`) block whose body is literal text,
/// inside a `{{ ... }}` / `{% ... %}` tag (with the tag
/// text so far, to spot `raw`/`verbatim`), or inside a
/// string within a tag.
#[derive(Default)]
struct JinjaState {
    comment: bool,
    raw: bool,
    tag: Option<char>,
    tag_text: String,
    string: Option<char>,
}

/// Strip Jinja `{# ... #}` comments (including multi-line
/// and whitespace-control `{#- ... -#}`). Markers inside
/// strings within `{{ ... }}` / `{% ... %}` tags and
/// inside `{% raw %}...{% endraw %}` bodies are literal
/// text and kept verbatim. Removing a comment does not
/// insert a space: `a{# c #}b` renders as `ab`.
fn strip_jinja_comments(line: &str, state: &mut JinjaState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if state.comment {
            if chars[i..].starts_with(&['#', '}']) {
                state.comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if state.raw {
            if chars[i..].starts_with(&['{', '%']) {
                if let Some(end) = find_tag_end(&chars, i + 2) {
                    let inner: String = chars[i + 2..end].iter().collect();
                    let word = inner.trim().trim_matches(['-', '+']).trim();
                    if word == "endraw" || word == "endverbatim" {
                        out.extend(&chars[i..end + 2]);
                        i = end + 2;
                        state.raw = false;
                        continue;
                    }
                }
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if let Some(quote) = state.string {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
            } else {
                if chars[i] == quote {
                    state.string = None;
                }
                i += 1;
            }
            continue;
        }
        if let Some(close) = state.tag {
            if matches!(chars[i], '"' | '\'') {
                state.string = Some(chars[i]);
                state.tag_text.push(chars[i]);
                out.push(chars[i]);
                i += 1;
                continue;
            }
            if chars[i..].starts_with(&[close, '}']) {
                out.extend([close, '}']);
                i += 2;
                let word = state
                    .tag_text
                    .trim()
                    .trim_matches(['-', '+'])
                    .trim()
                    .to_string();
                state.tag = None;
                state.tag_text.clear();
                if close == '%' && (word == "raw" || word == "verbatim") {
                    state.raw = true;
                }
                continue;
            }
            state.tag_text.push(chars[i]);
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if chars[i..].starts_with(&['{', '#']) {
            state.comment = true;
            i += 2;
            // Whitespace-control / keep-space markers.
            if i < chars.len() && matches!(chars[i], '-' | '+') {
                i += 1;
            }
            continue;
        }
        if chars[i..].starts_with(&['{', '{']) || chars[i..].starts_with(&['{', '%']) {
            state.tag = Some(if chars[i + 1] == '{' { '}' } else { '%' });
            state.tag_text.clear();
            out.extend([chars[i], chars[i + 1]]);
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Twig template state carried across lines: inside a
/// `{# ... #}` comment, inside a `{% verbatim %}` block
/// whose body is literal text, inside a `{{ ... }}` /
/// `{% ... %}` tag (with the tag text so far, to spot
/// `verbatim`, and hash-literal brace depth), inside a
/// string within a tag, or inside a `#{ ... }`
/// interpolation within a double-quoted string.
#[derive(Default)]
struct TwigState {
    comment: bool,
    verbatim: bool,
    tag: Option<char>,
    tag_text: String,
    tag_braces: usize,
    string: Option<char>,
    interp: usize,
    interp_string: Option<char>,
}

/// Strip Twig `{# ... #}` comments (including multi-line
/// and whitespace-control `{#- ... -#}` / `{#~ ... ~#}`).
/// Markers inside strings within `{{ ... }}` / `{% ... %}`
/// tags (including `#{ ... }` interpolation) and inside
/// `{% verbatim %}...{% endverbatim %}` bodies are literal
/// text and kept verbatim. Removing a comment does not
/// insert a space: `a{# c #}b` renders as `ab`. HTML
/// `<!-- -->` comments render, so they stay.
fn strip_twig_comments(line: &str, state: &mut TwigState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if state.comment {
            if chars[i..].starts_with(&['#', '}']) {
                state.comment = false;
                i += 2;
            } else if (chars[i] == '-' || chars[i] == '~')
                && chars[i + 1..].starts_with(&['#', '}'])
            {
                state.comment = false;
                i += 3;
            } else {
                i += 1;
            }
            continue;
        }
        if state.verbatim {
            if chars[i..].starts_with(&['{', '%']) {
                if let Some(end) = find_tag_end(&chars, i + 2) {
                    let inner: String = chars[i + 2..end].iter().collect();
                    let word = inner.trim().trim_matches(['-', '~']).trim();
                    if word == "endverbatim" || word == "endraw" {
                        out.extend(&chars[i..end + 2]);
                        i = end + 2;
                        state.verbatim = false;
                        continue;
                    }
                }
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if let Some(quote) = state.interp_string {
            out.push(chars[i]);
            if chars[i] == '\\'
                && i + 1 < chars.len()
                && (quote == '"' || matches!(chars[i + 1], '\'' | '\\'))
            {
                out.push(chars[i + 1]);
                i += 2;
            } else {
                if chars[i] == quote {
                    state.interp_string = None;
                }
                i += 1;
            }
            continue;
        }
        if state.interp > 0 {
            out.push(chars[i]);
            match chars[i] {
                '"' | '\'' => state.interp_string = Some(chars[i]),
                '{' => state.interp += 1,
                '}' => state.interp -= 1,
                _ => {}
            }
            i += 1;
            continue;
        }
        if let Some(quote) = state.string {
            if quote == '"' && chars[i..].starts_with(&['#', '{']) {
                out.extend(['#', '{']);
                state.interp = 1;
                i += 2;
                continue;
            }
            out.push(chars[i]);
            if chars[i] == '\\'
                && i + 1 < chars.len()
                && (quote == '"' || matches!(chars[i + 1], '\'' | '\\'))
            {
                out.push(chars[i + 1]);
                i += 2;
            } else {
                if chars[i] == quote {
                    state.string = None;
                }
                i += 1;
            }
            continue;
        }
        if let Some(close) = state.tag {
            if matches!(chars[i], '"' | '\'') {
                state.string = Some(chars[i]);
                state.tag_text.push(chars[i]);
                out.push(chars[i]);
                i += 1;
                continue;
            }
            if chars[i] == '{' {
                state.tag_braces += 1;
            } else if chars[i] == '}' && state.tag_braces > 0 {
                state.tag_braces -= 1;
                state.tag_text.push(chars[i]);
                out.push(chars[i]);
                i += 1;
                continue;
            }
            if chars[i..].starts_with(&[close, '}']) {
                out.extend([close, '}']);
                i += 2;
                let word = state
                    .tag_text
                    .trim()
                    .trim_matches(['-', '~'])
                    .trim()
                    .to_string();
                state.tag = None;
                state.tag_text.clear();
                state.tag_braces = 0;
                if close == '%' && (word == "verbatim" || word == "raw") {
                    state.verbatim = true;
                }
                continue;
            }
            state.tag_text.push(chars[i]);
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if chars[i..].starts_with(&['{', '#']) {
            state.comment = true;
            i += 2;
            // Whitespace-control markers.
            if i < chars.len() && matches!(chars[i], '-' | '~') {
                i += 1;
            }
            continue;
        }
        if chars[i..].starts_with(&['{', '{']) || chars[i..].starts_with(&['{', '%']) {
            state.tag = Some(if chars[i + 1] == '{' { '}' } else { '%' });
            state.tag_text.clear();
            state.tag_braces = 0;
            out.extend([chars[i], chars[i + 1]]);
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Index of the `%}` closing a `{%` tag opened before
/// `start`, or None if the tag does not close on this line.
fn find_tag_end(chars: &[char], start: usize) -> Option<usize> {
    let mut i = start;
    while i + 1 < chars.len() {
        if chars[i] == '%' && chars[i + 1] == '}' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// One frame of Velocity string scanning: a `'...'` /
/// `"..."` string within a directive or reference call, or
/// a `${ ... }` interpolation hole within a double-quoted
/// string scanned as code (nested strings included).
enum VelocityFrame {
    Str(char),
    Hole(usize),
}

/// Velocity (VTL) template state carried across lines:
/// inside a `#* ... *#` block comment, inside an unparsed
/// `#[[ ... ]]#` body whose text is literal, inside a
/// string / interpolation hole, or inside directive /
/// reference-call parentheses, brackets or formal braces
/// (stack of expected closers) where strings may appear.
#[derive(Default)]
struct VelocityState {
    block: bool,
    unparsed: bool,
    frames: Vec<VelocityFrame>,
    code: Vec<char>,
}

/// Strip Velocity `##` line comments and `#* ... *#`
/// (including `#** ... *#`) block comments. Markers inside
/// strings within directives (`#set($x = "##")`, formal
/// `#{set}(...)`, block macros `#@name(...)`), reference
/// calls/indexes (`$foo.bar("##")`, `$foo["##"]`,
/// `${foo.bar("##")}`) and `${ ... }` interpolation holes
/// in double-quoted strings, inside unparsed
/// `#[[ ... ]]#` bodies, and after an escaped `\#` are
/// literal text and kept verbatim. A lone `#` (CSS colour,
/// anchor) is text. Removing a comment does not insert a
/// space: `a#* c *#b` renders as `ab`. HTML `<!-- -->`
/// comments render, so they stay.
fn strip_velocity_comments(line: &str, state: &mut VelocityState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if state.block {
            if chars[i..].starts_with(&['*', '#']) {
                state.block = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if state.unparsed {
            if chars[i..].starts_with(&[']', ']', '#']) {
                out.extend([']', ']', '#']);
                state.unparsed = false;
                i += 3;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        // Inside a string: copy verbatim; a `${` / `$!{`
        // hole in a double-quoted string is scanned as code
        // so a nested string cannot close the outer one.
        if matches!(state.frames.last(), Some(VelocityFrame::Str(_))) {
            let quote = match state.frames.last() {
                Some(VelocityFrame::Str(q)) => *q,
                _ => unreachable!(),
            };
            if quote == '"'
                && (chars[i..].starts_with(&['$', '{']) || chars[i..].starts_with(&['$', '!', '{']))
            {
                let n = if chars[i + 1] == '!' { 3 } else { 2 };
                out.extend(&chars[i..i + n]);
                state.frames.push(VelocityFrame::Hole(1));
                i += n;
                continue;
            }
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if chars[i] == quote {
                state.frames.pop();
            }
            i += 1;
            continue;
        }
        let in_hole = matches!(state.frames.last(), Some(VelocityFrame::Hole(_)));
        if in_hole || !state.code.is_empty() {
            // Directive / reference-call / hole code: strings
            // start here, brackets nest, comments strip.
            if chars[i..].starts_with(&['#', '#']) {
                break;
            }
            if chars[i..].starts_with(&['#', '*']) {
                state.block = true;
                i += 2;
                continue;
            }
            if matches!(chars[i], '"' | '\'') {
                state.frames.push(VelocityFrame::Str(chars[i]));
                out.push(chars[i]);
                i += 1;
                continue;
            }
            if in_hole {
                match chars[i] {
                    '{' => {
                        if let Some(VelocityFrame::Hole(d)) = state.frames.last_mut() {
                            *d += 1;
                        }
                    }
                    '}' => {
                        let done = match state.frames.last_mut() {
                            Some(VelocityFrame::Hole(d)) => {
                                *d -= 1;
                                *d == 0
                            }
                            _ => false,
                        };
                        if done {
                            state.frames.pop();
                        }
                    }
                    _ => {}
                }
                out.push(chars[i]);
                i += 1;
                continue;
            }
            match chars[i] {
                '(' => state.code.push(')'),
                '[' => state.code.push(']'),
                '{' => state.code.push('}'),
                ')' | ']' | '}' if state.code.last() == Some(&chars[i]) => {
                    state.code.pop();
                }
                _ => {}
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        // Template text.
        if chars[i] == '\\' && i + 1 < chars.len() && matches!(chars[i + 1], '#' | '$' | '\\') {
            out.extend([chars[i], chars[i + 1]]);
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&['#', '[', '[']) {
            out.extend(['#', '[', '[']);
            state.unparsed = true;
            i += 3;
            continue;
        }
        if chars[i..].starts_with(&['#', '#']) {
            break;
        }
        if chars[i..].starts_with(&['#', '*']) {
            state.block = true;
            i += 2;
            continue;
        }
        if chars[i] == '#' {
            // Directive / macro call: `#name(`, `#@name(` or
            // formal `#{name}(` enters code context so its
            // argument strings are protected. A bare `#name`
            // or `#` before a space/digit is plain text.
            let mut j = i + 1;
            let mut formal = false;
            if j < chars.len() && chars[j] == '@' {
                j += 1;
            } else if j < chars.len() && chars[j] == '{' {
                formal = true;
                j += 1;
            }
            let name_start = j;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            if j > name_start
                && chars[name_start].is_alphabetic()
                && (!formal || (j < chars.len() && chars[j] == '}'))
            {
                let mut k = if formal { j + 1 } else { j };
                while k < chars.len() && matches!(chars[k], ' ' | '\t') {
                    k += 1;
                }
                if k < chars.len() && chars[k] == '(' {
                    out.extend(&chars[i..=k]);
                    state.code.push(')');
                    i = k + 1;
                    continue;
                }
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if chars[i] == '$' {
            // Reference: `$name`, `$!name`, `${...}`,
            // `$!{...}`; a following call/index enters code
            // context. A lone `$` is plain text.
            let mut j = i + 1;
            if j < chars.len() && chars[j] == '!' {
                j += 1;
            }
            if j < chars.len() && chars[j] == '{' {
                out.extend(&chars[i..=j]);
                state.code.push('}');
                i = j + 1;
                continue;
            }
            let name_start = j;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            if j > name_start && chars[name_start].is_alphabetic() {
                // Property/method chain: `.name` segments.
                loop {
                    if j + 1 < chars.len() && chars[j] == '.' && chars[j + 1].is_alphabetic() {
                        j += 1;
                        while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                            j += 1;
                        }
                    } else {
                        break;
                    }
                }
                if j < chars.len() && matches!(chars[j], '(' | '[') {
                    out.extend(&chars[i..=j]);
                    state.code.push(if chars[j] == '(' { ')' } else { ']' });
                    i = j + 1;
                    continue;
                }
                out.extend(&chars[i..j]);
                i = j;
                continue;
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// One frame of Razor C# string scanning: a string literal
/// (regular, verbatim `@"..."`, interpolated `$"..."`, raw
/// `"""..."""` with its quote count, or a `'x'` char literal)
/// or an interpolation hole `{ ... }` scanned as code.
enum RazorFrame {
    Str {
        verbatim: bool,
        interp: bool,
        raw_quotes: usize,
    },
    Hole {
        depth: usize,
    },
}

/// Razor template state carried across lines: inside an
/// `@* ... *@` comment, inside a C# code block (`@{ ... }`,
/// `@functions { ... }`, directive blocks) or explicit /
/// implicit expression parentheses/brackets, inside a C#
/// string or interpolation hole, inside a C# `/* ... */`
/// comment within code, inside a `<text>...</text>` markup
/// island within code, or awaiting the `{` of a pure-C#
/// `@functions` / `@code` block (other directive blocks
/// contain markup again).
#[derive(Default)]
struct RazorState {
    comment: bool,
    code_braces: usize,
    parens: usize,
    brackets: usize,
    frames: Vec<RazorFrame>,
    block_comment: bool,
    in_text: bool,
    pending_block: bool,
}

impl RazorState {
    fn in_code(&self) -> bool {
        (self.code_braces > 0 || self.parens > 0 || self.brackets > 0) && !self.in_text
    }
}

/// Strip Razor `@* ... *@` comments (including multi-line)
/// and C# `//` / `/* ... */` comments inside code blocks.
/// Markers inside C# strings (regular, verbatim,
/// interpolated, raw) and char literals within `@{ ... }`
/// blocks, `@( ... )` explicit expressions, directive
/// conditions and implicit-expression calls/indexers
/// (`@Html.ActionLink("...")`, `@Model["..."]`) are literal
/// text and kept verbatim, as is an escaped `@@`. Inside
/// `<text>...</text>` and after `@:` the content is markup
/// again, so `@* ... *@` strips there. Removing a comment
/// does not insert a space: `a@* c *@b` renders as `ab`.
/// HTML `<!-- -->` comments render, so they stay.
fn strip_razor_comments(line: &str, state: &mut RazorState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut line_markup = false;
    while i < chars.len() {
        if state.comment {
            if chars[i..].starts_with(&['*', '@']) {
                state.comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if state.block_comment {
            if chars[i..].starts_with(&['*', '/']) {
                state.block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        // Inside a C# string / char literal (top frame).
        if let Some(RazorFrame::Str {
            verbatim,
            interp,
            raw_quotes,
        }) = state.frames.last()
        {
            let (verbatim, interp, raw_quotes) = (*verbatim, *interp, *raw_quotes);
            if raw_quotes > 0 {
                if chars[i] == '"'
                    && chars[i..].iter().take_while(|c| **c == '"').count() >= raw_quotes
                {
                    out.extend(std::iter::repeat_n('"', raw_quotes));
                    i += raw_quotes;
                    state.frames.pop();
                } else {
                    out.push(chars[i]);
                    i += 1;
                }
                continue;
            }
            if interp && chars[i] == '{' {
                if chars[i + 1..].starts_with(&['{']) {
                    out.extend(['{', '{']);
                    i += 2;
                } else {
                    out.push('{');
                    i += 1;
                    state.frames.push(RazorFrame::Hole { depth: 1 });
                }
                continue;
            }
            if interp && chars[i] == '}' && chars[i + 1..].starts_with(&['}']) {
                out.extend(['}', '}']);
                i += 2;
                continue;
            }
            out.push(chars[i]);
            if verbatim {
                if chars[i] == '"' && chars[i + 1..].starts_with(&['"']) {
                    out.push('"');
                    i += 2;
                } else {
                    if chars[i] == '"' {
                        state.frames.pop();
                    }
                    i += 1;
                }
            } else if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
            } else {
                if chars[i] == '"' || chars[i] == '\'' {
                    state.frames.pop();
                }
                i += 1;
            }
            continue;
        }
        let in_hole = matches!(state.frames.last(), Some(RazorFrame::Hole { .. }));
        if (state.in_code() || in_hole) && !line_markup {
            // C# code context.
            if chars[i..].starts_with(&['/', '/']) {
                break;
            }
            if chars[i..].starts_with(&['/', '*']) {
                state.block_comment = true;
                i += 2;
                continue;
            }
            // `@:` line markup inside a code block: the
            // rest of the line is markup again.
            if state.code_braces > 0 && !in_hole && chars[i..].starts_with(&['@', ':']) {
                out.extend(['@', ':']);
                i += 2;
                line_markup = true;
                continue;
            }
            // `<text>` markup island inside a code block.
            if state.code_braces > 0
                && !in_hole
                && chars[i..]
                    .iter()
                    .collect::<String>()
                    .to_ascii_lowercase()
                    .starts_with("<text>")
            {
                out.extend(&chars[i..i + 6]);
                i += 6;
                state.in_text = true;
                continue;
            }
            // String / char literal starts, with prefixes.
            let rest: String = chars[i..].iter().take(4).collect();
            let (prefix, verbatim, interp) = if rest.starts_with("$@\"") || rest.starts_with("@$\"")
            {
                (2, true, true)
            } else if rest.starts_with("@\"") {
                (1, true, false)
            } else if rest.starts_with("$\"") {
                (1, false, true)
            } else if rest.starts_with('"') || rest.starts_with('\'') {
                (0, false, false)
            } else {
                (usize::MAX, false, false)
            };
            if prefix != usize::MAX {
                let quote_at = i + prefix;
                let quotes = chars[quote_at..].iter().take_while(|c| **c == '"').count();
                if chars[quote_at] == '"' && quotes >= 3 {
                    out.extend(&chars[i..quote_at + quotes]);
                    i = quote_at + quotes;
                    state.frames.push(RazorFrame::Str {
                        verbatim: true,
                        interp: false,
                        raw_quotes: quotes,
                    });
                } else {
                    out.extend(&chars[i..=quote_at]);
                    i = quote_at + 1;
                    state.frames.push(RazorFrame::Str {
                        verbatim,
                        interp,
                        raw_quotes: 0,
                    });
                }
                continue;
            }
            match chars[i] {
                '{' => {
                    if let Some(RazorFrame::Hole { depth }) = state.frames.last_mut() {
                        *depth += 1;
                    } else if state.parens == 0 && state.brackets == 0 {
                        state.code_braces += 1;
                    }
                }
                '}' => {
                    if let Some(RazorFrame::Hole { depth }) = state.frames.last_mut() {
                        *depth -= 1;
                        if *depth == 0 {
                            state.frames.pop();
                        }
                    } else if state.parens == 0 && state.brackets == 0 {
                        state.code_braces = state.code_braces.saturating_sub(1);
                    }
                }
                '(' => state.parens += 1,
                ')' => {
                    state.parens = state.parens.saturating_sub(1);
                }
                '[' => state.brackets += 1,
                ']' => state.brackets = state.brackets.saturating_sub(1),
                _ => {}
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        // Markup context (including `<text>` islands and
        // `@:` line markup inside code blocks).
        if state.in_text
            && chars[i..]
                .iter()
                .collect::<String>()
                .to_ascii_lowercase()
                .starts_with("</text>")
        {
            out.extend(&chars[i..i + 7]);
            i += 7;
            state.in_text = false;
            continue;
        }
        if chars[i] == '@' {
            if chars[i + 1..].starts_with(&['@']) {
                out.extend(['@', '@']);
                i += 2;
                continue;
            }
            if chars[i + 1..].starts_with(&['*']) {
                state.comment = true;
                i += 2;
                continue;
            }
            if chars[i + 1..].starts_with(&['{']) {
                out.extend(['@', '{']);
                i += 2;
                state.code_braces += 1;
                state.pending_block = false;
                continue;
            }
            if chars[i + 1..].starts_with(&['(']) {
                out.extend(['@', '(']);
                i += 2;
                state.parens += 1;
                continue;
            }
            if chars[i + 1..].starts_with(&[':']) && state.code_braces > 0 {
                out.extend(['@', ':']);
                i += 2;
                line_markup = true;
                continue;
            }
            // `@ident` directive / implicit expression, with
            // dotted chains and an optional call or indexer.
            let start = i + 1;
            if start < chars.len() && (chars[start].is_ascii_alphabetic() || chars[start] == '_') {
                let mut j = start;
                while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
                let word: String = chars[start..j].iter().collect();
                out.extend(&chars[i..j]);
                i = j;
                if matches!(word.as_str(), "await" | "yield") {
                    // `@await Html.PartialAsync("...")`: the
                    // following expression is code too; let
                    // the next `@`-less ident chain be handled
                    // by falling through with pending state.
                    state.pending_block = false;
                    // Consume spaces and the chained name.
                    let mut k = i;
                    while k < chars.len() && chars[k] == ' ' {
                        k += 1;
                    }
                    if k < chars.len() && (chars[k].is_ascii_alphabetic() || chars[k] == '_') {
                        out.extend(&chars[i..k]);
                        i = k;
                        let mut m = i;
                        while m < chars.len()
                            && (chars[m].is_ascii_alphanumeric()
                                || chars[m] == '_'
                                || chars[m] == '.')
                        {
                            m += 1;
                        }
                        out.extend(&chars[i..m]);
                        i = m;
                        if i < chars.len() && chars[i] == '(' {
                            out.push('(');
                            i += 1;
                            state.parens += 1;
                        } else if i < chars.len() && chars[i] == '[' {
                            out.push('[');
                            i += 1;
                            state.brackets += 1;
                        }
                    }
                    continue;
                }
                // Dotted chain: `.Name` segments stay markup
                // until a call/indexer opens code context.
                loop {
                    if i + 1 < chars.len()
                        && chars[i] == '.'
                        && (chars[i + 1].is_ascii_alphabetic() || chars[i + 1] == '_')
                    {
                        let mut m = i + 1;
                        while m < chars.len()
                            && (chars[m].is_ascii_alphanumeric() || chars[m] == '_')
                        {
                            m += 1;
                        }
                        out.extend(&chars[i..m]);
                        i = m;
                    } else {
                        break;
                    }
                }
                let block_directive = matches!(
                    word.as_str(),
                    "if" | "foreach"
                        | "for"
                        | "while"
                        | "switch"
                        | "lock"
                        | "using"
                        | "catch"
                        | "section"
                        | "functions"
                        | "code"
                        | "try"
                        | "else"
                        | "finally"
                        | "do"
                );
                // Block directives may have a space before
                // the condition: `@if (x) { ... }`. Their
                // block content is markup again, except
                // `@functions` / `@code`, which are pure C#.
                let pure_code = matches!(word.as_str(), "functions" | "code");
                let mut k = i;
                if block_directive {
                    while k < chars.len() && chars[k] == ' ' {
                        k += 1;
                    }
                }
                if k < chars.len() && chars[k] == '(' && (block_directive || k == i) {
                    out.extend(&chars[i..=k]);
                    i = k + 1;
                    state.parens += 1;
                    state.pending_block = pure_code;
                } else if i < chars.len() && chars[i] == '[' {
                    out.push('[');
                    i += 1;
                    state.brackets += 1;
                } else if pure_code {
                    state.pending_block = true;
                }
                continue;
            }
            out.push('@');
            i += 1;
            continue;
        }
        if state.pending_block && state.parens == 0 {
            if chars[i] == '{' {
                out.push('{');
                i += 1;
                state.code_braces += 1;
                state.pending_block = false;
                continue;
            }
            if !chars[i].is_whitespace() {
                state.pending_block = false;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Handlebars/Mustache template state carried across
/// lines: inside a `{{!-- ... --}}` long comment or a
/// `{{! ... }}` short comment, inside a raw block
/// `{{{{name}}}}...{{{{/name}}}}` whose body is literal
/// text, inside a `{{ ... }}` tag, or inside a string
/// within a tag.
#[derive(Default)]
struct HandlebarsState {
    comment: Option<bool>, // Some(true) = long `--}}` form
    raw: Option<String>,
    tag: bool,
    string: Option<char>,
}

/// Strip Handlebars `{{!-- ... --}}` and `{{! ... }}`
/// comments (including multi-line and whitespace-control
/// `{{~!-- ... --~}}` forms; Mustache shares the short
/// form). Markers inside strings within `{{ ... }}` tags,
/// inside raw blocks and after an escaped `\{{` are
/// literal text and kept verbatim. Removing a comment
/// does not insert a space: `a{{! c }}b` renders as `ab`.
/// HTML `<!-- -->` comments render, so they stay.
fn strip_handlebars_comments(line: &str, state: &mut HandlebarsState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some(long) = state.comment {
            if long && chars[i..].starts_with(&['-', '-', '~', '}', '}']) {
                state.comment = None;
                i += 5;
            } else if long && chars[i..].starts_with(&['-', '-', '}', '}']) {
                state.comment = None;
                i += 4;
            } else if !long && chars[i..].starts_with(&['~', '}', '}']) {
                state.comment = None;
                i += 3;
            } else if !long && chars[i..].starts_with(&['}', '}']) {
                state.comment = None;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(name) = state.raw.clone() {
            if chars[i..].starts_with(&['{', '{', '{', '{']) {
                if let Some(end) = find_raw_end(&chars, i + 4) {
                    let inner: String = chars[i + 4..end].iter().collect();
                    let word = inner.trim().trim_matches('~').trim();
                    if word.strip_prefix('/') == Some(name.as_str()) {
                        out.extend(&chars[i..end + 4]);
                        i = end + 4;
                        state.raw = None;
                        continue;
                    }
                }
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if let Some(quote) = state.string {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
            } else {
                if chars[i] == quote {
                    state.string = None;
                }
                i += 1;
            }
            continue;
        }
        if state.tag {
            if matches!(chars[i], '"' | '\'') {
                state.string = Some(chars[i]);
                out.push(chars[i]);
                i += 1;
                continue;
            }
            if chars[i..].starts_with(&['}', '}']) {
                out.extend(['}', '}']);
                i += 2;
                state.tag = false;
                continue;
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        // Escaped mustache: literal text, not a tag.
        if chars[i..].starts_with(&['\\', '{', '{']) {
            out.extend(['\\', '{', '{']);
            i += 3;
            continue;
        }
        // Raw block open: `{{{{name}}}}`.
        if chars[i..].starts_with(&['{', '{', '{', '{']) {
            if let Some(end) = find_raw_end(&chars, i + 4) {
                let inner: String = chars[i + 4..end].iter().collect();
                let word = inner.trim().trim_matches('~').trim().to_string();
                if !word.is_empty() && !word.starts_with('/') {
                    out.extend(&chars[i..end + 4]);
                    i = end + 4;
                    state.raw = Some(word);
                    continue;
                }
            }
        }
        // Comments: `{{!--`, `{{~!--`, `{{!`, `{{~!`.
        let rest = &chars[i..];
        let bang = if rest.starts_with(&['{', '{', '!']) {
            Some(3)
        } else if rest.starts_with(&['{', '{', '~', '!']) {
            Some(4)
        } else {
            None
        };
        if let Some(n) = bang {
            let long = chars[i + n..].starts_with(&['-', '-']);
            state.comment = Some(long);
            i += n + if long { 2 } else { 0 };
            continue;
        }
        if chars[i..].starts_with(&['{', '{']) {
            state.tag = true;
            out.extend(['{', '{']);
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Index of the `}}}}` closing a raw-block tag opened
/// before `start`, or None if it does not close here.
fn find_raw_end(chars: &[char], start: usize) -> Option<usize> {
    let mut i = start;
    while i + 3 < chars.len() {
        if chars[i..].starts_with(&['}', '}', '}', '}']) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Laravel Blade template state carried across lines:
/// inside a `{{-- ... --}}` comment, inside an
/// `@verbatim` / `@php` block whose body is literal,
/// inside a `{{ ... }}` / `{!! ... !!}` echo or a
/// directive's `( ... )` arguments, or inside a string
/// within one of those.
#[derive(Default)]
struct BladeState {
    comment: bool,
    verbatim: Option<&'static str>, // closing directive
    echo_close: Option<&'static str>,
    paren_depth: usize,
    string: Option<char>,
}

/// Strip Blade `{{-- ... --}}` comments (including
/// multi-line). Markers inside strings within echoes
/// (`{{ ... }}`, `{!! ... !!}`) or directive arguments
/// (`@if('...')`), inside `@verbatim` / `@php` bodies,
/// and in escaped echoes (`@{{ ... }}`) / directives
/// (`@@if`) are literal text and kept verbatim.
/// Removing a comment does not insert a space:
/// `a{{-- c --}}b` renders as `ab`. HTML `<!-- -->`
/// comments render, so they stay.
fn strip_blade_comments(line: &str, state: &mut BladeState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if state.comment {
            if chars[i..].starts_with(&['-', '-', '}', '}']) {
                state.comment = false;
                i += 4;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(close) = state.verbatim {
            let pat: Vec<char> = close.chars().collect();
            if chars[i..].starts_with(&pat)
                && chars
                    .get(i + pat.len())
                    .is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == '_'))
            {
                out.extend(&pat);
                i += pat.len();
                state.verbatim = None;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if let Some(quote) = state.string {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
            } else {
                if chars[i] == quote {
                    state.string = None;
                }
                i += 1;
            }
            continue;
        }
        if let Some(close) = state.echo_close {
            let pat: Vec<char> = close.chars().collect();
            if chars[i..].starts_with(&pat) {
                out.extend(&pat);
                i += pat.len();
                state.echo_close = None;
            } else if matches!(chars[i], '"' | '\'') {
                state.string = Some(chars[i]);
                out.push(chars[i]);
                i += 1;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if state.paren_depth > 0 {
            match chars[i] {
                '"' | '\'' => state.string = Some(chars[i]),
                '(' => state.paren_depth += 1,
                ')' => state.paren_depth -= 1,
                _ => {}
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if chars[i..].starts_with(&['{', '{', '-', '-']) {
            state.comment = true;
            i += 4;
            continue;
        }
        // Escaped echo `@{{ ... }}` is literal text.
        if chars[i..].starts_with(&['@', '{', '{']) {
            out.extend(['@', '{', '{']);
            i += 3;
            while i < chars.len() {
                if chars[i..].starts_with(&['}', '}']) {
                    out.extend(['}', '}']);
                    i += 2;
                    break;
                }
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if chars[i..].starts_with(&['{', '!', '!']) {
            state.echo_close = Some("!!}");
            out.extend(['{', '!', '!']);
            i += 3;
            continue;
        }
        if chars[i..].starts_with(&['{', '{', '{']) {
            state.echo_close = Some("}}}");
            out.extend(['{', '{', '{']);
            i += 3;
            continue;
        }
        if chars[i..].starts_with(&['{', '{']) {
            state.echo_close = Some("}}");
            out.extend(['{', '{']);
            i += 2;
            continue;
        }
        if chars[i] == '@' {
            // Directive (or `@@escaped`): read the name.
            let escaped = chars.get(i + 1) == Some(&'@');
            let start = i + if escaped { 2 } else { 1 };
            let mut j = start;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            if j > start {
                let name: String = chars[start..j].iter().collect();
                out.extend(&chars[i..j]);
                i = j;
                if !escaped {
                    match name.as_str() {
                        "verbatim" => state.verbatim = Some("@endverbatim"),
                        // `@php(...)` is a one-liner handled
                        // by the paren path below; a bare
                        // `@php` opens a literal PHP block.
                        "php"
                            if !chars[i..]
                                .iter()
                                .find(|c| **c != ' ' && **c != '\t')
                                .is_some_and(|c| *c == '(') =>
                        {
                            state.verbatim = Some("@endphp");
                        }
                        _ => {}
                    }
                    // Directive arguments: `@if('...')`.
                    let mut k = i;
                    while k < chars.len() && matches!(chars[k], ' ' | '\t') {
                        k += 1;
                    }
                    if state.verbatim.is_none() && k < chars.len() && chars[k] == '(' {
                        out.extend(&chars[i..=k]);
                        i = k + 1;
                        state.paren_depth = 1;
                    }
                }
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// EJS template state carried across lines: inside a
/// `<%# ... %>` comment, inside a `<% ... %>` scriptlet /
/// output tag, or inside a string within one.
#[derive(Default)]
struct EjsState {
    comment: bool,
    in_tag: bool,
    string: Option<char>,
}

/// Strip EJS `<%# ... %>` comments (including multi-line
/// and `- %>` / `_ %>` slurp closers). Markers inside
/// strings within `<% ... %>` / `<%= ... %>` / `<%- ... %>`
/// tags and after a literal `<%%` are literal text and kept
/// verbatim. Removing a comment does not insert a space:
/// `a<%# c %>b` renders as `ab`. HTML `<!-- -->` comments
/// render, so they stay.
fn strip_ejs_comments(line: &str, state: &mut EjsState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if state.comment {
            if chars[i..].starts_with(&['%', '>']) {
                state.comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(quote) = state.string {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
            } else {
                if chars[i] == quote {
                    state.string = None;
                }
                i += 1;
            }
            continue;
        }
        if state.in_tag {
            if chars[i..].starts_with(&['%', '>']) {
                out.extend(['%', '>']);
                i += 2;
                state.in_tag = false;
            } else if matches!(chars[i], '"' | '\'' | '`') {
                state.string = Some(chars[i]);
                out.push(chars[i]);
                i += 1;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if chars[i..].starts_with(&['<', '%', '#']) {
            state.comment = true;
            i += 3;
            continue;
        }
        // `<%%` is a literal `<%`, not a tag open.
        if chars[i..].starts_with(&['<', '%', '%']) {
            out.extend(['<', '%', '%']);
            i += 3;
            continue;
        }
        if chars[i..].starts_with(&['<', '%']) {
            state.in_tag = true;
            out.extend(['<', '%']);
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// ERB template state carried across lines: inside a
/// `<%# ... %>` comment, inside a `<% ... %>` tag, or
/// inside a Ruby string within one.
#[derive(Default)]
struct ErbState {
    comment: bool,
    in_tag: bool,
    string: Option<char>,
}

/// Strip ERB `<%# ... %>` comments (including multi-line
/// and `-%>` trim closers). Markers inside Ruby strings
/// within `<% ... %>` / `<%= ... %>` / `<%- ... %>` tags,
/// after a literal `<%%` or `%%>`, and in a Ruby `#`
/// comment inside a tag are literal text and kept
/// verbatim. Removing a comment does not insert a space:
/// `a<%# c %>b` renders as `ab`. HTML `<!-- -->` comments
/// render, so they stay.
fn strip_erb_comments(line: &str, state: &mut ErbState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if state.comment {
            if chars[i..].starts_with(&['%', '>']) {
                state.comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(quote) = state.string {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
            } else {
                if chars[i] == quote {
                    state.string = None;
                }
                i += 1;
            }
            continue;
        }
        if state.in_tag {
            if chars[i..].starts_with(&['%', '>']) {
                out.extend(['%', '>']);
                i += 2;
                state.in_tag = false;
            } else if chars[i] == '#' {
                // Ruby line comment: copy verbatim so an
                // apostrophe cannot open a string, but a
                // `%>` still closes the tag.
                while i < chars.len() && !chars[i..].starts_with(&['%', '>']) {
                    out.push(chars[i]);
                    i += 1;
                }
            } else if matches!(chars[i], '"' | '\'' | '`') {
                state.string = Some(chars[i]);
                out.push(chars[i]);
                i += 1;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if chars[i..].starts_with(&['<', '%', '#']) {
            state.comment = true;
            i += 3;
            continue;
        }
        // `<%%` and `%%>` are literal `<%` / `%>`.
        if chars[i..].starts_with(&['<', '%', '%']) || chars[i..].starts_with(&['%', '%', '>']) {
            out.extend(&chars[i..i + 3]);
            i += 3;
            continue;
        }
        if chars[i..].starts_with(&['<', '%']) {
            state.in_tag = true;
            out.extend(['<', '%']);
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// JSP template state carried across lines: inside a
/// `<%-- ... --%>` comment, inside a `<% ... %>` scriptlet
/// (or a string / text block / Java comment within one), or
/// inside a `${ ... }` EL expression (or its string).
#[derive(Default)]
struct JspState {
    comment: bool,
    in_tag: bool,
    string: Option<char>,
    text_block: bool,
    block_comment: bool,
    el_depth: usize,
    el_string: Option<char>,
}

/// Strip JSP `<%-- ... --%>` comments (including
/// multi-line). Markers inside strings, text blocks and
/// Java comments within `<% ... %>` scriptlets /
/// `<%= ... %>` expressions / `<%@ ... %>` directives,
/// inside `${ ... }` EL strings, and after a literal
/// `<\%` or `\${` are literal text and kept verbatim.
/// Removing a comment does not insert a space:
/// `a<%-- c --%>b` renders as `ab`. HTML `<!-- -->`
/// comments render, so they stay.
fn strip_jsp_comments(line: &str, state: &mut JspState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if state.comment {
            if chars[i..].starts_with(&['-', '-', '%', '>']) {
                state.comment = false;
                i += 4;
            } else {
                i += 1;
            }
            continue;
        }
        if state.block_comment {
            if chars[i..].starts_with(&['*', '/']) {
                out.extend(['*', '/']);
                i += 2;
                state.block_comment = false;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if state.text_block {
            if chars[i..].starts_with(&['"', '"', '"']) {
                out.extend(['"', '"', '"']);
                i += 3;
                state.text_block = false;
            } else if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i]);
                out.push(chars[i + 1]);
                i += 2;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if let Some(quote) = state.string.or(state.el_string) {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
            } else {
                if chars[i] == quote {
                    state.string = None;
                    state.el_string = None;
                }
                i += 1;
            }
            continue;
        }
        if state.el_depth > 0 {
            match chars[i] {
                '"' | '\'' => state.el_string = Some(chars[i]),
                '{' => state.el_depth += 1,
                '}' => state.el_depth -= 1,
                _ => {}
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if state.in_tag {
            if chars[i..].starts_with(&['%', '>']) {
                out.extend(['%', '>']);
                i += 2;
                state.in_tag = false;
            } else if chars[i..].starts_with(&['"', '"', '"']) {
                out.extend(['"', '"', '"']);
                i += 3;
                state.text_block = true;
            } else if chars[i..].starts_with(&['/', '/']) {
                // Java line comment: copy the rest of the
                // line verbatim so quotes in it cannot
                // open a string.
                out.extend(&chars[i..]);
                break;
            } else if chars[i..].starts_with(&['/', '*']) {
                out.extend(['/', '*']);
                i += 2;
                state.block_comment = true;
            } else if matches!(chars[i], '"' | '\'') {
                state.string = Some(chars[i]);
                out.push(chars[i]);
                i += 1;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if chars[i..].starts_with(&['<', '%', '-', '-']) {
            state.comment = true;
            i += 4;
            continue;
        }
        // `<\%` and `\${` are literal text, not tag opens.
        if chars[i..].starts_with(&['<', '\\', '%']) || chars[i..].starts_with(&['\\', '$', '{']) {
            out.extend(&chars[i..i + 3]);
            i += 3;
            continue;
        }
        if chars[i..].starts_with(&['<', '%']) {
            state.in_tag = true;
            out.extend(['<', '%']);
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&['$', '{']) {
            state.el_depth = 1;
            out.extend(['$', '{']);
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// FreeMarker template state carried across lines: inside
/// a `<#-- ... -->` / `[#-- ... --]` comment, inside a
/// `<#noparse>` body, or a stack of directive /
/// interpolation / string frames.
#[derive(Default)]
struct FreemarkerState {
    comment_close: Option<&'static str>,
    noparse_close: Option<&'static str>,
    stack: Vec<FreemarkerFrame>,
}

enum FreemarkerFrame {
    // Directive / user-directive tag, closed by `>` (angle
    // syntax) or `]` (square-bracket syntax) at depth 0.
    Directive { close: char, depth: usize },
    // `${ ... }` / `#{ ... }` interpolation, brace depth.
    Interp { depth: usize },
    Str { quote: char, raw: bool },
}

fn starts_with_str(chars: &[char], i: usize, pat: &str) -> bool {
    let pat: Vec<char> = pat.chars().collect();
    chars.len() - i >= pat.len() && chars[i..i + pat.len()] == pat[..]
}

/// Strip FreeMarker `<#-- ... -->` and `[#-- ... --]`
/// comments (including multi-line). Markers inside strings
/// within directives (`<#if x == "<#--">`), user directives
/// and `${ ... }` interpolations, and inside
/// `<#noparse>...</#noparse>` bodies, are literal text and
/// kept verbatim. Removing a comment does not insert a
/// space: `a<#-- c -->b` renders as `ab`. HTML
/// `<!-- -->` comments render, so they stay.
fn strip_freemarker_comments(line: &str, state: &mut FreemarkerState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some(close) = state.comment_close {
            if starts_with_str(&chars, i, close) {
                state.comment_close = None;
                i += close.len();
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(close) = state.noparse_close {
            if starts_with_str(&chars, i, close) {
                out.extend(close.chars());
                i += close.len();
                state.noparse_close = None;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        match state.stack.last_mut() {
            Some(FreemarkerFrame::Str { quote, raw }) => {
                let (quote, raw) = (*quote, *raw);
                if !raw && starts_with_str(&chars, i, "${") {
                    out.extend(['$', '{']);
                    i += 2;
                    state.stack.push(FreemarkerFrame::Interp { depth: 1 });
                    continue;
                }
                out.push(chars[i]);
                if !raw && chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(chars[i + 1]);
                    i += 2;
                } else {
                    if chars[i] == quote {
                        state.stack.pop();
                    }
                    i += 1;
                }
                continue;
            }
            Some(FreemarkerFrame::Interp { depth }) => {
                // Raw string `r"..."` / `r'...'`.
                if chars[i] == 'r'
                    && chars.get(i + 1).is_some_and(|c| matches!(c, '"' | '\''))
                    && (i == 0 || !chars[i - 1].is_ascii_alphanumeric() && chars[i - 1] != '_')
                {
                    let quote = chars[i + 1];
                    out.extend(['r', quote]);
                    i += 2;
                    state.stack.push(FreemarkerFrame::Str { quote, raw: true });
                    continue;
                }
                if matches!(chars[i], '"' | '\'') {
                    let quote = chars[i];
                    out.push(quote);
                    i += 1;
                    state.stack.push(FreemarkerFrame::Str { quote, raw: false });
                    continue;
                }
                match chars[i] {
                    '{' => *depth += 1,
                    '}' => {
                        *depth -= 1;
                        if *depth == 0 {
                            state.stack.pop();
                        }
                    }
                    _ => {}
                }
                out.push(chars[i]);
                i += 1;
                continue;
            }
            Some(FreemarkerFrame::Directive { close, depth }) => {
                let close = *close;
                if chars[i] == 'r'
                    && chars.get(i + 1).is_some_and(|c| matches!(c, '"' | '\''))
                    && (i == 0 || !chars[i - 1].is_ascii_alphanumeric() && chars[i - 1] != '_')
                {
                    let quote = chars[i + 1];
                    out.extend(['r', quote]);
                    i += 2;
                    state.stack.push(FreemarkerFrame::Str { quote, raw: true });
                    continue;
                }
                if matches!(chars[i], '"' | '\'') {
                    let quote = chars[i];
                    out.push(quote);
                    i += 1;
                    state.stack.push(FreemarkerFrame::Str { quote, raw: false });
                    continue;
                }
                if starts_with_str(&chars, i, "${") {
                    out.extend(['$', '{']);
                    i += 2;
                    state.stack.push(FreemarkerFrame::Interp { depth: 1 });
                    continue;
                }
                match chars[i] {
                    '(' | '[' | '{' => *depth += 1,
                    ')' | '}' => *depth = depth.saturating_sub(1),
                    ']' if close == ']' && *depth == 0 => {
                        out.push(chars[i]);
                        i += 1;
                        state.stack.pop();
                        continue;
                    }
                    ']' => *depth = depth.saturating_sub(1),
                    '>' if close == '>' && *depth == 0 => {
                        out.push(chars[i]);
                        i += 1;
                        state.stack.pop();
                        continue;
                    }
                    _ => {}
                }
                out.push(chars[i]);
                i += 1;
                continue;
            }
            None => {}
        }
        // Plain template text.
        if starts_with_str(&chars, i, "<#--") {
            state.comment_close = Some("-->");
            i += 4;
            continue;
        }
        if starts_with_str(&chars, i, "[#--") {
            state.comment_close = Some("--]");
            i += 4;
            continue;
        }
        if starts_with_str(&chars, i, "<#noparse>") {
            out.extend("<#noparse>".chars());
            i += "<#noparse>".len();
            state.noparse_close = Some("</#noparse>");
            continue;
        }
        if starts_with_str(&chars, i, "[#noparse]") {
            out.extend("[#noparse]".chars());
            i += "[#noparse]".len();
            state.noparse_close = Some("[/#noparse]");
            continue;
        }
        if starts_with_str(&chars, i, "${") || starts_with_str(&chars, i, "#{") {
            out.extend([chars[i], '{']);
            i += 2;
            state.stack.push(FreemarkerFrame::Interp { depth: 1 });
            continue;
        }
        let directive = ["</#", "<#", "</@", "<@"]
            .iter()
            .find(|pat| starts_with_str(&chars, i, pat))
            .map(|pat| (*pat, '>'))
            .or_else(|| {
                ["[/#", "[#", "[/@", "[@"]
                    .iter()
                    .find(|pat| starts_with_str(&chars, i, pat))
                    .map(|pat| (*pat, ']'))
            });
        if let Some((pat, close)) = directive {
            out.extend(pat.chars());
            i += pat.len();
            state
                .stack
                .push(FreemarkerFrame::Directive { close, depth: 0 });
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Smarty template state carried across lines: inside a
/// `{* ... *}` comment, inside a `{literal}` / `{php}`
/// body whose text is literal, inside a `{ ... }` tag
/// (with its text so far, to spot `literal`/`php`), or
/// inside a string within a tag.
#[derive(Default)]
struct SmartyState {
    comment: bool,
    literal: Option<&'static str>, // closing tag
    tag: bool,
    tag_depth: usize,
    tag_text: String,
    string: Option<char>,
}

/// Strip Smarty `{* ... *}` comments (including
/// multi-line). Markers inside strings within `{ ... }`
/// tags and inside `{literal}...{/literal}` (or legacy
/// `{php}...{/php}`) bodies are literal text and kept
/// verbatim. A `{` followed by whitespace or other
/// non-tag text (CSS/JS braces) is not a Smarty tag.
/// Removing a comment does not insert a space:
/// `a{* c *}b` renders as `ab`. HTML `<!-- -->`
/// comments render, so they stay.
fn strip_smarty_comments(line: &str, state: &mut SmartyState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if state.comment {
            if chars[i..].starts_with(&['*', '}']) {
                state.comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(close) = state.literal {
            let pat: Vec<char> = close.chars().collect();
            if chars[i..].starts_with(&pat) {
                out.extend(&pat);
                i += pat.len();
                state.literal = None;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if let Some(quote) = state.string {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
            } else {
                if chars[i] == quote {
                    state.string = None;
                }
                i += 1;
            }
            continue;
        }
        if state.tag {
            match chars[i] {
                '"' | '\'' => {
                    state.string = Some(chars[i]);
                    state.tag_text.push(chars[i]);
                }
                '{' => {
                    state.tag_depth += 1;
                    state.tag_text.push(chars[i]);
                }
                '}' => {
                    if state.tag_depth > 0 {
                        state.tag_depth -= 1;
                        state.tag_text.push(chars[i]);
                    } else {
                        out.push(chars[i]);
                        i += 1;
                        let word = state.tag_text.trim().to_string();
                        state.tag = false;
                        state.tag_text.clear();
                        if word == "literal" {
                            state.literal = Some("{/literal}");
                        } else if word == "php" {
                            state.literal = Some("{/php}");
                        }
                        continue;
                    }
                }
                _ => state.tag_text.push(chars[i]),
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if chars[i..].starts_with(&['{', '*']) {
            state.comment = true;
            i += 2;
            continue;
        }
        // A Smarty tag starts with `{` directly followed
        // by a variable, name, closing slash, quote or
        // digit; `{ ` (CSS/JS) is literal text.
        if chars[i] == '{'
            && chars.get(i + 1).is_some_and(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '$' | '/' | '#' | '"' | '\'')
            })
        {
            state.tag = true;
            state.tag_depth = 0;
            state.tag_text.clear();
            out.push(chars[i]);
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip a Roc `#` line comment (`##` doc comments too).
/// Markers inside `"..."` strings (backslash escapes,
/// `$(...)` interpolation kept verbatim) and
/// `"""..."""` multi-line strings (verbatim, carried in
/// `triple`) are content.
fn strip_roc_comments(line: &str, triple: &mut bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if *triple {
            if chars[i..].starts_with(&['"', '"', '"']) {
                out.extend(['"', '"', '"']);
                i += 3;
                *triple = false;
            } else {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        match chars[i] {
            '#' => break,
            '"' if chars[i..].starts_with(&['"', '"', '"']) => {
                out.extend(['"', '"', '"']);
                i += 3;
                *triple = true;
            }
            '"' => {
                out.push(chars[i]);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '\\' && i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                    } else if chars[i - 1] == '"' {
                        break;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip a Rebol/Red `;` line comment. Markers inside
/// `"..."` strings and `#"c"` character literals (`^`
/// escapes the next character, so `^"` does not end a
/// string), `{...}` brace strings (nested, may span
/// lines, carried in `brace_depth`), `#{...}` binaries
/// and `<...>` tags are content. An unterminated string
/// keeps the rest of the line.
fn strip_rebol_comments(line: &str, brace_depth: &mut usize) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if *brace_depth > 0 {
            // Brace-string body is verbatim; `^` escapes the
            // next character so `^}` does not close it.
            out.push(chars[i]);
            if chars[i] == '^' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            match chars[i] {
                '{' => *brace_depth += 1,
                '}' => *brace_depth -= 1,
                _ => {}
            }
            i += 1;
            continue;
        }
        match chars[i] {
            ';' => break,
            '{' => {
                *brace_depth = 1;
                out.push(chars[i]);
                i += 1;
            }
            '"' => {
                // Quoted string, or the body of a `#"c"`
                // character literal (same `^` escapes).
                out.push(chars[i]);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '^' && i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                    } else if chars[i - 1] == '"' {
                        break;
                    }
                }
            }
            '<' if chars
                .get(i + 1)
                .is_some_and(|c| c.is_alphabetic() || *c == '/' || *c == '!')
                && chars[i..].contains(&'>') =>
            {
                // A `<...>` tag is one value; a `;` inside
                // it (e.g. an attribute) is content. A bare
                // `<` comparison has no glued letter/`>`.
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '>' {
                        break;
                    }
                }
            }
            _ => {
                out.push(chars[i]);
                i += 1;
            }
        }
    }
    if *brace_depth > 0 {
        // Inside a brace string the line is content,
        // trailing spaces included.
        out.iter().collect()
    } else {
        out.iter().collect::<String>().trim_end().to_string()
    }
}

fn strip_turing_comments(line: &str, block: &mut bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut skip_spaces = false;
    while i < chars.len() {
        if *block {
            if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                *block = false;
                i += 2;
                if out.last().is_none_or(|c| c.is_whitespace()) {
                    skip_spaces = true;
                } else if chars.get(i).is_some_and(|c| !c.is_whitespace()) {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if skip_spaces {
            if chars[i].is_whitespace() {
                i += 1;
                continue;
            }
            skip_spaces = false;
        }
        match chars[i] {
            '%' => break,
            '/' if chars.get(i + 1) == Some(&'*') => {
                *block = true;
                i += 2;
            }
            '"' => {
                out.push('"');
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '\\' && i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                    } else if chars[i - 1] == '"' {
                        break;
                    }
                }
            }
            '\'' if chars.get(i + 2) == Some(&'\'')
                || (chars.get(i + 1) == Some(&'\\') && chars.get(i + 3) == Some(&'\'')) =>
            {
                let end = if chars.get(i + 1) == Some(&'\\') {
                    i + 4
                } else {
                    i + 3
                };
                out.extend_from_slice(&chars[i..end]);
                i = end;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Eiffel multi-line string state: a verbatim string
/// (`"[...]"` or `"{...}"`, carrying its closing bracket)
/// or a basic string continued with a trailing `%`.
#[derive(Clone, Copy, PartialEq)]
enum EiffelString {
    Verbatim(char),
    Basic,
}

/// Strip an Eiffel `--` line comment. Markers inside
/// `"..."` strings are content (`%` escapes the next
/// character, so `%"` does not end the string and `%%`
/// is a literal percent), as are `'x'` / `'%N'` /
/// `'%''` character constants. Verbatim strings
/// (`"[...]"`, `"{...}"`) and `%`-continued basic
/// strings keep their bodies verbatim across lines;
/// `state` carries that. `a - -1` is subtraction, not a
/// comment. An unterminated string keeps the rest.
fn strip_eiffel_comments(line: &str, state: &mut Option<EiffelString>) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    if let Some(EiffelString::Verbatim(close)) = *state {
        // Body is verbatim until the `]"` / `}"` closer;
        // anything after it on the line is code again.
        while i + 1 < chars.len() {
            if chars[i] == close && chars[i + 1] == '"' {
                *state = None;
                i += 2;
                break;
            }
            i += 1;
        }
        if state.is_some() {
            return line.to_string();
        }
    } else if *state == Some(EiffelString::Basic) {
        // Continued basic string: verbatim until an
        // unescaped `"`, then code resumes.
        while i < chars.len() {
            match chars[i] {
                '%' => i += 2,
                '"' => {
                    *state = None;
                    i += 1;
                    break;
                }
                _ => i += 1,
            }
        }
        if state.is_some() {
            return line.to_string();
        }
    }
    while i < chars.len() {
        match chars[i] {
            '"' => {
                // Verbatim opener `"[` / `"{`: the rest of
                // the line is string body.
                if matches!(chars.get(i + 1), Some('[' | '{')) {
                    let open = chars[i + 1];
                    let close = if open == '[' { ']' } else { '}' };
                    // A closer on the same line ends it here.
                    let mut j = i + 2;
                    let mut closed = false;
                    while j + 1 < chars.len() {
                        if chars[j] == close && chars[j + 1] == '"' {
                            closed = true;
                            break;
                        }
                        j += 1;
                    }
                    if closed {
                        i = j + 2;
                        continue;
                    }
                    *state = Some(EiffelString::Verbatim(close));
                    return line.to_string();
                }
                i += 1;
                let mut closed = false;
                while i < chars.len() {
                    match chars[i] {
                        '%' => i += 2,
                        '"' => {
                            i += 1;
                            closed = true;
                            break;
                        }
                        _ => i += 1,
                    }
                }
                if !closed {
                    // Only a trailing `%` legitimately
                    // continues a basic string; either way
                    // keep the rest rather than guess.
                    *state = Some(EiffelString::Basic);
                    return line.to_string();
                }
            }
            '\'' => {
                // Character constant: 'x', '%N', '%'' or
                // '%/65/'. Anything else is left alone.
                let mut j = i + 1;
                if chars.get(j) == Some(&'%') {
                    j += 1;
                    if chars.get(j) == Some(&'/') {
                        j += 1;
                        while j < chars.len() && chars[j].is_ascii_digit() {
                            j += 1;
                        }
                        if chars.get(j) == Some(&'/') {
                            j += 1;
                        }
                    } else if j < chars.len() {
                        j += 1;
                    }
                } else if j < chars.len() {
                    j += 1;
                }
                if chars.get(j) == Some(&'\'') {
                    i = j + 1;
                } else {
                    i += 1;
                }
            }
            '-' if chars.get(i + 1) == Some(&'-') => {
                return chars[..i].iter().collect::<String>().trim_end().to_string();
            }
            _ => i += 1,
        }
    }
    line.to_string()
}

/// Strip an AWK `#` line comment. Markers inside `"..."`
/// strings (backslash escapes) and `/.../` regex literals
/// are content; a `/` after a value is division (`a / b`,
/// `x /= 2`), after an operator/opening/keyword it starts a
/// regex (pattern, `~ /re/`, `sub(/re/, ...)`), and gawk
/// `@/.../` is a typed regex. Character classes in a regex
/// (`/[#]/`, `/[]#]/`) do not end it. An unterminated
/// string/regex keeps the rest of the line.
fn strip_awk_comments(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    // True when the previous token is a value, so `/` divides.
    let mut value = false;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '#' => break,
            '"' => {
                out.push(c);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '\\' && i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                    } else if chars[i - 1] == '"' {
                        break;
                    }
                }
                value = true;
            }
            '/' if !value => {
                // Regex literal until an unescaped `/` outside
                // any `[...]` class.
                out.push(c);
                i += 1;
                let mut class = false;
                let mut first = true;
                while i < chars.len() {
                    let d = chars[i];
                    out.push(d);
                    i += 1;
                    if d == '\\' && i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                        first = false;
                    } else if class {
                        if d == ']' && !first {
                            class = false;
                        } else if d != '^' {
                            first = false;
                        }
                    } else if d == '[' {
                        class = true;
                        first = true;
                    } else if d == '/' {
                        break;
                    }
                }
                value = true;
            }
            '@' if chars.get(i + 1) == Some(&'/') && !value => {
                out.push(c);
                i += 1;
            }
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == ':')
                {
                    i += 1;
                }
                out.extend_from_slice(&chars[start..i]);
                let word: String = chars[start..i].iter().collect();
                value = !matches!(
                    word.as_str(),
                    "BEGIN"
                        | "END"
                        | "BEGINFILE"
                        | "ENDFILE"
                        | "print"
                        | "printf"
                        | "return"
                        | "if"
                        | "else"
                        | "while"
                        | "for"
                        | "do"
                        | "switch"
                        | "case"
                        | "delete"
                        | "getline"
                        | "next"
                        | "nextfile"
                        | "exit"
                        | "in"
                );
            }
            c if c.is_ascii_digit() => {
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '.') {
                    // Stop before a range/concat dot pair is not
                    // AWK syntax; a trailing `.` stays numeric.
                    out.push(chars[i]);
                    i += 1;
                }
                value = true;
            }
            ')' | ']' => {
                out.push(c);
                i += 1;
                value = true;
            }
            '+' | '-' if chars.get(i + 1) == Some(&c) => {
                // Prefix ++/-- expects a value next; postfix
                // follows one. Either way `/` after it in
                // `x++ / y` divides, and `++x / y` is handled
                // once x sets value.
                out.extend_from_slice(&chars[i..i + 2]);
                i += 2;
            }
            c if c.is_whitespace() => {
                out.push(c);
                i += 1;
            }
            _ => {
                out.push(c);
                i += 1;
                value = false;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip a q (kdb+) `/` line comment. A `/` only starts a
/// comment when preceded by a blank or at line start;
/// glued to a value it is the over iterator (`+/x`,
/// `f/:x`) and inside a file symbol (`` `:a/b ``) it is a
/// path separator, so those stay. Markers inside
/// `"..."` strings (backslash escapes) are content. An
/// unterminated string keeps the rest of the line.
fn strip_q_comments(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '/' if i == 0 || chars[i - 1].is_whitespace() => break,
            '"' => {
                out.push(chars[i]);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '\\' && i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                    } else if chars[i - 1] == '"' {
                        break;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// SAS scanning state carried across lines.
#[derive(Default)]
struct SasState {
    /// Inside a `/* ... */` block comment.
    block: bool,
    /// Inside a `* ... ;` / `%* ... ;` statement comment.
    stmt_comment: bool,
    /// Inside a `'...'` / `"..."` string (doubled quote escapes).
    string: Option<char>,
    /// Next token starts a statement, so `*` opens a comment
    /// rather than meaning multiplication.
    at_start: bool,
    /// Inside DATALINES/CARDS data: `Some(true)` for the `4`
    /// forms, whose data ends at a `;;;;` line instead of `;`.
    data: Option<bool>,
}

/// Strip SAS comments from one line: `* ... ;` and macro
/// `%* ... ;` statement comments (only where a statement can
/// start, so `z = a * b;` and a continuation line starting
/// with `* b;` keep their multiplication) and `/* ... */`
/// block comments, both possibly spanning lines. Markers
/// inside `'...'`/`"...` strings (doubled quote is an escaped
/// quote, strings may span lines) are content, as is
/// everything in a DATALINES/CARDS data block. Removing a
/// comment must not glue tokens together.
fn strip_sas_comments(line: &str, st: &mut SasState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut skip_spaces = false;
    while i < chars.len() {
        let c = chars[i];
        if st.block {
            if c == '*' && chars.get(i + 1) == Some(&'/') {
                st.block = false;
                i += 2;
                // Keep tokens either side apart, without doubling
                // a space that is already there.
                if out.last().is_some_and(|p| !p.is_whitespace())
                    && chars.get(i).is_some_and(|n| !n.is_whitespace())
                {
                    out.push(' ');
                }
                if out.iter().all(|p| p.is_whitespace()) {
                    out.clear();
                    skip_spaces = true;
                }
            } else {
                i += 1;
            }
            continue;
        }
        if st.stmt_comment {
            i += 1;
            if c == ';' {
                st.stmt_comment = false;
                st.at_start = true;
                skip_spaces = true;
            }
            continue;
        }
        if let Some(q) = st.string {
            out.push(c);
            i += 1;
            if c == q {
                if chars.get(i) == Some(&q) {
                    out.push(q);
                    i += 1;
                } else {
                    st.string = None;
                }
            }
            continue;
        }
        if skip_spaces && c.is_whitespace() {
            i += 1;
            continue;
        }
        skip_spaces = false;
        if c == '/' && chars.get(i + 1) == Some(&'*') {
            while out.last().is_some_and(|p| p.is_whitespace()) {
                out.pop();
            }
            st.block = true;
            i += 2;
            continue;
        }
        let macro_comment = c == '%' && chars.get(i + 1) == Some(&'*') && st.at_start;
        if (c == '*' && st.at_start) || macro_comment {
            // Drop the space before the comment too, so removing
            // it leaves no double space behind.
            while out.last().is_some_and(|p| p.is_whitespace()) {
                out.pop();
            }
            st.stmt_comment = true;
            i += if macro_comment { 2 } else { 1 };
            continue;
        }
        if c == '\'' || c == '"' {
            st.string = Some(c);
            st.at_start = false;
            out.push(c);
            i += 1;
            continue;
        }
        if c == ';' {
            // A DATALINES/CARDS statement switches the following
            // lines to verbatim data.
            let stmt: String = out.iter().collect();
            let word = stmt
                .rsplit(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            match word.as_str() {
                "datalines" | "cards" => st.data = Some(false),
                "datalines4" | "cards4" => st.data = Some(true),
                _ => {}
            }
            st.at_start = true;
        } else if !c.is_whitespace() {
            st.at_start = false;
        }
        out.push(c);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip Stata comments from one line: a `*` as the first
/// non-blank character comments out the line (unless the
/// previous line ended in a `///` continuation, where a
/// leading `*` is multiplication), `//` comments out the
/// rest of the line, and `/* ... */` blocks (which nest in
/// Stata, and may span lines; `block` carries the depth) are
/// dropped. A `///` continuation keeps its marker but drops
/// the comment text after it, so the joined command stays
/// joined; `continued` records it for the next line. Markers
/// inside `"..."` strings, compound-quoted `` `"..."' ``
/// strings (which nest) and `` `name' `` macro references
/// are content. Removing a block must not glue tokens.
fn strip_stata_comments(line: &str, block: &mut usize, continued: &mut bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let was_continued = *continued;
    *continued = false;
    // Leading `*` line comment (not inside a block comment,
    // and not a multiplication on a `///` continuation line).
    if *block == 0 && !was_continued {
        let first = chars.iter().position(|c| !c.is_whitespace());
        if let Some(f) = first {
            if chars[f] == '*' {
                return String::new();
            }
        }
    }
    let mut skip_spaces = false;
    while i < chars.len() {
        let c = chars[i];
        if *block > 0 {
            if c == '/' && chars.get(i + 1) == Some(&'*') {
                *block += 1;
                i += 2;
            } else if c == '*' && chars.get(i + 1) == Some(&'/') {
                *block -= 1;
                i += 2;
                if *block == 0 {
                    if out.iter().all(|p| p.is_whitespace()) {
                        out.clear();
                        skip_spaces = true;
                    } else if out.last().is_some_and(|p| !p.is_whitespace())
                        && chars.get(i).is_some_and(|n| !n.is_whitespace())
                    {
                        out.push(' ');
                    }
                }
            } else {
                i += 1;
            }
            continue;
        }
        if skip_spaces && c.is_whitespace() {
            i += 1;
            continue;
        }
        skip_spaces = false;
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            if chars.get(i + 2) == Some(&'/') {
                // `///` continuation: keep the marker, drop the
                // comment text, join the next line.
                while out.last().is_some_and(|p| p.is_whitespace()) {
                    out.pop();
                }
                if !out.is_empty() {
                    out.push(' ');
                }
                out.extend(['/', '/', '/']);
                *continued = true;
            } else {
                while out.last().is_some_and(|p| p.is_whitespace()) {
                    out.pop();
                }
            }
            break;
        }
        if c == '/' && chars.get(i + 1) == Some(&'*') {
            while out.last().is_some_and(|p| p.is_whitespace()) {
                out.pop();
            }
            *block = 1;
            i += 2;
            continue;
        }
        if c == '`' && chars.get(i + 1) == Some(&'"') {
            // Compound-quoted string `" ... "' (nests).
            let mut depth = 0usize;
            while i < chars.len() {
                if chars[i] == '`' && chars.get(i + 1) == Some(&'"') {
                    depth += 1;
                    out.extend(['`', '"']);
                    i += 2;
                } else if chars[i] == '"' && chars.get(i + 1) == Some(&'\'') {
                    depth -= 1;
                    out.extend(['"', '\'']);
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            continue;
        }
        if c == '`' {
            // Macro reference `name' : copy to the closing tick.
            out.push(c);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                i += 1;
                if chars[i - 1] == '\'' {
                    break;
                }
            }
            continue;
        }
        if c == '"' {
            out.push(c);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                i += 1;
                if chars[i - 1] == '"' {
                    break;
                }
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip Forth comments from one line: a standalone `\` token
/// comments out the rest of the line and a standalone `(`
/// token starts a comment ending at the next `)` (which may be
/// on a later line; `in_comment` carries that state). Glued
/// forms (`(foo)`, `a\b`) are ordinary word names and stay.
/// Markers inside string-parsing words (`." ... "`, `S" ... "`,
/// `C" ... "`, `ABORT" ... "`, escaped `S\" ... "`) are
/// content, as is the token after `CHAR`/`[CHAR]`/`'`/`[']`/
/// `POSTPONE` (`CHAR (` is a character literal, not a comment).
/// Removing a comment must not glue tokens together.
fn strip_forth_comments(line: &str, in_comment: &mut bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut skip_spaces = false;
    // Copy the token starting at `i` (and any string it parses)
    // verbatim, advancing `i` past it.
    while i < chars.len() {
        if *in_comment {
            if chars[i] == ')' {
                *in_comment = false;
                i += 1;
                if out.iter().all(|c| c.is_whitespace()) {
                    // Comment led the line: drop the space after it.
                    out.clear();
                    skip_spaces = true;
                } else if out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if skip_spaces && chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        skip_spaces = false;
        if chars[i].is_whitespace() {
            // Collapse a space run left around a removed comment.
            if !(chars[i] == ' '
                && out.last() == Some(&' ')
                && out.iter().any(|c| !c.is_whitespace()))
            {
                out.push(chars[i]);
            }
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        let token: String = chars[start..i].iter().collect();
        let upper = token.to_ascii_uppercase();
        if token == "\\" {
            break;
        }
        if token == "(" {
            *in_comment = true;
            continue;
        }
        out.extend(chars[start..i].iter());
        if matches!(upper.as_str(), "CHAR" | "[CHAR]" | "'" | "[']" | "POSTPONE") {
            // The next token is a name/character, not code: copy
            // the gap and that token without interpreting it.
            while i < chars.len() && chars[i].is_whitespace() {
                out.push(chars[i]);
                i += 1;
            }
            while i < chars.len() && !chars[i].is_whitespace() {
                out.push(chars[i]);
                i += 1;
            }
        } else if token.len() > 1
            && token.ends_with('"')
            && token[..token.len() - 1]
                .chars()
                .all(|c| c.is_ascii_alphabetic() || c == '.' || c == '\\')
        {
            // String-parsing word: content runs to the next `"`.
            // `S\"` honours backslash escapes (`\"` is content).
            let escaped = upper == "S\\\"";
            while i < chars.len() {
                out.push(chars[i]);
                if escaped && chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                let closed = chars[i] == '"';
                i += 1;
                if closed {
                    break;
                }
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip `;` line comments and nested `#| ... |#` block comments
/// from a Lisp-family line (Common Lisp / Emacs Lisp / Scheme /
/// Racket / Clojure), keeping `;` inside strings (which may span
/// lines; `in_string` carries that state, body verbatim), char
/// literals (`#\;`, Clojure `\;`), `|bar symbols|` and Clojure
/// regex literals (`#"..."`). Clojure has no `#| |#` blocks or
/// bar symbols. Removing a block must not glue tokens together.
/// Anything unterminated keeps the rest of the line.
fn strip_lisp_comments(
    line: &str,
    block_depth: &mut usize,
    in_string: &mut bool,
    clojure: bool,
) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut skip_spaces = false;
    if *in_string {
        // String body is content verbatim until the closing quote.
        while i < chars.len() {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
            } else if chars[i] == '"' {
                *in_string = false;
                i += 1;
                break;
            } else {
                i += 1;
            }
        }
        if *in_string {
            return out.iter().collect();
        }
    }
    while i < chars.len() {
        if *block_depth > 0 {
            if chars[i] == '#' && chars.get(i + 1) == Some(&'|') {
                *block_depth += 1;
                i += 2;
            } else if chars[i] == '|' && chars.get(i + 1) == Some(&'#') {
                *block_depth -= 1;
                i += 2;
                if *block_depth == 0 {
                    if out.iter().all(|c| c.is_whitespace()) {
                        // Block led the line: keep any indent, but
                        // not the space after the block.
                        skip_spaces = true;
                    } else if out.last().is_some_and(|c| !c.is_whitespace())
                        && chars.get(i).is_some_and(|c| !c.is_whitespace())
                    {
                        out.push(' ');
                    }
                }
            } else {
                i += 1;
            }
            continue;
        }
        if skip_spaces {
            if chars[i].is_whitespace() {
                i += 1;
                continue;
            }
            skip_spaces = false;
        }
        match chars[i] {
            ';' => break,
            '"' => {
                out.push('"');
                i += 1;
                let mut closed = false;
                while i < chars.len() {
                    out.push(chars[i]);
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        out.push(chars[i + 1]);
                        i += 2;
                    } else if chars[i] == '"' {
                        i += 1;
                        closed = true;
                        break;
                    } else {
                        i += 1;
                    }
                }
                if !closed {
                    *in_string = true;
                }
            }
            '#' if !clojure && chars.get(i + 1) == Some(&'|') => {
                *block_depth = 1;
                i += 2;
            }
            '#' if !clojure && chars.get(i + 1) == Some(&'\\') => {
                // Char literal: #\; #\space #\a — the char and
                // any name after it are content, never a comment.
                out.extend_from_slice(&chars[i..(i + 2).min(chars.len())]);
                i += 2;
                if i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    while i < chars.len() && chars[i].is_alphanumeric() {
                        out.push(chars[i]);
                        i += 1;
                    }
                }
            }
            '\\' if clojure => {
                // Clojure char literal: \; \space \u0041.
                out.push('\\');
                i += 1;
                if i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    while i < chars.len() && chars[i].is_alphanumeric() {
                        out.push(chars[i]);
                        i += 1;
                    }
                }
            }
            '|' if !clojure => {
                out.push('|');
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        out.push(chars[i + 1]);
                        i += 2;
                    } else if chars[i] == '|' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip Pascal `{ ... }`, `(* ... *)` and `//` comments from a
/// line, keeping markers inside `'...'` strings (`''` is an
/// escaped quote; strings do not span lines) and keeping compiler
/// directives (`{$IFDEF ...}`, `(*$R ...*)`) verbatim, since they
/// change what compiles. `block` carries an unterminated block
/// across lines (`Some(true)` = brace, `Some(false)` = paren-star;
/// Pascal comments do not nest). Removing a block must not glue
/// tokens together. Anything unterminated keeps the rest.
fn strip_pascal_comments(line: &str, block: &mut Option<bool>) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut skip_spaces = false;
    while i < chars.len() {
        if let Some(brace) = *block {
            let closes = if brace {
                chars[i] == '}'
            } else {
                chars[i] == '*' && chars.get(i + 1) == Some(&')')
            };
            if closes {
                i += if brace { 1 } else { 2 };
                *block = None;
                if out.iter().all(|c| c.is_whitespace()) {
                    skip_spaces = true;
                } else if out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if skip_spaces {
            if chars[i].is_whitespace() {
                i += 1;
                continue;
            }
            skip_spaces = false;
        }
        let directive = (chars[i] == '{' && chars.get(i + 1) == Some(&'$'))
            || (chars[i] == '('
                && chars.get(i + 1) == Some(&'*')
                && chars.get(i + 2) == Some(&'$'));
        if directive {
            // Compiler directive: keep through its closer verbatim.
            let brace = chars[i] == '{';
            while i < chars.len() {
                let closes = if brace {
                    chars[i] == '}'
                } else {
                    chars[i] == '*' && chars.get(i + 1) == Some(&')')
                };
                out.push(chars[i]);
                i += 1;
                if closes {
                    if !brace {
                        out.push(')');
                        i += 1;
                    }
                    break;
                }
            }
            continue;
        }
        match chars[i] {
            '{' => {
                *block = Some(true);
                i += 1;
            }
            '(' if chars.get(i + 1) == Some(&'*') => {
                *block = Some(false);
                i += 2;
            }
            '/' if chars.get(i + 1) == Some(&'/') => break,
            '\'' => {
                out.push('\'');
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '\'' {
                        if chars.get(i) == Some(&'\'') {
                            out.push('\'');
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip Fortran `!` comments from a line, keeping `!` inside
/// `'...'` and `"..."` strings (doubled quote is an escaped
/// quote; strings do not span lines without a continuation).
/// `!$omp`/`!$acc` sentinel directives change what compiles, so
/// a line whose first non-space characters are `!$` is kept
/// verbatim. `/=` and other operators are untouched.
fn strip_fortran_comments(line: &str) -> String {
    if line.trim_start().starts_with("!$") {
        return line.trim_end().to_string();
    }
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '!' => break,
            q @ ('\'' | '"') => {
                out.push(q);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == q {
                        if chars.get(i) == Some(&q) {
                            out.push(q);
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip MATLAB `%` comments from a line, keeping `%` inside
/// `'...'` char vectors and `"..."` strings (doubled quote is an
/// escaped quote). A `'` after a value (name, number, `)`, `]`,
/// `}`, `.`) is the transpose operator, not a string opener, so
/// `x = a' % tail` still drops the comment. Block comments use
/// `%{` / `%}` alone on their lines (MATLAB's rule) and nest;
/// `block` tracks the depth across lines.
fn strip_matlab_comments(line: &str, block: &mut usize) -> String {
    let trimmed = line.trim();
    if *block > 0 {
        if trimmed == "%{" {
            *block += 1;
        } else if trimmed == "%}" {
            *block -= 1;
        }
        return String::new();
    }
    if trimmed == "%{" {
        *block = 1;
        return String::new();
    }
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '%' => break,
            q @ ('\'' | '"') => {
                let transpose = q == '\''
                    && out
                        .iter()
                        .rev()
                        .find(|c| !c.is_whitespace())
                        .is_some_and(|c| {
                            c.is_alphanumeric() || matches!(c, '_' | ')' | ']' | '}' | '.')
                        });
                out.push(q);
                i += 1;
                if !transpose {
                    while i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                        if chars[i - 1] == q {
                            if chars.get(i) == Some(&q) {
                                out.push(q);
                                i += 1;
                            } else {
                                break;
                            }
                        }
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip GNU Octave `%`/`#` comments from a line. Like MATLAB,
/// markers inside `'...'` char vectors (doubled quote escape)
/// are content and a `'` after a value is transpose; unlike
/// MATLAB, `"..."` strings use backslash escapes, so
/// `"keep \" # this"` stays whole. Block comments `%{ ... %}`
/// and `#{ ... #}` alone on their lines nest (same marker);
/// `block` tracks the marker and depth across lines.
fn strip_octave_comments(line: &str, block: &mut Option<(char, usize)>) -> String {
    let trimmed = line.trim();
    if let Some((marker, depth)) = block {
        if trimmed == format!("{marker}{{") {
            *depth += 1;
        } else if trimmed == format!("{marker}}}") {
            *depth -= 1;
            if *depth == 0 {
                *block = None;
            }
        }
        return String::new();
    }
    if trimmed == "%{" || trimmed == "#{" {
        *block = Some((trimmed.chars().next().unwrap(), 1));
        return String::new();
    }
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '%' | '#' => break,
            q @ ('\'' | '"') => {
                let transpose = q == '\''
                    && out
                        .iter()
                        .rev()
                        .find(|c| !c.is_whitespace())
                        .is_some_and(|c| {
                            c.is_alphanumeric() || matches!(c, '_' | ')' | ']' | '}' | '.')
                        });
                out.push(q);
                i += 1;
                if !transpose {
                    while i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                        if q == '"' && chars[i - 1] == '\\' && i < chars.len() {
                            out.push(chars[i]);
                            i += 1;
                        } else if chars[i - 1] == q {
                            if q == '\'' && chars.get(i) == Some(&q) {
                                out.push(q);
                                i += 1;
                            } else {
                                break;
                            }
                        }
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip a TeX/LaTeX `%` comment from a line. `\%` is a literal
/// percent (a backslash escapes the next character, so `\\%` is a
/// line break followed by a comment), and `%` inside `\verb|...|`,
/// `\lstinline|...|` and `\url{...}`/`\path{...}` is content.
fn strip_tex_line(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '%' => break,
            '\\' => {
                let start = i;
                i += 1;
                let word_start = i;
                while i < chars.len() && chars[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let word: String = chars[word_start..i].iter().collect();
                if word == "verb" || word == "lstinline" {
                    if chars.get(i) == Some(&'*') {
                        i += 1;
                    }
                    if word == "lstinline" && chars.get(i) == Some(&'[') {
                        while i < chars.len() && chars[i] != ']' {
                            i += 1;
                        }
                        i = (i + 1).min(chars.len());
                    }
                    match chars.get(i) {
                        Some(&'{') if word == "lstinline" => {
                            let mut depth = 0usize;
                            while i < chars.len() {
                                match chars[i] {
                                    '{' => depth += 1,
                                    '}' => {
                                        depth -= 1;
                                        i += 1;
                                        if depth == 0 {
                                            break;
                                        }
                                        continue;
                                    }
                                    _ => {}
                                }
                                i += 1;
                            }
                        }
                        Some(&delim) => {
                            i += 1;
                            while i < chars.len() && chars[i] != delim {
                                i += 1;
                            }
                            i = (i + 1).min(chars.len());
                        }
                        None => {}
                    }
                    out.extend(&chars[start..i]);
                } else if (word == "url" || word == "path") && chars.get(i) == Some(&'{') {
                    let mut depth = 0usize;
                    while i < chars.len() {
                        match chars[i] {
                            '\\' => i += 1,
                            '{' => depth += 1,
                            '}' => {
                                depth -= 1;
                                i += 1;
                                if depth == 0 {
                                    break;
                                }
                                continue;
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                    out.extend(&chars[start..i]);
                } else {
                    // Escape pair (or a command name): copy as-is.
                    // For a bare escape like `\%` this keeps the
                    // percent; `\\` is consumed whole so a `%`
                    // after it still starts a comment.
                    out.extend(&chars[start..i]);
                    if word.is_empty() && i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// Strip a Zig `//` comment from a line, keeping `//` inside
/// `"..."` strings, `'x'` character literals and `@"..."`
/// quoted identifiers (backslash escapes), and keeping a
/// `\\` multiline-string segment verbatim to end of line:
/// in Zig each multiline-string line starts (after indent)
/// with `\\` and the rest is literal text, so a `//` there
/// is content, not a comment. Zig has no block comments.
/// Batch (cmd.exe) comment state across lines: a line
/// ending in an odd number of carets joins the next line,
/// so a trailing `REM ... ^` comment swallows it, while a
/// trailing code caret makes it a verbatim continuation.
#[derive(Default)]
struct BatchState {
    swallow: bool,
    continued: bool,
}

struct BatchComment {
    prefix: String,
    suffix: String,
    needs_rem: bool,
}

/// If a batch segment (between `&`/`|` separators) is a
/// comment, return what must survive it. `REM` counts only
/// at command position (segment start, after `(`/`)`,
/// `else` or `do`, optional `@`), so `echo REM keep` and
/// `REMARK` stay; `::` is a label-comment, while a real
/// `:label` (a `goto` target) stays. A `)` after the
/// comment text closes a block and survives as the suffix;
/// an unquoted redirection keeps the whole segment, since
/// cmd still processes redirections on `REM` lines.
fn batch_segment_comment(seg: &str) -> Option<BatchComment> {
    let chars: Vec<char> = seg.chars().collect();
    let mut i = 0;
    let mut needs_rem = false;
    let skip_ws = |chars: &Vec<char>, mut i: usize| {
        while i < chars.len() && matches!(chars[i], ' ' | '\t') {
            i += 1;
        }
        i
    };
    i = skip_ws(&chars, i);
    // `for %%i in (*) do REM ...`: the comment command
    // follows the loop's `do`, not the segment start.
    // (`echo do REM keep` must not match, so only a
    // segment starting with `for` is scanned, and only a
    // `do` directly followed by the comment counts.)
    {
        let head: String = chars[i..]
            .iter()
            .take(4)
            .collect::<String>()
            .to_ascii_lowercase();
        if head.starts_with("for") && matches!(chars.get(i + 3), Some(' ' | '\t' | '/')) {
            let mut j = i + 3;
            while j < chars.len() {
                let word: String = chars[j..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .collect::<String>()
                    .to_ascii_lowercase();
                if word == "do" {
                    let after = skip_ws(&chars, j + 2);
                    let after_paren = if chars.get(after) == Some(&'(') {
                        skip_ws(&chars, after + 1)
                    } else {
                        after
                    };
                    let rest: String = chars[after_paren..]
                        .iter()
                        .collect::<String>()
                        .to_ascii_lowercase();
                    if rest.starts_with("::")
                        || (rest.starts_with("rem")
                            && rest[3..]
                                .chars()
                                .next()
                                .is_none_or(|c| matches!(c, ' ' | '\t' | ';' | ',' | '=' | ')')))
                    {
                        i = j;
                        break;
                    }
                }
                j += if word.is_empty() { 1 } else { word.len() };
            }
        }
    }
    loop {
        if i < chars.len() && chars[i] == '(' {
            needs_rem = true;
            i = skip_ws(&chars, i + 1);
            continue;
        }
        if i < chars.len() && chars[i] == ')' {
            i = skip_ws(&chars, i + 1);
            continue;
        }
        let word: String = chars[i..]
            .iter()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect::<String>()
            .to_ascii_lowercase();
        if (word == "else" || word == "do")
            && chars
                .get(i + word.len())
                .is_none_or(|c| matches!(c, ' ' | '\t' | '('))
        {
            needs_rem = true;
            i = skip_ws(&chars, i + word.len());
            continue;
        }
        break;
    }
    let prefix: String = chars[..i].iter().collect();
    if i < chars.len() && chars[i] == '@' {
        i += 1;
    }
    let rest: String = chars[i..].iter().collect();
    let lower = rest.to_ascii_lowercase();
    let comment_len = if lower.starts_with("::") {
        2
    } else if lower.starts_with("rem")
        && rest[3..]
            .chars()
            .next()
            .is_none_or(|c| matches!(c, ' ' | '\t' | ';' | ',' | '=' | ')'))
    {
        3
    } else {
        return None;
    };
    // Scan the comment text for a block-closing `)` suffix
    // or a redirection cmd would still process.
    let text: Vec<char> = rest[comment_len..].chars().collect();
    let mut in_quote = false;
    let mut j = 0;
    while j < text.len() {
        match text[j] {
            '^' if !in_quote => j += 1,
            '"' => in_quote = !in_quote,
            '>' | '<' if !in_quote => return None,
            ')' if !in_quote => {
                return Some(BatchComment {
                    prefix,
                    suffix: text[j..].iter().collect(),
                    needs_rem,
                });
            }
            _ => {}
        }
        j += 1;
    }
    Some(BatchComment {
        prefix,
        suffix: String::new(),
        needs_rem,
    })
}

fn strip_batch_comments(line: &str, state: &mut BatchState) -> String {
    let ends_caret = line
        .trim_end()
        .chars()
        .rev()
        .take_while(|c| *c == '^')
        .count()
        % 2
        == 1;
    if state.swallow {
        state.swallow = ends_caret;
        return String::new();
    }
    if state.continued {
        state.continued = ends_caret;
        return line.to_string();
    }
    // Split into segments on unquoted, unescaped `&`/`|`
    // separators (`^&` is echo text, `2>&1` is redirection,
    // and a separator inside quotes is text).
    let chars: Vec<char> = line.chars().collect();
    let mut segments: Vec<(String, String)> = Vec::new();
    let mut cur: Vec<char> = Vec::new();
    let mut in_quote = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '^' && !in_quote && i + 1 < chars.len() {
            cur.push(c);
            cur.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '"' {
            in_quote = !in_quote;
            cur.push(c);
            i += 1;
            continue;
        }
        if !in_quote && matches!(c, '&' | '|') && !matches!(cur.last(), Some('>' | '<')) {
            let sep_len = if chars.get(i + 1) == Some(&c) { 2 } else { 1 };
            segments.push((cur.iter().collect(), chars[i..i + sep_len].iter().collect()));
            cur = Vec::new();
            i += sep_len;
            continue;
        }
        cur.push(c);
        i += 1;
    }
    segments.push((cur.iter().collect(), String::new()));

    let comments: Vec<Option<BatchComment>> = segments
        .iter()
        .map(|(seg, _)| batch_segment_comment(seg))
        .collect();
    let last_is_comment = comments.last().is_some_and(|c| c.is_some());
    if comments.iter().all(|c| c.is_none()) {
        state.continued = ends_caret;
        return line.to_string();
    }
    // A comment ending in a caret joins (and so swallows)
    // the next line, unless a block suffix/prefix means the
    // joined line still carries structure.
    if ends_caret && last_is_comment {
        let last = comments.last().unwrap().as_ref().unwrap();
        if last.suffix.is_empty() && !last.prefix.contains('(') {
            state.swallow = true;
        } else if last.prefix.contains('(') && last.suffix.is_empty() {
            state.continued = true;
            return line.to_string();
        } else {
            state.continued = true;
        }
    } else {
        state.continued = ends_caret;
    }

    let replacement = |c: &BatchComment| -> String {
        if c.needs_rem {
            // `( REM )` / `else REM` / `do REM`: dropping the
            // comment outright would leave a dangling block
            // or keyword, so keep a bare `REM`.
            let mut out = format!("{} REM", c.prefix.trim_end());
            if !c.suffix.is_empty() {
                out.push(' ');
                out.push_str(c.suffix.trim_start());
            }
            out.trim_start().to_string()
        } else {
            format!("{}{}", c.prefix.trim(), c.suffix.trim())
        }
    };
    // Drop leading/trailing comment segments together with
    // one adjacent separator (dropping only the segment
    // would leave `& &`, a syntax error). A middle comment
    // is kept verbatim unless a bare `REM` replaces it,
    // since removing it could change `&&`/`||`/pipe logic.
    let mut segs: Vec<(String, String, Option<BatchComment>)> = segments
        .into_iter()
        .zip(comments)
        .map(|((seg, sep), comment)| (seg, sep, comment))
        .collect();
    loop {
        if segs.len() > 1
            && segs[0]
                .2
                .as_ref()
                .is_some_and(|c| replacement(c).is_empty())
        {
            segs.remove(0);
            continue;
        }
        if segs.len() > 1
            && segs
                .last()
                .unwrap()
                .2
                .as_ref()
                .is_some_and(|c| replacement(c).is_empty())
        {
            segs.pop();
            if let Some(prev) = segs.last_mut() {
                prev.1 = String::new();
            }
            continue;
        }
        break;
    }
    let last_idx = segs.len() - 1;
    let mut out = String::new();
    for (idx, (seg, sep, comment)) in segs.iter().enumerate() {
        match comment {
            Some(c) if idx == 0 || idx == last_idx || c.needs_rem => {
                out.push_str(&replacement(c));
            }
            _ => out.push_str(seg),
        }
        out.push_str(sep);
    }
    out.trim().to_string()
}

/// Strip AppleScript comments: `--` and `#` line comments
/// and nested `(* ... *)` block comments. Markers inside
/// `"..."` strings (backslash escapes, may span lines),
/// `|quoted identifiers|` and `«raw terms»` are content,
/// and removing a block comment must not glue tokens.
fn strip_applescript_comments(line: &str, block: &mut usize, in_string: &mut bool) -> String {
    let started_block = *block > 0;
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut block_before_code = false;
    while i < chars.len() {
        if *block > 0 {
            if chars[i..].starts_with(&['(', '*']) {
                *block += 1;
                i += 2;
            } else if chars[i..].starts_with(&['*', ')']) {
                *block -= 1;
                i += 2;
                if *block == 0
                    && out.last().is_some_and(|c| !c.is_whitespace())
                    && chars.get(i).is_some_and(|c| !c.is_whitespace())
                {
                    out.push(' ');
                }
            } else {
                i += 1;
            }
            continue;
        }
        if *in_string {
            out.push(chars[i]);
            if chars[i] == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if chars[i] == '"' {
                *in_string = false;
            }
            i += 1;
            continue;
        }
        if chars[i..].starts_with(&['-', '-']) || chars[i] == '#' {
            break;
        }
        if chars[i..].starts_with(&['(', '*']) {
            if out.iter().all(|c| c.is_whitespace()) {
                block_before_code = true;
            }
            *block = 1;
            i += 2;
            continue;
        }
        if chars[i] == '"' {
            out.push('"');
            i += 1;
            *in_string = true;
            continue;
        }
        if chars[i] == '|' || chars[i] == '\u{ab}' {
            // |quoted identifier| / «raw term»: verbatim to
            // the matching closer on this line.
            let close = if chars[i] == '|' { '|' } else { '\u{bb}' };
            out.push(chars[i]);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                i += 1;
                if chars[i - 1] == close {
                    break;
                }
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    let text: String = out.iter().collect();
    if started_block && !*in_string {
        text.trim().to_string()
    } else if block_before_code && !*in_string && !text.trim().is_empty() {
        let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
        format!("{}{}", indent, text.trim_start())
    } else {
        text.trim_end().to_string()
    }
}

/// One Nix parsing context. Nix has `#` line comments and
/// non-nesting `/* ... */` block comments, plus two string
/// forms that may span lines and interpolate `${ ... }`
/// code (where comments work again): `"..."` with backslash
/// escapes, and indented `''...''` where `''$`, `'''` and
/// `''\x` are escapes, not the closer. Bare path, URI and
/// `<...>` lookup-path literals are copied whole, so a `#`
/// glued to one is kept rather than risking cutting a
/// literal; a spaced `#` after them still comments. A `'`
/// glued to an identifier (`x'`, `x''`) is part of the name,
/// not an indented-string opener.
enum NixFrame {
    Block,
    Str,
    Indented,
    /// `${ ... }` interpolation; value is brace depth.
    Interp(usize),
}

fn nix_verbatim(stack: &[NixFrame]) -> bool {
    stack
        .iter()
        .any(|f| matches!(f, NixFrame::Str | NixFrame::Indented))
}

fn strip_nix_comments(line: &str, stack: &mut Vec<NixFrame>) -> String {
    let started_block = matches!(stack.last(), Some(NixFrame::Block));
    let verbatim_start = nix_verbatim(stack);
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut block_before_code = false;
    while i < chars.len() {
        match stack.last_mut() {
            Some(NixFrame::Block) => {
                if chars[i..].starts_with(&['*', '/']) {
                    stack.pop();
                    i += 2;
                    if out.last().is_some_and(|c| !c.is_whitespace())
                        && chars.get(i).is_some_and(|c| !c.is_whitespace())
                    {
                        out.push(' ');
                    }
                } else {
                    i += 1;
                }
                continue;
            }
            Some(NixFrame::Str) => {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    out.extend_from_slice(&chars[i..i + 2]);
                    i += 2;
                } else if chars[i..].starts_with(&['$', '{']) {
                    out.extend_from_slice(&chars[i..i + 2]);
                    i += 2;
                    stack.push(NixFrame::Interp(1));
                } else {
                    out.push(chars[i]);
                    if chars[i] == '"' {
                        stack.pop();
                    }
                    i += 1;
                }
                continue;
            }
            Some(NixFrame::Indented) => {
                if chars[i..].starts_with(&['\'', '\'']) {
                    match chars.get(i + 2) {
                        // ''$ / ''' / ''\x escapes, not the closer.
                        Some('$' | '\'' | '\\') => {
                            let take = if chars[i + 2] == '\\' && i + 3 < chars.len() {
                                4
                            } else {
                                3.min(chars.len() - i)
                            };
                            out.extend_from_slice(&chars[i..i + take]);
                            i += take;
                        }
                        _ => {
                            out.extend_from_slice(&chars[i..i + 2]);
                            i += 2;
                            stack.pop();
                        }
                    }
                } else if chars[i..].starts_with(&['$', '{']) {
                    out.extend_from_slice(&chars[i..i + 2]);
                    i += 2;
                    stack.push(NixFrame::Interp(1));
                } else {
                    out.push(chars[i]);
                    i += 1;
                }
                continue;
            }
            _ => {}
        }
        // Code context: top level, or inside `${ ... }`.
        if chars[i] == '#' {
            break;
        }
        if chars[i..].starts_with(&['/', '*']) {
            if out.iter().all(|c| c.is_whitespace()) {
                block_before_code = true;
            }
            stack.push(NixFrame::Block);
            i += 2;
            continue;
        }
        if chars[i] == '"' {
            out.push('"');
            i += 1;
            stack.push(NixFrame::Str);
            continue;
        }
        let prev_ident = out
            .last()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '\'' | '-'));
        if chars[i..].starts_with(&['\'', '\'']) && !prev_ident {
            out.extend_from_slice(&chars[i..i + 2]);
            i += 2;
            stack.push(NixFrame::Indented);
            continue;
        }
        // Bare URI literal (`https://...`): copy whole so a
        // glued `#fragment` or `/*` is never cut.
        if !prev_ident && chars[i].is_ascii_alphabetic() {
            let mut j = i;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '.' | '+' | '-'))
            {
                j += 1;
            }
            if chars[j..].starts_with(&[':', '/', '/']) {
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || matches!(
                            chars[i],
                            '%' | '/'
                                | '?'
                                | ':'
                                | '@'
                                | '&'
                                | '='
                                | '+'
                                | '$'
                                | ','
                                | '_'
                                | '.'
                                | '!'
                                | '~'
                                | '*'
                                | '\''
                                | '('
                                | ')'
                                | '-'
                                | '#'
                        ))
                {
                    out.push(chars[i]);
                    i += 1;
                }
                continue;
            }
        }
        // Bare path literal (`./x`, `../x`, `~/x`, `/x`) or
        // lookup path (`<nixpkgs>`): copy whole. `//` is
        // the update operator and a lone `/` is division.
        let path_start = chars[i..].starts_with(&['.', '/'])
            || chars[i..].starts_with(&['~', '/'])
            || (chars[i] == '/'
                && chars
                    .get(i + 1)
                    .is_some_and(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '~')));
        if path_start {
            while i < chars.len()
                && (chars[i].is_alphanumeric()
                    || matches!(chars[i], '.' | '_' | '-' | '+' | '~' | '/' | '#'))
            {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if chars[i] == '<' {
            let mut j = i + 1;
            while j < chars.len()
                && (chars[j].is_alphanumeric() || matches!(chars[j], '.' | '_' | '-' | '+' | '/'))
            {
                j += 1;
            }
            if j > i + 1 && chars.get(j) == Some(&'>') {
                out.extend_from_slice(&chars[i..=j]);
                i = j + 1;
                continue;
            }
        }
        if let Some(NixFrame::Interp(depth)) = stack.last_mut() {
            match chars[i] {
                '{' => *depth += 1,
                '}' => {
                    *depth -= 1;
                    if *depth == 0 {
                        stack.pop();
                    }
                }
                _ => {}
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    let text: String = out.iter().collect();
    if nix_verbatim(stack) {
        // Trailing space on a string-content line is content.
        text
    } else if started_block && !verbatim_start {
        text.trim().to_string()
    } else if block_before_code && !verbatim_start && !text.trim().is_empty() {
        let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
        format!("{}{}", indent, text.trim_start())
    } else {
        text.trim_end().to_string()
    }
}

fn strip_zig_comments(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '/' if chars.get(i + 1) == Some(&'/') => break,
            '\\' if chars.get(i + 1) == Some(&'\\') => {
                out.extend_from_slice(&chars[i..]);
                break;
            }
            q @ ('"' | '\'') => {
                out.push(q);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == '\\' && i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                    } else if chars[i - 1] == q {
                        break;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.iter().collect::<String>().trim_end().to_string()
}

/// One Tcl parsing context. Tcl is not line-oriented like
/// most `#`-comment languages: `#` starts a comment only
/// where a command is expected (start of a script, or after
/// a newline or `;`), so `set a 1 # note` passes `#` as an
/// argument and must be kept, while `set a 1 ;# note` is a
/// comment. `{...}` brace words and `"..."` quoted words
/// (only special at the start of a word) may span lines and
/// are kept verbatim — a `#` line inside braces is data
/// (or a proc body) and stripping it could change a string
/// value, so it stays. `[...]` command substitution nests
/// a fresh script context where comments work again.
enum TclFrame {
    Script {
        bracket: bool,
        expect_command: bool,
        word_start: bool,
    },
    Brace(usize),
    Quote,
}

fn strip_tcl_comments(
    line: &str,
    stack: &mut Vec<TclFrame>,
    comment_continued: &mut bool,
) -> String {
    let chars: Vec<char> = line.chars().collect();
    // A comment whose line ends in a backslash continues
    // onto the next line in Tcl.
    let ends_continued = {
        let t: String = chars.iter().collect();
        let t = t.trim_end();
        t.ends_with('\\') && !t.ends_with("\\\\")
    };
    if *comment_continued {
        *comment_continued = ends_continued;
        return String::new();
    }
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    let mut continued = false;
    while i < chars.len() {
        let c = chars[i];
        match stack.last_mut() {
            Some(TclFrame::Brace(depth)) => {
                out.push(c);
                i += 1;
                if c == '\\' && chars.get(i).is_some_and(|n| matches!(n, '{' | '}' | '\\')) {
                    out.push(chars[i]);
                    i += 1;
                } else if c == '{' {
                    *depth += 1;
                } else if c == '}' {
                    *depth -= 1;
                    if *depth == 0 {
                        stack.pop();
                        if let Some(TclFrame::Script { word_start, .. }) = stack.last_mut() {
                            *word_start = false;
                        }
                    }
                }
            }
            Some(TclFrame::Quote) => {
                out.push(c);
                i += 1;
                if c == '\\' && i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                } else if c == '"' {
                    stack.pop();
                    if let Some(TclFrame::Script { word_start, .. }) = stack.last_mut() {
                        *word_start = false;
                    }
                } else if c == '[' {
                    stack.push(TclFrame::Script {
                        bracket: true,
                        expect_command: true,
                        word_start: true,
                    });
                } else if c == '$' && chars.get(i) == Some(&'{') {
                    // ${name}: braces are the variable name,
                    // not a brace word.
                    while i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                        if chars[i - 1] == '}' {
                            break;
                        }
                    }
                }
            }
            Some(TclFrame::Script {
                bracket,
                expect_command,
                word_start,
            }) => {
                let (bracket, expect, at_word_start) = (*bracket, *expect_command, *word_start);
                match c {
                    c if c.is_whitespace() => {
                        out.push(c);
                        i += 1;
                        *word_start = true;
                    }
                    ';' => {
                        out.push(c);
                        i += 1;
                        *expect_command = true;
                        *word_start = true;
                    }
                    '#' if expect => {
                        *comment_continued = ends_continued;
                        break;
                    }
                    '{' if at_word_start => {
                        out.push(c);
                        i += 1;
                        *expect_command = false;
                        stack.push(TclFrame::Brace(1));
                    }
                    '"' if at_word_start => {
                        out.push(c);
                        i += 1;
                        *expect_command = false;
                        stack.push(TclFrame::Quote);
                    }
                    '[' => {
                        out.push(c);
                        i += 1;
                        *expect_command = false;
                        *word_start = false;
                        stack.push(TclFrame::Script {
                            bracket: true,
                            expect_command: true,
                            word_start: true,
                        });
                    }
                    ']' if bracket => {
                        out.push(c);
                        i += 1;
                        stack.pop();
                        if let Some(TclFrame::Script { word_start, .. }) = stack.last_mut() {
                            *word_start = false;
                        }
                    }
                    '\\' => {
                        out.push(c);
                        i += 1;
                        if i < chars.len() {
                            // Escaped char (\;, \#, \{, ...) is
                            // literal, never a separator/marker.
                            out.push(chars[i]);
                            i += 1;
                            *expect_command = false;
                            *word_start = false;
                        } else {
                            // Backslash-newline is whitespace:
                            // the command continues next line.
                            continued = true;
                            *word_start = true;
                        }
                    }
                    '$' if chars.get(i + 1) == Some(&'{') => {
                        out.push(c);
                        i += 1;
                        while i < chars.len() {
                            out.push(chars[i]);
                            i += 1;
                            if chars[i - 1] == '}' {
                                break;
                            }
                        }
                        *expect_command = false;
                        *word_start = false;
                    }
                    _ => {
                        out.push(c);
                        i += 1;
                        *expect_command = false;
                        *word_start = false;
                    }
                }
            }
            None => {
                out.push(c);
                i += 1;
            }
        }
    }
    if !continued {
        // A newline ends the current command (also inside
        // a [...] substitution), unless a brace/quoted
        // word is still open.
        if let Some(TclFrame::Script {
            expect_command,
            word_start,
            ..
        }) = stack.last_mut()
        {
            *expect_command = true;
            *word_start = true;
        }
    }
    let verbatim = matches!(stack.last(), Some(TclFrame::Brace(_) | TclFrame::Quote));
    let text: String = out.iter().collect();
    if verbatim {
        text
    } else {
        text.trim_end().to_string()
    }
}

/// Code-aware minification preserving semantics: strips comments
/// (string-aware for //, /* */, trailing #, markup `<!-- -->` and OCaml `(* *)`;
/// JS regex literals, Rust raw strings, PHP heredocs, CSS
/// `url(...)`, CDATA and HTML raw-text elements kept verbatim), blank lines
/// and trailing space, collapses runs of spaces outside strings.
/// Indentation is kept (Python-safe). Never joins lines, never
/// renames anything.
pub fn minify_code(code: &str, lang: &str) -> String {
    let hash_lang = matches!(
        lang.to_ascii_lowercase().as_str(),
        "python"
            | "py"
            | "ruby"
            | "rb"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "shell"
            | "yaml"
            | "yml"
            | "toml"
            | "perl"
            | "r"
            | "elixir"
            | "julia"
            | "powershell"
            | "make"
            | "dockerfile"
    );
    let triple_lang = matches!(
        lang.to_ascii_lowercase().as_str(),
        "python" | "py" | "julia"
    );
    // Backtick strings span lines in JS/TS (template literals) and Go
    // (raw strings); their contents are data, never comments or blank
    // lines to drop. Go raw strings have no escapes.
    let lang_lower = lang.to_ascii_lowercase();
    let template_lang = matches!(
        lang_lower.as_str(),
        "javascript" | "typescript" | "js" | "ts" | "jsx" | "tsx" | "mjs" | "cjs" | "go" | "golang"
    );
    let go_raw = matches!(lang_lower.as_str(), "go" | "golang");
    // JS/TS template literals interpolate `${...}` holes (Go raw
    // strings do not); holes are scanned as code, across lines.
    let js_lang = template_lang && !go_raw;
    // Rust raw strings span lines and may contain quotes, `//`,
    // blank lines and space runs: all content, never comments.
    let rust_lang = matches!(lang_lower.as_str(), "rust" | "rs");
    // CSS/SCSS/Less: `url(...)` contents are data. Plain CSS has no
    // `//` comments at all (SCSS/Less do), and none of them have
    // regex literals, so a `/` there is division (e.g. `calc()`).
    let css_lang = matches!(lang_lower.as_str(), "css" | "scss" | "less");
    let plain_css = lang_lower == "css";
    // Lua/SQL/Haskell comment with `--`, not `//`: Lua `//` is floor
    // division and Haskell `//` can be an operator, so treating it
    // as a comment truncates real code. Only SQL also has /* */.
    let dash_lang = matches!(
        lang_lower.as_str(),
        "lua" | "sql" | "haskell" | "hs" | "elm" | "pgsql" | "mysql"
    );
    let lua_lang = lang_lower == "lua";
    // Haskell/Elm block comments are `{- ... -}` and nest; a
    // `{-# ... #-}` pragma is compiler input, not a comment, and
    // must be kept verbatim.
    let brace_lang = matches!(lang_lower.as_str(), "haskell" | "hs" | "elm");
    let sql_lang = matches!(lang_lower.as_str(), "sql" | "pgsql" | "mysql");
    // PHP also comments with `#` (but `#[...]` is an attribute, not
    // a comment), has heredoc/nowdoc strings whose bodies are data,
    // and has no regex literals, so `/` is always division.
    let php_lang = lang_lower == "php";
    // HTML/XML/SVG: comments are `<!-- ... -->`; there are no `//`
    // or `/* */` comments, so an unquoted `href=http://...` must
    // not truncate at the `//`. CDATA sections and raw-text
    // elements (pre/textarea/script/style) are content verbatim,
    // and quotes only delimit attribute values inside a tag —
    // an apostrophe in text (`don't`) starts no string.
    let markup_lang = matches!(
        lang_lower.as_str(),
        "html" | "htm" | "xhtml" | "xml" | "svg"
    );
    // OCaml comments are `(* ... *)` and nest; there are no `//`,
    // `/* */` or regex literals (those are operators/division),
    // `'a` is a type variable (not a char literal), and quoted
    // strings `{id|...|id}` are content verbatim across lines.
    let paren_lang = matches!(lang_lower.as_str(), "ocaml" | "ml" | "mli");
    // F# shares OCaml's nested `(* ... *)` comments but also has
    // `//` line comments, no `/* */`/regex literals, `'T` type
    // variables, and verbatim `@"..."` / triple-quoted `"""..."""`
    // strings whose bodies span lines verbatim (`""` is an escaped
    // quote in a verbatim string; backslashes are literal).
    let fsharp_lang = matches!(lang_lower.as_str(), "fsharp" | "fs" | "fsx" | "fsi");
    let paren_comment_lang = paren_lang || fsharp_lang;
    // C# verbatim `@"..."` and raw `"""..."""` strings span lines
    // verbatim like F#'s, interpolated `$"..."` holes can contain
    // nested strings, and there are no regex literals (`/` is
    // always division).
    let csharp_lang = matches!(lang_lower.as_str(), "csharp" | "cs" | "c#");
    // Java text blocks, Kotlin raw strings, Scala triple-quoted
    // strings, Swift multiline strings and Dart triple-quoted
    // strings span lines verbatim (Dart also single-quote triples).
    // Java/Swift/Dart honour backslash escapes inside (Dart unless
    // raw-prefixed); Kotlin/Scala bodies are raw. None of them
    // have regex literals, so `/` is always division.
    let text_block_lang = matches!(
        lang_lower.as_str(),
        "java" | "kotlin" | "kt" | "kts" | "scala" | "swift" | "dart"
    );
    let dart_lang = lang_lower == "dart";
    // Kotlin/Scala/Dart `${...}` interpolation holes can contain
    // nested strings (kind: 0 Kotlin, 1 Scala, 2 Dart).
    let dollar_kind: Option<u8> = match lang_lower.as_str() {
        "kotlin" | "kt" | "kts" => Some(0),
        "scala" => Some(1),
        "dart" => Some(2),
        _ => None,
    };
    let text_block_escapes = matches!(lang_lower.as_str(), "java" | "swift" | "dart");
    // Rust, Swift, Kotlin and Scala block comments nest:
    // `/* outer /* inner */ still comment */` is one comment.
    // Ending at the first `*/` leaks the rest of the comment
    // (and a stray `*/`) into the output as code. Java, Dart
    // and C-like languages do not nest, so they keep the
    // first-`*/`-closes behaviour.
    let swift_lang = lang_lower == "swift";
    let nested_block_lang = matches!(
        lang_lower.as_str(),
        "rust" | "rs" | "swift" | "kotlin" | "kt" | "kts" | "scala"
    );
    let mut in_html_comment = false;
    let mut in_cdata = false;
    let mut in_raw_text: Option<&'static str> = None;
    let mut pending_raw_text: Option<&'static str> = None;
    let mut in_tag = false;
    let mut markup_quote: Option<char> = None;
    // Queued heredocs: (label, shell strip-tabs flag); None is PHP,
    // whose closing label may be indented and followed by `;`/`)`.
    let mut in_heredoc: Vec<(String, Option<bool>)> = Vec::new();
    let shell_lang = matches!(lang_lower.as_str(), "sh" | "bash" | "zsh" | "shell");
    // Ruby: `=begin`/`=end` block comments (column 0 only),
    // heredoc bodies are string content, and everything after a
    // `__END__` line is the DATA section, kept verbatim.
    let ruby_lang = matches!(lang_lower.as_str(), "ruby" | "rb");
    let mut in_ruby_block = false;
    let julia_lang = lang_lower == "julia";
    let mut julia_depth = 0usize;
    // PowerShell: `<# ... #>` block comments and here-strings
    // (`@"`/`@'` opener last on its line, body verbatim until
    // the closing `"@`/`'@` at column 0).
    let powershell_lang = lang_lower == "powershell";
    // Elixir: triple-quote heredocs (plain and sigil) keep their
    // bodies verbatim; `#` inside strings/sigils is content.
    let elixir_lang = lang_lower == "elixir";
    let mut elixir_heredoc: Option<char> = None;
    // Erlang: `%` comments (not `//`/`#`); triple-quoted
    // strings/sigils keep their bodies verbatim.
    let erlang_lang = matches!(lang_lower.as_str(), "erlang" | "erl");
    let mut erlang_triple = false;
    // Nim: `#` line comments and nested `#[ ... ]#` blocks;
    // triple-quoted strings keep their bodies verbatim.
    let nim_lang = lang_lower == "nim";
    let mut nim_block: (usize, bool) = (0, false);
    let mut nim_triple = false;
    // D: `//`, `/* ... */` and nested `/+ ... +/` comments;
    // token strings, backtick strings and `q"EOS` heredocs keep
    // their bodies verbatim.
    let d_lang = lang_lower == "d";
    let mut d_state = DState::default();
    // Crystal: `#` comments; heredoc bodies are string content
    // (queued in label_heredocs), `#` in strings/%-literals kept.
    let crystal_lang = matches!(lang_lower.as_str(), "crystal" | "cr");
    // Ada: `--` line comments only (no block comments, no `//`);
    // `--` inside strings/char literals is content.
    let ada_lang = matches!(lang_lower.as_str(), "ada" | "adb" | "ads");
    // Lisp family: `;` line comments and nested `#| ... |#`
    // blocks (not Clojure); strings span lines verbatim, `;`
    // inside strings/char literals/bar symbols is content.
    let clojure_lang = matches!(
        lang_lower.as_str(),
        "clojure" | "clj" | "cljs" | "cljc" | "edn"
    );
    let lisp_lang = clojure_lang
        || matches!(
            lang_lower.as_str(),
            "lisp" | "common-lisp" | "emacs-lisp" | "el" | "scheme" | "scm" | "racket" | "rkt"
        );
    let mut lisp_block = 0usize;
    let mut lisp_string = false;
    // Pascal/Delphi: `{ ... }`, `(* ... *)` and `//` comments;
    // `{$...}` compiler directives are kept, markers inside
    // `'...'` strings are content.
    let pascal_lang = matches!(
        lang_lower.as_str(),
        "pascal" | "delphi" | "objectpascal" | "fpc" | "pas" | "pp"
    );
    let mut pascal_block: Option<bool> = None;
    // Fortran: `!` comments; `!$omp` sentinel directives kept,
    // markers inside '...'/"..." strings are content.
    let fortran_lang = matches!(
        lang_lower.as_str(),
        "fortran" | "f90" | "f95" | "f03" | "f08" | "f18"
    );
    // MATLAB: `%` comments and `%{ ... %}` block comments;
    // `%` inside '...'/"..." strings is content and a trailing
    // `'` can be transpose. `.m` is not inferred (also
    // Objective-C); use `--lang matlab`.
    let matlab_lang = lang_lower == "matlab";
    let mut matlab_block = 0usize;
    // GNU Octave: `%`/`#` comments and `%{ %}` / `#{ #}` block
    // comments; double-quoted strings use backslash escapes.
    // `.m` is not inferred (also MATLAB/Objective-C); use
    // `--lang octave`.
    let octave_lang = matches!(lang_lower.as_str(), "octave" | "gnu-octave");
    let mut octave_block: Option<(char, usize)> = None;
    // TeX/LaTeX: `%` comments (`\%` is literal), verbatim-like
    // environments keep their bodies raw, `comment` environments
    // are dropped, and a blank line is a paragraph break, so one
    // blank line is kept (runs collapse to one).
    let tex_lang = matches!(lang_lower.as_str(), "tex" | "latex" | "plaintex");
    let mut tex_verbatim: Option<String> = None;
    let mut tex_comment_env = false;
    let mut tex_pending_blank = false;
    // VHDL: `--` line and `/* ... */` block comments; markers
    // inside strings/char literals/extended identifiers kept.
    let vhdl_lang = matches!(lang_lower.as_str(), "vhdl" | "vhd" | "vhdl2008");
    let mut vhdl_block = false;
    // Vimscript: legacy `"` comments (Vim9 `#` after a
    // `vim9script` header or `--lang vim9`), strings kept,
    // mapping/substitute lines verbatim, heredoc bodies raw.
    let vim_lang = matches!(
        lang_lower.as_str(),
        "vim" | "vimscript" | "viml" | "nvim" | "neovim" | "vim9" | "vim9script"
    );
    let vim9 = matches!(lang_lower.as_str(), "vim9" | "vim9script")
        || code
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .is_some_and(|l| l == "vim9script" || l.starts_with("vim9script "));
    let mut vim_heredoc: Option<(String, bool)> = None;
    // COBOL: floating `*>` and fixed-format column-7 comments;
    // markers inside literals and ==pseudo-text== are content.
    let cobol_lang = matches!(lang_lower.as_str(), "cobol" | "cbl" | "cob" | "cpy");
    let mut cobol_pseudo = false;
    // ABAP: column-1 `*` lines and `"` comments; markers inside
    // literals and |...| string templates are content.
    let abap_lang = lang_lower == "abap";
    let mut abap_template: Option<usize> = None;
    // Smalltalk: `"..."` comments (may span lines); markers in
    // strings, quoted symbols and $x char literals are content.
    let smalltalk_lang = lang_lower == "smalltalk";
    let mut smalltalk_comment = false;
    let mut smalltalk_string = false;
    // Forth: standalone `\` line and `( ... )` comments;
    // markers in ." / S" strings and CHAR literals are content.
    let forth_lang = matches!(lang_lower.as_str(), "forth" | "fth" | "4th" | "frt");
    let mut forth_comment = false;
    // APL: `⍝` line comments; markers in '...' vectors are content.
    let apl_lang = matches!(lang_lower.as_str(), "apl" | "dyalog");
    // J: `NB.` line comments; markers in '...' strings are
    // content and literal noun bodies (`0 : 0`, `{{)n`) are raw.
    let j_lang = matches!(lang_lower.as_str(), "j" | "jsoftware" | "ijs");
    let mut j_noun_body = false;
    let mut j_brace_noun = false;
    // BQN: `#` line comments; markers in "..." strings and
    // 'x' character literals are content.
    let bqn_lang = lang_lower == "bqn";
    // q (kdb+): `/` comments only after a blank (glued `/`
    // is the over iterator); a lone `/` ... lone `\` pair
    // is a block comment.
    let q_lang = matches!(lang_lower.as_str(), "q" | "kdb" | "kdb+" | "k");
    // AWK: `#` line comments; markers in strings and
    // `/.../` regex literals are content, `/` after a
    // value is division.
    let awk_lang = matches!(lang_lower.as_str(), "awk" | "gawk" | "mawk" | "nawk");
    // Icon/Unicon: `#` line comments; markers in "..."
    // strings and '...' cset literals are content.
    let icon_lang = matches!(lang_lower.as_str(), "icon" | "unicon");
    // SNOBOL: column-1 `*` and `;*` comments; markers in
    // strings are content, `*` elsewhere is multiplication.
    let snobol_lang = matches!(lang_lower.as_str(), "snobol" | "snobol4" | "spitbol");
    // MUMPS: `;` line comments; markers in "..." strings
    // ("" escaped quote) are content. `.m` is not inferred
    // (also MATLAB/Objective-C); use `--lang mumps`.
    let mumps_lang = matches!(lang_lower.as_str(), "mumps" | "m");
    // BASIC/VB: `'` and statement-start `REM` comments;
    // markers in "..." strings ("" escaped quote) and
    // names like REMARK are content.
    let basic_lang = matches!(
        lang_lower.as_str(),
        "basic" | "vb" | "vbnet" | "vba" | "vbscript" | "qbasic" | "freebasic"
    );
    // ALGOL: 60 `comment ... ;` / `end <text>` comments,
    // 68 `co`/`comment`/`#` paired comments; markers in
    // strings are content. Some(true) is ALGOL 68.
    let algol_lang = match lang_lower.as_str() {
        "algol" | "algol60" | "a60" => Some(false),
        "algol68" | "a68" => Some(true),
        _ => None,
    };
    let mut algol_comment: Option<AlgolComment> = None;
    // Simula: ALGOL 60 `comment ... ;` / `end <text>`
    // comments plus `! ... ;`; markers in strings and
    // `'x'` character constants are content.
    let simula_lang = matches!(lang_lower.as_str(), "simula" | "simula67" | "simula-67");
    // Modula-2/Oberon: nested `(* ... *)` comments only
    // (no `//`, `{ }` is a set constructor); `<* ... *>`
    // pragmas are kept, markers in strings are content.
    let wirth_lang = matches!(
        lang_lower.as_str(),
        "modula" | "modula2" | "modula-2" | "oberon" | "oberon2" | "oberon-2" | "componentpascal"
    );
    let mut wirth_depth = 0usize;
    // Eiffel: `--` line comments; markers in strings
    // (`%` escapes), character constants and verbatim
    // `"[...]"` / `"{...}"` string bodies are content.
    let eiffel_lang = lang_lower == "eiffel";
    let mut eiffel_string: Option<EiffelString> = None;
    // Turing: `%` line and `/* ... */` block comments;
    // markers in strings/character literals are content.
    // `.t` is not inferred (also Perl tests); use
    // `--lang turing` for those files.
    let turing_lang = matches!(lang_lower.as_str(), "turing" | "turingplus");
    let mut turing_block = false;
    // Factor: standalone `!` line comments (and a leading
    // `#!` shebang); markers in strings, multiline strings
    // and `CHAR:` literals are content, `set!` stays code.
    let factor_lang = lang_lower == "factor";
    let mut factor_triple = false;
    // Rebol/Red: `;` line comments; markers in strings
    // (`^` escapes), brace strings, character literals
    // and tags are content. `.r` is not inferred (also
    // R); use `--lang rebol` for those files.
    let rebol_lang = matches!(lang_lower.as_str(), "rebol" | "red");
    let mut rebol_brace = 0usize;
    // Self: `"..."` comments (may span lines); markers in
    // `'...'` strings (backslash escapes) are content.
    let self_lang = lang_lower == "self";
    let mut self_comment = false;
    let mut self_string = false;
    // Io: `#`, `//` and `/* ... */` comments; markers in
    // strings and triple-quoted strings are content.
    let io_lang = lang_lower == "io";
    let mut io_block = false;
    let mut io_triple = false;
    // Oz: `%` and `/* ... */` comments; markers in
    // strings, quoted atoms and `&x` chars are content.
    let oz_lang = matches!(lang_lower.as_str(), "oz" | "mozart");
    let mut oz_block = false;
    // Newspeak: nested `(* ... *)` comments; markers in
    // strings, quoted symbols and `$x` chars are content.
    let newspeak_lang = lang_lower == "newspeak";
    let mut newspeak_block = 0usize;
    let mut newspeak_string = false;
    // Agda: `--` line and nested `{- ... -}` comments;
    // pragmas, strings and char literals are content.
    let agda_lang = lang_lower == "agda";
    let mut agda_block = 0usize;
    let mut agda_string = false;
    let mut agda_pragma = false;
    // Idris: `|||` doc, `--` line and nested `{- -}`
    // comments; `%` directives, strings (incl. triple)
    // and char literals are content.
    let idris_lang = lang_lower == "idris";
    let mut idris_block = 0usize;
    let mut idris_string = 0u8;
    // Roc: `#`/`##` line comments; markers in strings
    // (incl. triple-quoted, interpolation) are content.
    let roc_lang = lang_lower == "roc";
    let mut roc_triple = false;
    // PureScript: `--`/`--|` line and nested `{- -}`
    // comments; strings (incl. triple) and char literals
    // are content.
    let purescript_lang = matches!(lang_lower.as_str(), "purescript" | "purs");
    let mut purescript_block = 0usize;
    let mut purescript_string = 0u8;
    // Lean 4: `--` line and nested `/- -/` block comments;
    // strings (incl. raw), char literals and «quoted
    // idents» are content.
    let lean_lang = matches!(lang_lower.as_str(), "lean" | "lean4");
    let mut lean_block = 0usize;
    let mut lean_string = 0u8;
    let mut lean_raw_hashes = 0usize;
    // Coq/Rocq: nested `(* ... *)` comments; markers in
    // strings (`""` is an escaped quote) are content.
    // `.v` is also Verilog, so it is not inferred.
    let coq_lang = matches!(lang_lower.as_str(), "coq" | "rocq");
    let mut coq_block = 0usize;
    let mut coq_string = false;
    // Isabelle: nested `(* ... *)` comments; markers in
    // strings, `\<open>...\<close>` cartouches and
    // `{* ... *}` verbatim text are content.
    let isabelle_lang = matches!(lang_lower.as_str(), "isabelle" | "thy");
    let mut isabelle_block = 0usize;
    let mut isabelle_string = false;
    let mut isabelle_cartouche = 0usize;
    let mut isabelle_verbatim = false;
    // Standard ML: nested `(* ... *)` comments; markers
    // in strings / `#"..."` char literals are content.
    let sml_lang = matches!(lang_lower.as_str(), "sml" | "standardml" | "standard-ml");
    let mut sml_block = 0usize;
    let mut sml_string = false;
    // Zig: `//` line comments only (no block comments);
    // `\\` multiline-string lines are literal text.
    let zig_lang = lang_lower == "zig";
    // Tcl: `#` comments only where a command is expected;
    // brace/quoted words are verbatim across lines.
    let tcl_lang = matches!(lang_lower.as_str(), "tcl" | "tk");
    let mut tcl_stack: Vec<TclFrame> = vec![TclFrame::Script {
        bracket: false,
        expect_command: true,
        word_start: true,
    }];
    let mut tcl_comment_continued = false;
    // Batch: `REM`/`::` comments at command position only;
    // caret-joined lines are continuations (or swallowed
    // when the joining line is a comment).
    let batch_lang = matches!(lang_lower.as_str(), "batch" | "bat" | "cmd");
    let mut batch_state = BatchState::default();
    // AppleScript: `--`/`#` line and nested `(* ... *)`
    // block comments; markers in strings, |quoted idents|
    // and «raw terms» are content.
    let applescript_lang = matches!(lang_lower.as_str(), "applescript" | "osascript");
    let mut applescript_block = 0usize;
    let mut applescript_string = false;
    // Nix: `#` line and non-nesting `/* ... */` block
    // comments; markers in `"..."` / `''...''` strings,
    // path/URI literals and identifier primes are content.
    let nix_lang = lang_lower == "nix";
    let mut nix_stack: Vec<NixFrame> = Vec::new();
    // GDScript: `#`/`##` line comments only (no block
    // comments); markers in strings (incl. raw, triple,
    // StringName/NodePath) are content.
    let gdscript_lang = matches!(lang_lower.as_str(), "gdscript" | "gd");
    let mut gdscript_triple: Option<(char, bool)> = None;
    // Jinja/Nunjucks: `{# ... #}` comments; markers in tag strings
    // and `{% raw %}` bodies are literal text.
    let jinja_lang = matches!(
        lang_lower.as_str(),
        "jinja" | "jinja2" | "j2" | "nunjucks" | "njk"
    );
    let mut jinja_state = JinjaState::default();
    // Handlebars/Mustache: `{{!-- --}}` / `{{! }}` comments;
    // markers in tag strings and raw blocks are literal.
    let handlebars_lang = matches!(lang_lower.as_str(), "handlebars" | "hbs" | "mustache");
    let mut handlebars_state = HandlebarsState::default();
    // Blade: `{{-- --}}` comments; markers in echo /
    // directive strings and @verbatim bodies are literal.
    let blade_lang = lang_lower == "blade";
    let mut blade_state = BladeState::default();
    // EJS: `<%# ... %>` comments; markers in tag strings
    // and after a literal `<%%` are literal text.
    let ejs_lang = lang_lower == "ejs";
    let mut ejs_state = EjsState::default();
    // FreeMarker: `<#-- -->` / `[#-- --]` comments; markers
    // in directive/interpolation strings and noparse bodies
    // are literal text.
    let freemarker_lang = matches!(lang_lower.as_str(), "freemarker" | "ftl");
    let mut freemarker_state = FreemarkerState::default();
    // Smarty: `{* ... *}` comments; markers in tag strings
    // and {literal} bodies are literal text.
    let smarty_lang = lang_lower == "smarty";
    let mut smarty_state = SmartyState::default();
    // JSP: `<%-- --%>` comments; markers in scriptlet /
    // EL strings and after a literal `<\%` are literal.
    let jsp_lang = lang_lower == "jsp";
    let mut jsp_state = JspState::default();
    // ERB: `<%# ... %>` comments; markers in Ruby tag
    // strings and after a literal `<%%` are literal text.
    let erb_lang = matches!(lang_lower.as_str(), "erb" | "rhtml");
    let mut erb_state = ErbState::default();
    // Twig/Pebble: `{# ... #}` comments; markers in tag strings
    // and `{% verbatim %}` / `{% raw %}` bodies are literal text.
    let twig_lang = matches!(lang_lower.as_str(), "twig" | "pebble" | "peb");
    let mut twig_state = TwigState::default();
    // Razor: `@* ... *@` comments; markers in C# strings
    // within code blocks / expressions are literal text.
    let razor_lang = lang_lower == "razor";
    let mut razor_state = RazorState::default();
    // Velocity: `##` / `#* *#` comments; markers in
    // directive/reference strings and unparsed bodies
    // are literal text.
    let velocity_lang = matches!(lang_lower.as_str(), "velocity" | "vtl" | "vm");
    let mut velocity_state = VelocityState::default();
    let mut q_block = false;
    // SAS: `* ... ;` / `%* ... ;` statement and `/* ... */`
    // block comments; markers in strings and DATALINES data
    // are content, `*` elsewhere is multiplication.
    let sas_lang = lang_lower == "sas";
    let mut sas_state = SasState {
        at_start: true,
        ..SasState::default()
    };
    // Stata: leading-`*` line, `//` and nested `/* ... */`
    // comments; markers in strings/macros are content and a
    // `///` continuation keeps its marker.
    let stata_lang = lang_lower == "stata";
    let mut stata_block = 0usize;
    let mut stata_continued = false;
    let mut ps_block = false;
    let mut ps_here: Option<char> = None;
    // Perl: POD blocks (`=head1` ... `=cut`) are documentation,
    // heredoc bodies are string content, and everything after a
    // `__END__`/`__DATA__` line is data, kept verbatim.
    let perl_lang = lang_lower == "perl";
    let mut in_perl_pod = false;
    let mut in_data_section = false;
    // Queued Ruby/Perl heredocs: (label, closing label may indent).
    let mut label_heredocs: Vec<(String, bool)> = Vec::new();
    // Lua long bracket state: (is_comment, `=` level). Long strings
    // [[...]] are content; long comments --[[...]] are dropped.
    let mut in_lua_long: Option<(bool, usize)> = None;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut in_quoted: Option<String> = None;
    let mut in_verbatim = false;
    // Multi-line interpolated verbatim body; Some(fsharp).
    let mut in_interp_verbatim: Option<bool> = None;
    // Multi-line interpolated regular body ($"...", hole spanning
    // lines in C# 11 / F#); Some(fsharp).
    let mut in_interp_regular: Option<bool> = None;
    // Plain F# "..." string spanning lines (F# allows a literal
    // newline in a regular string); body is verbatim.
    let mut in_regular_fs = false;
    // F# triple-quoted body; Some(interpolated `$"""..."""`).
    let mut in_triple_fs: Option<bool> = None;
    // (quote count, `$` count) for a C# raw string body.
    let mut in_cs_raw: Option<(usize, usize)> = None;
    // Interpolation hole spanning lines inside a C#/F# body.
    let mut cs_hole: Vec<CsHoleFrame> = Vec::new();
    // (quote, escapes, interpolates `${...}` holes)
    let mut in_text_block: Option<(char, bool, bool)> = None;
    // Interpolation hole spanning lines inside a text block.
    let mut text_hole: Vec<TextHoleFrame> = Vec::new();
    let mut text_hole_swift = false;
    let mut in_swift_raw: Option<(usize, bool)> = None;
    let mut in_swift_regex: Option<usize> = None;
    let mut in_pragma = false;
    let mut out_lines: Vec<String> = Vec::new();
    let mut block_depth = 0usize;
    let mut in_triple_quote: Option<(char, bool)> = None;
    let mut in_template = false;
    let mut js_template: Vec<JsTemplateFrame> = Vec::new();
    let mut in_raw: Option<usize> = None;
    for raw in code.lines() {
        let line = raw.trim_end();
        if let Some((label, indented)) = label_heredocs.first().cloned() {
            // Ruby/Perl heredoc body is string content verbatim
            // until the label alone on a line (indented only for
            // `<<~`/`<<-` forms).
            out_lines.push(raw.to_string());
            let closes = if indented {
                raw.trim() == label
            } else {
                line == label
            };
            if closes {
                label_heredocs.remove(0);
            }
            continue;
        }
        if let Some((label, shell)) = in_heredoc.first().cloned() {
            // Heredoc body is string content: keep every line
            // verbatim (blank lines, trailing space, `//`, `#`)
            // until the closing label line. A shell delimiter must
            // be alone on its line (leading tabs only with `<<-`);
            // PHP allows indentation and a trailing `;`/`)`.
            let closes = match shell {
                Some(strip_tabs) => {
                    let body = raw.trim_end_matches('\r');
                    let body = if strip_tabs {
                        body.trim_start_matches('\t')
                    } else {
                        body
                    };
                    body == label
                }
                None => {
                    let trimmed = raw.trim_start();
                    trimmed.starts_with(label.as_str())
                        && !matches!(
                            trimmed[label.len()..].chars().next(),
                            Some(c) if c.is_ascii_alphanumeric() || c == '_'
                        )
                }
            };
            if closes {
                out_lines.push(line.to_string());
                in_heredoc.remove(0);
            } else {
                out_lines.push(raw.to_string());
            }
            continue;
        }
        if erlang_lang {
            if erlang_triple {
                let trimmed = raw.trim_start();
                if let Some(rest) = trimmed.strip_prefix("\"\"\"") {
                    erlang_triple = false;
                    let indent = &raw[..raw.len() - trimmed.len()];
                    let stripped = strip_erlang_comments(rest, &mut erlang_triple);
                    out_lines.push(format!("{indent}\"\"\"{stripped}"));
                } else {
                    out_lines.push(raw.to_string());
                }
                continue;
            }
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_erlang_comments(line, &mut erlang_triple);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if nim_lang {
            if nim_triple {
                if let Some(pos) = raw.find("\"\"\"") {
                    nim_triple = false;
                    let (body, rest) = raw.split_at(pos + 3);
                    let stripped = strip_nim_comments(rest, &mut nim_block, &mut nim_triple);
                    out_lines.push(format!("{body}{stripped}"));
                } else {
                    out_lines.push(raw.to_string());
                }
                continue;
            }
            if nim_block.0 == 0 && line.trim_start().starts_with("#!") {
                out_lines.push(line.to_string());
                continue;
            }
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_nim_comments(line, &mut nim_block, &mut nim_triple);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if d_lang {
            if d_state.verbatim() && line.trim().is_empty() {
                out_lines.push(raw.to_string());
                continue;
            }
            if line.trim().is_empty() && d_state.plus == 0 && !d_state.star {
                continue;
            }
            let stripped = strip_d_comments(line, &mut d_state);
            if stripped.trim().is_empty() && !d_state.verbatim() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if crystal_lang {
            if line.trim_start().starts_with("#!") {
                out_lines.push(line.to_string());
                continue;
            }
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_crystal_comments(line, &mut label_heredocs);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if ada_lang {
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_ada_comments(line);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if vhdl_lang {
            if line.trim().is_empty() && !vhdl_block {
                continue;
            }
            let stripped = strip_vhdl_comments(line, &mut vhdl_block);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if cobol_lang {
            if line.trim().is_empty() && !cobol_pseudo {
                continue;
            }
            let was_pseudo = cobol_pseudo;
            let stripped = strip_cobol_comments(line, &mut cobol_pseudo);
            if stripped.trim().is_empty() && !was_pseudo {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if abap_lang {
            if line.trim().is_empty() && abap_template.is_none() {
                continue;
            }
            let was_template = abap_template.is_some();
            let stripped = strip_abap_comments(line, &mut abap_template);
            if stripped.trim().is_empty() && !was_template {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if smalltalk_lang {
            if line.trim().is_empty() && !smalltalk_string {
                continue;
            }
            let was_string = smalltalk_string;
            let stripped =
                strip_smalltalk_comments(line, &mut smalltalk_comment, &mut smalltalk_string);
            if stripped.trim().is_empty() && !was_string {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if forth_lang {
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_forth_comments(line, &mut forth_comment);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if apl_lang {
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_apl_comments(line);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if j_lang {
            if j_noun_body {
                // Literal noun body: content verbatim, blank
                // lines included, until a lone `)`.
                out_lines.push(raw.to_string());
                if line.trim() == ")" {
                    j_noun_body = false;
                }
                continue;
            }
            if j_brace_noun {
                out_lines.push(raw.to_string());
                if line.trim_start().starts_with("}}") {
                    j_brace_noun = false;
                }
                continue;
            }
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_j_comments(line);
            if stripped.trim().is_empty() {
                continue;
            }
            if stripped.contains("{{)n") {
                j_brace_noun = true;
            } else if j_opens_noun_body(&stripped) {
                j_noun_body = true;
            }
            out_lines.push(stripped);
            continue;
        }
        if bqn_lang {
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_bqn_comments(line);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if q_lang {
            if q_block {
                // Block comment body, until a lone `\`.
                if line == "\\" {
                    q_block = false;
                }
                continue;
            }
            if line == "/" {
                q_block = true;
                continue;
            }
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_q_comments(line);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if icon_lang {
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_icon_comments(line);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if snobol_lang {
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_snobol_comments(line);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if mumps_lang {
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_mumps_comments(line);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if basic_lang {
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_basic_comments(line);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if let Some(algol68) = algol_lang {
            if line.trim().is_empty() && algol_comment.is_none() {
                continue;
            }
            let stripped = strip_algol_comments(line, algol68, false, &mut algol_comment);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if simula_lang {
            if line.trim().is_empty() && algol_comment.is_none() {
                continue;
            }
            let stripped = strip_algol_comments(line, false, true, &mut algol_comment);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if wirth_lang {
            if line.trim().is_empty() && wirth_depth == 0 {
                continue;
            }
            let stripped = strip_wirth_comments(line, &mut wirth_depth);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if eiffel_lang {
            if line.trim().is_empty() && eiffel_string.is_none() {
                continue;
            }
            let was_string = eiffel_string.is_some();
            let stripped = strip_eiffel_comments(line, &mut eiffel_string);
            if stripped.trim().is_empty() && !was_string {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if turing_lang {
            if line.trim().is_empty() && !turing_block {
                continue;
            }
            let stripped = strip_turing_comments(line, &mut turing_block);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if factor_lang {
            if line.trim().is_empty() && !factor_triple {
                continue;
            }
            let was_triple = factor_triple;
            let stripped = strip_factor_comments(line, &mut factor_triple);
            if stripped.trim().is_empty() && !was_triple {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if self_lang {
            if line.trim().is_empty() && !self_string {
                continue;
            }
            let was_string = self_string;
            let stripped = strip_self_comments(line, &mut self_comment, &mut self_string);
            if stripped.trim().is_empty() && !was_string {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if io_lang {
            if line.trim().is_empty() && !io_triple {
                continue;
            }
            let was_triple = io_triple;
            let stripped = strip_io_comments(line, &mut io_block, &mut io_triple);
            if stripped.trim().is_empty() && !was_triple {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if oz_lang {
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_oz_comments(line, &mut oz_block);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if newspeak_lang {
            if line.trim().is_empty() && !newspeak_string {
                continue;
            }
            let was_string = newspeak_string;
            let stripped = strip_newspeak_comments(line, &mut newspeak_block, &mut newspeak_string);
            if stripped.trim().is_empty() && !was_string {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if agda_lang {
            if line.trim().is_empty() && !agda_string && !agda_pragma {
                continue;
            }
            let was_verbatim = agda_string || agda_pragma;
            let stripped =
                strip_agda_comments(line, &mut agda_block, &mut agda_string, &mut agda_pragma);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if idris_lang {
            if line.trim().is_empty() && idris_string != 2 {
                continue;
            }
            let was_triple = idris_string == 2;
            let stripped = strip_idris_comments(line, &mut idris_block, &mut idris_string);
            if stripped.trim().is_empty() && !was_triple {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if purescript_lang {
            if line.trim().is_empty() && purescript_string != 2 {
                continue;
            }
            let was_triple = purescript_string == 2;
            let stripped =
                strip_purescript_comments(line, &mut purescript_block, &mut purescript_string);
            if stripped.trim().is_empty() && !was_triple {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if lean_lang {
            if line.trim().is_empty() && lean_string == 0 {
                continue;
            }
            let was_string = lean_string != 0;
            let stripped = strip_lean_comments(
                line,
                &mut lean_block,
                &mut lean_string,
                &mut lean_raw_hashes,
            );
            if stripped.trim().is_empty() && !was_string {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if coq_lang {
            if line.trim().is_empty() && !coq_string {
                continue;
            }
            let was_string = coq_string;
            let stripped = strip_coq_comments(line, &mut coq_block, &mut coq_string);
            if stripped.trim().is_empty() && !was_string {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if isabelle_lang {
            let was_verbatim = isabelle_string || isabelle_cartouche > 0 || isabelle_verbatim;
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_isabelle_comments(
                line,
                &mut isabelle_block,
                &mut isabelle_string,
                &mut isabelle_cartouche,
                &mut isabelle_verbatim,
            );
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if sml_lang {
            if line.trim().is_empty() && !sml_string {
                continue;
            }
            let was_string = sml_string;
            let stripped = strip_sml_comments(line, &mut sml_block, &mut sml_string);
            if stripped.trim().is_empty() && !was_string {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if zig_lang {
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_zig_comments(line);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if tcl_lang {
            let was_verbatim = tcl_stack
                .iter()
                .any(|f| matches!(f, TclFrame::Brace(_) | TclFrame::Quote));
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_tcl_comments(line, &mut tcl_stack, &mut tcl_comment_continued);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if batch_lang {
            let was_continued = batch_state.continued;
            if line.trim().is_empty() && !was_continued {
                // A blank line still ends a swallowed comment
                // continuation only if it does not join on.
                if batch_state.swallow {
                    batch_state.swallow = false;
                }
                continue;
            }
            let stripped = strip_batch_comments(line, &mut batch_state);
            if stripped.trim().is_empty() && !was_continued {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if applescript_lang {
            if line.trim().is_empty() && !applescript_string {
                continue;
            }
            let was_string = applescript_string;
            let stripped =
                strip_applescript_comments(line, &mut applescript_block, &mut applescript_string);
            if stripped.trim().is_empty() && !was_string {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if nix_lang {
            let was_verbatim = nix_verbatim(&nix_stack);
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_nix_comments(line, &mut nix_stack);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if gdscript_lang {
            if line.trim().is_empty() && gdscript_triple.is_none() {
                continue;
            }
            let was_triple = gdscript_triple.is_some();
            let stripped = strip_gdscript_comments(line, &mut gdscript_triple);
            if stripped.trim().is_empty() && !was_triple {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if jinja_lang {
            let was_verbatim = jinja_state.raw || jinja_state.string.is_some();
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_jinja_comments(line, &mut jinja_state);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if handlebars_lang {
            let was_verbatim = handlebars_state.raw.is_some() || handlebars_state.string.is_some();
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_handlebars_comments(line, &mut handlebars_state);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if blade_lang {
            let was_verbatim = blade_state.verbatim.is_some() || blade_state.string.is_some();
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_blade_comments(line, &mut blade_state);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if ejs_lang {
            let was_verbatim = ejs_state.string.is_some();
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_ejs_comments(line, &mut ejs_state);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if freemarker_lang {
            let was_verbatim = freemarker_state.noparse_close.is_some()
                || matches!(
                    freemarker_state.stack.last(),
                    Some(FreemarkerFrame::Str { .. })
                );
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_freemarker_comments(line, &mut freemarker_state);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if smarty_lang {
            let was_verbatim = smarty_state.literal.is_some() || smarty_state.string.is_some();
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_smarty_comments(line, &mut smarty_state);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if jsp_lang {
            let was_verbatim = jsp_state.string.is_some()
                || jsp_state.text_block
                || jsp_state.block_comment
                || jsp_state.el_string.is_some();
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_jsp_comments(line, &mut jsp_state);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if erb_lang {
            let was_verbatim = erb_state.string.is_some();
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_erb_comments(line, &mut erb_state);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if twig_lang {
            let was_verbatim = twig_state.verbatim || twig_state.string.is_some();
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_twig_comments(line, &mut twig_state);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if razor_lang {
            let was_verbatim = !razor_state.frames.is_empty();
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_razor_comments(line, &mut razor_state);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if velocity_lang {
            let was_verbatim = velocity_state.unparsed
                || !velocity_state.frames.is_empty()
                || !velocity_state.code.is_empty();
            if line.trim().is_empty() && !was_verbatim {
                continue;
            }
            let stripped = strip_velocity_comments(line, &mut velocity_state);
            if stripped.trim().is_empty() && !was_verbatim {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if roc_lang {
            if line.trim().is_empty() && !roc_triple {
                continue;
            }
            let was_triple = roc_triple;
            let stripped = strip_roc_comments(line, &mut roc_triple);
            if stripped.trim().is_empty() && !was_triple {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if rebol_lang {
            if line.trim().is_empty() && rebol_brace == 0 {
                continue;
            }
            let was_brace = rebol_brace > 0;
            let stripped = strip_rebol_comments(line, &mut rebol_brace);
            if stripped.trim().is_empty() && !was_brace {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if awk_lang {
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_awk_comments(line);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if sas_lang {
            if let Some(four) = sas_state.data {
                // DATALINES/CARDS data is content, blank lines
                // included, until its terminator line.
                out_lines.push(raw.to_string());
                let term = if four { ";;;;" } else { ";" };
                if line.trim() == term {
                    sas_state.data = None;
                    sas_state.at_start = true;
                }
                continue;
            }
            if line.trim().is_empty() && sas_state.string.is_none() {
                continue;
            }
            let stripped = strip_sas_comments(line, &mut sas_state);
            if stripped.trim().is_empty() && sas_state.string.is_none() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if stata_lang {
            if line.trim().is_empty() && stata_block == 0 {
                continue;
            }
            let stripped = strip_stata_comments(line, &mut stata_block, &mut stata_continued);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if vim_lang {
            if let Some((marker, trim)) = vim_heredoc.clone() {
                out_lines.push(raw.to_string());
                let closes = if trim {
                    raw.trim() == marker
                } else {
                    line == marker
                };
                if closes {
                    vim_heredoc = None;
                }
                continue;
            }
            if line.trim().is_empty() {
                continue;
            }
            let (stripped, heredoc) = strip_vim_comments(line, vim9);
            vim_heredoc = heredoc;
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if lisp_lang {
            if lisp_string {
                let stripped =
                    strip_lisp_comments(raw, &mut lisp_block, &mut lisp_string, clojure_lang);
                out_lines.push(stripped);
                continue;
            }
            if lisp_block == 0 && line.trim_start().starts_with("#!") {
                out_lines.push(line.to_string());
                continue;
            }
            if line.trim().is_empty() && lisp_block == 0 {
                continue;
            }
            let stripped =
                strip_lisp_comments(line, &mut lisp_block, &mut lisp_string, clojure_lang);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if pascal_lang {
            if line.trim().is_empty() && pascal_block.is_none() {
                continue;
            }
            let stripped = strip_pascal_comments(line, &mut pascal_block);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if fortran_lang {
            if line.trim().is_empty() {
                continue;
            }
            let stripped = strip_fortran_comments(line);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if matlab_lang {
            if line.trim().is_empty() && matlab_block == 0 {
                continue;
            }
            let stripped = strip_matlab_comments(line, &mut matlab_block);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if octave_lang {
            if line.trim().is_empty() && octave_block.is_none() {
                continue;
            }
            let stripped = strip_octave_comments(line, &mut octave_block);
            if stripped.trim().is_empty() {
                continue;
            }
            out_lines.push(stripped);
            continue;
        }
        if tex_lang {
            if let Some(env) = tex_verbatim.clone() {
                let end_marker = format!("\\end{{{env}}}");
                if let Some(pos) = raw.find(&end_marker) {
                    let cut = pos + end_marker.len();
                    let suffix = strip_tex_line(&raw[cut..]);
                    out_lines.push(format!("{}{}", &raw[..cut], suffix));
                    tex_verbatim = None;
                } else {
                    out_lines.push(raw.to_string());
                }
                continue;
            }
            if tex_comment_env {
                if let Some(pos) = line.find("\\end{comment}") {
                    tex_comment_env = false;
                    let suffix = strip_tex_line(&line[pos + "\\end{comment}".len()..]);
                    if !suffix.trim().is_empty() {
                        if tex_pending_blank && !out_lines.is_empty() {
                            out_lines.push(String::new());
                        }
                        tex_pending_blank = false;
                        out_lines.push(suffix.trim_start().to_string());
                    }
                }
                continue;
            }
            if line.trim().is_empty() {
                tex_pending_blank = true;
                continue;
            }
            let stripped = strip_tex_line(line);
            if stripped.trim().is_empty() {
                // Comment-only line: no paragraph break.
                continue;
            }
            if let Some(pos) = stripped.find("\\begin{comment}") {
                let prefix = stripped[..pos].trim_end();
                if !prefix.is_empty() {
                    if tex_pending_blank && !out_lines.is_empty() {
                        out_lines.push(String::new());
                    }
                    out_lines.push(prefix.to_string());
                }
                tex_pending_blank = false;
                tex_comment_env = true;
                continue;
            }
            if tex_pending_blank && !out_lines.is_empty() {
                out_lines.push(String::new());
            }
            tex_pending_blank = false;
            for env in [
                "verbatim",
                "Verbatim",
                "BVerbatim",
                "LVerbatim",
                "lstlisting",
                "minted",
                "alltt",
            ] {
                if stripped.contains(&format!("\\begin{{{env}}}")) {
                    tex_verbatim = Some(env.to_string());
                    break;
                }
            }
            out_lines.push(stripped);
            continue;
        }
        if hash_lang {
            if perl_lang {
                if in_data_section {
                    out_lines.push(raw.to_string());
                    continue;
                }
                if in_perl_pod {
                    if perl_pod_directive(line) == Some("cut") {
                        in_perl_pod = false;
                    }
                    continue;
                }
                match perl_pod_directive(line) {
                    Some("cut") | None => {}
                    Some(_) => {
                        in_perl_pod = true;
                        continue;
                    }
                }
                if line == "__END__" || line == "__DATA__" {
                    in_data_section = true;
                    out_lines.push(line.to_string());
                    continue;
                }
            }
            if ruby_lang {
                if in_data_section {
                    out_lines.push(raw.to_string());
                    continue;
                }
                let at_col0 = |kw: &str| {
                    line.strip_prefix(kw)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
                };
                if in_ruby_block {
                    if at_col0("=end") {
                        in_ruby_block = false;
                    }
                    continue;
                }
                if at_col0("=begin") {
                    in_ruby_block = true;
                    continue;
                }
                if line == "__END__" {
                    in_data_section = true;
                    out_lines.push(line.to_string());
                    continue;
                }
            }
            if elixir_lang {
                if let Some(q) = elixir_heredoc {
                    let triple: String = [q, q, q].iter().collect();
                    let trimmed = raw.trim_start();
                    if let Some(rest) = trimmed.strip_prefix(triple.as_str()) {
                        elixir_heredoc = None;
                        let indent = &raw[..raw.len() - trimmed.len()];
                        let stripped = strip_elixir_comments(rest, &mut elixir_heredoc);
                        out_lines.push(format!("{indent}{triple}{stripped}"));
                    } else {
                        out_lines.push(raw.to_string());
                    }
                    continue;
                }
                if line.trim_start().starts_with("#!") {
                    out_lines.push(line.to_string());
                    continue;
                }
                if line.trim().is_empty() {
                    continue;
                }
                let stripped = strip_elixir_comments(line, &mut elixir_heredoc);
                if stripped.trim().is_empty() {
                    continue;
                }
                out_lines.push(stripped);
                continue;
            }
            if julia_lang {
                if julia_depth == 0
                    && in_triple_quote.is_none()
                    && line.trim_start().starts_with("#!")
                {
                    out_lines.push(line.to_string());
                    continue;
                }
                if line.trim().is_empty() && in_triple_quote.is_none() {
                    continue;
                }
                let was_in_triple = in_triple_quote.is_some();
                let stripped = strip_julia_comments(line, &mut julia_depth, &mut in_triple_quote);
                if stripped.trim().is_empty() && !was_in_triple {
                    continue;
                }
                out_lines.push(stripped);
                continue;
            }
            if powershell_lang {
                if let Some(q) = ps_here {
                    // Here-string body is content verbatim until
                    // the closing quote-@ at column 0; code after
                    // it on that line is processed normally.
                    let close: String = [q, '@'].iter().collect();
                    if let Some(rest) = raw.strip_prefix(close.as_str()) {
                        ps_here = None;
                        let stripped = strip_powershell_comments(rest, &mut ps_block, &mut ps_here);
                        out_lines.push(format!("{close}{stripped}"));
                    } else {
                        out_lines.push(raw.to_string());
                    }
                    continue;
                }
                if !ps_block && line.trim_start().starts_with("#!") {
                    out_lines.push(line.to_string());
                    continue;
                }
                if line.trim().is_empty() && !ps_block {
                    continue;
                }
                let stripped = strip_powershell_comments(line, &mut ps_block, &mut ps_here);
                if stripped.trim().is_empty() {
                    continue;
                }
                out_lines.push(stripped);
                continue;
            }
            if in_triple_quote.is_none()
                && line.trim_start().starts_with('#')
                && !line.trim_start().starts_with("#!")
            {
                continue;
            }
            if line.trim().is_empty() && in_triple_quote.is_none() {
                continue;
            }
            if !triple_lang {
                in_triple_quote = None;
            }
            let was_in_triple = in_triple_quote.is_some();
            let stripped = if line.trim_start().starts_with("#!") && in_triple_quote.is_none() {
                line.to_string()
            } else {
                strip_hash_comment(
                    line,
                    &mut in_triple_quote,
                    matches!(lang_lower.as_str(), "python" | "py"),
                )
            };
            if stripped.trim().is_empty() && !was_in_triple {
                continue;
            }
            if shell_lang {
                // Bodies start on the next line, in opener order.
                for (label, strip_tabs) in shell_heredoc_labels(&stripped) {
                    in_heredoc.push((label, Some(strip_tabs)));
                }
            }
            if ruby_lang {
                label_heredocs.extend(ruby_heredoc_labels(&stripped));
            }
            if perl_lang {
                label_heredocs.extend(perl_heredoc_labels(&stripped));
            }
            out_lines.push(stripped);
            continue;
        }
        // String-aware comment strip for C-like languages. A line
        // that starts inside a template/raw string is string content
        // until the closing backtick: keep it verbatim (trailing
        // space included), so use the raw line, not the trimmed one.
        let started_in_template = in_template || !js_template.is_empty();
        let started_in_raw = in_raw.is_some();
        let started_in_lua_string = matches!(in_lua_long, Some((false, _)));
        let started_in_markup_raw = in_cdata || in_raw_text.is_some();
        let started_in_quoted = in_quoted.is_some();
        let started_in_fs_string = in_verbatim
            || in_interp_verbatim.is_some()
            || in_interp_regular.is_some()
            || in_regular_fs
            || in_triple_fs.is_some()
            || in_cs_raw.is_some()
            || in_text_block.is_some()
            || in_swift_raw.is_some()
            || in_swift_regex.is_some();
        let line_start_in_tag = in_tag;
        let line_start_markup_quote = markup_quote;
        let bytes: Vec<char> = if started_in_template
            || started_in_raw
            || started_in_lua_string
            || started_in_markup_raw
            || started_in_quoted
            || started_in_fs_string
        {
            raw.chars().collect()
        } else {
            line.chars().collect()
        };
        let mut s = String::new();
        let mut i = 0;
        let mut quote: Option<char> = if started_in_template && js_template.is_empty() {
            Some('`')
        } else if markup_lang {
            markup_quote
        } else {
            None
        };
        while i < bytes.len() {
            let c = bytes[i];
            let next = bytes.get(i + 1).copied();
            if !js_template.is_empty() {
                // Inside a JS/TS template literal (possibly in a
                // `${...}` hole spanning lines): copy verbatim
                // until the outermost backtick closes, then let
                // the rest of the line process normally.
                let end = js_template_scan(&bytes, i, &mut js_template);
                s.extend(&bytes[i..end]);
                i = end;
                continue;
            }
            if !cs_hole.is_empty() {
                // Hole spanning lines inside a C#/F# body: scan
                // as code (nested strings/comments tracked across
                // lines) so a nested string closing later cannot
                // close the outer body and truncate at a `//`.
                let end = cs_hole_scan(&bytes, i, &mut cs_hole);
                s.extend(&bytes[i..end]);
                i = end;
                continue;
            }
            if block_depth > 0 {
                if nested_block_lang && c == '/' && next == Some('*') {
                    block_depth += 1;
                    i += 2;
                } else if c == '*' && next == Some('/') {
                    block_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if brace_depth > 0 {
                if c == '{' && next == Some('-') {
                    brace_depth += 1;
                    i += 2;
                } else if c == '-' && next == Some('}') {
                    brace_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if paren_depth > 0 {
                if c == '(' && next == Some('*') {
                    paren_depth += 1;
                    i += 2;
                } else if c == '*' && next == Some(')') {
                    paren_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if let Some(id) = &in_quoted {
                // Quoted string content verbatim until `|id}`.
                let close: Vec<char> = format!("|{id}}}").chars().collect();
                if bytes[i..].starts_with(&close) {
                    s.extend(&close);
                    i += close.len();
                    in_quoted = None;
                } else {
                    s.push(c);
                    i += 1;
                }
                continue;
            }
            if let Some(fsharp) = in_interp_verbatim {
                // Multi-line interpolated verbatim body: text is
                // verbatim (`""` escape, `{{`/`}}` literal), but a
                // `{...}` hole is code — a nested string inside
                // one must not close the body at its first quote,
                // or a `//` inside the hole truncates the line.
                // A hole spanning lines is tracked as code across
                // lines (cs_hole), not as literal body text.
                if c == '{' && next == Some('{') || c == '}' && next == Some('}') {
                    s.extend(&bytes[i..i + 2]);
                    i += 2;
                } else if c == '{' {
                    match csharp_hole_end(&bytes, i + 1, fsharp, 1) {
                        Some(end) => {
                            s.extend(&bytes[i..end]);
                            i = end;
                        }
                        None => {
                            cs_hole.push(CsHoleFrame::Code {
                                depth: 0,
                                close_braces: 1,
                                fsharp,
                            });
                            s.push(c);
                            i += 1;
                        }
                    }
                } else if c == '"' && next == Some('"') {
                    s.extend(&bytes[i..i + 2]);
                    i += 2;
                } else {
                    s.push(c);
                    i += 1;
                    if c == '"' {
                        in_interp_verbatim = None;
                    }
                }
                continue;
            }
            if let Some(fsharp) = in_interp_regular {
                // Multi-line interpolated regular body: text is
                // verbatim (backslash escapes, `{{`/`}}` literal),
                // but a `{...}` hole is code — in C# 11 / F# a
                // hole may span lines, and a nested string inside
                // one must not close the body at its first quote,
                // or a `//` after the hole truncates the line.
                // A hole spanning lines is tracked as code across
                // lines (cs_hole), not as literal body text.
                if c == '\\' {
                    s.push(c);
                    if let Some(n) = next {
                        s.push(n);
                        i += 2;
                    } else {
                        i += 1;
                    }
                } else if (c == '{' && next == Some('{')) || (c == '}' && next == Some('}')) {
                    s.extend(&bytes[i..i + 2]);
                    i += 2;
                } else if c == '{' {
                    match csharp_hole_end(&bytes, i + 1, fsharp, 1) {
                        Some(end) => {
                            s.extend(&bytes[i..end]);
                            i = end;
                        }
                        None => {
                            cs_hole.push(CsHoleFrame::Code {
                                depth: 0,
                                close_braces: 1,
                                fsharp,
                            });
                            s.push(c);
                            i += 1;
                        }
                    }
                } else {
                    s.push(c);
                    i += 1;
                    if c == '"' {
                        in_interp_regular = None;
                    }
                }
                continue;
            }
            if in_regular_fs {
                // Plain F# string content verbatim across lines:
                // backslash escapes, a lone `"` closes, and blank
                // lines / space runs / `//` / `(*` inside are data.
                if c == '\\' {
                    s.push(c);
                    if let Some(n) = next {
                        s.push(n);
                        i += 2;
                    } else {
                        i += 1;
                    }
                } else {
                    s.push(c);
                    i += 1;
                    if c == '"' {
                        in_regular_fs = false;
                    }
                }
                continue;
            }
            if in_verbatim {
                // Verbatim string content verbatim: `""` is an
                // escaped quote, a lone `"` closes, backslashes and
                // `//`/`(*` inside are literal text.
                s.push(c);
                if c == '"' {
                    if next == Some('"') {
                        s.push('"');
                        i += 2;
                    } else {
                        in_verbatim = false;
                        i += 1;
                    }
                } else {
                    i += 1;
                }
                continue;
            }
            if let Some(interpolated) = in_triple_fs {
                // Triple-quoted string content verbatim until
                // `"""`. In an interpolated `$"""..."""`
                // body a `{...}` hole is code (`{{`/`}}` literal):
                // a nested triple-quoted string inside one must
                // not close the body early, or a `//` inside the
                // hole truncates the line. A hole spanning lines
                // is tracked as code across lines (cs_hole), not
                // as literal body text.
                if interpolated
                    && ((c == '{' && next == Some('{')) || (c == '}' && next == Some('}')))
                {
                    s.extend(&bytes[i..i + 2]);
                    i += 2;
                } else if interpolated && c == '{' {
                    match csharp_hole_end(&bytes, i + 1, true, 1) {
                        Some(end) => {
                            s.extend(&bytes[i..end]);
                            i = end;
                        }
                        None => {
                            cs_hole.push(CsHoleFrame::Code {
                                depth: 0,
                                close_braces: 1,
                                fsharp: true,
                            });
                            s.push(c);
                            i += 1;
                        }
                    }
                } else if c == '"' && next == Some('"') && bytes.get(i + 2) == Some(&'"') {
                    s.extend(&bytes[i..i + 3]);
                    i += 3;
                    in_triple_fs = None;
                } else {
                    s.push(c);
                    i += 1;
                }
                continue;
            }
            if let Some((quotes, dollars)) = in_cs_raw {
                // Raw string content verbatim until a run of at
                // least `quotes` quotes; shorter runs are content.
                // In an interpolated raw string a run of at least
                // `dollars` `{`s opens a hole scanned as code, so
                // a nested raw string inside one cannot close the
                // body early and truncate at a `//` in the hole.
                // A hole spanning lines is tracked as code across
                // lines (cs_hole), not as literal body text.
                if dollars > 0 && c == '{' {
                    let run = bytes[i..].iter().take_while(|c| **c == '{').count();
                    if run >= dollars {
                        match csharp_hole_end(&bytes, i + run, false, dollars) {
                            Some(end) => {
                                s.extend(&bytes[i..end]);
                                i = end;
                            }
                            None => {
                                cs_hole.push(CsHoleFrame::Code {
                                    depth: run - dollars,
                                    close_braces: dollars,
                                    fsharp: false,
                                });
                                s.extend(&bytes[i..i + run]);
                                i += run;
                            }
                        }
                    } else {
                        s.extend(&bytes[i..i + run]);
                        i += run;
                    }
                } else if c == '"' {
                    let run = bytes[i..].iter().take_while(|c| **c == '"').count();
                    s.extend(&bytes[i..i + run]);
                    i += run;
                    if run >= quotes {
                        in_cs_raw = None;
                    }
                } else {
                    s.push(c);
                    i += 1;
                }
                continue;
            }
            if let Some((q, escapes, interpolated)) = in_text_block {
                // Text-block content verbatim until the closing
                // triple quote; an escaped quote (where the
                // language has escapes) is content, not a close.
                // A `${...}` hole is code: a triple-quoted string
                // inside one must not close the outer body, or
                // the `//` after it truncates the line.
                if !text_hole.is_empty() {
                    // Hole spanning lines: scan as code (nested
                    // strings/comments tracked across lines) so a
                    // nested triple-quoted string cannot close
                    // the outer body and truncate at a `//`.
                    let end = text_hole_scan(
                        &bytes,
                        i,
                        &mut text_hole,
                        text_hole_swift,
                        dollar_kind.unwrap_or(0),
                    );
                    s.extend(&bytes[i..end]);
                    i = end;
                    continue;
                }
                if interpolated && dollar_kind == Some(1) && c == '$' && next == Some('$') {
                    // Scala `$$` is a literal dollar, no hole.
                    s.extend(&bytes[i..i + 2]);
                    i += 2;
                    continue;
                }
                if interpolated && c == '$' && next == Some('{') {
                    match dollar_kind.and_then(|kind| dollar_hole_end(&bytes, i + 2, kind)) {
                        Some(end) => {
                            s.extend(&bytes[i..end]);
                            i = end;
                        }
                        None => {
                            // Hole spans lines: track it as code
                            // across lines instead of falling
                            // through to literal body text.
                            text_hole.push(TextHoleFrame::Code(1));
                            text_hole_swift = false;
                            s.extend(&bytes[i..i + 2]);
                            i += 2;
                        }
                    }
                    continue;
                }
                if swift_lang && c == '\\' && next == Some('(') {
                    match swift_interpolation_end(&bytes, i + 2) {
                        Some(end) => {
                            s.extend(&bytes[i..end]);
                            i = end;
                        }
                        None => {
                            text_hole.push(TextHoleFrame::Code(1));
                            text_hole_swift = true;
                            s.extend(&bytes[i..i + 2]);
                            i += 2;
                        }
                    }
                    continue;
                }
                if escapes && c == '\\' {
                    s.push(c);
                    if let Some(n) = next {
                        s.push(n);
                        i += 2;
                    } else {
                        i += 1;
                    }
                } else if c == q && next == Some(q) && bytes.get(i + 2) == Some(&q) {
                    s.extend(&bytes[i..i + 3]);
                    i += 3;
                    in_text_block = None;
                } else {
                    s.push(c);
                    i += 1;
                }
                continue;
            }
            if let Some((hashes, multiline)) = in_swift_raw {
                // Swift raw-string content verbatim until the
                // matching quote(s)+hashes; a bare quote or
                // `"""` without the hashes is content.
                if let Some(len) = swift_raw_close_len(&bytes, i, hashes, multiline) {
                    s.extend(&bytes[i..i + len]);
                    i += len;
                    in_swift_raw = None;
                } else {
                    s.push(c);
                    i += 1;
                }
                continue;
            }
            if let Some(hashes) = in_swift_regex {
                // Extended-regex content verbatim until the
                // matching slash+hashes; a bare `/` or `//`
                // inside is pattern, and `\/#` is escaped.
                if c == '\\' {
                    s.push(c);
                    if let Some(n) = next {
                        s.push(n);
                        i += 2;
                    } else {
                        i += 1;
                    }
                } else if let Some(len) = swift_regex_close_len(&bytes, i, hashes) {
                    s.extend(&bytes[i..i + len]);
                    i += len;
                    in_swift_regex = None;
                } else {
                    s.push(c);
                    i += 1;
                }
                continue;
            }
            if in_pragma {
                if c == '#' && next == Some('-') && bytes.get(i + 2) == Some(&'}') {
                    s.extend(&bytes[i..i + 3]);
                    i += 3;
                    in_pragma = false;
                } else {
                    s.push(c);
                    i += 1;
                }
                continue;
            }
            if let Some((is_comment, level)) = in_lua_long {
                // Inside a Lua long string/comment until ]=level].
                let closes = c == ']'
                    && (0..level).all(|k| bytes.get(i + 1 + k) == Some(&'='))
                    && bytes.get(i + 1 + level) == Some(&']');
                if closes {
                    if !is_comment {
                        s.extend(&bytes[i..i + level + 2]);
                    }
                    i += level + 2;
                    in_lua_long = None;
                } else {
                    if !is_comment {
                        s.push(c);
                    }
                    i += 1;
                }
                continue;
            }
            if let Some(hashes) = in_raw {
                // Inside a Rust raw string everything is content
                // until the closing quote + matching hashes.
                if rust_raw_closes(&bytes, i, hashes) {
                    s.extend(&bytes[i..i + 1 + hashes]);
                    i += 1 + hashes;
                    in_raw = None;
                } else {
                    s.push(c);
                    i += 1;
                }
                continue;
            }
            if in_html_comment {
                if c == '-' && next == Some('-') && bytes.get(i + 2) == Some(&'>') {
                    in_html_comment = false;
                    i += 3;
                } else {
                    i += 1;
                }
                continue;
            }
            if in_cdata {
                // CDATA is character data: `<!--` inside is text.
                s.push(c);
                if c == ']' && next == Some(']') && bytes.get(i + 2) == Some(&'>') {
                    s.extend(&bytes[i + 1..i + 3]);
                    i += 3;
                    in_cdata = false;
                } else {
                    i += 1;
                }
                continue;
            }
            if let Some(name) = in_raw_text {
                // Raw-text content verbatim until its closing tag;
                // `<!--`, `//` and blank lines inside are content.
                let closes = c == '<'
                    && next == Some('/')
                    && bytes
                        .get(i + 2..i + 2 + name.len())
                        .is_some_and(|t| t.iter().collect::<String>().eq_ignore_ascii_case(name))
                    && matches!(
                        bytes.get(i + 2 + name.len()),
                        None | Some('>' | '/' | ' ' | '\t')
                    );
                if closes {
                    in_raw_text = None;
                    // Fall through: process the closing tag normally.
                } else {
                    s.push(c);
                    i += 1;
                    continue;
                }
            }
            if let Some(q) = quote {
                s.push(c);
                // Go raw strings have no escapes: a backslash before
                // the closing backtick is literal content. Markup
                // attribute values have no backslash escapes either.
                if c == '\\' && !(go_raw && q == '`') && !markup_lang {
                    if let Some(n) = next {
                        s.push(n);
                        i += 2;
                        continue;
                    }
                } else if c == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if rust_lang {
                if let Some((hashes, content_start)) = rust_raw_open(&bytes, i, s.chars().last()) {
                    // Copy the opener, then let the in_raw branch
                    // above copy content verbatim (possibly across
                    // lines) until the matching close.
                    s.extend(&bytes[i..content_start]);
                    i = content_start;
                    in_raw = Some(hashes);
                    continue;
                }
                if c == '\'' && rust_lifetime(&bytes, i) {
                    s.push(c);
                    i += 1;
                    continue;
                }
            }
            if css_lang {
                if let Some(end) = css_url_end(&bytes, i, s.chars().last()) {
                    s.extend(&bytes[i..end]);
                    i = end;
                    continue;
                }
            }
            if paren_comment_lang && c == '(' && next == Some('*') && bytes.get(i + 2) != Some(&')')
            {
                if !s.is_empty() && !s.ends_with(char::is_whitespace) {
                    s.push(' ');
                }
                paren_depth = 1;
                i += 2;
                continue;
            }
            if fsharp_lang {
                // Verbatim / triple-quoted string openers, including
                // interpolated $@"...", @$"..." and $"""..."""
                // forms; the state branches above copy the body.
                let verbatim_open = (c == '@' && next == Some('"'))
                    || ((c == '$' && next == Some('@')) || (c == '@' && next == Some('$')))
                        && bytes.get(i + 2) == Some(&'"');
                let triple_open = (c == '"' && next == Some('"') && bytes.get(i + 2) == Some(&'"'))
                    || (c == '$'
                        && next == Some('"')
                        && bytes.get(i + 2) == Some(&'"')
                        && bytes.get(i + 3) == Some(&'"'));
                if verbatim_open || triple_open {
                    let open_len = if c == '@' && next == Some('"') {
                        2
                    } else if triple_open && c == '"' {
                        3
                    } else if triple_open {
                        4
                    } else {
                        3
                    };
                    // Interpolated verbatim closing on this line:
                    // copy whole so a hole containing a nested
                    // string is not cut at a `//` inside the hole;
                    // a multi-line body uses the state branch.
                    if verbatim_open && open_len == 3 {
                        if let Some(end) = csharp_string_end(&bytes, i + open_len, 5, 0, true, 0) {
                            s.extend(&bytes[i..end]);
                            i = end;
                            continue;
                        }
                    }
                    if triple_open && c == '$' {
                        // Interpolated triple closing on this line:
                        // copy whole so a hole containing a nested
                        // triple-quoted string is not cut at a `//`
                        // inside the hole; a multi-line body uses
                        // the state branch.
                        if let Some(end) = csharp_string_end(&bytes, i + open_len, 7, 3, true, 1) {
                            s.extend(&bytes[i..end]);
                            i = end;
                            continue;
                        }
                    }
                    s.extend(&bytes[i..i + open_len]);
                    i += open_len;
                    if verbatim_open && open_len == 3 {
                        in_interp_verbatim = Some(true);
                    } else if verbatim_open {
                        in_verbatim = true;
                    } else {
                        in_triple_fs = Some(c == '$');
                    }
                    continue;
                }
                if c == '$' && next == Some('"') && bytes.get(i + 2) != Some(&'"') {
                    // Interpolated $"...": copy whole if it closes
                    // on this line (holes scanned as code);
                    // otherwise a hole spans lines, so the state
                    // branch above tracks it as code.
                    if let Some(end) = csharp_string_end(&bytes, i + 2, 2, 0, true, 0) {
                        s.extend(&bytes[i..end]);
                        i = end;
                    } else {
                        s.extend(&bytes[i..i + 2]);
                        i += 2;
                        in_interp_regular = Some(true);
                    }
                    continue;
                }
                if c == '"' {
                    // Plain "..." string: F# allows it to span
                    // lines, so one that does not close here uses
                    // the state branch above; without it the next
                    // lines were minified as code (blank lines
                    // dropped, spaces collapsed, `(* ... *)` text
                    // removed), corrupting the string.
                    if let Some(end) = csharp_string_end(&bytes, i + 1, 3, 0, true, 0) {
                        s.extend(&bytes[i..end]);
                        i = end;
                    } else {
                        s.push(c);
                        i += 1;
                        in_regular_fs = true;
                    }
                    continue;
                }
                if c == '\'' && rust_lifetime(&bytes, i) {
                    // Type variable 'T, not a char literal.
                    s.push(c);
                    i += 1;
                    continue;
                }
            }
            if swift_lang {
                if let Some((hashes, content_start, multiline)) = swift_raw_open(&bytes, i) {
                    // A single-line raw string that closes here is
                    // copied whole so an interpolation hole
                    // containing `"#` cannot close it early;
                    // otherwise the state branch copies the body.
                    if !multiline {
                        if let Some(end) = swift_string_end(&bytes, content_start, hashes, false) {
                            s.extend(&bytes[i..end]);
                            i = end;
                            continue;
                        }
                    }
                    s.extend(&bytes[i..content_start]);
                    i = content_start;
                    in_swift_raw = Some((hashes, multiline));
                    continue;
                }
                if let Some((hashes, content_start)) = swift_regex_open(&bytes, i) {
                    s.extend(&bytes[i..content_start]);
                    i = content_start;
                    in_swift_regex = Some(hashes);
                    continue;
                }
                if c == '"' && !(next == Some('"') && bytes.get(i + 2) == Some(&'"')) {
                    // Plain string: copy whole if it closes on
                    // this line so interpolation holes containing
                    // nested strings are not cut at a `//` inside
                    // the hole; otherwise fall through to the
                    // plain quote handling below.
                    if let Some(end) = swift_string_end(&bytes, i + 1, 0, false) {
                        s.extend(&bytes[i..end]);
                        i = end;
                        continue;
                    }
                }
            }
            if let Some(kind) = dollar_kind {
                // Single-line string: copy whole if it closes on
                // this line so `${...}` holes containing nested
                // strings are not cut at a `//` inside the hole;
                // otherwise fall through to plain quote handling.
                // Dart raw strings have no holes/escapes, so a
                // `${...}` or `\"` inside one is literal text.
                let dart_raw = kind == 2
                    && c == 'r'
                    && matches!(next, Some('"' | '\''))
                    && !(bytes.get(i + 2) == next.as_ref() && bytes.get(i + 3) == next.as_ref())
                    && !matches!(s.chars().last(), Some(p) if p.is_ascii_alphanumeric() || p == '_' || p == '$');
                if dart_raw {
                    let q = next.unwrap();
                    if let Some(end) = bytes[i + 2..].iter().position(|n| *n == q) {
                        s.extend(&bytes[i..i + 3 + end]);
                        i += 3 + end;
                        continue;
                    }
                } else if (c == '"' || (kind == 2 && c == '\''))
                    && !(next == Some(c) && bytes.get(i + 2) == Some(&c))
                {
                    if let Some(end) = dollar_string_end(&bytes, i + 1, c, kind) {
                        s.extend(&bytes[i..end]);
                        i = end;
                        continue;
                    }
                }
            }
            if text_block_lang {
                // Triple-quote opener (Dart also single-quote
                // triples and raw-prefixed forms); the state
                // branch above copies the body verbatim.
                let dart_raw = dart_lang
                    && c == 'r'
                    && matches!(next, Some('"' | '\''))
                    && bytes.get(i + 2) == next.as_ref()
                    && bytes.get(i + 3) == next.as_ref()
                    && !matches!(s.chars().last(), Some(p) if p.is_ascii_alphanumeric() || p == '_' || p == '$');
                let triple = (c == '"' && next == Some('"') && bytes.get(i + 2) == Some(&'"'))
                    || (dart_lang
                        && c == '\''
                        && next == Some('\'')
                        && bytes.get(i + 2) == Some(&'\''));
                if dart_raw || triple {
                    let (open_len, q, escapes) = if dart_raw {
                        (4, next.unwrap(), false)
                    } else {
                        (3, c, text_block_escapes)
                    };
                    // Interpolated triple body: copy whole if it
                    // closes on this line so a triple-quoted
                    // string inside a `${...}` hole does not
                    // close the outer body early (the `//` after
                    // it then truncated the line). Otherwise the
                    // state branch scans holes line by line.
                    let interpolated = !dart_raw
                        && dollar_kind.is_some_and(|kind| dollar_triple_interpolated(&s, kind));
                    if interpolated {
                        if let Some(end) =
                            dollar_kind.and_then(|kind| dollar_triple_end(&bytes, i + 3, c, kind))
                        {
                            s.extend(&bytes[i..end]);
                            i = end;
                            continue;
                        }
                    }
                    s.extend(&bytes[i..i + open_len]);
                    i += open_len;
                    in_text_block = Some((q, escapes, interpolated));
                    continue;
                }
            }
            if csharp_lang {
                if let Some((kind, open_len, quotes, dollars)) =
                    csharp_string_open(&bytes, i, false)
                {
                    if kind == 2 || kind == 5 {
                        // Interpolated (verbatim or not): copy
                        // whole if it closes on this line so holes
                        // containing nested strings are not cut at
                        // a `//` inside the hole. A multi-line
                        // interpolated verbatim body falls back to
                        // the verbatim state branch; a plain
                        // interpolated string whose hole spans
                        // lines (C# 11) uses the regular state
                        // branch.
                        if let Some(end) =
                            csharp_string_end(&bytes, i + open_len, kind, quotes, false, dollars)
                        {
                            s.extend(&bytes[i..end]);
                            i = end;
                            continue;
                        }
                        s.extend(&bytes[i..i + open_len]);
                        i += open_len;
                        if kind == 5 {
                            in_interp_verbatim = Some(false);
                        } else {
                            in_interp_regular = Some(false);
                        }
                        continue;
                    } else {
                        s.extend(&bytes[i..i + open_len]);
                        i += open_len;
                        if kind == 0 {
                            in_verbatim = true;
                        } else {
                            in_cs_raw = Some((quotes, dollars));
                        }
                        continue;
                    }
                }
            }
            if paren_lang {
                if c == '{' {
                    // Quoted string `{id|...|id}` (id may be empty).
                    let mut j = i + 1;
                    while bytes
                        .get(j)
                        .is_some_and(|n| n.is_ascii_lowercase() || n.is_ascii_digit() || *n == '_')
                    {
                        j += 1;
                    }
                    if bytes.get(j) == Some(&'|') {
                        s.extend(&bytes[i..=j]);
                        in_quoted = Some(bytes[i + 1..j].iter().collect());
                        i = j + 1;
                        continue;
                    }
                }
                if c == '\'' && rust_lifetime(&bytes, i) {
                    // Type variable `'a`, not a char literal.
                    s.push(c);
                    i += 1;
                    continue;
                }
            }
            if brace_lang && c == '{' && next == Some('-') {
                if bytes.get(i + 2) == Some(&'#') {
                    s.extend(&bytes[i..i + 3]);
                    i += 3;
                    in_pragma = true;
                } else {
                    if !s.is_empty() && !s.ends_with(char::is_whitespace) {
                        s.push(' ');
                    }
                    brace_depth = 1;
                    i += 2;
                }
                continue;
            }
            if dash_lang && c == '-' && next == Some('-') {
                // Lua --[[...]] / --[=[...]=] long comment spans lines;
                // any other `--` comments out the rest of the line.
                if lua_lang && bytes.get(i + 2) == Some(&'[') {
                    let mut level = 0;
                    while bytes.get(i + 3 + level) == Some(&'=') {
                        level += 1;
                    }
                    if bytes.get(i + 3 + level) == Some(&'[') {
                        if !s.is_empty() && !s.ends_with(char::is_whitespace) {
                            s.push(' ');
                        }
                        in_lua_long = Some((true, level));
                        i += 4 + level;
                        continue;
                    }
                }
                break;
            }
            if lua_lang && c == '[' {
                // Lua long string [[...]] / [=[...]=]: content verbatim.
                let mut level = 0;
                while bytes.get(i + 1 + level) == Some(&'=') {
                    level += 1;
                }
                if bytes.get(i + 1 + level) == Some(&'[') {
                    s.extend(&bytes[i..i + level + 2]);
                    in_lua_long = Some((false, level));
                    i += level + 2;
                    continue;
                }
            }
            if php_lang {
                if let Some(label) = php_heredoc_label(&bytes, i) {
                    // Opener ends the line; the body starts next
                    // line and is kept verbatim until the label.
                    s.extend(&bytes[i..]);
                    in_heredoc.push((label, None));
                    break;
                }
                if c == '#' && next != Some('[') {
                    break;
                }
            }
            if markup_lang && c == '<' && !in_tag {
                if next == Some('!')
                    && bytes.get(i + 2) == Some(&'-')
                    && bytes.get(i + 3) == Some(&'-')
                {
                    // Removing a markup comment must not add a
                    // space: `a<!--x-->b` renders as `ab`.
                    in_html_comment = true;
                    i += 4;
                    continue;
                }
                if bytes[i..].starts_with(&['<', '!', '[', 'C', 'D', 'A', 'T', 'A', '[']) {
                    s.extend(&bytes[i..i + 9]);
                    i += 9;
                    in_cdata = true;
                    continue;
                }
                let closing = next == Some('/');
                let name_start = if closing { i + 2 } else { i + 1 };
                if matches!(bytes.get(name_start), Some(n) if n.is_ascii_alphabetic())
                    || matches!(next, Some('!' | '?'))
                {
                    in_tag = true;
                    pending_raw_text = None;
                    if !closing {
                        let name: String = bytes[name_start..]
                            .iter()
                            .take_while(|n| n.is_ascii_alphanumeric())
                            .collect::<String>()
                            .to_ascii_lowercase();
                        pending_raw_text = match name.as_str() {
                            "pre" => Some("pre"),
                            "textarea" => Some("textarea"),
                            "script" => Some("script"),
                            "style" => Some("style"),
                            _ => None,
                        };
                    }
                    s.push(c);
                    i += 1;
                    continue;
                }
                // A bare `<` in text (`a < b`) is literal.
                s.push(c);
                i += 1;
                continue;
            }
            if markup_lang && c == '>' && in_tag {
                in_tag = false;
                if let Some(name) = pending_raw_text.take() {
                    // `<script ... />` is self-closed (XHTML/SVG
                    // author intent); otherwise raw text follows.
                    if !s.trim_end().ends_with('/') {
                        in_raw_text = Some(name);
                    }
                }
                s.push(c);
                i += 1;
                continue;
            }
            if js_lang && c == '`' {
                // Template literal: scan `${...}` holes as code
                // so a nested template inside one does not close
                // the outer string and truncate at a `//` in the
                // hole. Still open at line end: the frame stack
                // carries over to the next line.
                js_template.push(JsTemplateFrame::Text);
                let end = js_template_scan(&bytes, i + 1, &mut js_template);
                s.extend(&bytes[i..end]);
                i = end;
                continue;
            }
            if (c == '"' || c == '\'' || c == '`') && (!markup_lang || in_tag) {
                // Apostrophes in prose-like code are rare; treat ' as quote
                // only when it looks like a char/string start. In
                // markup only attribute values are quoted strings.
                quote = Some(c);
                s.push(c);
                i += 1;
                continue;
            }
            if c == '/'
                && next == Some('/')
                && !plain_css
                && !dash_lang
                && !markup_lang
                && !paren_lang
            {
                break;
            }
            if c == '/'
                && next == Some('*')
                && (!dash_lang || sql_lang)
                && !markup_lang
                && !paren_comment_lang
            {
                // A block comment is a token separator: removing it
                // must not glue the surrounding tokens together
                // (`int/**/count` -> `intcount`, `a-/*c*/-b` ->
                // `a--b`). Leave one space; the collapse pass below
                // tidies it up.
                if !s.is_empty() && !s.ends_with(char::is_whitespace) {
                    s.push(' ');
                }
                block_depth = 1;
                i += 2;
                continue;
            }
            if c == '/'
                && !css_lang
                && !dash_lang
                && !php_lang
                && !markup_lang
                && !paren_comment_lang
                && !csharp_lang
                && (!text_block_lang || swift_lang)
                && regex_can_start(&s)
            {
                // Regex literal: copy verbatim so a `//` or quote
                // inside it is not mistaken for comment/string.
                // Swift bare regexes have no flags and must close
                // on the line; otherwise the slash is division.
                let end = if swift_lang {
                    swift_bare_regex_end(&bytes, i)
                } else {
                    Some(regex_end(&bytes, i))
                };
                if let Some(end) = end {
                    s.extend(&bytes[i..end]);
                    i = end;
                    continue;
                }
            }
            s.push(c);
            i += 1;
        }
        in_template = template_lang && (quote == Some('`') || !js_template.is_empty());
        if markup_lang {
            // An attribute value may span lines.
            markup_quote = quote;
        }
        if started_in_template
            || started_in_raw
            || started_in_lua_string
            || started_in_markup_raw
            || started_in_quoted
            || started_in_fs_string
        {
            // String content: no blank-line dropping, no space
            // collapsing. Trailing space is content while the
            // string is still open at end of line.
            if in_template
                || in_raw.is_some()
                || matches!(in_lua_long, Some((false, _)))
                || in_cdata
                || in_raw_text.is_some()
                || in_quoted.is_some()
                || in_verbatim
                || in_interp_verbatim.is_some()
                || in_interp_regular.is_some()
                || in_regular_fs
                || in_triple_fs.is_some()
                || in_cs_raw.is_some()
                || in_text_block.is_some()
                || in_swift_raw.is_some()
                || in_swift_regex.is_some()
            {
                out_lines.push(s);
            } else {
                out_lines.push(s.trim_end().to_string());
            }
            continue;
        }
        let trimmed_end = if in_template
            || in_raw.is_some()
            || in_cdata
            || in_raw_text.is_some()
            || in_quoted.is_some()
            || in_verbatim
            || in_interp_verbatim.is_some()
            || in_interp_regular.is_some()
            || in_regular_fs
            || in_triple_fs.is_some()
            || in_cs_raw.is_some()
            || in_text_block.is_some()
            || in_swift_raw.is_some()
            || in_swift_regex.is_some()
        {
            s.clone()
        } else {
            s.trim_end().to_string()
        };
        if trimmed_end.trim().is_empty() {
            continue;
        }
        // Collapse space runs outside strings, preserving indentation.
        let indent_len = trimmed_end.len() - trimmed_end.trim_start().len();
        let (indent, rest) = trimmed_end.split_at(indent_len);
        let mut collapsed = String::new();
        let mut q: Option<char> = if markup_lang {
            line_start_markup_quote
        } else {
            None
        };
        let mut collapse_in_tag = line_start_in_tag;
        let mut raw_hashes: Option<usize> = None;
        let mut lua_long_level: Option<usize> = None;
        let mut last_space = false;
        let chars: Vec<char> = rest.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if let Some(hashes) = raw_hashes {
                // Raw-string content verbatim: its spaces are data.
                if rust_raw_closes(&chars, i, hashes) {
                    collapsed.extend(&chars[i..i + 1 + hashes]);
                    i += 1 + hashes;
                    raw_hashes = None;
                } else {
                    collapsed.push(c);
                    i += 1;
                }
                last_space = false;
                continue;
            }
            if let Some(level) = lua_long_level {
                // Lua long-string content verbatim: spaces are data.
                let closes = c == ']'
                    && (0..level).all(|k| chars.get(i + 1 + k) == Some(&'='))
                    && chars.get(i + 1 + level) == Some(&']');
                if closes {
                    collapsed.extend(&chars[i..i + level + 2]);
                    i += level + 2;
                    lua_long_level = None;
                } else {
                    collapsed.push(c);
                    i += 1;
                }
                last_space = false;
                continue;
            }
            if let Some(qq) = q {
                collapsed.push(c);
                if c == '\\' && !markup_lang {
                    if let Some(n) = chars.get(i + 1) {
                        collapsed.push(*n);
                        i += 1;
                    }
                } else if c == qq {
                    q = None;
                }
                last_space = false;
                i += 1;
                continue;
            }
            if markup_lang && chars[i..].starts_with(&['<', '!', '[', 'C', 'D', 'A', 'T', 'A', '['])
            {
                // CDATA content verbatim: its spaces are data.
                let mut end = i + 9;
                while end < chars.len()
                    && !(chars[end] == ']'
                        && chars.get(end + 1) == Some(&']')
                        && chars.get(end + 2) == Some(&'>'))
                {
                    end += 1;
                }
                let end = (end + 3).min(chars.len());
                collapsed.extend(&chars[i..end]);
                last_space = false;
                i = end;
                continue;
            }
            if markup_lang && c == '<' {
                // Raw-text element opening on this line: content
                // after its `>` is verbatim to end of line.
                let name: String = chars[i + 1..]
                    .iter()
                    .take_while(|n| n.is_ascii_alphanumeric())
                    .collect::<String>()
                    .to_ascii_lowercase();
                if matches!(name.as_str(), "pre" | "textarea" | "script" | "style") {
                    if let Some(gt) = chars[i..].iter().position(|n| *n == '>') {
                        let gt = i + gt;
                        if !chars[i..gt]
                            .iter()
                            .collect::<String>()
                            .trim_end()
                            .ends_with('/')
                        {
                            collapsed.extend(&chars[i..]);
                            break;
                        }
                    }
                }
            }
            if paren_lang && c == '{' {
                // Quoted string on this line: spaces are content.
                let mut j = i + 1;
                while chars
                    .get(j)
                    .is_some_and(|n| n.is_ascii_lowercase() || n.is_ascii_digit() || *n == '_')
                {
                    j += 1;
                }
                if chars.get(j) == Some(&'|') {
                    let id: String = chars[i + 1..j].iter().collect();
                    let close: Vec<char> = format!("|{id}}}").chars().collect();
                    let mut end = j + 1;
                    while end < chars.len() && !chars[end..].starts_with(&close) {
                        end += 1;
                    }
                    let end = (end + close.len()).min(chars.len());
                    collapsed.extend(&chars[i..end]);
                    last_space = false;
                    i = end;
                    continue;
                }
            }
            if paren_lang && c == '\'' && rust_lifetime(&chars, i) {
                collapsed.push(c);
                last_space = false;
                i += 1;
                continue;
            }
            if swift_lang {
                // Swift raw string on this line: spaces inside
                // are content. An unterminated body runs to end
                // of line (its state carries over in the main
                // pass).
                if let Some((hashes, content_start, multiline)) = swift_raw_open(&chars, i) {
                    // Single-line: interpolation-aware end, so a
                    // hole containing `"#` does not close it early.
                    let end = if multiline {
                        let mut end = content_start;
                        while end < chars.len() {
                            if let Some(len) = swift_raw_close_len(&chars, end, hashes, multiline) {
                                end += len;
                                break;
                            }
                            end += 1;
                        }
                        end.min(chars.len())
                    } else {
                        swift_string_end(&chars, content_start, hashes, false)
                            .unwrap_or(chars.len())
                    };
                    collapsed.extend(&chars[i..end]);
                    last_space = false;
                    i = end;
                    continue;
                }
                // Plain Swift string on this line: spaces inside
                // (and inside interpolation holes' nested
                // strings) are content.
                if c == '"' && !(chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"')) {
                    if let Some(end) = swift_string_end(&chars, i + 1, 0, false) {
                        collapsed.extend(&chars[i..end]);
                        last_space = false;
                        i = end;
                        continue;
                    }
                }
                // Swift extended regex on this line: spaces and
                // `//` inside are pattern. An unterminated body
                // runs to end of line (state carries over).
                if let Some((hashes, content_start)) = swift_regex_open(&chars, i) {
                    let mut end = content_start;
                    while end < chars.len() {
                        if chars[end] == '\\' {
                            end += 2;
                        } else if let Some(len) = swift_regex_close_len(&chars, end, hashes) {
                            end += len;
                            break;
                        } else {
                            end += 1;
                        }
                    }
                    let end = end.min(chars.len());
                    collapsed.extend(&chars[i..end]);
                    last_space = false;
                    i = end;
                    continue;
                }
            }
            if let Some(kind) = dollar_kind {
                // Single-line string on this line: spaces inside
                // (and inside `${...}` holes' nested strings) are
                // content. Dart raw strings are literal.
                let dart_raw = kind == 2
                    && c == 'r'
                    && matches!(chars.get(i + 1), Some('"' | '\''))
                    && !(chars.get(i + 2) == chars.get(i + 1)
                        && chars.get(i + 3) == chars.get(i + 1))
                    && !matches!(collapsed.chars().last(), Some(p) if p.is_ascii_alphanumeric() || p == '_' || p == '$');
                if dart_raw {
                    let q = chars[i + 1];
                    if let Some(end) = chars[i + 2..].iter().position(|n| *n == q) {
                        collapsed.extend(&chars[i..i + 3 + end]);
                        last_space = false;
                        i += 3 + end;
                        continue;
                    }
                } else if (c == '"' || (kind == 2 && c == '\''))
                    && !(chars.get(i + 1) == Some(&c) && chars.get(i + 2) == Some(&c))
                {
                    if let Some(end) = dollar_string_end(&chars, i + 1, c, kind) {
                        collapsed.extend(&chars[i..end]);
                        last_space = false;
                        i = end;
                        continue;
                    }
                }
            }
            if text_block_lang {
                // Text block on this line: spaces inside are
                // content. An unterminated body runs to end of
                // line (its state carries over in the main pass).
                let dart_raw = dart_lang
                    && c == 'r'
                    && matches!(chars.get(i + 1), Some('"' | '\''))
                    && chars.get(i + 2) == chars.get(i + 1)
                    && chars.get(i + 3) == chars.get(i + 1)
                    && !matches!(collapsed.chars().last(), Some(p) if p.is_ascii_alphanumeric() || p == '_' || p == '$');
                let triple =
                    (c == '"' && chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"'))
                        || (dart_lang
                            && c == '\''
                            && chars.get(i + 1) == Some(&'\'')
                            && chars.get(i + 2) == Some(&'\''));
                if dart_raw || triple {
                    let (open_len, q, escapes) = if dart_raw {
                        (4, chars[i + 1], false)
                    } else {
                        (3, c, text_block_escapes)
                    };
                    // Interpolated triple body: holes are code, a
                    // triple-quoted string inside one must not
                    // end the body (and its spaces) early.
                    let interpolated = !dart_raw
                        && dollar_kind
                            .is_some_and(|kind| dollar_triple_interpolated(&collapsed, kind));
                    if interpolated {
                        let end = dollar_kind
                            .and_then(|kind| dollar_triple_end(&chars, i + 3, c, kind))
                            .unwrap_or(chars.len());
                        collapsed.extend(&chars[i..end]);
                        last_space = false;
                        i = end;
                        continue;
                    }
                    if swift_lang && !dart_raw {
                        // Swift multiline body: `\(` holes are
                        // code, a nested `"""` inside one must
                        // not end the body (and its spaces) early.
                        let end = swift_string_end(&chars, i + 3, 0, true).unwrap_or(chars.len());
                        collapsed.extend(&chars[i..end]);
                        last_space = false;
                        i = end;
                        continue;
                    }
                    let mut end = i + open_len;
                    while end < chars.len() {
                        if escapes && chars[end] == '\\' {
                            end += 2;
                        } else if chars[end] == q
                            && chars.get(end + 1) == Some(&q)
                            && chars.get(end + 2) == Some(&q)
                        {
                            end += 3;
                            break;
                        } else {
                            end += 1;
                        }
                    }
                    let end = end.min(chars.len());
                    collapsed.extend(&chars[i..end]);
                    last_space = false;
                    i = end;
                    continue;
                }
            }
            if csharp_lang {
                // Verbatim / raw / interpolated string on this
                // line: spaces inside are content. An unterminated
                // verbatim/raw body runs to end of line (its state
                // carries over in the main pass).
                if let Some((kind, open_len, quotes, dollars)) =
                    csharp_string_open(&chars, i, false)
                {
                    let end = csharp_string_end(&chars, i + open_len, kind, quotes, false, dollars)
                        .unwrap_or(chars.len());
                    collapsed.extend(&chars[i..end]);
                    last_space = false;
                    i = end;
                    continue;
                }
            }
            if fsharp_lang {
                // Verbatim / triple-quoted string on this line:
                // spaces inside are content, not formatting.
                let verbatim_open = (c == '@' && chars.get(i + 1) == Some(&'"'))
                    || (((c == '$' && chars.get(i + 1) == Some(&'@'))
                        || (c == '@' && chars.get(i + 1) == Some(&'$')))
                        && chars.get(i + 2) == Some(&'"'));
                let triple_open =
                    (c == '"' && chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"'))
                        || (c == '$'
                            && chars.get(i + 1) == Some(&'"')
                            && chars.get(i + 2) == Some(&'"')
                            && chars.get(i + 3) == Some(&'"'));
                if verbatim_open || triple_open {
                    let open_len = if c == '@' && chars.get(i + 1) == Some(&'"') {
                        2
                    } else if triple_open && c == '"' {
                        3
                    } else if triple_open {
                        4
                    } else {
                        3
                    };
                    let mut end = i + open_len;
                    if verbatim_open && open_len == 3 {
                        // Interpolated verbatim: holes are code, a
                        // nested string inside one must not end
                        // the body (and its spaces) early.
                        end = csharp_string_end(&chars, i + open_len, 5, 0, true, 0)
                            .unwrap_or(chars.len());
                    } else if verbatim_open {
                        while end < chars.len() {
                            if chars[end] == '"' {
                                if chars.get(end + 1) == Some(&'"') {
                                    end += 2;
                                } else {
                                    end += 1;
                                    break;
                                }
                            } else {
                                end += 1;
                            }
                        }
                    } else if triple_open && c == '$' {
                        // Interpolated triple: holes are code, a
                        // nested triple-quoted string inside one
                        // must not end the body (and its spaces)
                        // early.
                        end = csharp_string_end(&chars, i + open_len, 7, 3, true, 1)
                            .unwrap_or(chars.len());
                    } else {
                        while end < chars.len()
                            && !(chars[end] == '"'
                                && chars.get(end + 1) == Some(&'"')
                                && chars.get(end + 2) == Some(&'"'))
                        {
                            end += 1;
                        }
                        end = (end + 3).min(chars.len());
                    }
                    collapsed.extend(&chars[i..end]);
                    last_space = false;
                    i = end;
                    continue;
                }
                if c == '$' && chars.get(i + 1) == Some(&'"') && chars.get(i + 2) != Some(&'"') {
                    // Interpolated $"...": spaces inside are
                    // content, holes scanned as code. An
                    // unterminated body (hole spanning lines)
                    // runs to end of line.
                    let end =
                        csharp_string_end(&chars, i + 2, 2, 0, true, 0).unwrap_or(chars.len());
                    collapsed.extend(&chars[i..end]);
                    last_space = false;
                    i = end;
                    continue;
                }
                if c == '\'' && rust_lifetime(&chars, i) {
                    collapsed.push(c);
                    last_space = false;
                    i += 1;
                    continue;
                }
            }
            if css_lang {
                if let Some(end) = css_url_end(&chars, i, collapsed.chars().last()) {
                    // URL contents verbatim: spaces in a data URI
                    // are data, not formatting to collapse.
                    collapsed.extend(&chars[i..end]);
                    last_space = false;
                    i = end;
                    continue;
                }
            }
            if lua_lang && c == '[' {
                let mut level = 0;
                while chars.get(i + 1 + level) == Some(&'=') {
                    level += 1;
                }
                if chars.get(i + 1 + level) == Some(&'[') {
                    collapsed.extend(&chars[i..i + level + 2]);
                    i += level + 2;
                    lua_long_level = Some(level);
                    last_space = false;
                    continue;
                }
            }
            if c == '/'
                && !css_lang
                && !dash_lang
                && !php_lang
                && !markup_lang
                && !paren_comment_lang
                && !csharp_lang
                && (!text_block_lang || swift_lang)
                && regex_can_start(&collapsed)
            {
                // Regex literal verbatim: its spaces are pattern.
                let end = if swift_lang {
                    swift_bare_regex_end(&chars, i)
                } else {
                    Some(regex_end(&chars, i))
                };
                if let Some(end) = end {
                    collapsed.extend(&chars[i..end]);
                    last_space = false;
                    i = end;
                    continue;
                }
            }
            if rust_lang {
                if let Some((hashes, content_start)) =
                    rust_raw_open(&chars, i, collapsed.chars().last())
                {
                    collapsed.extend(&chars[i..content_start]);
                    i = content_start;
                    raw_hashes = Some(hashes);
                    last_space = false;
                    continue;
                }
                if c == '\'' && rust_lifetime(&chars, i) {
                    collapsed.push(c);
                    last_space = false;
                    i += 1;
                    continue;
                }
            }
            if js_lang && c == '`' {
                // Template literal verbatim (holes scanned as
                // code, so nested templates do not end it early
                // and expose their spaces to collapsing). An
                // unterminated body runs to end of line.
                let end = js_template_end(&chars, i + 1).unwrap_or(chars.len());
                collapsed.extend(&chars[i..end]);
                last_space = false;
                i = end;
                continue;
            }
            if markup_lang && c == '<' && !collapse_in_tag {
                let name_start = if chars.get(i + 1) == Some(&'/') {
                    i + 2
                } else {
                    i + 1
                };
                if matches!(chars.get(name_start), Some(n) if n.is_ascii_alphabetic())
                    || matches!(chars.get(i + 1), Some('!' | '?'))
                {
                    collapse_in_tag = true;
                }
                collapsed.push(c);
                last_space = false;
            } else if markup_lang && c == '>' && collapse_in_tag {
                collapse_in_tag = false;
                collapsed.push(c);
                last_space = false;
            } else if (c == '"' || c == '\'' || c == '`') && (!markup_lang || collapse_in_tag) {
                q = Some(c);
                collapsed.push(c);
                last_space = false;
            } else if c == ' ' || c == '\t' {
                if !last_space {
                    collapsed.push(' ');
                }
                last_space = true;
            } else {
                collapsed.push(c);
                last_space = false;
            }
            i += 1;
        }
        // Trailing space inside a still-open string is content.
        if in_template
            || in_raw.is_some()
            || in_cdata
            || in_raw_text.is_some()
            || in_quoted.is_some()
            || in_verbatim
            || in_interp_verbatim.is_some()
            || in_interp_regular.is_some()
            || in_regular_fs
            || in_triple_fs.is_some()
            || in_cs_raw.is_some()
            || in_text_block.is_some()
            || in_swift_raw.is_some()
            || in_swift_regex.is_some()
        {
            out_lines.push(format!("{}{}", indent, collapsed));
        } else {
            out_lines.push(format!("{}{}", indent, collapsed.trim_end()));
        }
    }
    if out_lines.is_empty() {
        return String::new();
    }
    let mut s = out_lines.join("\n");
    s.push('\n');
    s
}

/// Normalize a log line for grouping: timestamps, numbers, hex, UUIDs,
/// IPs and paths-with-ids become placeholders.
pub fn normalize_log_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_digit() {
            // Consume a number / timestamp / ip-ish run.
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric()
                    || matches!(chars[i], '.' | ':' | '-' | '/' | '_' | 'T' | 'Z'))
            {
                i += 1;
            }
            let run: String = chars[start..i].iter().collect();
            if run.chars().any(|c| c.is_ascii_digit()) {
                out.push('#');
            } else {
                out.push_str(&run);
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Deduplicate logs/errors: identical-after-normalization lines collapse
/// to first example + [xN]; long stack traces keep head frames only.
pub fn dedup_logs(text: &str) -> String {
    let mut order: Vec<String> = Vec::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut example: HashMap<String, String> = HashMap::new();
    let mut frames: Vec<String> = Vec::new();
    let mut frame_omitted = 0usize;
    let mut out: Vec<String> = Vec::new();

    let flush = |order: &mut Vec<String>,
                 counts: &HashMap<String, usize>,
                 example: &HashMap<String, String>,
                 out: &mut Vec<String>| {
        for key in order.drain(..) {
            let n = counts[&key];
            if n > 1 {
                out.push(format!("{}  [x{}]", example[&key].trim(), n));
            } else {
                out.push(example[&key].clone());
            }
        }
    };

    for raw in text.lines() {
        let line = raw.trim_end();
        let t = line.trim_start();
        let is_frame = t.starts_with("at ")
            || t.starts_with("File \"")
            || (t.starts_with('#')
                && t.chars()
                    .nth(1)
                    .map(|c| c.is_ascii_digit())
                    .unwrap_or(false));
        if is_frame {
            if frames.len() < 3 {
                frames.push(line.to_string());
            } else {
                frame_omitted += 1;
            }
            continue;
        }
        if !frames.is_empty() {
            flush(&mut order, &counts, &example, &mut out);
            counts.clear();
            example.clear();
            out.append(&mut frames);
            if frame_omitted > 0 {
                out.push(format!("  ... {} more stack frames omitted", frame_omitted));
                frame_omitted = 0;
            }
        }
        if t.is_empty() {
            continue;
        }
        let key = normalize_log_line(t);
        if !counts.contains_key(&key) {
            order.push(key.clone());
            example.insert(key.clone(), line.to_string());
        }
        *counts.entry(key).or_insert(0) += 1;
    }
    flush(&mut order, &counts, &example, &mut out);
    if !frames.is_empty() {
        out.extend(frames);
        if frame_omitted > 0 {
            out.push(format!("  ... {} more stack frames omitted", frame_omitted));
        }
    }
    if out.is_empty() {
        return String::new();
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

// ---------- JSON compaction (tiny parser, no deps) ----------
#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

/// Nesting cap for the recursive parser/emitter/pruner. Without it,
/// adversarial input like 100k nested `[` overflows the stack and aborts
/// (exit 134) instead of returning a clean error. 256 is far beyond any
/// real payload (serde_json defaults to 128).
const MAX_JSON_DEPTH: usize = 256;

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
    depth: usize,
}
impl<'a> Parser<'a> {
    fn ws(&mut self) {
        while self.i < self.b.len() && (self.b[self.i] as char).is_whitespace() {
            self.i += 1;
        }
    }
    fn peek(&mut self) -> Result<u8, String> {
        self.ws();
        self.b
            .get(self.i)
            .copied()
            .ok_or_else(|| "unexpected end of JSON".to_string())
    }
    fn value(&mut self) -> Result<Json, String> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(format!("JSON nested deeper than {} levels", MAX_JSON_DEPTH));
        }
        self.depth += 1;
        let result = self.value_inner();
        self.depth -= 1;
        result
    }
    fn value_inner(&mut self) -> Result<Json, String> {
        match self.peek()? {
            b'{' => {
                self.i += 1;
                let mut obj = Vec::new();
                if self.peek()? == b'}' {
                    self.i += 1;
                    return Ok(Json::Obj(obj));
                }
                loop {
                    let key = match self.value()? {
                        Json::Str(s) => s,
                        _ => return Err("object key must be string".into()),
                    };
                    if self.peek()? != b':' {
                        return Err("expected ':' in object".into());
                    }
                    self.i += 1;
                    let v = self.value()?;
                    obj.push((key, v));
                    match self.peek()? {
                        b',' => self.i += 1,
                        b'}' => {
                            self.i += 1;
                            break;
                        }
                        _ => return Err("expected ',' or '}' in object".into()),
                    }
                }
                Ok(Json::Obj(obj))
            }
            b'[' => {
                self.i += 1;
                let mut arr = Vec::new();
                if self.peek()? == b']' {
                    self.i += 1;
                    return Ok(Json::Arr(arr));
                }
                loop {
                    arr.push(self.value()?);
                    match self.peek()? {
                        b',' => self.i += 1,
                        b']' => {
                            self.i += 1;
                            break;
                        }
                        _ => return Err("expected ',' or ']' in array".into()),
                    }
                }
                Ok(Json::Arr(arr))
            }
            b'"' => Ok(Json::Str(self.string()?)),
            b't' => self.lit("true", Json::Bool(true)),
            b'f' => self.lit("false", Json::Bool(false)),
            b'n' => self.lit("null", Json::Null),
            _ => self.number(),
        }
    }
    fn lit(&mut self, word: &str, v: Json) -> Result<Json, String> {
        if self.b[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            Ok(v)
        } else {
            Err(format!("invalid literal, expected {}", word))
        }
    }
    fn number(&mut self) -> Result<Json, String> {
        let start = self.i;
        while self.i < self.b.len()
            && matches!(
                self.b[self.i],
                b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'
            )
        {
            self.i += 1;
        }
        if start == self.i {
            return Err("invalid JSON value".into());
        }
        Ok(Json::Num(
            String::from_utf8_lossy(&self.b[start..self.i]).into_owned(),
        ))
    }
    fn string(&mut self) -> Result<String, String> {
        // Assumes current byte is opening quote (after ws in peek).
        self.ws();
        if self.b.get(self.i) != Some(&b'"') {
            return Err("expected string".into());
        }
        self.i += 1;
        let mut s = String::new();
        while self.i < self.b.len() {
            let c = self.b[self.i];
            self.i += 1;
            match c {
                b'"' => return Ok(s),
                b'\\' => {
                    let e = *self.b.get(self.i).ok_or("bad escape")?;
                    self.i += 1;
                    match e {
                        b'n' => s.push('\n'),
                        b't' => s.push('\t'),
                        b'r' => s.push('\r'),
                        b'b' => s.push('\u{0008}'),
                        b'f' => s.push('\u{000c}'),
                        b'/' => s.push('/'),
                        b'\\' => s.push('\\'),
                        b'"' => s.push('"'),
                        b'u' => {
                            let hex = self.b.get(self.i..self.i + 4).ok_or("bad \\u escape")?;
                            let code = u32::from_str_radix(
                                std::str::from_utf8(hex).map_err(|_| "bad \\u escape")?,
                                16,
                            )
                            .map_err(|_| "bad \\u escape")?;
                            self.i += 4;
                            if (0xD800..0xDC00).contains(&code) {
                                // High surrogate: combine with a following
                                // \uDC00-\uDFFF low surrogate (e.g. emoji
                                // written as \ud83d\ude00). A lone surrogate
                                // becomes U+FFFD instead of corrupting output.
                                let low = if self.b.get(self.i) == Some(&b'\\')
                                    && self.b.get(self.i + 1) == Some(&b'u')
                                {
                                    self.b
                                        .get(self.i + 2..self.i + 6)
                                        .and_then(|h| std::str::from_utf8(h).ok())
                                        .and_then(|h| u32::from_str_radix(h, 16).ok())
                                        .filter(|c| (0xDC00..0xE000).contains(c))
                                } else {
                                    None
                                };
                                match low {
                                    Some(low) => {
                                        self.i += 6;
                                        let combined =
                                            0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                        s.push(char::from_u32(combined).unwrap_or('\u{fffd}'));
                                    }
                                    None => s.push('\u{fffd}'),
                                }
                            } else {
                                s.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                            }
                        }
                        _ => return Err("bad escape".into()),
                    }
                }
                _ => {
                    // Reassemble UTF-8: collect full char.
                    let mut buf = vec![c];
                    while self.i < self.b.len() && (self.b[self.i] & 0xC0) == 0x80 {
                        buf.push(self.b[self.i]);
                        self.i += 1;
                    }
                    s.push_str(&String::from_utf8_lossy(&buf));
                }
            }
        }
        Err("unterminated string".into())
    }
}

fn emit_json(v: &Json, out: &mut String) {
    match v {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Num(n) => out.push_str(n),
        Json::Str(s) => emit_json_string(s, out),
        Json::Arr(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                emit_json(item, out);
            }
            out.push(']');
        }
        Json::Obj(pairs) => {
            out.push('{');
            for (i, (k, val)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                emit_json_string(k, out);
                out.push(':');
                emit_json(val, out);
            }
            out.push('}');
        }
    }
}
fn emit_json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn prune_json(v: Json) -> Option<Json> {
    match v {
        Json::Null => None,
        Json::Str(s) => {
            if s.is_empty() {
                None
            } else if s.chars().count() > 200 {
                let kept: String = s.chars().take(200).collect();
                Some(Json::Str(format!(
                    "{}…[truncated {} chars]",
                    kept,
                    s.chars().count() - 200
                )))
            } else {
                Some(Json::Str(s))
            }
        }
        Json::Arr(items) => {
            let mut kept: Vec<Json> = items.into_iter().filter_map(prune_json).collect();
            if kept.is_empty() {
                return None;
            }
            if kept.len() > 20 {
                let omitted = kept.len() - 15;
                let tail: Vec<Json> = kept.split_off(kept.len() - 5);
                kept.truncate(10);
                kept.push(Json::Obj(vec![(
                    "_truncated".into(),
                    Json::Num(omitted.to_string()),
                )]));
                kept.extend(tail);
            }
            Some(Json::Arr(kept))
        }
        Json::Obj(pairs) => {
            let kept: Vec<(String, Json)> = pairs
                .into_iter()
                .filter_map(|(k, v)| prune_json(v).map(|v| (k, v)))
                .collect();
            if kept.is_empty() {
                None
            } else {
                Some(Json::Obj(kept))
            }
        }
        other => Some(other),
    }
}

/// Compact JSON. Safe: whitespace only, values identical.
/// Aggressive: also drops null/empty, truncates long strings/arrays
/// with explicit markers so Claude knows data was elided.
pub fn compact_json(text: &str, mode: Mode) -> Result<String, String> {
    let mut p = Parser {
        b: text.as_bytes(),
        i: 0,
        depth: 0,
    };
    let v = p.value()?;
    p.ws();
    if p.i < p.b.len() {
        return Err("trailing characters after JSON value".into());
    }
    let v = if mode == Mode::Aggressive {
        prune_json(v).unwrap_or(Json::Obj(vec![]))
    } else {
        v
    };
    let mut out = String::new();
    emit_json(&v, &mut out);
    out.push('\n');
    Ok(out)
}

/// One conversation turn found in a Claude Code transcript (JSONL).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptTurn {
    pub role: String,
    pub tokens: usize,
    pub chars: usize,
}

/// Token estimate for a whole Claude Code transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptReport {
    pub turns: Vec<TranscriptTurn>,
    pub total_tokens: usize,
    pub user_tokens: usize,
    pub assistant_tokens: usize,
    pub other_tokens: usize,
    /// Lines with no message content (summaries, metadata) that were skipped.
    pub skipped_lines: usize,
    /// Recorded `usage` totals from the transcript itself, when present.
    pub recorded_input_tokens: usize,
    pub recorded_output_tokens: usize,
    /// Estimated tokens if the conversation were replaced by a smart brief.
    pub summary_tokens: usize,
}

fn json_get<'a>(v: &'a Json, key: &str) -> Option<&'a Json> {
    match v {
        Json::Obj(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, val)| val),
        _ => None,
    }
}
fn json_str<'a>(v: &'a Json, key: &str) -> Option<&'a str> {
    match json_get(v, key) {
        Some(Json::Str(s)) => Some(s),
        _ => None,
    }
}
fn json_num(v: &Json, key: &str) -> usize {
    match json_get(v, key) {
        Some(Json::Num(n)) => n.parse::<f64>().map(|f| f.max(0.0) as usize).unwrap_or(0),
        _ => 0,
    }
}

/// Collect the human/model-visible text of a message `content` value:
/// plain strings, text/thinking blocks, tool results, and tool inputs
/// (serialized compactly, since that is roughly what gets sent).
fn collect_content_text(v: &Json, out: &mut String) {
    match v {
        Json::Str(s) => {
            out.push_str(s);
            out.push('\n');
        }
        Json::Arr(items) => {
            for item in items {
                collect_content_text(item, out);
            }
        }
        Json::Obj(_) => {
            let mut handled = false;
            for key in ["text", "thinking", "content"] {
                if let Some(inner) = json_get(v, key) {
                    collect_content_text(inner, out);
                    handled = true;
                }
            }
            if let Some(input) = json_get(v, "input") {
                let mut serialized = String::new();
                emit_json(input, &mut serialized);
                out.push_str(&serialized);
                out.push('\n');
                handled = true;
            }
            if !handled {
                // Unknown block shape: count its compact form rather than
                // silently under-reporting the turn.
                let mut serialized = String::new();
                emit_json(v, &mut serialized);
                out.push_str(&serialized);
                out.push('\n');
            }
        }
        _ => {}
    }
}

/// Estimate token usage from a Claude Code transcript (JSONL, one JSON
/// object per line, as written under ~/.claude/projects/). Turns are
/// split by role; malformed lines are a clear error naming the line,
/// while metadata lines without message content are skipped and counted.
pub fn estimate_transcript(text: &str) -> Result<TranscriptReport, String> {
    let mut turns = Vec::new();
    let mut skipped_lines = 0usize;
    let mut recorded_input_tokens = 0usize;
    let mut recorded_output_tokens = 0usize;
    let mut all_text = String::new();
    for (idx, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parser = Parser {
            b: line.as_bytes(),
            i: 0,
            depth: 0,
        };
        let value = parser
            .value()
            .map_err(|e| format!("line {}: {}", idx + 1, e))?;
        parser.ws();
        if parser.i < parser.b.len() {
            return Err(format!(
                "line {}: trailing characters after JSON value",
                idx + 1
            ));
        }
        let message = json_get(&value, "message").unwrap_or(&value);
        let Some(content) = json_get(message, "content") else {
            skipped_lines += 1;
            continue;
        };
        let role = json_str(message, "role")
            .or_else(|| json_str(&value, "type"))
            .unwrap_or("other")
            .to_string();
        let mut turn_text = String::new();
        collect_content_text(content, &mut turn_text);
        if let Some(usage) = json_get(message, "usage") {
            recorded_input_tokens += json_num(usage, "input_tokens")
                + json_num(usage, "cache_creation_input_tokens")
                + json_num(usage, "cache_read_input_tokens");
            recorded_output_tokens += json_num(usage, "output_tokens");
        }
        all_text.push_str(&turn_text);
        turns.push(TranscriptTurn {
            role,
            tokens: estimate_tokens(&turn_text),
            chars: turn_text.chars().count(),
        });
    }
    if turns.is_empty() {
        return Err(
            "no conversation turns found (expected Claude Code JSONL with message.content)".into(),
        );
    }
    let sum_role = |name: &str| {
        turns
            .iter()
            .filter(|t| t.role == name)
            .map(|t| t.tokens)
            .sum::<usize>()
    };
    let user_tokens = sum_role("user");
    let assistant_tokens = sum_role("assistant");
    let total_tokens: usize = turns.iter().map(|t| t.tokens).sum();
    Ok(TranscriptReport {
        summary_tokens: estimate_tokens(&summarize_smart(&all_text)),
        other_tokens: total_tokens.saturating_sub(user_tokens + assistant_tokens),
        turns,
        total_tokens,
        user_tokens,
        assistant_tokens,
        skipped_lines,
        recorded_input_tokens,
        recorded_output_tokens,
    })
}

/// Human-readable transcript report: per-turn, role split, largest turns,
/// recorded usage when the transcript carries it, and a summarize tip.
pub fn format_transcript_report(report: &TranscriptReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Transcript: {} turn(s), ~{} tokens total (estimates, not billing)\n",
        report.turns.len(),
        report.total_tokens
    ));
    for (i, turn) in report.turns.iter().enumerate() {
        out.push_str(&format!(
            "  {:>3}. {:<9} ~{} tokens ({} chars)\n",
            i + 1,
            turn.role,
            turn.tokens,
            turn.chars
        ));
    }
    out.push_str(&format!(
        "Split: user ~{}, assistant ~{}",
        report.user_tokens, report.assistant_tokens
    ));
    if report.other_tokens > 0 {
        out.push_str(&format!(", other ~{}", report.other_tokens));
    }
    out.push('\n');
    if report.recorded_input_tokens > 0 || report.recorded_output_tokens > 0 {
        out.push_str(&format!(
            "Recorded usage in transcript: {} input + {} output tokens\n",
            report.recorded_input_tokens, report.recorded_output_tokens
        ));
    }
    if report.skipped_lines > 0 {
        out.push_str(&format!(
            "Skipped {} metadata line(s) with no message content.\n",
            report.skipped_lines
        ));
    }
    let mut largest: Vec<(usize, &TranscriptTurn)> = report.turns.iter().enumerate().collect();
    largest.sort_by_key(|(_, t)| std::cmp::Reverse(t.tokens));
    let top: Vec<String> = largest
        .iter()
        .take(3)
        .filter(|(_, t)| t.tokens > 0)
        .map(|(i, t)| format!("#{} {} ~{}", i + 1, t.role, t.tokens))
        .collect();
    if !top.is_empty() {
        out.push_str(&format!(
            "Largest turns (trim/summarize these first): {}\n",
            top.join(", ")
        ));
    }
    if report.summary_tokens > 0 && report.summary_tokens < report.total_tokens {
        out.push_str(&format!(
            "Tip: a smart brief of this chat is ~{} tokens ({:.1}% smaller) — `clsaver summarize` then start a fresh chat.\n",
            report.summary_tokens,
            pct_saved(report.total_tokens, report.summary_tokens)
        ));
    }
    out
}

/// Diff-only context: only changed lines (+ small context) between two
/// versions, so a follow-up message costs a fraction of re-pasting a file.
pub fn diff_context(old: &str, new: &str, context: usize) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    // LCS DP (bounded; falls back to set diff for huge inputs).
    let ops: Vec<(char, &str)> = if a.len().saturating_mul(b.len()) <= 4_000_000 {
        let mut dp = vec![vec![0usize; b.len() + 1]; a.len() + 1];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                dp[i][j] = if a[i] == b[j] {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let mut ops = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            if a[i] == b[j] {
                ops.push((' ', a[i]));
                i += 1;
                j += 1;
            } else if dp[i + 1][j] >= dp[i][j + 1] {
                ops.push(('-', a[i]));
                i += 1;
            } else {
                ops.push(('+', b[j]));
                j += 1;
            }
        }
        while i < a.len() {
            ops.push(('-', a[i]));
            i += 1;
        }
        while j < b.len() {
            ops.push(('+', b[j]));
            j += 1;
        }
        ops
    } else {
        let set_a: HashSet<&str> = a.iter().copied().collect();
        let set_b: HashSet<&str> = b.iter().copied().collect();
        let mut ops = Vec::new();
        for l in &a {
            if !set_b.contains(l) {
                ops.push(('-', *l));
            }
        }
        for l in &b {
            if !set_a.contains(l) {
                ops.push(('+', *l));
            }
        }
        ops
    };
    let changed = ops.iter().filter(|(k, _)| *k != ' ').count();
    let mut out = format!(
        "# Diff only ({} changed lines; unchanged context omitted)\n",
        changed
    );
    if changed == 0 {
        out.push_str("No changes.\n");
        return out;
    }
    let mut i = 0;
    while i < ops.len() {
        if ops[i].0 == ' ' {
            // Count run of unchanged.
            let start = i;
            while i < ops.len() && ops[i].0 == ' ' {
                i += 1;
            }
            let run = i - start;
            let before = if start == 0 { 0 } else { context.min(run) };
            let after = if i >= ops.len() {
                0
            } else {
                context.min(run - before)
            };
            if run > before + after {
                for op in &ops[start..start + before] {
                    out.push_str(&format!("  {}\n", op.1));
                }
                out.push_str(&format!(
                    "  ... {} unchanged lines omitted ...\n",
                    run - before - after
                ));
                for op in &ops[i - after..i] {
                    out.push_str(&format!("  {}\n", op.1));
                }
            } else {
                for op in &ops[start..i] {
                    out.push_str(&format!("  {}\n", op.1));
                }
            }
        } else {
            out.push_str(&format!("{} {}\n", ops[i].0, ops[i].1));
            i += 1;
        }
    }
    out
}

/// Prompt-cache structure: stable prefix (instructions/docs/code) first,
/// dynamic part (question/error/current state) last, with markers and a
/// cacheable-token estimate. Anthropic prompt caching reuses identical
/// prefixes, so ordering stable content first is the saving.
pub fn cache_structure(text: &str) -> String {
    let mut stable: Vec<String> = Vec::new();
    let mut dynamic: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_dynamic = false;
    let mut in_code = false;
    let flush = |current: &mut String,
                 dyn_flag: bool,
                 stable: &mut Vec<String>,
                 dynamic: &mut Vec<String>| {
        if !current.trim().is_empty() {
            if dyn_flag {
                dynamic.push(current.trim_end().to_string());
            } else {
                stable.push(current.trim_end().to_string());
            }
        }
        current.clear();
    };
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            in_code = !in_code;
        }
        let is_heading = t.starts_with('#') && !in_code;
        if is_heading {
            flush(&mut current, current_dynamic, &mut stable, &mut dynamic);
            let low = t.to_ascii_lowercase();
            current_dynamic = [
                "question", "error", "current", "task", "today", "issue", "bug", "request", "ask",
            ]
            .iter()
            .any(|k| low.contains(k));
        }
        current.push_str(line);
        current.push('\n');
    }
    flush(&mut current, current_dynamic, &mut stable, &mut dynamic);
    // No headings at all: treat code/docs-looking paragraphs as stable.
    if stable.is_empty() && dynamic.len() <= 1 {
        let whole = text.trim().to_string();
        stable.push(whole);
        dynamic.clear();
    }
    let stable_text = stable.join("\n\n");
    let dynamic_text = dynamic.join("\n\n");
    let cacheable = estimate_tokens(&stable_text);
    let total = estimate_tokens(text);
    let pct = if total == 0 {
        0.0
    } else {
        cacheable as f64 * 100.0 / total as f64
    };
    let mut out = String::new();
    out.push_str("<!-- CACHEABLE PREFIX: keep byte-identical across requests; put cache breakpoint after this block -->\n");
    out.push_str(&stable_text);
    out.push_str("\n<!-- END CACHEABLE PREFIX -->\n\n");
    if !dynamic_text.is_empty() {
        out.push_str("<!-- DYNAMIC (changes every request) -->\n");
        out.push_str(&dynamic_text);
        out.push('\n');
    }
    out.push_str(&format!(
        "\n<!-- clsaver cache report: ~{} of ~{} tokens ({:.0}%) in stable prefix. Tips: never edit the prefix mid-session; append new info at the end; keep timestamps/ids out of the prefix. -->\n",
        cacheable, total, pct
    ));
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    Haiku,
    Sonnet,
    Opus,
}
impl Model {
    pub fn parse(s: &str) -> Option<Model> {
        let low = s.to_ascii_lowercase();
        if low.contains("haiku") {
            Some(Model::Haiku)
        } else if low.contains("sonnet") {
            Some(Model::Sonnet)
        } else if low.contains("opus") {
            Some(Model::Opus)
        } else {
            None
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Model::Haiku => "haiku",
            Model::Sonnet => "sonnet",
            Model::Opus => "opus",
        }
    }
    /// Context window planning figure (tokens).
    pub fn context_tokens(&self) -> usize {
        200_000
    }
    /// Suggested per-window planning budget. Anthropic does not publish
    /// exact subscription token limits, so these are conservative,
    /// user-overridable planning defaults — heavier models get smaller
    /// budgets because they burn allowance faster.
    pub fn planning_budget(&self) -> usize {
        match self {
            Model::Haiku => 400_000,
            Model::Sonnet => 200_000,
            Model::Opus => 100_000,
        }
    }
    pub fn relative_cost(&self) -> f64 {
        match self {
            Model::Haiku => 1.0,
            Model::Sonnet => 3.0,
            Model::Opus => 5.0,
        }
    }
}

/// Config file (.clsaver.toml / key=value). Unknown keys ignored.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub mode: Mode,
    pub model: Option<Model>,
    pub max_tokens: usize,
    pub copy: bool,
}
impl Default for Config {
    fn default() -> Self {
        Config {
            mode: Mode::Safe,
            model: None,
            max_tokens: 4_000,
            copy: false,
        }
    }
}
impl Config {
    /// Parse config text, rejecting invalid values for known keys.
    /// A typo like `mode = "agressive"` or `max_tokens = 0` used to be
    /// silently ignored, so the tool ran with defaults and exit 0.
    /// Unknown keys are still ignored for forward compatibility.
    pub fn try_from_file_text(text: &str) -> Result<Config, String> {
        let mut cfg = Config::default();
        for (i, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                return Err(format!("line {}: expected key = value", i + 1));
            };
            let v = v.trim().trim_matches('"').trim_matches('\'');
            match k.trim() {
                "mode" => {
                    cfg.mode = Mode::parse(v).ok_or_else(|| {
                        format!(
                            "line {}: invalid mode '{v}' (expected safe|aggressive)",
                            i + 1
                        )
                    })?;
                }
                "model" => {
                    cfg.model = Some(Model::parse(v).ok_or_else(|| {
                        format!(
                            "line {}: invalid model '{v}' (expected haiku|sonnet|opus)",
                            i + 1
                        )
                    })?);
                }
                "max_tokens" => {
                    cfg.max_tokens = match v.replace('_', "").parse::<usize>() {
                        Ok(n) if n > 0 => n,
                        _ => {
                            return Err(format!(
                                "line {}: invalid max_tokens '{v}' (expected a positive number)",
                                i + 1
                            ))
                        }
                    };
                }
                "copy" => {
                    cfg.copy = match v {
                        "true" | "yes" | "1" => true,
                        "false" | "no" | "0" => false,
                        _ => {
                            return Err(format!(
                                "line {}: invalid copy '{v}' (expected true|false)",
                                i + 1
                            ))
                        }
                    };
                }
                _ => {}
            }
        }
        Ok(cfg)
    }
    pub fn from_file_text(text: &str) -> Config {
        Self::try_from_file_text(text).unwrap_or_default()
    }
    pub fn to_file_text(&self) -> String {
        format!(
            "# clsaver config\nmode = \"{}\"\nmodel = \"{}\"\nmax_tokens = {}\ncopy = {}\n",
            self.mode.name(),
            self.model.map(|m| m.name()).unwrap_or("sonnet"),
            self.max_tokens,
            self.copy
        )
    }
}

/// Smarter summarizer: decisions, files, errors, next steps separated.
pub fn summarize_smart(text: &str) -> String {
    let mut topics = Vec::new();
    let mut decisions = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut errors = Vec::new();
    let mut next = Vec::new();
    let mut questions = Vec::new();
    let mut code_blocks = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut in_code = false;
    let mut lang = String::new();
    let mut code_lines = 0usize;
    const EXTS: &[&str] = &[
        ".rs", ".py", ".js", ".ts", ".tsx", ".jsx", ".go", ".java", ".c", ".cpp", ".h", ".css",
        ".html", ".json", ".toml", ".yaml", ".yml", ".md", ".sh", ".sql",
    ];
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("```") {
            if in_code {
                code_blocks.push(format!(
                    "code ({}) {} lines",
                    if lang.is_empty() { "plain" } else { &lang },
                    code_lines
                ));
                code_lines = 0;
                lang.clear();
            } else {
                lang = line.trim_start_matches('`').trim().to_string();
            }
            in_code = !in_code;
            continue;
        }
        if in_code {
            code_lines += 1;
            continue;
        }
        if line.is_empty() || !seen.insert(line.to_ascii_lowercase()) {
            continue;
        }
        for tok in line.split_whitespace() {
            let tok = tok.trim_matches(|c: char| {
                matches!(c, '`' | '"' | '\'' | ',' | ';' | '(' | ')' | ':')
            });
            if EXTS.iter().any(|e| tok.ends_with(e)) && !files.iter().any(|f| f == tok) {
                files.push(tok.to_string());
            }
        }
        let low = line.to_ascii_lowercase();
        if line.starts_with('#') {
            topics.push(line.trim_start_matches('#').trim().to_string());
        } else if [
            "error",
            "exception",
            "panic",
            "failed",
            "traceback",
            "stack trace",
        ]
        .iter()
        .any(|k| low.contains(k))
        {
            errors.push(line.to_string());
        } else if [
            "todo",
            "next step",
            "remaining",
            "follow-up",
            "follow up",
            "then we",
            "still need",
        ]
        .iter()
        .any(|k| low.contains(k))
        {
            next.push(line.to_string());
        } else if [
            "decided",
            "decision",
            "agreed",
            "conclusion",
            "we will use",
            "chosen",
            "going with",
        ]
        .iter()
        .any(|k| low.contains(k))
        {
            decisions.push(line.to_string());
        } else if line.ends_with('?') && line.len() > 12 {
            questions.push(line.to_string());
        }
    }
    if in_code {
        code_blocks.push(format!("code ({}) {} lines (unclosed)", lang, code_lines));
    }
    let mut out = String::from("# Chat brief (fresh chat: paste this, not the full history)\n\n");
    out.push_str(&format!("Source: ~{} tokens.\n\n", estimate_tokens(text)));
    let section = |out: &mut String, title: &str, items: &[String], cap: usize| {
        if items.is_empty() {
            return;
        }
        out.push_str(&format!("## {}\n", title));
        for item in items.iter().take(cap) {
            out.push_str(&format!("- {}\n", item));
        }
        if items.len() > cap {
            out.push_str(&format!("- …and {} more\n", items.len() - cap));
        }
        out.push('\n');
    };
    section(&mut out, "Topics", &topics, 30);
    section(&mut out, "Decisions", &decisions, 40);
    section(&mut out, "Files mentioned", &files, 60);
    section(&mut out, "Errors", &errors, 30);
    section(&mut out, "Next steps", &next, 40);
    section(&mut out, "Open questions", &questions, 20);
    section(
        &mut out,
        "Code shared (re-paste only if still needed)",
        &code_blocks,
        30,
    );
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct BenchRow {
    pub name: String,
    pub original: usize,
    pub safe: usize,
    pub aggressive: usize,
}
impl BenchRow {
    pub fn safe_pct(&self) -> f64 {
        pct_saved(self.original, self.safe)
    }
    pub fn aggressive_pct(&self) -> f64 {
        pct_saved(self.original, self.aggressive)
    }
}
pub fn pct_saved(original: usize, after: usize) -> f64 {
    if original == 0 {
        0.0
    } else {
        original.saturating_sub(after) as f64 * 100.0 / original as f64
    }
}

pub fn benchmark_samples() -> Vec<(String, String)> {
    let verbose = "I would like you to please note that in order to fix the login bug, it is basically able to crash a large number of times.\n".repeat(6)
        + "Due to the fact that the session token expires, at this point in time users are able to see a blank page. Could you please utilize the existing auth module?\n";
    let mut logs = String::new();
    for i in 0..60 {
        logs.push_str(&format!(
            "2026-12-20T10:{:02}:{:02}Z ERROR request {} failed after {}ms id=550e8400-e29b-41d4-a716-{:012}\n",
            i % 60, i % 60, 1000 + i, 200 + i, i
        ));
    }
    let mut json = String::from("{\n  \"users\": [\n");
    for i in 0..40 {
        json.push_str(&format!(
            "    {{\n      \"id\": {},\n      \"name\": \"user{}\",\n      \"email\": null,\n      \"bio\": \"\",\n      \"description\": null,\n      \"metadata\": {{}},\n      \"notes\": \"\",\n      \"tags\": []\n    }},\n",
            i, i
        ));
    }
    json.push_str("  ],\n  \"meta\": null\n}\n");
    let code = "```rust\n// login handler\nfn login() {\n    // check token\n    let token = get_token();\n\n\n    // verify\n    verify(token); // done\n}\n```\n".repeat(4);
    vec![
        ("verbose prompt".into(), verbose),
        ("error logs x60".into(), logs),
        ("pretty JSON".into(), json),
        ("code w/ comments".into(), code),
    ]
}

pub fn benchmark_one(name: &str, text: &str) -> BenchRow {
    // Pick the best specialised transform per content as "aggressive".
    let agg_text = if let Ok(j) = compact_json(text.trim(), Mode::Aggressive) {
        j
    } else if text
        .lines()
        .filter(|l| l.contains("ERROR") || l.contains("WARN"))
        .count()
        >= 3
    {
        dedup_logs(text)
    } else {
        compress_with_mode(text, Mode::Aggressive)
    };
    BenchRow {
        name: name.to_string(),
        original: estimate_tokens(text),
        safe: estimate_tokens(&compress_with_mode(text, Mode::Safe)),
        aggressive: estimate_tokens(&agg_text),
    }
}

pub fn format_benchmark(rows: &[BenchRow]) -> String {
    let mut out = String::from("Benchmark (estimated tokens)\n");
    out.push_str(&format!(
        "{:<20} {:>8} {:>8} {:>10} {:>10}\n",
        "sample", "orig", "safe", "aggressive", "best save"
    ));
    let (mut to, mut ts, mut ta) = (0usize, 0usize, 0usize);
    for r in rows {
        to += r.original;
        ts += r.safe;
        ta += r.aggressive;
        out.push_str(&format!(
            "{:<20} {:>8} {:>8} {:>10} {:>9.1}%\n",
            r.name,
            r.original,
            r.safe,
            r.aggressive,
            r.aggressive_pct().max(r.safe_pct())
        ));
    }
    out.push_str(&format!(
        "{:<20} {:>8} {:>8} {:>10} {:>9.1}%\n",
        "TOTAL",
        to,
        ts,
        ta,
        pct_saved(to, ta.min(ts))
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggressive_beats_safe_and_strips_filler() {
        let text =
            "Please basically just really fix this in order to make it work for example now.\n"
                .repeat(3);
        let safe = compress_with_mode(&text, Mode::Safe);
        let agg = compress_with_mode(&text, Mode::Aggressive);
        assert!(estimate_tokens(&agg) < estimate_tokens(&safe));
        assert!(!agg.contains("basically"));
    }

    #[test]
    fn minify_code_strips_comments_keeps_strings() {
        let code = "// header\nfn main() { // inline\n    let url = \"https://x.com // not comment\";\n\n\n    println!(\"{}\", url); /* block */\n}\n";
        let out = minify_code(code, "rust");
        assert!(!out.contains("header"));
        assert!(out.contains("https://x.com // not comment"));
        assert!(!out.contains("\n\n"));
    }

    #[test]
    fn minify_python_keeps_indent() {
        let out = minify_code("# comment\ndef f():\n    return 1\n", "python");
        assert_eq!(out, "def f():\n    return 1\n");
    }

    #[test]
    fn minify_hash_strips_trailing_comments_keeps_strings() {
        // Trailing `#` comments used to survive in hash languages;
        // `#` inside strings/docstrings and glued to a word must not.
        let code = "#!/usr/bin/env python3\nx = 1  # set x\ny = \"a # not comment\"  # real\ns = '''doc # here\n\n# still doc'''\nprint(x)  # done\n";
        let out = minify_code(code, "python");
        assert_eq!(
            out,
            "#!/usr/bin/env python3\nx = 1\ny = \"a # not comment\"\ns = '''doc # here\n\n# still doc'''\nprint(x)\n"
        );
        let yaml = "url: http://x.test/#frag  # link\nname: \"a # b\" # note\n";
        assert_eq!(
            minify_code(yaml, "yaml"),
            "url: http://x.test/#frag\nname: \"a # b\"\n"
        );
    }

    #[test]
    fn minify_js_regex_literals_are_not_comments() {
        // A `//` inside a regex used to truncate the line, corrupting
        // the code; division and real comments must still work, and
        // spaces inside a pattern are significant.
        let code = "const re = /https?:\\/\\//; // url\nconst sp = /a  b[/\"]/g;\nlet q = total / count; // divide\nif (/^a+$/.test(s)) { go(); } /* ok */\nreturn /x\\/y/.test(s);\n";
        let out = minify_code(code, "javascript");
        assert_eq!(
            out,
            "const re = /https?:\\/\\//;\nconst sp = /a  b[/\"]/g;\nlet q = total / count;\nif (/^a+$/.test(s)) { go(); }\nreturn /x\\/y/.test(s);\n"
        );
    }

    #[test]
    fn minify_js_template_literals_span_lines_verbatim() {
        // Template contents are data: a `//` line, blank lines and
        // space runs inside a multi-line template used to be dropped
        // or collapsed, corrupting the string. Real comments after
        // the closing backtick must still go.
        let code = "const msg = `hello\n// not a comment\n\n  indented   spaces\nworld`; // real\nconst x = 1; // gone\n";
        let out = minify_code(code, "javascript");
        assert_eq!(
            out,
            "const msg = `hello\n// not a comment\n\n  indented   spaces\nworld`;\nconst x = 1;\n"
        );
        // Go raw strings: same, and a backslash does not escape the
        // closing backtick.
        let go = "s := `a\n// raw\nb\\`\nt := 1 // gone\n";
        assert_eq!(minify_code(go, "go"), "s := `a\n// raw\nb\\`\nt := 1\n");
    }

    #[test]
    fn minify_block_comment_does_not_glue_tokens() {
        // A block comment separates tokens; deleting it outright
        // glued them (`int/**/count` -> `intcount`, `a-/*c*/-b` ->
        // `a--b`), corrupting the code.
        let code =
            "int/**/count = a-/*minus*/-b;\nreturn/*value*/count; /* tail */\n/*head*/int x;\n";
        assert_eq!(
            minify_code(code, "c"),
            "int count = a- -b;\nreturn count;\nint x;\n"
        );
    }

    #[test]
    fn minify_rust_raw_strings_and_lifetimes() {
        // Raw-string contents are data: an odd quote before `//`
        // used to truncate the line, and multi-line raw strings
        // lost blank lines / space runs. Lifetimes (`&'a str`)
        // used to be read as char-literal starts, keeping the
        // trailing comment; real char literals still work.
        let code = "let s = r#\"say \"hi  // not a comment\"#; // real\nlet m = r#\"\nmulti // line\n\n  spaced   out\n\"#;\nlet b = br##\"bytes \"# still string\"##; /* gone */\nfn f<'a>(x: &'a str) -> &'a str { x } // comment\nlet c = '/'; let d = 2; // gone\nlet r#fn = 1; // raw ident\n";
        assert_eq!(
            minify_code(code, "rust"),
            "let s = r#\"say \"hi  // not a comment\"#;\nlet m = r#\"\nmulti // line\n\n  spaced   out\n\"#;\nlet b = br##\"bytes \"# still string\"##;\nfn f<'a>(x: &'a str) -> &'a str { x }\nlet c = '/'; let d = 2;\nlet r#fn = 1;\n"
        );
    }

    #[test]
    fn minify_css_url_is_not_a_comment() {
        // Unquoted url(...) is not a string, so the `//` in
        // url(http://…) used to truncate the line, corrupting the
        // stylesheet. Plain CSS has no `//` comments; SCSS does,
        // and real ones there must still go. `calc()` division is
        // not a regex literal either.
        let css = ".a { background: url(http://example.com/x.png); color: red; } /* hi */\n.b { background: url(//cdn.example.com/y.png); }\n.c { width: calc(100% / 3); background: URL(data:image/svg+xml;utf8,<svg>  a</svg>); }\n.d { background: url(\"a)b//c.png\"); }\n";
        assert_eq!(
            minify_code(css, "css"),
            ".a { background: url(http://example.com/x.png); color: red; }\n.b { background: url(//cdn.example.com/y.png); }\n.c { width: calc(100% / 3); background: URL(data:image/svg+xml;utf8,<svg>  a</svg>); }\n.d { background: url(\"a)b//c.png\"); }\n"
        );
        let scss =
            "$x: url(http://a.test/b.png); // real\n// full line\n.a { width: (100% / 3); }\n";
        assert_eq!(
            minify_code(scss, "scss"),
            "$x: url(http://a.test/b.png);\n.a { width: (100% / 3); }\n"
        );
    }

    #[test]
    fn minify_dash_comment_languages() {
        // Lua/SQL/Haskell comment with `--`; Lua `//` is floor
        // division and used to be truncated as a C comment.
        // Long strings/comments and `--` inside strings are data.
        let lua = "-- header\nlocal x = a // b -- floor div\nlocal s = \"-- not comment\"\nlocal t = [[keep  --  spaces\n\n  and lines]] -- tail\n--[[\nblock -- comment\n]]\nlocal u = [=[a]]b]=] -- tail\nprint(x) -- done\n";
        assert_eq!(
            minify_code(lua, "lua"),
            "local x = a // b\nlocal s = \"-- not comment\"\nlocal t = [[keep  --  spaces\n\n  and lines]]\nlocal u = [=[a]]b]=]\nprint(x)\n"
        );
        let sql = "-- header\nSELECT '--x', a /* mid */ FROM t; -- done\nSELECT b FROM u;\n";
        assert_eq!(
            minify_code(sql, "sql"),
            "SELECT '--x', a FROM t;\nSELECT b FROM u;\n"
        );
        assert_eq!(
            minify_code("x = a // b -- note\ny = 1\n", "haskell"),
            "x = a // b\ny = 1\n"
        );
    }

    #[test]
    fn minify_haskell_brace_comments_keep_pragmas() {
        // `{- ... -}` block comments (nested, multi-line) were kept,
        // so commented Haskell saved nothing; `{-# ... #-}` pragmas
        // are compiler input and `{-` inside a string is data.
        let hs = "{-# LANGUAGE OverloadedStrings #-}\n{- header\n{- nested -} still comment -}\nx = 1 {- mid -} + 2\ny = \"{- not comment -}\" -- tail\nz = a{-tight-}b\n";
        assert_eq!(
            minify_code(hs, "haskell"),
            "{-# LANGUAGE OverloadedStrings #-}\nx = 1 + 2\ny = \"{- not comment -}\"\nz = a b\n"
        );
        assert_eq!(minify_code("x = 1 {- c -} + 2\n", "elm"), "x = 1 + 2\n");
    }

    #[test]
    fn minify_ocaml_paren_comments_keep_quoted_strings() {
        // `(* ... *)` comments (nested, multi-line) were kept, so
        // commented OCaml saved nothing; `(*` inside a string or
        // quoted string `{id|...|id}` is data, `'a` is a type
        // variable, and `//` is an operator, not a comment.
        let ml = "(* header\n(* nested *) still comment *)\nlet inc x = x + 1 (* trailing *)\nlet s = \"(* not comment *)\"\nlet q = {sql|select  *  (* keep *)|sql}\nlet id : 'a -> 'a = fun x -> x (* id *)\nlet c = 'x'\nlet y = a // b\nlet t = {|line one\n\n  spaced   out (* keep *)|}\nlet z = 2\n";
        assert_eq!(
            minify_code(ml, "ocaml"),
            "let inc x = x + 1\nlet s = \"(* not comment *)\"\nlet q = {sql|select  *  (* keep *)|sql}\nlet id : 'a -> 'a = fun x -> x\nlet c = 'x'\nlet y = a // b\nlet t = {|line one\n\n  spaced   out (* keep *)|}\nlet z = 2\n"
        );
    }

    #[test]
    fn minify_fsharp_paren_comments_keep_verbatim_strings() {
        // F# `(* ... *)` comments (nested, multi-line) were kept,
        // and verbatim/triple-quoted string bodies were minified
        // as code: a `//` inside truncated the line, blank lines
        // dropped and space runs collapsed, corrupting the string.
        // `//` line comments still go, `'T` is a type variable,
        // and `(*)` stays the multiplication operator.
        let fs = "(* header\n(* nested *) still comment *)\nlet inc x = x + 1 // trailing\nlet s = \"(* not comment *)\" (* real *)\nlet v = @\"path // keep  \"\"quoted\"\" (* keep *)\"\nlet m = @\"line one\n\n  spaced   out // keep\"\nlet t = \"\"\"raw (* keep *)\n\n  spaced   out\"\"\" // tail\nlet id (x: 'T) : 'T = x (* id *)\nlet mul = (*) 2 3\nlet c = 'x'\nlet y = a / b\n";
        assert_eq!(
            minify_code(fs, "fsharp"),
            "let inc x = x + 1\nlet s = \"(* not comment *)\"\nlet v = @\"path // keep  \"\"quoted\"\" (* keep *)\"\nlet m = @\"line one\n\n  spaced   out // keep\"\nlet t = \"\"\"raw (* keep *)\n\n  spaced   out\"\"\"\nlet id (x: 'T) : 'T = x\nlet mul = (*) 2 3\nlet c = 'x'\nlet y = a / b\n"
        );
    }

    #[test]
    fn minify_csharp_verbatim_raw_interpolated_strings() {
        // C# verbatim/raw bodies were minified as code (blank lines
        // dropped, space runs collapsed) and an interpolated hole
        // containing a string truncated at its `//`. Real comments
        // still go, `""` inside verbatim is an escaped quote, a
        // shorter quote run inside a raw string is content, and
        // division is not a regex literal.
        let cs = "// header\nvar a = 1; // trailing\nvar v = @\"path // keep  \"\"quoted\"\"\" ;\nvar m = @\"line one\n\n  spaced   out // keep\" ;\nvar r = \"\"\"\n{ \"url\": \"http://x.test\" }\n\n  spaced   out \"\" keep\n\"\"\"; // tail\nvar i = $\"value {dict[\"a // b\"]} and {{literal}} {x:0.00}\"; // tail\nvar q = (a + b) / c / d;\nvar at = @class;\n";
        assert_eq!(
            minify_code(cs, "csharp"),
            "var a = 1;\nvar v = @\"path // keep  \"\"quoted\"\"\" ;\nvar m = @\"line one\n\n  spaced   out // keep\" ;\nvar r = \"\"\"\n{ \"url\": \"http://x.test\" }\n\n  spaced   out \"\" keep\n\"\"\";\nvar i = $\"value {dict[\"a // b\"]} and {{literal}} {x:0.00}\";\nvar q = (a + b) / c / d;\nvar at = @class;\n"
        );
    }

    #[test]
    fn minify_text_blocks_kept_verbatim() {
        // Java/Kotlin/Scala/Swift/Dart triple-quoted bodies were
        // minified as code: a `//` inside truncated the line,
        // blank lines dropped and space runs collapsed. Real
        // comments still go and division is not a regex literal.
        let java = "// header\nString s = \"\"\"\n  hello   // keep\n\n  \\\"\"\" still string\n  world  \"\"\"; // real\nint q = (a + b) / c / d;\n";
        assert_eq!(
            minify_code(java, "java"),
            "String s = \"\"\"\n  hello   // keep\n\n  \\\"\"\" still string\n  world  \"\"\";\nint q = (a + b) / c / d;\n"
        );
        let kotlin = "val s = \"\"\"a  b // keep\n\n  c\"\"\" // real\nval t = \"x\"\n";
        assert_eq!(
            minify_code(kotlin, "kotlin"),
            "val s = \"\"\"a  b // keep\n\n  c\"\"\"\nval t = \"x\"\n"
        );
        let dart = "var s = r'''a  b // keep\n\n  c'''; // real\nvar t = '''d  e''';\n";
        assert_eq!(
            minify_code(dart, "dart"),
            "var s = r'''a  b // keep\n\n  c''';\nvar t = '''d  e''';\n"
        );
    }

    #[test]
    fn minify_nested_block_comments() {
        // Rust/Swift/Kotlin/Scala block comments nest; ending at
        // the first `*/` leaked `still comment */` into the
        // output as code. Java does not nest: there the first
        // `*/` really does close the comment.
        let swift = "let x = 1 /* outer /* inner */ still comment */ + 2 // tail\n/* multi\n/* nested */\nstill comment\n*/\nlet y = \"/* keep */\"\nlet z = a/*tight*/b\n";
        assert_eq!(
            minify_code(swift, "swift"),
            "let x = 1 + 2\nlet y = \"/* keep */\"\nlet z = a b\n"
        );
        let rust = "let x = 1; /* outer /* inner */ still */ let y = 2;\n";
        assert_eq!(minify_code(rust, "rust"), "let x = 1; let y = 2;\n");
        let java = "int x = 1; /* outer /* inner */ int y = 2;\n";
        assert_eq!(minify_code(java, "java"), "int x = 1; int y = 2;\n");
    }

    #[test]
    fn minify_swift_raw_strings_kept_verbatim() {
        // Swift raw strings (#"..."#, ##"..."##, #"""..."""#)
        // were minified as code: a `//` after a bare quote
        // truncated the line, a `"""` without the closing hashes
        // ended a raw multiline body early and its space runs
        // then collapsed. Real comments still go.
        let swift = "// header\nlet a = #\"keep  double   spaces \" and // tail\"# // real\nlet b = ##\"path \\# still \"# raw\"##\nlet c = #\"\"\"\nbody \"\"\" not close\n  spaced   out\n\n\"\"\"#\nlet d = 1\n";
        assert_eq!(
            minify_code(swift, "swift"),
            "let a = #\"keep  double   spaces \" and // tail\"#\nlet b = ##\"path \\# still \"# raw\"##\nlet c = #\"\"\"\nbody \"\"\" not close\n  spaced   out\n\n\"\"\"#\nlet d = 1\n"
        );
    }

    #[test]
    fn minify_swift_regex_literals_kept_verbatim() {
        // Swift extended regexes (#/.../#) were minified as
        // code: the `//` in a URL pattern truncated the line
        // and significant space runs collapsed. Bare /.../ kept
        // its body but spaces collapsed too. Division and real
        // comments still work.
        let swift = "// header\nlet r = #/https?://[^  ]+/# // real\nlet s = ##/a  b /# still pattern/##\nlet t = /x[  ]y\\/z/ // real\nlet u = a / b / c // divide\nlet v = #/\n  multi   line\n/#\nlet w = 1\n";
        assert_eq!(
            minify_code(swift, "swift"),
            "let r = #/https?://[^  ]+/#\nlet s = ##/a  b /# still pattern/##\nlet t = /x[  ]y\\/z/\nlet u = a / b / c\nlet v = #/\n  multi   line\n/#\nlet w = 1\n"
        );
    }

    #[test]
    fn minify_swift_interpolation_holes_keep_nested_strings() {
        // A nested string inside a Swift interpolation hole ended
        // the outer string at its first quote, so a `//` inside
        // the hole truncated the line. Holes are scanned as code
        // (nested strings, raw strings, block comments); a bare
        // `\(` in a raw string is literal, `\#(` is its hole.
        let swift = "// header\nlet s = \"url \\(dict[\"a // b\"]) end\" // real\nlet t = \"x \\(foo(\"y // z\", 1))  spaced   inside\"\nlet u = #\"raw \\(literal) \\#(dict[#\"k\"#]) tail\"# // real\nlet v = \"a \\(x /* ) \" */ + 1) b\"\nlet w = 1 // tail\n";
        assert_eq!(
            minify_code(swift, "swift"),
            "let s = \"url \\(dict[\"a // b\"]) end\"\nlet t = \"x \\(foo(\"y // z\", 1))  spaced   inside\"\nlet u = #\"raw \\(literal) \\#(dict[#\"k\"#]) tail\"#\nlet v = \"a \\(x /* ) \" */ + 1) b\"\nlet w = 1\n"
        );
    }

    #[test]
    fn minify_dollar_interpolation_holes_keep_nested_strings() {
        // A nested string inside a Kotlin/Scala/Dart `${...}`
        // hole ended the outer string at its first quote, so a
        // `//` inside the hole truncated the line. Holes are
        // scanned as code (nested strings, char literals, block
        // comments); Dart raw strings have no holes at all.
        let kotlin = "// header\nval s = \"url ${dict[\"a // b\"]} end\" // real\nval t = \"x ${foo(\"y // z\", '}')}  spaced   inside\"\nval u = \"a ${x /* } \" */ + 1} b\"\nval w = 1 // tail\n";
        assert_eq!(
            minify_code(kotlin, "kotlin"),
            "val s = \"url ${dict[\"a // b\"]} end\"\nval t = \"x ${foo(\"y // z\", '}')}  spaced   inside\"\nval u = \"a ${x /* } \" */ + 1} b\"\nval w = 1\n"
        );
        let scala = "val s = s\"url ${dict(\"a // b\")} end\" // real\nval t = s\"cost $$5 ${x}  spaced   inside\"\nval w = 1 // tail\n";
        assert_eq!(
            minify_code(scala, "scala"),
            "val s = s\"url ${dict(\"a // b\")} end\"\nval t = s\"cost $$5 ${x}  spaced   inside\"\nval w = 1\n"
        );
        let dart = "var s = 'url ${dict['a // b']} end'; // real\nvar t = \"x ${foo('y // z')}  spaced   inside\";\nvar u = r'raw ${literal} \\'; // real\nvar w = 1; // tail\n";
        assert_eq!(
            minify_code(dart, "dart"),
            "var s = 'url ${dict['a // b']} end';\nvar t = \"x ${foo('y // z')}  spaced   inside\";\nvar u = r'raw ${literal} \\';\nvar w = 1;\n"
        );
    }

    #[test]
    fn minify_triple_interpolation_holes_keep_nested_triples() {
        // A triple-quoted string inside a `${...}` hole closed
        // the outer triple-quoted body at its first `"""`, so
        // the `//` inside the hole truncated the line. Holes
        // are scanned as code in triple bodies too (single-line
        // and multi-line); Scala plain `"""..."""` stays literal
        // and Dart raw triples have no holes.
        let kotlin = "// header\nval s = \"\"\"url ${dict[\"\"\"x // y\"\"\"]} end\"\"\" // real\nval t = \"\"\"\nurl ${dict[\"\"\"x // y\"\"\"]}   end\n\"\"\" // real\nval w = 1 // tail\n";
        assert_eq!(
            minify_code(kotlin, "kotlin"),
            "val s = \"\"\"url ${dict[\"\"\"x // y\"\"\"]} end\"\"\"\nval t = \"\"\"\nurl ${dict[\"\"\"x // y\"\"\"]}   end\n\"\"\"\nval w = 1\n"
        );
        let scala = "val s = s\"\"\"url ${dict(\"\"\"x // y\"\"\")} end\"\"\" // real\nval t = \"\"\"plain ${literal} // keep\"\"\" // real\nval w = 1 // tail\n";
        assert_eq!(
            minify_code(scala, "scala"),
            "val s = s\"\"\"url ${dict(\"\"\"x // y\"\"\")} end\"\"\"\nval t = \"\"\"plain ${literal} // keep\"\"\"\nval w = 1\n"
        );
        let dart = "var s = '''url ${dict['''x // y''']} end'''; // real\nvar t = r'''raw ${literal} // keep'''; // real\nvar w = 1; // tail\n";
        assert_eq!(
            minify_code(dart, "dart"),
            "var s = '''url ${dict['''x // y''']} end''';\nvar t = r'''raw ${literal} // keep''';\nvar w = 1;\n"
        );
    }

    #[test]
    fn minify_multiline_holes_keep_nested_triples() {
        // A `${...}` / `\(...)` hole spanning lines fell back to
        // literal body text: a nested triple-quoted string in
        // the hole closed the outer body at its first `"""`,
        // truncating the line at the `//` inside the hole and
        // desyncing every line after it. Holes are now tracked
        // as code across lines.
        let kotlin = "val s = \"\"\"v ${f(\"\"\"x // y\"\"\")\n  } end\"\"\" // real\nval t = \"\"\"v ${f(\"\"\"\nx // y\n\"\"\")} end\"\"\"\nval w = 1 // tail\n";
        assert_eq!(
            minify_code(kotlin, "kotlin"),
            "val s = \"\"\"v ${f(\"\"\"x // y\"\"\")\n  } end\"\"\"\nval t = \"\"\"v ${f(\"\"\"\nx // y\n\"\"\")} end\"\"\"\nval w = 1\n"
        );
        let scala =
            "val s = s\"\"\"v ${f(\"\"\"x // y\"\"\")\n  } end\"\"\" // real\nval w = 1 // tail\n";
        assert_eq!(
            minify_code(scala, "scala"),
            "val s = s\"\"\"v ${f(\"\"\"x // y\"\"\")\n  } end\"\"\"\nval w = 1\n"
        );
        let dart = "var s = '''v ${f('''x // y''')\n  } end'''; // real\nvar w = 1; // tail\n";
        assert_eq!(
            minify_code(dart, "dart"),
            "var s = '''v ${f('''x // y''')\n  } end''';\nvar w = 1;\n"
        );
        let swift = "let s = \"\"\"\nv \\(f(\"\"\"\nx // y\n\"\"\")) end\n\"\"\" // real\nlet t = \"\"\"v \\(dict[\"x // y\"]\n  .count) end\"\"\"\nlet w = 1 // tail\n";
        assert_eq!(
            minify_code(swift, "swift"),
            "let s = \"\"\"\nv \\(f(\"\"\"\nx // y\n\"\"\")) end\n\"\"\"\nlet t = \"\"\"v \\(dict[\"x // y\"]\n  .count) end\"\"\"\nlet w = 1\n"
        );
    }

    #[test]
    fn minify_interpolated_verbatim_holes_keep_nested_strings() {
        // A nested string inside a C#/F# $@"..." hole ended the
        // verbatim body at its first quote, so a `//` inside the
        // hole truncated the line. Holes are scanned as code;
        // verbatim text keeps `""` escapes, literal backslashes
        // and `{{`/`}}` braces. F# $"..." holes work the same.
        let cs = "// header\nvar s = $@\"url {dict[\"a // b\"]} end\"; // real\nvar t = @$\"say \"\"hi\"\" {{x}} {foo(\"y // z\", '}')}  spaced   inside\";\nvar u = $@\"path C:\\temp {x}\"; // tail\nvar w = 1; // tail\n";
        assert_eq!(
            minify_code(cs, "csharp"),
            "var s = $@\"url {dict[\"a // b\"]} end\";\nvar t = @$\"say \"\"hi\"\" {{x}} {foo(\"y // z\", '}')}  spaced   inside\";\nvar u = $@\"path C:\\temp {x}\";\nvar w = 1;\n"
        );
        let fs = "// header\nlet s = $@\"url {dict[\"a // b\"]} end\" // real\nlet t = $\"x {foo(\"y // z\")}  spaced   inside\"\nlet w = 1 // tail\n";
        assert_eq!(
            minify_code(fs, "fsharp"),
            "let s = $@\"url {dict[\"a // b\"]} end\"\nlet t = $\"x {foo(\"y // z\")}  spaced   inside\"\nlet w = 1\n"
        );
    }

    #[test]
    fn minify_fsharp_hole_paren_comments_keep_string() {
        // A quote or `}` inside a nested `(* ... *)` comment in an
        // F# interpolation hole desynced the hole scan: the quote
        // opened a phantom string that swallowed the rest of the
        // line, so the trailing `//` comment survived. Holes now
        // skip paren comments whole (nested included), in both
        // $"..." and $@"..." forms; C# holes are unaffected.
        let fs = "// header\nlet a = $\"url {x (* } \" *) + y} end\" // real\nlet b = $\"url {x (* outer (* inner \" *) still } *) + y} end\" // real\nlet c = $@\"path {x (* \"q\" *) + y}  spaced   inside\" // real\nlet d = $\"url {f \"*) // x\"} end\" // real\nlet w = 1 // tail\n";
        assert_eq!(
            minify_code(fs, "fsharp"),
            "let a = $\"url {x (* } \" *) + y} end\"\nlet b = $\"url {x (* outer (* inner \" *) still } *) + y} end\"\nlet c = $@\"path {x (* \"q\" *) + y}  spaced   inside\"\nlet d = $\"url {f \"*) // x\"} end\"\nlet w = 1\n"
        );
    }

    #[test]
    fn minify_multiline_interpolated_verbatim_holes_keep_nested_strings() {
        // A multi-line C#/F# $@"..." body fell back to the plain
        // verbatim state, so a nested string inside a hole on a
        // later line closed the body at its first quote and a
        // `//` inside the hole truncated the line. Holes are now
        // scanned as code in the multi-line state too; verbatim
        // text keeps `""` escapes, `{{`/`}}` and space runs.
        let cs = "// header\nvar s = $@\"line one\nurl {dict[\"a // b\"]} end\"; // real\nvar t = 1; // tail\n";
        assert_eq!(
            minify_code(cs, "csharp"),
            "var s = $@\"line one\nurl {dict[\"a // b\"]} end\";\nvar t = 1;\n"
        );
        let fs = "let s = $@\"line one  spaced   inside\nsay \"\"hi\"\" {{x}} {dict[\"a // b\"]} end\" // real\nlet w = 1 // tail\n";
        assert_eq!(
            minify_code(fs, "fsharp"),
            "let s = $@\"line one  spaced   inside\nsay \"\"hi\"\" {{x}} {dict[\"a // b\"]} end\"\nlet w = 1\n"
        );
    }

    #[test]
    fn minify_csharp_raw_interpolated_holes_keep_nested_raw_strings() {
        // An interpolated raw string body was treated as plain
        // raw text, so a raw string inside a hole closed the
        // outer body at its first quote run and a `//` inside
        // the hole truncated the line. Holes are now scanned as
        // code (`$` count = braces needed; fewer are literal),
        // single-line and multi-line; plain raw stays literal.
        let cs = "var a = $\"\"\"url {dict[\"\"\"x // y\"\"\"]}  end\"\"\"; // drop\nvar b = $$\"\"\"url {{dict[\"\"\"x // y\"\"\"]}} {literal}  end\"\"\"; // drop\nvar c = $\"\"\"\n    url {dict[\"\"\"x // y\"\"\"]}  end\n    \"\"\"; // drop\nvar d = \"\"\"plain {not hole}  x\"\"\"; // drop\n";
        assert_eq!(
            minify_code(cs, "csharp"),
            "var a = $\"\"\"url {dict[\"\"\"x // y\"\"\"]}  end\"\"\";\nvar b = $$\"\"\"url {{dict[\"\"\"x // y\"\"\"]}} {literal}  end\"\"\";\nvar c = $\"\"\"\n    url {dict[\"\"\"x // y\"\"\"]}  end\n    \"\"\";\nvar d = \"\"\"plain {not hole}  x\"\"\";\n"
        );
    }

    #[test]
    fn minify_fsharp_triple_interpolated_holes_keep_nested_triples() {
        // An interpolated triple-quoted body was treated as plain
        // text, so a triple-quoted string inside a hole closed
        // the outer body at its first `"""` and a `//` inside
        // the hole truncated the line. Holes are now scanned as
        // code (`{{`/`}}` literal), single-line and multi-line;
        // plain triple-quoted strings stay literal.
        let fs = "let a = $\"\"\"url {m[\"\"\"x // y\"\"\"]}  end {{lit}} \"\"\"; // drop\nlet b = $\"\"\"\n    url {m[\"\"\"x // y\"\"\"]}  end\n    \"\"\"; // drop\nlet c = \"\"\"plain {not hole}  x\"\"\"; // drop\n";
        assert_eq!(
            minify_code(fs, "fsharp"),
            "let a = $\"\"\"url {m[\"\"\"x // y\"\"\"]}  end {{lit}} \"\"\";\nlet b = $\"\"\"\n    url {m[\"\"\"x // y\"\"\"]}  end\n    \"\"\";\nlet c = \"\"\"plain {not hole}  x\"\"\";\n"
        );
    }

    #[test]
    fn minify_multiline_csharp_holes_keep_nested_bodies() {
        // A hole spanning lines in a C#/F# verbatim, raw or
        // triple-quoted body fell back to literal body text, so a
        // nested string closing on a later line closed the outer
        // body early: `tail // not comment` was truncated at the
        // `//` and the real comment after the string was kept.
        // Holes are now tracked as code across lines.
        let cs = "var s = $@\"\n{dict[$@\"\ninner // not comment\n\"]} tail // not comment\nend\";\nvar x = 1; // real comment\n";
        assert_eq!(
            minify_code(cs, "csharp"),
            "var s = $@\"\n{dict[$@\"\ninner // not comment\n\"]} tail // not comment\nend\";\nvar x = 1;\n"
        );
        let raw = "var s = $\"\"\"\n{dict[$\"\"\"\ninner // not comment\n\"\"\"]} tail // not comment\nend\"\"\";\nvar x = 1; // real comment\n";
        assert_eq!(
            minify_code(raw, "csharp"),
            "var s = $\"\"\"\n{dict[$\"\"\"\ninner // not comment\n\"\"\"]} tail // not comment\nend\"\"\";\nvar x = 1;\n"
        );
        let fs = "let s = $\"\"\"\n{dict[$\"\"\"\ninner // not comment\n\"\"\"]} tail // not comment\nend\"\"\"\nlet x = 1 // real comment\n";
        assert_eq!(
            minify_code(fs, "fsharp"),
            "let s = $\"\"\"\n{dict[$\"\"\"\ninner // not comment\n\"\"\"]} tail // not comment\nend\"\"\"\nlet x = 1\n"
        );
    }

    #[test]
    fn minify_multiline_regular_interpolated_holes_keep_nested_strings() {
        // A hole spanning lines in a regular C#/F# $"..." string
        // (C# 11) fell through to plain quote handling, so the
        // nested string in the hole closed the outer string early
        // and `tail // not comment` was truncated at the `//`,
        // losing the closing quote. Holes are now tracked as
        // code across lines, like verbatim/raw bodies.
        let cs = "var s = $\"url {\n    dict[\"a // b\"]\n} tail // not comment\"; // real comment\nvar x = 1; // real comment\n";
        assert_eq!(
            minify_code(cs, "csharp"),
            "var s = $\"url {\n    dict[\"a // b\"]\n} tail // not comment\";\nvar x = 1;\n"
        );
        let fs = "let s = $\"url {\n    dict[\"a // b\"]\n} tail // not comment\" // real comment\nlet x = 1 // real comment\n";
        assert_eq!(
            minify_code(fs, "fsharp"),
            "let s = $\"url {\n    dict[\"a // b\"]\n} tail // not comment\"\nlet x = 1\n"
        );
    }

    #[test]
    fn minify_fsharp_plain_string_spans_lines_verbatim() {
        // A plain (non-interpolated) F# "..." string may span
        // lines; it fell through to plain quote handling, so the
        // following lines were minified as code: blank lines
        // dropped, space runs collapsed and a `(* ... *)` line
        // removed, corrupting the string.
        let fs = "let s = \"first // not comment\n\n   indented   spaces\n(* not comment *)\nsecond \\\"quoted\\\" // still string\nlast\" // real comment\nlet x = 1 // real comment\n";
        assert_eq!(
            minify_code(fs, "fsharp"),
            "let s = \"first // not comment\n\n   indented   spaces\n(* not comment *)\nsecond \\\"quoted\\\" // still string\nlast\"\nlet x = 1\n"
        );
    }

    #[test]
    fn minify_php_hash_comments_and_heredocs() {
        // PHP `#` comments were kept, and heredoc bodies were
        // minified as code: a `//` inside one truncated the line,
        // blank lines dropped and space runs collapsed, corrupting
        // the string. `#[...]` attributes and `#` in strings stay.
        let php = "<?php\n# header\n$x = 1; # trailing\n#[Route(\"/a#b\")] function f() {}\n$s = \"# not comment\"; // real\n$t = <<<EOT\nhello // not comment\n\n  spaced   out # keep\nEOT;\n$u = <<<'NOW'\nraw $x // keep\nNOW;\n$q = $a / $b / $c; // divide\necho $x;\n";
        assert_eq!(
            minify_code(php, "php"),
            "<?php\n$x = 1;\n#[Route(\"/a#b\")] function f() {}\n$s = \"# not comment\";\n$t = <<<EOT\nhello // not comment\n\n  spaced   out # keep\nEOT;\n$u = <<<'NOW'\nraw $x // keep\nNOW;\n$q = $a / $b / $c;\necho $x;\n"
        );
    }

    #[test]
    fn minify_shell_heredoc_bodies_verbatim() {
        // Shell heredoc bodies were minified as code: a `#` inside
        // one truncated the line and blank lines were dropped,
        // corrupting the string. Quoted/`<<-` delimiters and two
        // heredocs queued on one line work; herestrings, quoted
        // `<<` and arithmetic shifts start no heredoc.
        let sh = "#!/bin/bash\n# header\ncat <<EOF # real comment\nhello   world # not comment\n\nEOF\ncat <<-'SQL'\n\tselect '#x';\n\tSQL\ncat <<A; cat <<B\nbody # a\nA\nbody # b\nB\ngrep x <<< \"$y # keep\" # tail\necho \"<<EOF\" # tail\nn=$((x << y)) # tail\necho done # tail\n";
        assert_eq!(
            minify_code(sh, "bash"),
            "#!/bin/bash\ncat <<EOF\nhello   world # not comment\n\nEOF\ncat <<-'SQL'\n\tselect '#x';\n\tSQL\ncat <<A; cat <<B\nbody # a\nA\nbody # b\nB\ngrep x <<< \"$y # keep\"\necho \"<<EOF\"\nn=$((x << y))\necho done\n"
        );
    }

    #[test]
    fn minify_python_fstring_holes_keep_nested_strings() {
        // Python 3.12 f-string holes may reuse the outer quote:
        // f"{d["a # b"]}" was truncated at the `#` inside the
        // nested string. Holes are code (nested f-strings, format
        // specs), {{/}} are literal, real comments still go.
        let py = "x = f\"{d[\"a # b\"]}\"  # comment\ny = f'{d['k # v']}' # c2\nz = f\"{{lit}} {a} # text\" # real\nw = f\"{a:>{width}} {b!r}\" # c3\nv = rf\"{d[\"#\"]}\" # c4\nu = f\"{f'{d[\"#\"]}'}\" # c5\nt = f\"\"\"head {d[\"#\"]}\nbody # keep\n\ntail\"\"\" # c6\nprint(x) # tail\n";
        assert_eq!(
            minify_code(py, "python"),
            "x = f\"{d[\"a # b\"]}\"\ny = f'{d['k # v']}'\nz = f\"{{lit}} {a} # text\"\nw = f\"{a:>{width}} {b!r}\"\nv = rf\"{d[\"#\"]}\"\nu = f\"{f'{d[\"#\"]}'}\"\nt = f\"\"\"head {d[\"#\"]}\nbody # keep\n\ntail\"\"\"\nprint(x)\n"
        );
    }

    #[test]
    fn minify_ruby_block_heredoc_and_data() {
        // Ruby `=begin`/`=end` block comments leaked as code (and
        // a `#` inside one truncated the line), heredoc bodies
        // lost blank lines, and the `__END__` DATA section was
        // minified as code. Shifts and quoted `<<~` start nothing.
        let rb = "x = 1 # c\n=begin\nblock  comment # stuff\n\n=end\ny = arr << item # c\nz = a<<~flags\ns = \"<<~SQL\" # c\nq = <<~SQL\n  SELECT  * -- keep\n\n  WHERE a = '#x'\n  SQL\nt = <<-'text'\nkeep  #  this\ntext\nputs q # done\n__END__\ndata  # keep\n\nmore\n";
        assert_eq!(
            minify_code(rb, "ruby"),
            "x = 1\ny = arr << item\nz = a<<~flags\ns = \"<<~SQL\"\nq = <<~SQL\n  SELECT  * -- keep\n\n  WHERE a = '#x'\n  SQL\nt = <<-'text'\nkeep  #  this\ntext\nputs q\n__END__\ndata  # keep\n\nmore\n"
        );
    }

    #[test]
    fn minify_julia_nested_block_comments() {
        // Julia `#= ... =#` block comments nest; previously the
        // inner lines leaked as code (`still comment =#` survived)
        // and a `#` inside one truncated the line. `#=` inside a
        // string or `"""..."""` body is content, code after a
        // closing `=#` on the same line is kept, and tokens either
        // side of a removed block are not glued together.
        let jl = "x = 1 #= outer\n#= inner =#\nstill comment =# y = 2 # tail\nz = \"#= keep\" # real\nw = a#=c=#b\ns = \"\"\"body #= keep\n\n=# keep\"\"\" # tail\n# full line\nv = 3# glued comment\n";
        assert_eq!(
            minify_code(jl, "julia"),
            "x = 1\ny = 2\nz = \"#= keep\"\nw = a b\ns = \"\"\"body #= keep\n\n=# keep\"\"\"\nv = 3\n"
        );
    }

    #[test]
    fn minify_perl_pod_heredoc_and_data() {
        // Perl POD leaked as code (a `#` inside truncated the
        // line), heredoc bodies lost blank lines and were cut at
        // `#`, and the __DATA__ section was minified as code.
        // Shifts and quoted `<<EOF` start no heredoc, and POD
        // inside a heredoc body is content.
        let pl = "my $x = 1; # c\n\n=head1 NAME\n\nDocs # not a comment\n\n=cut\n\nmy $s = <<~\"EOF\";\nhello  # keep\n\n=head1 not pod\n  EOF\nmy $y = $x << 2; # shift\nsay \"<<EOF\"; # quoted\nprint <<'END';\nbody # keep\nEND\n__DATA__\ndata  # keep\n\nmore\n";
        assert_eq!(
            minify_code(pl, "perl"),
            "my $x = 1;\nmy $s = <<~\"EOF\";\nhello  # keep\n\n=head1 not pod\n  EOF\nmy $y = $x << 2;\nsay \"<<EOF\";\nprint <<'END';\nbody # keep\nEND\n__DATA__\ndata  # keep\n\nmore\n"
        );
    }

    #[test]
    fn minify_powershell_block_comments_and_here_strings() {
        // PowerShell `<# ... #>` block comments leaked as code
        // and here-string bodies were cut at `#` with blank
        // lines dropped, corrupting the string. `<#`/`#` inside
        // strings, `$(...)` holes, arrays and hashtables stay.
        let ps = "<# block\n   still comment #>\n$x = 1 <# inline #> + 2 # tail\n$msg = @\"\nhello # not comment\n\n<# keep #>\n\"@; $w = 3 # tail\n$single = @'\nliteral $x # keep\n'@\n$y = \"<# not comment #>\" # tail\n$z = \"$( \"a # b\" ) keep\" # tail\n$arr = @(\"a # b\", 'c') # tail\nWrite-Host $x#glued\n";
        assert_eq!(
            minify_code(ps, "powershell"),
            "$x = 1   + 2\n$msg = @\"\nhello # not comment\n\n<# keep #>\n\"@; $w = 3\n$single = @'\nliteral $x # keep\n'@\n$y = \"<# not comment #>\"\n$z = \"$( \"a # b\" ) keep\"\n$arr = @(\"a # b\", 'c')\nWrite-Host $x#glued\n"
        );
    }

    #[test]
    fn minify_elixir_heredocs_and_sigils() {
        // Elixir heredoc bodies were cut at `#` with blank lines
        // dropped, and sigil contents (`~S(keep # this)`) were
        // truncated at the `#`. `#` in strings, interpolation
        // holes and `?#` char literals is content; real comments
        // still go, and code after a closing triple is kept.
        let ex = "defmodule M do # mod\n  @doc \"\"\"\n  Says # hello\n\n  # not a comment\n  \"\"\"\n  def hi(name), do: \"hi #{name} # !\" # tail\n  @s ~s\"\"\"\n  sigil # body\n\n  end\n  \"\"\"\n  def x, do: ~S(keep # this)\n  def y, do: ~r/a#b/i # tail\n  def z, do: ?#\n  def w, do: \"#{inspect(\"a # b\")} end\" # tail\nend\n";
        assert_eq!(
            minify_code(ex, "elixir"),
            "defmodule M do\n  @doc \"\"\"\n  Says # hello\n\n  # not a comment\n  \"\"\"\n  def hi(name), do: \"hi #{name} # !\"\n  @s ~s\"\"\"\n  sigil # body\n\n  end\n  \"\"\"\n  def x, do: ~S(keep # this)\n  def y, do: ~r/a#b/i\n  def z, do: ?#\n  def w, do: \"#{inspect(\"a # b\")} end\"\nend\n"
        );
    }

    #[test]
    fn minify_erlang_percent_comments_and_triples() {
        // Erlang `%` comments were kept, so commented Erlang
        // saved nothing. `%` in strings, quoted atoms, sigils
        // and `$%` char literals is content; triple-quoted
        // bodies stay verbatim and code after a closing triple
        // is processed normally.
        let erl = "% module\n-module(demo). % trailing\ns() -> \"keep % // this\". % tail\na() -> 'atom%name'.\nc() -> $%.\nd() -> ~s(keep % this). % tail\ne() -> \"\"\"\n  body % keep\n\n  more\n  \"\"\" ++ \"x\". % tail\nf() -> 1. % done\n";
        assert_eq!(
            minify_code(erl, "erlang"),
            "-module(demo).\ns() -> \"keep % // this\".\na() -> 'atom%name'.\nc() -> $%.\nd() -> ~s(keep % this).\ne() -> \"\"\"\n  body % keep\n\n  more\n  \"\"\" ++ \"x\".\nf() -> 1.\n"
        );
    }

    #[test]
    fn minify_nim_hash_and_block_comments() {
        // Nim `#`/`#[ ]#` comments were kept, so commented Nim
        // saved nothing. `#` in strings (plain, raw, generalized),
        // char literals and backtick identifiers is content;
        // block comments nest, triple-quoted bodies stay
        // verbatim, and code after a closing triple/block is
        // processed normally.
        let nim = "# module\necho \"keep # this\" # tail\n#[ outer\n#[ inner ]#\nstill comment ]#\necho r\"raw # \"\"q\"\"\" # tail\nlet c = '#'\nlet `a#b` = 1 # tail\nlet s = \"\"\"\n  body # keep\n\n  more\"\"\" & \"x\" # tail\necho fmt\"hi {name} # !\" # tail\n##[ doc\nblock ]##\necho 2\n";
        assert_eq!(
            minify_code(nim, "nim"),
            "echo \"keep # this\"\necho r\"raw # \"\"q\"\"\"\nlet c = '#'\nlet `a#b` = 1\nlet s = \"\"\"\n  body # keep\n\n  more\"\"\" & \"x\"\necho fmt\"hi {name} # !\"\necho 2\n"
        );
    }

    #[test]
    fn minify_d_nested_plus_comments_and_token_strings() {
        // D `/+ ... +/` comments nest and were kept whole, so
        // commented D saved nothing. Markers inside strings
        // (plain, WYSIWYG, hex, delimited), char literals and
        // `q{ ... }` token strings are content; token/backtick/
        // heredoc bodies stay verbatim across lines, and code
        // after a closing block is processed normally.
        let d = "/+ outer\n/+ inner +/\nstill comment +/\nvoid main() { writeln(\"keep // this\"); } // tail\nstring a = `raw /* keep */`; /* gone */ int x = 1;\nstring b = r\"keep /+ this\"; // tail\nchar c = '/';\nstring t = q{ writeln(\"}\"); // keep\n\n  int y; }; // tail\nstring h = q\"EOS\nbody // keep\n\nEOS\"; // tail\nint z = a/+c+/b;\n";
        assert_eq!(
            minify_code(d, "d"),
            "void main() { writeln(\"keep // this\"); }\nstring a = `raw /* keep */`;  int x = 1;\nstring b = r\"keep /+ this\";\nchar c = '/';\nstring t = q{ writeln(\"}\"); // keep\n\n  int y; };\nstring h = q\"EOS\nbody // keep\n\nEOS\";\nint z = a b;\n"
        );
    }

    #[test]
    fn minify_crystal_hash_comments_and_heredocs() {
        // Crystal `#` comments were kept (unknown language) and
        // heredoc blank lines dropped. `#` inside strings,
        // `#{...}` holes, char literals, %-literals and regexes
        // is content; shifts queue no heredoc.
        let cr = "# comment\nx = \"keep # this #{d[\"a # b\"]}\" # tail\nc = '#'\nw = %w(one #two) # tail\nr = /a#b/ # tail\ny = <<-EOS\nbody # keep\n\n  EOS\narr << item # tail\nputs x # tail\n";
        assert_eq!(
            minify_code(cr, "crystal"),
            "x = \"keep # this #{d[\"a # b\"]}\"\nc = '#'\nw = %w(one #two)\nr = /a#b/\ny = <<-EOS\nbody # keep\n\n  EOS\narr << item\nputs x\n"
        );
    }

    #[test]
    fn minify_ada_dash_comments_keep_strings_and_chars() {
        // Ada `--` comments were kept (unknown language). `--`
        // inside strings (with `""` escapes) and char literals
        // is content; attribute ticks start no char literal, and
        // spaced double negation is not a comment.
        let ada = "-- comment\nS : String := \"keep -- this \"\"q\"\"\"; -- tail\nC : Character := '-'; -- tail\nQ : Character := '''; -- tail\nX : Integer := A - -1; -- tail\nN : Integer := Arr'Length; -- tail\nT : Integer := Integer'(42); -- tail\n";
        assert_eq!(
            minify_code(ada, "ada"),
            "S : String := \"keep -- this \"\"q\"\"\";\nC : Character := '-';\nQ : Character := ''';\nX : Integer := A - -1;\nN : Integer := Arr'Length;\nT : Integer := Integer'(42);\n"
        );
    }

    #[test]
    fn minify_lisp_semicolon_comments_keep_strings_and_chars() {
        // Lisp `;` comments were kept (unknown language). `;`
        // inside strings (incl. multi-line bodies), char literals
        // and bar symbols is content; `#| |#` blocks nest and
        // removing one must not glue tokens together.
        let scm = "; comment\n(define s \"keep ; this\") ; tail\n(define c #\\;) ; tail\n(define sym '|keep ; this|) ; tail\n#| outer #| inner |# still |# (define y 1) ; tail\n(define z (list a#|x|#b))\n(define m \"line one\n\n  keep ; spaces\") ; tail\n";
        assert_eq!(
            minify_code(scm, "scheme"),
            "(define s \"keep ; this\")\n(define c #\\;)\n(define sym '|keep ; this|)\n(define y 1)\n(define z (list a b))\n(define m \"line one\n\n  keep ; spaces\")\n"
        );
        let clj = "; comment\n(def s \"keep ; this\") ; tail\n(def c \\;) ; tail\n(def r #\"a;b\") ; tail\n";
        assert_eq!(
            minify_code(clj, "clojure"),
            "(def s \"keep ; this\")\n(def c \\;)\n(def r #\"a;b\")\n"
        );
    }

    #[test]
    fn minify_pascal_brace_and_paren_comments_keep_strings() {
        // Pascal `{ }` / `(* *)` comments were kept (unknown
        // language). Markers inside `'...'` strings (`''` escape)
        // are content, `{$...}` directives stay, and removing a
        // block must not glue tokens together.
        let pas = "{ comment }\nprogram Demo; { trailing }\n{$IFDEF DEBUG}\nvar s: string = 'keep { this } (* and *) // it''s';\n(* block\nstill comment *) writeln(s); // tail\nvar x: Integer = a{mid}b;\n(*$R *.res*)\nend.\n";
        assert_eq!(
            minify_code(pas, "pascal"),
            "program Demo;\n{$IFDEF DEBUG}\nvar s: string = 'keep { this } (* and *) // it''s';\nwriteln(s);\nvar x: Integer = a b;\n(*$R *.res*)\nend.\n"
        );
    }

    #[test]
    fn minify_fortran_bang_comments_keep_strings() {
        // Fortran `!` comments were kept (unknown language).
        // Markers inside strings (doubled-quote escapes) are
        // content and `!$omp` directives stay verbatim.
        let f90 = "! comment\nprogram demo ! tail\n!$omp parallel do\n  character(len=*) :: s = \"keep ! this\" ! tail\n  character(len=*) :: t = 'it''s ! here'\n  logical :: ok = a /= b ! tail\nend program demo\n";
        assert_eq!(
            minify_code(f90, "fortran"),
            "program demo\n!$omp parallel do\n  character(len=*) :: s = \"keep ! this\"\n  character(len=*) :: t = 'it''s ! here'\n  logical :: ok = a /= b\nend program demo\n"
        );
    }

    #[test]
    fn minify_matlab_percent_comments_keep_strings_and_transpose() {
        // MATLAB `%` comments were kept (unknown language).
        // `%` inside strings (doubled-quote escapes) is content,
        // a `'` after a value is transpose, and `%{ ... %}`
        // block comments (alone on their lines) nest.
        let m = "% comment\nx = 1; % tail\ns = 'keep % this'; % tail\nt = \"keep % too\";\nu = 'it''s % here';\ny = a' % tail\nz = b.'; % tail\n%{\nblock % gone\n%{\nnested\n%}\nstill gone\n%}\nw = 2;\n";
        assert_eq!(
            minify_code(m, "matlab"),
            "x = 1;\ns = 'keep % this';\nt = \"keep % too\";\nu = 'it''s % here';\ny = a'\nz = b.';\nw = 2;\n"
        );
    }

    #[test]
    fn minify_octave_hash_and_percent_comments_keep_strings() {
        // Octave was an unknown language, so `%`/`#` comments
        // were kept. Markers in strings are content, a `'` after
        // a value is transpose, double-quoted strings use
        // backslash escapes, and `%{ %}` / `#{ #}` blocks nest.
        let m = "# comment\nx = 1; # tail\ny = 2; % tail\ns = 'keep # % this'; # tail\nt = \"keep \\\" # % this\"; % tail\nu = 'it''s # here';\nv = a' # tail\nw = b.'; % tail\n#{\nblock # gone\n#{\nnested\n#}\nstill gone\n#}\n%{\nalso gone\n%}\nz = 3;\n";
        assert_eq!(
            minify_code(m, "octave"),
            "x = 1;\ny = 2;\ns = 'keep # % this';\nt = \"keep \\\" # % this\";\nu = 'it''s # here';\nv = a'\nw = b.';\nz = 3;\n"
        );
    }

    #[test]
    fn minify_tex_percent_comments_keep_escapes_and_paragraphs() {
        // TeX `%` comments were kept (unknown language) and blank
        // lines (paragraph breaks) were dropped. `\\%` is literal,
        // `\\\\%` is a line break plus comment, `%` inside
        // `\\verb`/`\\url` and verbatim bodies is content, and
        // `comment` environments are dropped whole.
        let tex = "% comment\nHello 50\\% off % tail\n\\\\% tail\nText \\verb|a%b| and \\url{http://x/50%20} end % tail\n\n\nNew para.\n\\begin{verbatim}\nkeep % this\n\n  spaces\n\\end{verbatim} % tail\n\\begin{comment}\ngone % here\n\\end{comment}\nAfter.\n";
        assert_eq!(
            minify_code(tex, "latex"),
            "Hello 50\\% off\n\\\\\nText \\verb|a%b| and \\url{http://x/50%20} end\n\nNew para.\n\\begin{verbatim}\nkeep % this\n\n  spaces\n\\end{verbatim}\nAfter.\n"
        );
    }

    #[test]
    fn minify_vhdl_dash_and_block_comments_keep_strings() {
        // VHDL was an unknown language, so `--`/`/* */` comments
        // were kept whole. Markers in strings, char literals and
        // extended identifiers are content; `clk'event` is an
        // attribute tick, not a char literal.
        let vhdl = "-- header\nsignal a : bit; -- tail\nsignal s : string := \"keep -- /* this \"\" ok\"; -- tail\nsignal c : character := '-'; -- tail\nsignal \\my -- name\\ : bit;\nwait until clk'event; -- tail\n/* block\n   still */ signal b : bit; /* inline */ signal d : bit;\nsignal e : bit;/*x*/signal f : bit;\n";
        assert_eq!(
            minify_code(vhdl, "vhdl"),
            "signal a : bit;\nsignal s : string := \"keep -- /* this \"\" ok\";\nsignal c : character := '-';\nsignal \\my -- name\\ : bit;\nwait until clk'event;\nsignal b : bit; signal d : bit;\nsignal e : bit; signal f : bit;\n"
        );
    }

    #[test]
    fn minify_vim_comments_keep_strings_mappings_and_heredocs() {
        // Vimscript was an unknown language, so `"` comments were
        // kept whole. A quote is a string only where an expression
        // is expected (`echo "hi"`, after `=`/`.`/`==#`), a comment
        // after a complete command/value; mapping and substitute
        // lines are literal, `@"` is a register, heredoc bodies
        // (including blank lines) are content.
        let vim = "\" header\nset number \" show numbers\necho \"hi there\" \" tail\nlet g:x = \"a\" . 'b''c' \" tail\nif g:x ==# 'a \" b' \" tail\nlet g:reg = @\" \" tail\nnnoremap <leader>y \"+y\ninoremap \" \"\"<Left>\n'<,'>s/foo\"bar/baz/g\nlet g:list = [\n      \\ \"one\",\n      \\ 'two',\n      \\ ]\nlet g:text =<< trim END\n  keep \" this\n\n  END\nlua << LUAEOF\nprint(\"keep\") -- raw\nLUAEOF\n";
        assert_eq!(
            minify_code(vim, "vim"),
            "set number\necho \"hi there\"\nlet g:x = \"a\" . 'b''c'\nif g:x ==# 'a \" b'\nlet g:reg = @\"\nnnoremap <leader>y \"+y\ninoremap \" \"\"<Left>\n'<,'>s/foo\"bar/baz/g\nlet g:list = [\n      \\ \"one\",\n      \\ 'two',\n      \\ ]\nlet g:text =<< trim END\n  keep \" this\n\n  END\nlua << LUAEOF\nprint(\"keep\") -- raw\nLUAEOF\n"
        );
        // Vim9: `#` comments, `$"..."` interpolation holes are
        // code, glued `#ffffff` is a color, not a comment.
        let vim9 = "vim9script\n# header\nvar x = \"keep # this\" # tail\nvar y = $\"val {x .. \"inner #\"} end\" # tail\nhi Normal guifg=#ffffff # tail\n";
        assert_eq!(
            minify_code(vim9, "vim"),
            "vim9script\nvar x = \"keep # this\"\nvar y = $\"val {x .. \"inner #\"} end\"\nhi Normal guifg=#ffffff\n"
        );
    }

    #[test]
    fn minify_cobol_floating_and_fixed_comments_keep_literals() {
        // COBOL was an unknown language, so `*>` and column-7
        // comments were kept whole. Markers in literals and
        // ==pseudo-text== are content; directives stay verbatim.
        let cobol = ">>SOURCE FORMAT FREE\n       IDENTIFICATION DIVISION.\n      * fixed comment\n000200/ page eject comment\n       PROGRAM-ID. DEMO. *> floating\n       DATA DIVISION.\n       01 MSG PIC X(20) VALUE \"keep *> this \"\" ok\". *> tail\n       01 HEXV PIC X(4) VALUE X\"2A3E\".\n       01 Q PIC X(9) VALUE 'it''s *> x'.\n       PROCEDURE DIVISION.\n           COPY REPLACING ==OLD *> TEXT== BY ==NEW==. *> tail\n           DISPLAY MSG. *> show it\n           STOP RUN.\n";
        assert_eq!(
            minify_code(cobol, "cobol"),
            ">>SOURCE FORMAT FREE\n       IDENTIFICATION DIVISION.\n       PROGRAM-ID. DEMO.\n       DATA DIVISION.\n       01 MSG PIC X(20) VALUE \"keep *> this \"\" ok\".\n       01 HEXV PIC X(4) VALUE X\"2A3E\".\n       01 Q PIC X(9) VALUE 'it''s *> x'.\n       PROCEDURE DIVISION.\n           COPY REPLACING ==OLD *> TEXT== BY ==NEW==.\n           DISPLAY MSG.\n           STOP RUN.\n"
        );
    }

    #[test]
    fn minify_abap_star_and_quote_comments_keep_literals() {
        // ABAP was an unknown language, so column-1 `*` lines
        // and `"` comments were kept whole. Markers in literals
        // and multi-line string templates are content; an
        // indented `*` is multiplication, `##pragmas` stay.
        let abap = "*&---------------------------------------------------------------------*\n*& Report ZDEMO\nREPORT zdemo. \" header\nDATA(lv_msg) = 'keep \" this'. \" tail\nDATA(lv_str) = `keep \" that`. \" tail\nDATA(lv_tpl) = |val \" { 'x \" y' } end|. \" tail\nDATA(lv_total) = lv_a\n  * lv_b. \" multiply\nDATA lv_x TYPE i. ##NEEDED\nDATA(lv_multi) = |first \" line\n\n  second { lv_x } line|. \" tail\nWRITE lv_msg. \"! doc comment\n";
        assert_eq!(
            minify_code(abap, "abap"),
            "REPORT zdemo.\nDATA(lv_msg) = 'keep \" this'.\nDATA(lv_str) = `keep \" that`.\nDATA(lv_tpl) = |val \" { 'x \" y' } end|.\nDATA(lv_total) = lv_a\n  * lv_b.\nDATA lv_x TYPE i. ##NEEDED\nDATA(lv_multi) = |first \" line\n\n  second { lv_x } line|.\nWRITE lv_msg.\n"
        );
    }

    #[test]
    fn minify_smalltalk_quote_comments_keep_strings() {
        // Smalltalk was an unknown language, so `"..."` comments
        // were kept whole. Markers in strings (multi-line bodies
        // verbatim), quoted symbols and $x char literals are
        // content; removing a comment must not glue tokens.
        let st = "\"header\ncomment\"\n| x |\nx := 'keep \" this'. \"tail\"\ny := 'it''s \" ok'.\nz := #'sym \" bol'. \"tail\"\nTranscript show: $\" ; show: $' ; cr. \"tail\"\na\"mid\"b.\nmsg := 'first \" line\n\nsecond line'. \"tail\"\n";
        assert_eq!(
            minify_code(st, "smalltalk"),
            "| x |\nx := 'keep \" this'.\ny := 'it''s \" ok'.\nz := #'sym \" bol'.\nTranscript show: $\" ; show: $' ; cr.\na b.\nmsg := 'first \" line\n\nsecond line'.\n"
        );
    }

    #[test]
    fn minify_forth_comments_keep_strings_and_char_literals() {
        // Forth was an unknown language, so `\` and `( ... )`
        // comments were kept whole. Markers in ." / S" / S\"
        // strings and after CHAR/' are content; glued `(foo)`
        // is a word name; removing a comment must not glue.
        let fth = "\\ header\n: SQUARE ( n -- n2 ) DUP * ; \\ square it\n: GREET .\" keep \\ ( this ) \" ;\n: PATH S\\\" a \\\" \\\\ b\" TYPE ; ( tail )\nCHAR ( EMIT [CHAR] \\ EMIT ' ( DROP\n: X ( multi\nline ) 1 ;\n(foo) BAR a\\b\n";
        assert_eq!(
            minify_code(fth, "forth"),
            ": SQUARE DUP * ;\n: GREET .\" keep \\ ( this ) \" ;\n: PATH S\\\" a \\\" \\\\ b\" TYPE ;\nCHAR ( EMIT [CHAR] \\ EMIT ' ( DROP\n: X\n1 ;\n(foo) BAR a\\b\n"
        );
    }

    #[test]
    fn minify_apl_lamp_comments_keep_strings() {
        // APL was an unknown language, so `⍝` comments were
        // kept whole. Markers in '...' vectors ('' escaped
        // quote) are content; glued `⍝` still starts a comment.
        let apl =
            "⍝ header\navg←{(+/⍵)÷≢⍵} ⍝ mean\ns←'keep ⍝ this' ⍝ tail\nt←'it''s ⍝ ok'\nx←1⍝glued\n";
        assert_eq!(
            minify_code(apl, "apl"),
            "avg←{(+/⍵)÷≢⍵}\ns←'keep ⍝ this'\nt←'it''s ⍝ ok'\nx←1\n"
        );
    }

    #[test]
    fn minify_j_nb_comments_keep_strings_and_noun_bodies() {
        // J was an unknown language, so `NB.` comments were
        // kept. Markers in strings are content, names like
        // `aNB`/`NBx` are not comments, and literal noun
        // bodies (`0 : 0`, `{{)n`) stay verbatim.
        let j = "NB. header\nx =: 1 NB. tail\ns =: 'keep NB. this' NB. tail\nt =: 'it''s NB. here'\naNB =: NBx + 2 NB. tail\nnote =: 0 : 0\nkeep NB. this\n\nand this\n)\ny =: 3 : 0\ny + 1 NB. tail\n)\nz =: {{)n\nkeep NB. too\n}}\nw =: 4 NB. tail\n";
        assert_eq!(
            minify_code(j, "j"),
            "x =: 1\ns =: 'keep NB. this'\nt =: 'it''s NB. here'\naNB =: NBx + 2\nnote =: 0 : 0\nkeep NB. this\n\nand this\n)\ny =: 3 : 0\ny + 1\n)\nz =: {{)n\nkeep NB. too\n}}\nw =: 4\n"
        );
    }

    #[test]
    fn minify_bqn_hash_comments_keep_strings_and_chars() {
        // BQN was an unknown language, so `#` comments were
        // kept. Markers in strings ("" is an escaped quote)
        // and 'x' character literals are content, and glued
        // comments strip too.
        let bqn = "# header\nAvg ← {(+´𝕩)÷≠𝕩} # mean\ns ← \"keep # this\" # tail\nt ← \"a \"\"#\"\" b\" # tail\nc ← '#' # hash char\nq ← ''' # quote char\ne ← \"\" # empty\nx ← 1#glued\n";
        assert_eq!(
            minify_code(bqn, "bqn"),
            "Avg ← {(+´𝕩)÷≠𝕩}\ns ← \"keep # this\"\nt ← \"a \"\"#\"\" b\"\nc ← '#'\nq ← '''\ne ← \"\"\nx ← 1\n"
        );
    }

    #[test]
    fn minify_q_slash_comments_keep_iterators_and_strings() {
        // q was an unknown language, so `/` comments were
        // kept. A `/` after a blank (or at line start) is a
        // comment; glued it is the over iterator (`+/x`,
        // `f/:x`) or a file-symbol path, and markers in
        // strings are content. A lone `/` ... lone `\`
        // pair is a block comment.
        let q = "/ header\nx:1 2 3 / trailing\ns:sum x / total\nt:\"keep / this\" / tail\nu:+/x\nv:{x+1}/:y\nf:`:data/trade\nw:\"a \\\" / b\" / tail\n/\nblock / words\n\\\ny:2 / done\n";
        assert_eq!(
            minify_code(q, "q"),
            "x:1 2 3\ns:sum x\nt:\"keep / this\"\nu:+/x\nv:{x+1}/:y\nf:`:data/trade\nw:\"a \\\" / b\"\ny:2\n"
        );
    }

    #[test]
    fn minify_awk_hash_comments_keep_strings_regexes_and_division() {
        // AWK was an unknown language, so `#` comments were
        // kept. Markers in strings and regex literals are
        // content; `/` after a value is division.
        let awk = "# header\nBEGIN { s = \"keep # this\" } # tail\n/x#y/ { print $0 } # match\n$1 ~ /a\\/b#c/ { n++ } # esc\n{ sub(/[#]/, \"\", $0); r = a / b / c } # div\n{ x /= 2; y = $0 ~ @/g#h/ } # gawk\n{ print \"a \\\" # b\" } # tail\n";
        assert_eq!(
            minify_code(awk, "awk"),
            "BEGIN { s = \"keep # this\" }\n/x#y/ { print $0 }\n$1 ~ /a\\/b#c/ { n++ }\n{ sub(/[#]/, \"\", $0); r = a / b / c }\n{ x /= 2; y = $0 ~ @/g#h/ }\n{ print \"a \\\" # b\" }\n"
        );
    }

    #[test]
    fn minify_icon_hash_comments_keep_strings_and_csets() {
        // Icon was an unknown language, so `#` comments were
        // kept. Markers in strings and cset literals (both
        // backslash-escaped) are content.
        let icon = "# header\nprocedure main() # entry\n  write(\"keep # this\") # greet\n  x := '#' ++ '\\'#' # csets\n  write(\"a \\\" # b\") # tail\nend # done\n";
        assert_eq!(
            minify_code(icon, "icon"),
            "procedure main()\n  write(\"keep # this\")\n  x := '#' ++ '\\'#'\n  write(\"a \\\" # b\")\nend\n"
        );
    }

    #[test]
    fn minify_snobol_star_comments_keep_strings_and_multiplication() {
        // SNOBOL was an unknown language, so column-1 `*`
        // and `;*` comments were kept. Markers in strings
        // are content; `*` elsewhere is multiplication and
        // a bare `;` still separates statements.
        let sno = "* header\n        OUTPUT = \"keep ;* this\" ;* greet\n        X = A * B ; Y = 2 ; * note\n        S = 'it ;* ok'\nEND\n";
        assert_eq!(
            minify_code(sno, "snobol"),
            "        OUTPUT = \"keep ;* this\"\n        X = A * B ; Y = 2\n        S = 'it ;* ok'\nEND\n"
        );
    }

    #[test]
    fn minify_mumps_semicolon_comments_keep_strings() {
        // MUMPS was an unknown language, so `;` comments
        // were kept. Markers in strings ("" escaped quote)
        // are content.
        let m = "; header\n SET X=\"keep ; this\" ; greet\n SET Y=A+B ; note\n WRITE \"a \"\" ; b\",! ; tail\n QUIT\n";
        assert_eq!(
            minify_code(m, "mumps"),
            " SET X=\"keep ; this\"\n SET Y=A+B\n WRITE \"a \"\" ; b\",!\n QUIT\n"
        );
    }

    #[test]
    fn minify_basic_rem_and_apostrophe_comments_keep_strings() {
        // BASIC/VB was an unknown language, so `REM` and `'`
        // comments were kept. Markers in strings ("" escaped
        // quote) are content, and REMARK / a `rem` variable
        // are code, not comments.
        let bas = "10 REM header\n20 PRINT \"keep REM ' this\" ' greet\n30 X = 1 : REM note\n40 REMARK = rem + 1 ' tail\n50 PRINT \"a \"\" ' b\"\n60 END\n";
        assert_eq!(
            minify_code(bas, "basic"),
            "10\n20 PRINT \"keep REM ' this\"\n30 X = 1 :\n40 REMARK = rem + 1\n50 PRINT \"a \"\" ' b\"\n60 END\n"
        );
    }

    #[test]
    fn minify_algol_comments_keep_strings() {
        // ALGOL was an unknown language, so comments were
        // kept. ALGOL 60 `comment ... ;` (multi-line) and
        // `end <text>;` strip, markers in `...' strings
        // and names like commentx are content; ALGOL 68
        // `co ... co`, `comment ... comment` and `# ... #`
        // strip, markers in "..." strings are content.
        let a60 = "begin comment header;\n integer x; comment set\n x;\n x := 1; print(`keep comment ; this'); comment tail;\n commentvar := commentx + 1\nend program;\n";
        assert_eq!(
            minify_code(a60, "algol"),
            "begin\n integer x;\n x := 1; print(`keep comment ; this');\n commentvar := commentx + 1\nend\n"
        );
        let a68 = "co header co INT x := 1; # set x # print(\"keep co # comment this\"); comment tail comment\nco multi\nline co x +:= 1\n";
        assert_eq!(
            minify_code(a68, "algol68"),
            "INT x := 1; print(\"keep co # comment this\");\nx +:= 1\n"
        );
    }

    #[test]
    fn minify_modula_oberon_nested_comments_keep_strings() {
        // Modula-2/Oberon was an unknown language, so
        // `(* ... *)` comments were kept. They nest (the
        // inner `*)` does not close the outer comment),
        // markers in '...'/"..." strings and `<* *>` pragmas
        // are content, and `{1,2}` set constructors and
        // `a * b` multiplication are code.
        let m2 = "MODULE M; (* header (* nested *) still comment *)\nVAR s := \"keep (* this *)\"; c := '(*'; set := {1,2};\n<* ASSERT x *> BEGIN x := a * b (* note *) + c (* multi\nline *) END M.\n";
        assert_eq!(
            minify_code(m2, "modula2"),
            "MODULE M;\nVAR s := \"keep (* this *)\"; c := '(*'; set := {1,2};\n<* ASSERT x *> BEGIN x := a * b + c\nEND M.\n"
        );
        assert_eq!(
            minify_code("MODULE O; (* c *) BEGIN END O.\n", "oberon"),
            "MODULE O; BEGIN END O.\n"
        );
    }

    #[test]
    fn minify_eiffel_dash_comments_keep_strings() {
        // Eiffel was an unknown language, so `--` comments
        // were kept. They strip, while `--` inside strings
        // (`%"`/`%%` are `%` escapes, not string ends),
        // character constants, verbatim string bodies and
        // `%`-continued strings is content, and `a - -1`
        // stays subtraction.
        let e = "-- header\nclass HELLO -- greeting\nfeature\n make do print (\"keep -- this %\"q%\"\") -- tail\n  c := '-'; d := '%N'; e := '%''; x := a - -1 -- tail\n  s := \"[\n   keep -- verbatim\n   ]\" -- tail\n  t := \"keep -- %\n   continued -- here\" -- tail\n end -- done\nend\n";
        assert_eq!(
            minify_code(e, "eiffel"),
            "class HELLO\nfeature\n make do print (\"keep -- this %\"q%\"\")\n  c := '-'; d := '%N'; e := '%''; x := a - -1\n  s := \"[\n   keep -- verbatim\n   ]\"\n  t := \"keep -- %\n   continued -- here\"\n end\nend\n"
        );
    }

    #[test]
    fn minify_simula_comment_and_bang_keep_strings() {
        // Simula was an unknown language, so comments were
        // kept. `comment ... ;` (multi-line), `! ... ;` and
        // `end <text>;` strip, while markers in strings,
        // `'!'` character constants and names like
        // commentx are content.
        let sim = "begin comment header;\n integer x; ! set\n x;\n x := 1; OutText(\"keep comment ! this;\"); c := '!'; commentvar := commentx + 1\nend program;\n";
        assert_eq!(
            minify_code(sim, "simula"),
            "begin\n integer x;\n x := 1; OutText(\"keep comment ! this;\"); c := '!'; commentvar := commentx + 1\nend\n"
        );
    }

    #[test]
    fn minify_factor_bang_comments_keep_strings() {
        // Factor was an unknown language, so `!` comments
        // were kept. Standalone `!` and a leading `#!`
        // shebang strip, while markers in strings,
        // multiline strings and `CHAR:` literals are
        // content and words like `set!` stay code.
        let f = "#!/usr/bin/env factor\n! header\nUSE: math ; ! imports\n: sq ( x -- y ) dup * ; ! square\n\"keep ! this \\\"q\\\"\" print CHAR: ! emit set! \n\"\"\"multi ! keep\nline ! keep\"\"\" print ! tail\n";
        assert_eq!(
            minify_code(f, "factor"),
            "USE: math ;\n: sq ( x -- y ) dup * ;\n\"keep ! this \\\"q\\\"\" print CHAR: ! emit set!\n\"\"\"multi ! keep\nline ! keep\"\"\" print\n"
        );
    }

    #[test]
    fn minify_newspeak_paren_comments_keep_strings() {
        let code = "(* header (* nested *) still *)\nclass Foo = (\n  x ::= 'keep (* this *) it''s'. (* tail *)\n  y ::= $* z ::= #'sym (* keep *)' w ::= a(*glued*)b.\n  s ::= 'multi\n\nline (* keep *)'. (* tail2 *)\n)\n";
        assert_eq!(
            minify_code(code, "newspeak"),
            "class Foo = (\n  x ::= 'keep (* this *) it''s'.\n  y ::= $* z ::= #'sym (* keep *)' w ::= a b.\n  s ::= 'multi\n\nline (* keep *)'.\n)\n"
        );
    }

    #[test]
    fn minify_agda_comments_keep_pragmas_strings_and_operators() {
        // Agda was an unknown language, so `--` and
        // `{- ... -}` comments were kept. They strip
        // (nested, multi-line), while `{-# ... #-}`
        // pragmas, markers in strings/char literals,
        // name primes (`x'`) and operators like `-->`
        // and `_--_` are content, and removing a block
        // comment must not glue tokens.
        let code = "{-# OPTIONS --guardedness #-}\n-- header\n----------------------------------------\nmodule Foo where -- trailing\nx' : Char\nx' = '-' -- dash char\ns = \"-- keep {- keep -} \\\"q\\\"\" -- tail\n{- block\n{- nested -} still -}\ny = a{-tight-}b\nz = {! hole !}\nw = a --> b\n_--_ : Nat\n";
        assert_eq!(
            minify_code(code, "agda"),
            "{-# OPTIONS --guardedness #-}\nmodule Foo where\nx' : Char\nx' = '-'\ns = \"-- keep {- keep -} \\\"q\\\"\"\ny = a b\nz = {! hole !}\nw = a --> b\n_--_ : Nat\n"
        );
    }

    #[test]
    fn minify_idris_comments_keep_directives_strings_and_operators() {
        // Idris was an unknown language, so `|||`, `--` and
        // `{- -}` comments were kept. They strip (nested,
        // multi-line), while `%` directives, markers in
        // strings/triple strings/char literals, name primes
        // (`x'`) and operators like `-->` are content, and
        // removing a block comment must not glue tokens.
        let code = "||| Adds one -- doc\n%default total\n-- header\n----------------------------------------\ninc : Nat -> Nat -- type\ninc x' = x' + 1 --comment\ns = \"-- keep {- keep -} \\\"q\\\"\" -- tail\nc : Char\nc = '-' -- dash char\n{- block\n{- nested -} still -}\ny = a{-tight-}b\nw = a --> b\nt = \"\"\"triple -- keep\n\nline {- keep -}\"\"\" -- tail\n";
        assert_eq!(
            minify_code(code, "idris"),
            "%default total\ninc : Nat -> Nat\ninc x' = x' + 1\ns = \"-- keep {- keep -} \\\"q\\\"\"\nc : Char\nc = '-'\ny = a b\nw = a --> b\nt = \"\"\"triple -- keep\n\nline {- keep -}\"\"\"\n"
        );
    }

    #[test]
    fn minify_purescript_comments_keep_strings() {
        // PureScript was an unknown language, so `--` and
        // `{- -}` comments were kept. They strip (doc forms
        // too), while markers in strings, triple-quoted
        // multi-line strings and char literals, name primes
        // and a glued `a--b` are content.
        let code = "--| Adds one\n-- header\n{- block\n{- nested -} still -}\ninc x' = x' + 1 --comment\ns = \"-- keep {- keep -} \\\"q\\\"\" -- tail\nc = '-'\ny = a{-tight-}b\nz = a--b\nt = \"\"\"triple -- keep\n\nline {- keep -}\"\"\" -- tail\n";
        assert_eq!(
            minify_code(code, "purescript"),
            "inc x' = x' + 1\ns = \"-- keep {- keep -} \\\"q\\\"\"\nc = '-'\ny = a b\nz = a--b\nt = \"\"\"triple -- keep\n\nline {- keep -}\"\"\"\n"
        );
    }

    #[test]
    fn minify_lean_comments_keep_strings() {
        // Lean was an unknown language, so `--` and
        // `/- -/` comments were kept. They strip (doc
        // forms too), while markers in strings, raw
        // strings, char literals and «quoted idents»,
        // and name primes, are content.
        let code = "/-! Module doc -/\n/-- Adds one -/\n-- header\n/- block\n/- nested -/ still -/\ndef inc (x' : Nat) : Nat := x' + 1 --comment\ndef s := \"-- keep /- keep -/ \\\"q\\\"\" -- tail\ndef c : Char := '-'\ndef y := a/-tight-/b\ndef «odd -- name» := 1\ndef t := r#\"raw -- keep \" still\"# -- tail\n";
        assert_eq!(
            minify_code(code, "lean"),
            "def inc (x' : Nat) : Nat := x' + 1\ndef s := \"-- keep /- keep -/ \\\"q\\\"\"\ndef c : Char := '-'\ndef y := a b\ndef «odd -- name» := 1\ndef t := r#\"raw -- keep \" still\"#\n"
        );
    }

    #[test]
    fn minify_coq_comments_keep_strings() {
        // Coq/Rocq was an unknown language, so nested
        // `(* ... *)` comments were kept. They strip,
        // while markers in strings (`""` escaped quote,
        // multi-line bodies) and name primes are content,
        // and removing a comment must not glue tokens.
        let code = "(* header\n(* nested *) still *)\nDefinition inc (x' : nat) := x' + 1. (* tail *)\nDefinition s := \"(* keep *) \"\"q\"\"\". (* tail *)\nDefinition y := a(*tight*)b.\nDefinition t := \"line one\n\n(* keep *)\". (* tail *)\n";
        assert_eq!(
            minify_code(code, "coq"),
            "Definition inc (x' : nat) := x' + 1.\nDefinition s := \"(* keep *) \"\"q\"\"\".\nDefinition y := a b.\nDefinition t := \"line one\n\n(* keep *)\".\n"
        );
    }

    #[test]
    fn minify_isabelle_comments_keep_cartouches() {
        // Isabelle was an unknown language, so nested
        // `(* ... *)` comments were kept. They strip,
        // while markers in strings, `\<open>...\<close>`
        // cartouches (nested, multi-line bodies verbatim)
        // and `{* ... *}` verbatim text are content, and
        // removing a comment must not glue tokens.
        let code = "(* header\n(* nested *) still *)\ntheory Demo imports Main begin (* tail *)\ndefinition s :: \"nat \\<Rightarrow> nat\" where \"s x = x + 1\" (* tail *)\ntext \\<open>Some (* keep *) \\<open>inner\\<close> text\n\nmore (* keep *)\\<close> (* tail *)\nML {* val s = \"(* keep *)\" *} (* tail *)\ndefinition y = a(*tight*)b\nend\n";
        assert_eq!(
            minify_code(code, "isabelle"),
            "theory Demo imports Main begin\ndefinition s :: \"nat \\<Rightarrow> nat\" where \"s x = x + 1\"\ntext \\<open>Some (* keep *) \\<open>inner\\<close> text\n\nmore (* keep *)\\<close>\nML {* val s = \"(* keep *)\" *}\ndefinition y = a b\nend\n"
        );
    }

    #[test]
    fn minify_sml_comments_keep_strings() {
        // Standard ML was an unknown language, so nested
        // `(* ... *)` comments were kept. They strip,
        // while markers in strings (escapes, `\ ... \`
        // gaps spanning lines), `#"..."` char literals
        // and name primes are content, and removing a
        // comment must not glue tokens.
        let code = "(* header\n(* nested *) still *)\nfun inc x' = x' + 1 (* tail *)\nval s = \"(* keep *) \\\"q\\\"\" (* tail *)\nval c = #\"*\"\nval g = \"one \\\n   \\ two (* keep *)\" (* tail *)\nval y = a(*tight*)b\n";
        assert_eq!(
            minify_code(code, "sml"),
            "fun inc x' = x' + 1\nval s = \"(* keep *) \\\"q\\\"\"\nval c = #\"*\"\nval g = \"one \\\n   \\ two (* keep *)\"\nval y = a b\n"
        );
    }

    #[test]
    fn minify_zig_comments_keep_multiline_strings() {
        // Zig fell through to the C-like path, which cut
        // `\\` multiline-string lines at their `//` (string
        // content lost). `//`/`///` comments strip, while
        // markers in strings, char literals, `@"..."`
        // identifiers and `\\` multiline lines are content,
        // and a lone `/` stays division.
        let code = "//! container doc\n// header\nconst std = @import(\"std\"); // tail\nconst s = \"keep // this \\\"q\\\"\";\nconst c = '/';\nconst @\"weird // name\" = 1; // tail\nconst multi =\n    \\\\keep // this line\n    \\\\\n    \\\\and // this\n    ;\nconst x = a / b; // div\n";
        assert_eq!(
            minify_code(code, "zig"),
            "const std = @import(\"std\");\nconst s = \"keep // this \\\"q\\\"\";\nconst c = '/';\nconst @\"weird // name\" = 1;\nconst multi =\n    \\\\keep // this line\n    \\\\\n    \\\\and // this\n    ;\nconst x = a / b;\n"
        );
    }

    #[test]
    fn minify_tcl_comments_only_where_command_expected() {
        // Tcl was an unknown language, so `#` comments were
        // kept. They strip only where a command is expected
        // (line start, after `;`, inside [...]); a `#`
        // argument, markers in brace/quoted words spanning
        // lines, ${name} and escaped \; stay, and a comment
        // ending in a backslash swallows the next line.
        let code = "# header \\\n  still comment\nset a 1 ;# tail\nset b \"# keep\" ; # tail\nset c foo # not a comment\nset d {# keep\n\n# also data}\nset e [expr {1 + 2} ;# inner\n]\nset f ${weird#name} \\; \\#x\nset g \"multi\n# keep\nline\"\n";
        assert_eq!(
            minify_code(code, "tcl"),
            "set a 1 ;\nset b \"# keep\" ;\nset c foo # not a comment\nset d {# keep\n\n# also data}\nset e [expr {1 + 2} ;\n]\nset f ${weird#name} \\; \\#x\nset g \"multi\n# keep\nline\"\n"
        );
    }

    #[test]
    fn minify_batch_rem_and_label_comments() {
        // Batch was an unknown language, so `REM`/`::`
        // comments were kept. They strip only at command
        // position; `echo` text, real `:label` goto targets,
        // quoted/escaped separators, redirections on `REM`
        // lines and caret-joined continuations stay, a
        // trailing comment drops with its separator, a
        // middle comment stays (removing it could change
        // `&&`/`||` logic), and `( REM )` keeps a bare REM.
        let code = "@echo off\nREM header\n:: label comment\n  @rem indented\nset X=1 & REM tail\necho REM keep :: keep\necho \"a & REM keep\" ^& :: keep\n:done\ngoto done\nREMARK stays\nif exist x ( REM in block )\n) else REM else comment\nfor %%i in (*.txt) do REM loop comment\necho a & REM middle & echo b\nREM first & echo c\necho hi 2>&1 & REM redir tail\nREM keep > out.txt\necho joined ^\nREM continuation text\nREM swallowed ^\necho not run\necho after\n";
        assert_eq!(
            minify_code(code, "batch"),
            "@echo off\nset X=1\necho REM keep :: keep\necho \"a & REM keep\" ^& :: keep\n:done\ngoto done\nREMARK stays\nif exist x ( REM in block )\n) else REM\nfor %%i in (*.txt) do REM\necho a & REM middle & echo b\necho c\necho hi 2>&1\nREM keep > out.txt\necho joined ^\nREM continuation text\necho after\n"
        );
    }

    #[test]
    fn minify_applescript_comments_keep_strings() {
        // AppleScript was an unknown language, so `--`, `#`
        // and `(* ... *)` comments were kept. They strip
        // (blocks nest), while markers in strings spanning
        // lines, |quoted identifiers| and «raw terms» stay,
        // a `\u{ac}` continuation line keeps its code, and
        // removing a block comment does not glue tokens.
        let code = "-- header\n# hash header\nset x to 1 -- tail\nset y to 2 # tail\nset s to \"-- keep (* keep *) # \\\"q\\\"\" -- tail\nset m to \"multi\n-- keep\nline\"\nset |my -- var| to \u{ab}class -- keep\u{bb}\n(* block\n (* nested *) still *) set z to a(*glued*)b\nset w to \u{ac}\n    3 -- tail\n";
        assert_eq!(
            minify_code(code, "applescript"),
            "set x to 1\nset y to 2\nset s to \"-- keep (* keep *) # \\\"q\\\"\"\nset m to \"multi\n-- keep\nline\"\nset |my -- var| to \u{ab}class -- keep\u{bb}\nset z to a b\nset w to \u{ac}\n    3\n"
        );
    }

    #[test]
    fn minify_nix_comments_keep_strings_and_paths() {
        // Nix was an unknown language, so `#` comments were
        // kept (only `/* ... */` stripped, via the C-like
        // default). Both strip now (blocks do not nest),
        // while markers in `"..."` and indented `''...''`
        // strings (multi-line, blank lines verbatim,
        // `''$`/`'''` escapes, `${ ... }` interpolation),
        // path/URI/lookup literals and identifier primes
        // (`x'`, `x''`) stay, and removing a block comment
        // does not glue tokens.
        let code = "# header\n{ pkgs ? import <nixpkgs> {} }: # tail\nlet\n  s = \"# keep /* keep */ ${pkgs.hello} # keep\"; # tail\n  t = ''\n    # keep /* keep */\n    ${pkgs.hello} ''$keep '''keep\n\n    line # keep\n  ''; # tail\n  p = ./foo/bar.nix; # tail\n  u = https://example.com/a#frag; # tail\n  x = 1; /* block\n     comment */ y = a/*glued*/b;\n  z = x' + x''; # tail\nin s\n";
        assert_eq!(
            minify_code(code, "nix"),
            "{ pkgs ? import <nixpkgs> {} }:\nlet\n  s = \"# keep /* keep */ ${pkgs.hello} # keep\";\n  t = ''\n    # keep /* keep */\n    ${pkgs.hello} ''$keep '''keep\n\n    line # keep\n  '';\n  p = ./foo/bar.nix;\n  u = https://example.com/a#frag;\n  x = 1;\ny = a b;\n  z = x' + x'';\nin s\n"
        );
    }

    #[test]
    fn minify_gdscript_hash_comments_keep_strings() {
        // GDScript was an unknown language, so `#`/`##`
        // comments were kept. They strip, while markers
        // in strings (escapes, raw, triple-quoted
        // multi-line bodies, StringName/NodePath),
        // `$Node`/`%Unique` paths and `@export`
        // annotations are content/code. In a raw string
        // the backslash is literal, so the quote after
        // it closes the string and `# tail` is a comment.
        let code = "## Player script\n# header\nextends Node # base\n@export var hp := 10 # health\nvar s = \"# keep \\\"q\\\" # keep\" # tail\nvar r = r\"raw # keep \\\" # tail\nvar n = &\"name # keep\"\nvar p = ^\"Path/#keep\"\nvar node = $Sprite # tail\nvar hud = %HUD # tail\nvar t = \"\"\"triple # keep\n\nline # keep\"\"\" # tail\nvar u = 'single # keep' # tail\nvar v = 1#glued\n";
        assert_eq!(
            minify_code(code, "gdscript"),
            "extends Node\n@export var hp := 10\nvar s = \"# keep \\\"q\\\" # keep\"\nvar r = r\"raw # keep \\\"\nvar n = &\"name # keep\"\nvar p = ^\"Path/#keep\"\nvar node = $Sprite\nvar hud = %HUD\nvar t = \"\"\"triple # keep\n\nline # keep\"\"\"\nvar u = 'single # keep'\nvar v = 1\n"
        );
    }

    #[test]
    fn minify_jinja_comments_keep_raw_and_strings() {
        // Jinja was an unknown language, so `{# ... #}`
        // comments were kept. They strip (multi-line and
        // whitespace-control forms too), while markers in
        // tag strings and `{% raw %}` bodies are literal
        // text, and removal inserts no space.
        let code = "{# header #}\n<h1>{{ title }}</h1> {# tail #}\n{#- multi\nline -#}\n{% set x = \"{# keep\" %} {{ '{# keep' }}\n{% raw %}{# keep #}{{ x }}{% endraw %}\na{# glued #}b\n{% verbatim %}{# keep #}{% endverbatim %}\n";
        assert_eq!(
            minify_code(code, "jinja"),
            "<h1>{{ title }}</h1>\n{% set x = \"{# keep\" %} {{ '{# keep' }}\n{% raw %}{# keep #}{{ x }}{% endraw %}\nab\n{% verbatim %}{# keep #}{% endverbatim %}\n"
        );
    }

    #[test]
    fn minify_handlebars_comments_keep_raw_and_strings() {
        // Handlebars was an unknown language, so
        // `{{!-- --}}` / `{{! }}` comments were kept.
        // They strip (multi-line long form may contain
        // `}}`; whitespace-control forms too), while
        // markers in tag strings, raw blocks and after
        // `\\{{` are literal text, HTML comments stay,
        // and removal inserts no space.
        let code = "{{!-- header }} still --}}\n<h1>{{title}}</h1> {{! tail }}\n{{~!-- multi\nline --~}}\n{{helper arg=\"{{! keep}}\"}}\n\\{{! literal}}\n{{{{raw}}}}{{!-- keep --}}{{{{/raw}}}}\n<!-- html -->\na{{! glued }}b\n";
        assert_eq!(
            minify_code(code, "handlebars"),
            "<h1>{{title}}</h1>\n{{helper arg=\"{{! keep}}\"}}\n\\{{! literal}}\n{{{{raw}}}}{{!-- keep --}}{{{{/raw}}}}\n<!-- html -->\nab\n"
        );
    }

    #[test]
    fn minify_blade_comments_keep_verbatim_and_strings() {
        // Blade was an unknown language, so `{{-- --}}`
        // comments were kept. They strip (multi-line
        // too), while markers in echo/directive strings,
        // @verbatim/@php bodies and escaped echoes are
        // literal text, HTML comments stay, and removal
        // inserts no space.
        let code = "{{-- header --}}\n<h1>{{ $title }}</h1> {{-- tail --}}\n{{-- multi\nline --}}\n<p>{{ '--}} keep' }} {!! \"{{-- keep\" !!}</p>\n@if($x === '{{--') yes @endif\n@verbatim\n{{-- keep --}}\n\n@endverbatim\n@php\n$s = '{{-- keep';\n@endphp\n@{{ name }} @@if(true)\n<!-- html -->\na{{-- glued --}}b\n";
        assert_eq!(
            minify_code(code, "blade"),
            "<h1>{{ $title }}</h1>\n<p>{{ '--}} keep' }} {!! \"{{-- keep\" !!}</p>\n@if($x === '{{--') yes @endif\n@verbatim\n{{-- keep --}}\n\n@endverbatim\n@php\n$s = '{{-- keep';\n@endphp\n@{{ name }} @@if(true)\n<!-- html -->\nab\n"
        );
    }

    #[test]
    fn minify_ejs_comments_keep_strings_and_literal() {
        // EJS was an unknown language, so `<%# %>`
        // comments were kept. They strip (multi-line and
        // slurp closers too), while markers in tag strings
        // and after a literal `<%%` are literal text, HTML
        // comments stay, and removal inserts no space.
        let code = "<%# header %>\n<h1><%= title %></h1> <%# tail -%>\n<%# multi\nline _%>\n<p><%= \"<%# keep\" %> <%- '<%# keep' %></p>\n<% const s = `<%# keep\n\n%> keep`; %>\n<%%# literal %>\n<!-- html -->\na<%# glued %>b\n";
        assert_eq!(
            minify_code(code, "ejs"),
            "<h1><%= title %></h1>\n<p><%= \"<%# keep\" %> <%- '<%# keep' %></p>\n<% const s = `<%# keep\n\n%> keep`; %>\n<%%# literal %>\n<!-- html -->\nab\n"
        );
    }

    #[test]
    fn minify_freemarker_comments_keep_strings_and_noparse() {
        // FreeMarker was an unknown language, so
        // `<#-- -->` comments were kept. They strip
        // (multi-line and `[#-- --]` too), while markers
        // in directive/interpolation strings (incl. raw)
        // and `<#noparse>` bodies are literal text, HTML
        // comments stay, and removal inserts no space.
        let code = "<#-- header -->\n<h1>${title}</h1> <#-- tail -->\n<#-- multi\nline -->\n[#-- square --]\n<p>${\"<#-- keep\"} ${r'<#-- keep'} <#if x == \"[#--\">yes</#if></p>\n<@card title=\"<#-- keep\" />\n<#noparse>\n<#-- keep -->\n\n</#noparse>\n<!-- html -->\na<#-- glued -->b\n";
        assert_eq!(
            minify_code(code, "freemarker"),
            "<h1>${title}</h1>\n<p>${\"<#-- keep\"} ${r'<#-- keep'} <#if x == \"[#--\">yes</#if></p>\n<@card title=\"<#-- keep\" />\n<#noparse>\n<#-- keep -->\n\n</#noparse>\n<!-- html -->\nab\n"
        );
    }

    #[test]
    fn minify_smarty_comments_keep_strings_and_literal() {
        // Smarty was an unknown language, so `{* *}`
        // comments were kept. They strip (multi-line
        // too), while markers in tag strings and
        // `{literal}` bodies are literal text, CSS
        // braces are not tags, HTML comments stay, and
        // removal inserts no space.
        let code = "{* header *}\n<h1>{$title}</h1> {* tail *}\n{* multi\nline *}\n<p>{assign var=x value=\"{* keep *}\"} {'{* keep *}'}</p>\n<style>a { color: red; }</style>\n{literal}\n{* keep *}\n\n{/literal}\n<!-- html -->\na{* glued *}b\n";
        assert_eq!(
            minify_code(code, "smarty"),
            "<h1>{$title}</h1>\n<p>{assign var=x value=\"{* keep *}\"} {'{* keep *}'}</p>\n<style>a { color: red; }</style>\n{literal}\n{* keep *}\n\n{/literal}\n<!-- html -->\nab\n"
        );
    }

    #[test]
    fn minify_jsp_comments_keep_strings_and_literal() {
        // JSP was an unknown language, so `<%-- --%>`
        // comments were kept. They strip (multi-line
        // too), while markers in scriptlet/EL strings,
        // Java comments and after a literal `<\%` are
        // literal text, HTML comments stay, and removal
        // inserts no space.
        let code = "<%-- header --%>\n<h1><%= title %></h1> <%-- tail --%>\n<%-- multi\nline --%>\n<p><%= \"<%-- keep\" %> <% String s = \"<%--\"; char c = '%'; %></p>\n<% /* don't */ int x = 1; // tail\n%>\n${\"<%-- keep\"} \\${literal}\n<\\%-- literal --%>\n<!-- html -->\na<%-- glued --%>b\n";
        assert_eq!(
            minify_code(code, "jsp"),
            "<h1><%= title %></h1>\n<p><%= \"<%-- keep\" %> <% String s = \"<%--\"; char c = '%'; %></p>\n<% /* don't */ int x = 1; // tail\n%>\n${\"<%-- keep\"} \\${literal}\n<\\%-- literal --%>\n<!-- html -->\nab\n"
        );
    }

    #[test]
    fn minify_erb_comments_keep_strings_and_literal() {
        // ERB was an unknown language, so `<%# %>`
        // comments were kept. They strip (multi-line and
        // `-%>` trim closers too), while markers in Ruby
        // tag strings, Ruby `#` comments and after a
        // literal `<%%`/`%%>` are literal text, HTML
        // comments stay, and removal inserts no space.
        let code = "<%# header %>\n<h1><%= title %></h1> <%# tail -%>\n<%# multi\nline %>\n<p><%= \"<%# keep\" %> <%- '<%# keep' %></p>\n<% x = 1 # don't <%# keep %>\n<%%# literal %%>\n<!-- html -->\na<%# glued %>b\n";
        assert_eq!(
            minify_code(code, "erb"),
            "<h1><%= title %></h1>\n<p><%= \"<%# keep\" %> <%- '<%# keep' %></p>\n<% x = 1 # don't <%# keep %>\n<%%# literal %%>\n<!-- html -->\nab\n"
        );
    }

    #[test]
    fn minify_twig_comments_keep_verbatim_and_strings() {
        // Twig was an unknown language, so `{# ... #}`
        // comments were kept. They strip (multi-line and
        // whitespace-control forms too), while markers in
        // tag strings (incl. `#{ ... }` interpolation and
        // hash literals) and `{% verbatim %}` bodies are
        // literal text, HTML comments stay, and removal
        // inserts no space.
        let code = "{# header #}\n<h1>{{ title }}</h1> {# tail #}\n{#- multi\nline -#}\n<p>{{ \"{# keep\" }} {{ '{# keep' }} {{ {'a': '{#'} }}</p>\n<p>{{ \"#{ '{# keep' }\" }}</p>\n{% verbatim %}{# keep #}{{ x }}{% endverbatim %}\n<!-- html -->\na{# glued #}b\n";
        assert_eq!(
            minify_code(code, "twig"),
            "<h1>{{ title }}</h1>\n<p>{{ \"{# keep\" }} {{ '{# keep' }} {{ {'a': '{#'} }}</p>\n<p>{{ \"#{ '{# keep' }\" }}</p>\n{% verbatim %}{# keep #}{{ x }}{% endverbatim %}\n<!-- html -->\nab\n"
        );
    }

    #[test]
    fn minify_nunjucks_comments_keep_raw_and_strings() {
        // Nunjucks was an unknown language, so `{# ... #}`
        // comments were kept. They strip (multi-line and
        // whitespace-control forms too), while markers in
        // tag strings and `{% raw %}` / `{% verbatim %}`
        // bodies are literal text, HTML comments stay,
        // and removal inserts no space.
        let code = "{# header #}\n<h1>{{ title }}</h1> {# tail #}\n{#- multi\nline -#}\n{% set x = \"{# keep\" %} {{ '{# keep' }}\n{% raw %}{# keep #}{{ x }}{% endraw %}\n{% verbatim %}{# keep #}{% endverbatim %}\n<!-- html -->\na{# glued #}b\n";
        for lang in ["nunjucks", "njk"] {
            assert_eq!(
                minify_code(code, lang),
                "<h1>{{ title }}</h1>\n{% set x = \"{# keep\" %} {{ '{# keep' }}\n{% raw %}{# keep #}{{ x }}{% endraw %}\n{% verbatim %}{# keep #}{% endverbatim %}\n<!-- html -->\nab\n"
            );
        }
    }

    #[test]
    fn minify_pebble_comments_keep_verbatim_and_strings() {
        // Pebble was an unknown language, so `{# ... #}`
        // comments were kept. They strip (multi-line and
        // whitespace-control forms too), while markers in
        // tag strings (incl. `#{ ... }` interpolation) and
        // `{% verbatim %}` / `{% raw %}` bodies are literal
        // text, HTML comments stay, and removal inserts
        // no space.
        let code = "{# header #}\n<h1>{{ title }}</h1> {# tail #}\n{#- multi\nline -#}\n<p>{{ \"{# keep\" }} {{ '{# keep' }}</p>\n<p>{{ \"#{ '{# keep' }\" }}</p>\n{% verbatim %}{# keep #}{{ x }}{% endverbatim %}\n{% raw %}{# keep #}{{ x }}{% endraw %}\n<!-- html -->\na{# glued #}b\n";
        for lang in ["pebble", "peb"] {
            assert_eq!(
                minify_code(code, lang),
                "<h1>{{ title }}</h1>\n<p>{{ \"{# keep\" }} {{ '{# keep' }}</p>\n<p>{{ \"#{ '{# keep' }\" }}</p>\n{% verbatim %}{# keep #}{{ x }}{% endverbatim %}\n{% raw %}{# keep #}{{ x }}{% endraw %}\n<!-- html -->\nab\n"
            );
        }
    }

    #[test]
    fn minify_roc_hash_comments_keep_strings() {
        // Roc was an unknown language, so `#`/`##`
        // comments were kept. They strip, while markers
        // in strings (escapes, interpolation) and
        // triple-quoted multi-line strings are content.
        let code = "## Adds one # doc\n# header\ninc = \\x -> x + 1 #comment\ns = \"# keep \\\"q\\\" $(Num.toStr x) # keep\" # tail\nt = \"\"\"triple # keep\n\nline # keep\"\"\" # tail\ny = 1#glued\n";
        assert_eq!(
            minify_code(code, "roc"),
            "inc = \\x -> x + 1\ns = \"# keep \\\"q\\\" $(Num.toStr x) # keep\"\nt = \"\"\"triple # keep\n\nline # keep\"\"\"\ny = 1\n"
        );
    }

    #[test]
    fn minify_oz_percent_comments_keep_strings() {
        // Oz was an unknown language, so `%` comments were
        // kept. They strip (as do `/* ... */` blocks),
        // while markers in strings, quoted atoms and `&x`
        // character literals are content and removing a
        // block comment must not glue tokens.
        let code = "% header\ndeclare X = 1 % set x\nY = \"100% /* keep */ \\\"q\\\"\" % tail\nZ = 'atom % keep' C = &% D = &\\n % tail2\n/* block\n comment */ W = a/*glued*/b\n";
        assert_eq!(
            minify_code(code, "oz"),
            "declare X = 1\nY = \"100% /* keep */ \\\"q\\\"\"\nZ = 'atom % keep' C = &% D = &\\n\nW = a b\n"
        );
    }

    #[test]
    fn minify_io_hash_comments_keep_strings() {
        // Io was an unknown language, so `#` comments were
        // kept. They strip (as do `//` and `/* ... */`),
        // while markers in strings and triple-quoted
        // strings (multi-line bodies verbatim) are content
        // and removing a block comment must not glue tokens.
        let code = "# header\nx := 1 # set x\ny := \"# keep // /* \\\"q\\\"\" // tail\n/* block\n comment */ z := a/*glued*/b\nw := \"\"\"triple # keep\n\nline // keep\"\"\" # tail\n";
        assert_eq!(
            minify_code(code, "io"),
            "x := 1\ny := \"# keep // /* \\\"q\\\"\"\nz := a b\nw := \"\"\"triple # keep\n\nline // keep\"\"\"\n"
        );
    }

    #[test]
    fn minify_self_quote_comments_keep_strings() {
        // Self was an unknown language, so `"..."` comments
        // were kept whole. Markers in strings (multi-line
        // bodies verbatim, backslash escapes, `''` empty
        // string) are content; removing a comment must not
        // glue tokens.
        let code = "\"header\ncomment\"\n(| x <- 'keep \" this'. \"tail\"\n   y = 'it\\'s \" ok'. z = ''. \"tail\"\n   w = 'first \" line\n\nsecond line'. |) \"tail\"\na\"mid\"b.\n";
        assert_eq!(
            minify_code(code, "self"),
            "(| x <- 'keep \" this'.\n   y = 'it\\'s \" ok'. z = ''.\n   w = 'first \" line\n\nsecond line'. |)\na b.\n"
        );
    }

    #[test]
    fn minify_rebol_semicolon_comments_keep_strings() {
        // Rebol/Red was an unknown language, so `;`
        // comments were kept. They strip, while markers
        // in strings, brace strings, character literals
        // and tags are content.
        let r = "REBOL [Title: \"Hi ; keep\"]\n; header\nprint \"keep ; this ^\"q^\"\" ; tail\nmsg: {brace ; {nested} keep\nline ; keep} print msg ; tail2\nc: #\";\" tag: <a href=\"x;y\"> print c ; tail3\n";
        assert_eq!(
            minify_code(r, "rebol"),
            "REBOL [Title: \"Hi ; keep\"]\nprint \"keep ; this ^\"q^\"\"\nmsg: {brace ; {nested} keep\nline ; keep} print msg\nc: #\";\" tag: <a href=\"x;y\"> print c\n"
        );
    }

    #[test]
    fn minify_turing_percent_comments_keep_strings() {
        // Turing was an unknown language, so `%` comments
        // were kept. They strip (as do `/* ... */` blocks),
        // while markers in strings and character literals
        // are content and `mod` stays the operator.
        let t = "% header\nvar x : int := 7 mod 3 % remainder\nput \"100% sure /* keep */ \\\"q\\\"\" % tail\nvar c : char := '%'\n/* block\n comment */ put x\nput x/*glued*/+1\n";
        assert_eq!(
            minify_code(t, "turing"),
            "var x : int := 7 mod 3\nput \"100% sure /* keep */ \\\"q\\\"\"\nvar c : char := '%'\nput x\nput x +1\n"
        );
    }

    #[test]
    fn minify_sas_statement_comments_keep_multiplication() {
        // SAS was an unknown language, so `* ... ;` statement
        // comments were kept whole. They strip only where a
        // statement can start (multiplication and continuation
        // lines keep their `*`), `%* ... ;` macro comments and
        // `/* ... */` blocks strip too, and markers inside
        // strings and DATALINES data are content.
        let sas = "* header ;\ndata x; set y; z = a * b; * note ;\nw = a\n  * b;\n%* macro note ;\ntitle \"keep * this ;\"; t = 'it''s * ok ;';\n/* block\n comment */ run;\ndata d; input a $; datalines;\n* not a comment ;\n;\nrun;\n";
        assert_eq!(
            minify_code(sas, "sas"),
            "data x; set y; z = a * b;\nw = a\n  * b;\ntitle \"keep * this ;\"; t = 'it''s * ok ;';\nrun;\ndata d; input a $; datalines;\n* not a comment ;\n;\nrun;\n"
        );
    }

    #[test]
    fn minify_stata_star_comments_keep_strings_and_continuations() {
        // Stata was an unknown language, so leading-`*` line
        // comments were kept whole. They strip (as do `//` and
        // nested `/* ... */` blocks), markers inside strings,
        // compound quotes and macro references are content, a
        // `///` continuation keeps its marker but drops its
        // comment text, and a leading `*` on the continued line
        // stays multiplication.
        let stata = "* load data\n  * indented note\nuse auto, clear // open it\ngen x = a * b /* scale /* nested */ done */ + 1\nlabel var x \"* not comment // keep\"\nlocal s `\"keep // this\"'\ndisplay `s'\nregress y x /// controls\n    * z\n/* multi\nline */ summarize\n";
        assert_eq!(
            minify_code(stata, "stata"),
            "use auto, clear\ngen x = a * b + 1\nlabel var x \"* not comment // keep\"\nlocal s `\"keep // this\"'\ndisplay `s'\nregress y x ///\n    * z\nsummarize\n"
        );
    }

    #[test]
    fn minify_markup_comments_keep_urls_and_raw_text() {
        // Markup comments were kept, an unquoted href=http://...
        // truncated at the `//`, and <pre> space runs/blank lines
        // were collapsed/dropped. `<!--` in an attribute value or
        // CDATA is data, an apostrophe in text starts no string,
        // and removing a comment must not glue `a` and `b` apart.
        let html = "<!-- nav -->\n<a href=http://example.com/x title=\"<!-- keep -->\">link</a> <!-- tail -->\n<p>don't <!-- gone --> stop</p>\n<p>a<!--x-->b</p>\n<!-- multi\nline -->\n<pre>\n  keep   spaces\n\n<!-- keep -->\n</pre>\n<script>\nlet u = \"http://x.test\"; // keep\n</script>\n";
        assert_eq!(
            minify_code(html, "html"),
            "<a href=http://example.com/x title=\"<!-- keep -->\">link</a>\n<p>don't stop</p>\n<p>ab</p>\n<pre>\n  keep   spaces\n\n<!-- keep -->\n</pre>\n<script>\nlet u = \"http://x.test\"; // keep\n</script>\n"
        );
        let xml =
            "<svg><![CDATA[  a <!-- keep -->  b  ]]></svg>\n<!-- gone -->\n<path d=\"M1  2\"/>\n";
        assert_eq!(
            minify_code(xml, "svg"),
            "<svg><![CDATA[  a <!-- keep -->  b  ]]></svg>\n<path d=\"M1  2\"/>\n"
        );
    }

    #[test]
    fn dedup_logs_collapses_normalized() {
        let mut text = String::new();
        for i in 0..20 {
            text.push_str(&format!(
                "2026-01-01T00:00:{:02}Z ERROR req {} failed\n",
                i, i
            ));
        }
        text.push_str("INFO started\n");
        let out = dedup_logs(&text);
        assert!(out.contains("[x20]"));
        assert!(out.contains("INFO started"));
        assert!(estimate_tokens(&out) < estimate_tokens(&text) / 3);
    }

    #[test]
    fn json_safe_identical_values_aggressive_prunes() {
        let text = "{\n \"a\": 1, \"b\": null, \"c\": \"\", \"d\": [1, 2, 3]\n}";
        let safe = compact_json(text, Mode::Safe).unwrap();
        assert_eq!(safe.trim(), "{\"a\":1,\"b\":null,\"c\":\"\",\"d\":[1,2,3]}");
        let agg = compact_json(text, Mode::Aggressive).unwrap();
        assert_eq!(agg.trim(), "{\"a\":1,\"d\":[1,2,3]}");
        assert!(compact_json("{bad", Mode::Safe).is_err());
    }

    #[test]
    fn json_escaping_golden() {
        // Control chars, quote and backslash round-trip as valid escapes.
        let out = compact_json(
            "{\"ctrl\":\"a\\u0001b\\u001fc\\u0008d\\u000ce\",\"q\":\"\\\"x\\\\\",\"nl\":\"a\\nb\\tc\\rd\"}",
            Mode::Safe,
        )
        .unwrap();
        assert_eq!(
            out.trim(),
            "{\"ctrl\":\"a\\u0001b\\u001fc\\u0008d\\u000ce\",\"q\":\"\\\"x\\\\\",\"nl\":\"a\\nb\\tc\\rd\"}"
        );
        // Surrogate pairs combine into the real character (😀), and a
        // lone surrogate degrades to U+FFFD rather than invalid output.
        let emoji = compact_json("{\"e\":\"\\ud83d\\ude00\"}", Mode::Safe).unwrap();
        assert_eq!(emoji.trim(), "{\"e\":\"\u{1f600}\"}");
        let lone = compact_json("{\"e\":\"\\ud83dx\"}", Mode::Safe).unwrap();
        assert_eq!(lone.trim(), "{\"e\":\"\u{fffd}x\"}");
        // Raw control characters inside a string are re-escaped on emit.
        let raw = compact_json("{\"c\":\"a\u{0002}b\"}", Mode::Safe).unwrap();
        assert_eq!(raw.trim(), "{\"c\":\"a\\u0002b\"}");
        // Bad escapes are errors, never silently accepted.
        assert!(compact_json("{\"c\":\"\\x\"}", Mode::Safe).is_err());
        assert!(compact_json("{\"c\":\"\\u00zz\"}", Mode::Safe).is_err());
    }

    #[test]
    fn json_aggressive_truncates_long_arrays() {
        let arr: Vec<String> = (0..50).map(|i| i.to_string()).collect();
        let text = format!("[{}]", arr.join(","));
        let agg = compact_json(&text, Mode::Aggressive).unwrap();
        assert!(agg.contains("_truncated"));
        assert!(agg.len() < text.len());
    }

    #[test]
    fn json_deep_nesting_errors_instead_of_stack_overflow() {
        // 100k nested arrays used to abort with a stack overflow.
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        let err = compact_json(&deep, Mode::Safe).unwrap_err();
        assert!(err.contains("nested deeper"), "got: {}", err);
        assert!(compact_json(&deep, Mode::Aggressive).is_err());
        // Reasonable nesting still parses and round-trips.
        let ok = format!("{}1{}", "[".repeat(100), "]".repeat(100));
        assert_eq!(compact_json(&ok, Mode::Safe).unwrap().trim(), ok);
    }

    #[test]
    fn diff_only_changed() {
        let old = (0..200)
            .map(|i| format!("line {}", i))
            .collect::<Vec<_>>()
            .join("\n");
        let new = old.replace("line 25\n", "line twenty-five\n");
        let d = diff_context(&old, &new, 1);
        assert!(d.contains("- line 25"));
        assert!(d.contains("+ line twenty-five"));
        assert!(d.contains("unchanged lines omitted"));
        assert!(estimate_tokens(&d) < estimate_tokens(&new) / 3);
        assert!(diff_context(&old, &old, 1).contains("No changes"));
    }

    #[test]
    fn cache_structure_orders_stable_first() {
        let text = "# Question\nWhy does login fail today?\n# Instructions\nAlways answer in Rust. Never use unwrap.\n";
        let out = cache_structure(text);
        assert!(out.find("Instructions").unwrap() < out.find("Question").unwrap());
        assert!(out.contains("CACHEABLE PREFIX"));
        assert!(out.contains("cache report"));
    }

    #[test]
    fn model_budgets_and_config() {
        assert!(Model::Haiku.planning_budget() > Model::Opus.planning_budget());
        assert_eq!(Model::parse("claude-sonnet-4"), Some(Model::Sonnet));
        let cfg = Config::from_file_text(
            "mode = \"aggressive\"\nmodel = \"opus\"\nmax_tokens = 2000\ncopy = true\n",
        );
        assert_eq!(cfg.mode, Mode::Aggressive);
        assert_eq!(cfg.model, Some(Model::Opus));
        assert_eq!(cfg.max_tokens, 2000);
        assert!(cfg.copy);
        assert_eq!(Config::from_file_text(&cfg.to_file_text()), cfg);
    }

    #[test]
    fn smart_summary_sections() {
        let text = "# Auth\nWe decided to use JWT in src/auth.rs.\nERROR: token expired in src/auth.rs\nTODO: next step rotate keys\nWhat about refresh?\n";
        let s = summarize_smart(text);
        assert!(s.contains("## Decisions"));
        assert!(s.contains("src/auth.rs"));
        assert!(s.contains("## Errors"));
        assert!(s.contains("## Next steps"));
    }

    #[test]
    fn transcript_estimate_splits_roles_and_usage() {
        let text = concat!(
            "{\"type\":\"summary\",\"summary\":\"old chat\"}\n",
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"please fix the login bug in src/auth.rs it fails every time\"}}\n",
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"The token check in src/auth.rs expired early.\"},{\"type\":\"tool_use\",\"name\":\"Read\",\"input\":{\"file_path\":\"src/auth.rs\"}}],\"usage\":{\"input_tokens\":1200,\"output_tokens\":300,\"cache_read_input_tokens\":800}}}\n",
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"content\":\"file contents here with plenty of words to count tokens from\"}]}}\n",
        );
        let report = estimate_transcript(text).unwrap();
        assert_eq!(report.turns.len(), 3);
        assert_eq!(report.skipped_lines, 1);
        assert_eq!(report.recorded_input_tokens, 2000);
        assert_eq!(report.recorded_output_tokens, 300);
        assert!(report.user_tokens > 0 && report.assistant_tokens > 0);
        assert_eq!(
            report.total_tokens,
            report.user_tokens + report.assistant_tokens + report.other_tokens
        );
        let formatted = format_transcript_report(&report);
        assert!(formatted.contains("3 turn(s)"));
        assert!(formatted.contains("Largest turns"));
        assert!(formatted.contains("Recorded usage"));
    }

    #[test]
    fn transcript_malformed_line_is_clear_error() {
        let err = estimate_transcript(
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\nnot json\n",
        )
        .unwrap_err();
        assert!(err.contains("line 2"), "{err}");
        assert!(estimate_transcript("{\"type\":\"summary\"}\n").is_err());
    }

    #[test]
    fn benchmark_shows_big_savings() {
        let rows: Vec<BenchRow> = benchmark_samples()
            .iter()
            .map(|(n, t)| benchmark_one(n, t))
            .collect();
        let total_orig: usize = rows.iter().map(|r| r.original).sum();
        let total_agg: usize = rows.iter().map(|r| r.aggressive).sum();
        assert!(
            pct_saved(total_orig, total_agg) > 40.0,
            "{}",
            format_benchmark(&rows)
        );
    }

    #[test]
    fn minify_js_template_holes_keep_nested_templates() {
        // A nested template inside a `${...}` hole closed the
        // outer template at its first backtick, so a `//` inside
        // the hole truncated the line. Holes are now scanned as
        // code (nested templates/strings/regexes/comments),
        // single-line and with the hole spanning lines; escaped
        // `\${`/`\`` stay literal and division still works.
        let js = "const a = `url ${dict[`x // y`]}  end`; // drop\nconst b = `url ${dict[\n    `x // y`]}  end`; // drop\nconst c = `a ${fn(\"b // c\", /}/, {k: `n  o`})} d`; // drop\nconst d = `esc \\${not} \\` tick`; // drop\nconst e = total / count; // drop\n";
        assert_eq!(
            minify_code(js, "javascript"),
            "const a = `url ${dict[`x // y`]}  end`;\nconst b = `url ${dict[\n    `x // y`]}  end`;\nconst c = `a ${fn(\"b // c\", /}/, {k: `n  o`})} d`;\nconst d = `esc \\${not} \\` tick`;\nconst e = total / count;\n"
        );
    }
    #[test]
    fn minify_razor_comments_keep_strings_and_literal() {
        // Razor was an unknown language, so `@* *@`
        // comments were kept. They strip (multi-line too),
        // as do C# comments inside code blocks, while
        // markers in C# strings (regular, verbatim,
        // interpolated, raw) within `@{ }` blocks, `@( )`
        // expressions, directive conditions and implicit
        // calls/indexers, and an escaped `@@`, are literal
        // text; `<text>` / `@:` markup strips again, HTML
        // comments stay, and removal inserts no space.
        let code = "@* header *@\n<h1>@Model.Title</h1> @* tail *@\n@* multi\nline *@\n<p>@@home a@* glued *@b <!-- html --> user@example.com</p>\n@{ var s = \"@* keep *@\"; // drop\n   var v = @\"@* keep \"\"q\"\" *@\"; var w = $\"x {Model[\"@*\"]} y\"; /* drop */ }\n<p>@( \"@* keep\" ) @Html.ActionLink(\"@* keep\") @Model[\"@* keep\"]</p>\n@if (Model.Name == \"@* keep\") { <p>@* strip *@</p> }\n@functions { string S() => \"@* keep\"; }\n@{ <text>@* strip *@ hi</text> @: @* strip *@ tail }\n";
        assert_eq!(
            minify_code(code, "razor"),
            "<h1>@Model.Title</h1>\n<p>@@home ab <!-- html --> user@example.com</p>\n@{ var s = \"@* keep *@\";\n   var v = @\"@* keep \"\"q\"\" *@\"; var w = $\"x {Model[\"@*\"]} y\";  }\n<p>@( \"@* keep\" ) @Html.ActionLink(\"@* keep\") @Model[\"@* keep\"]</p>\n@if (Model.Name == \"@* keep\") { <p></p> }\n@functions { string S() => \"@* keep\"; }\n@{ <text> hi</text> @:  tail }\n"
        );
    }
    #[test]
    fn minify_velocity_comments_keep_strings_and_literal() {
        // Velocity was an unknown language, so `##` and
        // `#* *#` comments were kept. They strip
        // (multi-line and `#** *#` too), while markers in
        // directive/reference strings, interpolation holes,
        // unparsed bodies and after `\#` are literal text;
        // a lone `#` is text, HTML comments stay, and
        // removal inserts no space.
        let code = "## header\n<h1>$title</h1> ## tail\n#* multi\nline *#\n<p>a#* glued *#b #fff <!-- html --> \\## literal</p>\n#set($x = \"## keep\") #set($y = '## keep') #{set}($z = \"#* keep *#\")\n<p>$foo.bar(\"## keep\") $foo[\"## keep\"] ${foo.bar(\"## keep\")}</p>\n#set($w = \"a ${foo.bar(\"## keep\")} b\") ## tail\n#[[ ## keep\n#* keep *# ]]#\n#@macro(\"## keep\") body #end\n";
        assert_eq!(
            minify_code(code, "velocity"),
            "<h1>$title</h1>\n<p>ab #fff <!-- html --> \\## literal</p>\n#set($x = \"## keep\") #set($y = '## keep') #{set}($z = \"#* keep *#\")\n<p>$foo.bar(\"## keep\") $foo[\"## keep\"] ${foo.bar(\"## keep\")}</p>\n#set($w = \"a ${foo.bar(\"## keep\")} b\")\n#[[ ## keep\n#* keep *# ]]#\n#@macro(\"## keep\") body #end\n"
        );
    }
}
