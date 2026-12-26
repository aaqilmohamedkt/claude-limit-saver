//! clsaver — Claude Limit Saver CLI (v0.2).
//! Local only: no network, no account, no telemetry.

use claude_limit_saver::*;
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{exit, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

fn print_help() {
    println!(
        "clsaver — make your Claude usage limit last longer (v0.2)\n\
         \n\
         USAGE:\n\
         \x20 clsaver compress  [file] [--mode safe|aggressive] [--copy] [-o out]\n\
         \x20 clsaver code      [file] [--lang rust]      Minify code (comments/blanks, strings kept)\n\
         \x20 clsaver logs      [file]                    Deduplicate logs/errors [xN]\n\
         \x20 clsaver json      [file] [--mode aggressive] Compact JSON (aggressive prunes null/empty)\n\
         \x20 clsaver diff      <old> <new>               Diff-only context for follow-ups\n\
         \x20 clsaver cache     [file]                    Prompt-cache structure: stable prefix first\n\
         \x20 clsaver estimate  [file] [--model sonnet] [--transcript]  Estimate tokens; --transcript = Claude Code JSONL per-turn report\n\
         \x20 clsaver analyze   [file] [--json]           Safe vs aggressive savings + warnings\n\
         \x20 clsaver summarize [file]                    Smart brief: decisions/files/errors/next steps\n\
         \x20 clsaver chunk     [file] [--max-tokens N]   Split huge paste into safe chunks\n\
         \x20 clsaver benchmark [file]                    Savings benchmark (built-in samples or file)\n\
         \x20 clsaver watch     <file> [-o out] [--mode aggressive]  Re-compress on every save\n\
         \x20 clsaver config    init|show                 .clsaver.toml defaults (mode/model/max_tokens/copy)\n\
         \x20 clsaver budget show|record <tokens>|reset [--model haiku|sonnet|opus] [--limit N]\n\
         \n\
         Input: file, stdin pipe, or --clipboard. Output: stdout, -o file, or --copy to clipboard.\n\
         Examples:\n\
         \x20 clsaver compress prompt.txt --mode aggressive --copy\n\
         \x20 cat big.log | clsaver logs\n\
         \x20 clsaver diff old.rs new.rs | clsaver estimate\n\
         \x20 clsaver watch context.md -o context.min.md --mode aggressive"
    );
}

const VALUE_FLAGS: &[&str] = &[
    "-o",
    "--mode",
    "--lang",
    "--max-tokens",
    "--limit",
    "--file",
    "--model",
    "--config",
    "--interval-ms",
    "--max-runs",
];
const BOOL_FLAGS: &[&str] = &[
    "--copy",
    "--clipboard",
    "--auto",
    "--json",
    "--transcript",
    "--help",
    "-h",
    "--version",
    "-V",
];

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    // Both `--flag value` and `--flag=value` forms.
    for (i, a) in args.iter().enumerate() {
        if a == flag {
            return args.get(i + 1).cloned();
        }
        if let Some(v) = a.strip_prefix(flag).and_then(|r| r.strip_prefix('=')) {
            return Some(v.to_string());
        }
    }
    None
}
fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter()
        .any(|a| a == flag || a.starts_with(&format!("{flag}=")))
}

/// Unknown flags, missing values and `--bool=value` used to be silently
/// ignored, so a typo ran the command with defaults and exit 0.
fn validate_args(args: &[String]) {
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "-" || !a.starts_with('-') {
            i += 1;
            continue;
        }
        let (name, attached) = match a.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (a.as_str(), None),
        };
        if VALUE_FLAGS.contains(&name) {
            if attached.is_none() {
                if i + 1 >= args.len() {
                    eprintln!("clsaver: invalid {name}: missing value");
                    exit(1);
                }
                i += 1; // skip the value
            }
        } else if BOOL_FLAGS.contains(&name) {
            if attached.is_some() {
                eprintln!("clsaver: invalid {name}: takes no value");
                exit(1);
            }
        } else {
            eprintln!("clsaver: unknown flag '{name}' (see clsaver --help)");
            exit(1);
        }
        i += 1;
    }
}

/// Numeric flags must be positive integers; `bogus`/`0` used to fall
/// back to defaults (or a 0-token chunk size) with exit 0.
fn usize_flag(args: &[String], flag: &str) -> Option<usize> {
    let raw = flag_value(args, flag)?;
    match raw.parse::<usize>() {
        Ok(n) if n > 0 => Some(n),
        _ => {
            eprintln!("clsaver: invalid {flag} '{raw}' (expected a positive number)");
            exit(1);
        }
    }
}
fn positionals(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if VALUE_FLAGS.contains(&args[i].as_str()) {
            i += 2;
        } else if args[i].starts_with('-') && args[i] != "-" {
            i += 1;
        } else {
            out.push(args[i].clone());
            i += 1;
        }
    }
    out
}

/// Extra positional arguments used to be silently dropped: e.g.
/// `clsaver compress a.txt b.txt` compressed only a.txt and exited 0,
/// so a user could paste the result believing both files were included.
fn validate_positionals(command: &str, args: &[String]) {
    let pos = positionals(args);
    let max = match command {
        "diff" => 2,
        "budget" => {
            if pos.first().map(|a| a.as_str()) == Some("record") {
                2
            } else {
                1
            }
        }
        "compress" | "code" | "logs" | "json" | "cache" | "estimate" | "analyze" | "summarize"
        | "chunk" | "benchmark" | "bench" | "watch" | "config" => 1,
        "help" | "--help" | "-h" | "--version" | "-V" | "version" => 0,
        _ => return, // unknown command: dispatch reports it
    };
    if pos.len() > max {
        eprintln!(
            "clsaver: unexpected extra argument '{}' for '{command}' (see clsaver --help)",
            pos[max]
        );
        exit(1);
    }
    // A file argument plus --clipboard is ambiguous: clipboard used to
    // silently win and the named file was never read.
    if max == 1 && command != "config" && has_flag(args, "--clipboard") && !pos.is_empty() {
        eprintln!("clsaver: give either a file or --clipboard, not both");
        exit(1);
    }
}

/// Flags that are valid for some other command used to be silently
/// ignored here: `estimate --json` printed the human report,
/// `compress --max-tokens 1` did not chunk, `benchmark --clipboard`
/// benchmarked the built-in samples, all with exit 0. Reject any
/// flag the command does not actually honour.
fn validate_command_flags(command: &str, args: &[String]) {
    const IO: &[&str] = &["-o", "--copy", "--clipboard", "--config"];
    const OUT: &[&str] = &["-o", "--copy", "--config"];
    let config_init =
        command == "config" && positionals(args).first().map(|a| a.as_str()) == Some("init");
    let mut allowed: Vec<&str> = match command {
        "compress" => [IO, &["--mode", "--auto"]].concat(),
        "code" => [IO, &["--lang"]].concat(),
        "logs" | "cache" | "summarize" => IO.to_vec(),
        "json" => [IO, &["--mode"]].concat(),
        "diff" | "benchmark" | "bench" => OUT.to_vec(),
        "estimate" => [IO, &["--model", "--transcript"]].concat(),
        "analyze" => [IO, &["--json"]].concat(),
        "chunk" => [IO, &["--max-tokens"]].concat(),
        "watch" => [OUT, &["--mode", "--interval-ms", "--max-runs"]].concat(),
        "config" if config_init => vec!["--config"],
        "config" => OUT.to_vec(),
        "budget" => [OUT, &["--model", "--limit", "--file"]].concat(),
        _ => return, // help/version/unknown: dispatch reports it
    };
    allowed.extend(["--help", "-h", "--version", "-V"]);
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "-" || !a.starts_with('-') {
            i += 1;
            continue;
        }
        let name = a.split_once('=').map(|(n, _)| n).unwrap_or(a.as_str());
        if !allowed.contains(&name) {
            eprintln!("clsaver: flag '{name}' does not apply to '{command}' (see clsaver --help)");
            exit(1);
        }
        if VALUE_FLAGS.contains(&name) && !a.contains('=') {
            i += 1; // skip the value
        }
        i += 1;
    }
}

fn load_config(command: &str, args: &[String]) -> Config {
    // Help/version and `config init` (which creates the file) must not
    // require a readable, valid config first.
    let creating =
        command == "config" && positionals(args).first().map(|a| a.as_str()) == Some("init");
    if creating
        || matches!(
            command,
            "help" | "--help" | "-h" | "--version" | "-V" | "version"
        )
    {
        return Config::default();
    }
    // An explicit --config that is missing/unreadable, or any config
    // file that is present but invalid, used to be silently ignored
    // and the command ran with defaults and exit 0. Only a missing
    // default .clsaver.toml means "use defaults".
    let explicit = flag_value(args, "--config");
    let path = explicit
        .clone()
        .unwrap_or_else(|| ".clsaver.toml".to_string());
    match fs::read_to_string(&path) {
        Ok(t) => match Config::try_from_file_text(strip_bom(t).as_str()) {
            Ok(cfg) => cfg,
            Err(e) => {
                eprintln!("clsaver: invalid config {path}: {e}");
                exit(1);
            }
        },
        Err(e) if explicit.is_some() || e.kind() != io::ErrorKind::NotFound => {
            eprintln!("clsaver: cannot read config {path}: {e}");
            exit(1);
        }
        Err(_) => Config::default(),
    }
}
fn mode_of(args: &[String], cfg: &Config) -> Mode {
    // An explicit but unrecognised --mode must fail loudly, not silently
    // fall back to the config default (a typo would otherwise compress
    // in the wrong mode with a success exit code).
    if has_flag(args, "--mode") {
        match flag_value(args, "--mode").and_then(|v| Mode::parse(&v).map(|m| (v, m))) {
            Some((_, m)) => return m,
            None => {
                let given = flag_value(args, "--mode").unwrap_or_default();
                eprintln!("clsaver: invalid --mode '{given}' (expected safe|aggressive)");
                std::process::exit(1);
            }
        }
    }
    cfg.mode
}
fn model_of(args: &[String], cfg: &Config) -> Option<Model> {
    if has_flag(args, "--model") {
        match flag_value(args, "--model").and_then(|v| Model::parse(&v).map(|m| (v, m))) {
            Some((_, m)) => return Some(m),
            None => {
                let given = flag_value(args, "--model").unwrap_or_default();
                eprintln!("clsaver: invalid --model '{given}' (expected haiku|sonnet|opus)");
                std::process::exit(1);
            }
        }
    }
    cfg.model
}

fn clipboard_read() -> Option<String> {
    for (cmd, a) in [
        ("pbpaste", vec![]),
        ("wl-paste", vec![]),
        ("xclip", vec!["-selection", "clipboard", "-o"]),
        ("xsel", vec!["--clipboard", "--output"]),
    ] {
        if let Ok(out) = Command::new(cmd).args(&a).output() {
            if out.status.success() {
                return Some(String::from_utf8_lossy(&out.stdout).into_owned());
            }
        }
    }
    None
}
fn clipboard_write(text: &str) -> bool {
    for (cmd, a) in [
        ("pbcopy", vec![]),
        ("wl-copy", vec![]),
        ("xclip", vec!["-selection", "clipboard"]),
        ("xsel", vec!["--clipboard", "--input"]),
        ("clip.exe", vec![]),
    ] {
        if let Ok(mut child) = Command::new(cmd)
            .args(&a)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().map(|s| s.success()).unwrap_or(false) {
                return true;
            }
        }
    }
    false
}

/// Strip a leading UTF-8 BOM. Windows editors and PowerShell
/// (`Out-File`, `Set-Content`) commonly write one; left in place it
/// made `clsaver json` reject valid JSON, broke the first line of a
/// transcript/config, and leaked into compressed output.
fn strip_bom(text: String) -> String {
    match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => text,
    }
}

fn read_input(args: &[String]) -> String {
    if has_flag(args, "--clipboard") {
        match clipboard_read() {
            Some(t) => return strip_bom(t),
            None => {
                eprintln!("clsaver: no clipboard tool found (pbpaste/wl-paste/xclip/xsel)");
                exit(1);
            }
        }
    }
    let pos = positionals(args);
    match pos.first() {
        Some(path) if path != "-" => match fs::read_to_string(path) {
            Ok(t) => strip_bom(t),
            Err(e) => {
                eprintln!("clsaver: cannot read {}: {}", path, e);
                exit(1);
            }
        },
        _ => {
            let mut buf = String::new();
            if let Err(e) = io::stdin().read_to_string(&mut buf) {
                eprintln!("clsaver: cannot read stdin: {}", e);
                exit(1);
            }
            strip_bom(buf)
        }
    }
}

fn write_output(args: &[String], cfg: &Config, text: &str) {
    // `--copy` (or config copy=true) plus `-o file` used to copy and
    // silently never write the file, exiting 0. Honour both: copy if
    // asked, write if asked, print only when neither delivered.
    let mut delivered = false;
    if has_flag(args, "--copy") || cfg.copy {
        if clipboard_write(text) {
            eprintln!(
                "clsaver: copied to clipboard (~{} tokens)",
                estimate_tokens(text)
            );
            delivered = true;
        } else {
            eprintln!("clsaver: no clipboard tool found");
        }
    }
    if let Some(path) = flag_value(args, "-o") {
        if let Err(e) = fs::write(&path, text) {
            eprintln!("clsaver: cannot write {}: {}", path, e);
            exit(1);
        }
        eprintln!("clsaver: wrote {}", path);
        delivered = true;
    }
    if !delivered {
        print!("{}", text);
        let _ = io::stdout().flush();
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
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
    out
}

fn report_savings(label: &str, before: &str, after: &str) {
    let (b, a) = (estimate_tokens(before), estimate_tokens(after));
    eprintln!(
        "clsaver {}: ~{} -> ~{} tokens (saved ~{}, {:.1}%)",
        label,
        b,
        a,
        b.saturating_sub(a),
        pct_saved(b, a)
    );
}

/// Language for `code`: explicit `--lang` wins; otherwise infer from
/// the file name/extension, then from a shebang. Without this,
/// `clsaver code script.py` treated Python as C-like, kept every `#`
/// comment, and reported 0 saved unless the user knew to pass
/// `--lang python`.
fn lang_of(args: &[String], text: &str) -> String {
    if let Some(lang) = flag_value(args, "--lang") {
        return lang;
    }
    if let Some(path) = positionals(args).first().filter(|p| p.as_str() != "-") {
        let name = Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let by_name = if name.ends_with(".blade.php") {
            Some("blade")
        } else {
            match name.as_str() {
                "dockerfile" => Some("dockerfile"),
                "makefile" | "gnumakefile" => Some("make"),
                ".vimrc" | "vimrc" | "_vimrc" | ".gvimrc" | "gvimrc" => Some("vim"),
                _ => None,
            }
        };
        let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        let by_ext = match ext {
            "py" | "pyi" => Some("python"),
            "rb" => Some("ruby"),
            "sh" | "bash" | "zsh" | "fish" => Some("sh"),
            "yaml" | "yml" => Some("yaml"),
            "toml" => Some("toml"),
            "pl" | "pm" => Some("perl"),
            "r" => Some("r"),
            "ex" | "exs" => Some("elixir"),
            "erl" | "hrl" => Some("erlang"),
            "nim" | "nims" | "nimble" => Some("nim"),
            "d" | "di" => Some("d"),
            "cr" => Some("crystal"),
            "adb" | "ads" => Some("ada"),
            "lisp" | "el" => Some("lisp"),
            "scm" | "rkt" => Some("scheme"),
            "clj" | "cljs" | "cljc" | "edn" => Some("clojure"),
            "pas" | "pp" | "dpr" | "dpk" | "lpr" => Some("pascal"),
            "f90" | "f95" | "f03" | "f08" | "f18" => Some("fortran"),
            "tex" | "sty" | "cls" | "ltx" => Some("latex"),
            "vhd" | "vhdl" => Some("vhdl"),
            "vim" => Some("vim"),
            "cbl" | "cob" | "cpy" | "cobol" => Some("cobol"),
            "abap" => Some("abap"),
            "st" | "gst" => Some("smalltalk"),
            "fth" | "4th" | "forth" | "frt" => Some("forth"),
            "apl" | "dyalog" => Some("apl"),
            "ijs" | "ijt" => Some("j"),
            "bqn" => Some("bqn"),
            "q" => Some("q"),
            "awk" | "gawk" | "mawk" | "nawk" => Some("awk"),
            "icn" => Some("icon"),
            "sno" | "snobol" | "spt" => Some("snobol"),
            "mumps" | "mps" => Some("mumps"),
            "bas" | "vb" | "vbs" | "bi" => Some("basic"),
            "alg" | "algol" | "a60" => Some("algol60"),
            "a68" => Some("algol68"),
            "mod" | "ob2" | "cp" => Some("modula2"),
            "e" => Some("eiffel"),
            "sim" | "simula" => Some("simula"),
            "tu" | "turing" => Some("turing"),
            "factor" => Some("factor"),
            "reb" | "rebol" | "red" | "reds" => Some("rebol"),
            "self" => Some("self"),
            "io" => Some("io"),
            "oz" => Some("oz"),
            "ns" | "newspeak" => Some("newspeak"),
            "agda" => Some("agda"),
            "idr" => Some("idris"),
            "roc" => Some("roc"),
            "purs" => Some("purescript"),
            "lean" => Some("lean"),
            "thy" => Some("isabelle"),
            "sml" | "sig" | "fun" => Some("sml"),
            "zig" => Some("zig"),
            "tcl" | "tk" => Some("tcl"),
            "bat" | "cmd" => Some("batch"),
            "applescript" => Some("applescript"),
            "nix" => Some("nix"),
            "gd" => Some("gdscript"),
            "jinja" | "jinja2" | "j2" => Some("jinja"),
            "njk" | "nunjucks" => Some("nunjucks"),
            "peb" | "pebble" => Some("pebble"),
            "hbs" | "handlebars" | "mustache" => Some("handlebars"),
            "ejs" => Some("ejs"),
            "ftl" | "ftlh" | "ftlx" => Some("freemarker"),
            "tpl" => Some("smarty"),
            "jsp" | "jspf" | "tag" => Some("jsp"),
            "erb" | "rhtml" => Some("erb"),
            "twig" => Some("twig"),
            "cshtml" | "razor" => Some("razor"),
            "vm" | "vtl" => Some("velocity"),
            "sas" => Some("sas"),
            "do" | "ado" | "mata" => Some("stata"),
            "jl" => Some("julia"),
            "ps1" | "psm1" => Some("powershell"),
            "mk" => Some("make"),
            "rs" => Some("rust"),
            "js" | "mjs" | "cjs" | "jsx" => Some("javascript"),
            "ts" | "tsx" => Some("typescript"),
            "go" => Some("go"),
            "java" => Some("java"),
            "c" | "h" => Some("c"),
            "cpp" | "cc" | "cxx" | "hpp" => Some("cpp"),
            "cs" => Some("csharp"),
            "php" => Some("php"),
            "swift" => Some("swift"),
            "kt" | "kts" => Some("kotlin"),
            "scala" => Some("scala"),
            "dart" => Some("dart"),
            "css" => Some("css"),
            "scss" => Some("scss"),
            "less" => Some("less"),
            "lua" => Some("lua"),
            "sql" => Some("sql"),
            "hs" | "lhs" => Some("haskell"),
            "elm" => Some("elm"),
            "ml" | "mli" => Some("ocaml"),
            "fs" | "fsx" | "fsi" => Some("fsharp"),
            "html" | "htm" | "xhtml" => Some("html"),
            "xml" => Some("xml"),
            "svg" => Some("svg"),
            _ => None,
        };
        if let Some(lang) = by_name.or(by_ext) {
            return lang.to_string();
        }
    }
    if let Some(shebang) = text.lines().next().filter(|l| l.starts_with("#!")) {
        for (needle, lang) in [
            ("python", "python"),
            ("ruby", "ruby"),
            ("perl", "perl"),
            ("node", "javascript"),
            ("bash", "sh"),
            ("zsh", "sh"),
            ("/sh", "sh"),
        ] {
            if shebang.contains(needle) {
                return lang.to_string();
            }
        }
    }
    String::new()
}

fn budget_command(args: &[String], cfg: &Config) {
    let path =
        flag_value(args, "--file").unwrap_or_else(|| ".claude-limit-saver-budget.txt".to_string());
    let model = model_of(args, cfg);
    let limit_flag = usize_flag(args, "--limit").or_else(|| model.map(|m| m.planning_budget()));
    let action = positionals(args)
        .first()
        .cloned()
        .unwrap_or_else(|| "show".into());
    let load = |path: &str| -> Budget {
        // A budget file that exists but is unreadable/corrupt used to
        // be silently treated as a fresh budget, so `show` reported
        // 0 used and `record` overwrote the file, destroying the
        // tracked usage. Only a missing file means "start fresh";
        // `budget reset` remains the explicit way to start over.
        match fs::read_to_string(path) {
            Ok(t) => match Budget::from_file_text(&strip_bom(t)) {
                Some(b) if b.limit_tokens > 0 => b,
                _ => {
                    eprintln!(
                        "clsaver: invalid budget file {path} (expected limit_tokens/used_tokens; fix it or run `clsaver budget reset --file {path}`)"
                    );
                    exit(1);
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Budget::new(limit_flag.unwrap_or(200_000))
            }
            Err(e) => {
                eprintln!("clsaver: cannot read budget file {path}: {e}");
                exit(1);
            }
        }
    };
    let save = |path: &str, b: &Budget| {
        if let Err(e) = fs::write(path, b.to_file_text()) {
            eprintln!("clsaver: cannot write {}: {}", path, e);
            exit(1);
        }
    };
    match action.as_str() {
        "show" => write_output(args, cfg, &format_budget(&load(&path), model)),
        "record" => {
            let tokens = positionals(args)
                .get(1)
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or_else(|| {
                    eprintln!("clsaver: usage: clsaver budget record <tokens>");
                    exit(1);
                });
            let mut budget = load(&path);
            if let Some(limit) = limit_flag {
                budget.limit_tokens = limit;
            }
            budget.record(tokens);
            save(&path, &budget);
            write_output(args, cfg, &format_budget(&budget, model));
        }
        "reset" => {
            let budget = Budget::new(limit_flag.unwrap_or(200_000));
            save(&path, &budget);
            write_output(args, cfg, &format_budget(&budget, model));
        }
        other => {
            eprintln!(
                "clsaver: unknown budget action '{}' (show|record|reset)",
                other
            );
            exit(1);
        }
    }
}

fn format_budget(budget: &Budget, model: Option<Model>) -> String {
    // Returned as text so `budget` can route through write_output:
    // it used to ignore `-o`/`--copy`, print to stdout, write no
    // file, and exit 0 (same bug fixed for estimate/analyze).
    let level = match budget.level() {
        BudgetLevel::Ok => "OK",
        BudgetLevel::Warning => "WARNING (>=70% — compress, fresh chats, cheaper model)",
        BudgetLevel::Danger => "DANGER (>=90% — summarize and switch chat/model)",
        BudgetLevel::Exceeded => "EXCEEDED",
    };
    let mut out = String::new();
    if let Some(m) = model {
        out.push_str(&format!(
            "Model: {} (context ~{} tokens, relative cost x{}, planning budget — Anthropic limits are not published exactly)\n",
            m.name(),
            m.context_tokens(),
            m.relative_cost()
        ));
    }
    out.push_str(&format!(
        "Budget: {} / {} tokens used ({:.1}%), {} remaining — {}\n",
        budget.used_tokens,
        budget.limit_tokens,
        budget.percent_used(),
        budget.remaining(),
        level
    ));
    out
}

fn watch_command(args: &[String], cfg: &Config) {
    let pos = positionals(args);
    let file = pos.first().cloned().unwrap_or_else(|| {
        eprintln!("clsaver: usage: clsaver watch <file> [-o out] [--mode aggressive]");
        exit(1);
    });
    let mode = mode_of(args, cfg);
    let interval = usize_flag(args, "--interval-ms").unwrap_or(500) as u64;
    let max_runs = usize_flag(args, "--max-runs");
    eprintln!(
        "clsaver watch: {} (mode {}, Ctrl-C to stop)",
        file,
        mode.name()
    );
    let mut last: Option<SystemTime> = None;
    let mut runs = 0usize;
    loop {
        let modified = fs::metadata(&file).and_then(|m| m.modified()).ok();
        // A file that cannot be read at startup (missing, a directory,
        // invalid UTF-8) used to hang forever: metadata and `last` were
        // both None, so the read was never even attempted. Fail loudly
        // like every other command; a file deleted mid-watch (runs > 0,
        // e.g. an editor's atomic save) still just waits for it to return.
        if modified != last || runs == 0 {
            last = modified;
            match fs::read_to_string(&file) {
                Ok(text) => {
                    let text = strip_bom(text);
                    let out = compress_with_mode(&text, mode);
                    report_savings("watch", &text, &out);
                    if flag_value(args, "-o").is_some() || has_flag(args, "--copy") || cfg.copy {
                        write_output(args, cfg, &out);
                    } else {
                        print!("{}", out);
                        let _ = io::stdout().flush();
                    }
                    runs += 1;
                    if max_runs.map(|m| runs >= m).unwrap_or(false) {
                        return;
                    }
                }
                Err(e) if runs == 0 => {
                    eprintln!("clsaver: cannot read {}: {}", file, e);
                    exit(1);
                }
                Err(_) => {}
            }
        }
        std::thread::sleep(Duration::from_millis(interval));
    }
}

fn main() {
    // Rust ignores SIGPIPE, so `clsaver compress big.txt | head` used to
    // panic with "failed printing to stdout: Broken pipe". Restore the
    // default Unix behaviour: die quietly by SIGPIPE like other CLIs.
    #[cfg(unix)]
    unsafe {
        extern "C" {
            fn signal(signum: i32, handler: usize) -> usize;
        }
        signal(13, 0); // SIGPIPE, SIG_DFL
    }
    let args: Vec<String> = env::args().skip(1).collect();
    let command = args.first().map(|s| s.as_str()).unwrap_or("help");
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    validate_args(&rest);
    // `--help`/`--version` after a subcommand (e.g. `clsaver compress
    // --help`) used to be accepted but ignored, so the command ran and
    // blocked reading stdin instead of printing help/version.
    if has_flag(&rest, "--help") || has_flag(&rest, "-h") {
        print_help();
        return;
    }
    if has_flag(&rest, "--version") || has_flag(&rest, "-V") {
        println!("clsaver {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    validate_command_flags(command, &rest);
    validate_positionals(command, &rest);
    let cfg = load_config(command, &rest);
    let mode = mode_of(&rest, &cfg);

    match command {
        "compress" => {
            let text = read_input(&rest);
            // Auto-specialise: JSON and logs compress far better their own way.
            let out = if has_flag(&rest, "--auto") {
                if let Ok(j) = compact_json(text.trim(), mode) {
                    j
                } else if text
                    .lines()
                    .filter(|l| l.contains("ERROR") || l.contains("WARN"))
                    .count()
                    >= 3
                {
                    dedup_logs(&text)
                } else {
                    compress_with_mode(&text, mode)
                }
            } else {
                compress_with_mode(&text, mode)
            };
            report_savings(mode.name(), &text, &out);
            write_output(&rest, &cfg, &out);
        }
        "code" => {
            let text = read_input(&rest);
            let lang = lang_of(&rest, &text);
            // Accept fenced input too.
            let inner = if text.trim_start().starts_with("```") {
                compress_with_mode(&text, Mode::Aggressive)
            } else {
                minify_code(&text, &lang)
            };
            report_savings("code", &text, &inner);
            write_output(&rest, &cfg, &inner);
        }
        "logs" => {
            let text = read_input(&rest);
            let out = dedup_logs(&text);
            report_savings("logs", &text, &out);
            write_output(&rest, &cfg, &out);
        }
        "json" => {
            let text = read_input(&rest);
            match compact_json(text.trim(), mode) {
                Ok(out) => {
                    report_savings("json", &text, &out);
                    write_output(&rest, &cfg, &out);
                }
                Err(e) => {
                    eprintln!("clsaver: invalid JSON: {}", e);
                    exit(1);
                }
            }
        }
        "diff" => {
            let pos = positionals(&rest);
            if pos.len() < 2 {
                eprintln!("clsaver: usage: clsaver diff <old-file> <new-file>");
                exit(1);
            }
            let old = fs::read_to_string(&pos[0]).unwrap_or_else(|e| {
                eprintln!("clsaver: cannot read {}: {}", pos[0], e);
                exit(1);
            });
            let new = fs::read_to_string(&pos[1]).unwrap_or_else(|e| {
                eprintln!("clsaver: cannot read {}: {}", pos[1], e);
                exit(1);
            });
            let (old, new) = (strip_bom(old), strip_bom(new));
            let out = diff_context(&old, &new, 1);
            report_savings("diff vs full file", &new, &out);
            write_output(&rest, &cfg, &out);
        }
        "cache" => {
            let text = read_input(&rest);
            write_output(&rest, &cfg, &cache_structure(&text));
        }
        "estimate" => {
            let text = read_input(&rest);
            // Report commands used to ignore `-o`/`--copy` entirely:
            // the report printed to stdout, no file was written, and
            // the exit code was 0. Route through write_output like
            // every other command.
            if has_flag(&rest, "--transcript") {
                match estimate_transcript(&text) {
                    Ok(report) => write_output(&rest, &cfg, &format_transcript_report(&report)),
                    Err(e) => {
                        eprintln!("clsaver: invalid transcript: {}", e);
                        exit(1);
                    }
                }
                return;
            }
            let model = model_of(&rest, &cfg);
            let tokens = estimate_tokens(&text);
            let mut out = format!("~{} tokens ({} characters)\n", tokens, text.chars().count());
            if let Some(m) = model {
                out.push_str(&format!(
                    "Model {}: {:.1}% of ~{} context, {:.1}% of planning budget {}\n",
                    m.name(),
                    tokens as f64 * 100.0 / m.context_tokens() as f64,
                    m.context_tokens(),
                    tokens as f64 * 100.0 / m.planning_budget() as f64,
                    m.planning_budget()
                ));
            }
            write_output(&rest, &cfg, &out);
        }
        "analyze" => {
            let text = read_input(&rest);
            let report = analyze(&text);
            let agg = compress_with_mode(&text, Mode::Aggressive);
            let agg_tokens = estimate_tokens(&agg);
            if has_flag(&rest, "--json") {
                let warnings: Vec<String> = report
                    .warnings
                    .iter()
                    .map(|w| format!("\"{}\"", json_escape(w)))
                    .collect();
                write_output(
                    &rest,
                    &cfg,
                    &format!(
                        "{{\"original_tokens\":{},\"original_chars\":{},\"safe_tokens\":{},\"safe_saved_tokens\":{},\"safe_saved_percent\":{:.1},\"aggressive_tokens\":{},\"aggressive_saved_tokens\":{},\"aggressive_saved_percent\":{:.1},\"warnings\":[{}]}}\n",
                        report.original_tokens,
                        report.original_chars,
                        report.compressed_tokens,
                        report.saved_tokens,
                        report.saved_percent,
                        agg_tokens,
                        report.original_tokens.saturating_sub(agg_tokens),
                        pct_saved(report.original_tokens, agg_tokens),
                        warnings.join(",")
                    ),
                );
            } else {
                let mut out = format!(
                    "Original:   ~{} tokens ({} chars)\nSafe:       ~{} tokens (saved {:.1}%)\nAggressive: ~{} tokens (saved {:.1}%)\n",
                    report.original_tokens,
                    report.original_chars,
                    report.compressed_tokens,
                    report.saved_percent,
                    agg_tokens,
                    pct_saved(report.original_tokens, agg_tokens)
                );
                for w in &report.warnings {
                    out.push_str(&format!("Warning: {}\n", w));
                }
                if report.warnings.is_empty() {
                    out.push_str("No warnings. This paste looks limit-friendly.\n");
                }
                write_output(&rest, &cfg, &out);
            }
        }
        "summarize" => {
            let text = read_input(&rest);
            let out = summarize_smart(&text);
            report_savings("summarize", &text, &out);
            write_output(&rest, &cfg, &out);
        }
        "chunk" => {
            let text = read_input(&rest);
            let max_tokens = usize_flag(&rest, "--max-tokens").unwrap_or(cfg.max_tokens);
            let chunks = chunk_text(&text, max_tokens);
            eprintln!(
                "clsaver: split into {} chunk(s) of at most ~{} tokens.",
                chunks.len(),
                max_tokens
            );
            let total = chunks.len();
            let mut out = String::new();
            for (i, chunk) in chunks.iter().enumerate() {
                out.push_str(&format!("--- CHUNK {}/{} ---\n{}\n\n", i + 1, total, chunk));
            }
            write_output(&rest, &cfg, &out);
        }
        "benchmark" | "bench" => {
            let pos = positionals(&rest);
            let start = Instant::now();
            let rows: Vec<BenchRow> = if let Some(file) = pos.first() {
                let text = fs::read_to_string(file).unwrap_or_else(|e| {
                    eprintln!("clsaver: cannot read {}: {}", file, e);
                    exit(1);
                });
                vec![benchmark_one(file, &strip_bom(text))]
            } else {
                benchmark_samples()
                    .iter()
                    .map(|(n, t)| benchmark_one(n, t))
                    .collect()
            };
            let out = format!(
                "{}Time: {:.2}ms (local, zero deps)\n",
                format_benchmark(&rows),
                start.elapsed().as_secs_f64() * 1000.0
            );
            write_output(&rest, &cfg, &out);
        }
        "watch" => watch_command(&rest, &cfg),
        "config" => {
            let action = positionals(&rest)
                .first()
                .cloned()
                .unwrap_or_else(|| "show".into());
            let path = flag_value(&rest, "--config").unwrap_or_else(|| ".clsaver.toml".into());
            match action.as_str() {
                "init" => {
                    if Path::new(&path).exists() {
                        eprintln!("clsaver: {} already exists", path);
                        exit(1);
                    }
                    let cfg = Config {
                        mode: Mode::Aggressive,
                        model: Some(Model::Sonnet),
                        ..Config::default()
                    };
                    fs::write(&path, cfg.to_file_text()).unwrap_or_else(|e| {
                        eprintln!("clsaver: cannot write {}: {}", path, e);
                        exit(1);
                    });
                    println!("Wrote {}", path);
                }
                "show" => write_output(&rest, &cfg, &cfg.to_file_text()),
                other => {
                    eprintln!("clsaver: unknown config action '{}' (init|show)", other);
                    exit(1);
                }
            }
        }
        "budget" => budget_command(&rest, &cfg),
        "help" | "--help" | "-h" => print_help(),
        "--version" | "-V" | "version" => println!("clsaver {}", env!("CARGO_PKG_VERSION")),
        other => {
            eprintln!("clsaver: unknown command '{}'\n", other);
            print_help();
            exit(1);
        }
    }
}
