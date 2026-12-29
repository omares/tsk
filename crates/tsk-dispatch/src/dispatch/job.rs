//! What one piece of work off the board's event loop came to.

use std::sync::{Arc, Mutex};

/// The board holds one clone and asks for the result, the worker finishes the other.
#[derive(Debug)]
pub struct Job<T>(Arc<Mutex<Option<T>>>);

// By hand: a derive would ask the same of `T`.
impl<T> Default for Job<T> {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }
}

impl<T> Clone for Job<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Job<T> {
    pub fn finish(&self, result: T) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
    }

    pub fn take(&self) -> Option<T> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}
