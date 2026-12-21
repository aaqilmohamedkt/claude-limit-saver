# Contributing to Claude Limit Saver

Thanks for helping Claude users make their limits last longer.

## Principles

1. **Local and private.** No network calls, no telemetry, no API keys. Ever.
2. **Meaning-preserving.** Compression must never change what the user meant.
   When in doubt, don't transform it.
3. **Code is sacred.** Fenced code blocks pass through byte-for-byte.
4. **Zero dependencies** unless there is a very strong reason. Pure `std`
   keeps the tool fast, tiny, and easy to audit.

## Setup

```bash
git clone https://github.com/aaqilmohamedkt/claude-limit-saver.git
cd claude-limit-saver
cargo test
```

## Before opening a PR

- `cargo test` passes
- `cargo clippy --all-targets -- -D warnings` is clean
- `cargo fmt --all -- --check` passes
- New behavior has a test (unit test in `src/lib.rs` or `tests/integration.rs`)
- New phrase replacements are meaning-preserving in all contexts you can think of

GitHub Actions CI (`.github/workflows/ci.yml`) runs these three checks automatically on pushes to `main` and pull requests and reports their status.

## Good first contributions

- Add safe verbose-phrase replacements (with a test)
- Improve brief extraction markers (`KEY_MARKERS` in `src/lib.rs`)
- Shell completions (bash/zsh/fish)
- Clipboard input/output mode
- Better token estimation for code / non-English text

## Reporting issues

Include: the command you ran, a small sample input (remove anything private),
what you expected, and what happened.
