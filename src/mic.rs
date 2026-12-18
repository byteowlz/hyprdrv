//! One microphone stream per deliberate press, for live transcription previews.
//! Dropping the stream discards an unfinished packet. Never use this packet
//! stream as evidence of who spoke or of a complete instruction.
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig};

const RATE: u32 = 24_000;
const SAMPLES: usize = RATE as usize / 50;
const QUEUE: usize = 12; // 240 ms
const STALL: Duration = Duration::from_secs(2);
const INTERRUPTED: &str = "Microphone interrupted or overloaded";
pub(super) type Packet = [f32; SAMPLES];
pub(super) type TimedPacket = (Instant, Packet);

pub(super) struct Mic {
    stream: Stream,
    pub(super) input: Input,
}

impl Mic {
    pub(super) fn finish(
        &self,
        released: Instant,
        pending: Option<TimedPacket>,
    ) -> Result<Vec<Packet>, &'static str> {
        // Stop callbacks before checking the final queue. Dropping the stream
        // first would destroy the encoder and look like device failure.
        self.stream.pause().map_err(|_| INTERRUPTED)?;
        self.input.tail(released, pending)
    }
}

pub(super) fn start() -> Result<Mic, &'static str> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or("No default microphone")?;
    let default = device
        .default_input_config()
        .map_err(|_| "Microphone configuration unavailable")?;
    let config = default.config();
    if config.channels == 0 || !(8_000..=192_000).contains(&config.sample_rate.0) {
        return Err("Unsupported microphone configuration");
    }
    match default.sample_format() {
        SampleFormat::F32 => open::<f32>(&device, &config),
        SampleFormat::F64 => open::<f64>(&device, &config),
        SampleFormat::I8 => open::<i8>(&device, &config),
        SampleFormat::I16 => open::<i16>(&device, &config),
        SampleFormat::I24 => open::<cpal::I24>(&device, &config),
        SampleFormat::I32 => open::<i32>(&device, &config),
        SampleFormat::I64 => open::<i64>(&device, &config),
        SampleFormat::U8 => open::<u8>(&device, &config),
        SampleFormat::U16 => open::<u16>(&device, &config),
        SampleFormat::U32 => open::<u32>(&device, &config),
        SampleFormat::U64 => open::<u64>(&device, &config),
        _ => Err("Unsupported microphone sample format"),
    }
}

fn open<T: SizedSample + 'static>(
    device: &Device,
    config: &StreamConfig,
) -> Result<Mic, &'static str>
where
    f32: FromSample<T>,
{
    let (mut encoder, input) = pipeline(config.sample_rate.0, usize::from(config.channels));
    let failure = input.failed.clone();
    let stream = device
        .build_input_stream(
            config,
            move |samples: &[T], _| encoder.push(samples),
            move |_| failure.store(true, Ordering::Release),
            None,
        )
        .map_err(|_| "Cannot open microphone. Check microphone access.")?;
    stream.play().map_err(|_| "Cannot start microphone")?;
    input.last.set(Instant::now());
    Ok(Mic { stream, input })
}

pub(super) struct Input {
    packets: Receiver<TimedPacket>,
    failed: Arc<AtomicBool>,
    last: Cell<Instant>,
}

impl Input {
    // Faults invalidate even packets queued before the fault. The worker must
    // drop this press rather than resume a transcript across missing audio.
    pub(super) fn read(&self) -> Result<Option<TimedPacket>, &'static str> {
        let packet = match self.packets.try_recv() {
            Ok(packet) => Some(packet),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => return Err(INTERRUPTED),
        };
        // A callback that resumed after a stall cannot repair the gap.
        let time = packet.as_ref().map_or_else(Instant::now, |p| p.0);
        if time.saturating_duration_since(self.last.get()) >= STALL || time.elapsed() >= STALL {
            self.failed.store(true, Ordering::Release);
        }
        if self.failed.load(Ordering::Acquire) {
            return Err(INTERRUPTED);
        }
        if packet.is_some() {
            self.last.set(time);
        }
        Ok(packet)
    }

    pub(super) fn tail(
        &self,
        released: Instant,
        pending: Option<TimedPacket>,
    ) -> Result<Vec<Packet>, &'static str> {
        // Include the packet the worker dequeued just before noticing release.
        // Recheck the failure flag even when the queue is empty.
        let mut tail = Vec::new();
        if let Some((time, packet)) = pending
            && time <= released
        {
            tail.push(packet);
        }
        while let Some((time, packet)) = self.read()? {
            if time <= released {
                tail.push(packet);
            }
        }
        Ok(tail)
    }
}

pub(super) struct Encoder {
    reader: thread::Thread,
    packets: SyncSender<TimedPacket>,
    failed: Arc<AtomicBool>,
    channels: usize,
    rate: u32,
    filters: Option<[LowPass; 2]>,
    previous: Option<f32>,
    phase: u32,
    packet: Packet,
    used: usize,
}

pub(super) fn pipeline(rate: u32, channels: usize) -> (Encoder, Input) {
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    let failed = Arc::new(AtomicBool::new(false));
    let encoder = Encoder {
        reader: thread::current(),
        packets: tx,
        failed: failed.clone(),
        channels,
        rate,
        filters: (rate > RATE).then(|| [0.5411961, 1.306563].map(|q| LowPass::new(rate, q))),
        phase: 0,
        previous: None,
        packet: [0.; SAMPLES],
        used: 0,
    };
    (
        encoder,
        Input {
            packets: rx,
            failed,
            last: Cell::new(Instant::now()),
        },
    )
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // A backend may destroy its callback before delivering an error.
        self.failed.store(true, Ordering::Release);
    }
}

impl Encoder {
    pub(super) fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub(super) fn push<T: Sample>(&mut self, data: &[T])
    where
        f32: FromSample<T>,
    {
        if self.failed() {
            return;
        }
        if !data.len().is_multiple_of(self.channels) {
            self.failed.store(true, Ordering::Release);
            return;
        }
        for frame in data.chunks_exact(self.channels) {
            let mut mono =
                frame.iter().map(|&s| f32::from_sample(s)).sum::<f32>() / self.channels as f32;
            if !mono.is_finite() {
                self.failed.store(true, Ordering::Release);
                return;
            }
            mono = mono.clamp(-1., 1.);
            if let Some(filters) = &mut self.filters {
                for stage in filters {
                    mono = stage.apply(mono);
                }
            }

            // Carry the exact fractional clock across callbacks. Interpolate
            // backwards from this sample to each crossed output boundary.
            let previous = self.previous.replace(mono).unwrap_or(mono);
            self.phase += RATE;
            while self.phase >= self.rate {
                self.phase -= self.rate;
                let fraction = self.phase as f32 / RATE as f32;
                self.packet[self.used] = (mono + (previous - mono) * fraction).clamp(-1., 1.);
                self.used += 1;
                if self.used == SAMPLES {
                    if self
                        .packets
                        .try_send((Instant::now(), self.packet))
                        .is_err()
                    {
                        self.failed.store(true, Ordering::Release);
                        return;
                    }
                    self.reader.unpark();
                    self.used = 0;
                }
            }
        }
    }
}

// Two biquads form a fourth-order Butterworth low-pass at 9 kHz for
// downsampling. Coefficients and storage are prepared off the audio callback.
struct LowPass {
    b: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl LowPass {
    fn new(rate: u32, q: f32) -> Self {
        let k = (std::f32::consts::PI * 9_000. / rate as f32).tan();
        let norm = (1. + k / q + k * k).recip();
        Self {
            b: k * k * norm,
            a1: 2. * (k * k - 1.) * norm,
            a2: (1. - k / q + k * k) * norm,
            z1: 0.,
            z2: 0.,
        }
    }

    fn apply(&mut self, x: f32) -> f32 {
        let y = self.b * x + self.z1;
        self.z1 = 2. * self.b * x - self.a1 * y + self.z2;
        self.z2 = self.b * x - self.a2 * y;
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_packet_for_twenty_ms_at_device_rates() {
        for rate in [8_000, 16_000, 24_000, 44_100, 48_000, 96_000] {
            let (mut encoder, input) = pipeline(rate, 2);
            let audio = [0_i16, 16_384].repeat(rate as usize / 50);
            for callback in audio.chunks(74) {
                encoder.push(callback);
            }
            let (_, packet) = input.read().unwrap().unwrap();
            assert_eq!(packet.len(), SAMPLES);
            assert!((packet[SAMPLES - 1] - 0.25).abs() < 0.0001);
            assert!(input.read().unwrap().is_none());
        }
    }

    #[test]
    fn callback_splits_do_not_change_fractional_rate_output() {
        let data: Vec<f32> = (0..4410).map(|i| (i as f32 * 0.17).sin()).collect();
        let (mut one, a) = pipeline(44_100, 1);
        let (mut many, b) = pipeline(44_100, 1);
        one.push(&data);
        for part in data.chunks(61) {
            many.push(part);
        }
        for _ in 0..5 {
            assert_eq!(a.read().unwrap().unwrap().1, b.read().unwrap().unwrap().1);
        }
    }

    #[test]
    fn release_includes_dequeued_and_queued_packets_up_to_the_cutoff() {
        let (encoder, input) = pipeline(RATE, 1);
        let at = Instant::now();
        for (ms, amplitude) in [(0, 0.1), (20, 0.2), (40, 0.3)] {
            encoder
                .packets
                .try_send((at + Duration::from_millis(ms), [amplitude; SAMPLES]))
                .unwrap();
        }
        let pending = input.read().unwrap();
        let packets = input.tail(at + Duration::from_millis(20), pending).unwrap();
        assert_eq!(packets, [[0.1; SAMPLES], [0.2; SAMPLES]]);
        assert!(input.read().unwrap().is_none());
    }

    #[test]
    fn release_rechecks_overflow_and_stall_even_after_a_successful_read() {
        let (mut encoder, input) = pipeline(RATE, 1);
        encoder.push(&[0.0_f32; SAMPLES]);
        let pending = input.read().unwrap();
        encoder.push(&[0.0_f32; SAMPLES * (QUEUE + 1)]);
        assert_eq!(input.tail(Instant::now(), pending), Err(INTERRUPTED));

        for resumed in [false, true] {
            let (mut encoder, input) = pipeline(RATE, 1);
            input.last.set(Instant::now() - STALL);
            if resumed {
                encoder.push(&[0.0_f32; SAMPLES]);
            }
            assert_eq!(input.tail(Instant::now(), None), Err(INTERRUPTED));
        }
    }

    #[test]
    fn overflow_and_device_failure_invalidate_queued_packets() {
        let (mut encoder, input) = pipeline(RATE, 1);
        encoder.push(&[0.0_f32; SAMPLES * (QUEUE + 1)]);
        assert!(input.read().is_err());
        assert!(input.read().is_err());
        let (mut encoder, input) = pipeline(RATE, 1);
        encoder.push(&[0.0_f32; SAMPLES]);
        drop(encoder);
        assert!(input.read().is_err());
    }

    #[test]
    fn malformed_audio_and_callback_stall_are_terminal() {
        for frame in [&[0.0_f32][..], &[0., f32::NAN][..]] {
            let (mut encoder, input) = pipeline(RATE, 2);
            encoder.push(frame);
            assert!(input.read().is_err());
        }
        let (_encoder, input) = pipeline(RATE, 1);
        input.last.set(Instant::now() - STALL);
        assert!(input.read().is_err());
    }
}
