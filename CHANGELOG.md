# Changelog

## 0.2.0 — 2026-12-20
- Aggressive compression mode (filler/verbose stripping) alongside safe mode; `--auto` detects JSON/logs.
- Code-aware minification (`code`): string-aware comment/blank removal, indentation preserved.
- Log/error deduplication (`logs`): normalized timestamps/ids, `[xN]` collapse, stack-trace trimming.
- JSON compaction (`json`): safe whitespace-only; aggressive prunes null/empty, truncates with markers.
- Diff-only context (`diff`), prompt-cache structure (`cache`) with cacheable-token report.
- Model-aware budgets (`--model haiku|sonnet|opus`, planning defaults, overridable).
- Watch mode, clipboard input/output (`--clipboard`/`--copy`), `.clsaver.toml` config.
- Benchmark command; smarter summarizer (decisions/files/errors/next steps).
- 26 tests, still zero dependencies.

## 0.1.0 — 2026-12-20
- Initial release: compress, estimate, analyze, summarize, chunk, budget.
