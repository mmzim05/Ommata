//! How background threads ask the UI to draw again, without knowing which
//! UI toolkit is behind it.

use std::sync::Arc;

/// Calls the function it was made from, from any thread.
#[derive(Clone)]
pub struct Waker(Arc<dyn Fn() + Send + Sync>);

impl Waker {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(wake))
    }

    /// A waker nobody listens to, for tests.
    #[cfg(test)]
    pub fn silent() -> Self {
        Self::new(|| {})
    }

    pub fn wake(&self) {
        (self.0)();
    }
}
