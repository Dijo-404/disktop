use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<Shared>);

#[derive(Debug, Default)]
struct Shared {
    cancelled: Mutex<bool>,
    changed: Condvar,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        *self
            .0
            .cancelled
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
        self.0.changed.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        *self
            .0
            .cancelled
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let guard = self
            .0
            .cancelled
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *self
            .0
            .changed
            .wait_timeout_while(guard, timeout, |cancelled| !*cancelled)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn clones_share_one_cancellation() {
        let token = CancelToken::new();
        let clone = token.clone();
        assert!(!clone.is_cancelled());
        assert!(clone.is_same(&token));
        assert!(!clone.is_same(&CancelToken::new()));
        assert!(!clone.wait_timeout(Duration::from_millis(1)));
        token.cancel();
        assert!(clone.is_cancelled());
        assert!(clone.wait_timeout(Duration::from_secs(60)));
        assert!(!CancelToken::new().is_cancelled());
    }

    #[test]
    fn cancelling_wakes_a_waiter_at_once() {
        let token = CancelToken::new();
        let waiter = token.clone();
        let started = Instant::now();
        let thread = std::thread::spawn(move || waiter.wait_timeout(Duration::from_secs(60)));
        token.cancel();
        assert!(thread.join().unwrap());
        assert!(started.elapsed() < Duration::from_secs(30));
    }
}
