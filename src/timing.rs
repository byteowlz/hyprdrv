//! Opt-in worker timings. Use fixed phase literals only, never request data.
use std::io::{self, Write};
use std::sync::OnceLock;
use std::time::Instant;

pub(crate) struct Timing {
    clock: Option<(Instant, Instant)>,
}

impl Timing {
    pub(crate) fn new() -> Self {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        let enabled = ENABLED.get_or_init(|| std::env::var("HYPRDRV_TIMING").as_deref() == Ok("1"));
        let clock = enabled.then(|| {
            let now = Instant::now();
            (now, now)
        });
        Self { clock }
    }

    pub(crate) fn mark(&mut self, phase: &'static str) {
        let Some((start, previous)) = &mut self.clock else {
            return;
        };
        let now = Instant::now();
        let elapsed_us = now.duration_since(*previous).as_micros();
        let total_us = now.duration_since(*start).as_micros();
        *previous = now;
        let _ = writeln!(
            io::stderr(),
            "hyprdrv timing phase={phase} elapsed_us={elapsed_us} total_us={total_us}"
        );
    }
}
