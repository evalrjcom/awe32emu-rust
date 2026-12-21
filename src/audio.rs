// awe32emu_rs v1.0.2 — audio.rs
// Live output through cpal. The renderer pushes 1024-frame blocks into a
// bounded channel (back-pressure = real-time pacing); the device callback
// drains it, converting to the device format and resampling linearly if the
// device cannot run at 44.1 kHz. Underruns produce silence, never blocking
// the audio thread.
// SPDX-License-Identifier: GPL-2.0-or-later

#![cfg(feature = "audio")]

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Queue depth in blocks (~93 ms at 1024 frames): low latency, no starvation.
const QUEUE_BLOCKS: usize = 4;

pub struct AudioOut {
    tx: Option<SyncSender<Vec<i16>>>,
    stream: Option<Stream>,
    failed: Arc<AtomicBool>, // set by the stream error callback (device unplugged...)
}

/// Pull side: holds the current block and a fractional read position.
struct Feeder {
    rx: Receiver<Vec<i16>>,
    cur: Vec<i16>,
    pos: f64,
    step: f64, // source frames per device frame
}

impl Feeder {
    /// Next stereo frame at the source rate (linear interpolation across
    /// block boundaries). Consumed frames are drained in place, so `cur`
    /// settles at ~2 blocks of capacity and the callback stops allocating.
    fn frame(&mut self) -> (f32, f32) {
        loop {
            let frames = self.cur.len() / 2;
            let i = self.pos as usize;
            if i + 1 < frames {
                let fr = (self.pos - i as f64) as f32;
                let c = &self.cur;
                let (l0, r0, l1, r1) = (c[i * 2] as f32, c[i * 2 + 1] as f32, c[i * 2 + 2] as f32, c[i * 2 + 3] as f32);
                self.pos += self.step;
                return ((l0 + (l1 - l0) * fr) / 32768.0, (r0 + (r1 - r0) * fr) / 32768.0);
            }
            match self.rx.try_recv() {
                Ok(b) => {
                    let drop = i.min(frames);
                    self.cur.drain(..drop * 2);
                    self.pos -= drop as f64;
                    self.cur.extend_from_slice(&b);
                }
                Err(_) => return (0.0, 0.0), // underrun or finished -> silence
            }
        }
    }
}

impl AudioOut {
    pub fn open(rate: u32) -> Result<Self, String> {
        let host = cpal::default_host();
        let dev = host.default_output_device().ok_or("no default audio output device")?;
        let (tx, rx) = sync_channel::<Vec<i16>>(QUEUE_BLOCKS);
        // prefer an exact 44.1 kHz stereo config, else take the device default
        let wanted = dev.supported_output_configs().ok().and_then(|mut it| {
            it.find(|c| c.channels() == 2 && c.min_sample_rate().0 <= rate && c.max_sample_rate().0 >= rate
                && matches!(c.sample_format(), SampleFormat::F32 | SampleFormat::I16))
        });
        let cfg = match wanted {
            Some(c) => c.with_sample_rate(cpal::SampleRate(rate)),
            None => dev.default_output_config().map_err(|e| e.to_string())?,
        };
        let fmt = cfg.sample_format();
        let sc: cpal::StreamConfig = cfg.into();
        let ch = sc.channels as usize;
        let step = rate as f64 / sc.sample_rate.0 as f64;
        let mut feed = Feeder { rx, cur: Vec::new(), pos: 0.0, step };
        let failed = Arc::new(AtomicBool::new(false));
        let f2 = failed.clone();
        let err = move |e| { eprintln!("audio stream error: {e}"); f2.store(true, Ordering::SeqCst); };
        let stream = match fmt {
            SampleFormat::F32 => dev.build_output_stream(&sc, move |out: &mut [f32], _| {
                for f in out.chunks_mut(ch) { let (l, r) = feed.frame(); put(f, l, r, |x| x); }
            }, err.clone(), None),
            SampleFormat::I16 => dev.build_output_stream(&sc, move |out: &mut [i16], _| {
                for f in out.chunks_mut(ch) { let (l, r) = feed.frame(); put(f, l, r, |x| (x * 32767.0).clamp(-32768.0, 32767.0) as i16); }
            }, err.clone(), None),
            SampleFormat::U16 => dev.build_output_stream(&sc, move |out: &mut [u16], _| {
                for f in out.chunks_mut(ch) { let (l, r) = feed.frame(); put(f, l, r, |x| ((x * 32767.0) + 32768.0).clamp(0.0, 65535.0) as u16); }
            }, err, None),
            other => return Err(format!("unsupported device sample format {other:?}")),
        }.map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(AudioOut { tx: Some(tx), stream: Some(stream), failed })
    }

    /// Queue one block; blocks while the queue is full (paces the renderer).
    /// Returns false if the stream is gone.
    pub fn write(&self, block: &[i16]) -> bool {
        let Some(tx) = &self.tx else { return false };
        let mut v = block.to_vec();
        // v1.0.2: a device that stops pulling (unplugged, stream error) left this loop
        // spinning forever, so Stop and closing the GUI window hung. Give up after 3 s.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match tx.try_send(v) {
                Ok(()) => return true,
                Err(TrySendError::Full(b)) => {
                    if self.failed.load(Ordering::SeqCst) || Instant::now() > deadline { return false; }
                    v = b; std::thread::sleep(Duration::from_millis(5));
                }
                Err(TrySendError::Disconnected(_)) => return false,
            }
        }
    }

    /// Let the queued audio drain, then stop the stream.
    pub fn close(mut self) {
        self.tx.take();
        std::thread::sleep(Duration::from_millis(300)); // queue (~93 ms) + current block + device buffer
        self.stream.take();
    }
}

/// Write a stereo frame into an n-channel device frame (mono: mix; >2: L/R then silence).
fn put<T: Copy + Default>(f: &mut [T], l: f32, r: f32, conv: impl Fn(f32) -> T) {
    match f.len() {
        1 => f[0] = conv((l + r) * 0.5),
        _ => {
            f[0] = conv(l);
            f[1] = conv(r);
            for x in f.iter_mut().skip(2) { *x = T::default(); }
        }
    }
}
