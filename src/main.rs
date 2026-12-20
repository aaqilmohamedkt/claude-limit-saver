//! clsaver — Claude Limit Saver CLI.
//!
//! Usage:
//!   clsaver compress  [file] [-o out]     Compress a prompt/context
//!   clsaver estimate  [file]              Estimate tokens
//!   clsaver analyze   [file]              Savings + warnings report
//!   clsaver summarize [file]              Build a compact chat brief
//!   clsaver chunk     [file] [--max-tokens N]
//!   clsaver budget show|record <tokens>|reset [--limit N] [--file path]
//!
//! Input comes from a file argument, or stdin when omitted / "-".
//! Everything runs locally. No network, no account, no telemetry.

use claude_limit_saver::{analyze, chunk_text, compress, estimate_tokens, summarize_prep, Budget, BudgetLevel};
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::process::exit;

fn print_help() {
    println!(
        "clsaver — make your Claude usage limit last longer\n\
         \n\
         USAGE:\n\
         \x20 clsaver compress  [file] [-o out]        Compress prompt/context (code blocks untouched)\n\
         \x20 clsaver estimate  [file]                 Estimate tokens\n\
         \x20 clsaver analyze   [file]                 Savings + huge-paste warnings\n\
         \x20 clsaver summarize [file]                 Compact brief to continue a long chat cheaply\n\
         \x20 clsaver chunk     [file] [--max-tokens N] Split a huge paste into safe chunks\n\
         \x20 clsaver budget show [--file path]\n\
         \x20 clsaver budget record <tokens> [--limit N] [--file path]\n\
         \x20 clsaver budget reset [--limit N] [--file path]\n\
         \n\
         Input: file argument, or stdin. Examples:\n\
         \x20 clsaver compress prompt.txt\n\
         \x20 cat chat-export.txt | clsaver summarize\n\
         \x20 clsaver analyze big-log.txt"
    );
}

fn read_input(args: &[String]) -> String {
    let file = args.iter().find(|a| !a.starts_with('-'));
    match file {
        Some(path) if path != "-" => match fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("clsaver: cannot read {}: {}", path, err);
                exit(1);
            }
        },
        _ => {
            let mut buf = String::new();
            if io::stdin().read_to_string(&mut buf).is_err() {
                eprintln!("clsaver: failed to read stdin");
                exit(1);
            }
            buf
        }
    }
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
}

fn write_output(args: &[String], text: &str) {
    if let Some(path) = flag_value(args, "-o") {
        if let Err(err) = fs::write(&path, text) {
            eprintln!("clsaver: cannot write {}: {}", path, err);
            exit(1);
        }
        eprintln!("clsaver: wrote {}", path);
    } else {
        print!("{}", text);
        let _ = io::stdout().flush();
    }
}

fn budget_command(args: &[String]) {
    let path = flag_value(args, "--file")
        .unwrap_or_else(|| ".claude-limit-saver-budget.txt".to_string());
    let limit_flag = flag_value(args, "--limit").and_then(|v| v.parse::<usize>().ok());
    let action = args.first().map(|s| s.as_str()).unwrap_or("show");

    let load = |path: &str| -> Budget {
        fs::read_to_string(path)
            .ok()
            .and_then(|text| Budget::from_file_text(&text))
            .unwrap_or_else(|| Budget::new(limit_flag.unwrap_or(100_000)))
    };

    match action {
        "show" => {
            let budget = load(&path);
            print_budget(&budget);
        }
        "record" => {
            let tokens = args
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
            save_budget(&path, &budget);
            print_budget(&budget);
        }
        "reset" => {
            let budget = Budget::new(limit_flag.unwrap_or(100_000));
            save_budget(&path, &budget);
            print_budget(&budget);
        }
        other => {
            eprintln!("clsaver: unknown budget action '{}' (show|record|reset)", other);
            exit(1);
        }
    }
}

fn save_budget(path: &str, budget: &Budget) {
    if let Err(err) = fs::write(path, budget.to_file_text()) {
        eprintln!("clsaver: cannot write {}: {}", path, err);
        exit(1);
    }
}

fn print_budget(budget: &Budget) {
    let level = match budget.level() {
        BudgetLevel::Ok => "OK",
        BudgetLevel::Warning => "WARNING (>=70% used — compress prompts, start fresh chats)",
        BudgetLevel::Danger => "DANGER (>=90% used — summarize and switch to a fresh chat)",
        BudgetLevel::Exceeded => "EXCEEDED (budget used up)",
    };
    println!(
        "Budget: {} / {} tokens used ({:.1}%), {} remaining — {}",
        budget.used_tokens,
        budget.limit_tokens,
        budget.percent_used(),
        budget.remaining(),
        level
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let command = args.first().map(|s| s.as_str()).unwrap_or("help");
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();

    match command {
        "compress" => {
            let text = read_input(&rest);
            let compressed = compress(&text);
            let report = analyze(&text);
            eprintln!(
                "clsaver: ~{} -> ~{} tokens (saved ~{}, {:.1}%)",
                report.original_tokens,
                report.compressed_tokens,
                report.saved_tokens,
                report.saved_percent
            );
            write_output(&rest, &compressed);
        }
        "estimate" => {
            let text = read_input(&rest);
            println!("~{} tokens ({} characters)", estimate_tokens(&text), text.chars().count());
        }
        "analyze" => {
            let text = read_input(&rest);
            let report = analyze(&text);
            println!("Original:   ~{} tokens ({} chars)", report.original_tokens, report.original_chars);
            println!("Compressed: ~{} tokens ({} chars)", report.compressed_tokens, report.compressed_chars);
            println!("Savings:    ~{} tokens ({:.1}%)", report.saved_tokens, report.saved_percent);
            for warning in &report.warnings {
                println!("Warning: {}", warning);
            }
            if report.warnings.is_empty() {
                println!("No warnings. This paste looks limit-friendly.");
            }
        }
        "summarize" => {
            let text = read_input(&rest);
            write_output(&rest, &summarize_prep(&text));
        }
        "chunk" => {
            let text = read_input(&rest);
            let max_tokens = flag_value(&rest, "--max-tokens")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(4_000);
            let chunks = chunk_text(&text, max_tokens);
            eprintln!(
                "clsaver: split into {} chunk(s) of at most ~{} tokens. Send one at a time; ask Claude to wait for the next part.",
                chunks.len(),
                max_tokens
            );
            let total = chunks.len();
            let mut out = String::new();
            for (i, chunk) in chunks.iter().enumerate() {
                out.push_str(&format!("--- CHUNK {}/{} ---\n{}\n\n", i + 1, total, chunk));
            }
            write_output(&rest, &out);
        }
        "budget" => budget_command(&rest),
        "help" | "--help" | "-h" => print_help(),
        other => {
            eprintln!("clsaver: unknown command '{}'\n", other);
            print_help();
            exit(1);
        }
    }
}
