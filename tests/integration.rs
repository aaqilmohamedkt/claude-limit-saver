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
        transcript.push_str(&format!("Filler message number {} with some ordinary chat text.\n", i));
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
