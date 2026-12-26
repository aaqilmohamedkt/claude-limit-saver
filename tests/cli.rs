//! CLI contract tests: stdin input, unreadable files and invalid UTF-8
//! must fail loudly (non-zero exit, message on stderr, nothing on stdout).

use std::io::Write;
use std::process::{Command, Output, Stdio};

fn run(args: &[&str], stdin: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_clsaver"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn clsaver");
    // Commands that reject their arguments exit before reading stdin;
    // writing then races a broken pipe, which is not a test failure.
    let _ = child.stdin.take().unwrap().write_all(stdin);
    child.wait_with_output().expect("wait clsaver")
}

#[test]
fn stdin_pipe_and_dash_both_work() {
    for args in [&["compress"][..], &["compress", "-"][..]] {
        let out = run(args, b"hello stdin\n");
        assert!(out.status.success(), "args={args:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "hello stdin\n");
    }
    let out = run(&["json"], br#"{"e":"\ud83d\ude00"}"#);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "{\"e\":\"\u{1f600}\"}"
    );
}

#[test]
fn unreadable_file_exits_nonzero_with_stderr() {
    let out = run(&["compress", "/nonexistent-clsaver-test.txt"], b"");
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cannot read /nonexistent-clsaver-test.txt"),
        "{stderr}"
    );
}

#[test]
fn invalid_utf8_file_and_stdin_exit_nonzero() {
    let path = std::env::temp_dir().join("clsaver-invalid-utf8-test.bin");
    std::fs::write(&path, [0xff, 0xfe, b'a']).unwrap();
    let out = run(&["compress", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot read"));

    let out = run(&["compress"], &[0xff, 0xfe]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot read stdin"), "{stderr}");
    assert!(stderr.contains("UTF-8"), "{stderr}");
}

#[test]
fn analyze_json_is_machine_readable_only() {
    let input = "please please please help me with this very very long prompt\n".repeat(20);
    let out = run(&["analyze", "--json"], input.as_bytes());
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout.trim();
    assert_eq!(line.lines().count(), 1, "{stdout}");
    for key in [
        "\"original_tokens\":",
        "\"safe_tokens\":",
        "\"safe_saved_tokens\":",
        "\"safe_saved_percent\":",
        "\"aggressive_tokens\":",
        "\"aggressive_saved_percent\":",
        "\"warnings\":[",
    ] {
        assert!(line.contains(key), "missing {key} in {line}");
    }
    // Round-trip through clsaver's own JSON compactor: must be valid JSON.
    let check = run(&["json"], line.as_bytes());
    assert!(
        check.status.success(),
        "analyze --json output is not valid JSON: {line}"
    );
    // Human output unchanged without the flag.
    let human = run(&["analyze"], input.as_bytes());
    assert!(String::from_utf8_lossy(&human.stdout).contains("Original:"));
}

#[test]
fn estimate_transcript_fixture_and_malformed() {
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/examples/sample-transcript.jsonl"
    );
    let out = run(&["estimate", "--transcript", fixture], b"");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    for needle in [
        "4 turn(s)",
        "Split: user ~",
        "assistant ~",
        "Largest turns",
        "Recorded usage in transcript: 4450 input + 370 output",
        "Skipped 1 metadata line(s)",
    ] {
        assert!(stdout.contains(needle), "missing {needle} in {stdout}");
    }
    // stdin works too, and a malformed line fails loudly with its line number.
    let bad = run(
        &["estimate", "--transcript"],
        b"{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi there friend\"}}\n{broken\n",
    );
    assert!(!bad.status.success());
    assert!(bad.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(stderr.contains("invalid transcript: line 2"), "{stderr}");
}

#[test]
fn invalid_mode_and_model_fail_loudly() {
    // A typo'd --mode/--model used to silently fall back to defaults
    // with exit 0; it must now error on stderr with empty stdout.
    for (args, needle) in [
        (
            vec!["compress", "--mode", "bogus"],
            "invalid --mode 'bogus'",
        ),
        (vec!["compress", "--mode"], "invalid --mode"),
        (
            vec!["estimate", "--model", "bogus"],
            "invalid --model 'bogus'",
        ),
    ] {
        let out = run(&args, b"hello world this is a test prompt\n");
        assert!(!out.status.success(), "{args:?} should fail");
        assert!(out.stdout.is_empty(), "{args:?} stdout not empty");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(needle), "{args:?}: {stderr}");
    }
    // Valid values still work.
    let ok = run(
        &["compress", "--mode", "aggressive"],
        b"hello world this is a test prompt\n",
    );
    assert!(ok.status.success());
}

#[test]
fn unknown_flags_and_bad_numbers_fail_loudly() {
    // Unknown flags and non-numeric/zero numeric values used to be
    // silently ignored, running with defaults and exit 0.
    for (args, needle) in [
        (
            vec!["compress", "--bogus-flag"],
            "unknown flag '--bogus-flag'",
        ),
        (
            vec!["chunk", "--max-tokens", "bogus"],
            "invalid --max-tokens 'bogus'",
        ),
        (
            vec!["chunk", "--max-tokens", "0"],
            "invalid --max-tokens '0'",
        ),
        (
            vec!["budget", "show", "--limit", "-5"],
            "invalid --limit '-5'",
        ),
        (vec!["compress", "-o"], "invalid -o: missing value"),
        (
            vec!["analyze", "--json=true"],
            "invalid --json: takes no value",
        ),
    ] {
        let out = run(&args, b"hello world this is a test prompt\n");
        assert!(!out.status.success(), "{args:?} should fail");
        assert!(out.stdout.is_empty(), "{args:?} stdout not empty");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(needle), "{args:?}: {stderr}");
    }
    // `--flag=value` form works and is honoured, not ignored.
    let ok = run(
        &["chunk", "--max-tokens=2"],
        b"hello world this is a test prompt with several words in it\n",
    );
    assert!(ok.status.success());
    assert!(
        String::from_utf8_lossy(&ok.stderr).contains("at most ~2 tokens"),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let bad = run(&["compress", "--mode=bogus"], b"hello world\n");
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("invalid --mode 'bogus'"));
}

#[test]
fn extra_positional_arguments_fail_loudly() {
    // `compress a.txt b.txt` used to compress only a.txt and exit 0,
    // silently dropping b.txt; same for diff/config/budget extras and
    // for a file combined with --clipboard.
    for (args, needle) in [
        (
            vec!["compress", "a.txt", "b.txt"],
            "unexpected extra argument 'b.txt'",
        ),
        (
            vec!["diff", "a.txt", "b.txt", "c.txt"],
            "unexpected extra argument 'c.txt'",
        ),
        (
            vec!["config", "show", "extra"],
            "unexpected extra argument 'extra'",
        ),
        (
            vec!["budget", "show", "extra"],
            "unexpected extra argument 'extra'",
        ),
        (
            vec!["compress", "a.txt", "--clipboard"],
            "either a file or --clipboard, not both",
        ),
    ] {
        let out = run(&args, b"hello world this is a test prompt\n");
        assert!(!out.status.success(), "{args:?} should fail");
        assert!(out.stdout.is_empty(), "{args:?} stdout not empty");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(needle), "{args:?}: {stderr}");
    }
}

#[test]
fn invalid_or_missing_config_fails_loudly() {
    // Invalid values in a config file (and an explicit --config that
    // does not exist) used to be silently ignored: the command ran
    // with defaults and exit 0, e.g. chunking at "at most ~0 tokens".
    let dir = std::env::temp_dir();
    for (name, text, needle) in [
        ("mode", "mode = \"agressive\"\n", "invalid mode 'agressive'"),
        ("model", "model = \"sonet\"\n", "invalid model 'sonet'"),
        ("zero", "max_tokens = 0\n", "invalid max_tokens '0'"),
        ("copy", "copy = maybe\n", "invalid copy 'maybe'"),
        ("junk", "not a setting\n", "expected key = value"),
    ] {
        let path = dir.join(format!("clsaver-bad-config-{name}-test.toml"));
        std::fs::write(&path, text).unwrap();
        let out = run(
            &["compress", "--config", path.to_str().unwrap()],
            b"hello world\n",
        );
        let _ = std::fs::remove_file(&path);
        assert!(!out.status.success(), "{name} should fail");
        assert!(out.stdout.is_empty(), "{name} stdout not empty");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(needle), "{name}: {stderr}");
    }
    let out = run(
        &["compress", "--config", "/nonexistent-clsaver-config.toml"],
        b"hello world\n",
    );
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("cannot read config /nonexistent-clsaver-config.toml"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // A valid config is still honoured, and `config init` can create
    // a file at an explicit path that does not exist yet.
    let path = dir.join("clsaver-good-config-test.toml");
    let _ = std::fs::remove_file(&path);
    let out = run(&["config", "init", "--config", path.to_str().unwrap()], b"");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = run(&["config", "show", "--config", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("mode = \"aggressive\""));
}

#[test]
fn watch_missing_file_fails_loudly_instead_of_hanging() {
    let out = run(
        &[
            "watch",
            "/nonexistent-clsaver-watch-test.txt",
            "--max-runs",
            "1",
        ],
        b"",
    );
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cannot read /nonexistent-clsaver-watch-test.txt"),
        "{stderr}"
    );
    // Watching a real file still compresses it once and exits.
    let path = std::env::temp_dir().join("clsaver-watch-test.txt");
    std::fs::write(&path, "hello watch\n").unwrap();
    let out = run(&["watch", path.to_str().unwrap(), "--max-runs", "1"], b"");
    let _ = std::fs::remove_file(&path);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello watch\n");
}

#[test]
fn chunk_small_max_tokens_is_honoured() {
    let out = run(
        &["chunk", "--max-tokens", "10"],
        b"hello world this is a long sentence with many words here\n",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--- CHUNK 2/"), "{stdout}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("at most ~10 tokens"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn broken_pipe_does_not_panic() {
    // `clsaver compress big.txt | head` used to panic on EPIPE.
    let mut child = Command::new(env!("CARGO_BIN_EXE_clsaver"))
        .args(["compress"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn clsaver");
    drop(child.stdout.take()); // reader gone before output is written
    let mut stdin = child.stdin.take().unwrap();
    let input = "word ".repeat(200_000);
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let out = child.wait_with_output().expect("wait clsaver");
    let _ = writer.join();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert!(!stderr.contains("Broken pipe"), "{stderr}");
}

#[test]
fn help_and_version_after_subcommand_do_not_read_stdin() {
    // `clsaver compress --help` used to ignore the flag and block on stdin.
    for args in [
        &["compress", "--help"][..],
        &["compress", "-h"][..],
        &["estimate", "--help"][..],
    ] {
        let out = run(args, b"");
        assert!(out.status.success(), "args={args:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("USAGE:"), "args={args:?} {stdout}");
    }
    for args in [&["compress", "--version"][..], &["chunk", "-V"][..]] {
        let out = run(args, b"");
        assert!(out.status.success(), "args={args:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.starts_with("clsaver "), "args={args:?} {stdout}");
    }
}

#[cfg(unix)]
#[test]
fn copy_and_output_file_are_both_honoured() {
    // `--copy -o file` used to copy and silently never write the file.
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join("clsaver-copy-out-test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("clip.txt");
    let pbcopy = dir.join("pbcopy");
    std::fs::write(&pbcopy, format!("#!/bin/sh\ncat > {}\n", clip.display())).unwrap();
    std::fs::set_permissions(&pbcopy, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out_path = dir.join("out.txt");
    let path_env = format!(
        "{}:{}",
        dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_clsaver"))
        .args(["compress", "--copy", "-o", out_path.to_str().unwrap()])
        .env("PATH", path_env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn clsaver");
    let _ = child.stdin.take().unwrap().write_all(b"hello   world\n");
    let out = child.wait_with_output().expect("wait clsaver");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read_to_string(&out_path).unwrap(), "hello world\n");
    assert_eq!(std::fs::read_to_string(&clip).unwrap(), "hello world\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn utf8_bom_is_stripped_from_input() {
    // Windows editors / PowerShell write a UTF-8 BOM; it used to make
    // `json` reject valid JSON and leak into compressed output.
    let bom = [0xef, 0xbb, 0xbf];
    let mut json_in = bom.to_vec();
    json_in.extend_from_slice(br#"{"a": 1}"#);
    let out = run(&["json"], &json_in);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{\"a\":1}");

    let path = std::env::temp_dir().join("clsaver-bom-test.txt");
    let mut file_in = bom.to_vec();
    file_in.extend_from_slice(b"hello   world\n");
    std::fs::write(&path, &file_in).unwrap();
    let out = run(&["compress", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello world\n");
}

#[test]
fn report_commands_honour_output_file() {
    // estimate/analyze/benchmark used to ignore `-o`: the report
    // printed to stdout, no file was written, exit code 0.
    for (name, args, needle) in [
        ("estimate", &["estimate"][..], "tokens ("),
        (
            "analyze",
            &["analyze", "--json"][..],
            "\"original_tokens\":",
        ),
        ("benchmark", &["benchmark"][..], "Time:"),
    ] {
        let path = std::env::temp_dir().join(format!("clsaver-{name}-out-test.txt"));
        let _ = std::fs::remove_file(&path);
        let mut full: Vec<&str> = args.to_vec();
        full.push("-o");
        full.push(path.to_str().unwrap());
        let out = run(&full, b"hello world this is a test prompt\n");
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty(), "{name} printed to stdout despite -o");
        let written = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{name} did not write -o file: {e}"));
        let _ = std::fs::remove_file(&path);
        assert!(
            written.contains(needle),
            "{name} file missing {needle}: {written}"
        );
    }
}

#[test]
fn corrupt_budget_file_fails_loudly_and_is_not_overwritten() {
    // A corrupt budget file used to be treated as a fresh budget:
    // `show` reported 0 used and `record` overwrote the file,
    // destroying the tracked usage with exit 0.
    let path = std::env::temp_dir().join("clsaver-corrupt-budget-test.txt");
    let corrupt = "limit_tokens=abc\nused_tokens=99999\n";
    std::fs::write(&path, corrupt).unwrap();
    for args in [
        vec!["budget", "show", "--file", path.to_str().unwrap()],
        vec!["budget", "record", "10", "--file", path.to_str().unwrap()],
    ] {
        let out = run(&args, b"");
        assert!(!out.status.success(), "args={args:?}");
        assert!(out.stdout.is_empty(), "args={args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("invalid budget file"),
            "args={args:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), corrupt);
    }
    // A truncated file (missing used_tokens) is corrupt too, and
    // `reset` is the explicit way to start over.
    std::fs::write(&path, "limit_tokens=1000\n").unwrap();
    let out = run(&["budget", "show", "--file", path.to_str().unwrap()], b"");
    assert!(!out.status.success());
    let out = run(&["budget", "reset", "--file", path.to_str().unwrap()], b"");
    assert!(out.status.success());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn budget_and_config_show_honour_output_file() {
    // budget/config show used to ignore `-o`: the report printed to
    // stdout, no file was written, exit code 0.
    let budget_file = std::env::temp_dir().join("clsaver-budget-out-state.txt");
    let _ = std::fs::remove_file(&budget_file);
    for (name, args, needle) in [
        (
            "budget",
            vec![
                "budget",
                "record",
                "10",
                "--file",
                budget_file.to_str().unwrap(),
            ],
            "Budget: 10 /",
        ),
        ("config", vec!["config", "show"], "mode ="),
    ] {
        let path = std::env::temp_dir().join(format!("clsaver-{name}-show-out-test.txt"));
        let _ = std::fs::remove_file(&path);
        let mut full = args.clone();
        full.push("-o");
        full.push(path.to_str().unwrap());
        let out = run(&full, b"");
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty(), "{name} printed to stdout despite -o");
        let written = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{name} did not write -o file: {e}"));
        let _ = std::fs::remove_file(&path);
        assert!(
            written.contains(needle),
            "{name} file missing {needle}: {written}"
        );
    }
    let _ = std::fs::remove_file(&budget_file);
}

#[test]
fn flags_for_other_commands_fail_loudly() {
    // Flags valid elsewhere used to be silently ignored here:
    // `estimate --json` printed the human report, `compress
    // --max-tokens 1` did not chunk, `benchmark --clipboard`
    // benchmarked the built-in samples — all exit 0.
    for args in [
        vec!["estimate", "--json"],
        vec!["compress", "--max-tokens", "1"],
        vec!["compress", "--lang", "rust"],
        vec!["benchmark", "--clipboard"],
        vec!["diff", "--clipboard", "a.txt", "b.txt"],
        vec!["analyze", "--transcript"],
        vec!["budget", "show", "--mode", "aggressive"],
        vec!["config", "init", "-o", "elsewhere.toml"],
        vec!["watch", "--json", "context.md"],
    ] {
        let out = run(&args, b"hello\n");
        assert!(!out.status.success(), "args={args:?}");
        assert!(out.stdout.is_empty(), "args={args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("does not apply to"),
            "args={args:?} stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // Flags that do apply still work.
    let out = run(&["analyze", "--json"], b"hello world\n");
    assert!(out.status.success());
    let out = run(&["chunk", "--max-tokens", "10"], b"hello world\n");
    assert!(out.status.success());
}

#[test]
fn code_infers_language_from_extension_and_shebang() {
    // `clsaver code script.py` used to treat Python as C-like, keep
    // every `#` comment and report 0 saved unless --lang was passed.
    let path = std::env::temp_dir().join("clsaver-lang-infer-test.py");
    std::fs::write(&path, "# comment\nx = 1\n\n# another\nprint(x)\n").unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "x = 1\nprint(x)\n");
    // Explicit --lang still wins over the extension.
    let out = run(&["code", path.to_str().unwrap(), "--lang", "rust"], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("# comment"));
    // Stdin with a shebang infers too; the shebang line itself is kept.
    let out = run(&["code"], b"#!/usr/bin/env python3\n# comment\nx = 1\n");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "#!/usr/bin/env python3\nx = 1\n"
    );
}

#[test]
fn code_strips_trailing_hash_and_keeps_js_regex() {
    let out = run(
        &["code", "--lang", "python"],
        b"x = 1  # comment\ny = \"a # b\"  # note\n",
    );
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x = 1\ny = \"a # b\"\n"
    );
    let out = run(
        &["code", "--lang", "javascript"],
        b"const re = /https?:\\/\\//; // url\n",
    );
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "const re = /https?:\\/\\//;\n"
    );
}

#[test]
fn code_keeps_multiline_js_template_verbatim() {
    // A `//` line inside a template literal is string content, not a
    // comment; it used to be dropped, corrupting the string.
    let out = run(
        &["code", "--lang", "javascript"],
        b"const msg = `hello\n// not a comment\nworld`; // real\n",
    );
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "const msg = `hello\n// not a comment\nworld`;\n"
    );
}

#[test]
fn code_block_comment_does_not_glue_tokens() {
    // Removing /* */ must not glue tokens: int/**/count used to
    // become intcount, corrupting the code.
    let out = run(
        &["code", "--lang", "c"],
        b"int/**/count = 1;\nreturn/*value*/count;\n",
    );
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "int count = 1;\nreturn count;\n"
    );
}

#[test]
fn code_keeps_rust_raw_strings_verbatim() {
    // A `//` inside a Rust raw string is string content, not a
    // comment; it used to truncate the line, corrupting the code.
    let out = run(
        &["code", "--lang", "rust"],
        b"let s = r#\"say \"hi // not a comment\"#; // real\nfn f<'a>(x: &'a str) -> &'a str { x } // gone\n",
    );
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "let s = r#\"say \"hi // not a comment\"#;\nfn f<'a>(x: &'a str) -> &'a str { x }\n"
    );
}

#[test]
fn code_strips_dash_comments_keeps_lua_division() {
    // .lua infers lua: `--` comments go, `//` floor division stays.
    let path = std::env::temp_dir().join("clsaver-dash-test.lua");
    std::fs::write(&path, "-- header\nlocal x = a // b -- floor\n").unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "local x = a // b\n");
    let out = run(
        &["code", "--lang", "sql"],
        b"-- header\nSELECT a FROM t; -- done\n",
    );
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "SELECT a FROM t;\n");
}

#[test]
fn code_keeps_css_urls_verbatim() {
    // url(http://…) used to truncate at the `//`; a .css file must
    // also infer the css language without --lang.
    let path = std::env::temp_dir().join("clsaver-css-url-test.css");
    std::fs::write(
        &path,
        ".a { background: url(http://example.com/x.png); } /* hi */\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        ".a { background: url(http://example.com/x.png); }\n"
    );
    let out = run(
        &["code", "--lang", "scss"],
        b"$x: url(//cdn.example.com/y.png); // real\n",
    );
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "$x: url(//cdn.example.com/y.png);\n"
    );
}

#[test]
fn code_strips_haskell_brace_comments_keeps_pragma() {
    // .hs infers haskell: {- -} comments go, {-# #-} pragmas stay.
    let path = std::env::temp_dir().join("clsaver-brace-test.hs");
    std::fs::write(
        &path,
        "{-# LANGUAGE OverloadedStrings #-}\n{- block\ncomment -}\nx = 1 -- tail\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "{-# LANGUAGE OverloadedStrings #-}\nx = 1\n"
    );
}

#[test]
fn code_strips_php_hash_comments_keeps_heredoc() {
    // .php infers php: # comments go, #[...] attributes and
    // heredoc bodies stay verbatim.
    let path = std::env::temp_dir().join("clsaver-php-test.php");
    std::fs::write(
        &path,
        "<?php\n# gone\n$x = 1; # tail\n$t = <<<EOT\nkeep // this\n\n  and   this\nEOT;\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<?php\n$x = 1;\n$t = <<<EOT\nkeep // this\n\n  and   this\nEOT;\n"
    );
}

#[test]
fn code_keeps_shell_heredoc_body_verbatim() {
    // .sh infers shell: heredoc bodies stay verbatim, real
    // comments outside them go.
    let path = std::env::temp_dir().join("clsaver-heredoc-test.sh");
    std::fs::write(
        &path,
        "#!/bin/sh\ncat <<EOF # tail\nkeep # this\n\n  and   this\nEOF\necho done # tail\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "#!/bin/sh\ncat <<EOF\nkeep # this\n\n  and   this\nEOF\necho done\n"
    );
}

#[test]
fn code_keeps_python_fstring_nested_quotes() {
    // .py infers python: a nested same-quote string inside an
    // f-string hole (Python 3.12) keeps its `#`; the real trailing
    // comment goes.
    let path = std::env::temp_dir().join("clsaver-fstring-test.py");
    std::fs::write(
        &path,
        "x = f\"{d[\"a # b\"]}\"  # comment\nprint(x) # tail\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x = f\"{d[\"a # b\"]}\"\nprint(x)\n"
    );
}

#[test]
fn code_strips_html_comments_keeps_urls_and_pre() {
    // .html infers html: <!-- --> comments go, unquoted
    // href=http://... and <pre> bodies stay verbatim.
    let path = std::env::temp_dir().join("clsaver-html-test.html");
    std::fs::write(
        &path,
        "<!-- nav -->\n<a href=http://example.com/x>link</a>\n<pre>\n  keep   spaces\n\n</pre>\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<a href=http://example.com/x>link</a>\n<pre>\n  keep   spaces\n\n</pre>\n"
    );
}

#[test]
fn code_strips_ocaml_comments_keeps_quoted_strings() {
    // .ml infers ocaml: (* *) comments go, quoted strings stay.
    let path = std::env::temp_dir().join("clsaver-ocaml-test.ml");
    std::fs::write(
        &path,
        "(* header *)\nlet inc x = x + 1 (* trailing *)\nlet q = {|a  b (* keep *)|}\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "let inc x = x + 1\nlet q = {|a  b (* keep *)|}\n"
    );
}

#[test]
fn code_strips_fsharp_comments_keeps_verbatim_strings() {
    // .fs infers fsharp: (* *) and // comments go, verbatim stays.
    let path = std::env::temp_dir().join("clsaver-fsharp-test.fs");
    std::fs::write(
        &path,
        "(* header *)\nlet inc x = x + 1 // trailing\nlet v = @\"a  b // keep\"\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "let inc x = x + 1\nlet v = @\"a  b // keep\"\n"
    );
}

#[test]
fn code_keeps_csharp_verbatim_and_interpolated_strings() {
    // .cs infers csharp: comments go, verbatim/interpolated stay.
    let path = std::env::temp_dir().join("clsaver-csharp-test.cs");
    std::fs::write(
        &path,
        "// header\nvar a = 1; // trailing\nvar v = @\"a  b // keep\";\nvar i = $\"{dict[\"x // y\"]}\";\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "var a = 1;\nvar v = @\"a  b // keep\";\nvar i = $\"{dict[\"x // y\"]}\";\n"
    );
}

#[test]
fn code_keeps_java_text_blocks_verbatim() {
    // .java infers java: comments go, text-block body stays.
    let path = std::env::temp_dir().join("clsaver-java-test.java");
    std::fs::write(
        &path,
        "// header\nString s = \"\"\"\n  a  b // keep\n\n  c\"\"\"; // real\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "String s = \"\"\"\n  a  b // keep\n\n  c\"\"\";\n"
    );
}

#[test]
fn code_strips_nested_swift_block_comments() {
    // .swift infers swift: nested /* */ is one comment, so
    // nothing after the inner */ leaks into the output.
    let path = std::env::temp_dir().join("clsaver-swift-test.swift");
    std::fs::write(
        &path,
        "let x = 1 /* outer /* inner */ still comment */ + 2 // tail\nlet y = \"/* keep */\"\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "let x = 1 + 2\nlet y = \"/* keep */\"\n"
    );
}

#[test]
fn code_keeps_swift_raw_strings_verbatim() {
    // .swift infers swift: raw-string bodies stay verbatim,
    // real comments go.
    let path = std::env::temp_dir().join("clsaver-swift-raw-test.swift");
    std::fs::write(
        &path,
        "// header\nlet a = #\"keep  spaces \" and // tail\"# // real\nlet c = #\"\"\"\nbody \"\"\" not close\n  spaced   out\n\"\"\"#\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "let a = #\"keep  spaces \" and // tail\"#\nlet c = #\"\"\"\nbody \"\"\" not close\n  spaced   out\n\"\"\"#\n"
    );
}

#[test]
fn code_keeps_swift_regex_literals_verbatim() {
    // .swift infers swift: extended/bare regex bodies stay
    // verbatim (// and space runs are pattern), real comments go.
    let path = std::env::temp_dir().join("clsaver-swift-regex-test.swift");
    std::fs::write(
        &path,
        "let r = #/https?://[^  ]+/# // real\nlet t = /x[  ]y/ // real\nlet u = a / b // divide\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "let r = #/https?://[^  ]+/#\nlet t = /x[  ]y/\nlet u = a / b\n"
    );
}

#[test]
fn code_keeps_swift_interpolation_holes_verbatim() {
    // .swift infers swift: a nested string inside an
    // interpolation hole must not end the outer string, so a
    // `//` inside the hole is not a comment.
    let path = std::env::temp_dir().join("clsaver-swift-interp-test.swift");
    std::fs::write(
        &path,
        "let s = \"url \\(dict[\"a // b\"]) end\" // real\nlet w = 1\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "let s = \"url \\(dict[\"a // b\"]) end\"\nlet w = 1\n"
    );
}

#[test]
fn code_keeps_dollar_interpolation_holes_verbatim() {
    // .kt infers kotlin: a nested string inside a `${...}` hole
    // must not end the outer string, so a `//` inside the hole
    // is not a comment.
    let path = std::env::temp_dir().join("clsaver-kotlin-interp-test.kt");
    std::fs::write(
        &path,
        "val s = \"url ${dict[\"a // b\"]} end\" // real\nval w = 1\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "val s = \"url ${dict[\"a // b\"]} end\"\nval w = 1\n"
    );
}

#[test]
fn code_keeps_triple_interpolation_holes_verbatim() {
    // .kt infers kotlin: a triple-quoted string inside a
    // `${...}` hole must not close the outer triple-quoted
    // body, so a `//` inside the hole is not a comment.
    let path = std::env::temp_dir().join("clsaver-kotlin-triple-interp-test.kt");
    std::fs::write(
        &path,
        "val s = \"\"\"url ${dict[\"\"\"x // y\"\"\"]} end\"\"\" // real\nval w = 1\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "val s = \"\"\"url ${dict[\"\"\"x // y\"\"\"]} end\"\"\"\nval w = 1\n"
    );
}

#[test]
fn code_keeps_interpolated_verbatim_holes_verbatim() {
    // .cs infers csharp: a nested string inside a $@"..." hole
    // must not end the verbatim body, so a `//` inside the hole
    // is not a comment.
    let path = std::env::temp_dir().join("clsaver-csharp-interp-verbatim-test.cs");
    std::fs::write(
        &path,
        "var s = $@\"url {dict[\"a // b\"]} end\"; // real\nvar w = 1;\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "var s = $@\"url {dict[\"a // b\"]} end\";\nvar w = 1;\n"
    );
}

#[test]
fn code_keeps_fsharp_hole_paren_comments_verbatim() {
    // .fs infers fsharp: a quote inside a (* ... *) comment in an
    // interpolation hole must not desync the hole scan, so the
    // trailing // comment is still stripped.
    let path = std::env::temp_dir().join("clsaver-fsharp-hole-paren-test.fs");
    std::fs::write(
        &path,
        "let a = $\"url {x (* } \" *) + y} end\" // real\nlet w = 1\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "let a = $\"url {x (* } \" *) + y} end\"\nlet w = 1\n"
    );
}

#[test]
fn code_keeps_multiline_interpolated_verbatim_holes_verbatim() {
    // .cs infers csharp: a nested string inside a hole on a later
    // line of a multi-line $@"..." body must not close the body
    // early and truncate at the // inside the hole.
    let path = std::env::temp_dir().join("clsaver-multiline-interp-verbatim-test.cs");
    std::fs::write(
        &path,
        "var s = $@\"line one\nurl {dict[\"a // b\"]} end\"; // real\nvar t = 1;\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "var s = $@\"line one\nurl {dict[\"a // b\"]} end\";\nvar t = 1;\n"
    );
}

#[test]
fn code_keeps_csharp_raw_interpolated_holes_verbatim() {
    // .cs infers csharp: a raw string inside a $"""...""" hole
    // must not close the outer body early and truncate at the
    // // inside the hole (single-line, $$ and multi-line forms).
    let path = std::env::temp_dir().join("clsaver-raw-interp-test.cs");
    std::fs::write(
        &path,
        "var a = $\"\"\"url {dict[\"\"\"x // y\"\"\"]}  end\"\"\"; // drop\nvar b = $$\"\"\"url {{dict[\"\"\"x // y\"\"\"]}}  end\"\"\"; // drop\nvar c = $\"\"\"\n    url {dict[\"\"\"x // y\"\"\"]}  end\n    \"\"\"; // drop\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "var a = $\"\"\"url {dict[\"\"\"x // y\"\"\"]}  end\"\"\";\nvar b = $$\"\"\"url {{dict[\"\"\"x // y\"\"\"]}}  end\"\"\";\nvar c = $\"\"\"\n    url {dict[\"\"\"x // y\"\"\"]}  end\n    \"\"\";\n"
    );
}

#[test]
fn code_keeps_fsharp_triple_interpolated_holes_verbatim() {
    // .fs infers fsharp: a triple-quoted string inside a
    // $"""...""" hole must not close the outer body early and
    // truncate at the // inside the hole (single/multi-line).
    let path = std::env::temp_dir().join("clsaver-fsharp-triple-interp-test.fs");
    std::fs::write(
        &path,
        "let a = $\"\"\"url {m[\"\"\"x // y\"\"\"]}  end\"\"\"; // drop\nlet b = $\"\"\"\n    url {m[\"\"\"x // y\"\"\"]}  end\n    \"\"\"; // drop\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "let a = $\"\"\"url {m[\"\"\"x // y\"\"\"]}  end\"\"\";\nlet b = $\"\"\"\n    url {m[\"\"\"x // y\"\"\"]}  end\n    \"\"\";\n"
    );
}

#[test]
fn code_keeps_js_template_holes_verbatim() {
    // A nested template inside a `${...}` hole must not close the
    // outer template early and truncate at the // inside the
    // hole (single-line and hole spanning lines).
    let out = run(
        &["code", "--lang", "javascript"],
        b"const a = `url ${dict[`x // y`]} end`; // drop\nconst b = `url ${dict[\n    `x // y`]} end`; // drop\n",
    );
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "const a = `url ${dict[`x // y`]} end`;\nconst b = `url ${dict[\n    `x // y`]} end`;\n"
    );
}

#[test]
fn code_keeps_multiline_regular_interpolated_holes_verbatim() {
    // .cs/.fs infer their language: a hole spanning lines in a
    // regular $"..." string must not let the nested string close
    // the outer string early and truncate at the // after it.
    let cs = std::env::temp_dir().join("clsaver-multiline-regular-interp-test.cs");
    std::fs::write(
        &cs,
        "var s = $\"url {\n    dict[\"a // b\"]\n} tail // not comment\"; // real\nvar t = 1;\n",
    )
    .unwrap();
    let out = run(&["code", cs.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&cs);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "var s = $\"url {\n    dict[\"a // b\"]\n} tail // not comment\";\nvar t = 1;\n"
    );
    let fs = std::env::temp_dir().join("clsaver-multiline-regular-interp-test.fs");
    std::fs::write(
        &fs,
        "let s = $\"url {\n    dict[\"a // b\"]\n} tail // not comment\" // real\nlet t = 1\n",
    )
    .unwrap();
    let out = run(&["code", fs.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&fs);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "let s = $\"url {\n    dict[\"a // b\"]\n} tail // not comment\"\nlet t = 1\n"
    );
}

#[test]
fn code_keeps_multiline_fsharp_plain_string_verbatim() {
    // .fs infers its language: a plain "..." string spanning
    // lines is content verbatim (blank lines, space runs and
    // `(* ... *)` text kept), real comments after it stripped.
    let fs = std::env::temp_dir().join("clsaver-multiline-fsharp-plain-test.fs");
    std::fs::write(
        &fs,
        "let s = \"first\n\n   indented   spaces\n(* not comment *)\nlast\" // real\nlet t = 1 // real\n",
    )
    .unwrap();
    let out = run(&["code", fs.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&fs);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "let s = \"first\n\n   indented   spaces\n(* not comment *)\nlast\"\nlet t = 1\n"
    );
}

#[test]
fn code_ruby_block_comment_heredoc_and_data() {
    // .rb infers ruby: =begin/=end block comments are dropped,
    // heredoc bodies and the __END__ DATA section stay verbatim.
    let path = std::env::temp_dir().join("clsaver-ruby-test.rb");
    std::fs::write(
        &path,
        "x = 1 # c\n=begin\nblock # comment\n\n=end\ns = <<~SQL\n  SELECT  * -- keep\n\n  WHERE a = '#x'\nSQL\nputs s # done\n__END__\ndata  # keep\n\nmore\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x = 1\ns = <<~SQL\n  SELECT  * -- keep\n\n  WHERE a = '#x'\nSQL\nputs s\n__END__\ndata  # keep\n\nmore\n"
    );
}

#[test]
fn code_julia_nested_block_comments() {
    // .jl infers julia: nested #= ... =# block comments are
    // dropped whole, #= inside a string is kept.
    let path = std::env::temp_dir().join("clsaver-julia-test.jl");
    std::fs::write(
        &path,
        "x = 1 #= outer\n#= inner =#\nstill comment =# y = 2 # tail\nz = \"#= keep\" # real\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x = 1\ny = 2\nz = \"#= keep\"\n"
    );
}

#[test]
fn code_perl_pod_heredoc_and_data() {
    // .pl infers perl: POD blocks are dropped, heredoc bodies
    // and the __DATA__ section stay verbatim.
    let path = std::env::temp_dir().join("clsaver-perl-test.pl");
    std::fs::write(
        &path,
        "my $x = 1; # c\n\n=head1 NAME\n\nDocs # stuff\n\n=cut\n\nmy $s = <<EOF;\nhello  # keep\n\nEOF\nprint $s; # done\n__DATA__\ndata  # keep\n\nmore\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "my $x = 1;\nmy $s = <<EOF;\nhello  # keep\n\nEOF\nprint $s;\n__DATA__\ndata  # keep\n\nmore\n"
    );
}

#[test]
fn code_powershell_block_comments_and_here_strings() {
    // .ps1 infers powershell: <# ... #> blocks are dropped and
    // here-string bodies stay verbatim.
    let path = std::env::temp_dir().join("clsaver-powershell-test.ps1");
    std::fs::write(
        &path,
        "<# block\nstill comment #>\n$x = 1 # tail\n$msg = @\"\nhello # keep\n\nworld\n\"@\nWrite-Host $msg # done\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "$x = 1\n$msg = @\"\nhello # keep\n\nworld\n\"@\nWrite-Host $msg\n"
    );
}

#[test]
fn code_elixir_heredocs_and_sigils() {
    // .ex infers elixir: heredoc bodies stay verbatim and sigil
    // contents are not cut at `#`.
    let path = std::env::temp_dir().join("clsaver-elixir-test.ex");
    std::fs::write(
        &path,
        "defmodule M do # mod\n  @doc \"\"\"\n  Says # hello\n\n  world\n  \"\"\"\n  def x, do: ~S(keep # this) # tail\nend\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "defmodule M do\n  @doc \"\"\"\n  Says # hello\n\n  world\n  \"\"\"\n  def x, do: ~S(keep # this)\nend\n"
    );
}

#[test]
fn code_erlang_percent_comments_and_triples() {
    // .erl infers erlang: % comments are dropped, triple-quoted
    // bodies stay verbatim.
    let path = std::env::temp_dir().join("clsaver-erlang-test.erl");
    std::fs::write(
        &path,
        "% mod\n-module(demo). % tail\ns() -> \"keep % this\".\ne() -> \"\"\"\n  body % keep\n\n  \"\"\". % tail\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "-module(demo).\ns() -> \"keep % this\".\ne() -> \"\"\"\n  body % keep\n\n  \"\"\".\n"
    );
}

#[test]
fn code_nim_hash_and_block_comments() {
    // .nim infers nim: # and #[ ]# comments are dropped,
    // triple-quoted bodies stay verbatim.
    let path = std::env::temp_dir().join("clsaver-nim-test.nim");
    std::fs::write(
        &path,
        "# mod\necho \"keep # this\" # tail\n#[ block\nstill ]#\nlet s = \"\"\"\n  body # keep\n\n  \"\"\" # tail\necho 1\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "echo \"keep # this\"\nlet s = \"\"\"\n  body # keep\n\n  \"\"\"\necho 1\n"
    );
}
#[test]
fn code_d_nested_plus_comments() {
    // .d infers d: nested /+ +/ comments are dropped whole,
    // token-string bodies stay verbatim.
    let path = std::env::temp_dir().join("clsaver-d-test.d");
    std::fs::write(
        &path,
        "/+ outer\n/+ inner +/\nstill +/\nvoid main() { writeln(\"keep // this\"); } // tail\nstring t = q{ int y; // keep\n\n};\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "void main() { writeln(\"keep // this\"); }\nstring t = q{ int y; // keep\n\n};\n"
    );
}

#[test]
fn code_crystal_hash_comments_and_heredocs() {
    // .cr infers crystal: `#` comments are dropped string-aware,
    // heredoc bodies stay verbatim.
    let path = std::env::temp_dir().join("clsaver-crystal-test.cr");
    std::fs::write(
        &path,
        "# comment\nx = \"keep # this\" # tail\ny = <<~EOS\nbody # keep\n\nEOS\nputs x\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x = \"keep # this\"\ny = <<~EOS\nbody # keep\n\nEOS\nputs x\n"
    );
}

#[test]
fn code_ada_dash_comments() {
    // .adb infers ada: `--` comments are dropped string-aware.
    let path = std::env::temp_dir().join("clsaver-ada-test.adb");
    std::fs::write(
        &path,
        "-- comment\nS : String := \"keep -- this\"; -- tail\nC : Character := '-';\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "S : String := \"keep -- this\";\nC : Character := '-';\n"
    );
}

#[test]
fn code_lisp_semicolon_comments() {
    // .scm infers scheme: `;` comments are dropped string-aware.
    let path = std::env::temp_dir().join("clsaver-lisp-test.scm");
    std::fs::write(
        &path,
        "; comment\n(define s \"keep ; this\") ; tail\n(define c #\\;)\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "(define s \"keep ; this\")\n(define c #\\;)\n"
    );
}

#[test]
fn code_pascal_brace_comments() {
    // .pas infers pascal: `{ }`/`(* *)` comments are dropped
    // string-aware, directives kept.
    let path = std::env::temp_dir().join("clsaver-pascal-test.pas");
    std::fs::write(
        &path,
        "{ comment }\nprogram Demo; { trailing }\nvar s: string = 'keep { this }';\nbegin writeln(s); (* tail *) end.\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "program Demo;\nvar s: string = 'keep { this }';\nbegin writeln(s);  end.\n"
    );
}

#[test]
fn code_fortran_bang_comments() {
    // .f90 infers fortran: `!` comments are dropped string-aware.
    let path = std::env::temp_dir().join("clsaver-fortran-test.f90");
    std::fs::write(
        &path,
        "! comment\nprogram demo ! tail\n  print *, \"keep ! this\"\nend program demo\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "program demo\n  print *, \"keep ! this\"\nend program demo\n"
    );
}

#[test]
fn code_matlab_percent_comments() {
    // --lang matlab: % comments are dropped string-aware (.m is
    // not inferred, it is also Objective-C).
    let out = run(
        &["code", "--lang", "matlab"],
        b"% comment\nx = 1; % tail\ns = 'keep % this';\ny = a' % tail\n%{\nblock\n%}\nw = 2;\n",
    );
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x = 1;\ns = 'keep % this';\ny = a'\nw = 2;\n"
    );
}

#[test]
fn code_octave_hash_and_percent_comments() {
    // --lang octave: % and # comments are dropped string-aware
    // (.m is not inferred, it is also MATLAB/Objective-C).
    let out = run(
        &["code", "--lang", "octave"],
        b"# comment\nx = 1; # tail\ny = 2; % tail\ns = \"keep # % this\"; # tail\n#{\nblock\n#}\nz = 3;\n",
    );
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x = 1;\ny = 2;\ns = \"keep # % this\";\nz = 3;\n"
    );
}

#[test]
fn code_vhdl_comments_inferred_from_extension() {
    // .vhd infers VHDL: -- and /* */ comments dropped, markers
    // in strings kept.
    let path = std::env::temp_dir().join("clsaver-vhdl-test.vhd");
    std::fs::write(
        &path,
        "-- comment\nsignal a : bit; -- tail\nsignal s : string := \"keep -- this\";\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "signal a : bit;\nsignal s : string := \"keep -- this\";\n"
    );
}

#[test]
fn code_vim_comments_inferred_from_extension() {
    // .vim infers Vimscript: `"` comments dropped, strings and
    // mapping right-hand sides kept.
    let path = std::env::temp_dir().join("clsaver-vim-test.vim");
    std::fs::write(
        &path,
        "\" comment\nset number \" tail\nlet g:x = \"keep \\\" this\" \" tail\nnnoremap <leader>y \"+y\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "set number\nlet g:x = \"keep \\\" this\"\nnnoremap <leader>y \"+y\n"
    );
}

#[test]
fn code_cobol_comments_inferred_from_extension() {
    // .cbl infers COBOL: floating and column-7 comments
    // dropped, markers in literals kept.
    let path = std::env::temp_dir().join("clsaver-cobol-test.cbl");
    std::fs::write(
        &path,
        "       IDENTIFICATION DIVISION.\n      * fixed comment\n       PROGRAM-ID. DEMO. *> floating\n           DISPLAY \"keep *> this\". *> tail\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. DEMO.\n           DISPLAY \"keep *> this\".\n"
    );
}

#[test]
fn code_abap_comments_inferred_from_extension() {
    // .abap infers ABAP: column-1 `*` and `"` comments
    // dropped, markers in literals/templates kept.
    let path = std::env::temp_dir().join("clsaver-abap-test.abap");
    std::fs::write(
        &path,
        "* header\nREPORT zdemo. \" tail\nDATA(lv) = |keep \" this|. \" tail\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "REPORT zdemo.\nDATA(lv) = |keep \" this|.\n"
    );
}

#[test]
fn code_smalltalk_comments_inferred_from_extension() {
    // .st infers Smalltalk: `"..."` comments dropped, markers
    // in strings and $x char literals kept.
    let path = std::env::temp_dir().join("clsaver-smalltalk-test.st");
    std::fs::write(
        &path,
        "\"header\"\nx := 'keep \" this'. \"tail\"\nTranscript show: $\". \"tail\"\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x := 'keep \" this'.\nTranscript show: $\".\n"
    );
}

#[test]
fn code_forth_comments_inferred_from_extension() {
    // .fth infers Forth: `\` and `( ... )` comments dropped,
    // markers in ." strings and CHAR literals kept.
    let path = std::env::temp_dir().join("clsaver-forth-test.fth");
    std::fs::write(
        &path,
        "\\ header\n: SQ ( n -- n2 ) DUP * ; \\ tail\n: HI .\" keep \\ ( x ) \" ;\nCHAR ( EMIT\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        ": SQ DUP * ;\n: HI .\" keep \\ ( x ) \" ;\nCHAR ( EMIT\n"
    );
}

#[test]
fn code_tex_percent_comments_inferred_from_extension() {
    // .tex infers LaTeX: % comments dropped, \% kept, blank
    // line (paragraph break) preserved.
    let path = std::env::temp_dir().join("clsaver-tex-test.tex");
    std::fs::write(&path, "% comment\nHello 50\\% off % tail\n\nNew para.\n").unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Hello 50\\% off\n\nNew para.\n"
    );
}

#[test]
fn code_j_comments_inferred_from_extension() {
    // .ijs infers J: NB. comments dropped, markers in
    // strings and noun bodies kept.
    let path = std::env::temp_dir().join("clsaver-j-test.ijs");
    std::fs::write(
        &path,
        "NB. comment\nx =: 1 NB. tail\ns =: 'keep NB. this' NB. tail\nnote =: 0 : 0\nkeep NB. this\n)\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x =: 1\ns =: 'keep NB. this'\nnote =: 0 : 0\nkeep NB. this\n)\n"
    );
}

#[test]
fn code_bqn_comments_inferred_from_extension() {
    // .bqn infers BQN: `#` comments dropped, markers in
    // strings and character literals kept.
    let path = std::env::temp_dir().join("clsaver-bqn-test.bqn");
    std::fs::write(
        &path,
        "# header\nAvg ← {(+´𝕩)÷≠𝕩} # mean\ns ← \"keep # this\" # tail\nc ← '#' # hash\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Avg ← {(+´𝕩)÷≠𝕩}\ns ← \"keep # this\"\nc ← '#'\n"
    );
}

#[test]
fn code_q_comments_inferred_from_extension() {
    // .q infers q: `/` comments after a blank dropped,
    // glued over iterator and string markers kept.
    let path = std::env::temp_dir().join("clsaver-q-test.q");
    std::fs::write(
        &path,
        "/ header\nx:1 2 3 / trailing\nt:\"keep / this\" / tail\nu:+/x\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x:1 2 3\nt:\"keep / this\"\nu:+/x\n"
    );
}

#[test]
fn code_awk_comments_inferred_from_extension() {
    // .awk infers AWK: `#` comments dropped, markers in
    // strings/regexes and division kept.
    let path = std::env::temp_dir().join("clsaver-awk-test.awk");
    std::fs::write(
        &path,
        "# header\nBEGIN { s = \"keep # this\" } # tail\n/x#y/ { r = a / b } # match\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "BEGIN { s = \"keep # this\" }\n/x#y/ { r = a / b }\n"
    );
}

#[test]
fn code_apl_comments_inferred_from_extension() {
    // .apl infers APL: `⍝` comments dropped, markers in
    // '...' character vectors kept.
    let path = std::env::temp_dir().join("clsaver-apl-test.apl");
    std::fs::write(
        &path,
        "⍝ header\navg←{(+/⍵)÷≢⍵} ⍝ mean\ns←'keep ⍝ this' ⍝ tail\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "avg←{(+/⍵)÷≢⍵}\ns←'keep ⍝ this'\n"
    );
}

#[test]
fn code_sas_comments_inferred_from_extension() {
    // .sas infers SAS: `* ... ;` statement comments dropped,
    // multiplication and markers in strings kept.
    let path = std::env::temp_dir().join("clsaver-sas-test.sas");
    std::fs::write(
        &path,
        "* header ;\ndata x; z = a * b; * note ;\ntitle \"keep * this ;\";\nrun;\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "data x; z = a * b;\ntitle \"keep * this ;\";\nrun;\n"
    );
}

#[test]
fn code_stata_comments_inferred_from_extension() {
    // .do infers Stata: leading-`*` line comments dropped,
    // multiplication and markers in strings kept.
    let path = std::env::temp_dir().join("clsaver-stata-test.do");
    std::fs::write(
        &path,
        "* header\nuse auto, clear // open\ngen x = a * b\nlabel var x \"* keep // this\"\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "use auto, clear\ngen x = a * b\nlabel var x \"* keep // this\"\n"
    );
}

#[test]
fn code_icon_comments_inferred_from_extension() {
    // .icn infers Icon: `#` comments dropped, markers in
    // strings and cset literals kept.
    let path = std::env::temp_dir().join("clsaver-icon-test.icn");
    std::fs::write(
        &path,
        "# header\nprocedure main() # entry\n  write(\"keep # this\") # greet\n  x := '#' # cset\nend\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "procedure main()\n  write(\"keep # this\")\n  x := '#'\nend\n"
    );
}

#[test]
fn code_snobol_comments_inferred_from_extension() {
    // .sno infers SNOBOL: column-1 `*` and `;*` comments
    // dropped, markers in strings kept.
    let path = std::env::temp_dir().join("clsaver-snobol-test.sno");
    std::fs::write(
        &path,
        "* header\n        OUTPUT = \"keep ;* this\" ;* greet\n        X = A * B\nEND\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "        OUTPUT = \"keep ;* this\"\n        X = A * B\nEND\n"
    );
}

#[test]
fn code_mumps_comments_inferred_from_extension() {
    // .mumps infers MUMPS: `;` comments dropped, markers
    // in strings kept. (.m is not inferred; ambiguous.)
    let path = std::env::temp_dir().join("clsaver-mumps-test.mumps");
    std::fs::write(&path, "; header\n SET X=\"keep ; this\" ; greet\n QUIT\n").unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        " SET X=\"keep ; this\"\n QUIT\n"
    );
}

#[test]
fn code_basic_comments_inferred_from_extension() {
    // .bas infers BASIC: `REM`/`'` comments dropped, markers
    // in strings kept.
    let path = std::env::temp_dir().join("clsaver-basic-test.bas");
    std::fs::write(
        &path,
        "10 REM header\n20 PRINT \"keep REM ' this\" ' greet\n30 END\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "10\n20 PRINT \"keep REM ' this\"\n30 END\n"
    );
}

#[test]
fn code_algol_comments_inferred_from_extension() {
    // .alg infers ALGOL 60: `comment ... ;` and the
    // `end <text>;` comment dropped, markers in strings
    // kept.
    let path = std::env::temp_dir().join("clsaver-algol-test.alg");
    std::fs::write(
        &path,
        "begin comment header;\n print(`keep comment ; this')\nend program;\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "begin\n print(`keep comment ; this')\nend\n"
    );
}

#[test]
fn code_modula_comments_inferred_from_extension() {
    // .mod infers Modula-2: nested `(* ... *)` dropped,
    // markers in strings kept.
    let path = std::env::temp_dir().join("clsaver-modula-test.mod");
    std::fs::write(
        &path,
        "MODULE M; (* outer (* inner *) still *)\nBEGIN WriteString(\"keep (* this *)\") END M.\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "MODULE M;\nBEGIN WriteString(\"keep (* this *)\") END M.\n"
    );
}

#[test]
fn code_eiffel_comments_inferred_from_extension() {
    // .e infers Eiffel: `--` comments dropped, markers in
    // strings kept.
    let path = std::env::temp_dir().join("clsaver-eiffel-test.e");
    std::fs::write(
        &path,
        "class HELLO -- greeting\nfeature make do print (\"keep -- this\") end -- done\nend\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "class HELLO\nfeature make do print (\"keep -- this\") end\nend\n"
    );
}

#[test]
fn code_simula_comments_inferred_from_extension() {
    // .sim infers Simula: `comment ... ;` and `! ... ;`
    // dropped, markers in strings kept.
    let path = std::env::temp_dir().join("clsaver-simula-test.sim");
    std::fs::write(
        &path,
        "begin comment header; ! note; OutText(\"keep ! this;\") end program;\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "begin OutText(\"keep ! this;\") end\n"
    );
}

#[test]
fn code_turing_comments_inferred_from_extension() {
    // .tu infers Turing: `%` comments dropped, markers
    // in strings kept.
    let path = std::env::temp_dir().join("clsaver-turing-test.tu");
    std::fs::write(
        &path,
        "% header\nvar x : int := 5 % set x\nput \"100% sure\"\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "var x : int := 5\nput \"100% sure\"\n"
    );
}

#[test]
fn code_factor_comments_inferred_from_extension() {
    // .factor infers Factor: `!` comments dropped, markers
    // in strings kept.
    let path = std::env::temp_dir().join("clsaver-factor-test.factor");
    std::fs::write(
        &path,
        "! header\n: sq ( x -- y ) dup * ; ! square\n\"keep ! this\" print\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        ": sq ( x -- y ) dup * ;\n\"keep ! this\" print\n"
    );
}

#[test]
fn code_rebol_comments_inferred_from_extension() {
    // .red infers Rebol/Red: `;` comments dropped,
    // markers in strings kept.
    let path = std::env::temp_dir().join("clsaver-rebol-test.red");
    std::fs::write(
        &path,
        "; header\nprint \"keep ; this\" ; tail\nmsg: {brace ; keep} print msg\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "print \"keep ; this\"\nmsg: {brace ; keep} print msg\n"
    );
}

#[test]
fn code_io_comments_inferred_from_extension() {
    // .io infers Io: `#` comments dropped, markers in
    // strings kept.
    let path = std::env::temp_dir().join("clsaver-io-test.io");
    std::fs::write(&path, "# header\nx := \"# keep\" # tail\n").unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "x := \"# keep\"\n");
}

#[test]
fn code_self_comments_inferred_from_extension() {
    // .self infers Self: `"..."` comments dropped,
    // markers in strings kept.
    let path = std::env::temp_dir().join("clsaver-self-test.self");
    std::fs::write(&path, "\"header\"\n(| x = 'keep \" this'. |) \"tail\"\n").unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "(| x = 'keep \" this'. |)\n"
    );
}

#[test]
fn code_oz_comments_inferred_from_extension() {
    // .oz infers Oz: `%` comments dropped, markers in
    // strings kept.
    let path = std::env::temp_dir().join("clsaver-oz-test.oz");
    std::fs::write(&path, "% header\ndeclare X = \"100% keep\" % tail\n").unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "declare X = \"100% keep\"\n"
    );
}

#[test]
fn code_newspeak_comments_inferred_from_extension() {
    let path = std::env::temp_dir().join("clsaver-newspeak-test.ns");
    std::fs::write(&path, "(* header *)\nx ::= 'keep (* this *)'. (* tail *)\n").unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x ::= 'keep (* this *)'.\n"
    );
}

#[test]
fn code_agda_comments_inferred_from_extension() {
    // .agda infers Agda: `--` and `{- -}` comments
    // dropped, pragmas and string markers kept.
    let path = std::env::temp_dir().join("clsaver-agda-test.agda");
    std::fs::write(
        &path,
        "{-# OPTIONS --guardedness #-}\n-- header\nx = \"-- keep\" -- tail\n{- block -} y = 1\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "{-# OPTIONS --guardedness #-}\nx = \"-- keep\"\ny = 1\n"
    );
}

#[test]
fn code_idris_comments_inferred_from_extension() {
    // .idr infers Idris: `|||`, `--` and `{- -}` comments
    // dropped, `%` directives and string markers kept.
    let path = std::env::temp_dir().join("clsaver-idris-test.idr");
    std::fs::write(
        &path,
        "||| Doc\n%default total\n-- header\nx = \"-- keep\" -- tail\n{- block -} y = 1\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "%default total\nx = \"-- keep\"\ny = 1\n"
    );
}

#[test]
fn code_purescript_comments_inferred_from_extension() {
    // .purs infers PureScript: `--`/`{- -}` comments
    // dropped, string markers kept.
    let path = std::env::temp_dir().join("clsaver-purescript-test.purs");
    std::fs::write(
        &path,
        "-- header\nx = \"-- keep\" -- tail\n{- block -} y = 1\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x = \"-- keep\"\ny = 1\n"
    );
}

#[test]
fn code_lean_comments_inferred_from_extension() {
    // .lean infers Lean: `--`/`/- -/` comments dropped,
    // string markers kept.
    let path = std::env::temp_dir().join("clsaver-lean-test.lean");
    std::fs::write(
        &path,
        "-- header\ndef s := \"-- keep\" -- tail\n/- block -/ def y := 1\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "def s := \"-- keep\"\ndef y := 1\n"
    );
}

#[test]
fn code_coq_comments_via_lang_flag() {
    // .v is also Verilog, so Coq is selected with
    // --lang coq: nested `(* ... *)` comments dropped,
    // string markers kept.
    let path = std::env::temp_dir().join("clsaver-coq-test.v");
    std::fs::write(
        &path,
        "(* header *)\nDefinition s := \"(* keep *)\". (* tail *)\n(* block *) Definition y := 1.\n",
    )
    .unwrap();
    let out = run(&["code", "--lang", "coq", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Definition s := \"(* keep *)\".\nDefinition y := 1.\n"
    );
}

#[test]
fn code_isabelle_comments_inferred_from_extension() {
    // .thy infers Isabelle: nested `(* ... *)` comments
    // dropped, cartouche markers kept.
    let path = std::env::temp_dir().join("clsaver-isabelle-test.thy");
    std::fs::write(
        &path,
        "(* header *)\ntheory Demo imports Main begin\ntext \\<open>(* keep *)\\<close> (* tail *)\nend\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "theory Demo imports Main begin\ntext \\<open>(* keep *)\\<close>\nend\n"
    );
}

#[test]
fn code_sml_comments_inferred_from_extension() {
    // .sml infers Standard ML: nested `(* ... *)`
    // comments dropped, string markers kept.
    let path = std::env::temp_dir().join("clsaver-sml-test.sml");
    std::fs::write(
        &path,
        "(* header *)\nfun inc x = x + 1 (* tail *)\nval s = \"(* keep *)\" (* tail *)\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "fun inc x = x + 1\nval s = \"(* keep *)\"\n"
    );
}

#[test]
fn code_roc_comments_inferred_from_extension() {
    // .roc infers Roc: `#`/`##` comments dropped,
    // string markers kept.
    let path = std::env::temp_dir().join("clsaver-roc-test.roc");
    std::fs::write(
        &path,
        "## Doc\n# header\nx = \"# keep\" # tail\ny = 1 # one\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "x = \"# keep\"\ny = 1\n"
    );
}

#[test]
fn code_zig_comments_inferred_from_extension() {
    // .zig infers Zig: `//` comments dropped, `\\`
    // multiline-string lines kept verbatim.
    let path = std::env::temp_dir().join("clsaver-zig-test.zig");
    std::fs::write(
        &path,
        "// header\nconst s = \"// keep\"; // tail\nconst m =\n    \\\\keep // this\n    ;\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "const s = \"// keep\";\nconst m =\n    \\\\keep // this\n    ;\n"
    );
}

#[test]
fn code_tcl_comments_inferred_from_extension() {
    // .tcl infers Tcl: `#` comments strip only where a
    // command is expected; a `#` argument stays.
    let path = std::env::temp_dir().join("clsaver-tcl-test.tcl");
    std::fs::write(
        &path,
        "# header\nset a 1 ;# tail\nset b \"# keep\"\nset c foo # not a comment\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "set a 1 ;\nset b \"# keep\"\nset c foo # not a comment\n"
    );
}

#[test]
fn code_batch_comments_inferred_from_extension() {
    // .bat infers Batch: `REM`/`::` comments dropped,
    // `echo` text and real labels kept.
    let path = std::env::temp_dir().join("clsaver-batch-test.bat");
    std::fs::write(
        &path,
        "@echo off\nREM header\n:: note\necho REM keep\n:done\nset X=1 & REM tail\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "@echo off\necho REM keep\n:done\nset X=1\n"
    );
}

#[test]
fn code_applescript_comments_inferred_from_extension() {
    // .applescript infers AppleScript: `--`/`#`/`(* *)`
    // comments dropped, markers in strings kept.
    let path = std::env::temp_dir().join("clsaver-applescript-test.applescript");
    std::fs::write(
        &path,
        "-- header\nset x to 1 -- tail\nset s to \"-- keep\" # tail\n(* block *) set y to 2\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "set x to 1\nset s to \"-- keep\"\nset y to 2\n"
    );
}

#[test]
fn code_nix_comments_inferred_from_extension() {
    // .nix infers Nix: `#`/`/* */` comments dropped,
    // markers in strings and path literals kept.
    let path = std::env::temp_dir().join("clsaver-nix-test.nix");
    std::fs::write(
        &path,
        "# header\n{ pkgs }: # tail\nlet s = \"# keep\"; p = ./foo.nix; /* block */ x = 1; in x\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "{ pkgs }:\nlet s = \"# keep\"; p = ./foo.nix;  x = 1; in x\n"
    );
}

#[test]
fn code_jinja_comments_inferred_from_extension() {
    // .j2 infers Jinja: `{# #}` comments dropped, markers
    // in tag strings kept.
    let path = std::env::temp_dir().join("clsaver-jinja-test.j2");
    std::fs::write(
        &path,
        "{# header #}\n<h1>{{ title }}</h1> {# tail #}\n{% set x = \"{# keep\" %}\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<h1>{{ title }}</h1>\n{% set x = \"{# keep\" %}\n"
    );
}

#[test]
fn code_gdscript_comments_inferred_from_extension() {
    // .gd infers GDScript: `#`/`##` comments dropped,
    // markers in strings kept.
    let path = std::env::temp_dir().join("clsaver-gdscript-test.gd");
    std::fs::write(
        &path,
        "## doc\nextends Node # base\nvar s = \"# keep\" # tail\n@export var hp := 10 # health\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "extends Node\nvar s = \"# keep\"\n@export var hp := 10\n"
    );
}

#[test]
fn code_handlebars_comments_inferred_from_extension() {
    // .hbs infers Handlebars: `{{!-- --}}` / `{{! }}`
    // comments dropped, markers in tag strings kept.
    let path = std::env::temp_dir().join("clsaver-handlebars-test.hbs");
    std::fs::write(
        &path,
        "{{!-- header --}}\n<h1>{{title}}</h1> {{! tail }}\n{{helper arg=\"{{! keep}}\"}}\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<h1>{{title}}</h1>\n{{helper arg=\"{{! keep}}\"}}\n"
    );
}

#[test]
fn code_blade_comments_inferred_from_extension() {
    // .blade.php infers Blade: `{{-- --}}` comments
    // dropped, markers in echo strings kept.
    let path = std::env::temp_dir().join("clsaver-blade-test.blade.php");
    std::fs::write(
        &path,
        "{{-- header --}}\n<h1>{{ $title }}</h1> {{-- tail --}}\n<p>{{ '--}} keep' }}</p>\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<h1>{{ $title }}</h1>\n<p>{{ '--}} keep' }}</p>\n"
    );
}

#[test]
fn code_ejs_comments_inferred_from_extension() {
    // .ejs infers EJS: `<%# %>` comments dropped,
    // markers in tag strings kept.
    let path = std::env::temp_dir().join("clsaver-ejs-test.ejs");
    std::fs::write(
        &path,
        "<%# header %>\n<h1><%= title %></h1> <%# tail %>\n<p><%= \"<%# keep\" %></p>\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<h1><%= title %></h1>\n<p><%= \"<%# keep\" %></p>\n"
    );
}

#[test]
fn code_freemarker_comments_inferred_from_extension() {
    // .ftl infers FreeMarker: `<#-- -->` comments
    // dropped, markers in interpolation strings kept.
    let path = std::env::temp_dir().join("clsaver-freemarker-test.ftl");
    std::fs::write(
        &path,
        "<#-- header -->\n<h1>${title}</h1> <#-- tail -->\n<p>${\"<#-- keep\"}</p>\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<h1>${title}</h1>\n<p>${\"<#-- keep\"}</p>\n"
    );
}

#[test]
fn code_smarty_comments_inferred_from_extension() {
    // .tpl infers Smarty: `{* *}` comments dropped,
    // markers in tag strings kept.
    let path = std::env::temp_dir().join("clsaver-smarty-test.tpl");
    std::fs::write(
        &path,
        "{* header *}\n<h1>{$title}</h1> {* tail *}\n<p>{\"{* keep *}\"}</p>\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<h1>{$title}</h1>\n<p>{\"{* keep *}\"}</p>\n"
    );
}

#[test]
fn code_jsp_comments_inferred_from_extension() {
    // .jsp infers JSP: `<%-- --%>` comments dropped,
    // markers in scriptlet strings kept.
    let path = std::env::temp_dir().join("clsaver-jsp-test.jsp");
    std::fs::write(
        &path,
        "<%-- header --%>\n<h1><%= title %></h1> <%-- tail --%>\n<p><%= \"<%-- keep\" %></p>\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<h1><%= title %></h1>\n<p><%= \"<%-- keep\" %></p>\n"
    );
}

#[test]
fn code_erb_comments_inferred_from_extension() {
    // .erb infers ERB: `<%# %>` comments dropped,
    // markers in Ruby tag strings kept.
    let path = std::env::temp_dir().join("clsaver-erb-test.erb");
    std::fs::write(
        &path,
        "<%# header %>\n<h1><%= title %></h1> <%# tail %>\n<p><%= \"<%# keep\" %></p>\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<h1><%= title %></h1>\n<p><%= \"<%# keep\" %></p>\n"
    );
}

#[test]
fn code_twig_comments_inferred_from_extension() {
    // .twig (incl. .html.twig) infers Twig: `{# #}`
    // comments dropped, markers in tag strings and
    // verbatim bodies kept.
    let path = std::env::temp_dir().join("clsaver-twig-test.html.twig");
    std::fs::write(
        &path,
        "{# header #}\n<h1>{{ title }}</h1> {# tail #}\n<p>{{ \"{# keep\" }}</p>\n{% verbatim %}{# keep #}{% endverbatim %}\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<h1>{{ title }}</h1>\n<p>{{ \"{# keep\" }}</p>\n{% verbatim %}{# keep #}{% endverbatim %}\n"
    );
}

#[test]
fn code_razor_comments_inferred_from_extension() {
    // .cshtml / .razor infer Razor: `@* *@` comments
    // dropped, markers in C# strings and `@@` kept.
    for name in ["clsaver-razor-test.cshtml", "clsaver-razor-test.razor"] {
        let path = std::env::temp_dir().join(name);
        std::fs::write(
            &path,
            "@* header *@\n<h1>@Model.Title</h1> @* tail *@\n<p>@@home</p>\n@{ var s = \"@* keep *@\"; }\n",
        )
        .unwrap();
        let out = run(&["code", path.to_str().unwrap()], b"");
        let _ = std::fs::remove_file(&path);
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "<h1>@Model.Title</h1>\n<p>@@home</p>\n@{ var s = \"@* keep *@\"; }\n"
        );
    }
}

#[test]
fn code_velocity_comments_inferred_from_extension() {
    // .vm / .vtl infer Velocity: `##` / `#* *#` comments
    // dropped, markers in directive strings and unparsed
    // bodies kept.
    for name in ["clsaver-velocity-test.vm", "clsaver-velocity-test.vtl"] {
        let path = std::env::temp_dir().join(name);
        std::fs::write(
            &path,
            "## header\n<h1>$title</h1> ## tail\n#set($x = \"## keep\")\n#[[ ## keep ]]#\n",
        )
        .unwrap();
        let out = run(&["code", path.to_str().unwrap()], b"");
        let _ = std::fs::remove_file(&path);
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "<h1>$title</h1>\n#set($x = \"## keep\")\n#[[ ## keep ]]#\n"
        );
    }
}

#[test]
fn code_nunjucks_comments_inferred_from_extension() {
    // .njk infers Nunjucks: `{# #}` comments dropped,
    // markers in tag strings and raw bodies kept.
    let path = std::env::temp_dir().join("clsaver-nunjucks-test.njk");
    std::fs::write(
        &path,
        "{# header #}\n<h1>{{ title }}</h1> {# tail #}\n{% set x = \"{# keep\" %}\n{% raw %}{# keep #}{% endraw %}\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<h1>{{ title }}</h1>\n{% set x = \"{# keep\" %}\n{% raw %}{# keep #}{% endraw %}\n"
    );
}

#[test]
fn code_pebble_comments_inferred_from_extension() {
    // .peb infers Pebble: `{# #}` comments dropped,
    // markers in tag strings and verbatim bodies kept.
    let path = std::env::temp_dir().join("clsaver-pebble-test.peb");
    std::fs::write(
        &path,
        "{# header #}\n<h1>{{ title }}</h1> {# tail #}\n<p>{{ \"{# keep\" }}</p>\n{% verbatim %}{# keep #}{% endverbatim %}\n",
    )
    .unwrap();
    let out = run(&["code", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "<h1>{{ title }}</h1>\n<p>{{ \"{# keep\" }}</p>\n{% verbatim %}{# keep #}{% endverbatim %}\n"
    );
}
