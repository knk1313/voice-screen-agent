//! Microphone through AVAudioEngine: an input-node tap delivers float
//! buffers on an audio thread; they are mixed to mono, resampled and sent
//! as PCM16 chunks. The engine lives on its own thread and stops when the
//! stream is dropped.
//!
//! When the audio hardware changes (headphones plugged in, a Bluetooth
//! headset switching profile right after the engine starts) the engine
//! stops itself and posts a configuration-change notification. The tap is
//! then installed again with the new format and the engine restarted; the
//! stream ends only after three failed restarts within 10 s (see
//! `crate::restart`).
//!
//! AVAudioEngine raises Objective-C exceptions (which would end the
//! process) for a tap format that does not match the hardware, and on some
//! systems with no input device. The tap is installed with no format of its
//! own (the bus's current format), after checking that the input has a
//! usable rate and channel count; every engine call that can raise runs
//! inside `objc2::exception::catch`.

use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll};
use std::time::Duration;

use block2::RcBlock;
use futures_channel::mpsc as fmpsc;
use futures_core::Stream;
use objc2::exception::catch;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2_av_foundation::AVAuthorizationStatus;
use objc2_avf_audio::{
    AVAudioEngine, AVAudioEngineConfigurationChangeNotification, AVAudioInputNode,
    AVAudioPCMBuffer, AVAudioTime,
};
use objc2_foundation::{NSNotification, NSNotificationCenter};
use vsa_types::audio::{AudioChunk, AudioError, AudioSource, AudioStream};

use crate::dsp::{Resampler, mix_interleaved, mix_planar};
use crate::restart::RestartPolicy;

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
/// How often the engine thread checks for a stop or a hardware change (and
/// retries a failed restart).
const ENGINE_POLL: Duration = Duration::from_millis(200);
/// How long after a failed restart the next one is tried, seconds. Three
/// failures (the restart policy's limit) then take about 6 s: a Bluetooth
/// headset switching profiles can take longer than 3 s to become usable.
const RETRY_AFTER_S: f64 = 3.0;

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
    /// The input rate the resampler was built for; a buffer at another
    /// rate (the hardware changed under us) rebuilds the resampler.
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
        if !(rate.is_finite() && rate >= 1.0) || channels == 0 || channels > MAX_CHANNELS {
            return;
        }
        if (rate - self.device_rate).abs() > 0.5 {
            // The device changed rate (built-in 48 kHz to a headset's
            // 24 kHz): follow it instead of dropping every buffer.
            self.resampler = Resampler::new(rate.round() as u32, self.resampler.output_rate());
            self.device_rate = rate;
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

type TapBlock = RcBlock<dyn Fn(NonNull<AVAudioPCMBuffer>, NonNull<AVAudioTime>)>;

const ENGINE_EXCEPTION: &str = "the audio engine raised an exception";

/// A started engine with our tap installed. The block must live until the
/// tap is removed; dropping it drops its copy of the chunk sender.
struct Running {
    input: Retained<AVAudioInputNode>,
    _block: TapBlock,
}

/// Read the input format, install the tap and start the engine. The
/// AVAudioEngine calls here can raise Objective-C exceptions (no input
/// device, the format changing between the read and the install): the
/// caller runs this inside `catch`.
fn start_tap_inner(
    engine: &AVAudioEngine,
    rate: u32,
    tx: &fmpsc::Sender<AudioChunk>,
) -> Result<Running, AudioError> {
    // SAFETY (this block): plain AVAudioEngine reads; exceptions are caught
    // by the caller.
    let input = unsafe { engine.inputNode() };
    let format = unsafe { input.outputFormatForBus(0) };
    let device_rate = unsafe { format.sampleRate() };
    let channels = unsafe { format.channelCount() } as usize;
    if !(device_rate.is_finite() && device_rate >= 1.0) || channels == 0 || channels > MAX_CHANNELS
    {
        // A zero format is also what a missing grant looks like.
        return Err(match super::apps::microphone_status() {
            Some(AVAuthorizationStatus::Authorized) => {
                AudioError::NoDevice("no usable audio input device".to_owned())
            }
            _ => AudioError::Permission(PERMISSION_HELP.to_owned()),
        });
    }
    let out_rate = if rate == 0 {
        device_rate.round() as u32
    } else {
        rate
    };
    let state = Mutex::new(TapState {
        tx: tx.clone(),
        resampler: Resampler::new(device_rate.round() as u32, out_rate),
        device_rate,
    });
    let block: TapBlock = RcBlock::new(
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
    // the bus's own current format; the rate and channel count were checked
    // above. The block matches AVAudioNodeTapBlock and is retained by the
    // engine until the tap is removed (and by `Running` until then).
    unsafe {
        input.installTapOnBus_bufferSize_format_block(0, TAP_FRAMES, None, RcBlock::as_ptr(&block));
    }
    // SAFETY: starting a configured engine; errors come back as NSError.
    if let Err(e) = unsafe { engine.startAndReturnError() } {
        // SAFETY: removing the tap installed above.
        unsafe { input.removeTapOnBus(0) };
        return Err(AudioError::Failed(format!(
            "cannot start the microphone: {}",
            e.localizedDescription()
        )));
    }
    Ok(Running {
        input,
        _block: block,
    })
}

/// [`start_tap_inner`] with Objective-C exceptions turned into an error. After an exception the tap is removed if it got
/// installed.
fn start_tap(
    engine: &AVAudioEngine,
    rate: u32,
    tx: &fmpsc::Sender<AudioChunk>,
) -> Result<Running, AudioError> {
    match catch(AssertUnwindSafe(|| start_tap_inner(engine, rate, tx))) {
        Ok(started) => started,
        Err(_) => {
            // SAFETY: removing a tap that may or may not be installed is
            // allowed; a second exception is caught too.
            let _ = catch(AssertUnwindSafe(|| unsafe {
                engine.stop();
                engine.inputNode().removeTapOnBus(0);
            }));
            Err(AudioError::Failed(ENGINE_EXCEPTION.to_owned()))
        }
    }
}

/// Stop the engine and remove our tap; exceptions are swallowed (the
/// engine is being torn down anyway).
fn stop_tap(engine: &AVAudioEngine, running: Running) {
    // SAFETY: stopping the engine we started and removing our own tap.
    let _ = catch(AssertUnwindSafe(|| unsafe {
        engine.stop();
        running.input.removeTapOnBus(0);
    }));
    drop(running);
}

/// Watch the engine's configuration-change notification; the flag is set
/// from whatever queue the notification arrives on.
struct ChangeWatch {
    changed: Arc<AtomicBool>,
    center: Retained<NSNotificationCenter>,
    token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl ChangeWatch {
    fn new(engine: &AVAudioEngine) -> Self {
        let changed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&changed);
        let on_change = RcBlock::new(move |_n: NonNull<NSNotification>| {
            flag.store(true, Ordering::Release);
        });
        let center = NSNotificationCenter::defaultCenter();
        let engine_obj: &AnyObject = engine;
        // SAFETY: the notification name is a constant NSString from
        // AVFAudio; the object filter is our live engine; the block only
        // sets a flag and may run on any queue (the center copies it).
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(AVAudioEngineConfigurationChangeNotification),
                Some(engine_obj),
                None,
                &on_change,
            )
        };
        Self {
            changed,
            center,
            token,
        }
    }

    /// True once after each change.
    fn take(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }
}

impl Drop for ChangeWatch {
    fn drop(&mut self) {
        // SAFETY: removing the observer token this watch registered.
        unsafe { self.center.removeObserver((*self.token).as_ref()) };
    }
}

fn run_engine(
    rate: u32,
    tx: fmpsc::Sender<AudioChunk>,
    ready: &mpsc::Sender<Result<(), AudioError>>,
    stop: &mpsc::Receiver<()>,
) {
    // SAFETY: plain construction; it raises nothing.
    let mut engine = unsafe { AVAudioEngine::new() };
    let mut watch = ChangeWatch::new(&engine);
    let mut running = match start_tap(&engine, rate, &tx) {
        Ok(r) => Some(r),
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let mut policy = RestartPolicy::default();
    // Until the stream (holding the stop sender) is dropped, or restarting
    // after audio configuration changes keeps failing.
    // After a failed restart: when to try again without a new change.
    let mut retry_at: Option<f64> = None;
    while let Err(mpsc::RecvTimeoutError::Timeout) = stop.recv_timeout(ENGINE_POLL) {
        // A change (the engine stopped itself), or a restart that failed
        // earlier: start again with the device's current format. A device
        // that just went away may need a moment before the next one is
        // the default input, so a failed restart waits before retrying.
        let changed = watch.take();
        let retry_due = retry_at.is_some_and(|t| super::mono_now() >= t);
        if !changed && !retry_due {
            continue;
        }
        if let Some(r) = running.take() {
            stop_tap(&engine, r);
        }
        // A fresh engine: the old one may keep reporting the input format
        // from before the change, which the tap then cannot use.
        drop(watch);
        // SAFETY: plain construction; it raises nothing.
        engine = unsafe { AVAudioEngine::new() };
        watch = ChangeWatch::new(&engine);
        running = start_tap(&engine, rate, &tx).ok();
        let now = super::mono_now();
        retry_at = running.is_none().then_some(now + RETRY_AFTER_S);
        if policy.record(now, running.is_some()) {
            break;
        }
    }
    if let Some(r) = running.take() {
        stop_tap(&engine, r);
    }
    drop(watch);
    // `tx` is dropped here, after the last tap block: the stream ends.
}
