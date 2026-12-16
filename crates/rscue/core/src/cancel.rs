//! Cooperative cancellation for long-running evaluation.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A cancellation flag shared between a caller and the evaluation it started.
///
/// Clones share one flag. The default token can never be cancelled, so code that
/// does not need cancellation pays one branch on a `None` per check and no
/// allocation. Evaluation polls [`CancelToken::is_cancelled`] at its unit-of-work
/// boundaries (each vertex and expression) with a relaxed atomic load, and unwinds
/// by producing bottoms until it reaches the entry point, which reports the
/// cancellation as an error.
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    flag: Option<Arc<AtomicBool>>,
}

impl CancelToken {
    /// Creates a token that can be cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self {
            flag: Some(Arc::new(AtomicBool::new(false))),
        }
    }

    /// Asks every evaluation holding a clone of this token to stop.
    ///
    /// Has no effect on a token from [`CancelToken::default`].
    pub fn cancel(&self) {
        if let Some(flag) = &self.flag {
            flag.store(true, Ordering::Relaxed);
        }
    }

    /// Returns `true` once [`CancelToken::cancel`] was called on any clone.
    #[inline]
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.flag
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::CancelToken;

    #[test]
    fn default_token_is_inert() {
        let token = CancelToken::default();
        token.cancel();
        assert!(!token.is_cancelled());
    }

    #[test]
    fn clones_share_the_flag() {
        let token = CancelToken::new();
        let clone = token.clone();
        assert!(!clone.is_cancelled());
        token.cancel();
        assert!(clone.is_cancelled());
    }
}
