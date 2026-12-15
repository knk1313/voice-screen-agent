//! Microphone through AVAudioEngine: an input-node tap delivers float
//! buffers on an audio thread; they are mixed to mono, resampled and sent
//! as PCM16 chunks. The engine lives on its own thread and stops when the
//! stream is dropped, or when the audio hardware changes (the engine stops
//! itself then and the stream ends, so the caller sees it).
//!
//! AVAudioEngine raises Objective-C exceptions (which would end the
//! process) for a tap format that does not match the hardware. The tap is
//! installed with no format of its own (the bus's current format is used),
//! after checking that the input has a usable rate and channel count, and
//! each buffer's own format is read in the callback.

use std::pin::Pin;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll};
use std::time::Duration;

use block2::RcBlock;
use futures_channel::mpsc as fmpsc;
use futures_core::Stream;
use objc2::rc::autoreleasepool;
use objc2::runtime::AnyObject;
use objc2_av_foundation::AVAuthorizationStatus;
use objc2_avf_audio::{
    AVAudioEngine, AVAudioEngineConfigurationChangeNotification, AVAudioPCMBuffer, AVAudioTime,
};
use objc2_foundation::{NSNotification, NSNotificationCenter};
use vsa_types::audio::{AudioChunk, AudioError, AudioSource, AudioStream};

use crate::dsp::{Resampler, mix_interleaved, mix_planar};

/// Default output rate: what speech-to-text wants.
pub const DEFAULT_RATE: u32 = 16_000;
/// Frames per tap buffer (a request; the engine may choose another size).
const TAP_FRAMES: u32 = 4096;
/// Chunks buffered for a slow consumer before new ones are dropped.
const QUEUE_CHUNKS: usize = 256;
const MAX_CHANNELS: usize = 16;
/// How long [`AudioSource::start`] waits for the user to answer the
/// first-run microphone prompt.
const PROMPT_WAIT: Duration = Duration::from_secs(60);
/// How long it waits for the engine to start.
const START_WAIT: Duration = Duration::from_secs(5);
/// How often the engine thread checks for a stop or a hardware change.
const ENGINE_POLL: Duration = Duration::from_millis(200);

const PERMISSION_HELP: &str = "grant Microphone access to this app (System Settings > Privacy & \
     Security > Microphone)";

/// [`AudioSource`] for the default input device: mono PCM16 at 16 kHz (or
/// the rate given to [`MicSource::with_rate`]; 0 keeps the device rate).
///
/// [`AudioSource::start`] blocks: up to a minute on a first run while the
/// system's microphone prompt is open, otherwise up to a few seconds while
/// the engine starts. Call it from `spawn_blocking` (or a plain thread),
/// never directly on an async runtime.
///
/// The prompt names the responsible app (the terminal when run from one).
/// A binary started any other way needs an embedded Info.plist with
/// `NSMicrophoneUsageDescription`, or macOS ends it at the first microphone
/// use.
#[derive(Debug)]
pub struct MicSource {
    rate: u32,
}

impl MicSource {
    pub fn new() -> Result<Self, AudioError> {
        Self::with_rate(DEFAULT_RATE)
    }

    pub fn with_rate(rate: u32) -> Result<Self, AudioError> {
        if matches!(
            super::apps::microphone_status(),
            Some(AVAuthorizationStatus::Denied | AVAuthorizationStatus::Restricted)
        ) {
            return Err(AudioError::Permission(PERMISSION_HELP.to_owned()));
        }
        Ok(Self { rate })
    }
}

/// Ask on a first run and wait for the answer; fail unless granted.
fn ensure_permission() -> Result<(), AudioError> {
    if super::apps::microphone_status().is_none() {
        // The check itself is unavailable: let the engine try.
        return Ok(());
    }
    match super::apps::request_microphone(PROMPT_WAIT) {
        Some(true) => Ok(()),
        Some(false) => Err(AudioError::Permission(PERMISSION_HELP.to_owned())),
        None => Err(AudioError::Permission(format!(
            "no answer to the microphone prompt; {PERMISSION_HELP}"
        ))),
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
        ensure_permission()?;
        let (tx, rx) = fmpsc::channel::<AudioChunk>(QUEUE_CHUNKS);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), AudioError>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let rate = self.rate;
        std::thread::Builder::new()
            .name("vsa-mic".to_owned())
            .spawn(move || autoreleasepool(|_| run_engine(rate, tx, &ready_tx, &stop_rx)))
            .map_err(|e| AudioError::Failed(format!("cannot start the audio thread: {e}")))?;
        match ready_rx.recv_timeout(START_WAIT) {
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
    /// The input rate the resampler was built for; buffers at another rate
    /// (the hardware changed under us) are dropped.
    device_rate: f64,
}

impl TapState {
    fn handle(&mut self, buf: &AVAudioPCMBuffer) {
        // SAFETY: property reads on the buffer the engine passed us and on
        // its format.
        let (frames, format) = unsafe { (buf.frameLength() as usize, buf.format()) };
        // SAFETY: plain property reads on a live format.
        let (rate, channels, interleaved) = unsafe {
            (
                format.sampleRate(),
                format.channelCount() as usize,
                format.isInterleaved(),
            )
        };
        if (rate - self.device_rate).abs() > 0.5 || channels == 0 || channels > MAX_CHANNELS {
            return;
        }
        // SAFETY: as above; null when the format is not float.
        let data = unsafe { buf.floatChannelData() };
        if frames == 0 || data.is_null() {
            return;
        }
        let mono = if interleaved {
            // SAFETY: interleaved float data is one buffer of
            // frames * channels samples, valid during the tap callback.
            let first = unsafe { *data };
            let all = unsafe { std::slice::from_raw_parts(first.as_ptr(), frames * channels) };
            mix_interleaved(all, channels)
        } else {
            let planes: Vec<&[f32]> = (0..channels)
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
    if !(device_rate.is_finite() && device_rate >= 1.0) || channels == 0 || channels > MAX_CHANNELS
    {
        // A zero format is also what a missing grant looks like.
        let err = match super::apps::microphone_status() {
            Some(AVAuthorizationStatus::Authorized) => {
                AudioError::NoDevice("no usable audio input device".to_owned())
            }
            _ => AudioError::Permission(PERMISSION_HELP.to_owned()),
        };
        let _ = ready.send(Err(err));
        return;
    }
    let out_rate = if rate == 0 {
        device_rate.round() as u32
    } else {
        rate
    };
    let state = Mutex::new(TapState {
        tx,
        resampler: Resampler::new(device_rate.round() as u32, out_rate),
        device_rate,
    });
    let block = RcBlock::new(
        move |buf: NonNull<AVAudioPCMBuffer>, _when: NonNull<AVAudioTime>| {
            autoreleasepool(|_| {
                // SAFETY: the engine passes a valid buffer for the duration
                // of the call.
                let buf = unsafe { buf.as_ref() };
                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                s.handle(buf);
            });
        },
    );
    // SAFETY: bus 0 exists on the input node; with no format the tap uses
    // the bus's own current format, so there is no format to mismatch (the
    // case that raises an exception); the rate and channel count were
    // checked above. The block matches AVAudioNodeTapBlock and is retained
    // by the engine until the tap is removed.
    unsafe {
        input.installTapOnBus_bufferSize_format_block(0, TAP_FRAMES, None, RcBlock::as_ptr(&block));
    }
    // The engine stops itself when the hardware changes; end the stream then.
    let changed = Arc::new(AtomicBool::new(false));
    let observer = {
        let changed = Arc::clone(&changed);
        let on_change = RcBlock::new(move |_n: NonNull<NSNotification>| {
            changed.store(true, Ordering::Release);
        });
        let center = NSNotificationCenter::defaultCenter();
        let engine_obj: &AnyObject = &engine;
        // SAFETY: the notification name is a constant NSString from
        // AVFAudio; the object filter is our live engine; the block only
        // sets a flag and may run on any queue.
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(AVAudioEngineConfigurationChangeNotification),
                Some(engine_obj),
                None,
                &on_change,
            )
        };
        (center, token)
    };
    // SAFETY: starting a configured engine; errors come back as NSError.
    if let Err(e) = unsafe { engine.startAndReturnError() } {
        // SAFETY: removing the tap and observer we installed above.
        unsafe {
            input.removeTapOnBus(0);
            observer.0.removeObserver((*observer.1).as_ref());
        }
        let _ = ready.send(Err(AudioError::Failed(format!(
            "cannot start the microphone: {}",
            e.localizedDescription()
        ))));
        return;
    }
    let _ = ready.send(Ok(()));
    // Until the stream (holding the sender) is dropped or the hardware
    // changes.
    loop {
        match stop.recv_timeout(ENGINE_POLL) {
            Err(mpsc::RecvTimeoutError::Timeout) if !changed.load(Ordering::Acquire) => {}
            _ => break,
        }
    }
    // SAFETY: stopping the engine we started, removing our tap and
    // observer. Dropping the block then drops the sender: the stream ends.
    unsafe {
        observer.0.removeObserver((*observer.1).as_ref());
        input.removeTapOnBus(0);
        engine.stop();
    }
    drop(block);
}
