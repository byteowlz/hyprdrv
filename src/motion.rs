//! Motion is a scheduling hint only. The worker always obtains the next
//! full image, controls and execution handles together from Cua.
use std::time::{Duration, Instant};

pub(super) const WIDTH: usize = 64;
pub(super) const HEIGHT: usize = 36;
const PIXELS: usize = WIDTH * HEIGHT;
pub(super) const QUIET: Duration = Duration::from_millis(35);
const LIMIT: Duration = Duration::from_millis(120);

pub(super) struct Luma([u8; PIXELS]);

impl Luma {
    pub(super) fn from_bgra(data: &[u8], stride: usize) -> Option<Self> {
        if stride < WIDTH * 4 || data.len() < stride.checked_mul(HEIGHT)? {
            return None;
        }
        let mut out = [0; PIXELS];
        for (src, dst) in data.chunks_exact(stride).zip(out.chunks_exact_mut(WIDTH)) {
            for (p, value) in src.chunks_exact(4).zip(dst) {
                let b = u16::from(p[0]);
                let g = u16::from(p[1]);
                let r = u16::from(p[2]);
                *value = ((77 * r + 150 * g + 29 * b + 128) >> 8) as u8;
            }
        }
        Some(Self(out))
    }

    fn moving(&self, next: &Self) -> bool {
        let mut total = 0usize;
        let mut contrast = 0;
        for (&before, &after) in self.0.iter().zip(&next.0) {
            let delta = before.abs_diff(after);
            total += usize::from(delta);
            contrast += usize::from(delta >= 32);
        }
        // Mean difference above 2.5, or a small high-contrast change.
        // A newly visible button can be less than 1% of the window.
        total * 2 > 5 * PIXELS || contrast >= 4
    }
}

struct Motion {
    first: Instant,
    last: Instant,
    steady: bool,
}

#[derive(Default)]
pub(super) struct Samples {
    latest: Option<(u64, Luma)>,
    motion: Option<Motion>,
}

impl Samples {
    pub(super) fn push(&mut self, display_time: u64, next: Luma, now: Instant) {
        if let Some((previous, pixels)) = &self.latest {
            if display_time <= *previous {
                return;
            }
            if pixels.moving(&next) {
                let motion = self.motion.get_or_insert(Motion {
                    first: now,
                    last: now,
                    steady: false,
                });
                motion.last = now;
                motion.steady = false;
            } else if let Some(motion) = &mut self.motion {
                motion.steady = true;
            }
        }
        self.latest = Some((display_time, next));
    }

    // Consume previous hints at each observation and immediately before
    // input. Keep the latest pixels as the baseline for the next transition.
    pub(super) fn reset(&mut self) {
        self.motion = None;
    }

    pub(super) fn ready(&self) -> bool {
        self.latest.is_some()
    }

    // None means no significant change. Zero means take the real read now.
    // A static surface may stop emitting frames entirely.
    pub(super) fn remaining(&self, now: Instant) -> Option<Duration> {
        let m = self.motion.as_ref()?;
        if m.steady {
            return Some(Duration::ZERO);
        }
        Some(
            LIMIT
                .saturating_sub(now.duration_since(m.first))
                .min(QUIET.saturating_sub(now.duration_since(m.last))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray(value: u8) -> Luma {
        Luma([value; PIXELS])
    }

    #[test]
    fn padded_bgra_ignores_alpha_and_row_padding() {
        let stride = WIDTH * 4 + 128;
        let mut data = vec![255; stride * HEIGHT];
        data[..4].copy_from_slice(&[0, 0, 255, 0]);
        data[stride..stride + 4].copy_from_slice(&[0, 255, 0, 0]);
        let luma = Luma::from_bgra(&data, stride).unwrap();
        assert_eq!(
            [luma.0[0], luma.0[WIDTH], luma.0[PIXELS - 1]],
            [77, 149, 255]
        );
        assert!(Luma::from_bgra(&data, WIDTH * 4 - 1).is_none());
        assert!(Luma::from_bgra(&data[..data.len() - 1], stride).is_none());
        assert!(Luma::from_bgra(&data, usize::MAX).is_none());
    }

    #[test]
    fn first_frame_noise_and_out_of_order_samples_cannot_wake_a_read() {
        let time = Instant::now();
        let mut samples = Samples::default();
        assert!(!samples.ready());
        samples.push(10, gray(0), time);
        let mut edge = gray(2);
        edge.0[..PIXELS / 2].fill(3);
        samples.push(11, edge, time);
        samples.push(10, gray(250), time);
        samples.push(11, gray(250), time);
        samples.push(12, gray(3), time);
        assert!(samples.ready());
        assert_eq!(samples.remaining(time), None);
    }

    #[test]
    fn a_small_control_can_wake_the_sampler_but_one_noisy_pixel_cannot() {
        let start = Instant::now();
        let mut samples = Samples::default();
        samples.push(1, gray(60), start);
        let mut noise = gray(60);
        noise.0[3] = 255;
        samples.push(2, noise, start);
        assert!(samples.remaining(start).is_none());
        let mut control = gray(60);
        control.0[75..81].fill(200);
        samples.push(3, control, start);
        assert_eq!(samples.remaining(start), Some(QUIET));
    }

    #[test]
    fn newest_motion_overrides_an_earlier_settle_and_resets_after_read() {
        let mut samples = Samples::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        samples.push(1, gray(0), start);
        samples.push(2, gray(80), at(16));
        samples.push(3, gray(81), at(32));
        assert_eq!(samples.remaining(at(32)), Some(Duration::ZERO));
        samples.push(4, gray(190), at(48));
        assert_eq!(samples.remaining(at(48)), Some(QUIET));
        samples.push(3, gray(190), at(49));
        assert_eq!(samples.remaining(at(82)), Some(Duration::from_millis(1)));
        assert_eq!(samples.remaining(at(83)), Some(Duration::ZERO));
        samples.reset();
        assert_eq!(samples.remaining(at(100)), None);
        samples.push(5, gray(90), at(101));
        assert_eq!(samples.remaining(at(101)), Some(QUIET));
    }

    #[test]
    fn unending_animation_does_not_extend_the_sampling_budget() {
        let mut samples = Samples::default();
        let start = Instant::now();
        samples.push(1, gray(0), start);
        for n in 0..=12 {
            let time = start + Duration::from_millis(10 * n);
            samples.push(2 + n, gray(if n % 2 == 0 { 180 } else { 0 }), time);
            assert_eq!(
                samples.remaining(time),
                Some(QUIET.min(Duration::from_millis(120 - 10 * n)))
            );
        }
    }
}
