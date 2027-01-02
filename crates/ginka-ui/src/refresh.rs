//! Keeping a slow refresh to one at a time, however often it is asked for.
//!
//! The workspace list is a `git status` per worktree, and the daemon announces
//! each thing that makes it stale on its own: ten worktrees whose status moved
//! are ten announcements. One refresh that starts after the last of them
//! answers for all ten.

/// Whether a refresh is running, and whether one is owed after it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Refresh {
    running: bool,
    owed: bool,
}

impl Refresh {
    /// Something changed. `true` when the caller is to start the refresh;
    /// otherwise the one running is followed by another, because it may have
    /// read past what changed already.
    pub fn ask(&mut self) -> bool {
        if self.running {
            self.owed = true;
            return false;
        }
        self.running = true;
        true
    }

    /// The refresh finished. `true` when the caller is to run it again.
    pub fn finished(&mut self) -> bool {
        self.running = std::mem::take(&mut self.owed);
        self.running
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_is_answered_by_the_refresh_running_and_one_after_it() {
        let mut refresh = Refresh::default();
        assert!(refresh.ask());
        for _ in 0..10 {
            assert!(!refresh.ask());
        }
        assert!(refresh.finished(), "what changed meanwhile is read");
        assert!(!refresh.finished(), "and read once");
        assert!(refresh.ask(), "the next change starts one again");
    }
}
