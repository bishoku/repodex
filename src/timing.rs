//! Opt-in phase timings. Only static labels and numeric fields belong here.
use std::time::Instant;

pub(crate) struct Timer(&'static str, Option<Instant>);

impl Timer {
    pub fn start(phase: &'static str) -> Self {
        Self(
            phase,
            tracing::enabled!(tracing::Level::DEBUG).then(Instant::now),
        )
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(start) = self.1 {
            tracing::debug!(
                phase = self.0,
                elapsed_us = start.elapsed().as_micros() as u64,
                "phase elapsed"
            );
        }
    }
}
