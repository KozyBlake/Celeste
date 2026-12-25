//! Says the first of many like things at once, and the rest together.
//!
//! A raid can make the same thing happen a hundred times in a minute, and a
//! message for each buries the one that matters.

use std::time::{Duration, Instant};

/// How long what follows is gathered before it is said.
pub const TOGETHER: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub struct Gatherer<T> {
    waiting: Vec<T>,
    last_said: Option<Instant>,
}

impl<T> Default for Gatherer<T> {
    fn default() -> Self {
        Gatherer { waiting: Vec::new(), last_said: None }
    }
}

impl<T> Gatherer<T> {
    /// Gives `item` back when nothing has been said for a while, to be said
    /// now. Otherwise it is kept for [`Gatherer::take_due`].
    pub fn add(&mut self, item: T, now: Instant) -> Option<T> {
        if self.waiting.is_empty() && self.may_speak(now) {
            self.last_said = Some(now);
            return Some(item);
        }
        self.waiting.push(item);
        None
    }

    /// Everything gathered, once it is time to say it.
    pub fn take_due(&mut self, now: Instant) -> Vec<T> {
        if self.waiting.is_empty() || !self.may_speak(now) {
            return Vec::new();
        }
        self.last_said = Some(now);
        std::mem::take(&mut self.waiting)
    }

    pub fn is_waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    fn may_speak(&self, now: Instant) -> bool {
        self.last_said.is_none_or(|last| now.saturating_duration_since(last) >= TOGETHER)
    }
}

/// `lines`, or as many as anybody will read and how many more there are.
pub fn first_lines(lines: &[String], most: usize) -> String {
    let mut text = lines.iter().take(most).cloned().collect::<Vec<_>>().join("\n");
    if lines.len() > most {
        text.push_str(&format!("\nand {} more", lines.len() - most));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_is_said_at_once_and_the_rest_together() {
        let (start, mut gatherer) = (Instant::now(), Gatherer::default());
        assert_eq!(gatherer.add(1, start), Some(1));
        assert_eq!(gatherer.add(2, start), None);
        assert_eq!(gatherer.add(3, start + Duration::from_secs(30)), None);
        assert!(gatherer.take_due(start + Duration::from_secs(59)).is_empty() && gatherer.is_waiting());
        // Late, but never ahead of what is still waiting.
        assert_eq!(gatherer.add(4, start + TOGETHER), None);
        assert_eq!(gatherer.take_due(start + TOGETHER), [2, 3, 4]);
        assert!(!gatherer.is_waiting() && gatherer.take_due(start + TOGETHER * 3).is_empty());
        assert_eq!(gatherer.add(5, start + TOGETHER), None, "something was just said");
        assert_eq!(gatherer.take_due(start + TOGETHER * 2), [5]);
        assert_eq!(gatherer.add(6, start + TOGETHER * 3), Some(6));
    }

    #[test]
    fn a_long_list_says_how_much_is_left_out() {
        let lines: Vec<String> = (1..=5).map(|n| n.to_string()).collect();
        assert_eq!(first_lines(&lines, 5), "1\n2\n3\n4\n5");
        assert_eq!(first_lines(&lines, 3), "1\n2\n3\nand 2 more");
    }
}
