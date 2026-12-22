# Examples — real measured output

Every number below is actual `clsaver` output on the files in this folder
(token counts are estimates, ~4 chars/token — planning, not billing).
Install first: `cargo install claude-limit-saver`

## 1. Verbose prompt — `verbose-prompt.txt`

A duplicated, verbose prompt with a fenced code block:

```bash
clsaver analyze examples/verbose-prompt.txt
# Original:   ~143 tokens (543 chars)
# Safe:       ~80 tokens (saved 44.1%)
# Aggressive: ~60 tokens (saved 58.0%)
```

Safe mode never rewrites fenced code; aggressive also strips code
comments/blank lines.

## 2. Repeated error log — `error-log.txt`

12 lines, mostly the same auth error repeated with new timestamps:

```bash
clsaver logs examples/error-log.txt
# 2026-12-22T10:01:03Z ERROR auth token expired for user 1042  [x8]
# 2026-12-22T10:01:11Z WARN db pool wait 250ms query=SELECT  [x3]
# 2026-12-22T10:01:14Z INFO request GET /dashboard 200 41ms
# clsaver logs: ~178 -> ~47 tokens (saved ~131, 73.6%)
```

Paste the deduplicated version into Claude instead of the whole log —
same information, roughly a quarter of the tokens.

## 3. Pretty-printed JSON — `pretty-payload.json`

Indented API payload with `null`/empty fields:

```bash
clsaver json examples/pretty-payload.json --mode aggressive
# {"errors":[{"code":"token_expired","message":"session token expired"}],"session":{"expired":true,"id":"8f31","redirect":"/login"},"user":{"id":1042,"name":"example-user","roles":["reader","editor"],"settings":{"notifications":true,"theme":"dark"}}}}
# clsaver json: ~155 -> ~63 tokens (saved ~92, 59.4%)
```

Aggressive mode drops `null`/empty values; plain `clsaver json` only
compacts whitespace if you need every field.

## 4. Claude Code transcript — `sample-transcript.jsonl`

Find which turns are eating your limit in a Claude Code JSONL transcript:

```bash
clsaver estimate --transcript examples/sample-transcript.jsonl
# Transcript: 4 turn(s), ~165 tokens total (estimates, not billing)
#     1. user      ~39 tokens (155 chars)
#     2. assistant ~44 tokens (176 chars)
#     3. user      ~49 tokens (195 chars)
#     4. assistant ~33 tokens (130 chars)
# Split: user ~88, assistant ~77
# Recorded usage in transcript: 4450 input + 370 output tokens
# Skipped 1 metadata line(s) with no message content.
# Largest turns (trim/summarize these first): #3 user ~49, #2 assistant ~44, #1 user ~39
# Tip: a smart brief of this chat is ~30 tokens (81.8% smaller) — `clsaver summarize` then start a fresh chat.
```

Per-turn estimates show what to trim; the recorded `usage` totals come
straight from the transcript file itself. Malformed lines error with the
line number instead of being silently skipped.

## Try your own worst paste

```bash
clsaver analyze your-file.txt          # safe vs aggressive savings
clsaver analyze --json your-file.txt   # same, machine-readable for scripts/CI
cat big.log | clsaver logs             # deduplicate before pasting
clsaver compress prompt.txt --mode aggressive
clsaver estimate --transcript ~/.claude/projects/<project>/<session>.jsonl
```
