//! The playlist (`PLAN.md` §1.1, VLC's): a queue of files and links, the one playing, and what comes next. Plain
//! rules here (tested without a window); the core opens what they say.
//!
//! - **Next / Previous** move along the queue (Previous at the first item stays there).
//! - **Random**: every item once, in a shuffled order, before any repeats (VLC's random).
//! - **Repeat One** plays the same item again at its end; **Repeat All** goes round.
//! - **Quit after Playback**: the app quits when the queue ends.

use std::path::PathBuf;

/// What's in the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// A file on this computer.
    File(PathBuf),
    /// A link (played as the Open dialog plays it).
    Link(String),
}

impl Entry {
    /// What the playlist shows.
    #[must_use]
    pub fn title(&self) -> String {
        match self {
            Self::File(path) => path
                .file_name()
                .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned()),
            Self::Link(url) => url.clone(),
        }
    }
}

/// Playback ▸ Repeat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Repeat {
    /// Stop at the end of the queue.
    #[default]
    Off,
    /// Play the same item again.
    One,
    /// Go round to the start.
    All,
}

/// What to do when an item ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtEnd {
    /// Play this item (the queue's index).
    Play(usize),
    /// Nothing more: stay at the end.
    Stop,
    /// Nothing more, and quit the app (Quit after Playback).
    Quit,
}

/// The queue and how it moves on.
#[derive(Debug, Clone, Default)]
pub struct Playlist {
    items: Vec<Entry>,
    current: Option<usize>,
    /// Random's order (indexes into `items`) and how far into it playback is.
    order: Vec<usize>,
    random: bool,
    repeat: Repeat,
    quit_after: bool,
    /// A seed for the shuffle (changes each time it's drawn).
    seed: u64,
}

impl Playlist {
    /// An empty queue; `seed` varies the random order (any value).
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self {
            seed: seed | 1,
            ..Self::default()
        }
    }

    /// What's queued.
    #[must_use]
    pub fn items(&self) -> &[Entry] {
        &self.items
    }

    /// The item playing (or last played).
    #[must_use]
    pub fn current(&self) -> Option<usize> {
        self.current
    }

    /// Random on.
    #[must_use]
    pub fn random(&self) -> bool {
        self.random
    }

    /// The repeat mode.
    #[must_use]
    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    /// Quit after Playback on.
    #[must_use]
    pub fn quit_after(&self) -> bool {
        self.quit_after
    }

    /// Replaces the queue with `items`, the first current (Open Folder…, or one file opened).
    pub fn replace(&mut self, items: Vec<Entry>) {
        self.items = items;
        self.current = (!self.items.is_empty()).then_some(0);
        self.reshuffle();
    }

    /// Adds `item` at the end; returns its index.
    pub fn push(&mut self, item: Entry) -> usize {
        self.items.push(item);
        self.reshuffle();
        self.items.len() - 1
    }

    /// Removes the item at `index`; the current one moves with it (none if it was the one removed).
    pub fn remove(&mut self, index: usize) {
        if index >= self.items.len() {
            return;
        }
        self.items.remove(index);
        self.current = match self.current {
            Some(c) if c == index => None,
            Some(c) if c > index => Some(c - 1),
            other => other,
        };
        self.reshuffle();
    }

    /// Empties the queue.
    pub fn clear(&mut self) {
        self.items.clear();
        self.current = None;
        self.order.clear();
    }

    /// Marks `index` as playing (a click in the playlist panel).
    pub fn set_current(&mut self, index: usize) {
        if index < self.items.len() {
            self.current = Some(index);
        }
    }

    /// Random on or off.
    pub fn set_random(&mut self, random: bool) {
        self.random = random;
        self.reshuffle();
    }

    /// The repeat mode.
    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.repeat = repeat;
    }

    /// Quit after Playback on or off.
    pub fn set_quit_after(&mut self, quit_after: bool) {
        self.quit_after = quit_after;
    }

    /// Next (the user's): the following item, going round (as VLC's Next does at the end); `None` when empty.
    #[must_use]
    pub fn next(&self) -> Option<usize> {
        let current = self.current?;
        self.step(current, 1).or_else(|| self.step_wrapping(current, 1))
    }

    /// Previous: the item before, staying at the first.
    #[must_use]
    pub fn previous(&self) -> Option<usize> {
        let current = self.current?;
        self.step(current, -1).or(Some(current))
    }

    /// An item ended: what plays now (Repeat One, the next, round again with Repeat All), or the end.
    #[must_use]
    pub fn at_end(&self) -> AtEnd {
        let Some(current) = self.current else {
            return AtEnd::Stop;
        };
        let next = match self.repeat {
            Repeat::One => Some(current),
            Repeat::All => self.step(current, 1).or_else(|| self.step_wrapping(current, 1)),
            Repeat::Off => self.step(current, 1),
        };
        match next {
            Some(index) => AtEnd::Play(index),
            None if self.quit_after => AtEnd::Quit,
            None => AtEnd::Stop,
        }
    }

    /// The item `by` places from `from` in play order (shuffled with Random), without going round.
    fn step(&self, from: usize, by: isize) -> Option<usize> {
        let order = self.play_order();
        let at = order.iter().position(|&i| i == from)?;
        let to = at.checked_add_signed(by)?;
        order.get(to).copied()
    }

    /// As [`Playlist::step`], going round the ends.
    fn step_wrapping(&self, from: usize, by: isize) -> Option<usize> {
        let order = self.play_order();
        let at = order.iter().position(|&i| i == from)?;
        let len = isize::try_from(order.len()).ok()?;
        let to = (isize::try_from(at).ok()? + by).rem_euclid(len.max(1));
        order.get(usize::try_from(to).ok()?).copied()
    }

    fn play_order(&self) -> Vec<usize> {
        if self.random && self.order.len() == self.items.len() {
            self.order.clone()
        } else {
            (0..self.items.len()).collect()
        }
    }

    /// A new random order, the current item first (so Next goes to an item not yet played).
    fn reshuffle(&mut self) {
        let mut order: Vec<usize> = (0..self.items.len()).collect();
        // Fisher-Yates with a small xorshift: an order to play in, not a secret.
        for i in (1..order.len()).rev() {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 7;
            self.seed ^= self.seed << 17;
            let j = usize::try_from(self.seed % (i as u64 + 1)).unwrap_or(0);
            order.swap(i, j);
        }
        if let Some(current) = self.current
            && let Some(at) = order.iter().position(|&i| i == current)
        {
            order.remove(at);
            order.insert(0, current);
        }
        self.order = order;
    }
}

/// The video files `names` lists, in the order a person would sort them ("2.mkv" before "10.mkv"), for Open
/// Folder…: the C++ app's video kinds, any case.
#[must_use]
pub fn videos_in(mut names: Vec<PathBuf>) -> Vec<PathBuf> {
    const VIDEO: [&str; 7] = ["mkv", "mp4", "m4v", "mov", "avi", "webm", "ts"];
    names.retain(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| VIDEO.contains(&e.to_ascii_lowercase().as_str()))
    });
    names.sort_by(|a, b| natural(&a.to_string_lossy(), &b.to_string_lossy()));
    names
}

/// Compares names with runs of digits as numbers ("Episode 2" before "Episode 10"), case aside.
fn natural(left: &str, right: &str) -> std::cmp::Ordering {
    let (mut lhs, mut rhs) = (left.chars().peekable(), right.chars().peekable());
    loop {
        match (lhs.peek().copied(), rhs.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(lc), Some(rc)) if lc.is_ascii_digit() && rc.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut n = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        n.push(c);
                        it.next();
                    }
                    n
                };
                let (ln, rn) = (take(&mut lhs), take(&mut rhs));
                let (lt, rt) = (ln.trim_start_matches('0'), rn.trim_start_matches('0'));
                let by_number = lt.len().cmp(&rt.len()).then_with(|| lt.cmp(rt));
                if by_number != std::cmp::Ordering::Equal {
                    return by_number;
                }
            }
            (Some(lc), Some(rc)) => {
                let by_letter = lc.to_lowercase().cmp(rc.to_lowercase());
                if by_letter != std::cmp::Ordering::Equal {
                    return by_letter;
                }
                lhs.next();
                rhs.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three() -> Playlist {
        let mut p = Playlist::new(42);
        p.replace(vec![
            Entry::File("/v/a.mkv".into()),
            Entry::File("/v/b.mkv".into()),
            Entry::Link("http://tv.example/c.m3u8".into()),
        ]);
        p
    }

    #[test]
    fn next_and_previous_move_along_and_next_goes_round() {
        let mut p = three();
        assert_eq!(p.current(), Some(0));
        assert_eq!(p.previous(), Some(0), "the first stays first");
        assert_eq!(p.next(), Some(1));
        p.set_current(2);
        assert_eq!(p.next(), Some(0), "Next at the end goes round, as VLC's");
        assert_eq!(p.previous(), Some(1));
        assert_eq!(Playlist::new(1).next(), None, "empty");
    }

    #[test]
    fn at_the_end_of_an_item_repeat_decides() {
        let mut p = three();
        p.set_current(2);
        assert_eq!(p.at_end(), AtEnd::Stop, "the queue is over");
        p.set_quit_after(true);
        assert_eq!(p.at_end(), AtEnd::Quit);
        p.set_repeat(Repeat::All);
        assert_eq!(p.at_end(), AtEnd::Play(0), "round again");
        p.set_repeat(Repeat::One);
        assert_eq!(p.at_end(), AtEnd::Play(2), "the same again");
        p.set_repeat(Repeat::Off);
        p.set_current(0);
        assert_eq!(p.at_end(), AtEnd::Play(1));
    }

    #[test]
    fn random_plays_each_item_once_before_any_repeats() {
        let mut p = Playlist::new(7);
        p.replace((0..20).map(|n| Entry::File(format!("/v/{n}.mkv").into())).collect());
        p.set_random(true);
        let mut seen = vec![p.current().unwrap()];
        while let AtEnd::Play(next) = p.at_end() {
            p.set_current(next);
            seen.push(next);
        }
        let mut sorted = seen.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..20).collect::<Vec<_>>(), "each once: {seen:?}");
        assert_ne!(seen, (0..20).collect::<Vec<_>>(), "shuffled");
    }

    #[test]
    fn removing_keeps_the_current_item_and_its_place() {
        let mut p = three();
        p.set_current(2);
        p.remove(0);
        assert_eq!(p.current(), Some(1));
        assert_eq!(p.items()[1].title(), "http://tv.example/c.m3u8");
        p.remove(1);
        assert_eq!(p.current(), None, "the playing one was removed");
        p.remove(9);
        assert_eq!(p.items().len(), 1);
    }

    #[test]
    fn a_folder_gives_its_videos_in_a_persons_order() {
        let names: Vec<PathBuf> = [
            "Episode 10.mkv",
            "Episode 2.MKV",
            "notes.txt",
            "Episode 1.mp4",
            "cover.jpg",
            "episode 3.webm",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let videos: Vec<String> = videos_in(names).iter().map(|p| p.display().to_string()).collect();
        assert_eq!(
            videos,
            ["Episode 1.mp4", "Episode 2.MKV", "episode 3.webm", "Episode 10.mkv"]
        );
    }
}
