//! Each recording owns its channels and its socket. Dropping the panel's
//! handle cancels the worker and makes late messages unreachable.
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use objc2_av_foundation::{AVAuthorizationStatus as Access, AVCaptureDevice, AVMediaTypeAudio};

#[path = "ears.rs"]
mod ears;
#[path = "mic.rs"]
mod mic;

pub const LIMIT: u64 = 25;
const CANCELLED: &str = "Cancelled";
const DENIED: &str =
    "Allow microphone access in System Settings → Privacy & Security → Microphone.";

pub fn check() -> Result<(), String> {
    ears::Session::connect()?;
    println!("eaRS is ready on 127.0.0.1:8765. No microphone opened.");
    Ok(())
}

// Only called on a deliberate start gesture. A permission dialog can take
// focus, so the first grant always requires a fresh gesture to record.
#[allow(unsafe_code)]
fn permission() -> Result<(), &'static str> {
    // SAFETY: the AVFoundation audio constant is a supported media type.
    // The no-op completion captures nothing and can run on any queue.
    unsafe {
        let audio = AVMediaTypeAudio.ok_or(DENIED)?;
        match AVCaptureDevice::authorizationStatusForMediaType(audio) {
            Access::Authorized => Ok(()),
            Access::NotDetermined => {
                let done = block2::RcBlock::new(|_| {});
                AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &done);
                Err("Allow microphone access, then start again.")
            }
            _ => Err(DENIED),
        }
    }
}

pub enum Update {
    Listening,
    Meter(f32),
    Preview(String),
    Finishing,
    Done(Result<String, &'static str>),
}

pub struct Recording {
    stop: Sender<Instant>,
    pub updates: Receiver<Update>,
}

impl Recording {
    pub fn start() -> Result<Self, &'static str> {
        permission()?;
        let (stop, signal) = mpsc::channel();
        let (tx, updates) = mpsc::channel();
        thread::Builder::new()
            .name("eaRS transcription".into())
            .spawn(move || {
                let result = record(&signal, &tx);
                let _ = tx.send(Update::Done(result));
            })
            .map_err(|_| "Could not start the audio worker")?;
        Ok(Self { stop, updates })
    }

    pub fn finish(&self) {
        let _ = self.stop.send(Instant::now());
    }

    #[cfg(test)]
    pub fn synthetic() -> (Self, Receiver<Instant>, Sender<Update>) {
        let (stop, signal) = mpsc::channel();
        let (tx, updates) = mpsc::channel();
        (Self { stop, updates }, signal, tx)
    }
}

fn release(signal: &Receiver<Instant>) -> Result<Option<Instant>, &'static str> {
    match signal.try_recv() {
        Ok(time) => Ok(Some(time)),
        Err(TryRecvError::Disconnected) => Err(CANCELLED),
        Err(TryRecvError::Empty) => Ok(None),
    }
}

fn cutoff(
    signal: &Receiver<Instant>,
    deadline: Instant,
    last_sent: Instant,
) -> Result<Option<Instant>, &'static str> {
    let released = release(signal)?;
    if released.unwrap_or_else(Instant::now) >= deadline {
        return Err("25 second limit reached. Try a shorter command.");
    }
    // A delayed stop signal must not finalize audio beyond the gesture.
    if released.is_some_and(|at| at < last_sent || cancelled(signal)) {
        return Err(CANCELLED);
    }
    Ok(released)
}

// Once the first release has been consumed only a live, empty channel may drain.
fn cancelled(signal: &Receiver<Instant>) -> bool {
    !matches!(signal.try_recv(), Err(TryRecvError::Empty))
}

fn record(signal: &Receiver<Instant>, tx: &Sender<Update>) -> Result<String, &'static str> {
    // Do not race a previous capture still winding down after a focus change.
    static DEVICE: Mutex<()> = Mutex::new(());
    let guard = DEVICE
        .try_lock()
        .map_err(|_| "Microphone busy. Try again.")?;
    if release(signal)?.is_some() {
        return Err(CANCELLED);
    }
    let mut timing = crate::timing::Timing::new();
    let mut session = ears::Session::connect()?;
    timing.mark("ears_connect");
    if release(signal)?.is_some() {
        return Err("Hold Space until the microphone is ready.");
    }
    let input = mic::start()?;
    timing.mark("mic_open");
    if release(signal)?.is_some() {
        return Err(CANCELLED);
    }
    let mut last_sent = Instant::now();
    let deadline = last_sent + Duration::from_secs(LIMIT);
    tx.send(Update::Listening).map_err(|_| CANCELLED)?;
    let tail = loop {
        let pending = input.read()?;
        if let Some(at) = cutoff(signal, deadline, last_sent)? {
            break input.finish(at, pending)?;
        }
        if let Some((at, pcm)) = pending {
            session.send(&pcm)?;
            last_sent = at;
            let power = pcm.iter().map(|x| x * x).sum::<f32>() / pcm.len() as f32;
            tx.send(Update::Meter(power.sqrt()))
                .map_err(|_| CANCELLED)?;
        } else {
            thread::sleep(Duration::from_millis(3));
        }
        if let Some(text) = session.poll()? {
            tx.send(Update::Preview(text)).map_err(|_| CANCELLED)?;
        }
    };
    timing.mark("capture");
    drop(guard);
    tx.send(Update::Finishing).map_err(|_| CANCELLED)?;
    for packet in tail {
        if cancelled(signal) {
            return Err(CANCELLED);
        }
        session.send(&packet)?;
    }
    let result = session.finish(|| cancelled(signal));
    timing.mark("ears_finalize");
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_is_distinct_from_cancellation_during_drain() {
        let (handle, signal, _) = Recording::synthetic();
        assert_eq!(release(&signal), Ok(None));
        let before = Instant::now();
        handle.finish();
        let after = Instant::now();
        let at = release(&signal).unwrap().unwrap();
        assert!((before..=after).contains(&at));
        assert!(!cancelled(&signal));
        drop(handle);
        assert!(cancelled(&signal));
    }

    #[test]
    fn late_release_timeout_and_cancellation_cannot_request_a_final() {
        let (handle, signal, _) = Recording::synthetic();
        let now = Instant::now();
        let deadline = now + Duration::from_secs(LIMIT);
        assert!(cutoff(&signal, now, now).is_err());
        handle.stop.send(deadline).unwrap();
        assert!(cutoff(&signal, deadline, now).is_err());
        handle.stop.send(now).unwrap();
        assert_eq!(
            cutoff(&signal, deadline, now + Duration::from_millis(1)),
            Err(CANCELLED)
        );
        handle.finish();
        drop(handle); // cancel with the release still queued
        assert_eq!(cutoff(&signal, deadline, now), Err(CANCELLED));
    }
}
