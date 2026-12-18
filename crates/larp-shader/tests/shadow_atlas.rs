//! Issue #2806: the shadow-mask atlas of the constant-cost local shadows. Play runs 2.0.3's
//! replacements (`shaders/replace`), which read the console's layout,
//! `class << 6 | value`, as the title writes it: no rule of the translator changes the
//! atlas writers, so writers and readers agree. The fix of #2806 changes both together and
//! waits.
//!
//! The rules are read from the text of `emit/by_hash/code.rs`: each rule starting at
//! `Code {`, its `fnv: 0x..,` on one line and its `words: &[` list closed by `]` outside
//! comments. A reflow of that file that breaks these can fail this test without any
//! regression in the rules.

use std::path::Path;

/// The words of every rule of `file` (under `src/emit/by_hash/`) whose `fnv` is `fnv`, in
/// table order.
fn rule_words_in(file: &str, fnv: &str) -> Vec<u32> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash").join(file);
    let text = std::fs::read_to_string(path).unwrap();
    let mut words = Vec::new();
    for rule in text.split("Code {").skip(1) {
        if !rule.contains(&format!("fnv: {fnv},")) {
            continue;
        }
        let list = rule.split("words: &[").nth(1).unwrap();
        // Up to the list's `]`, past the comments (which name registers as `s[36:37]`).
        for line in list.lines().map(|l| l.split("//").next().unwrap().trim()) {
            let (line, end) = match line.split_once(']') {
                Some((line, _)) => (line, true),
                None => (line, false),
            };
            for word in line.split(',').map(str::trim).filter(|w| !w.is_empty()) {
                let hex = word.trim_start_matches("0x").replace('_', "");
                words.push(u32::from_str_radix(&hex, 16).unwrap());
            }
            if end {
                break;
            }
        }
    }
    words
}

/// The words of the non-RT rules for `fnv`; there must be some.
#[test]
fn every_mode_keeps_the_consoles_layout() {
    // The translator has no rule for the atlas writers...
    for fnv in ["0x40c3_10aa_bce1_82f4", "0x342a_9848_c7dc_1377"] {
        assert!(rule_words_in("code.rs", fnv).is_empty(), "code.rs rewrites atlas writer {fnv}");
    }
    // ...and 2.0.3's replacements still read the class at bit 6, as the title writes it.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
    for hash in ["96ccb14ef981fd85", "0e64f14fae060d04", "b1eb5db361c10621"] {
        let text = std::fs::read_to_string(dir.join(format!("{hash}.compute.hlsl"))).unwrap();
        assert!(text.contains(">> 6u) & 3u"), "{hash} no longer reads the console's layout");
    }
}
