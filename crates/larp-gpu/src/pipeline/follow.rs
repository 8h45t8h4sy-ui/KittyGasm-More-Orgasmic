//! Which cycled pipelines come back together ([`Links`]). When a draw asks
//! for one let go from the live set (`super::make::cycle`), those that came
//! back within [`LINK_WINDOW`] after it before are made too, ahead of their
//! draws (`super::make::note_return`): a place left and returned to brings
//! its pipelines back as a group. Learnt in play and kept between runs in
//! [`FILE`], beside the drawn list.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

/// The links, a line each: leader, follower (keys' [`key_id`]s, hex) and
/// how often the follower came back after the leader.
pub(super) const FILE: &str = "pipeline-followers.txt";
const TAG: &str = "larp pipeline followers v1";
/// How soon after one came back another must, to follow it.
pub(super) const LINK_WINDOW: Duration = Duration::from_secs(2);
/// Followers kept per pipeline: the weakest gives way to a new one.
const MOST_FOLLOWERS: usize = 12;
/// Pipelines with followers, at most: about 1.6 MB of links in memory.
const MOST_LEADERS: usize = 16_384;
/// Times a follower must have come back after its leader to be made with it.
pub(super) const LEAST_COUNT: u16 = 2;
/// Followers made ahead at one return, at most.
pub(super) const MOST_AHEAD: usize = 8;
/// Returns remembered for linking, at most (a burst of them is cut short).
const MOST_RECENT: usize = 256;

/// A pipeline's key as the links name it: stable between runs (FNV-1a).
pub(super) fn key_id(key: &str) -> u64 {
    key.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

#[derive(Default)]
pub(super) struct Links {
    map: HashMap<u64, Vec<(u64, u16)>>,
    /// The returns of the last [`LINK_WINDOW`], oldest first.
    recent: VecDeque<(u64, Instant)>,
    changed: bool,
}

impl Links {
    /// The pipeline `id` came back at `at` (in order of `at`): it follows
    /// each that came back in the [`LINK_WINDOW`] before.
    pub(super) fn saw(&mut self, id: u64, at: Instant) {
        while self.recent.front().is_some_and(|&(_, t)| at.saturating_duration_since(t) > LINK_WINDOW) {
            self.recent.pop_front();
        }
        let mut leaders: Vec<u64> = self.recent.iter().map(|&(a, _)| a).filter(|&a| a != id).collect();
        leaders.sort_unstable();
        leaders.dedup();
        for a in leaders {
            self.link(a, id);
        }
        if self.recent.len() >= MOST_RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back((id, at));
    }

    fn link(&mut self, a: u64, b: u64) {
        if !self.map.contains_key(&a) && self.map.len() >= MOST_LEADERS {
            return;
        }
        self.changed = true;
        let followers = self.map.entry(a).or_default();
        if let Some(f) = followers.iter_mut().find(|f| f.0 == b) {
            f.1 = f.1.saturating_add(1);
            if f.1 == u16::MAX {
                followers.iter_mut().for_each(|f| f.1 /= 2);
            }
        } else if followers.len() < MOST_FOLLOWERS {
            followers.push((b, 1));
        } else if let Some(weakest) = followers.iter_mut().min_by_key(|f| f.1) {
            *weakest = (b, 1);
        }
    }

    /// The pipelines to make ahead when `id` comes back: those that came
    /// back after it [`LEAST_COUNT`] times or more, the most often first.
    pub(super) fn followers(&self, id: u64) -> Vec<u64> {
        let Some(followers) = self.map.get(&id) else {
            return Vec::new();
        };
        let mut strong: Vec<(u64, u16)> = followers.iter().copied().filter(|f| f.1 >= LEAST_COUNT).collect();
        strong.sort_by(|x, y| y.1.cmp(&x.1));
        strong.into_iter().take(MOST_AHEAD).map(|f| f.0).collect()
    }

    /// Pipelines with followers.
    pub(super) fn leaders(&self) -> usize {
        self.map.len()
    }

    /// Whether a link changed since the last call.
    pub(super) fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    pub(super) fn to_text(&self) -> String {
        let mut text = format!("{TAG}\n");
        let mut leaders: Vec<_> = self.map.iter().collect();
        leaders.sort_unstable_by_key(|(a, _)| **a);
        for (a, followers) in leaders {
            for (b, n) in followers {
                text.push_str(&format!("{a:016x} {b:016x} {n}\n"));
            }
        }
        text
    }

    /// The links in `text` ([`Links::to_text`]); none from another format,
    /// a bad line passed over.
    pub(super) fn from_text(text: &str) -> Links {
        let mut links = Links::default();
        let mut lines = text.lines();
        if lines.next().map(str::trim) != Some(TAG) {
            return links;
        }
        for line in lines {
            let mut parts = line.split_ascii_whitespace();
            let (Some(a), Some(b), Some(n)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let (Ok(a), Ok(b), Ok(n)) = (u64::from_str_radix(a, 16), u64::from_str_radix(b, 16), n.parse::<u16>()) else {
                continue;
            };
            if a == b || n == 0 || (!links.map.contains_key(&a) && links.map.len() >= MOST_LEADERS) {
                continue;
            }
            let followers = links.map.entry(a).or_default();
            if followers.len() < MOST_FOLLOWERS && !followers.iter().any(|f| f.0 == b) {
                followers.push((b, n));
            }
        }
        links
    }

    /// The links saved in `dir`, none if there are none.
    pub(super) fn load(dir: &Path) -> Links {
        std::fs::read_to_string(dir.join(FILE)).map(|t| Links::from_text(&t)).unwrap_or_default()
    }
}

/// Writes `text` ([`Links::to_text`]) to [`FILE`] in `dir`, whole or not at
/// all (written aside, then renamed over it).
pub(super) fn save(dir: &Path, text: &str) -> io::Result<()> {
    let aside = dir.join(format!("{FILE}.new"));
    std::fs::write(&aside, text)?;
    std::fs::rename(&aside, dir.join(FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pipeline_follows_those_that_came_back_shortly_before_it() {
        let t = Instant::now();
        let mut links = Links::default();
        for round in 0..2u64 {
            let at = t + Duration::from_secs(100 * round);
            links.saw(1, at);
            links.saw(2, at + Duration::from_millis(500));
            links.saw(3, at + Duration::from_millis(1_500));
            // Too long after 1 and 2 to follow them; follows 3.
            links.saw(4, at + Duration::from_millis(3_400));
        }
        let mut of_1 = links.followers(1);
        of_1.sort_unstable();
        assert_eq!(of_1, vec![2, 3]);
        assert_eq!(links.followers(3), vec![4]);
        assert!(links.followers(4).is_empty());
        assert!(!links.followers(2).contains(&4), "4 came back 1.9 s after 2: outside the window");
        assert!(links.take_changed() && !links.take_changed());
    }

    #[test]
    fn a_follower_seen_once_is_not_made_ahead() {
        let t = Instant::now();
        let mut links = Links::default();
        links.saw(1, t);
        links.saw(2, t + Duration::from_millis(100));
        assert!(links.followers(1).is_empty(), "under LEAST_COUNT");
        links.saw(1, t + Duration::from_secs(60));
        links.saw(2, t + Duration::from_millis(60_100));
        assert_eq!(links.followers(1), vec![2]);
    }

    #[test]
    fn followers_stay_few_and_the_strongest_are_kept() {
        let mut links = Links::default();
        for _ in 0..5 {
            links.link(1, 100);
        }
        for b in 0..40u64 {
            links.link(1, 200 + b);
        }
        assert!(links.map[&1].len() <= MOST_FOLLOWERS);
        assert_eq!(links.followers(1).first(), Some(&100));
        assert!(links.followers(1).len() <= MOST_AHEAD);
    }

    #[test]
    fn links_are_saved_and_read_back_and_another_format_is_not_read() {
        let mut links = Links::default();
        for _ in 0..3 {
            links.link(0xAB, 0xCD);
        }
        links.link(0xAB, 0xEF);
        let read = Links::from_text(&links.to_text());
        assert_eq!(read.to_text(), links.to_text());
        assert_eq!(read.followers(0xAB), vec![0xCD]);
        assert_eq!(Links::from_text("something else\n00000000000000ab 00000000000000cd 9\n").leaders(), 0);
        let torn = format!("{TAG}\n00000000000000ab 00000000000000cd 9\nzz 1\n00000000000000ab\n");
        assert_eq!(Links::from_text(&torn).followers(0xAB), vec![0xCD]);

        let dir = std::env::temp_dir().join(format!("larp-follow-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        save(&dir, &links.to_text()).unwrap();
        assert_eq!(Links::load(&dir).to_text(), links.to_text());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn key_ids_are_stable() {
        assert_eq!(key_id(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(key_id("a"), 0xaf63_dc4c_8601_ec8c);
        assert_ne!(key_id("ab"), key_id("ba"));
    }
}
