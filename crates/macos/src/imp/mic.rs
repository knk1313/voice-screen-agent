//! Microphone through AVAudioEngine: an input-node tap delivers float
//! buffers on an audio thread; they are mixed to mono, resampled and sent
//! as PCM16 chunks. The engine lives on its own thread and stops when the
//! stream is dropped.

use std::pin::Pin;
use std::ptr::NonNull;
use std::sync::{Mutex, mpsc};
use std::task::{Context, Poll};
use std::time::Duration;

use block2::RcBlock;
use futures_channel::mpsc as fmpsc;
use futures_core::Stream;
use objc2_avf_audio::{AVAudioEngine, AVAudioPCMBuffer, AVAudioTime};
use vsa_types::audio::{AudioChunk, AudioError, AudioSource, AudioStream};

use crate::dsp::{Resampler, mix_interleaved, mix_planar};

/// Default output rate: what speech-to-text wants.
pub const DEFAULT_RATE: u32 = 16_000;
/// Frames per tap buffer (a request; the engine may choose another size).
const TAP_FRAMES: u32 = 4096;
/// Chunks buffered for a slow consumer before new ones are dropped.
const QUEUE_CHUNKS: usize = 256;
const MAX_CHANNELS: usize = 16;

/// [`AudioSource`] for the default input device: mono PCM16 at 16 kHz (or
/// the rate given to [`MicSource::with_rate`]; 0 keeps the device rate).
#[derive(Debug)]
pub struct MicSource {
    rate: u32,
}

impl MicSource {
    pub fn new() -> Result<Self, AudioError> {
        Self::with_rate(DEFAULT_RATE)
    }

    pub fn with_rate(rate: u32) -> Result<Self, AudioError> {
        if super::apps::microphone_allowed() == Some(false) {
            return Err(AudioError::Permission(
                "grant Microphone access to this app (System Settings > Privacy & Security > \
                 Microphone)"
                    .to_owned(),
            ));
        }
        Ok(Self { rate })
    }
}

/// The chunk stream; dropping it stops the engine thread.
struct MicStream {
    rx: fmpsc::Receiver<AudioChunk>,
    _stop: mpsc::Sender<()>,
}

impl Stream for MicStream {
    type Item = AudioChunk;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<AudioChunk>> {
        Pin::new(&mut self.rx).poll_next(cx)
    }
}

impl AudioSource for MicSource {
    fn name(&self) -> &str {
        "microphone"
    }

    fn start(self: Box<Self>) -> Result<AudioStream, AudioError> {
        let (tx, rx) = fmpsc::channel::<AudioChunk>(QUEUE_CHUNKS);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), AudioError>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let rate = self.rate;
        std::thread::Builder::new()
            .name("vsa-mic".to_owned())
            .spawn(move || run_engine(rate, tx, &ready_tx, &stop_rx))
            .map_err(|e| AudioError::Failed(format!("cannot start the audio thread: {e}")))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Box::pin(MicStream { rx, _stop: stop_tx })),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(AudioError::Failed(
                "the microphone did not start".to_owned(),
            )),
        }
    }
}

/// Per-tap state, touched only from the audio thread (behind a mutex
/// because the block is `Fn`).
struct TapState {
    tx: fmpsc::Sender<AudioChunk>,
    resampler: Resampler,
    channels: usize,
    interleaved: bool,
}

impl TapState {
    fn handle(&mut self, buf: &AVAudioPCMBuffer) {
        // SAFETY: property reads on the buffer the engine passed us.
        let frames = unsafe { buf.frameLength() } as usize;
        // SAFETY: as above; null when the format is not float.
        let data = unsafe { buf.floatChannelData() };
        if frames == 0 || data.is_null() || self.channels == 0 {
            return;
        }
        let mono = if self.interleaved {
            // SAFETY: interleaved float data is one buffer of
            // frames * channels samples, valid during the tap callback.
            let first = unsafe { *data };
            let all = unsafe { std::slice::from_raw_parts(first.as_ptr(), frames * self.channels) };
            mix_interleaved(all, self.channels)
        } else {
            let planes: Vec<&[f32]> = (0..self.channels)
                .map(|c| {
                    // SAFETY: non-interleaved data has one pointer per channel
                    // (`channels` of them), each to `frames` samples, valid
                    // during the tap callback.
                    let p = unsafe { *data.add(c) };
                    unsafe { std::slice::from_raw_parts(p.as_ptr(), frames) }
                })
                .collect();
            mix_planar(&planes)
        };
        let pcm = self.resampler.process(&mono);
        if pcm.is_empty() {
            return;
        }
        // A full queue drops this chunk rather than blocking the audio thread.
        let _ = self.tx.try_send(AudioChunk {
            pcm,
            rate: self.resampler.output_rate(),
        });
    }
}

fn run_engine(
    rate: u32,
    tx: fmpsc::Sender<AudioChunk>,
    ready: &mpsc::Sender<Result<(), AudioError>>,
    stop: &mpsc::Receiver<()>,
) {
    // SAFETY (this block): plain AVAudioEngine construction and reads.
    let engine = unsafe { AVAudioEngine::new() };
    let input = unsafe { engine.inputNode() };
    let format = unsafe { input.outputFormatForBus(0) };
    let device_rate = unsafe { format.sampleRate() };
    let channels = unsafe { format.channelCount() } as usize;
    let interleaved = unsafe { format.isInterleaved() };
    if !(device_rate.is_finite() && device_rate >= 1.0) || channels == 0 || channels > MAX_CHANNELS
    {
        let _ = ready.send(Err(AudioError::NoDevice(
            "no usable audio input device".to_owned(),
        )));
        return;
    }
    let device_rate = device_rate.round() as u32;
    let out_rate = if rate == 0 { device_rate } else { rate };
    let state = Mutex::new(TapState {
        tx,
        resampler: Resampler::new(device_rate, out_rate),
        channels,
        interleaved,
    });
    let block = RcBlock::new(
        move |buf: NonNull<AVAudioPCMBuffer>, _when: NonNull<AVAudioTime>| {
            // SAFETY: the engine passes a valid buffer for the duration of the call.
            let buf = unsafe { buf.as_ref() };
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            s.handle(buf);
        },
    );
    // SAFETY: bus 0 exists on the input node; the format is the node's own
    // output format; the block matches AVAudioNodeTapBlock and is retained by
    // the engine until the tap is removed.
    unsafe {
        input.installTapOnBus_bufferSize_format_block(
            0,
            TAP_FRAMES,
            Some(&format),
            RcBlock::as_ptr(&block),
        );
    }
    // SAFETY: starting a configured engine; errors come back as NSError.
    if let Err(e) = unsafe { engine.startAndReturnError() } {
        // SAFETY: removing the tap we installed above.
        unsafe { input.removeTapOnBus(0) };
        let _ = ready.send(Err(AudioError::Failed(format!(
            "cannot start the microphone: {}",
            e.localizedDescription()
        ))));
        return;
    }
    let _ = ready.send(Ok(()));
    // Blocks until the stream (holding the sender) is dropped.
    let _ = stop.recv();
    // SAFETY: stopping the engine we started and removing our tap.
    unsafe {
        input.removeTapOnBus(0);
        engine.stop();
    }
    drop(block);
}
