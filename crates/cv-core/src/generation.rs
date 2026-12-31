//! Generations (AGENTS.md section 6): work that can be overtaken (a search, a probe, a page load) takes a [`Ticket`]
//! when it starts; anything that cancels or replaces it bumps the [`Generation`], and a late result whose ticket is
//! no longer current is dropped.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A counter shared by the owner of some work and the tickets it hands out.
#[derive(Debug, Clone, Default)]
pub struct Generation(Arc<AtomicU64>);

impl Generation {
    /// A new counter.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts new work: earlier tickets stop being current, and the returned one is.
    #[must_use]
    pub fn bump(&self) -> Ticket {
        let value = self.0.fetch_add(1, Ordering::AcqRel) + 1;
        Ticket {
            counter: self.clone(),
            value,
        }
    }

    /// Cancels the current work without starting new work.
    pub fn cancel(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
}

/// Proof that some work belongs to one generation.
#[derive(Debug, Clone)]
pub struct Ticket {
    counter: Generation,
    value: u64,
}

impl Ticket {
    /// Whether nothing has replaced or cancelled this work since it started. Check it again right before acting on
    /// the result, on the thread that acts.
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.counter.0.load(Ordering::Acquire) == self.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_load_makes_the_older_result_stale() {
        let generation = Generation::new();
        let first = generation.bump();
        assert!(first.is_current());
        let second = generation.bump();
        assert!(!first.is_current());
        assert!(second.is_current());
    }

    #[test]
    fn cancel_makes_every_ticket_stale() {
        let generation = Generation::new();
        let ticket = generation.bump();
        generation.cancel();
        assert!(!ticket.is_current());
    }

    #[test]
    fn tickets_work_across_threads() {
        let generation = Generation::new();
        let ticket = generation.bump();
        let handle = std::thread::spawn(move || ticket.is_current());
        assert!(handle.join().unwrap());
    }
}
