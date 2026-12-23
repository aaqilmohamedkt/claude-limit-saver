//! Claude Limit Saver core library.
//!
//! Everything here is local and deterministic: no network, no API keys,
//! no telemetry. The goal is simple — send Claude fewer, cleaner tokens
//! for the same meaning, so usage limits last longer.
//!
//! Safety rule: fenced code blocks (``` ... ```) are never rewritten.
//! Compression only touches prose around the code.

use std::collections::HashSet;

pub mod power;
pub use power::*;

/// Rough token estimate.
///
/// Claude's real tokenizer is not public, so this uses the widely used
/// heuristic of ~4 characters per token for English prose, cross-checked
/// against a word-based estimate (~1.33 tokens per word) and taking the
/// larger value. Code and non-English text usually tokenize denser, so
/// treat this as a planning estimate, not a bill.
pub fn estimate_tokens(text: &str) -> usize {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let chars = text.chars().count();
    let words = text.split_whitespace().count();
    let by_chars = (chars as f64 / 4.0).ceil() as usize;
    let by_words = (words as f64 * 1.33).ceil() as usize;
    by_chars.max(by_words).max(1)
}

/// Verbose phrases and their safe shorter equivalents.
/// Only replacements that preserve meaning are included.
const PHRASE_REPLACEMENTS: &[(&str, &str)] = &[
    ("In order to", "To"),
    ("in order to", "to"),
    ("Due to the fact that", "Because"),
    ("due to the fact that", "because"),
    ("At this point in time", "Now"),
    ("at this point in time", "now"),
    ("In the event that", "If"),
    ("in the event that", "if"),
    ("A large number of", "Many"),
    ("a large number of", "many"),
    ("is able to", "can"),
    ("are able to", "can"),
    ("was able to", "could"),
    ("were able to", "could"),
    ("Please note that", "Note:"),
    ("please note that", "note:"),
    ("It is important to note that", "Note:"),
    ("it is important to note that", "note:"),
    ("I would like you to", "Please"),
    ("i would like you to", "please"),
    ("Could you please", "Please"),
    ("could you please", "please"),
    ("Can you please", "Please"),
    ("can you please", "please"),
    ("in spite of the fact that", "although"),
    ("with regard to", "about"),
    ("with regards to", "about"),
    ("in terms of", "for"),
    ("a lot of", "many"),
    ("lots of", "many"),
    ("utilize", "use"),
    ("Utilize", "Use"),
    ("sufficient", "enough"),
    ("prior to", "before"),
    ("subsequent to", "after"),
    ("in addition to", "besides"),
    ("as a result of", "from"),
    ("for the purpose of", "for"),
    ("in the process of", "while"),
    ("make a decision", "decide"),
    ("take into consideration", "consider"),
    ("in my opinion", ""),
    ("I think that", ""),
    ("i think that", ""),
    ("just really", ""),
    ("very very", "very"),
];

fn shorten_phrases(line: &str) -> String {
    let mut out = line.to_string();
    for (from, to) in PHRASE_REPLACEMENTS {
        if out.contains(from) {
            out = out.replace(from, to);
        }
    }
    out
}

/// Collapse runs of spaces/tabs to a single space (prose only).
/// Leading list markers and heading markers are preserved.
fn collapse_whitespace(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut last_was_space = false;
    for ch in line.chars() {
        if ch == ' ' || ch == '\t' {
            if !last_was_space {
                out.push(' ');
            }
            last_was_space = true;
        } else {
            out.push(ch);
            last_was_space = false;
        }
    }
    out.trim().to_string()
}

/// Compress a prompt / context blob.
///
/// What it does, in prose sections only:
/// - normalizes line endings
/// - collapses redundant whitespace and blank lines, and removes blank
///   lines between list items (paragraph separation elsewhere is kept)
/// - shortens verbose phrasing (meaning-preserving replacements)
/// - removes exact duplicate lines (case/space-insensitive), keeping the first
///
/// Fenced code blocks are passed through byte-for-byte.
pub fn compress(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut seen: HashSet<String> = HashSet::new();
    let mut out_lines: Vec<String> = Vec::new();
    let mut in_code = false;
    let mut last_blank = true; // also trims leading blank lines

    for raw_line in normalized.lines() {
        let trimmed = raw_line.trim();

        if trimmed.starts_with("```") {
            in_code = !in_code;
            out_lines.push(raw_line.trim_end().to_string());
            last_blank = false;
            continue;
        }

        if in_code {
            out_lines.push(raw_line.to_string());
            last_blank = false;
            continue;
        }

        if trimmed.is_empty() {
            if !last_blank {
                out_lines.push(String::new());
                last_blank = true;
            }
            continue;
        }

        let shortened = shorten_phrases(trimmed);
        let cleaned = collapse_whitespace(&shortened);
        if cleaned.is_empty() {
            continue;
        }

        // Deduplicate repeated lines/blocks. Short structural lines
        // (headings, list markers) are kept even if repeated.
        let key = cleaned.to_lowercase();
        let is_structural = cleaned.starts_with('#') || cleaned.len() <= 3;
        if !is_structural && !seen.insert(key) {
            continue;
        }

        out_lines.push(cleaned);
        last_blank = false;
    }

    // Remove blank lines between two list items; keep the blank that
    // separates a list from surrounding prose. Fenced code is untouched.
    let is_list_item = |line: &str| {
        let t = line.trim_start();
        if ["- ", "* ", "+ "].iter().any(|m| t.starts_with(m)) {
            return true;
        }
        let digits: usize = t.chars().take_while(|c| c.is_ascii_digit()).count();
        digits > 0 && (t[digits..].starts_with(". ") || t[digits..].starts_with(") "))
    };
    let mut tightened: Vec<String> = Vec::with_capacity(out_lines.len());
    let mut in_code = false;
    for (i, line) in out_lines.iter().enumerate() {
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
        }
        if line.is_empty() && !in_code {
            let prev_is_item = tightened.last().is_some_and(|l| is_list_item(l));
            let next_is_item = out_lines[i + 1..]
                .iter()
                .find(|l| !l.is_empty())
                .is_some_and(|l| is_list_item(l));
            if prev_is_item && next_is_item {
                continue;
            }
        }
        tightened.push(line.clone());
    }
    let mut out_lines = tightened;

    // Drop trailing blank lines, end with a single newline.
    while out_lines.last().map(|l| l.is_empty()).unwrap_or(false) {
        out_lines.pop();
    }
    if out_lines.is_empty() {
        return String::new();
    }
    let mut result = out_lines.join("\n");
    result.push('\n');
    result
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompressionReport {
    pub original_chars: usize,
    pub compressed_chars: usize,
    pub original_tokens: usize,
    pub compressed_tokens: usize,
    pub saved_tokens: usize,
    pub saved_percent: f64,
    pub warnings: Vec<String>,
}

/// Analyze text: compression savings plus practical warnings
/// (huge paste, heavy duplication, very long lines).
pub fn analyze(text: &str) -> CompressionReport {
    let compressed = compress(text);
    let original_tokens = estimate_tokens(text);
    let compressed_tokens = estimate_tokens(&compressed);
    let saved_tokens = original_tokens.saturating_sub(compressed_tokens);
    let saved_percent = if original_tokens == 0 {
        0.0
    } else {
        saved_tokens as f64 * 100.0 / original_tokens as f64
    };

    let mut warnings = Vec::new();
    if original_tokens > 20_000 {
        warnings.push(format!(
            "Huge paste: ~{} tokens. Consider `clsaver chunk` or `clsaver summarize` before sending.",
            original_tokens
        ));
    } else if original_tokens > 8_000 {
        warnings.push(format!(
            "Large paste: ~{} tokens. Compression and trimming repeated context will help.",
            original_tokens
        ));
    }
    if saved_percent >= 15.0 {
        warnings.push(format!(
            "High redundancy: compression alone saves ~{:.0}% of tokens.",
            saved_percent
        ));
    }
    let long_lines = text.lines().filter(|l| l.chars().count() > 2_000).count();
    if long_lines > 0 {
        warnings.push(format!(
            "{} line(s) over 2000 characters (minified code / logs?). Paste only the relevant part.",
            long_lines
        ));
    }

    CompressionReport {
        original_chars: text.chars().count(),
        compressed_chars: compressed.chars().count(),
        original_tokens,
        compressed_tokens,
        saved_tokens,
        saved_percent,
        warnings,
    }
}

const KEY_MARKERS: &[&str] = &[
    "decided",
    "decision",
    "todo",
    "to-do",
    "fix",
    "bug",
    "error",
    "must",
    "should",
    "important",
    "note:",
    "goal",
    "requirement",
    "constraint",
    "deadline",
    "agreed",
    "conclusion",
    "next step",
];

/// Prepare a compact "continue this chat" brief from a long transcript.
///
/// Extracts headings, decision/TODO/error lines, questions, and an
/// inventory of code blocks — the parts a fresh chat actually needs —
/// instead of re-pasting the whole history and burning limit.
pub fn summarize_prep(text: &str) -> String {
    let mut headings: Vec<String> = Vec::new();
    let mut key_lines: Vec<String> = Vec::new();
    let mut questions: Vec<String> = Vec::new();
    let mut code_blocks: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut in_code = false;
    let mut code_lang = String::new();
    let mut code_lines = 0usize;

    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("```") {
            if in_code {
                code_blocks.push(format!(
                    "code block ({}) — {} lines",
                    if code_lang.is_empty() {
                        "plain"
                    } else {
                        &code_lang
                    },
                    code_lines
                ));
                code_lines = 0;
                code_lang.clear();
            } else {
                code_lang = line.trim_start_matches('`').trim().to_string();
            }
            in_code = !in_code;
            continue;
        }
        if in_code {
            code_lines += 1;
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let key = line.to_lowercase();
        if !seen.insert(key.clone()) {
            continue;
        }
        if line.starts_with('#') {
            headings.push(line.trim_start_matches('#').trim().to_string());
        } else if line.ends_with('?') && line.len() > 12 {
            questions.push(line.to_string());
        } else if KEY_MARKERS.iter().any(|m| key.contains(m)) {
            key_lines.push(line.to_string());
        }
    }
    if in_code {
        code_blocks.push(format!(
            "code block ({}) — {} lines (unclosed fence)",
            if code_lang.is_empty() {
                "plain"
            } else {
                &code_lang
            },
            code_lines
        ));
    }

    let mut out = String::new();
    out.push_str("# Chat brief (paste this into a fresh chat instead of the full history)\n\n");
    out.push_str(&format!(
        "Source: ~{} tokens. This brief: built locally by clsaver.\n\n",
        estimate_tokens(text)
    ));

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

    section(&mut out, "Topics / headings", &headings, 30);
    section(
        &mut out,
        "Key points, decisions, TODOs, errors",
        &key_lines,
        60,
    );
    section(&mut out, "Open questions", &questions, 20);
    section(
        &mut out,
        "Code shared (re-paste only what is still needed)",
        &code_blocks,
        30,
    );

    if headings.is_empty() && key_lines.is_empty() && questions.is_empty() && code_blocks.is_empty()
    {
        out.push_str("No headings, decisions, questions, or code blocks found. Try `clsaver compress` instead.\n");
    }
    out
}

/// Split text into chunks of at most `max_tokens` estimated tokens,
/// preferring paragraph/line boundaries. Oversized single lines are
/// split at word boundaries (a single oversized word is hard-split),
/// so no chunk exceeds the budget. The requested budget is honoured
/// as given — there is no silent minimum chunk size.
pub fn chunk_text(text: &str, max_tokens: usize) -> Vec<String> {
    let max_tokens = max_tokens.max(1);
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();

    let push_current = |chunks: &mut Vec<String>, current: &mut String| {
        if !current.trim().is_empty() {
            chunks.push(current.trim_end().to_string());
        }
        current.clear();
    };

    for line in text.lines() {
        // Split very long lines at word boundaries so each piece fits
        // the budget under the same estimator used to report it.
        let mut pieces: Vec<String> = Vec::new();
        if estimate_tokens(line) > max_tokens {
            let mut piece = String::new();
            for word in line.split_whitespace() {
                // A 1-token budget is below the estimator's minimum
                // for any word, so keep words whole there instead of
                // shredding them into pieces that still estimate >1.
                if estimate_tokens(word) > max_tokens && max_tokens >= 2 {
                    if !piece.is_empty() {
                        pieces.push(std::mem::take(&mut piece));
                    }
                    let max_chars = (max_tokens * 4).max(1);
                    let mut rest = word;
                    while rest.chars().count() > max_chars {
                        let cut = rest
                            .char_indices()
                            .nth(max_chars)
                            .map(|(i, _)| i)
                            .unwrap_or(rest.len());
                        pieces.push(rest[..cut].to_string());
                        rest = &rest[cut..];
                    }
                    if !rest.is_empty() {
                        piece = rest.to_string();
                    }
                    continue;
                }
                let candidate = if piece.is_empty() {
                    word.to_string()
                } else {
                    format!("{} {}", piece, word)
                };
                if estimate_tokens(&candidate) > max_tokens && !piece.is_empty() {
                    pieces.push(std::mem::take(&mut piece));
                    piece = word.to_string();
                } else {
                    piece = candidate;
                }
            }
            if !piece.is_empty() {
                pieces.push(piece);
            }
        } else {
            pieces.push(line.to_string());
        }

        for piece in pieces {
            let candidate = if current.is_empty() {
                piece.clone()
            } else {
                format!("{}\n{}", current, piece)
            };
            if estimate_tokens(&candidate) > max_tokens && !current.is_empty() {
                push_current(&mut chunks, &mut current);
                current = piece;
            } else {
                current = candidate;
            }
        }
    }
    push_current(&mut chunks, &mut current);
    chunks
}

/// A simple usage budget tracker: set a token budget for a window
/// (e.g. a 5-hour Claude window), record usage, get warned early
/// instead of discovering the limit mid-task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budget {
    pub limit_tokens: usize,
    pub used_tokens: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetLevel {
    Ok,
    Warning, // >= 70%
    Danger,  // >= 90%
    Exceeded,
}

impl Budget {
    pub fn new(limit_tokens: usize) -> Self {
        Budget {
            limit_tokens,
            used_tokens: 0,
        }
    }

    pub fn record(&mut self, tokens: usize) {
        self.used_tokens = self.used_tokens.saturating_add(tokens);
    }

    pub fn remaining(&self) -> usize {
        self.limit_tokens.saturating_sub(self.used_tokens)
    }

    pub fn percent_used(&self) -> f64 {
        if self.limit_tokens == 0 {
            return 100.0;
        }
        self.used_tokens as f64 * 100.0 / self.limit_tokens as f64
    }

    pub fn level(&self) -> BudgetLevel {
        let pct = self.percent_used();
        if pct >= 100.0 {
            BudgetLevel::Exceeded
        } else if pct >= 90.0 {
            BudgetLevel::Danger
        } else if pct >= 70.0 {
            BudgetLevel::Warning
        } else {
            BudgetLevel::Ok
        }
    }

    /// Serialize as simple key=value text (no external crates needed).
    pub fn to_file_text(&self) -> String {
        format!(
            "limit_tokens={}\nused_tokens={}\n",
            self.limit_tokens, self.used_tokens
        )
    }

    pub fn from_file_text(text: &str) -> Option<Budget> {
        let mut limit = None;
        let mut used = None;
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                match k.trim() {
                    "limit_tokens" => limit = v.trim().parse::<usize>().ok(),
                    "used_tokens" => used = v.trim().parse::<usize>().ok(),
                    _ => {}
                }
            }
        }
        // Both keys are required: `to_file_text` always writes both,
        // so a missing `used_tokens` means a truncated/corrupt file,
        // not zero usage.
        Some(Budget {
            limit_tokens: limit?,
            used_tokens: used?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_empty_is_zero() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("   \n  "), 0);
    }

    #[test]
    fn estimate_grows_with_text() {
        let small = estimate_tokens("hello world");
        let big = estimate_tokens(&"hello world ".repeat(100));
        assert!(big > small * 10);
    }

    #[test]
    fn compress_collapses_whitespace_and_blanks() {
        let out = compress("hello    world\n\n\n\nnext   line\n");
        assert_eq!(out, "hello world\n\nnext line\n");
    }

    #[test]
    fn compress_removes_blank_lines_between_list_items() {
        let out = compress("- first item\n\n\n- second item\n\n\n\n- third item\n");
        assert_eq!(out, "- first item\n- second item\n- third item\n");
    }

    #[test]
    fn compress_removes_blank_lines_between_numbered_items() {
        let out = compress("1. first step here\n\n2. second step here\n\n3) third step here\n");
        assert_eq!(
            out,
            "1. first step here\n2. second step here\n3) third step here\n"
        );
    }

    #[test]
    fn compress_keeps_paragraph_and_list_separation() {
        // Non-list paragraphs keep their blank line.
        let out = compress("first paragraph here\n\n\nsecond paragraph here\n");
        assert_eq!(out, "first paragraph here\n\nsecond paragraph here\n");
        // Blank lines separating a list from surrounding prose are kept.
        let out = compress("intro text here\n\n- only item here\n\noutro text here\n");
        assert_eq!(
            out,
            "intro text here\n\n- only item here\n\noutro text here\n"
        );
        // Blank lines inside fenced code are untouched.
        let out = compress("```md\n- first item\n\n- second item\n```\n");
        assert!(out.contains("- first item\n\n- second item"));
    }

    #[test]
    fn compress_deduplicates_lines() {
        let out = compress("same line here\nsame line here\nSame   Line Here\nother\n");
        assert_eq!(out.matches("same line here").count(), 1);
        assert!(out.contains("other"));
    }

    #[test]
    fn compress_shortens_verbose_phrases() {
        let out = compress("In order to fix this, please note that it is able to work.\n");
        assert!(out.contains("To fix this"));
        assert!(out.contains("can work"));
        assert!(!out.to_lowercase().contains("in order to"));
    }

    #[test]
    fn compress_preserves_code_blocks() {
        let input = "explain   this\n```rust\nlet  x   =  1;\nlet  x   =  1;\n```\n";
        let out = compress(input);
        assert!(out.contains("let  x   =  1;\nlet  x   =  1;"));
        assert!(out.contains("explain this"));
    }

    #[test]
    fn analyze_reports_savings_and_warnings() {
        let text = "repeat this line please\n".repeat(50);
        let report = analyze(&text);
        assert!(report.saved_tokens > 0);
        assert!(report.saved_percent > 50.0);
    }

    #[test]
    fn summarize_extracts_decisions_and_code() {
        let text = "# Plan\nWe decided to use Rust.\nTODO: write tests.\nWhat about Windows support?\n```rust\nfn main() {}\n```\n";
        let brief = summarize_prep(text);
        assert!(brief.contains("Plan"));
        assert!(brief.contains("decided to use Rust"));
        assert!(brief.contains("TODO"));
        assert!(brief.contains("Windows support?"));
        assert!(brief.contains("code block (rust)"));
    }

    #[test]
    fn chunk_respects_budget() {
        let text = "word ".repeat(2000);
        let chunks = chunk_text(&text, 200);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(estimate_tokens(chunk) <= 200, "chunk too big");
        }
    }

    #[test]
    fn chunk_honours_small_budget() {
        // Regression: budgets under 50 used to be silently raised to
        // 50, so `--max-tokens 10` reported "at most ~10" while
        // emitting one much larger chunk.
        let text = "hello world this is a long sentence with many words here";
        let chunks = chunk_text(text, 10);
        assert!(chunks.len() > 1, "chunks: {chunks:?}");
        for chunk in &chunks {
            assert!(estimate_tokens(chunk) <= 10, "chunk too big: {chunk}");
        }
        let joined = chunks.join(" ");
        for word in text.split_whitespace() {
            assert!(joined.contains(word), "lost word {word}");
        }
    }

    #[test]
    fn budget_levels_and_roundtrip() {
        let mut budget = Budget::new(1000);
        assert_eq!(budget.level(), BudgetLevel::Ok);
        budget.record(750);
        assert_eq!(budget.level(), BudgetLevel::Warning);
        assert_eq!(budget.remaining(), 250);
        budget.record(200);
        assert_eq!(budget.level(), BudgetLevel::Danger);
        budget.record(100);
        assert_eq!(budget.level(), BudgetLevel::Exceeded);

        let restored = Budget::from_file_text(&budget.to_file_text()).unwrap();
        assert_eq!(restored, budget);
    }
}
