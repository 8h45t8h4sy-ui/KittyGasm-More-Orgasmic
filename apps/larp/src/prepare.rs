//! `larp prepare`: every shader container of the title translated into the shader cache, and
//! each translation's host pipeline compiled once beside a stand-in partner, so the card's
//! driver keeps its compiled code (its own shader cache) before the title first asks for it.
//! The launcher runs it at Play, through `launch.ps1 -Prepare` (the run's own environment and
//! switches), before the title starts, with as many threads as its MAX BLAST slider gives
//! (`LARP_PRELOAD_THREADS`).
//!
//! After VODKA 0.7.4's `translate/prepare.rs` (its Full mode) and KittyGasm v2.4.0's Prepare
//! step, on this tree's own cache warm (`translate::warm_cache`) and pipeline checks
//! (`translate::check`). Pipelines the run leaves out are left out here too
//! (`larp_gpu::pipeline::left_out_of_preparation`).
//!
//! Done once for what it holds for (`prepared.txt` in the shader cache): the translator and its
//! settings, the screen effects left out, the card and driver, and the game's files. A later
//! start with all of those the same returns at once. One that died while compiling (a driver
//! crash) is followed by one that only translates, so a crash never repeats at every Play.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use larp_shader::HwStage;
use larp_shader::emit::{self, host};

use crate::shader::{MAX_FILE, sources};

/// Part of what a finished preparation holds for: a change of what this file does prepares again.
const PREPARE_VERSION: u32 = 1;
/// The most threads, as the launcher's MAX BLAST and the run's pipeline workers allow.
const MOST_THREADS: usize = 32;
/// How often progress is said at most.
const PROGRESS_EVERY: Duration = Duration::from_millis(400);

/// How many threads prepare with: `jobs` if given, else `LARP_PRELOAD_THREADS` read as the run
/// reads it (`low`, `medium`, `high`, `max` or a number), else every logical core (MAX BLAST),
/// at most [`MOST_THREADS`].
fn threads(jobs: Option<usize>, preload: Option<&str>, logical: usize) -> usize {
    let logical = logical.max(1);
    let asked = jobs.or_else(|| match preload.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("low") => Some((logical / 4).max(1)),
        Some("medium" | "med") => Some((logical / 2).max(2)),
        Some("high") => Some((logical * 3 / 4).clamp(2, 24)),
        Some("max" | "full") => Some(logical),
        Some(n) => n.parse::<usize>().ok().filter(|&n| n > 0),
        None => None,
    });
    asked.unwrap_or(logical).clamp(1, MOST_THREADS)
}

/// The title's settings file, as `larp run` finds it, without making its folder.
fn settings_file(cfg: &larp_core::Config, paths: &[PathBuf]) -> PathBuf {
    let dir = match paths {
        [path] if path.is_dir() => Some(path),
        _ => cfg.game_dir.as_ref(),
    };
    let manifest = dir
        .and_then(|dir| std::fs::read_to_string(dir.join("MicrosoftGame.config")).ok())
        .unwrap_or_default();
    let mut title = larp_hle::runtime::Title::from_manifest(&manifest);
    title.storage = cfg.data_dir.join(format!("{:08X}/storage", title.id));
    title.settings_file()
}

/// The files scanned, in the order they are, with their sizes: those [`MAX_FILE`] passes over
/// are left out, as `translate` leaves them.
fn files(paths: &[PathBuf]) -> Vec<(PathBuf, u64, Option<std::time::SystemTime>)> {
    let mut out = Vec::new();
    for root in paths {
        for entry in walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if meta.len() > MAX_FILE {
                continue;
            }
            out.push((entry.into_path(), meta.len(), meta.modified().ok()));
        }
    }
    out
}

/// The game's files as a preparation holds for them: each one's path, size and time written.
fn files_key(files: &[(PathBuf, u64, Option<std::time::SystemTime>)]) -> String {
    let mut hash = blake3::Hasher::new();
    for (path, len, modified) in files {
        hash.update(path.to_string_lossy().as_bytes());
        hash.update(&len.to_le_bytes());
        let ns = modified
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        hash.update(&ns.to_le_bytes());
    }
    hash.finalize().to_hex().to_string()
}

/// What a preparation in `stamp` says: done for `identity`, begun for it and not finished, or
/// neither.
#[derive(Debug, PartialEq, Eq)]
enum Stamp {
    Done,
    Died,
    Other,
}

const STARTED: &str = " (started)";

fn stamp_says(stamp: Option<&str>, identity: &str) -> Stamp {
    match stamp.map(str::trim_end) {
        Some(s) if s == identity => Stamp::Done,
        Some(s) if s.strip_suffix(STARTED) == Some(identity) => Stamp::Died,
        _ => Stamp::Other,
    }
}

fn write_stamp(path: &Path, text: &str) {
    if let Err(e) = std::fs::write(path, text) {
        eprintln!("prepare: {} not written ({e})", path.display());
    }
}

/// Progress on one line the launcher reads: `PROGRESS <per mille> <shaders> <pipelines>`.
struct Progress {
    total: u64,
    before: AtomicU64,
    file_len: AtomicU64,
    file_work: AtomicUsize,
    file_done: AtomicUsize,
    shaders: AtomicUsize,
    pipelines: AtomicUsize,
    said: Mutex<Instant>,
}

impl Progress {
    fn per_mille(&self) -> u64 {
        let work = self.file_work.load(Ordering::Relaxed).max(1) as u64;
        let done = self.file_done.load(Ordering::Relaxed) as u64;
        let at = self.before.load(Ordering::Relaxed) + self.file_len.load(Ordering::Relaxed) * done.min(work) / work;
        (at * 1000 / self.total.max(1)).min(999)
    }

    fn say(&self, force: bool) {
        let Ok(mut said) = (if force { Ok(self.said.lock().unwrap_or_else(|e| e.into_inner())) } else { self.said.try_lock() }) else {
            return;
        };
        if !force && said.elapsed() < PROGRESS_EVERY {
            return;
        }
        *said = Instant::now();
        println!(
            "PROGRESS {} {} {}",
            self.per_mille(),
            self.shaders.load(Ordering::Relaxed),
            self.pipelines.load(Ordering::Relaxed)
        );
        let _ = std::io::stdout().flush();
    }
}

/// Compiles the host pipeline of `shader` beside a stand-in partner, as `larp translate
/// --pipelines` checks one.
fn compile(h: &host::Host, stub_ps: &emit::HostShader, shader: &emit::HostShader) -> Result<(), String> {
    match shader.stage {
        HwStage::Vs => h.pipeline(shader, stub_ps).map(drop),
        HwStage::Cs => h.compute_pipeline(shader).map(drop),
        HwStage::Ms => h.mesh_pipeline(shader, stub_ps).map(drop),
        _ => host::stub_vs(shader).and_then(|vs| h.pipeline(&vs, shader).map(drop)),
    }
}

pub fn run(paths: Vec<PathBuf>, jobs: Option<usize>, again: bool) -> Result<()> {
    let started = Instant::now();
    let paths = crate::default_paths(paths)?;
    let cfg = larp_core::Config::load()?;
    // Before the host device is made: what of the settings changes translations.
    larp_hle::settings::prepare_translation(&settings_file(&cfg, &paths));
    let cache_dir = cfg.cache_subdir("shaders")?;
    let pipelines_dir = cfg.cache_subdir("pipelines")?;
    larp_hle::modules::d3d12x::use_shader_cache(cache_dir.clone(), pipelines_dir);
    // The run's own host device, made as at a start: translations get the run's keys.
    larp_hle::modules::d3d12x::probe_shader_cache_host();
    let card = larp_gpu::preparation_identity().context("no host device to prepare for")?;
    let files = files(&paths);
    let identity = format!("prepare v{PREPARE_VERSION} {card} files={}", files_key(&files));
    let stamp = cache_dir.join("prepared.txt");
    let said = std::fs::read_to_string(&stamp).ok();
    let compile_pipelines = match stamp_says(said.as_deref(), &identity) {
        Stamp::Done if !again => {
            println!("prepared     up to date ({})", stamp.display());
            println!("PROGRESS 1000 0 0");
            return Ok(());
        }
        Stamp::Died if !again => {
            println!("prepare      the last one stopped while compiling pipelines: shaders only this time");
            false
        }
        _ => true,
    };
    write_stamp(&stamp, &format!("{identity}{STARTED}"));

    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let threads = threads(jobs, std::env::var("LARP_PRELOAD_THREADS").ok().as_deref(), logical);
    println!("shader cache {}", cache_dir.display());
    println!(
        "host         wave32={} view_heap_limit={} pipelines={} threads={threads} of {logical}",
        emit::host_uses_wave32(),
        emit::view_heap_limit(),
        if compile_pipelines { "compiled" } else { "not compiled" }
    );
    let progress = Progress {
        total: files.iter().map(|f| f.1).sum(),
        before: AtomicU64::new(0),
        file_len: AtomicU64::new(0),
        file_work: AtomicUsize::new(0),
        file_done: AtomicUsize::new(0),
        shaders: AtomicUsize::new(0),
        pipelines: AtomicUsize::new(0),
        said: Mutex::new(Instant::now()),
    };
    progress.say(true);
    let seen = Mutex::new(HashSet::<[u8; 32]>::new());
    let untranslated = AtomicUsize::new(0);
    let left_out = AtomicUsize::new(0);
    let refused = AtomicUsize::new(0);
    let mut found = 0usize;
    for (path, len, _) in &files {
        progress.file_len.store(*len, Ordering::Relaxed);
        progress.file_done.store(0, Ordering::Relaxed);
        if let Ok(data) = std::fs::read(path) {
            let work = sources(&data);
            found += work.len();
            progress.file_work.store(work.len(), Ordering::Relaxed);
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..threads.min(work.len()) {
                    s.spawn(|| {
                        let pipelines = compile_pipelines
                            .then(|| host::Host::new().ok().map(|h| (h, host::stub_ps())))
                            .flatten();
                        while let Some(src) = work.get(next.fetch_add(1, Ordering::Relaxed)) {
                            if let Some(bytes) = src.bytes() {
                                let hash = blake3::hash(&bytes);
                                if seen.lock().unwrap_or_else(|e| e.into_inner()).insert(*hash.as_bytes()) {
                                    match larp_gpu::cached_translation(&bytes) {
                                        Err(_) => {
                                            untranslated.fetch_add(1, Ordering::Relaxed);
                                        }
                                        Ok(shader) => {
                                            progress.shaders.fetch_add(1, Ordering::Relaxed);
                                            if let Some((h, stub_ps)) = &pipelines {
                                                let hex = hash.to_hex();
                                                if larp_gpu::pipeline::left_out_of_preparation(&hex[..16]) {
                                                    left_out.fetch_add(1, Ordering::Relaxed);
                                                } else if compile(h, stub_ps, &shader).is_ok() {
                                                    progress.pipelines.fetch_add(1, Ordering::Relaxed);
                                                } else {
                                                    refused.fetch_add(1, Ordering::Relaxed);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            progress.file_done.fetch_add(1, Ordering::Relaxed);
                            progress.say(false);
                        }
                    });
                }
            });
        }
        progress.before.fetch_add(*len, Ordering::Relaxed);
        progress.file_len.store(0, Ordering::Relaxed);
        progress.say(false);
    }
    let (hits, misses) = larp_hle::modules::d3d12x::shader_cache_counts();
    println!(
        "prepared     {} shaders of {found} containers ({hits} cached, {misses} newly translated, {} not translated), \
         {} pipelines ({} left out as the run leaves them, {} refused) in {:.1}s with {threads} threads",
        progress.shaders.load(Ordering::Relaxed),
        untranslated.load(Ordering::Relaxed),
        progress.pipelines.load(Ordering::Relaxed),
        left_out.load(Ordering::Relaxed),
        refused.load(Ordering::Relaxed),
        started.elapsed().as_secs_f64()
    );
    println!("PROGRESS 1000 {} {}", progress.shaders.load(Ordering::Relaxed), progress.pipelines.load(Ordering::Relaxed));
    write_stamp(&stamp, &identity);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_blast_takes_every_core_and_the_slider_caps_it() {
        // MAX BLAST: the launcher leaves the variable unset.
        assert_eq!(threads(None, None, 24), 24);
        assert_eq!(threads(None, Some(""), 24), 24);
        assert_eq!(threads(None, Some("default"), 24), 24);
        assert_eq!(threads(None, None, 64), MOST_THREADS);
        // A slider stop.
        assert_eq!(threads(None, Some("8"), 24), 8);
        assert_eq!(threads(None, Some(" 4 "), 24), 4);
        assert_eq!(threads(None, Some("0"), 24), 24);
        // The run's words.
        assert_eq!(threads(None, Some("low"), 24), 6);
        assert_eq!(threads(None, Some("max"), 24), 24);
        // --jobs wins.
        assert_eq!(threads(Some(2), Some("8"), 24), 2);
    }

    #[test]
    fn a_finished_stamp_skips_and_a_died_one_only_translates() {
        let id = "prepare v1 translator=ab card=cd files=ef";
        assert_eq!(stamp_says(Some(id), id), Stamp::Done);
        assert_eq!(stamp_says(Some(&format!("{id}\r\n")), id), Stamp::Done);
        assert_eq!(stamp_says(Some(&format!("{id}{STARTED}")), id), Stamp::Died);
        assert_eq!(stamp_says(Some("prepare v1 translator=00 card=cd files=ef"), id), Stamp::Other);
        assert_eq!(stamp_says(Some(&format!("other{STARTED}")), id), Stamp::Other);
        assert_eq!(stamp_says(None, id), Stamp::Other);
    }

    #[test]
    fn a_changed_game_file_changes_what_is_prepared_for() {
        let t = Some(std::time::UNIX_EPOCH + Duration::from_secs(5));
        let a = vec![(PathBuf::from("g/a.rpf"), 10, t)];
        let resized = vec![(PathBuf::from("g/a.rpf"), 11, t)];
        let rewritten = vec![(PathBuf::from("g/a.rpf"), 10, Some(std::time::UNIX_EPOCH + Duration::from_secs(6)))];
        assert_eq!(files_key(&a), files_key(&a.clone()));
        assert_ne!(files_key(&a), files_key(&resized));
        assert_ne!(files_key(&a), files_key(&rewritten));
    }
}
