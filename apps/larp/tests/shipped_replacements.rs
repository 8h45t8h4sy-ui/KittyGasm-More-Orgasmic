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
fn every_shipped_replacement_has_its_source_and_wide_heap_layout() {
    let names = listed();
    assert!(!names.is_empty(), "no replacement is listed");
    let replace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
    for name in &names {
        let source_path = replace.join(format!("{name}.hlsl"));
        assert!(source_path.is_file(), "no source for {name}");
        let source = std::fs::read_to_string(&source_path).expect("read replacement source");
        assert!(
            source.lines().any(|l| l.trim_start().starts_with("#include") && l.contains("view_heap_layout.hlsli")),
            "{name} must include view_heap_layout.hlsli so build.rs emits its heap-2097152 twin"
        );
    }
    let mut sorted = names.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), names.len(), "a replacement is listed twice");
}

#[test]
fn the_one_kept_replacement_is_listed() {
    assert!(listed().iter().any(|n| n == "926c46bab3b86bd6.compute"));
    let replace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
    assert!(replace.join("926c46bab3b86bd6.compute.interface").is_file());
}
