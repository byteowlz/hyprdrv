//! Real-time WAV replay through the microphone pipeline, isolated from goal submission.
use std::io::{BufReader, Read};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::{LIMIT, Update, ears, listen, mic};
use crate::commands;

const WAV: &str = "Expected a mono 16-bit PCM WAV, 8–192 kHz, from 20 ms to under 25 seconds.";

fn audio(reader: impl Read) -> Result<(u32, Vec<i16>), &'static str> {
    let mut wav = hound::WavReader::new(reader).map_err(|_| WAV)?;
    let spec = wav.spec();
    let rate = spec.sample_rate;
    if spec.channels != 1
        || spec.bits_per_sample != 16
        || spec.sample_format != hound::SampleFormat::Int
        || !(8_000..=192_000).contains(&rate)
        || wav.duration() < rate.div_ceil(50)
        || u64::from(wav.duration()) >= u64::from(rate) * LIMIT
    {
        return Err(WAV);
    }
    let data = wav
        .samples()
        .collect::<Result<Vec<i16>, _>>()
        .map_err(|_| WAV)?;
    if data.len() != wav.duration() as usize {
        return Err(WAV);
    }
    Ok((rate, data))
}

fn ms(elapsed: Duration) -> f64 {
    elapsed.as_micros() as f64 / 1000.
}

pub(crate) fn run(path: &str, show_text: bool) -> Result<(), String> {
    println!("{}", replay(path, show_text)?);
    Ok(())
}

pub(crate) fn replay(path: &str, show_text: bool) -> Result<serde_json::Value, String> {
    let file = std::fs::File::open(path).map_err(|_| "Cannot open the specified WAV.")?;
    let (rate, pcm) = audio(BufReader::new(file))?;
    let options = ears::Options::load()?;
    let begin = Instant::now();
    let mut session = ears::Session::connect(options)?;
    let ready = Instant::now();
    let (mut encoder, input) = mic::pipeline(rate, 1);
    let (stop, signal) = mpsc::channel();
    let mut first_preview = None;
    let start = Instant::now();
    let duration = |frames: usize| Duration::from_secs_f64(frames as f64 / rate as f64);
    // Keep the encoder alive through the tail check. Like live release, EOF
    // discards any incomplete 20 ms packet and never waits for more audio.
    let task = thread::current();
    let (released, tail) = thread::scope(|scope| {
        scope.spawn(|| {
            let quantum = (rate / 50) as usize;
            for (i, packet) in pcm.chunks(quantum).enumerate() {
                let elapsed = duration(((i + 1) * quantum).min(pcm.len()));
                thread::sleep(elapsed.saturating_sub(start.elapsed()));
                encoder.push(packet);
                if encoder.failed() {
                    break;
                }
            }
            let _ = stop.send(Instant::now());
            task.unpark();
        });
        let (at, pending) = listen(&input, &mut session, &signal, |update| {
            if let Update::Preview(text) = update
                && !text.trim().is_empty()
            {
                first_preview.get_or_insert(ms(start.elapsed()));
            }
            Ok(())
        })?;
        input.tail(at, pending).map(|tail| (at, tail))
    })?;
    let noticed = Instant::now();
    for block in tail {
        session.send(&block)?;
    }
    let drain = Instant::now();
    let result = session.finish(|| false, || {})?;
    let transcript = result.text;
    let done = result.ack_at;
    let shortcut = commands::resolve(&transcript).map(|a| a.id);
    let mut report = json!({
        "benchmark": "voice_replay", "executed": false,
        "port": options.port, "pad_ms": options.pad_ms,
        "audio_ms": ms(duration(pcm.len())),
        "connect_ms": ms(ready.duration_since(begin)),
        "first_preview_ms": first_preview,
        "release_to_tail_ms": ms(noticed.duration_since(released)),
        "drain_ms": ms(done.duration_since(drain)),
        "release_to_final_ms":ms(result.final_at.duration_since(released)),
        "release_to_ack_ms": ms(done.duration_since(released)),
    });
    if show_text {
        report["transcript"] = json!(transcript);
        report["shortcut"] = json!(shortcut);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn fixture(channels: u16, count: usize) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        let mut writer = hound::WavWriter::new(
            &mut bytes,
            hound::WavSpec {
                sample_rate: 8000,
                channels,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..count {
            writer.write_sample(71_i16).unwrap();
        }
        writer.finalize().unwrap();
        bytes.into_inner()
    }

    #[test]
    fn replay_validates_audio_before_connecting() {
        let wav = fixture(1, 160);
        assert_eq!(audio(&wav[..]), Ok((8000, vec![71; 160])));
        assert!(audio(&wav[..wav.len() - 1]).is_err());
        assert!(audio(&fixture(2, 320)[..]).is_err());
        assert!(audio(&fixture(1, 159)[..]).is_err());
        assert!(audio(&fixture(1, LIMIT as usize * 8000)[..]).is_err());
    }
}
