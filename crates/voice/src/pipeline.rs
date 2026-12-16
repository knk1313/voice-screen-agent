//! 音声チャンク -> VAD -> 途中と最終の文字起こし -> 判定 -> イベント。
//!
//! 1つのタスクが、1つの `select!` でパイプライン全体を動かす。対象は、音声
//! ストリーム、最大1つの途中の文字起こし、最大1つの最終の文字起こし、イベントの
//! チャネルである。ループ本体は何も待たないので、文字起こしや遅いイベントの
//! 受信側が詰まっていても、VAD は音声を消費し続ける。

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::TrySendError;
use tokio::time::Instant;
use vsa_types::decide::{ADDRESSED_TO_AGENT, INTENT_COMPLETE, addressed_to_agent, intent_complete};
use vsa_types::{AudioChunk, AudioStream, Decider, Question, Stt, VoiceEvent};

use crate::mute::MuteGate;
use crate::utterance::Utterance;
use crate::vad::{EnergyVad, VadEvent};

#[derive(Clone, Debug)]
pub struct VoiceConfig {
    /// 発話が続いている間に、ここまでの発話を文字起こしする間隔。
    pub partial_every: Duration,
    /// min(addressed, intent complete) がこの値に達したら、早めに動く。
    pub act_threshold: f64,
    /// 途中の文字起こしは、判定にかけるまでに最低これだけの語数が必要。スペースの
    /// ないテキストでの語の数え方は [`word_count`] を参照。
    pub min_words: usize,
    /// 発話が終わったとき、addressed の確率がこの値に達したらエージェント宛てとみなす。
    pub addressed_threshold: f64,
    /// decider の1回の呼び出しを待つ最大時間。タイムアウトは失敗として扱う。
    pub decide_timeout: Duration,
    /// 前の発話の最終の文字起こしがまだ処理中のとき、待たせておける終了済みの発話の
    /// 数。もう1つ届くと、いちばん古い待機中のものを捨て、`Ignored` として報告する。
    pub max_pending_finals: usize,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            partial_every: Duration::from_secs(1),
            act_threshold: 0.7,
            min_words: 4,
            addressed_threshold: 0.5,
            decide_timeout: Duration::from_secs(5),
            max_pending_finals: 4,
        }
    }
}

/// 次の final を始める前に、受信側を待ってよいイベントの数。受信側が遅いときに
/// outbox が大きくなりすぎないようにする。圧力は、発話のキュー(そのあとは破棄の
/// ルール)が受け持つ。
const OUTBOX_START_LIMIT: usize = 8;

/// `min_words` のルールのために、文字起こしが何「語」あるかを数える。
///
/// 語とは、空白で区切ったトークンである。ASCII の空白が1つもなく、中国語、日本語、
/// 韓国語の文字(スペースで書かない)を含むテキストは、それらの文字2つを1語と
/// 数える。短い日本語の依頼も早めに判定できるようにするためである。英語など、
/// スペースで区切るテキストは、`split_whitespace` とまったく同じに数える。
pub(crate) fn word_count(text: &str) -> usize {
    let tokens = text.split_whitespace().count();
    if text.chars().any(|c| c.is_ascii_whitespace()) {
        return tokens;
    }
    let cjk = text.chars().filter(|&c| is_cjk(c)).count();
    tokens.max(cjk / 2)
}

fn is_cjk(c: char) -> bool {
    matches!(u32::from(c),
        0x3040..=0x30FF       // ひらがな、カタカナ
        | 0x3400..=0x4DBF     // 漢字 拡張A
        | 0x4E00..=0x9FFF     // 漢字
        | 0xAC00..=0xD7AF     // ハングル音節
        | 0xF900..=0xFAFF     // 漢字 互換
        | 0xFF66..=0xFF9F     // 半角カタカナ
        | 0x20000..=0x2FFFF   // 漢字 拡張B以降
    )
}

/// 音声を [`VoiceEvent`] に変換する。
///
/// `VoicePipeline::run` は、ストリームが終わるか、イベントの受信側が drop される
/// まで消費する。発話が開いている間は、ここまでの音声を `partial_every` ごとに
/// 文字起こしする(同時に実行する文字起こしは最大1つ)。明瞭で、エージェント宛ての
/// 途中結果が出たら、`Intent` を1回だけ発行する。発話が終わると、未完了の途中結果は
/// 捨て、発話全体を文字起こしして `Final` または `Ignored` にする。
///
/// 最終の文字起こしは音声のループと並行して動くので、その処理中も VAD は聞き続ける。
/// その間に終わった発話は順番に待ち、最大 `max_pending_finals` 件まで待てる。それを
/// 超えると、いちばん古い待機中のものを `Ignored` イベントとともに捨てる。イベントは
/// 発話の順序を保つ。
///
/// 遅い受信側への対応: チャネルが満杯のとき(または前のイベントがまだ待っている
/// とき)、`Partial` イベントは捨てる。`Intent`、`Final`、`Ignored` は失わない。小さな
/// outbox に溜め、それも満杯になったら新しい final は始めない。音声のループが
/// 受信側を待つことはない。
///
/// 失敗してもパイプラインは止まらない。文字起こしが失敗したら、その文字起こしは
/// 飛ばす。decider が失敗したり遅かったりしたら、「宛先ではない」とみなす。
pub struct VoicePipeline {
    stt: Arc<dyn Stt>,
    decider: Option<Arc<dyn Decider>>,
    cfg: VoiceConfig,
    mute: Option<MuteGate>,
}

type Inflight<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// 途中の文字起こしで分かったこと。
struct PartialDone {
    /// 文字起こし。あった場合のみ。
    text: Option<String>,
    /// 行動に移せるほど明瞭で、エージェント宛てだったときに設定する。
    intent: Option<(String, f64)>,
}

enum Wake<'a> {
    Partial(PartialDone),
    Final(Vec<VoiceEvent>),
    Permit(
        Result<tokio::sync::mpsc::Permit<'a, VoiceEvent>, tokio::sync::mpsc::error::SendError<()>>,
    ),
    Audio(Option<AudioChunk>),
    ReceiverGone,
}

/// 終了済みの発話。最終の文字起こしを待っているか、その処理中のもの。
struct Utt {
    pcm: Utterance,
    rate: u32,
    /// この発話については、intent をすでに発行した。
    fired: bool,
    /// 前の発話のイベントがまだ先に控えているため、その intent はまだ送られていない。
    /// final が、それを先に送る。
    held: Option<(String, f64)>,
}

enum Slot {
    Utt(Utt),
    /// ここで捨てた発話の数。順序どおりに報告する。
    Dropped(usize),
}

#[derive(Default)]
struct State {
    fired: bool,
    held: Option<(String, f64)>,
    last_partial: Option<Instant>,
    partial: Option<Inflight<PartialDone>>,
    fin: Option<Inflight<Vec<VoiceEvent>>>,
    queue: VecDeque<Slot>,
    outbox: VecDeque<VoiceEvent>,
    mute_epoch: u64,
}

impl State {
    /// 開いている発話を忘れる(ミュートで消えたもの)。
    fn forget_open_utterance(&mut self) {
        self.fired = false;
        self.held = None;
        self.partial = None;
        self.last_partial = None;
    }

    /// 前の発話に、これから出るイベントが残っていない。
    fn nothing_ahead(&self) -> bool {
        self.fin.is_none() && self.queue.is_empty()
    }
}

async fn next_done<T>(slot: &mut Option<Inflight<T>>) -> T {
    match slot {
        Some(fut) => {
            let out = fut.as_mut().await;
            *slot = None;
            out
        }
        None => std::future::pending().await,
    }
}

/// 各質問の P(true) を、最小値で組み合わせたもの。使える答えがないときは `None`
/// で、呼び出し側は fail closed にする。
async fn judge(
    decider: Option<&dyn Decider>,
    timeout: Duration,
    text: &str,
    partial: bool,
) -> Option<f64> {
    let Some(decider) = decider else {
        return Some(1.0);
    };
    let mut questions: Vec<Question> = vec![addressed_to_agent()];
    let mut names = vec![ADDRESSED_TO_AGENT];
    if partial {
        questions.push(intent_complete());
        names.push(INTENT_COMPLETE);
    }
    let answers = tokio::time::timeout(timeout, decider.decide(&questions, text, &[]))
        .await
        .ok()?
        .ok()?;
    let mut p = f64::INFINITY;
    for name in names {
        let v = answers
            .iter()
            .find(|a| a.name == name)
            .and_then(|a| a.probability())?;
        if v.is_nan() {
            return None;
        }
        p = p.min(v);
    }
    Some(p)
}

struct PartialJob {
    stt: Arc<dyn Stt>,
    decider: Option<Arc<dyn Decider>>,
    cfg: VoiceConfig,
    pcm: Vec<i16>,
    rate: u32,
    /// この発話については intent をすでに発行している: partial だけを publish する。
    skip_decide: bool,
}

impl PartialJob {
    async fn run(self) -> PartialDone {
        let none = PartialDone {
            text: None,
            intent: None,
        };
        let Ok(text) = self.stt.transcribe(&self.pcm, self.rate).await else {
            return none;
        };
        let text = text.trim().to_owned();
        if text.is_empty() {
            return none;
        }
        if self.skip_decide || word_count(&text) < self.cfg.min_words {
            return PartialDone {
                text: Some(text),
                intent: None,
            };
        }
        let p = judge(
            self.decider.as_deref(),
            self.cfg.decide_timeout,
            &text,
            true,
        )
        .await;
        let intent = match p {
            Some(p) if p >= self.cfg.act_threshold => Some((text.clone(), p)),
            _ => None,
        };
        PartialDone {
            text: Some(text),
            intent,
        }
    }
}

struct FinalJob {
    stt: Arc<dyn Stt>,
    decider: Option<Arc<dyn Decider>>,
    cfg: VoiceConfig,
    utt: Utt,
}

impl FinalJob {
    /// 発話全体を文字起こしして判定し、送るイベントを順番どおりに返す。
    async fn run(self) -> Vec<VoiceEvent> {
        let Self {
            stt,
            decider,
            cfg,
            utt,
        } = self;
        let Utt {
            pcm,
            rate,
            fired,
            held,
        } = utt;
        let samples = pcm.to_vec();
        drop(pcm);
        let text = match stt.transcribe(&samples, rate).await {
            Ok(t) => t.trim().to_owned(),
            Err(e) => {
                return vec![VoiceEvent::Ignored {
                    text: String::new(),
                    reason: format!("speech-to-text failed: {e}"),
                }];
            }
        };
        if text.is_empty() {
            // intent がすでに出ている(または保留中)かもしれない。受信側に final は来ない
            // と伝え、待たせないようにする。
            return if fired {
                vec![VoiceEvent::Ignored {
                    text: String::new(),
                    reason: "the final transcript was empty".to_owned(),
                }]
            } else {
                Vec::new()
            };
        }
        let p = if fired {
            Some(1.0)
        } else {
            judge(decider.as_deref(), cfg.decide_timeout, &text, false).await
        };
        match p {
            Some(p) if p >= cfg.addressed_threshold => {
                let mut out = Vec::with_capacity(2);
                if !fired {
                    out.push(VoiceEvent::Intent {
                        text: text.clone(),
                        probability: p,
                    });
                } else if let Some((text, probability)) = held {
                    out.push(VoiceEvent::Intent { text, probability });
                }
                out.push(VoiceEvent::Final { text });
                out
            }
            Some(p) => vec![VoiceEvent::Ignored {
                text,
                reason: format!("not addressed to the agent (p={p:.2})"),
            }],
            None => vec![VoiceEvent::Ignored {
                text,
                reason: "the addressed-to-agent check failed".to_owned(),
            }],
        }
    }
}

impl VoicePipeline {
    pub fn new(stt: Arc<dyn Stt>, decider: Option<Arc<dyn Decider>>, cfg: VoiceConfig) -> Self {
        Self {
            stt,
            decider,
            cfg,
            mute: None,
        }
    }

    /// `gate` がミュートされている間は、音声を捨てる([`MuteGate`] を参照)。
    #[must_use]
    pub fn with_mute(mut self, gate: MuteGate) -> Self {
        self.mute = Some(gate);
        self
    }

    pub async fn run(self, audio: AudioStream, events: Sender<VoiceEvent>) {
        let mut audio = audio;
        let mut state = State::default();
        let mut vad: Option<EnergyVad> = None;
        let mut ended = false;
        loop {
            self.pump(&mut state);
            if ended && state.nothing_ahead() && state.outbox.is_empty() {
                return;
            }
            let wake = tokio::select! {
                out = next_done(&mut state.partial) => Wake::Partial(out),
                out = next_done(&mut state.fin) => Wake::Final(out),
                permit = events.reserve(), if !state.outbox.is_empty() => Wake::Permit(permit),
                chunk = audio.next(), if !ended => Wake::Audio(chunk),
                () = events.closed() => Wake::ReceiverGone,
            };
            match wake {
                Wake::ReceiverGone => return,
                Wake::Permit(Err(_)) => return,
                Wake::Permit(Ok(permit)) => {
                    if let Some(ev) = state.outbox.pop_front() {
                        permit.send(ev);
                    }
                }
                Wake::Final(evs) => state.outbox.extend(evs),
                Wake::Partial(done) => {
                    if !Self::on_partial(done, &mut state, &events) {
                        return;
                    }
                }
                Wake::Audio(None) => {
                    ended = true;
                    if let Some(v) = vad.as_mut() {
                        let rate = v.rate();
                        let tail = v.flush();
                        self.on_vad(tail, rate, &mut state);
                    }
                    state.partial = None;
                }
                Wake::Audio(Some(chunk)) => self.on_chunk(chunk, &mut vad, &mut state),
            }
        }
    }

    fn on_chunk(&self, chunk: AudioChunk, vad: &mut Option<EnergyVad>, state: &mut State) {
        if let Some(gate) = &self.mute {
            let epoch = gate.epoch();
            if epoch != state.mute_epoch || gate.is_muted() {
                // エージェントが話している(または話したばかり)ので、ここまでに聞こえた音は
                // エージェント自身の声かもしれない。
                state.mute_epoch = epoch;
                if let Some(v) = vad.as_mut() {
                    v.discard();
                }
                state.forget_open_utterance();
            }
            if gate.is_muted() {
                return;
            }
        }
        if chunk.rate == 0 || chunk.pcm.is_empty() {
            return;
        }
        if vad.as_ref().is_some_and(|v| v.rate() != chunk.rate) {
            // 音声ソースのサンプルレートが変わったので、開いているものを閉じる。
            if let Some(old) = vad.as_mut() {
                let rate = old.rate();
                let tail = old.flush();
                self.on_vad(tail, rate, state);
            }
            *vad = None;
        }
        let v = vad.get_or_insert_with(|| EnergyVad::new(chunk.rate));
        let evs = v.feed(&chunk.pcm);
        self.on_vad(evs, chunk.rate, state);
    }

    /// 受信側がいなくなったら false を返す。
    fn on_partial(done: PartialDone, state: &mut State, events: &Sender<VoiceEvent>) -> bool {
        if let Some(text) = done.text {
            // 途中結果は、前の発話のイベントを追い越さない。チャネルが満杯のときは、
            // 待たずに捨てる。
            if state.nothing_ahead() && state.outbox.is_empty() {
                match events.try_send(VoiceEvent::Partial { text }) {
                    Ok(()) | Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Closed(_)) => return false,
                }
            }
        }
        if let Some((text, probability)) = done.intent
            && !state.fired
        {
            state.fired = true;
            if state.nothing_ahead() {
                state
                    .outbox
                    .push_back(VoiceEvent::Intent { text, probability });
            } else {
                state.held = Some((text, probability));
            }
        }
        true
    }

    fn on_vad(&self, evs: Vec<VadEvent>, rate: u32, state: &mut State) {
        for ev in evs {
            match ev {
                VadEvent::Start { .. } => {
                    state.fired = false;
                    state.held = None;
                    state.partial = None;
                    state.last_partial = Some(Instant::now());
                }
                VadEvent::Speech { pcm, .. } => self.maybe_start_partial(&pcm, rate, state),
                VadEvent::End { pcm, .. } => {
                    // 未完了の途中結果は、final に置き換わる。
                    state.partial = None;
                    let utt = Utt {
                        pcm,
                        rate,
                        fired: std::mem::take(&mut state.fired),
                        held: state.held.take(),
                    };
                    self.enqueue(utt, state);
                }
            }
        }
    }

    fn maybe_start_partial(&self, pcm: &Utterance, rate: u32, state: &mut State) {
        if state.partial.is_some() {
            return;
        }
        let now = Instant::now();
        let due = state
            .last_partial
            .is_none_or(|t| now.duration_since(t) >= self.cfg.partial_every);
        if !due {
            return;
        }
        state.last_partial = Some(now);
        let job = PartialJob {
            stt: Arc::clone(&self.stt),
            decider: self.decider.clone(),
            cfg: self.cfg.clone(),
            pcm: pcm.to_vec(),
            rate,
            skip_decide: state.fired,
        };
        state.partial = Some(Box::pin(job.run()));
    }

    /// 終了済みの発話をキューに入れる。待っているものが多すぎるときは、まだ始めて
    /// いない最古の発話を、その場所の `Dropped` マーカーに置き換えて、順序を保つ。
    fn enqueue(&self, utt: Utt, state: &mut State) {
        let max = self.cfg.max_pending_finals.max(1);
        let waiting = state
            .queue
            .iter()
            .filter(|s| matches!(s, Slot::Utt(_)))
            .count();
        if waiting >= max
            && let Some(slot) = state.queue.iter_mut().find(|s| matches!(s, Slot::Utt(_)))
        {
            *slot = Slot::Dropped(1);
            let mut merged: VecDeque<Slot> = VecDeque::with_capacity(state.queue.len());
            for slot in state.queue.drain(..) {
                match (merged.back_mut(), slot) {
                    (Some(Slot::Dropped(n)), Slot::Dropped(m)) => *n += m,
                    (_, slot) => merged.push_back(slot),
                }
            }
            state.queue = merged;
        }
        state.queue.push_back(Slot::Utt(utt));
    }

    /// 実行中の final がなければ、次の final を開始する。先頭に来た破棄マーカーを
    /// 報告する。開いている発話のために保留していた intent は、その前に何も
    /// なくなった時点で放出する。
    fn pump(&self, state: &mut State) {
        while state.fin.is_none() && state.outbox.len() < OUTBOX_START_LIMIT {
            match state.queue.pop_front() {
                None => break,
                Some(Slot::Dropped(n)) => state.outbox.push_back(VoiceEvent::Ignored {
                    text: String::new(),
                    reason: format!(
                        "dropped {n} utterance(s): speech-to-text could not keep up \
                         and {} were already waiting",
                        self.cfg.max_pending_finals.max(1)
                    ),
                }),
                Some(Slot::Utt(utt)) => {
                    let job = FinalJob {
                        stt: Arc::clone(&self.stt),
                        decider: self.decider.clone(),
                        cfg: self.cfg.clone(),
                        utt,
                    };
                    state.fin = Some(Box::pin(job.run()));
                }
            }
        }
        if state.nothing_ahead()
            && let Some((text, probability)) = state.held.take()
        {
            state
                .outbox
                .push_back(VoiceEvent::Intent { text, probability });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use futures_util::stream;
    use tokio::sync::mpsc;
    use vsa_types::{Answer, AnswerValue, ModelError, QuestionKind, SharedFrame};

    const RATE: u32 = 16_000;

    // ---- 音声 ----

    fn chunk(voiced: bool) -> AudioChunk {
        let n = (RATE / 50) as usize; // 20 ms
        let pcm = (0..n)
            .map(|i| {
                if voiced {
                    let ph = i as f64 * 2.0 * std::f64::consts::PI * 440.0 / f64::from(RATE);
                    (ph.sin() * 8000.0) as i16
                } else {
                    0
                }
            })
            .collect();
        AudioChunk { pcm, rate: RATE }
    }

    /// `(有声か, ミリ秒)` のセグメント。実時間(一時停止した時間)で流す。
    fn audio(segments: &[(bool, u64)]) -> AudioStream {
        let chunks: Vec<AudioChunk> = segments
            .iter()
            .flat_map(|&(v, ms)| (0..ms / 20).map(move |_| chunk(v)))
            .collect();
        Box::pin(stream::unfold(chunks.into_iter(), |mut it| async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            it.next().map(|c| (c, it))
        }))
    }

    const V: bool = true;
    const S: bool = false;

    // ---- フェイク ----

    struct Step {
        delay: Duration,
        reply: Result<String, ModelError>,
    }

    struct RunGuard<'a>(&'a AtomicUsize);
    impl Drop for RunGuard<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn fail() -> Step {
        Step {
            delay: Duration::ZERO,
            reply: Err(ModelError::Transport("boom".into())),
        }
    }

    struct FakeStt {
        default: String,
        delay: Duration,
        script: Mutex<VecDeque<Step>>,
        sample_counts: Mutex<Vec<usize>>,
        running: AtomicUsize,
        max_running: AtomicUsize,
    }

    impl FakeStt {
        fn new(default: &str) -> Self {
            Self {
                default: default.to_owned(),
                delay: Duration::ZERO,
                script: Mutex::new(VecDeque::new()),
                sample_counts: Mutex::new(Vec::new()),
                running: AtomicUsize::new(0),
                max_running: AtomicUsize::new(0),
            }
        }

        fn slow(mut self, ms: u64) -> Self {
            self.delay = Duration::from_millis(ms);
            self
        }

        fn then(self, step: Step) -> Self {
            self.script.lock().expect("lock").push_back(step);
            self
        }

        fn calls(&self) -> Vec<usize> {
            self.sample_counts.lock().expect("lock").clone()
        }
    }

    #[async_trait]
    impl Stt for FakeStt {
        fn name(&self) -> &str {
            "fake-stt"
        }

        async fn transcribe(&self, pcm: &[i16], rate: u32) -> Result<String, ModelError> {
            assert_eq!(rate, RATE);
            self.sample_counts.lock().expect("lock").push(pcm.len());
            let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_running.fetch_max(now, Ordering::SeqCst);
            let _guard = RunGuard(&self.running);
            let step = self.script.lock().expect("lock").pop_front();
            let (delay, reply) = match step {
                Some(s) => (s.delay, s.reply),
                None => (self.delay, Ok(self.default.clone())),
            };
            tokio::time::sleep(delay).await;
            reply
        }
    }

    enum Mode {
        Probs { addressed: f64, complete: f64 },
        Fail,
        Hang,
    }

    struct FakeDecider {
        mode: Mode,
        calls: Mutex<Vec<(Vec<String>, String)>>,
    }

    impl FakeDecider {
        fn new(mode: Mode) -> Arc<Self> {
            Arc::new(Self {
                mode,
                calls: Mutex::new(Vec::new()),
            })
        }

        fn probs(addressed: f64, complete: f64) -> Arc<Self> {
            Self::new(Mode::Probs {
                addressed,
                complete,
            })
        }

        fn calls(&self) -> Vec<(Vec<String>, String)> {
            self.calls.lock().expect("lock").clone()
        }
    }

    #[async_trait]
    impl Decider for FakeDecider {
        fn name(&self) -> &str {
            "fake-decider"
        }

        async fn decide(
            &self,
            questions: &[Question],
            text: &str,
            images: &[SharedFrame],
        ) -> Result<Vec<Answer>, ModelError> {
            assert!(images.is_empty());
            let names = questions.iter().map(|q| q.name.clone()).collect();
            self.calls
                .lock()
                .expect("lock")
                .push((names, text.to_owned()));
            match self.mode {
                Mode::Fail => Err(ModelError::Transport("down".into())),
                Mode::Hang => {
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                    Err(ModelError::Timeout(0))
                }
                Mode::Probs {
                    addressed,
                    complete,
                } => Ok(questions
                    .iter()
                    .map(|q| {
                        assert_eq!(q.kind, QuestionKind::Predicate);
                        let p = if q.name == ADDRESSED_TO_AGENT {
                            addressed
                        } else {
                            complete
                        };
                        Answer {
                            name: q.name.clone(),
                            value: AnswerValue::Probability(p),
                            latency_ms: 1.0,
                            backend: "fake".into(),
                        }
                    })
                    .collect()),
            }
        }
    }

    async fn run(
        stt: &Arc<FakeStt>,
        decider: Option<Arc<FakeDecider>>,
        cfg: VoiceConfig,
        audio: AudioStream,
    ) -> Vec<VoiceEvent> {
        let (tx, mut rx) = mpsc::channel(256);
        let stt: Arc<dyn Stt> = stt.clone();
        let decider = decider.map(|d| d as Arc<dyn Decider>);
        let pipeline = VoicePipeline::new(stt, decider, cfg);
        let handle = tokio::spawn(pipeline.run(audio, tx));
        let mut out = Vec::new();
        while let Some(ev) = rx.recv().await {
            out.push(ev);
        }
        handle.await.expect("pipeline task");
        out
    }

    fn tag(ev: &VoiceEvent) -> &'static str {
        match ev {
            VoiceEvent::Partial { .. } => "partial",
            VoiceEvent::Intent { .. } => "intent",
            VoiceEvent::Final { .. } => "final",
            VoiceEvent::Ignored { .. } => "ignored",
        }
    }

    fn tags(evs: &[VoiceEvent]) -> Vec<&'static str> {
        evs.iter().map(tag).collect()
    }

    // ---- テスト ----

    #[tokio::test(start_paused = true)]
    async fn partials_arrive_once_per_second() {
        let stt = Arc::new(FakeStt::new("hello"));
        let evs = run(
            &stt,
            None,
            VoiceConfig::default(),
            audio(&[(S, 200), (V, 3500), (S, 800)]),
        )
        .await;
        // 音声の約 100 ms 後に開始する。途中結果は +1 秒、+2 秒、+3 秒。
        assert_eq!(
            tags(&evs),
            ["partial", "partial", "partial", "intent", "final"]
        );
        let calls = stt.calls();
        assert_eq!(calls.len(), 4, "three partials and one final");
        assert!(calls.windows(2).all(|w| w[0] < w[1]), "growing: {calls:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn partial_cadence_follows_config() {
        let stt = Arc::new(FakeStt::new("hello"));
        let cfg = VoiceConfig {
            partial_every: Duration::from_millis(400),
            ..VoiceConfig::default()
        };
        let evs = run(&stt, None, cfg, audio(&[(V, 2000), (S, 800)])).await;
        let partials = evs.iter().filter(|e| tag(e) == "partial").count();
        assert!((3..=5).contains(&partials), "{partials}");
    }

    #[tokio::test(start_paused = true)]
    async fn only_one_partial_in_flight() {
        let stt = Arc::new(FakeStt::new("hello").slow(2500));
        let evs = run(
            &stt,
            None,
            VoiceConfig::default(),
            audio(&[(V, 8000), (S, 800)]),
        )
        .await;
        assert_eq!(stt.max_running.load(Ordering::SeqCst), 1);
        let partials = evs.iter().filter(|e| tag(e) == "partial").count();
        // 8 秒の発話で、文字起こしに 2.5 秒かかる場合: 1秒に1回よりずっと少なくなる。
        assert!((2..=3).contains(&partials), "{partials}");
        assert_eq!(evs.last().map(tag), Some("final"));
    }

    #[tokio::test(start_paused = true)]
    async fn intent_fires_once_when_the_smaller_probability_clears_the_threshold() {
        let stt = Arc::new(FakeStt::new("open the browser please"));
        let decider = FakeDecider::probs(0.9, 0.8);
        let evs = run(
            &stt,
            Some(decider.clone()),
            VoiceConfig::default(),
            audio(&[(V, 3500), (S, 800)]),
        )
        .await;
        assert_eq!(
            tags(&evs),
            ["partial", "intent", "partial", "partial", "final"]
        );
        assert_eq!(
            evs[1],
            VoiceEvent::Intent {
                text: "open the browser please".into(),
                probability: 0.8
            }
        );
        // 判定にかけた途中結果は1つ(2つの質問をまとめて)。final はその intent を再利用し、
        // 何も尋ねない。
        let calls = decider.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].0, [ADDRESSED_TO_AGENT, INTENT_COMPLETE]);
    }

    #[tokio::test(start_paused = true)]
    async fn incomplete_partial_does_not_fire_then_final_does() {
        let stt = Arc::new(FakeStt::new("open the browser please"));
        let decider = FakeDecider::probs(0.95, 0.6);
        let evs = run(
            &stt,
            Some(decider.clone()),
            VoiceConfig::default(),
            audio(&[(V, 2500), (S, 800)]),
        )
        .await;
        assert_eq!(tags(&evs), ["partial", "partial", "intent", "final"]);
        match &evs[2] {
            VoiceEvent::Intent { probability, .. } => assert_eq!(*probability, 0.95),
            other => panic!("{other:?}"),
        }
        let calls = decider.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].0, [ADDRESSED_TO_AGENT], "final asks one question");
    }

    #[tokio::test(start_paused = true)]
    async fn threshold_is_inclusive() {
        let stt = Arc::new(FakeStt::new("open the browser please"));
        let decider = FakeDecider::probs(0.7, 0.7);
        let evs = run(
            &stt,
            Some(decider),
            VoiceConfig::default(),
            audio(&[(V, 1500), (S, 800)]),
        )
        .await;
        assert_eq!(tags(&evs), ["partial", "intent", "final"]);
    }

    #[tokio::test(start_paused = true)]
    async fn short_partials_are_not_judged() {
        let stt = Arc::new(FakeStt::new("open the browser"));
        let decider = FakeDecider::probs(1.0, 1.0);
        let evs = run(
            &stt,
            Some(decider.clone()),
            VoiceConfig::default(),
            audio(&[(V, 2500), (S, 800)]),
        )
        .await;
        // 3語: min_words に満たないので、途中結果は判定しない。final は判定する。
        assert_eq!(tags(&evs), ["partial", "partial", "intent", "final"]);
        let calls = decider.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, [ADDRESSED_TO_AGENT]);
    }

    #[tokio::test(start_paused = true)]
    async fn final_without_intent_emits_intent_then_final() {
        let stt = Arc::new(FakeStt::new("go"));
        let decider = FakeDecider::probs(0.6, 0.0);
        let evs = run(
            &stt,
            Some(decider),
            VoiceConfig::default(),
            audio(&[(V, 400), (S, 800)]),
        )
        .await;
        assert_eq!(
            evs,
            [
                VoiceEvent::Intent {
                    text: "go".into(),
                    probability: 0.6
                },
                VoiceEvent::Final { text: "go".into() }
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn not_addressed_is_ignored() {
        let stt = Arc::new(FakeStt::new("did you see the game"));
        let decider = FakeDecider::probs(0.2, 0.9);
        let evs = run(
            &stt,
            Some(decider),
            VoiceConfig::default(),
            audio(&[(V, 400), (S, 800)]),
        )
        .await;
        assert_eq!(evs.len(), 1);
        match &evs[0] {
            VoiceEvent::Ignored { text, reason } => {
                assert_eq!(text, "did you see the game");
                assert!(reason.contains("not addressed"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn decider_failure_fails_closed() {
        let stt = Arc::new(FakeStt::new("open the browser please"));
        let decider = FakeDecider::new(Mode::Fail);
        let evs = run(
            &stt,
            Some(decider.clone()),
            VoiceConfig::default(),
            audio(&[(V, 2500), (S, 800)]),
        )
        .await;
        assert_eq!(tags(&evs), ["partial", "partial", "ignored"]);
        assert!(decider.calls().len() >= 3);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_decider_times_out_and_fails_closed() {
        let stt = Arc::new(FakeStt::new("go"));
        let decider = FakeDecider::new(Mode::Hang);
        let start = tokio::time::Instant::now();
        let evs = run(
            &stt,
            Some(decider),
            VoiceConfig::default(),
            audio(&[(V, 400), (S, 800)]),
        )
        .await;
        assert_eq!(tags(&evs), ["ignored"]);
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test(start_paused = true)]
    async fn no_decider_means_addressed() {
        let stt = Arc::new(FakeStt::new("anything at all"));
        let evs = run(
            &stt,
            None,
            VoiceConfig::default(),
            audio(&[(V, 400), (S, 800)]),
        )
        .await;
        assert_eq!(
            evs,
            [
                VoiceEvent::Intent {
                    text: "anything at all".into(),
                    probability: 1.0
                },
                VoiceEvent::Final {
                    text: "anything at all".into()
                }
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn stt_failure_does_not_kill_the_pipeline() {
        // 最初の発話は final が失敗し、2つめは成功する。
        let stt = Arc::new(FakeStt::new("second one works").then(fail()));
        let evs = run(
            &stt,
            None,
            VoiceConfig::default(),
            audio(&[(V, 400), (S, 1000), (V, 400), (S, 800)]),
        )
        .await;
        assert_eq!(tags(&evs), ["ignored", "intent", "final"]);
        match &evs[0] {
            VoiceEvent::Ignored { reason, .. } => assert!(reason.contains("speech-to-text")),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn failed_partial_is_skipped_and_final_still_arrives() {
        let stt = Arc::new(FakeStt::new("hello there").then(fail()));
        let evs = run(
            &stt,
            None,
            VoiceConfig::default(),
            audio(&[(V, 1500), (S, 800)]),
        )
        .await;
        assert_eq!(tags(&evs), ["intent", "final"]);
    }

    #[tokio::test(start_paused = true)]
    async fn empty_transcript_emits_nothing() {
        let stt = Arc::new(FakeStt::new("   "));
        let evs = run(
            &stt,
            None,
            VoiceConfig::default(),
            audio(&[(V, 2500), (S, 800)]),
        )
        .await;
        assert!(evs.is_empty(), "{evs:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn unfinished_partial_is_cancelled_when_the_utterance_ends() {
        // 最初の文字起こし(途中結果)は1時間かかる。
        let stt = Arc::new(FakeStt::new("done now").then(Step {
            delay: Duration::from_secs(3600),
            reply: Ok("never".into()),
        }));
        let start = tokio::time::Instant::now();
        let evs = run(
            &stt,
            None,
            VoiceConfig::default(),
            audio(&[(V, 1500), (S, 800)]),
        )
        .await;
        assert_eq!(tags(&evs), ["intent", "final"]);
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test(start_paused = true)]
    async fn stream_end_flushes_the_open_utterance() {
        let stt = Arc::new(FakeStt::new("cut off mid sentence"));
        let evs = run(&stt, None, VoiceConfig::default(), audio(&[(V, 600)])).await;
        assert_eq!(tags(&evs), ["intent", "final"]);
    }

    #[tokio::test(start_paused = true)]
    async fn second_utterance_can_fire_its_own_intent() {
        let stt = Arc::new(FakeStt::new("open the browser please"));
        let decider = FakeDecider::probs(0.9, 0.9);
        let evs = run(
            &stt,
            Some(decider),
            VoiceConfig::default(),
            audio(&[(V, 1500), (S, 800), (V, 1500), (S, 800)]),
        )
        .await;
        assert_eq!(
            tags(&evs),
            ["partial", "intent", "final", "partial", "intent", "final"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn silence_only_does_nothing() {
        let stt = Arc::new(FakeStt::new("x"));
        let evs = run(&stt, None, VoiceConfig::default(), audio(&[(S, 3000)])).await;
        assert!(evs.is_empty());
        assert!(stt.calls().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn closing_the_channel_stops_the_pipeline() {
        let stt = Arc::new(FakeStt::new("hello"));
        // 終わらない発話。
        let endless: AudioStream = Box::pin(stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Some((chunk(true), ()))
        }));
        let (tx, mut rx) = mpsc::channel(8);
        let pipeline = VoicePipeline::new(stt, None, VoiceConfig::default());
        let handle = tokio::spawn(pipeline.run(endless, tx));
        let first = rx.recv().await;
        assert!(matches!(first, Some(VoiceEvent::Partial { .. })));
        drop(rx);
        let done = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(
            matches!(done, Ok(Ok(()))),
            "pipeline did not stop: {done:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn closing_the_channel_while_idle_stops_the_pipeline() {
        let stt = Arc::new(FakeStt::new("hello"));
        let idle: AudioStream = Box::pin(stream::pending());
        let (tx, rx) = mpsc::channel(8);
        let pipeline = VoicePipeline::new(stt, None, VoiceConfig::default());
        let handle = tokio::spawn(pipeline.run(idle, tx));
        drop(rx);
        let done = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(done, Ok(Ok(()))));
    }

    // ---- エッジケース ----

    /// 音声ストリームをラップして、最後のチャンクを取り出した時刻を記録する。
    fn timed(stream: AudioStream, drained: Arc<Mutex<Option<Instant>>>) -> AudioStream {
        Box::pin(stream::unfold(
            (stream, drained),
            |(mut s, drained)| async move {
                match s.next().await {
                    Some(c) => Some((c, (s, drained))),
                    None => {
                        *drained.lock().expect("lock") = Some(Instant::now());
                        None
                    }
                }
            },
        ))
    }

    #[tokio::test(start_paused = true)]
    async fn final_transcription_does_not_stall_audio_intake() {
        let stt = Arc::new(FakeStt::new("open the browser").slow(3000));
        let drained = Arc::new(Mutex::new(None));
        let src = timed(
            audio(&[(V, 400), (S, 800), (V, 400), (S, 800)]),
            Arc::clone(&drained),
        );
        let start = Instant::now();
        let (tx, mut rx) = mpsc::channel(64);
        let stt_dyn: Arc<dyn Stt> = stt.clone();
        let handle =
            tokio::spawn(VoicePipeline::new(stt_dyn, None, VoiceConfig::default()).run(src, tx));
        let first = rx.recv().await;
        let first_at = Instant::now();
        let mut evs = vec![first.expect("first event")];
        while let Some(e) = rx.recv().await {
            evs.push(e);
        }
        handle.await.expect("task");
        let drained_at = drained.lock().expect("lock").expect("stream drained");
        // 最初の3秒の文字起こしを実行している間に、2.4 秒分の音声を読む。
        assert!(drained_at < first_at, "audio stalled behind the final");
        assert!(drained_at - start < Duration::from_secs(3));
        assert_eq!(tags(&evs), ["intent", "final", "intent", "final"]);
        assert_eq!(stt.max_running.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn full_queue_drops_the_oldest_waiting_utterance_with_a_reason() {
        let stt = Arc::new(FakeStt::new("open the browser").slow(10_000));
        let cfg = VoiceConfig {
            max_pending_finals: 1,
            ..VoiceConfig::default()
        };
        let evs = run(
            &stt,
            None,
            cfg,
            audio(&[
                (V, 400),
                (S, 800),
                (V, 400),
                (S, 800),
                (V, 400),
                (S, 800),
                (V, 400),
                (S, 800),
            ]),
        )
        .await;
        // 1 が実行され、2 が待ち、3 が 2 を追い出し、4 が 3 を追い出す。文字起こしされる
        // のは 1 と 4 だけで、2つの破棄はその場所で報告される。
        assert_eq!(
            tags(&evs),
            ["intent", "final", "ignored", "intent", "final"]
        );
        match &evs[2] {
            VoiceEvent::Ignored { reason, .. } => assert!(reason.contains("dropped 2"), "{reason}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(stt.calls().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn an_early_intent_waits_for_the_earlier_final() {
        let stt = Arc::new(FakeStt::new("open the browser please").then(Step {
            delay: Duration::from_secs(5),
            reply: Ok("first one here".into()),
        }));
        let decider = FakeDecider::probs(0.9, 0.9);
        let evs = run(
            &stt,
            Some(decider),
            VoiceConfig::default(),
            audio(&[(V, 400), (S, 800), (V, 2000), (S, 800)]),
        )
        .await;
        assert_eq!(tags(&evs), ["intent", "final", "intent", "final"]);
        match (&evs[0], &evs[2]) {
            (VoiceEvent::Intent { text: a, .. }, VoiceEvent::Intent { text: b, .. }) => {
                assert_eq!(a, "first one here");
                assert_eq!(b, "open the browser please");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn muted_audio_never_reaches_the_vad() {
        let stt = Arc::new(FakeStt::new("the agent talking"));
        let gate = MuteGate::new();
        gate.mute();
        let (tx, mut rx) = mpsc::channel(64);
        let stt_dyn: Arc<dyn Stt> = stt.clone();
        let pipeline = VoicePipeline::new(stt_dyn, None, VoiceConfig::default()).with_mute(gate);
        let handle = tokio::spawn(pipeline.run(audio(&[(V, 2000), (S, 800)]), tx));
        assert!(rx.recv().await.is_none());
        handle.await.expect("task");
        assert!(stt.calls().is_empty());
    }

    async fn run_with_mute_schedule(
        stt: &Arc<FakeStt>,
        gate: &MuteGate,
        instant_unmute: bool,
    ) -> Vec<VoiceEvent> {
        let counter = Arc::new(AtomicUsize::new(0));
        let g = gate.clone();
        // 有声のチャンクが30個(600 ms)、そのあとは無音。ミュートはチャンク 15 で行う。
        let src: AudioStream = Box::pin(audio(&[(V, 600), (S, 800)]).inspect(move |_| {
            let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 15 {
                g.mute();
                if instant_unmute {
                    g.unmute();
                }
            }
            if n == 20 {
                g.unmute();
            }
        }));
        let (tx, mut rx) = mpsc::channel(64);
        let stt_dyn: Arc<dyn Stt> = stt.clone();
        let pipeline =
            VoicePipeline::new(stt_dyn, None, VoiceConfig::default()).with_mute(gate.clone());
        let handle = tokio::spawn(pipeline.run(src, tx));
        let mut out = Vec::new();
        while let Some(e) = rx.recv().await {
            out.push(e);
        }
        handle.await.expect("task");
        out
    }

    #[tokio::test(start_paused = true)]
    async fn utterance_in_progress_is_discarded_when_muted() {
        let stt = Arc::new(FakeStt::new("what remains"));
        let gate = MuteGate::new();
        let evs = run_with_mute_schedule(&stt, &gate, false).await;
        // アンミュート後の発話だけが文字起こしされる: 約 11 500 サンプル(声の後半と、
        // 閉じる無音)。ミュート前に聞いた 14 チャンクを残すと、約 15 700 になる。
        let calls = stt.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0] <= 12_000, "{calls:?}");
        assert_eq!(tags(&evs), ["intent", "final"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_mute_between_two_chunks_still_discards() {
        let stt = Arc::new(FakeStt::new("what remains"));
        let gate = MuteGate::new();
        let evs = run_with_mute_schedule(&stt, &gate, true).await;
        let calls = stt.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        // 破棄後で約 12 800。何も捨てなかった場合は約 17 600。
        assert!(calls[0] <= 14_000, "{calls:?}");
        assert_eq!(tags(&evs), ["intent", "final"]);
    }

    #[tokio::test(start_paused = true)]
    async fn unmuted_gate_changes_nothing() {
        let stt = Arc::new(FakeStt::new("open the browser"));
        let (tx, mut rx) = mpsc::channel(64);
        let stt_dyn: Arc<dyn Stt> = stt.clone();
        let pipeline =
            VoicePipeline::new(stt_dyn, None, VoiceConfig::default()).with_mute(MuteGate::new());
        let handle = tokio::spawn(pipeline.run(audio(&[(V, 400), (S, 800)]), tx));
        let mut evs = Vec::new();
        while let Some(e) = rx.recv().await {
            evs.push(e);
        }
        handle.await.expect("task");
        assert_eq!(tags(&evs), ["intent", "final"]);
    }

    #[test]
    fn word_count_keeps_english_and_counts_unspaced_cjk_by_pairs() {
        assert_eq!(word_count(""), 0);
        assert_eq!(word_count("go"), 1);
        assert_eq!(word_count("open the browser"), 3);
        assert_eq!(word_count("  open   the browser please "), 4);
        assert_eq!(word_count("open ブラウザを開いてください"), 2);
        assert_eq!(word_count("開く"), 1);
        assert_eq!(word_count("ブラウザを開いてください"), 6);
        assert_eq!(word_count("ブラウザを開いてください。"), 6);
        assert_eq!(word_count("hello"), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn min_words_does_not_block_early_intent_for_japanese() {
        let stt = Arc::new(FakeStt::new("ブラウザを開いてください"));
        let decider = FakeDecider::probs(0.9, 0.9);
        let evs = run(
            &stt,
            Some(decider.clone()),
            VoiceConfig::default(),
            audio(&[(V, 1500), (S, 800)]),
        )
        .await;
        assert_eq!(tags(&evs), ["partial", "intent", "final"]);
        // 途中結果として判定された(2つの質問とも): 早期経路が動いた。
        let calls = decider.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].0, [ADDRESSED_TO_AGENT, INTENT_COMPLETE]);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_receiver_never_blocks_audio_and_loses_no_final() {
        let stt = Arc::new(FakeStt::new("open the browser"));
        let drained = Arc::new(Mutex::new(None));
        let src = timed(
            audio(&[
                (V, 1500),
                (S, 800),
                (V, 1500),
                (S, 800),
                (V, 1500),
                (S, 800),
            ]),
            Arc::clone(&drained),
        );
        let start = Instant::now();
        let (tx, mut rx) = mpsc::channel(1);
        let stt_dyn: Arc<dyn Stt> = stt.clone();
        let handle =
            tokio::spawn(VoicePipeline::new(stt_dyn, None, VoiceConfig::default()).run(src, tx));
        let mut evs = Vec::new();
        while let Some(e) = rx.recv().await {
            evs.push(e);
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
        handle.await.expect("task");
        let drained_at = drained.lock().expect("lock").expect("drained");
        assert!(
            drained_at - start < Duration::from_secs(10),
            "audio waited for the receiver"
        );
        let kept: Vec<_> = evs.iter().map(tag).filter(|t| *t != "partial").collect();
        assert_eq!(
            kept,
            ["intent", "final", "intent", "final", "intent", "final"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_final_after_an_intent_is_reported_as_ignored() {
        let stt = Arc::new(FakeStt::new("   ").then(Step {
            delay: Duration::ZERO,
            reply: Ok("open the browser please".into()),
        }));
        let decider = FakeDecider::probs(0.9, 0.9);
        let evs = run(
            &stt,
            Some(decider),
            VoiceConfig::default(),
            audio(&[(V, 1500), (S, 800)]),
        )
        .await;
        assert_eq!(tags(&evs), ["partial", "intent", "ignored"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_final_after_an_intent_is_reported_as_ignored() {
        let stt = Arc::new(
            FakeStt::new("open the browser please")
                .then(Step {
                    delay: Duration::ZERO,
                    reply: Ok("open the browser please".into()),
                })
                .then(fail()),
        );
        let decider = FakeDecider::probs(0.9, 0.9);
        let evs = run(
            &stt,
            Some(decider),
            VoiceConfig::default(),
            audio(&[(V, 1500), (S, 800)]),
        )
        .await;
        assert_eq!(tags(&evs), ["partial", "intent", "ignored"]);
    }

    #[test]
    fn defaults_match_the_spec() {
        let cfg = VoiceConfig::default();
        assert_eq!(cfg.partial_every, Duration::from_secs(1));
        assert_eq!(cfg.act_threshold, 0.7);
        assert_eq!(cfg.min_words, 4);
        assert_eq!(cfg.addressed_threshold, 0.5);
    }
}
