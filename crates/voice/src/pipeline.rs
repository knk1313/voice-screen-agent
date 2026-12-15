//! Audio chunks -> VAD -> partial and final transcripts -> decisions -> events.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::mpsc::Sender;
use tokio::time::Instant;
use vsa_types::decide::{ADDRESSED_TO_AGENT, INTENT_COMPLETE, addressed_to_agent, intent_complete};
use vsa_types::{AudioChunk, AudioStream, Decider, Question, Stt};

use crate::utterance::Utterance;
use crate::vad::{EnergyVad, VadEvent};

#[derive(Clone, Debug)]
pub struct VoiceConfig {
    /// How often the utterance so far is transcribed while speech continues.
    pub partial_every: Duration,
    /// Act early when min(addressed, intent complete) reaches this.
    pub act_threshold: f64,
    /// A partial needs at least this many words before it is judged.
    pub min_words: usize,
    /// A finished utterance is for the agent when the addressed probability
    /// reaches this.
    pub addressed_threshold: f64,
    /// Longest wait for one decider call; a timeout counts as a failure.
    pub decide_timeout: Duration,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            partial_every: Duration::from_secs(1),
            act_threshold: 0.7,
            min_words: 4,
            addressed_threshold: 0.5,
            decide_timeout: Duration::from_secs(5),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum VoiceEvent {
    /// A transcript of the utterance so far.
    Partial { text: String },
    /// The request is clear and addressed to the agent before the speaker has
    /// finished. Sent at most once per utterance.
    Intent { text: String, probability: f64 },
    /// The full transcript of an utterance that was addressed to the agent.
    /// Always follows an `Intent` for the same utterance.
    Final { text: String },
    /// Speech that was not acted on (not addressed, a failed check or a
    /// failed transcription).
    Ignored { text: String, reason: String },
}

/// Turns audio into [`VoiceEvent`]s.
///
/// `VoicePipeline::run` consumes the stream until it ends or the event
/// receiver is dropped. While an utterance is open the audio so far is
/// transcribed every `partial_every` with at most one transcription in
/// flight; a partial that is clear and addressed to the agent fires `Intent`
/// once. When the utterance ends any unfinished partial is dropped and the
/// whole utterance is transcribed for `Final` or `Ignored`.
///
/// Failures never stop the pipeline: a failed transcription skips that
/// transcript, and a failed or slow decider means "not addressed".
pub struct VoicePipeline {
    stt: Arc<dyn Stt>,
    decider: Option<Arc<dyn Decider>>,
    cfg: VoiceConfig,
}

type Inflight = Pin<Box<dyn Future<Output = PartialOutcome> + Send>>;

enum PartialOutcome {
    Nothing,
    Intent { text: String, probability: f64 },
    ChannelClosed,
}

enum Wake {
    Partial(PartialOutcome),
    Audio(Option<AudioChunk>),
    ReceiverGone,
}

#[derive(Default)]
struct State {
    fired: bool,
    last_partial: Option<Instant>,
    inflight: Option<Inflight>,
}

async fn next_partial(slot: &mut Option<Inflight>) -> PartialOutcome {
    match slot {
        Some(fut) => {
            let out = fut.as_mut().await;
            *slot = None;
            out
        }
        None => std::future::pending().await,
    }
}

/// P(true) for each question, combined as the minimum. `None` when there is
/// no usable answer: the caller fails closed.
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
    events: Sender<VoiceEvent>,
    pcm: Vec<i16>,
    rate: u32,
    /// An intent already fired for this utterance: publish the partial only.
    skip_decide: bool,
}

impl PartialJob {
    async fn run(self) -> PartialOutcome {
        let Ok(text) = self.stt.transcribe(&self.pcm, self.rate).await else {
            return PartialOutcome::Nothing;
        };
        let text = text.trim().to_owned();
        if text.is_empty() {
            return PartialOutcome::Nothing;
        }
        let words = text.split_whitespace().count();
        let event = VoiceEvent::Partial { text: text.clone() };
        if self.events.send(event).await.is_err() {
            return PartialOutcome::ChannelClosed;
        }
        if self.skip_decide || words < self.cfg.min_words {
            return PartialOutcome::Nothing;
        }
        let p = judge(
            self.decider.as_deref(),
            self.cfg.decide_timeout,
            &text,
            true,
        )
        .await;
        match p {
            Some(p) if p >= self.cfg.act_threshold => PartialOutcome::Intent {
                text,
                probability: p,
            },
            _ => PartialOutcome::Nothing,
        }
    }
}

impl VoicePipeline {
    pub fn new(stt: Arc<dyn Stt>, decider: Option<Arc<dyn Decider>>, cfg: VoiceConfig) -> Self {
        Self { stt, decider, cfg }
    }

    pub async fn run(self, audio: AudioStream, events: Sender<VoiceEvent>) {
        let mut audio = audio;
        let mut state = State::default();
        let mut vad: Option<EnergyVad> = None;
        loop {
            let wake = tokio::select! {
                out = next_partial(&mut state.inflight) => Wake::Partial(out),
                chunk = audio.next() => Wake::Audio(chunk),
                () = events.closed() => Wake::ReceiverGone,
            };
            let alive = match wake {
                Wake::ReceiverGone => false,
                Wake::Partial(out) => self.on_partial(out, &mut state, &events).await,
                Wake::Audio(None) => {
                    if let Some(vad) = vad.as_mut() {
                        let rate = vad.rate();
                        let tail = vad.flush();
                        if !self.on_vad(tail, rate, &mut state, &events).await {
                            return;
                        }
                    }
                    return;
                }
                Wake::Audio(Some(chunk)) => {
                    if chunk.rate == 0 || chunk.pcm.is_empty() {
                        true
                    } else {
                        let mut ok = true;
                        if vad.as_ref().is_some_and(|v| v.rate() != chunk.rate) {
                            // The source changed rate: close what is open.
                            if let Some(old) = vad.as_mut() {
                                let rate = old.rate();
                                let tail = old.flush();
                                ok = self.on_vad(tail, rate, &mut state, &events).await;
                            }
                            vad = None;
                        }
                        if ok {
                            let v = vad.get_or_insert_with(|| EnergyVad::new(chunk.rate));
                            let evs = v.feed(&chunk.pcm);
                            ok = self.on_vad(evs, chunk.rate, &mut state, &events).await;
                        }
                        ok
                    }
                }
            };
            if !alive {
                return;
            }
        }
    }

    async fn on_partial(
        &self,
        out: PartialOutcome,
        state: &mut State,
        events: &Sender<VoiceEvent>,
    ) -> bool {
        match out {
            PartialOutcome::Nothing => true,
            PartialOutcome::ChannelClosed => false,
            PartialOutcome::Intent { text, probability } => {
                if state.fired {
                    return true;
                }
                state.fired = true;
                events
                    .send(VoiceEvent::Intent { text, probability })
                    .await
                    .is_ok()
            }
        }
    }

    /// Returns false when the pipeline should stop (receiver gone).
    async fn on_vad(
        &self,
        evs: Vec<VadEvent>,
        rate: u32,
        state: &mut State,
        events: &Sender<VoiceEvent>,
    ) -> bool {
        for ev in evs {
            match ev {
                VadEvent::Start { .. } => {
                    state.fired = false;
                    state.inflight = None;
                    state.last_partial = Some(Instant::now());
                }
                VadEvent::Speech { pcm, .. } => self.maybe_start_partial(&pcm, rate, state, events),
                VadEvent::End { pcm, .. } => {
                    // An unfinished partial is superseded by the final.
                    state.inflight = None;
                    if !self.finish(pcm, rate, state, events).await {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn maybe_start_partial(
        &self,
        pcm: &Utterance,
        rate: u32,
        state: &mut State,
        events: &Sender<VoiceEvent>,
    ) {
        if state.inflight.is_some() {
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
            events: events.clone(),
            pcm: pcm.to_vec(),
            rate,
            skip_decide: state.fired,
        };
        state.inflight = Some(Box::pin(job.run()));
    }

    async fn finish(
        &self,
        pcm: Utterance,
        rate: u32,
        state: &mut State,
        events: &Sender<VoiceEvent>,
    ) -> bool {
        let fired = std::mem::take(&mut state.fired);
        let samples = pcm.to_vec();
        drop(pcm);
        let text = match self.stt.transcribe(&samples, rate).await {
            Ok(t) => t.trim().to_owned(),
            Err(e) => {
                let ev = VoiceEvent::Ignored {
                    text: String::new(),
                    reason: format!("speech-to-text failed: {e}"),
                };
                return events.send(ev).await.is_ok();
            }
        };
        if text.is_empty() {
            return true;
        }
        let p = if fired {
            Some(1.0)
        } else {
            judge(
                self.decider.as_deref(),
                self.cfg.decide_timeout,
                &text,
                false,
            )
            .await
        };
        match p {
            Some(p) if p >= self.cfg.addressed_threshold => {
                if !fired {
                    let intent = VoiceEvent::Intent {
                        text: text.clone(),
                        probability: p,
                    };
                    if events.send(intent).await.is_err() {
                        return false;
                    }
                }
                events.send(VoiceEvent::Final { text }).await.is_ok()
            }
            Some(p) => {
                let reason = format!("not addressed to the agent (p={p:.2})");
                events
                    .send(VoiceEvent::Ignored { text, reason })
                    .await
                    .is_ok()
            }
            None => {
                let reason = "the addressed-to-agent check failed".to_owned();
                events
                    .send(VoiceEvent::Ignored { text, reason })
                    .await
                    .is_ok()
            }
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

    // ---- audio ----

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

    /// `(voiced, milliseconds)` segments, delivered in real (paused) time.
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

    // ---- fakes ----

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

    // ---- tests ----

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
        // Start at ~100 ms into the voice; partials at +1 s, +2 s, +3 s.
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
        // 8 s of speech with a 2.5 s transcription: far fewer than one per second.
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
        // One judged partial (both questions together); the final reuses the
        // intent and asks nothing.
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
        // Three words: below min_words, so no partial is judged; the final is.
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
        // First utterance: its final fails. Second: works.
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
        // The first transcription (a partial) would take an hour.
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
        // Speech that never ends.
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

    #[test]
    fn defaults_match_the_spec() {
        let cfg = VoiceConfig::default();
        assert_eq!(cfg.partial_every, Duration::from_secs(1));
        assert_eq!(cfg.act_threshold, 0.7);
        assert_eq!(cfg.min_words, 4);
        assert_eq!(cfg.addressed_threshold, 0.5);
    }
}
