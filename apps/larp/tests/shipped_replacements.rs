//! The replacement shaders a release ships (`shaders/shipped-replacements.txt`, read by
//! `tools/package-release.ps1`): each has its source and interface in `shaders/replace`, so a build
//! from the repository makes it.

use std::path::Path;

fn listed() -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders");
    std::fs::read_to_string(root.join("shipped-replacements.txt"))
        .expect("shaders/shipped-replacements.txt")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_shipped_replacement_has_its_source_and_interface() {
    let names = listed();
    assert!(!names.is_empty(), "no replacement is listed");
    let replace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
    for name in &names {
        assert!(replace.join(format!("{name}.hlsl")).is_file(), "no source for {name}");
        assert!(replace.join(format!("{name}.interface")).is_file(), "no interface for {name}");
    }
    let mut sorted = names.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), names.len(), "a replacement is listed twice");
}

#[test]
fn the_one_kept_replacement_is_listed() {
    assert!(listed().iter().any(|n| n == "926c46bab3b86bd6.compute"));
}
