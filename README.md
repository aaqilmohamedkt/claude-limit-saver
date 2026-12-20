# Claude Limit Saver (`clsaver`)

[![crates.io](https://img.shields.io/crates/v/claude-limit-saver.svg)](https://crates.io/crates/claude-limit-saver)
[![crates.io downloads](https://img.shields.io/crates/d/claude-limit-saver.svg)](https://crates.io/crates/claude-limit-saver)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![GitHub stars](https://img.shields.io/github/stars/aaqilmohamedkt/claude-limit-saver.svg)](https://github.com/aaqilmohamedkt/claude-limit-saver/stargazers)

**Make your Claude usage limit last longer.** A fast, local Rust CLI that
compresses prompts and context, warns you before a huge paste burns your
window, turns long chats into compact briefs, and tracks your token budget.

No account. No API key. No network. No telemetry. Your text never leaves
your machine.

```bash
cargo install claude-limit-saver
```

## Demo

Real output on [`examples/verbose-prompt.txt`](examples/verbose-prompt.txt) — a
duplicated, verbose prompt with a code block:

```text
$ clsaver analyze examples/verbose-prompt.txt
Original:   ~143 tokens (543 chars)
Compressed: ~80 tokens (318 chars)
Savings:    ~63 tokens (44.1%)
Warning: High redundancy: compression alone saves ~44% of tokens.
```

**44% fewer tokens, same meaning** — and the fenced code block passes through
byte-for-byte, never rewritten.

If this saves your limit even once, a ⭐ helps other Claude users find it.

## Why

Claude limits are hit by *tokens*, and most tokens people send are waste:

- the same context pasted again and again
- verbose phrasing ("in order to", "due to the fact that", "I would like you to please note that…")
- whole chat histories re-sent to continue a conversation
- giant logs / files pasted in one go

`clsaver` removes that waste **without changing meaning** — and it never
rewrites fenced code blocks.

## Features

| Command | What it does |
|---|---|
| `clsaver compress` | Strip redundant whitespace/blank lines, deduplicate repeated lines, shorten verbose phrasing. Code blocks untouched. Reports tokens saved. |
| `clsaver estimate` | Estimate tokens before you send. |
| `clsaver analyze` | Savings report + warnings: huge paste, high redundancy, minified mega-lines. |
| `clsaver summarize` | Extract headings, decisions, TODOs, errors, questions and a code inventory into a compact brief — paste the brief into a fresh chat instead of the whole history. |
| `clsaver chunk` | Split a huge paste into safe, numbered chunks (`--max-tokens N`). |
| `clsaver budget` | Track a token budget for your usage window; warns at 70% / 90% before you hit the wall mid-task. |

## Install

```bash
cargo install claude-limit-saver
```

Requires [Rust](https://rustup.rs) (stable). Or build from source:

```bash
git clone https://github.com/aaqilmohamedkt/claude-limit-saver.git
cd claude-limit-saver
cargo build --release
# binary: target/release/clsaver
```

Or run without installing:

```bash
cargo run --release -- compress examples/verbose-prompt.txt
```

## Usage

```bash
# Compress a prompt file (savings printed to stderr, text to stdout)
clsaver compress prompt.txt

# Pipe from clipboard / other tools
cat chat-export.txt | clsaver summarize > brief.md

# Check a big log before pasting it
clsaver analyze big-log.txt

# Split a huge file into 4000-token chunks
clsaver chunk huge-file.txt --max-tokens 4000

# Budget tracking for a usage window
clsaver budget reset --limit 100000
clsaver budget record 8500
clsaver budget show
```

## How compression works

Prose only — fenced code blocks pass through byte-for-byte:

1. Normalize line endings, collapse redundant spaces and blank lines.
2. Replace verbose phrases with meaning-preserving shorter forms.
3. Remove exact duplicate lines (case/space-insensitive), keeping the first.
4. Report estimated tokens before/after so you see the saving.

Token counts are estimates (~4 chars/token cross-checked with words);
Claude's exact tokenizer is not public. Use them for planning, not billing.

## Limit-saving habits this tool supports

- **Compress before sending** long prompts/context.
- **Fresh chat + brief** beats one endless chat that re-sends history.
- **Chunk** huge pastes; send only the relevant part.
- **Budget early**: check at 70%, don't discover the limit mid-task.
- Paste **errors and relevant code**, not entire logs/repos.

## Development

```bash
cargo test          # unit + integration tests
cargo clippy        # lints
cargo fmt           # formatting
```

Zero external dependencies — pure `std`. Builds fast, audits easily.

## License

MIT © Aaqil Mohamed. See [LICENSE](LICENSE).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Ideas welcome: more safe phrase
replacements, smarter brief extraction, shell completions, a clipboard mode.
