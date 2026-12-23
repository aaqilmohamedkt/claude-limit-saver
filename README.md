# Claude Limit Saver (`clsaver`)

[![crates.io](https://img.shields.io/crates/v/claude-limit-saver.svg)](https://crates.io/crates/claude-limit-saver)
[![crates.io downloads](https://img.shields.io/crates/d/claude-limit-saver.svg)](https://crates.io/crates/claude-limit-saver)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![GitHub stars](https://img.shields.io/github/stars/aaqilmohamedkt/claude-limit-saver.svg)](https://github.com/aaqilmohamedkt/claude-limit-saver/stargazers)
[![Listed in ToolIndex](https://toolindex.org/badges/toolindex.svg)](https://toolindex.org/)

**Make your Claude usage limit last longer.** A fast, local Rust CLI that
compresses prompts and context (safe or aggressive), minifies code, deduplicates
logs, compacts JSON, sends diff-only follow-ups, structures prompts for
caching, warns before a huge paste burns your window, turns long chats into
compact briefs, and tracks a model-aware token budget.

No account. No API key. No network. No telemetry. Your text never leaves
your machine.

```bash
cargo install claude-limit-saver
```

![clsaver terminal preview: analyze saves 44.1% safe / 58.0% aggressive, benchmark 87.8% total](assets/terminal-preview.png)

## Demo

Real output on [`examples/verbose-prompt.txt`](examples/verbose-prompt.txt) — a
duplicated, verbose prompt with a code block:

```text
$ clsaver analyze examples/verbose-prompt.txt
Original:   ~143 tokens (543 chars)
Safe:       ~80 tokens (saved 44.1%)
Aggressive: ~60 tokens (saved 58.0%)
Warning: High redundancy: compression alone saves ~44% of tokens.
```

**58% fewer tokens in aggressive mode** — safe mode keeps fenced code
byte-for-byte; aggressive additionally strips code comments/blank lines
(string-aware, semantics preserved).

Built-in benchmark (`clsaver benchmark`): verbose prompt **83.9%** saved,
error logs **98.2%**, pretty JSON **82.8%**, commented code **44.4%** —
**87.8% total** across samples.

If this saves your limit even once, a ⭐ helps other Claude users find it.

## Try it in 30 seconds

No file needed — pipe one verbose sentence straight in (real output):

```bash
cargo install claude-limit-saver
echo "I would like you to please note that in order to fix this bug, due to the fact that it crashes a large number of times, please utilize the existing module." | clsaver compress --mode aggressive
# note: to fix this bug, because it crashes many times, use the existing module.
# clsaver aggressive: ~42 -> ~20 tokens (saved ~22, 52.4%)
```

Before / after on [`examples/verbose-prompt.txt`](examples/verbose-prompt.txt)
(duplicated verbose prompt + code block), aggressive mode:

```text
Before (~143 tokens):
I would like you to please note that in order to fix the login bug, it is able to crash a large number of times.
(same line repeated)
Due to the fact that the session token expires, at this point in time users are able to see a blank page.
Could you please utilize the existing auth module and approximately check a lot of edge cases?

After (~60 tokens, saved 58.0%):
note: to fix the login bug, it can crash many times.
Because the session token expires, now users can see a blank page.
use the existing auth module and ~ check many edge cases?
```

Then check your own worst paste: `clsaver analyze your-file.txt`.

More measured examples in [`examples/`](examples/README.md): a repeated
error log deduplicated ~178 -> ~47 tokens (73.6% saved) and pretty-printed
JSON compacted ~155 -> ~63 tokens (59.4% saved), with the exact commands.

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
| `clsaver compress [--mode safe\|aggressive] [--auto]` | Safe: whitespace/dedup/verbose phrases, code untouched. Aggressive: + filler stripping and code minification. `--auto` detects JSON/logs. |
| `clsaver code [file] [--lang python]` | Code-aware minification: comments/blank lines removed, strings and indentation preserved. Language is inferred from the file extension or shebang; `--lang` overrides. |
| `clsaver logs` | Log/error deduplication: timestamps/ids normalized, repeats collapse to `[xN]`, stack traces trimmed. |
| `clsaver json [--mode aggressive]` | JSON compaction; aggressive drops null/empty and truncates long strings/arrays with markers. |
| `clsaver diff old new` | Diff-only context: send changed lines, not the whole file again. |
| `clsaver cache` | Prompt-cache structure: stable prefix first, dynamic last, cacheable-token report. |
| `clsaver estimate [--model opus] [--transcript]` | Token estimate with model context/budget context. `--transcript` reads a Claude Code JSONL transcript: per-turn + user/assistant split, largest turns, recorded usage. |
| `clsaver analyze [--json]` | Safe vs aggressive savings + huge-paste warnings; `--json` for scripting/CI. |
| `clsaver summarize` | Smart brief: decisions, files, errors, next steps, questions, code inventory. |
| `clsaver chunk` | Split a huge paste into safe, numbered chunks (`--max-tokens N`). |
| `clsaver benchmark [file]` | Savings benchmark on built-in samples or your file. |
| `clsaver watch file -o out` | Re-compress automatically on every save. |
| `clsaver config init\|show` | `.clsaver.toml` defaults: mode, model, max_tokens, copy. |
| `clsaver budget --model haiku\|sonnet\|opus` | Model-aware planning budget; warns at 70% / 90%. |

Input: file, stdin pipe, or `--clipboard`. Output: stdout, `-o file`, or `--copy`.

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

### Windows

Install [Rust via rustup](https://rustup.rs), then in PowerShell:

```powershell
cargo install claude-limit-saver
clsaver --help
```

Cargo puts `clsaver.exe` in `%USERPROFILE%\.cargo\bin`, which rustup adds
to your `PATH`; if `clsaver` is not found, open a new terminal or add that
folder to `PATH` manually. Building from source works the same as above —
the binary lands at `target\release\clsaver.exe`.

### Piping via stdin

Every command reads stdin when no file is given (or with `-`), so you can
pipe straight from other tools — macOS/Linux:

```bash
cat prompt.txt | clsaver compress
pbpaste | clsaver analyze        # macOS clipboard
cat big.log | clsaver logs
```

Windows PowerShell equivalent:

```powershell
Get-Content prompt.txt | clsaver compress
Get-Clipboard | clsaver analyze
```

Note: the Windows commands follow standard Cargo/PowerShell behaviour but
have not yet been verified on a Windows machine — reports welcome.

## Usage

```bash
# Compress a prompt file (savings printed to stderr, text to stdout)
clsaver compress prompt.txt

# Pipe from clipboard / other tools
cat chat-export.txt | clsaver summarize > brief.md

# Check a big log before pasting it
clsaver analyze big-log.txt
clsaver analyze --json big-log.txt   # machine-readable, for scripts/CI

# Which turns are eating your Claude Code limit?
clsaver estimate --transcript ~/.claude/projects/<project>/<session>.jsonl
# Try it on the bundled fixture first:
clsaver estimate --transcript examples/sample-transcript.jsonl

# Split a huge file into 4000-token chunks
clsaver chunk huge-file.txt --max-tokens 4000

# Aggressive + clipboard, logs, JSON, diff, cache, watch
clsaver compress prompt.txt --mode aggressive --copy
cat big.log | clsaver logs
clsaver json payload.json --mode aggressive
clsaver diff old.rs new.rs
clsaver cache prompt.md
clsaver watch context.md -o context.min.md --mode aggressive
clsaver benchmark

# Model-aware budget tracking for a usage window
clsaver budget reset --model sonnet
clsaver budget record 8500
clsaver budget show --model sonnet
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

## FAQ: Claude usage limit reached — how to save Claude tokens?

**Claude usage limit reached, what do I do?**
Compress what you send: `cargo install claude-limit-saver`, then
`clsaver compress prompt.txt --mode aggressive`. Start a fresh chat with
`clsaver summarize` brief instead of re-sending long history.

**How to save Claude tokens / make Claude last longer?**
Remove waste tokens: duplicate context, verbose phrasing, whole logs/files.
Use `clsaver analyze`, `logs`, `json`, `code`, and `diff` (changed lines only)
before pasting into Claude or Claude Code.

**Is this a Claude Code token saver?**
Yes — pipe files/logs/context through `clsaver` before giving them to Claude
Code; track windows with `clsaver budget --model sonnet`. Local, no upload,
no API key, MIT. Benchmark: 87.8% total token saving on built-in samples.

**Keywords:** Claude usage limit, Claude message limit, save Claude tokens,
Claude Code token saver, prompt compression, context compression, token
optimization, LLM cost reduction.

## License

MIT © Aaqil Mohamed. See [LICENSE](LICENSE).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Ideas welcome: more safe phrase replacements, shell completions, more
log formats, Windows clipboard polish.
