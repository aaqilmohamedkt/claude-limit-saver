use claude_limit_saver::{analyze, chunk_text, compress, estimate_tokens, summarize_prep, Budget};

#[test]
fn end_to_end_prompt_shrinks() {
    let prompt = "I would like you to please note that in order to fix the bug, \
                  it is able to crash a large number of times.\n\
                  I would like you to please note that in order to fix the bug, \
                  it is able to crash a large number of times.\n";
    let out = compress(prompt);
    assert!(estimate_tokens(&out) < estimate_tokens(prompt));
    assert!(analyze(prompt).saved_percent > 20.0);
}

#[test]
fn brief_is_far_smaller_than_transcript() {
    let mut transcript = String::from("# Project\nWe decided to ship in Rust.\n");
    for i in 0..200 {
        transcript.push_str(&format!(
            "Filler message number {} with some ordinary chat text.\n",
            i
        ));
    }
    let brief = summarize_prep(&transcript);
    assert!(brief.contains("decided to ship in Rust"));
    assert!(estimate_tokens(&brief) < estimate_tokens(&transcript) / 2);
}

#[test]
fn chunks_cover_all_content() {
    let text = (0..100)
        .map(|i| format!("line {} with several words of content here", i))
        .collect::<Vec<_>>()
        .join("\n");
    let chunks = chunk_text(&text, 100);
    let joined = chunks.join("\n");
    for i in [0, 50, 99] {
        assert!(joined.contains(&format!("line {}", i)));
    }
}

#[test]
fn budget_file_roundtrip() {
    let mut budget = Budget::new(50_000);
    budget.record(12_345);
    let restored = Budget::from_file_text(&budget.to_file_text()).unwrap();
    assert_eq!(restored.remaining(), 50_000 - 12_345);
}

#[test]
fn v02_power_features_end_to_end() {
    use claude_limit_saver::*;
    let agg = compress_with_mode(
        "Please basically fix this in order to ship.\n",
        Mode::Aggressive,
    );
    assert!(!agg.contains("basically"));
    assert!(dedup_logs(&"2026-01-01 ERROR req 1 failed\n".repeat(10)).contains("[x10]"));
    assert_eq!(
        compact_json("{\"a\": null, \"b\": 1}", Mode::Aggressive)
            .unwrap()
            .trim(),
        "{\"b\":1}"
    );
    assert!(diff_context("a\nb\n", "a\nc\n", 1).contains("+ c"));
    assert!(cache_structure("# Instructions\nBe brief.\n# Question\nWhy?\n").contains("CACHEABLE"));
    assert!(
        summarize_smart("We decided to use Rust in src/main.rs\nTODO: next step ship\n")
            .contains("Decisions")
    );
}
