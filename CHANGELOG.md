# Changelog

## Unreleased
- `clsaver code` now handles C# verbatim `@"..."`, raw `"""..."""` and interpolated `$"..."` strings (`.cs` already inferred its language): verbatim/raw bodies are kept verbatim across lines and interpolation holes containing nested strings no longer truncate at a `//` inside the hole; previously blank lines and space runs in verbatim/raw bodies were dropped or collapsed and `$"{dict["a // b"]}"` was cut at the `//`, corrupting the code.
- `clsaver code` now handles F# (`.fs`/`.fsx`/`.fsi` infer their language): nested/multi-line `(* ... *)` and `//` comments are stripped string-aware while verbatim `@"..."` and triple-quoted `"""..."""` string bodies are kept verbatim and `'T` is treated as a type variable; previously `(* ... *)` comments were kept and a `//` inside a verbatim string truncated the line while blank lines and space runs in the body were dropped or collapsed, corrupting the string.
- `clsaver code` now strips OCaml `(* ... *)` comments (nested and multi-line, string-aware; `.ml`/`.mli` infer their language) while keeping quoted strings `{id|...|id}` verbatim and treating `'a` as a type variable and `//` as an operator; previously OCaml comments were kept, so commented OCaml saved nothing.
- `clsaver code` now handles HTML/XML/SVG (`.html`/`.htm`/`.xhtml`/`.xml`/`.svg` infer their language): `<!-- ... -->` comments are stripped (multi-line, attribute-value-aware) while CDATA sections and `<pre>`/`<textarea>`/`<script>`/`<style>` bodies are kept verbatim. Previously markup comments were kept, an unquoted `href=http://...` truncated at the `//`, and `<pre>` space runs and blank lines were collapsed or dropped, corrupting the page.
- `clsaver code` now strips PHP `#` comments (keeping `#[...]` attributes and `#` inside strings) and keeps heredoc/nowdoc bodies verbatim; previously `#` comments were kept and a `//` inside a heredoc truncated the line while blank lines and space runs in the body were dropped or collapsed, corrupting the string.
- `clsaver code` now strips Haskell/Elm `{- ... -}` block comments (nested and multi-line, string-aware) while keeping `{-# ... #-}` pragmas verbatim; previously block comments were kept, so commented Haskell saved almost nothing.
- `clsaver code` now handles Lua/SQL/Haskell/Elm `--` comments (string-aware; Lua long strings `[[...]]` kept verbatim, long comments `--[[...]]` dropped, SQL `/* */` still stripped) and `.lua`/`.sql`/`.hs`/`.elm` files infer their language. Previously Lua `a // b` floor division was mistaken for a C comment and truncated, corrupting the code, while real `--` comments were kept.
- `clsaver code` now keeps CSS/SCSS/Less `url(...)` contents verbatim: an unquoted `url(http://…)` was mistaken for a `//` comment and truncated, corrupting the stylesheet. Plain CSS no longer treats `//` as a comment (SCSS/Less still strip real `//` comments), `calc()` division is not read as a regex literal, and `.css`/`.scss`/`.less` files infer their language from the extension.
- `clsaver code` now keeps Rust raw strings (`r"…"`, `r#"…"#`, `br##"…"##`, `cr#"…"#`) verbatim, including multi-line ones: a `//` after an odd quote inside a raw string was mistaken for a comment and truncated the line, and blank lines / space runs inside multi-line raw strings were dropped or collapsed, corrupting the string. Rust lifetimes (`&'a str`) are no longer read as char-literal starts, so comments after them are stripped again; real comments after a raw string still go.
- `clsaver code` no longer glues tokens together when removing a block comment: `int/**/count` used to become `intcount` (and `a-/*c*/-b` became `a--b`), corrupting the code. A separating space is left where the comment was.
- `clsaver code` now keeps multi-line JavaScript/TypeScript template literals and Go raw strings verbatim: a `//` line, blank lines and space runs inside a template were previously treated as comment/blank code and dropped or collapsed, corrupting the string. Real comments after the closing backtick are still stripped.
- `clsaver code` now strips trailing `#` comments in Python/shell/YAML/TOML/etc. (string- and docstring-aware; `#` inside quotes or glued to a word like a URL fragment is kept) — previously only full-line `#` comments were removed, so a typical commented Python file saved almost nothing. JavaScript/TypeScript regex literals are now kept verbatim: a `//` inside a regex (e.g. `/https?:\/\//`) was mistaken for a comment and truncated the line, corrupting the code; division and real comments still work.
- `clsaver code` now infers the language from the file extension/name (`script.py`, `Dockerfile`, `Makefile`, …) or a shebang when `--lang` is omitted; previously `clsaver code script.py` treated Python as C-like, kept every `#` comment, and reported 0 saved. Explicit `--lang` still wins.
- Flags that belong to another command (e.g. `estimate --json`, `compress --max-tokens 1`, `benchmark --clipboard`, `config init -o file`) now exit non-zero with the error on stderr instead of being silently ignored with exit 0. `watch` also now honours config `copy = true`.
- `budget show|record|reset` and `config show` now honour `-o file`/`--copy`; previously they ignored both, printed to stdout, wrote no file, and exited 0.
- A corrupt/truncated budget file (bad or missing `limit_tokens`/`used_tokens`) now exits non-zero with the error on stderr instead of being silently treated as a fresh budget — previously `budget show` reported 0 used and `budget record` overwrote the file, destroying tracked usage. `budget reset` remains the explicit way to start over; a missing file still starts fresh.
- `estimate` (including `--transcript`), `analyze` and `benchmark` now honour `-o file`/`--copy`; previously they ignored both, printed the report to stdout, wrote no file, and exited 0.
- `--copy` (or config `copy = true`) combined with `-o file` now does both; previously it copied to the clipboard and silently never wrote the file, exiting 0.
- A leading UTF-8 BOM (written by Windows editors and PowerShell `Out-File`/`Set-Content`) is now stripped from file/stdin/clipboard input, `diff`, `watch`, `benchmark` and config files; previously `clsaver json` rejected BOM-prefixed JSON as invalid and the BOM leaked into compressed output.
- `clsaver <command> --help`/`-h`/`--version`/`-V` now print help/version instead of being ignored (which made e.g. `clsaver compress --help` block reading stdin).
- Piping output into a command that exits early (e.g. `clsaver compress big.txt | head`) no longer panics with "failed printing to stdout: Broken pipe"; on Unix the process now ends quietly via SIGPIPE like other CLIs.
- Deeply nested JSON (e.g. 100k nested `[`) now exits non-zero with `JSON nested deeper than 256 levels` on stderr instead of overflowing the stack and aborting; applies to `json` and `estimate --transcript`.
- `chunk --max-tokens N` now honours small budgets instead of silently raising anything under 50 to 50 (while still reporting the requested number); oversized lines split at word boundaries so each chunk fits the stated budget.
- `watch` on a missing/unreadable file now exits non-zero with the error on stderr instead of hanging forever with no output. A file deleted mid-watch still waits for it to return.
- Invalid config values (`mode`/`model` typos, `max_tokens = 0`, bad `copy`) and a missing explicit `--config` file now exit non-zero with the error on stderr instead of being silently ignored and running with defaults.
- Extra positional arguments (e.g. `compress a.txt b.txt`, which used to silently drop `b.txt`) and a file combined with `--clipboard` now exit non-zero with the error on stderr.
- Unknown flags, missing flag values and non-numeric/zero `--max-tokens`/`--limit`/`--interval-ms`/`--max-runs` values now exit non-zero with the error on stderr instead of being silently ignored; `--flag=value` form is now honoured.
- Invalid `--mode`/`--model` values (or a missing value) now exit non-zero with the error on stderr instead of silently falling back to defaults.
- `estimate --transcript`: Claude Code JSONL transcript report — per-turn tokens, user/assistant split, largest turns, recorded `usage` totals, summarize tip; malformed lines error with the line number. Sample fixture in `examples/sample-transcript.jsonl`.
- `compress` now removes blank lines between bulleted/numbered list items; paragraph separation and fenced code are unchanged.
- `analyze --json`: machine-readable savings report (original/safe/aggressive tokens, saved, percent, warnings) for scripting and CI. Human output unchanged without the flag.
- JSON `\uXXXX` surrogate pairs (e.g. emoji) now decode correctly; lone surrogates degrade to U+FFFD. Unreadable files and invalid UTF-8 (file or stdin) exit non-zero with the error on stderr.
- README: measured before/after examples (`examples/`), 30-second try-it, Windows install and stdin piping sections.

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
