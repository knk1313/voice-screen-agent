//! AVAudioEngine によるマイク。input node の tap が、オーディオスレッドで float の
//! バッファを届け、それをモノラルにミックスし、リサンプルして、PCM16 のチャンクとして
//! 送る。エンジンは専用のスレッドで動き、ストリームが drop されると止まる。
//!
//! オーディオハードウェアが変わると(ヘッドホンを挿した、Bluetooth のヘッドセットが
//! エンジンの起動直後にプロファイルを切り替えた)、エンジンは自分で止まり、
//! 構成変更の通知を post する。そのため tap を新しいフォーマットで入れ直し、エンジンを
//! 再起動する。ストリームが終わるのは、10秒以内に再起動が3回失敗した後だけである
//! (`crate::restart` を参照)。
//!
//! AVAudioEngine は、ハードウェアに合わないフォーマットの tap や、一部のシステムで
//! 入力デバイスがない場合に、Objective-C の例外を投げる(プロセスが終了してしまう)。
//! tap は自前のフォーマットを指定せず(bus の現在のフォーマットを使う)、入力が使える
//! サンプルレートとチャンネル数を持つことを確認した後に入れる。例外を投げうる
//! エンジンの呼び出しはすべて、`objc2::exception::catch` の内側で実行する。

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

/// 出力サンプルレートの既定値。speech-to-text が求めるもの。
pub const DEFAULT_RATE: u32 = 16_000;
/// tap バッファ1つあたりのフレーム数(要求値で、エンジンは別のサイズを選ぶことがある)。
const TAP_FRAMES: u32 = 4096;
/// 遅い消費側のためにバッファするチャンク数。これを超えると新しいものを捨てる。
const QUEUE_CHUNKS: usize = 256;
const MAX_CHANNELS: usize = 16;
/// [`AudioSource::start`] が、初回起動時のマイクのプロンプトにユーザーが答えるのを
/// 待つ時間。
const PROMPT_WAIT: Duration = Duration::from_secs(60);
/// エンジンの起動を待つ時間。
const START_WAIT: Duration = Duration::from_secs(5);
/// エンジンのスレッドが、停止やハードウェアの変更を確認する間隔(失敗した再起動の
/// リトライも含む)。
const ENGINE_POLL: Duration = Duration::from_millis(200);
/// 再起動の失敗の後、次を試すまでの時間(秒)。失敗が3回(再起動ポリシーの上限)で
/// 約6秒になる。Bluetooth のヘッドセットはプロファイルの切り替えに、使えるように
/// なるまで3秒より長くかかることがある。
const RETRY_AFTER_S: f64 = 3.0;

const PERMISSION_HELP: &str = "grant Microphone access to this app (System Settings > Privacy & \
     Security > Microphone)";

/// デフォルトの入力デバイス用の [`AudioSource`]。16 kHz のモノラル PCM16
/// ([`MicSource::with_rate`] で指定したレートでもよい。0 ならデバイスのレートのまま)。
///
/// [`AudioSource::start`] はブロックする。初回起動では、システムのマイクのプロンプトが
/// 開いている間、最大1分。それ以外では、エンジンの起動中に最大数秒。
/// `spawn_blocking`(または普通のスレッド)から呼ぶこと。非同期ランタイム上で直接
/// 呼んではならない。
///
/// プロンプトには、責任を持つアプリの名前が出る(ターミナルから実行した場合は
/// ターミナル)。それ以外の方法で起動したバイナリには、`NSMicrophoneUsageDescription`
/// を持つ Info.plist の埋め込みが必要で、なければ macOS は最初のマイク使用時に
/// それを終了させる。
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

/// 初回起動では尋ねて答えを待つ。許可されなければ失敗する。
fn ensure_permission() -> Result<(), AudioError> {
    if super::apps::microphone_status().is_none() {
        // チェック自体が使えない。エンジンに試させる。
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

/// チャンクのストリーム。drop するとエンジンのスレッドが止まる。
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

/// tap ごとの状態。オーディオスレッドからだけ触る(ブロックが `Fn` なので
/// mutex の後ろに置く)。
struct TapState {
    tx: fmpsc::Sender<AudioChunk>,
    resampler: Resampler,
    /// リサンプラーを作ったときの入力レート。別のレートのバッファが来たら(ハードウェアが
    /// 途中で変わった)、リサンプラーを作り直す。
    device_rate: f64,
}

impl TapState {
    fn handle(&mut self, buf: &AVAudioPCMBuffer) {
        // SAFETY: エンジンが渡したバッファと、そのフォーマットに対する、プロパティの読み取り。
        let (frames, format) = unsafe { (buf.frameLength() as usize, buf.format()) };
        // SAFETY: 生きたフォーマットに対する、単なるプロパティの読み取り。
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
            // デバイスのレートが変わった(内蔵の 48 kHz から、ヘッドセットの 24 kHz へ)。
            // すべてのバッファを捨てずに、それに追従する。
            self.resampler = Resampler::new(rate.round() as u32, self.resampler.output_rate());
            self.device_rate = rate;
        }
        // SAFETY: 上と同じ。フォーマットが float でなければ null になる。
        let data = unsafe { buf.floatChannelData() };
        if frames == 0 || data.is_null() {
            return;
        }
        let mono = if interleaved {
            // SAFETY: インターリーブされた float のデータは、frames * channels 個の
            // サンプルを持つ1つのバッファで、tap のコールバックの間有効である。
            let first = unsafe { *data };
            let all = unsafe { std::slice::from_raw_parts(first.as_ptr(), frames * channels) };
            mix_interleaved(all, channels)
        } else {
            let planes: Vec<&[f32]> = (0..channels)
                .map(|c| {
                    // SAFETY: インターリーブされていないデータは、チャンネルごとに1つの
                    // ポインタ(`channels` 個)を持ち、それぞれが `frames` 個のサンプルを指す。
                    // tap のコールバックの間有効である。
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
        // キューが一杯なら、オーディオスレッドをブロックせずに、このチャンクを捨てる。
        let _ = self.tx.try_send(AudioChunk {
            pcm,
            rate: self.resampler.output_rate(),
        });
    }
}

type TapBlock = RcBlock<dyn Fn(NonNull<AVAudioPCMBuffer>, NonNull<AVAudioTime>)>;

const ENGINE_EXCEPTION: &str = "the audio engine raised an exception";

/// tap を入れて開始したエンジン。ブロックは tap が外されるまで生きていなければ
/// ならない。drop すると、そのチャンク送信側のコピーも drop される。
struct Running {
    input: Retained<AVAudioInputNode>,
    _block: TapBlock,
}

/// 入力フォーマットを読み、tap を入れて、エンジンを開始する。ここでの AVAudioEngine の
/// 呼び出しは、Objective-C の例外を投げうる(入力デバイスがない、読んでから入れるまでの
/// 間にフォーマットが変わる)ので、呼び出し側が `catch` の内側で実行する。
fn start_tap_inner(
    engine: &AVAudioEngine,
    rate: u32,
    tx: &fmpsc::Sender<AudioChunk>,
) -> Result<Running, AudioError> {
    // SAFETY (this block): 単なる AVAudioEngine の読み取り。例外は呼び出し側が捕まえる。
    let input = unsafe { engine.inputNode() };
    let format = unsafe { input.outputFormatForBus(0) };
    let device_rate = unsafe { format.sampleRate() };
    let channels = unsafe { format.channelCount() } as usize;
    if !(device_rate.is_finite() && device_rate >= 1.0) || channels == 0 || channels > MAX_CHANNELS
    {
        // 許可がない状態も、ゼロのフォーマットに見える。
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
                // SAFETY: エンジンは、呼び出しの間、有効なバッファを渡す。
                let buf = unsafe { buf.as_ref() };
                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                s.handle(buf);
            });
        },
    );
    // SAFETY: bus 0 は input node に存在する。フォーマットを指定しなければ、tap は
    // bus 自身の現在のフォーマットを使う。サンプルレートとチャンネル数は上で確認済み。
    // ブロックは AVAudioNodeTapBlock に合い、tap が外されるまで(そして、それまで
    // `Running` も)エンジンが retain する。
    unsafe {
        input.installTapOnBus_bufferSize_format_block(0, TAP_FRAMES, None, RcBlock::as_ptr(&block));
    }
    // SAFETY: 設定済みのエンジンを開始する。エラーは NSError で返る。
    if let Err(e) = unsafe { engine.startAndReturnError() } {
        // SAFETY: 上で入れた tap を外す。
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

/// [`start_tap_inner`] に、Objective-C の例外をエラーにする処理を加えたもの。例外の
/// 後、tap が入っていれば外す。
fn start_tap(
    engine: &AVAudioEngine,
    rate: u32,
    tx: &fmpsc::Sender<AudioChunk>,
) -> Result<Running, AudioError> {
    match catch(AssertUnwindSafe(|| start_tap_inner(engine, rate, tx))) {
        Ok(started) => started,
        Err(_) => {
            // SAFETY: 入っているかどうか分からない tap を外すことは許されている。
            // 2回目の例外も捕まえる。
            let _ = catch(AssertUnwindSafe(|| unsafe {
                engine.stop();
                engine.inputNode().removeTapOnBus(0);
            }));
            Err(AudioError::Failed(ENGINE_EXCEPTION.to_owned()))
        }
    }
}

/// エンジンを止め、自分たちの tap を外す。例外は握りつぶす(エンジンはどのみち
/// 破棄する途中だから)。
fn stop_tap(engine: &AVAudioEngine, running: Running) {
    // SAFETY: 自分たちが開始したエンジンを止め、自分たちの tap を外す。
    let _ = catch(AssertUnwindSafe(|| unsafe {
        engine.stop();
        running.input.removeTapOnBus(0);
    }));
    drop(running);
}

/// エンジンの構成変更の通知を監視する。フラグは、通知が届いたキューから
/// 立てられる。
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
        // SAFETY: 通知名は AVFAudio の定数の NSString で、オブジェクトのフィルタは
        // 生きているエンジンである。ブロックはフラグを立てるだけで、どのキューでも
        // 実行されうる(center がコピーする)。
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

    /// 変更のたびに、1回だけ true になる。
    fn take(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }
}

impl Drop for ChangeWatch {
    fn drop(&mut self) {
        // SAFETY: この watch が登録した observer のトークンを外す。
        unsafe { self.center.removeObserver((*self.token).as_ref()) };
    }
}

fn run_engine(
    rate: u32,
    tx: fmpsc::Sender<AudioChunk>,
    ready: &mpsc::Sender<Result<(), AudioError>>,
    stop: &mpsc::Receiver<()>,
) {
    // SAFETY: 単なる構築で、何も例外を投げない。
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
    // ストリーム(stop の送信側を持つ)が drop されるか、オーディオ構成の変更後の再起動が
    // 失敗し続けるまで続ける。
    // 再起動の失敗の後。新しい変更がなくても、いつ再試行するか。
    let mut retry_at: Option<f64> = None;
    while let Err(mpsc::RecvTimeoutError::Timeout) = stop.recv_timeout(ENGINE_POLL) {
        // 変更(エンジンが自分で止まった)、または前に失敗した再起動。デバイスの現在の
        // フォーマットで、もう一度開始する。消えたばかりのデバイスは、次のデバイスが
        // デフォルトの入力になるまで少し時間がかかることがあるので、再起動に失敗したら、
        // 再試行する前に待つ。
        let changed = watch.take();
        let retry_due = retry_at.is_some_and(|t| super::mono_now() >= t);
        if !changed && !retry_due {
            continue;
        }
        if let Some(r) = running.take() {
            stop_tap(&engine, r);
        }
        // 新しいエンジンにする。古いものは、変更前の入力フォーマットを報告し続けることがあり、
        // その場合、tap は使えない。
        drop(watch);
        // SAFETY: 単なる構築で、何も例外を投げない。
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
    // `tx` はここで、最後の tap ブロックの後に drop される。ストリームが終わる。
}
