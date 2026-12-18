//! Window-local motion hints. No display fallback, screenshots, audio,
//! input handles or model calls on the capture thread.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use cua_driver_sdk::current_mac_os_permission_status;
use platform_macos::capture_consent::direct_capture_consented;
use screencapturekit::cm::SCFrameStatus;
use screencapturekit::prelude::{
    CMSampleBuffer, CMSampleBufferExt, CMSampleBufferSCExt, CMTime, ErrorHandler, PixelFormat,
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamOutputType,
};

use super::Window;
use super::motion::{HEIGHT, Luma, QUIET, Samples, WIDTH};
use crate::timing::Timing;

// Closing invalidates the slot synchronously, including for callbacks
// already in flight. OS startup and shutdown can both block.
struct Feed {
    samples: Mutex<Option<Samples>>,
    cancelled: Arc<AtomicBool>,
    stop: mpsc::Sender<()>,
    // At most one wakeup, never a queue of pixels.
    changed: mpsc::SyncSender<()>,
}

impl Feed {
    fn open(&self) -> bool {
        !self.cancelled.load(Ordering::Acquire) && self.samples.lock().is_ok_and(|s| s.is_some())
    }

    fn close(&self) {
        if let Ok(mut slot) = self.samples.lock()
            && slot.take().is_some()
        {
            let _ = self.stop.send(());
            let _ = self.changed.try_send(());
        }
    }

    fn record(&self, sample: CMSampleBuffer) {
        match sample.frame_status() {
            // The Swift bridge can return None for an NSNumber-backed
            // status. Require a valid, timestamped image even in that case.
            Some(SCFrameStatus::Complete) | None
                if self.open() && sample.is_valid() && sample.data_is_ready() => {}
            Some(SCFrameStatus::Stopped | SCFrameStatus::Blank | SCFrameStatus::Suspended) => {
                self.close();
                return;
            }
            _ => return,
        }
        let Some(stamp) = sample.display_time() else {
            return;
        };
        let Some(buffer) = sample.image_buffer() else {
            return;
        };
        let Ok(pixels) = buffer.lock_read_only() else {
            return;
        };
        if (pixels.width(), pixels.height()) != (WIDTH, HEIGHT) {
            self.close();
            return;
        }
        if let Some(luma) = Luma::from_bgra(pixels.as_slice(), pixels.bytes_per_row()) {
            self.push(stamp, luma);
        }
    }

    fn push(&self, stamp: u64, luma: Luma) {
        if let Ok(mut slot) = self.samples.lock()
            && let Some(samples) = slot.as_mut()
            && !self.cancelled.load(Ordering::Acquire)
        {
            samples.push(stamp, luma, Instant::now());
            let _ = self.changed.try_send(());
        }
    }
}

fn start(target: &Window, feed: &Arc<Feed>) -> Option<SCStream> {
    let permissions = current_mac_os_permission_status();
    if !permissions.accessibility
        || !permissions.screen_recording
        || !direct_capture_consented()
        || !feed.open()
    {
        return None;
    }
    let window = SCShareableContent::get()
        .ok()?
        .windows()
        .into_iter()
        .find(|w| {
            u64::from(w.window_id()) == target.id
                && w.is_on_screen()
                && w.owning_application().is_some_and(|app| {
                    u32::try_from(app.process_id()) == Ok(target.pid)
                        && app.bundle_identifier() == target.bundle
                })
        })?;
    let filter = SCContentFilter::create().with_window(&window).build();
    let config = SCStreamConfiguration::new()
        .with_width(WIDTH as u32)
        .with_height(HEIGHT as u32)
        .with_scales_to_fit(true)
        .with_preserves_aspect_ratio(false)
        .with_includes_child_windows(false)
        .with_ignores_shadows_single_window(true)
        .with_captures_audio(false)
        .with_captures_microphone(false)
        .with_shows_cursor(false)
        .with_pixel_format(PixelFormat::BGRA)
        .with_minimum_frame_interval(&CMTime::new(1, 60))
        .with_queue_depth(3);
    let errors = Arc::clone(feed);
    let mut stream =
        SCStream::new_with_delegate(&filter, &config, ErrorHandler::new(move |_| errors.close()));
    let frames = Arc::clone(feed);
    stream.add_output_handler(
        move |sample: CMSampleBuffer, _: SCStreamOutputType| frames.record(sample),
        SCStreamOutputType::Screen,
    )?;
    if !feed.open() {
        return None;
    }
    stream.start_capture().ok()?;
    Some(stream)
}

pub(super) struct Watch {
    target: Window,
    feed: Arc<Feed>,
    wake: mpsc::Receiver<()>,
}

impl Watch {
    pub(super) fn arm(target: &Window, cancelled: Arc<AtomicBool>) -> Self {
        let (watch, closed) = Self::new(target.clone(), cancelled);
        let feed = &watch.feed;
        let capture = Arc::clone(feed);
        let window = target.clone();
        let spawned = thread::Builder::new()
            .name("hyprdrv-motion".into())
            .spawn(move || {
                let mut timer = Timing::new();
                if let Some(stream) = start(&window, &capture) {
                    timer.mark("preview_started");
                    while capture.open()
                        && matches!(
                            closed.recv_timeout(Duration::from_millis(50)),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        )
                    {}
                    capture.close();
                    let _ = stream.stop_capture();
                } else {
                    capture.close();
                    timer.mark("preview_unavailable");
                }
            });
        if spawned.is_err() {
            feed.close();
        }
        watch
    }

    fn new(target: Window, cancelled: Arc<AtomicBool>) -> (Self, mpsc::Receiver<()>) {
        let (stop, closed) = mpsc::channel();
        let (changed, wake) = mpsc::sync_channel(1);
        let feed = Arc::new(Feed {
            samples: Mutex::new(Some(Samples::default())),
            cancelled,
            stop,
            changed,
        });
        (Self { target, feed, wake }, closed)
    }

    pub(super) fn matches(&self, target: &Window) -> bool {
        self.target.same_target(target)
    }

    pub(super) fn reset(&self) {
        if let Ok(mut slot) = self.feed.samples.lock()
            && let Some(samples) = slot.as_mut()
        {
            samples.reset();
        }
    }

    pub(super) fn settled(&self) -> bool {
        self.feed.samples.lock().is_ok_and(|slot| {
            slot.as_ref().and_then(|s| s.remaining(Instant::now())) == Some(Duration::ZERO)
        })
    }

    // Only visual refreshes enter here. Keep polling AX as well so small
    // controls and text edits need not exceed a whole-image threshold.
    pub(super) fn wait(&self, timeout: Duration, mut ax: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        let mut timer = Timing::new();
        let mut hinted = None;
        let mut waiting = false;
        loop {
            let remaining = {
                // If a running stream stops during the wait, finish this
                // interval with a fresh Cua read. Never pay the wait twice.
                let Ok(slot) = self.feed.samples.lock() else {
                    return waiting;
                };
                let Some(samples) = slot.as_ref().filter(|s| s.ready()) else {
                    return waiting;
                };
                samples.remaining(Instant::now())
            };
            if self.feed.cancelled.load(Ordering::Acquire) {
                return true;
            }
            if hinted.is_none() && ax() {
                hinted = Some(Instant::now());
            }
            let delay = remaining.unwrap_or_else(|| {
                let wait = timeout.saturating_sub(start.elapsed());
                // Layout can fire just before the first rendered frame.
                hinted.map_or(wait, |at| wait.min(QUIET.saturating_sub(at.elapsed())))
            });
            if delay.is_zero() {
                timer.mark(if remaining.is_some() {
                    "preview_settled"
                } else {
                    "preview_poll"
                });
                return true;
            }
            waiting = true;
            // Wake immediately on a new sample. Limit quiet waits so
            // cancellation and AX notifications still get serviced.
            let _ = self.wake.recv_timeout(delay.min(Duration::from_millis(12)));
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.feed.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic() -> (Watch, mpsc::Receiver<()>) {
        Watch::new(
            Window {
                id: 21,
                pid: 7,
                bundle: "example.editor".into(),
                app: "Editor".into(),
                active: true,
            },
            Arc::new(AtomicBool::new(false)),
        )
    }

    fn emit(feed: &Feed, stamp: u64, value: u8) {
        let mut bgra = [0; WIDTH * HEIGHT * 4];
        // Six preview pixels. Whole-window brightness alone would miss this.
        bgra[100..124].fill(value);
        feed.push(stamp, Luma::from_bgra(&bgra, WIDTH * 4).unwrap());
    }

    #[test]
    fn unavailable_stream_leaves_ax_wake_intact() {
        let (watch, _rx) = synthetic();
        assert!(!watch.wait(Duration::ZERO, || panic!("consumed AX before startup")));
        watch.feed.close();
        assert!(!watch.wait(Duration::ZERO, || panic!("consumed AX after failure")));
    }

    #[test]
    fn preview_lifetime_is_bound_to_one_window_and_discards_late_samples() {
        let (watch, closed) = synthetic();
        for other in [
            Window {
                pid: 42,
                ..watch.target.clone()
            },
            Window {
                id: 31,
                ..watch.target.clone()
            },
            Window {
                bundle: "unrelated".into(),
                ..watch.target.clone()
            },
        ] {
            assert!(!watch.matches(&other));
        }
        let feed = watch.feed.clone();
        emit(&feed, 1, 0);
        emit(&feed, 2, 200);
        emit(&feed, 3, 200);
        assert!(watch.settled());
        watch.reset();
        assert!(!watch.settled());
        drop(watch);
        assert!(closed.try_recv().is_ok());
        emit(&feed, 4, 0);
        assert!(feed.samples.lock().unwrap().is_none());
        assert!(!feed.open());
    }

    #[test]
    fn a_burst_queues_only_one_wakeup_and_observes_the_latest_state() {
        let (watch, _rx) = synthetic();
        for n in 0..100 {
            emit(&watch.feed, n, if n % 2 == 0 { 180 } else { 0 });
        }
        emit(&watch.feed, 100, 0);
        assert!(watch.settled());
        assert_eq!(watch.wake.try_iter().count(), 1);
        watch.reset();
        assert!(!watch.settled());
    }

    #[test]
    fn cancel_during_preview_wait_stops_without_another_ax_poll() {
        let (watch, _rx) = synthetic();
        emit(&watch.feed, 1, 0);
        let mut calls = 0;
        assert!(watch.wait(Duration::from_secs(5), || {
            calls += 1;
            watch.feed.cancelled.store(true, Ordering::Release);
            false
        }));
        assert_eq!(calls, 1);
        assert!(!watch.feed.open());
    }

    #[test]
    #[ignore = "timed synthetic replay, run with just check-motion"]
    fn replay_motion() {
        // Use the real BGRA conversion, latest-frame slot and waiting code.
        // No real window, screen permission, input event or provider is needed.
        for (case, frames) in [
            ("button", &[180, 180][..]),
            ("animation", &[40, 80, 120, 160, 200, 200][..]),
            ("no more frames", &[220][..]),
            (
                "continuous",
                &[40, 80, 120, 160, 200, 240, 40, 80, 120, 160][..],
            ),
        ] {
            let mut times = Vec::new();
            for _ in 0..7 {
                let (watch, _rx) = synthetic();
                emit(&watch.feed, 1, 0);
                let feed = watch.feed.clone();
                let start = Instant::now();
                emit(&feed, 2, frames[0]);
                let writer = thread::spawn(move || {
                    for (n, &gray) in frames[1..].iter().enumerate() {
                        thread::sleep(Duration::from_millis(16));
                        emit(&feed, n as u64 + 3, gray);
                    }
                });
                assert!(watch.wait(Duration::from_millis(65), || false));
                times.push(start.elapsed());
                writer.join().unwrap();
            }
            times.sort_unstable();
            eprintln!("{case}: median {:?} to Cua read request", times[3]);
        }
    }
}
