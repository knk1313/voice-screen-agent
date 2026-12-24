//! ループ全体を動かす、クレート内の fake。台本どおりに返すプロバイダ、
//! プッシュできるフレームフィード、記録するシンク、台本を設定できる gate と
//! decider、そして記録する presenter とログ。タイムスタンプは `tokio::time::Instant` を
//! 使うので、`start_paused` の下のテストでは、仮想の時刻が正確に見える。

use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use serde_json::Value;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};
use vsa_types::Command;
use vsa_types::{
    Activity, AgentState, Answer, AnswerValue, AppRef, Assessment, ChatRequest, CommandSink,
    CoordinateSpace, Decider, Element, ElementSource, ElementTable, EventLog, ExecError,
    ExecOutcome, Frame, FrameFeed, GlobalPoint, HeldState, HoldTarget, Ink, InterruptFlag, Mode,
    ModelError, OsEvent, ParsedCommand, Presenter, Provider, Question, Rect, ReleaseTarget,
    SafetyGate, SessionClock, SharedFrame, Situation, StopFlag, TextStream, Verdict, Via,
};

use crate::{Brain, BrainConfig, BrainDeps};

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// 800x600 のフレームに対してパースした行（不正な行では panic する。テスト専用）。
pub(crate) fn parsed(lines: &[&str]) -> Vec<ParsedCommand> {
    let cfg = vsa_grammar::ParserConfig::pixels(W, H);
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| match vsa_grammar::parse_line(l, i, &cfg) {
            Some(vsa_types::Parsed::Command(c)) => c,
            other => panic!("{l:?}: {other:?}"),
        })
        .collect()
}

// ------------------------------------------------------------------ フレーム

fn encode_jpeg(w: u32, h: u32) -> Bytes {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([
            (x % 251) as u8,
            (y % 241) as u8,
            ((x / 7 + y / 5) % 256) as u8,
        ])
    });
    let mut out = Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 70)
        .encode_image(&img)
        .expect("encode test jpeg");
    Bytes::from(out.into_inner())
}

/// このサイズの JPEG で、ピクセルが [`jpeg`] のものとすべての箇所で違う。
/// 「画面が変わった」。
pub(crate) fn other_jpeg(w: u32, h: u32) -> Bytes {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([255 - (x % 251) as u8, 255 - (y % 241) as u8, 40])
    });
    let mut out = Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 70)
        .encode_image(&img)
        .expect("encode test jpeg");
    Bytes::from(out.into_inner())
}

/// [`jpeg`] の画像から、左上の 96 x 96 ピクセルだけを変えたもの。
/// 隅の 1 か所の変化。
pub(crate) fn corner_jpeg(w: u32, h: u32) -> Bytes {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        if x < 96 && y < 96 {
            image::Rgb([255 - (x % 251) as u8, 255 - (y % 241) as u8, 40])
        } else {
            image::Rgb([
                (x % 251) as u8,
                (y % 241) as u8,
                ((x / 7 + y / 5) % 256) as u8,
            ])
        }
    });
    let mut out = Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 70)
        .encode_image(&img)
        .expect("encode test jpeg");
    Bytes::from(out.into_inner())
}

/// このサイズの本物の JPEG（サイズごとにキャッシュする）。
pub(crate) fn jpeg(w: u32, h: u32) -> Bytes {
    static CACHE: OnceLock<Mutex<HashMap<(u32, u32), Bytes>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut c = lock(cache);
    c.entry((w, h)).or_insert_with(|| encode_jpeg(w, h)).clone()
}

pub(crate) fn jpeg_frame(w: u32, h: u32, seq: u64) -> Frame {
    Frame {
        jpeg: jpeg(w, h),
        width: w,
        height: h,
        t: 0.0,
        seq,
        display: None,
        changed: true,
        diff: 10.0,
        changed_rect: None,
        changed_in_focus: true,
        label: String::new(),
    }
}

/// 3 つの要素。`#1 button "Search" @120,40`、`#2 textfield "Query" =
/// "rust" @400,40`、`#3 button "Delete" (disabled) @700,500`。
pub(crate) fn table(w: u32, h: u32, frame_seq: u64) -> ElementTable {
    let el = |id, role: &str, name: &str, value: Option<&str>, enabled, rect| Element {
        id,
        role: role.to_owned(),
        name: Some(name.to_owned()),
        value: value.map(str::to_owned),
        enabled,
        rect,
        front: true,
    };
    ElementTable {
        table_id: 7,
        frame_seq,
        width: w,
        height: h,
        elements: vec![
            el(
                1,
                "AXButton",
                "Search",
                None,
                true,
                Rect::new(80, 25, 80, 30),
            ),
            el(
                2,
                "AXTextField",
                "Query",
                Some("rust"),
                true,
                Rect::new(300, 25, 200, 30),
            ),
            el(
                3,
                "AXButton",
                "Delete",
                None,
                false,
                Rect::new(660, 480, 80, 40),
            ),
        ],
        truncated: false,
        focused: None,
    }
}

/// フレームをプッシュできるフィード。フレームの時刻はセッション時計から
/// 取り、厳密に増加する。
pub(crate) struct FakeFeed {
    clock: SessionClock,
    width: u32,
    height: u32,
    frames: Mutex<Vec<SharedFrame>>,
    seq: watch::Sender<u64>,
    /// `last_error` が報告するもの。
    pub error: Mutex<Option<String>>,
    /// これからプッシュするフレームの、ディスプレイの幾何情報。
    pub display: Mutex<Option<vsa_types::DisplayGeometry>>,
    /// `verified_t` は「いま」を返す。キャプチャは、最新のフレームが
    /// いまも画面を写していると、確認し続ける。
    pub verify_now: AtomicBool,
    /// これからプッシュするフレームは、異なるピクセルを写す。
    pub changed_pixels: AtomicBool,
}

impl FakeFeed {
    pub(crate) fn new(clock: SessionClock, width: u32, height: u32) -> Arc<Self> {
        Arc::new(Self {
            clock,
            width,
            height,
            frames: Mutex::new(Vec::new()),
            seq: watch::Sender::new(0),
            error: Mutex::new(None),
            display: Mutex::new(None),
            verify_now: AtomicBool::new(false),
            changed_pixels: AtomicBool::new(false),
        })
    }

    pub(crate) fn push_at(&self, t: f64, changed: bool, rect: Option<Rect>) -> SharedFrame {
        let mut frames = lock(&self.frames);
        let last = frames.last().map_or(0, |f| f.seq);
        let last_t = frames.last().map_or(f64::MIN, |f| f.t);
        let jpeg = if self.changed_pixels.load(Ordering::SeqCst) {
            other_jpeg(self.width, self.height)
        } else {
            jpeg(self.width, self.height)
        };
        let frame = Arc::new(Frame {
            t: t.max(last_t + 1e-6),
            seq: last + 1,
            changed,
            changed_rect: rect,
            changed_in_focus: changed,
            display: lock(&self.display).clone(),
            jpeg,
            ..jpeg_frame(self.width, self.height, last + 1)
        });
        frames.push(Arc::clone(&frame));
        drop(frames);
        self.seq.send_replace(last + 1);
        frame
    }

    /// 操作中のウィンドウの外だけが変わったフレーム。
    pub(crate) fn push_elsewhere(&self, t: f64) {
        self.push_at(t, true, None);
        let mut frames = lock(&self.frames);
        if let Some(f) = frames.last_mut() {
            Arc::make_mut(f).changed_in_focus = false;
        }
    }

    pub(crate) fn push(&self, changed: bool, rect: Option<Rect>) -> SharedFrame {
        self.push_at(self.clock.now(), changed, rect)
    }

    async fn wait_for(
        &self,
        timeout_after: Duration,
        pred: impl Fn(&Frame) -> bool,
    ) -> Option<SharedFrame> {
        let mut rx = self.seq.subscribe();
        timeout(timeout_after, async {
            loop {
                let hit = lock(&self.frames).iter().find(|f| pred(f)).cloned();
                if hit.is_some() {
                    return hit;
                }
                if rx.changed().await.is_err() {
                    return None;
                }
            }
        })
        .await
        .ok()
        .flatten()
    }
}

#[async_trait]
impl FrameFeed for FakeFeed {
    fn newest(&self) -> Option<SharedFrame> {
        lock(&self.frames).last().cloned()
    }

    fn latest(&self, n: usize) -> Vec<SharedFrame> {
        let frames = lock(&self.frames);
        let start = frames.len().saturating_sub(n);
        frames[start..].to_vec()
    }

    fn verified_t(&self) -> Option<f64> {
        self.verify_now
            .load(Ordering::SeqCst)
            .then(|| self.clock.now())
    }

    async fn wait_first(&self, timeout_after: Duration) -> Option<SharedFrame> {
        self.wait_for(timeout_after, |_| true).await
    }

    async fn wait_change_after(&self, t: f64, timeout_after: Duration) -> Option<SharedFrame> {
        self.wait_for(timeout_after, |f| f.changed && f.t > t).await
    }

    fn last_error(&self) -> Option<String> {
        lock(&self.error).clone()
    }
}

// ---------------------------------------------------------------- プロバイダ

#[derive(Clone, Debug)]
pub(crate) enum Step {
    /// 待ってから、テキストを返す。
    Chunk(Duration, String),
    /// 待ってから、ストリームを失敗させる。
    Fail(Duration, ModelError),
}

/// 台本どおりの返信 1 つ。
#[derive(Clone, Debug, Default)]
pub(crate) struct Reply {
    pub steps: Vec<Step>,
    pub start_error: Option<ModelError>,
    /// リクエストが、ストリーム（またはエラー）を返すまでにかかる時間。
    pub start_delay: Duration,
}

impl Reply {
    pub(crate) fn text(s: &str) -> Self {
        Self::chunks(&[(0, s)])
    }

    /// チャンク。それぞれ、前のチャンクから遅延（ms）を置いて届く。
    pub(crate) fn chunks(chunks: &[(u64, &str)]) -> Self {
        Self {
            steps: chunks
                .iter()
                .map(|(d, s)| Step::Chunk(ms(*d), (*s).to_owned()))
                .collect(),
            start_error: None,
            start_delay: Duration::ZERO,
        }
    }

    pub(crate) fn after(mut self, start_ms: u64) -> Self {
        self.start_delay = ms(start_ms);
        self
    }

    pub(crate) fn then_fail(mut self, after_ms: u64, e: ModelError) -> Self {
        self.steps.push(Step::Fail(ms(after_ms), e));
        self
    }

    pub(crate) fn start_error(e: ModelError) -> Self {
        Self {
            steps: Vec::new(),
            start_error: Some(e),
            start_delay: Duration::ZERO,
        }
    }
}

/// `stream()` の 1 回の呼び出しが見たことと、したこと。
pub(crate) struct Call {
    pub request: ChatRequest,
    pub at: Instant,
    /// ストリームが drop された（キャンセルされた、または終わった）。
    pub dropped: Arc<AtomicBool>,
    /// ストリームが、台本のステップを使い切った。
    pub finished: Arc<AtomicBool>,
    pub chunks: Arc<Mutex<Vec<(Instant, String)>>>,
}

impl Call {
    pub(crate) fn cancelled(&self) -> bool {
        self.dropped.load(Ordering::SeqCst) && !self.finished.load(Ordering::SeqCst)
    }
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// 返信は順番どおり。最後の返信は繰り返される。
pub(crate) struct ScriptedProvider {
    replies: Mutex<VecDeque<Reply>>,
    last: Mutex<Option<Reply>>,
    pub calls: Mutex<Vec<Call>>,
    pub space: CoordinateSpace,
    /// リクエストの使用量の書き込み先に書く値。
    pub usage: Mutex<Option<vsa_types::ModelUsage>>,
    pub warm_ups: std::sync::atomic::AtomicUsize,
    /// `warm_up` が返す接続時間。
    pub warm_ms: Mutex<Option<f64>>,
}

impl ScriptedProvider {
    pub(crate) fn new(replies: Vec<Reply>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            last: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
            space: CoordinateSpace::Pixels,
            usage: Mutex::new(None),
            warm_ups: std::sync::atomic::AtomicUsize::new(0),
            warm_ms: Mutex::new(None),
        }
    }

    pub(crate) fn user(&self, i: usize) -> String {
        lock(&self.calls)[i].request.user.clone()
    }

    pub(crate) fn system(&self, i: usize) -> String {
        lock(&self.calls)[i].request.system.clone()
    }

    pub(crate) fn count(&self) -> usize {
        lock(&self.calls).len()
    }
}

struct StreamState {
    steps: VecDeque<Step>,
    finished: Arc<AtomicBool>,
    chunks: Arc<Mutex<Vec<(Instant, String)>>>,
    _dropped: DropFlag,
}

#[async_trait]
impl Provider for ScriptedProvider {
    fn name(&self) -> &str {
        "scripted"
    }

    fn coordinate_space(&self) -> CoordinateSpace {
        self.space
    }

    async fn warm_up(&self) -> Option<f64> {
        self.warm_ups.fetch_add(1, Ordering::SeqCst);
        *lock(&self.warm_ms)
    }

    async fn stream(&self, request: ChatRequest) -> Result<TextStream, ModelError> {
        if let (Some(slot), Some(usage)) = (&request.usage, lock(&self.usage).clone()) {
            slot.update(|u| *u = usage);
        }
        let reply = {
            let next = lock(&self.replies).pop_front();
            let mut last = lock(&self.last);
            match next {
                Some(r) => {
                    *last = Some(r.clone());
                    r
                }
                None => last.clone().unwrap_or_default(),
            }
        };
        let dropped = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let chunks = Arc::new(Mutex::new(Vec::new()));
        lock(&self.calls).push(Call {
            request,
            at: Instant::now(),
            dropped: Arc::clone(&dropped),
            finished: Arc::clone(&finished),
            chunks: Arc::clone(&chunks),
        });
        if !reply.start_delay.is_zero() {
            sleep(reply.start_delay).await;
        }
        if let Some(e) = reply.start_error {
            return Err(e);
        }
        let state = StreamState {
            steps: reply.steps.into(),
            finished,
            chunks,
            _dropped: DropFlag(dropped),
        };
        let stream = futures_util::stream::unfold(state, |mut st| async move {
            match st.steps.pop_front() {
                None => {
                    st.finished.store(true, Ordering::SeqCst);
                    None
                }
                Some(Step::Chunk(d, text)) => {
                    if !d.is_zero() {
                        sleep(d).await;
                    }
                    lock(&st.chunks).push((Instant::now(), text.clone()));
                    Some((Ok(text), st))
                }
                Some(Step::Fail(d, e)) => {
                    sleep(d).await;
                    st.steps.clear();
                    Some((Err(e), st))
                }
            }
        });
        Ok(Box::pin(stream))
    }
}

// -------------------------------------------------------------------- シンク

/// presenter とシンクのイベントが共有する順序。"target 10.5,20.5"、
/// "exec click 10 20 left"。
pub(crate) type Journal = Arc<Mutex<Vec<String>>>;

#[derive(Clone, Debug)]
pub(crate) struct Executed {
    pub line: String,
    pub command: Command,
    pub start: Instant,
    pub end: Instant,
    pub frame_seq: Option<u64>,
}

#[derive(Default)]
pub(crate) struct SinkState {
    pub executed: Vec<Executed>,
    pub releases: Vec<Vec<OsEvent>>,
    /// 空でない release が起きた時刻。
    pub release_at: Vec<Instant>,
    pub held: HeldState,
}

#[derive(Clone, Default)]
pub(crate) struct SinkCfg {
    /// execute 1 回ごとに、これだけかかる。
    pub delay: Duration,
    /// 行（完全一致）-> その execute にかかる時間（`delay` の代わり）。
    pub delays: HashMap<String, Duration>,
    /// 行（完全一致）-> エラー（`ExecError::Failed` として報告する）。
    pub errors: HashMap<String, String>,
    /// `Via::DryRun` を報告する（そうでなければ `HidEvents`）。
    pub dry: bool,
    /// 状態を変えるコマンドのたびに、変化したフレームをプッシュする（アプリが反応する）。
    pub react: Option<Arc<FakeFeed>>,
}

pub(crate) struct RecordingSink {
    pub state: Arc<Mutex<SinkState>>,
    pub cfg: SinkCfg,
    pub clock: SessionClock,
    pub journal: Journal,
}

#[async_trait]
impl CommandSink for RecordingSink {
    async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome {
        let start = Instant::now();
        lock(&self.journal).push(format!("exec {}", cmd.line));
        let delay = self
            .cfg
            .delays
            .get(&cmd.line)
            .copied()
            .unwrap_or(self.cfg.delay);
        if !delay.is_zero() {
            sleep(delay).await;
        }
        {
            let mut st = lock(&self.state);
            match &cmd.command {
                Command::Hold(HoldTarget::Key(k)) => st.held.keys.push(k.clone()),
                Command::Hold(HoldTarget::Mouse(b)) => st.held.button = Some(*b),
                Command::Release(ReleaseTarget::Key(k)) => st.held.keys.retain(|h| h != k),
                Command::Release(ReleaseTarget::Mouse) => st.held.button = None,
                Command::Release(ReleaseTarget::All) => st.held = HeldState::default(),
                _ => {}
            }
            st.executed.push(Executed {
                line: cmd.line.clone(),
                command: cmd.command.clone(),
                start,
                end: Instant::now(),
                frame_seq: frame.map(|f| f.seq),
            });
        }
        let posted_t = self.clock.now();
        if let (Some(feed), true) = (&self.cfg.react, cmd.command.is_mutating()) {
            feed.push_at(posted_t + 0.001, true, None);
        }
        ExecOutcome {
            events: Vec::new(),
            posted_t: Some(posted_t),
            injected: !self.cfg.dry,
            via: if self.cfg.dry {
                Via::DryRun
            } else {
                Via::HidEvents
            },
            error: self
                .cfg
                .errors
                .get(&cmd.line)
                .map(|e| ExecError::Failed(e.clone())),
        }
    }

    fn held(&self) -> HeldState {
        lock(&self.state).held.clone()
    }

    fn release_all(&mut self) -> Vec<OsEvent> {
        let mut st = lock(&self.state);
        let held = std::mem::take(&mut st.held);
        let mut events: Vec<OsEvent> = held
            .keys
            .iter()
            .rev()
            .map(|k| OsEvent::KeyUp {
                key: k.clone(),
                flags: Default::default(),
            })
            .collect();
        if let Some(button) = held.button {
            events.push(OsEvent::MouseUp {
                at: None,
                button,
                click_state: 1,
                flags: Default::default(),
            });
        }
        if !events.is_empty() {
            st.release_at.push(Instant::now());
        }
        st.releases.push(events.clone());
        events
    }
}

// -------------------------------------------------------------------- gate

#[derive(Clone, Debug)]
pub(crate) struct Assessed {
    pub line: String,
    pub context: String,
    pub at: Instant,
    /// コマンドを判定したフレーム。
    pub frame_seq: Option<u64>,
}

/// ルール（行の接頭辞）が別の指定をしない限り、すべてを許可する。
pub(crate) struct ScriptedGate {
    rules: Mutex<Vec<(String, Assessment)>>,
    /// `finalize` がユーザーに尋ねられるか（live のモード）。
    pub can_ask: AtomicBool,
    /// 尋ねられたときのユーザーの答え。
    pub user_says_yes: AtomicBool,
    pub delay: Mutex<Duration>,
    /// ユーザーに尋ねるのにかかる時間（gate が尋ねられる `Confirm`）。
    pub ask_delay: Mutex<Duration>,
    /// `finalize` が返るのと同時に実行する（同じ瞬間にフラグを立てるため）。
    pub on_finalize: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    pub assessed: Mutex<Vec<Assessed>>,
    pub finalized: Mutex<Vec<String>>,
    /// `finalize` の各呼び出しに渡された判定。
    pub finalized_verdicts: Mutex<Vec<Verdict>>,
    /// `finalize` の各呼び出しに渡された理由。
    pub finalized_reasons: Mutex<Vec<String>>,
    /// 呼び出しごとに、`finalize` に伝えられた受信先。
    pub receivers: Mutex<Vec<Option<AppRef>>>,
    /// 呼び出しごとに、`finalize` に伝えられた焦点の入力欄。
    pub focuses: Mutex<Vec<Option<vsa_types::FocusedField>>>,
    /// `type` を近道で通すか（焦点がわかったとき）。
    pub fast: AtomicBool,
    /// この名前のアプリが届き先なら、実行の直前に拒否する。
    pub never_into: Mutex<Option<String>>,
}

impl ScriptedGate {
    pub(crate) fn new(can_ask: bool) -> Self {
        Self {
            rules: Mutex::new(Vec::new()),
            can_ask: AtomicBool::new(can_ask),
            user_says_yes: AtomicBool::new(true),
            delay: Mutex::new(Duration::ZERO),
            ask_delay: Mutex::new(Duration::ZERO),
            on_finalize: Mutex::new(None),
            assessed: Mutex::new(Vec::new()),
            finalized: Mutex::new(Vec::new()),
            finalized_verdicts: Mutex::new(Vec::new()),
            finalized_reasons: Mutex::new(Vec::new()),
            receivers: Mutex::new(Vec::new()),
            focuses: Mutex::new(Vec::new()),
            fast: AtomicBool::new(false),
            never_into: Mutex::new(None),
        }
    }

    pub(crate) fn rule(&self, prefix: &str, a: Assessment) {
        lock(&self.rules).push((prefix.to_owned(), a));
    }

    pub(crate) fn assessed_lines(&self) -> Vec<String> {
        lock(&self.assessed)
            .iter()
            .map(|a| a.line.clone())
            .collect()
    }
}

#[async_trait]
impl SafetyGate for ScriptedGate {
    async fn assess(
        &self,
        cmd: &ParsedCommand,
        frame: Option<SharedFrame>,
        context: &str,
    ) -> Assessment {
        lock(&self.assessed).push(Assessed {
            line: cmd.line.clone(),
            context: context.to_owned(),
            at: Instant::now(),
            frame_seq: frame.map(|f| f.seq),
        });
        let delay = *lock(&self.delay);
        if !delay.is_zero() {
            sleep(delay).await;
        }
        lock(&self.rules)
            .iter()
            .find(|(prefix, _)| cmd.line.starts_with(prefix.as_str()))
            .map_or_else(Assessment::allow, |(_, a)| a.clone())
    }

    fn may_take_fast_path(&self, cmd: &ParsedCommand) -> bool {
        self.fast.load(Ordering::SeqCst) && cmd.command.typed_text().is_some()
    }

    fn may_press_unasked(&self, cmd: &Command, receiver: Option<&AppRef>) -> bool {
        self.fast.load(Ordering::SeqCst) && receiver.is_some() && !cmd.is_combo(&["return"])
    }

    fn denied_now(&self, _cmd: &ParsedCommand, now: &Situation<'_>) -> Option<Assessment> {
        let never = lock(&self.never_into).clone()?;
        (now.receiver.map(|r| r.name.as_str()) == Some(never.as_str()))
            .then(|| Assessment::deny("a security prompt"))
    }

    fn fast_path(
        &self,
        _cmd: &ParsedCommand,
        _task: &str,
        now: &Situation<'_>,
    ) -> Option<Assessment> {
        now.focus.map(|_| Assessment {
            backend: "fast path".to_owned(),
            ..Assessment::allow()
        })
    }

    async fn finalize(
        &self,
        cmd: &ParsedCommand,
        a: Assessment,
        now: &Situation<'_>,
    ) -> Assessment {
        lock(&self.finalized).push(cmd.line.clone());
        lock(&self.finalized_verdicts).push(a.verdict);
        lock(&self.finalized_reasons).push(a.reason.clone());
        lock(&self.receivers).push(now.receiver.cloned());
        lock(&self.focuses).push(now.focus.cloned());
        if let Some(hook) = lock(&self.on_finalize).as_ref() {
            hook();
        }
        if a.verdict != Verdict::Confirm || !self.can_ask.load(Ordering::SeqCst) {
            return a;
        }
        let ask = *lock(&self.ask_delay);
        if !ask.is_zero() {
            sleep(ask).await;
        }
        if self.user_says_yes.load(Ordering::SeqCst) {
            Assessment {
                verdict: Verdict::Allow,
                asked: true,
                ..a
            }
        } else {
            Assessment {
                asked: true,
                ..Assessment::deny("the user said no")
            }
        }
    }
}

// ----------------------------------------------------------------- decider

#[derive(Clone, Debug)]
pub(crate) struct Decided {
    pub names: Vec<String>,
    pub text: String,
    pub images: usize,
    pub at: Instant,
}

/// 質問の名前ごとの答え。順番どおりで、最後の答えは繰り返される。
/// `None` は失敗。
#[derive(Default)]
pub(crate) struct ScriptedDecider {
    answers: Mutex<HashMap<String, VecDeque<Option<f64>>>>,
    /// `!sees_screen()` として報告する（オフラインのヒューリスティック）。
    pub blind: AtomicBool,
    pub delay: Mutex<Duration>,
    pub calls: Mutex<Vec<Decided>>,
    pub usage: Mutex<Option<vsa_types::ModelUsage>>,
}

impl ScriptedDecider {
    pub(crate) fn answer(&self, name: &str, ps: &[Option<f64>]) {
        lock(&self.answers).insert(name.to_owned(), ps.iter().copied().collect());
    }

    pub(crate) fn calls_for(&self, name: &str) -> Vec<Decided> {
        lock(&self.calls)
            .iter()
            .filter(|c| c.names.iter().any(|n| n == name))
            .cloned()
            .collect()
    }
}

#[async_trait]
impl Decider for ScriptedDecider {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn decide_with_usage(
        &self,
        questions: &[Question],
        text: &str,
        images: &[SharedFrame],
    ) -> Result<(Vec<Answer>, Option<vsa_types::ModelUsage>), ModelError> {
        let answers = self.decide(questions, text, images).await?;
        Ok((answers, lock(&self.usage).clone()))
    }

    fn sees_screen(&self) -> bool {
        !self.blind.load(Ordering::SeqCst)
    }

    async fn decide(
        &self,
        questions: &[Question],
        text: &str,
        images: &[SharedFrame],
    ) -> Result<Vec<Answer>, ModelError> {
        lock(&self.calls).push(Decided {
            names: questions.iter().map(|q| q.name.clone()).collect(),
            text: text.to_owned(),
            images: images.len(),
            at: Instant::now(),
        });
        let delay = *lock(&self.delay);
        if !delay.is_zero() {
            sleep(delay).await;
        }
        let mut answers = lock(&self.answers);
        let mut out = Vec::new();
        for q in questions {
            let queue = answers
                .get_mut(&q.name)
                .ok_or_else(|| ModelError::Protocol(format!("no answer for {}", q.name)))?;
            let p = if queue.len() > 1 {
                queue.pop_front().flatten()
            } else {
                queue.front().copied().flatten()
            };
            let p = p.ok_or_else(|| ModelError::Protocol("scripted failure".to_owned()))?;
            out.push(Answer {
                name: q.name.clone(),
                value: AnswerValue::Probability(p),
                latency_ms: 1.0,
                backend: "scripted".to_owned(),
            });
        }
        Ok(out)
    }
}

// --------------------------------------------------------- presenter、ログ

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Shown {
    State(AgentState, String),
    Say(String),
    Target(GlobalPoint, String),
    Ink(Ink),
    Clear,
    Turn(u32, u64),
    /// 行、最終的な判定、ok。
    Command(String, Verdict, bool),
    Refused(String, String),
    /// 離した入力。イベントの行として。
    Released(Vec<String>),
    /// auto の一時停止の、行、理由、秒数。
    Pausing(String, String, f64),
}

pub(crate) struct RecordingPresenter {
    pub shown: Mutex<Vec<Shown>>,
    pub journal: Journal,
}

impl RecordingPresenter {
    pub(crate) fn states(&self) -> Vec<AgentState> {
        lock(&self.shown)
            .iter()
            .filter_map(|s| match s {
                Shown::State(st, _) => Some(*st),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn all(&self) -> Vec<Shown> {
        lock(&self.shown).clone()
    }
}

impl Presenter for RecordingPresenter {
    fn state(&self, state: AgentState, detail: &str) {
        lock(&self.shown).push(Shown::State(state, detail.to_owned()));
    }

    fn say(&self, text: &str) {
        lock(&self.shown).push(Shown::Say(text.to_owned()));
    }

    fn target(&self, at: GlobalPoint, label: &str) {
        lock(&self.journal).push(format!("target {},{}", at.x, at.y));
        lock(&self.shown).push(Shown::Target(at, label.to_owned()));
    }

    fn ink(&self, ink: Ink) {
        lock(&self.shown).push(Shown::Ink(ink));
    }

    fn clear(&self) {
        lock(&self.shown).push(Shown::Clear);
    }

    fn turn(&self, turn: u32, frame_seq: u64) {
        lock(&self.shown).push(Shown::Turn(turn, frame_seq));
    }

    fn command(&self, cmd: &ParsedCommand, verdict: &Assessment, outcome: &ExecOutcome) {
        lock(&self.shown).push(Shown::Command(
            cmd.line.clone(),
            verdict.verdict,
            outcome.ok(),
        ));
    }

    fn refused(&self, line: &str, reason: &str) {
        lock(&self.shown).push(Shown::Refused(line.to_owned(), reason.to_owned()));
    }

    fn pausing(&self, cmd: &ParsedCommand, reason: &str, seconds: f64) {
        lock(&self.shown).push(Shown::Pausing(cmd.line.clone(), reason.to_owned(), seconds));
    }

    fn released(&self, events: &[OsEvent]) {
        lock(&self.shown).push(Shown::Released(
            events.iter().map(ToString::to_string).collect(),
        ));
    }
}

#[derive(Default)]
pub(crate) struct MemLog {
    pub events: Mutex<Vec<(String, Value)>>,
}

impl MemLog {
    pub(crate) fn of(&self, kind: &str) -> Vec<Value> {
        lock(&self.events)
            .iter()
            .filter(|(k, _)| k == kind)
            .map(|(_, v)| v.clone())
            .collect()
    }
}

impl EventLog for MemLog {
    fn event(&self, kind: &str, fields: Value) {
        lock(&self.events).push((kind.to_owned(), fields));
    }
}

// --------------------------------------------------- 要素とユーザーの動き

/// どのフレームに対しても、3 要素の [`table`] を読む。読んだ回数（ツリーの
/// 走査）を数え、`latest` のために最新のものを覚えておく。
#[derive(Default)]
pub(crate) struct FakeElements {
    pub reads: Mutex<u32>,
    /// 読んだ表の `focused` に入れる id。
    pub focused: Mutex<Option<u32>>,
    /// 読んだ表の #2（`Query`）の値。`None` なら [`table`] のまま。
    pub query: Mutex<Option<String>>,
    /// 読んだ表に加える変更。
    pub edit: Mutex<Option<fn(&mut ElementTable)>>,
    newest: Mutex<Option<Arc<ElementTable>>>,
}

#[async_trait]
impl ElementSource for FakeElements {
    async fn table_for(&self, frame: &Frame) -> Option<Arc<ElementTable>> {
        *lock(&self.reads) += 1;
        let mut t = table(frame.width, frame.height, frame.seq);
        t.focused = *lock(&self.focused);
        if let Some(v) = lock(&self.query).clone() {
            t.elements[1].value = Some(v);
        }
        if let Some(edit) = *lock(&self.edit) {
            edit(&mut t);
        }
        let t = Arc::new(t);
        *lock(&self.newest) = Some(Arc::clone(&t));
        Some(t)
    }

    fn latest(&self) -> Option<Arc<ElementTable>> {
        lock(&self.newest).clone()
    }
}

/// ある仮想時刻まではビジー（アイドル時間が 0）で、それ以降はその時刻からアイドル。
pub(crate) struct FakeActivity {
    pub busy_until: Mutex<Instant>,
}

impl Activity for FakeActivity {
    fn idle_for(&self) -> Duration {
        Instant::now().saturating_duration_since(*lock(&self.busy_until))
    }
}

// ----------------------------------------------------------------- harness

pub(crate) const W: u32 = 800;
pub(crate) const H: u32 = 600;

/// brain が必要とするものすべてと、検証のために残しておくハンドル。
/// フィールドを設定してから [`Harness::brain`] を呼ぶ。
pub(crate) struct Harness {
    pub clock: SessionClock,
    pub stop: StopFlag,
    pub interrupt: InterruptFlag,
    pub feed: Arc<FakeFeed>,
    pub provider: Arc<ScriptedProvider>,
    pub gate: Arc<ScriptedGate>,
    pub decider: Arc<ScriptedDecider>,
    pub with_decider: bool,
    pub presenter: Arc<RecordingPresenter>,
    pub log: Arc<MemLog>,
    pub sink: Arc<Mutex<SinkState>>,
    pub sink_cfg: SinkCfg,
    pub journal: Journal,
    pub elements: bool,
    pub element_src: Arc<FakeElements>,
    pub activity: Option<Arc<FakeActivity>>,
    pub event_log: Option<Arc<dyn EventLog>>,
    /// 最前面のアプリのフックが報告するもの（`None` はフックなし）。
    pub frontmost: Option<String>,
    /// カーソルのフックが報告するもの（`None` はフックなし）。
    pub cursor: Option<GlobalPoint>,
    /// 受信先のフックが報告するもの（`None` はフックなし）。
    pub receiver: Option<AppRef>,
    /// この時間がたったあとの受信先（待つ間に前のアプリが変わる）。
    pub receiver_later: Option<(Duration, AppRef)>,
    /// 焦点の入力欄のフックが報告するもの（`None` はフックなし）。
    pub focus: Option<vsa_types::FocusedField>,
    /// 焦点の入力欄のフックが呼ばれた回数。
    pub focus_calls: Arc<std::sync::atomic::AtomicUsize>,
    /// 焦点の入力欄のフックが答えるまでにかかる、実時間のブロック。
    pub focus_block: Duration,
    /// `can_act` のフック（`None` はフックなし）。
    pub can_act: Option<crate::CanActFn>,
    /// 区切りフラグ(次の指示が来たときにサーバーが立てる)。
    pub wrap_up: InterruptFlag,
    pub cfg: BrainConfig,
}

impl Harness {
    /// `mode` で動く live の実行。最初のフレームは 1 枚。実行が操作するときは、
    /// シンクが、状態を変えるコマンドのたびに変化したフレームをプッシュする。
    pub(crate) fn new(mode: Mode, replies: Vec<Reply>) -> Self {
        Self::with_provider(mode, ScriptedProvider::new(replies))
    }

    /// live でない drive の実行。シンクは `Via::DryRun` を報告し、
    /// 画面は反応しない。
    pub(crate) fn dry(replies: Vec<Reply>) -> Self {
        Self::with_provider_dry(ScriptedProvider::new(replies))
    }

    pub(crate) fn with_provider(mode: Mode, provider: ScriptedProvider) -> Self {
        Self::build(mode, true, provider)
    }

    pub(crate) fn with_provider_dry(provider: ScriptedProvider) -> Self {
        Self::build(Mode::Drive, false, provider)
    }

    fn build(mode: Mode, live: bool, provider: ScriptedProvider) -> Self {
        let clock = SessionClock::new();
        let feed = FakeFeed::new(clock, W, H);
        feed.push(true, None);
        let journal: Journal = Arc::default();
        let acts = live && mode != Mode::Guide;
        let sink_cfg = SinkCfg {
            dry: !live,
            react: acts.then(|| Arc::clone(&feed)),
            ..SinkCfg::default()
        };
        Self {
            clock,
            stop: StopFlag::new(),
            interrupt: InterruptFlag::new(),
            feed,
            provider: Arc::new(provider),
            gate: Arc::new(ScriptedGate::new(acts)),
            decider: Arc::new(ScriptedDecider::default()),
            with_decider: false,
            presenter: Arc::new(RecordingPresenter {
                shown: Mutex::new(Vec::new()),
                journal: Arc::clone(&journal),
            }),
            log: Arc::default(),
            sink: Arc::default(),
            sink_cfg,
            journal,
            elements: false,
            element_src: Arc::default(),
            activity: None,
            event_log: None,
            frontmost: None,
            cursor: None,
            receiver: None,
            receiver_later: None,
            focus: None,
            focus_calls: Arc::default(),
            focus_block: Duration::ZERO,
            can_act: None,
            wrap_up: InterruptFlag::new(),
            cfg: BrainConfig {
                mode,
                live,
                ..BrainConfig::default()
            },
        }
    }

    pub(crate) fn decide(mut self, name: &str, ps: &[Option<f64>]) -> Self {
        self.with_decider = true;
        self.decider.answer(name, ps);
        self
    }

    pub(crate) fn brain(&self) -> Brain {
        let sink = RecordingSink {
            state: Arc::clone(&self.sink),
            cfg: self.sink_cfg.clone(),
            clock: self.clock,
            journal: Arc::clone(&self.journal),
        };
        let provider: Arc<dyn Provider> = self.provider.clone();
        let mut deps = BrainDeps::new(
            provider,
            self.feed.clone(),
            Box::new(sink),
            self.gate.clone(),
        );
        deps.clock = self.clock;
        deps.stop = self.stop.clone();
        deps.interrupt = self.interrupt.clone();
        deps.presenter = self.presenter.clone();
        deps.log = match &self.event_log {
            Some(l) => Arc::clone(l),
            None => self.log.clone(),
        };
        if self.with_decider {
            deps.decider = Some(self.decider.clone());
        }
        if self.elements {
            deps.elements = Some(self.element_src.clone());
        }
        if let Some(front) = self.frontmost.clone() {
            deps.frontmost_app = Some(Arc::new(move || Some(front.clone())));
        }
        if let Some(at) = self.cursor {
            deps.cursor = Some(Arc::new(move || Some(at)));
        }
        if let Some(a) = &self.activity {
            deps.activity = Some(a.clone());
        }
        if let Some(app) = self.receiver.clone() {
            let (later, begun) = (self.receiver_later.clone(), Instant::now());
            deps.receiver = Some(Arc::new(move || match &later {
                Some((after, next)) if begun.elapsed() >= *after => Some(next.clone()),
                _ => Some(app.clone()),
            }));
        }
        if let Some(f) = self.focus.clone() {
            let calls = Arc::clone(&self.focus_calls);
            let block = self.focus_block;
            deps.focus = Some(Arc::new(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                if !block.is_zero() {
                    std::thread::sleep(block);
                }
                Some(f.clone())
            }));
        }
        deps.can_act = self.can_act.clone();
        deps.wrap_up = self.wrap_up.clone();
        Brain::new(deps, self.cfg.clone())
    }

    pub(crate) fn executed(&self) -> Vec<Executed> {
        lock(&self.sink).executed.clone()
    }

    pub(crate) fn lines(&self) -> Vec<String> {
        self.executed().into_iter().map(|e| e.line).collect()
    }

    pub(crate) fn release_times(&self) -> Vec<Instant> {
        lock(&self.sink).release_at.clone()
    }

    pub(crate) fn released_keys(&self) -> Vec<String> {
        lock(&self.sink)
            .releases
            .iter()
            .flatten()
            .filter_map(|e| match e {
                OsEvent::KeyUp { key, .. } => Some(key.name().to_owned()),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn call(&self, i: usize) -> MutexGuard<'_, Vec<Call>> {
        let calls = lock(&self.provider.calls);
        assert!(calls.len() > i, "provider call {i} never happened");
        calls
    }
}
