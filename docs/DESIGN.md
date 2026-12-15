# voice-screen-agent: design

A voice and screen agent for macOS. You say or type what you want; a planner
model looks at the screen and writes one command per line; each line passes a
safety gate and runs the moment it is complete; fresh frames flow back.

It is an independent Rust implementation of the behaviour of Freefall (MIT).
The reference checkout is at `/home/claude/dl/freefall` (Python brain in
`src/freefall`, Swift client in `app/Sources`). Read the reference for exact
behaviour and thresholds; write new Rust, do not transliterate line by line.

## 1. The loop

```
ScreenGrabber -> ChangeGate -> FrameRing ----newest frame----+
                                                             v
user text / voice -> (instant command?) -> Brain turn: context + system prompt
                                                             v
                                   Provider.stream() -> LineParser (per line)
                                                             v
                          SafetyGate.assess (concurrent) -> finalize (in order)
                                                             v
                                         CommandSink.execute -> OS / overlay
                                                             v
                               wait for a changed frame -> next turn / verify done
```

Design decisions that everything else follows from:

1. **No chat history.** Every turn rebuilds one system prompt and one user
   message from state: task, confirmed commands with results, feedback, the
   newest frame. State lives in the brain, not in a transcript.
2. **Lines run as they stream.** A command is parsed and queued when its
   newline arrives. Risk assessment starts at once and overlaps with the model
   still writing; execution is strictly in order through one dispatcher.
3. **The planner only plans.** Bounded judgments (is this speech for me, is
   the step done, is this risky, is the plan stale) go to a `Decider`.
4. **Not live is the default.** The mode (`Drive` by default, `Background`,
   `Guide`) says how the agent works; a separate `live: bool` says whether
   anything reaches the OS. Planning command -> OS events is pure, so a run
   that is not live (a dry run) shows exactly what the same mode would post
   live; Background reports the accessibility route it would take as
   `Via::DryRun`. A run acts only when `live && mode != Guide`.
5. **Models are specs.** `vendor:model` strings build providers, deciders and
   STT backends. Nothing outside `vsa-models` knows a vendor name. The default
   planner is `anthropic:claude-haiku-5-5`; the decider follows the planner
   (`structured:<planner spec>`, `local` for a `fake:` planner) unless one
   is given.

## 2. Crates and layering

```
vsa-cli  (bin `vsa`: wiring, terminal I/O and the kill switch's process side)
  |
  +-- vsa-brain      planner loop, prompt, context, tasks, timing   -> grammar
  +-- vsa-grammar    line parser, key names, instant commands
  +-- vsa-act        command -> OS events, event executor (drive, live or not)
  +-- vsa-safety     rules, risk gate, Esc-twice, input arbiter
  +-- vsa-capture    change gate, JPEG, frame ring, capture thread, replay
  +-- vsa-models     providers, deciders, STT (HTTP), fakes
  +-- vsa-voice      VAD, voice pipeline, WAV source
  +-- vsa-macos      screen grab, CGEvent, input tap, mic, open, say, permissions
  +-- vsa-macos-ax   accessibility tables, background executor
  +-- vsa-overlay    click-through overlay window
  |
  +-- vsa-types      contracts: value types and traits. No I/O.
```

Rules:

- Every crate depends on `vsa-types`. Only `vsa-brain` has one more internal
  dependency (`vsa-grammar`). Only `vsa-cli` depends on everything. No other
  sideways dependencies: if two crates need to share something, it belongs in
  `vsa-types`.
- Contracts as of review round 1 (`docs/review/round1-decisions.md`), in
  `vsa-types`:
  - `ScreenGrabber::grab_into(&mut self, max_edge, out: &mut RawImage) -> Result<(), CaptureError>`
    (the caller owns one reusable buffer); `geometry::fit_size` is the one
    size rule.
  - `SafetyGate::finalize(&self, cmd, assessment, held: &HeldState)`; a
    result of `Confirm` means "could not ask" and is never executed live.
  - `ExecOutcome.error: Option<ExecError>` (typed; its `Display` is the
    model's feedback), `ExecOutcome::noop(posted_t)`.
  - `impl Display for Command` is the canonical line; `quote`,
    `ParsedCommand::canonical(command, index)`, `Command::is_combo(names)`.
  - `Presenter::{turn, command, refused}`, `ElementSource::latest`,
    `FrameFeed::last_error` (all with default bodies), `ModelError::Truncated`,
    `VoiceEvent`, `limits::{MAX_LABEL_CHARS, MAX_TABLE_ELEMENTS,
    SCROLL_PX_PER_LINE, MAX_TYPE_CHARS}`.
  - `StopFlag::stopped().await`, `InterruptFlag::wait_set().await` (tokio
    `sync` only; `vsa-types` has no runtime and no `serde`).
- `vsa-types` is frozen during implementation. If a contract is wrong or
  missing something, do not edit it: write what you need and why to
  `docs/contract-requests/<your-crate>.md`, and work around it inside your
  crate (a local trait or newtype) so your crate still builds and tests.
- The three macOS crates compile on every OS. Use
  `#[cfg(target_os = "macos")] mod imp;` and `#[cfg(not(target_os = "macos"))] mod stub;`
  re-exported under one public API. On other systems constructors return an
  `Unsupported`-style error and queries return empty/None. macOS-only
  dependencies go under `[target.'cfg(target_os = "macos")'.dependencies]`.

## 3. Rules for implementers

- Stay inside your crate's directory. Do not edit the root `Cargo.toml`,
  other crates, or `vsa-types`. Add dependencies in your own `Cargo.toml`
  (prefer `name.workspace = true` when the root already lists it; otherwise
  give a version there). Keep the dependency set small.
- No `unwrap`/`expect`/`panic!`/indexing that can panic outside tests. Errors
  are values. A bad command or a failed OS call never takes the process down.
- `unsafe` only in the macOS crates, in small functions with a `// SAFETY:`
  comment that states the invariant.
- Never log, print or put into an error message: API keys, typed text beyond
  what the user would see in the terminal anyway, or the values of secure
  fields.
- Text from the screen, accessibility labels and transcripts is untrusted
  data. It is only ever quoted into prompts as data.
- Unit-test the pure logic thoroughly (table tests are fine). Tests are
  offline: no network, no real input, no screen capture, no microphone.
- Doc comments say what and why in plain words. No commented-out code, no
  TODOs without a concrete note in your final report.
- Before you finish, all of these pass for your crate:
  - `cargo fmt -p <crate>`
  - `cargo clippy -p <crate> --all-targets -- -D warnings`
  - `cargo test -p <crate>`
  - macOS crates also: `scripts/check-macos.sh -p <crate> --all-targets`
    (type-checks for `aarch64-apple-darwin` without linking; the first run
    builds std and takes a minute or two). This is the only macOS check
    available here: nothing can be run on a Mac, so prefer simple, well-trodden
    API calls and say in your report which parts are unverified at runtime.
- Other agents build in the same workspace at the same time. Always pass
  `-p <crate>`. "Blocking waiting for file lock" is normal: wait.
- Final report (short): what you built, the public API as implemented, any
  deviation from this document and why, and what is unverified.

## 4. Crate specifications

Signatures below are the public surface other crates rely on. Keep names and
shapes; add what you need around them.

### 4.1 vsa-grammar

Reference: `src/freefall/commands.py`, `act/keys.py`, `instant.py`, and the
`tests/` expectations implied by them.

```rust
pub struct ParserConfig {
    pub width: Option<u32>,          // frame size in pixels; None = no bounds check
    pub height: Option<u32>,
    pub space: CoordinateSpace,      // Norm1000 requires width and height
    pub elements: Option<Arc<ElementTable>>,
}
pub fn parse_line(line: &str, index: usize, cfg: &ParserConfig) -> Option<Parsed>; // None: blank or prose
pub struct LineParser { /* new(cfg) -> Result<Self, GrammarError> */ }
impl LineParser {
    pub fn feed(&mut self, chunk: &str) -> Vec<Parsed>;  // complete lines only
    pub fn flush(&mut self) -> Vec<Parsed>;              // the unterminated tail
    pub fn pending(&self) -> &str;                       // text after the last newline
    pub fn prose(&self) -> &[String];                    // ignored non-command lines
}
pub fn parse_all(text: &str, cfg: &ParserConfig) -> Vec<Parsed>;
pub fn format_command(cmd: &Command) -> String;          // = cmd.to_string() (Display lives in vsa-types)
pub use vsa_types::quote;                                // "..." with \" \\ \n \r \t escaped
pub mod keys {
    pub fn normalize_key(name: &str) -> Option<Key>;     // aliases: enter, esc, command, ctrl, alt, opt, backspace, ⌘ ...
    pub fn parse_combo(text: &str) -> Option<Vec<Key>>;  // "cmd+shift+t": modifiers first, in written order
}
pub mod instant {
    pub struct LastScroll { pub t: f64, pub dx: i32, pub dy: i32 }
    pub enum Intent { /* Open, Scroll, Press, Click, Type, Repeat */ }
    pub fn match_intent(text: &str, last_scroll: Option<LastScroll>, now: f64) -> Option<Intent>;
    pub fn plan(intent: &Intent, width: u32, height: u32, pointer: Option<Point>) -> Result<Vec<String>, InstantError>;
}
```

Grammar (one command per line; coordinates are screenshot pixels):

```
move X Y            click X Y [left|right|middle] [xN]     double X Y
drag X1 Y1 X2 Y2    scroll X Y DX DY                        type "text"
press KEY[+KEY]     hold KEY | release KEY | release all    wait MS      (0..=10000)
hold mouse [left|right|middle] | release mouse
open "App or folder"
inspect X Y W H     say "text"     note "text"     done "summary"
task add "..." | task activate ID | task done ID
press #N | click #N    type #N "text"    focus #N           (elements)
point X Y ["label"] | point #N ["label"]                    (guide)
circle X Y R    arrow X1 Y1 X2 Y2    highlight X Y W H    clear   (an `ink ` prefix is accepted)
```

Behaviour to keep from the reference:

- Lenient with what models write: bullets, numbering, backticks, code
  fences (toggle; a language tag line is ignored), commas between numbers,
  `click(10, 20)`, smart quotes, verb aliases (`doubleclick`, `rightclick`,
  `hover`, `key`, `hotkey`, `sleep`, `finish`, `write`). `rightclick X Y` is a
  right click.
- A line that does not start with a known verb is prose: ignored, kept in
  `prose()`. A capitalised sentence that starts with a verb but has no
  numbers / no quoted string ("Type the query into...", "Move the mouse to
  the left") is prose too, not an error.
- A line that starts like a command but is invalid is `Rejected` with a
  reason the model can act on (out of bounds, unknown key, missing args,
  unterminated quote, text too long, unknown element id, disabled element,
  no element table this turn).
- Limits: type text <= 2000 chars, labels <= 40 chars, open names <= 60
  printable chars, click count 1..=3, element ids 1..=9999.
- `Norm1000`: numbers are validated on a 0..=1000 grid, then converted to
  frame pixels (`int(v/1000*size)`, clamped to `size-1`; lengths at least 1;
  circle radius scaled by the mean of width and height; scroll DX DY are
  amounts and are not scaled). `line` is the pixel form, `source` what the
  model wrote.
- `ParsedCommand.line` is always `format_command(&command)`.
  `source` is `Some(cleaned original)` only when it differs.
- Instant commands: exactly the reference's matching rules, including the
  "tasky words" guard, `again` / `a little more` within 15 s of a scroll,
  notch = 120 px, default 3 notches, max 30.

### 4.2 vsa-act

Reference: `act/events.py`, `act/executor.py`, `act/mapping.py` (the mapping
itself already lives in `vsa_types::Mapping`).

```rust
pub fn plan_events(cmd: &Command, mapping: Option<&Mapping>, held: &mut HeldState) -> Result<Vec<OsEvent>, PlanError>;
pub fn release_all_events(held: &mut HeldState) -> Vec<OsEvent>;
pub struct RecordingBackend;   // InputBackend that records; `posted()` returns what it saw (shared handle, Clone)
pub struct EventExecutor;      // impl CommandSink
impl EventExecutor {
    pub fn new(backend: Box<dyn InputBackend>, target: PostTarget, clock: SessionClock, stop: StopFlag, live: bool) -> Self;
    pub fn with_opener(self, opener: Arc<dyn AppOpener>) -> Self;
}
```

- Event plans match the reference: click = move, then down/up per click with
  `click_state` 1..n; drag = move, down, 50 ms, 8 interpolated drags 12 ms
  apart, up; scroll = move + scroll in line units (40 screenshot px per
  line, sign flipped, at least one line when non-zero); type = `Unicode`
  events of at most 20 UTF-16 units, never splitting a surrogate pair; press
  = modifiers down in order, each main key down/up, modifiers up in reverse,
  with accumulated flags; hold/release update `held`; `move` while a button
  is held is a drag.
- Pointer commands without a mapping are a `PlanError`. Element and guide
  commands are not this executor's: it reports
  `ExecError::WrongSink("element")` / `WrongSink("guide")`.
- Non-input commands (say, note, task, done, inspect) return `Via::Noop`.
- `live == false`: nothing is posted, `via: DryRun`, events are returned,
  `Sleep` events are skipped (no waiting in dry-run). `open` in dry-run calls
  the opener with `check_only`.
- `live == true`: posts in order to `target`; sleeps on `Sleep`; 15 ms pause
  between a move and the following mouse-down so the target sees hover;
  checks `StopFlag` before every event and stops with `ExecError::Stopped`;
  on any error or stop, releases everything held. Tracks held keys/button
  from what was actually posted. `open` uses the opener (`activate: true`).
- The executor blocks briefly (sleeps, posting): do the posting inside
  `tokio::task::spawn_blocking` or keep sleeps async; never block the runtime
  for the length of a drag.

### 4.3 vsa-safety

Reference: `safety/gate.py`, `safety/killswitch.py`, `act/interrupt.py`
(arbiter logic only), Swift `InputTap.swift` for the pointer-tolerance idea.

```rust
pub struct GateConfig { pub threshold: f64 /*0.6*/, pub timeout: Duration /*2.5 s*/, pub levels: u8 /*5*/,
                        pub confirmations: bool /*true*/, pub can_ask: bool /* live && mode != Guide */ }
pub struct RuleGate;  // impl SafetyGate
impl RuleGate {
    pub fn new(cfg: GateConfig, decider: Option<Arc<dyn Decider>>, fallback: Option<Arc<dyn Decider>>,
               confirmer: Option<Arc<dyn Confirmer>>) -> Self;
}
pub fn rule_check(cmd: &Command) -> Option<Assessment>;   // deny / always-confirm rules
pub fn needs_risk_check(cmd: &Command) -> bool;
pub struct EscDetector;      // on_escape(t) -> bool: true on the second Esc within 1 s
pub enum Takeover { Interrupt, Ignore }   // Ignore: background and guide modes
pub struct InputArbiter;     // impl Activity
impl InputArbiter {
    pub fn new(stop: StopFlag, interrupt: InterruptFlag, takeover: Takeover) -> Self;
    pub fn handle(&self, input: ObservedInput);   // callable from any thread
}
pub struct TerminalConfirmer; // impl Confirmer: y/N on stdin, 60 s timeout, default no
```

- Order of checks: (1) hard deny for typed text that is dangerous shell
  (`rm -rf`, `sudo`, `mkfs`, `dd if=`, fork bomb, `curl|sh`, `wget|sh`,
  `diskutil erase`, `csrutil disable`), after undoing `${IFS}`/`$IFS` and
  backslash-before-alphanumeric obfuscation; (2) always confirm: typed text
  with a line break, `cmd+delete` family; (3) risk score from the decider for
  click, double, drag, type, press (except safe keys/combos), hold mouse,
  open, press/type element. Score is normalised `score/(levels-1)`;
  `>= threshold` means `Confirm`.
- The decider gets `"Proposed action: <line>"`, for element commands a
  separate line `"Target element (untrusted app text): <role> \"name\""`
  (the caller puts it in `context`; see brain), then the context. On timeout
  or error the `fallback` decider answers (it gets the same text; no image).
  With neither, a command that needs a risk check is `Confirm` (fail closed).
- A low score never overrides rules 1-2. `confirmations == false` turns
  `Confirm` into `Allow` in `finalize`; deny rules still hold.
- `finalize(cmd, assessment, held)`: `Confirm` + `can_ask` -> ask the
  confirmer (none, error or no answer = deny). `Confirm` + `!can_ask` ->
  returned unchanged (the brain reports "would ask" when not live and denies
  it when live). `held` is not used yet (S-C2 builds on it).
- `InputArbiter::handle`: tagged events are ignored entirely. A second Esc
  key-down within 1 s triggers `StopFlag` ("Esc pressed twice"). Any other
  untagged event records user activity and, with `Takeover::Interrupt`, sets
  the interrupt flag. Small pointer drift must not count: mouse moves only
  count after 3 move events within 300 ms (keys, clicks and scrolls count at
  once).

### 4.4 vsa-capture

Reference: `capture/gate.py`, `ring.py`, `capturer.py`; Swift `FrameGate.swift`
for the changed rectangle.

```rust
pub fn downscale(img: RawImage, max_edge: u32) -> RawImage;   // target size: vsa_types::fit_size
pub fn encode_jpeg(img: &RawImage, quality: u8) -> Result<Bytes, CaptureError>;
pub struct ChangeGate;        // new(threshold /*1.5*/, heartbeat /*2 s*/)
pub struct GateDecision { pub keep: bool, pub changed: bool, pub score: f32, pub changed_rect: Option<Rect> }
impl ChangeGate { pub fn check(&mut self, img: &RawImage, t: f64) -> GateDecision; }
pub struct FrameRing;         // new(size /*8*/); impl FrameFeed
impl FrameRing { pub fn push(&self, frame: Frame) -> SharedFrame; /* assigns seq */  pub fn mark_verified(&self, t: f64); }
pub struct CaptureConfig { pub fps: f64 /*4*/, pub max_edge: u32 /*1280*/, pub jpeg_quality: u8 /*70*/,
                           pub threshold: f32, pub heartbeat: Duration }
pub struct Capturer;          // start(grabber, ring: Arc<FrameRing>, clock, cfg) -> Capturer; stops and joins on drop
impl Capturer { pub fn stats(&self) -> CaptureStats; pub fn last_error(&self) -> Option<String>; }
pub struct ReplayGrabber;     // impl ScreenGrabber over image files, for tests, demos and non-macOS runs
```

- Change score: mean absolute difference of 96x60 grayscale thumbnails
  against the last *kept* frame (0..255). Keep when `score >= threshold` or
  the heartbeat is due. A dropped grab calls `mark_verified(t)`.
- `changed_rect`: bounding box, in frame pixels, of thumbnail cells whose
  luma differs by more than 6. `None` on the first frame.
- `FrameRing` waits without busy-looping (`tokio::sync::Notify` or a watch
  channel); `wait_change_after` must not miss a frame pushed between the
  check and the wait.
- The capture thread survives grab errors (records `last_error`, keeps
  going), never panics, and stops promptly on drop. A permission error is
  reported once, clearly.
- `ReplayGrabber::new(paths, period)`: cycles through PNG/JPEG files,
  advancing every `period`; with one file the screen never changes.

### 4.5 vsa-models

Reference: `providers/base.py`, `anthropic.py`, `openai_compatible.py`,
`openrouter.py`, `fake.py`, `_http.py`, `decide/structured.py`,
`decide/local.py`, `audio/stt.py`, `redact.py`, `config.py`.

```rust
pub struct ModelConfig;  // key env overrides, base URL overrides, request timeout; Default reads nothing eagerly
impl ModelConfig {
    pub fn with_key_env(self, vendor: &str, env: &str) -> Self;
    pub fn with_base_url(self, vendor: &str, url: &str) -> Self;
}
pub fn provider(spec: &str, cfg: &ModelConfig) -> Result<Arc<dyn Provider>, ModelError>;
pub fn decider(spec: &str, cfg: &ModelConfig) -> Result<Arc<dyn Decider>, ModelError>;
pub fn stt(spec: &str, cfg: &ModelConfig) -> Result<Arc<dyn Stt>, ModelError>;
pub struct FakeProvider;  // scripted replies per call, optional per-chunk delay; records requests
pub struct FakeDecider;   // fixed answers by question name; records questions
pub struct LocalDecider;  // offline heuristics for every standard question
pub const DEFAULT_PROVIDER: &str = "anthropic:claude-haiku-5-5";
pub const DEFAULT_DECIDER: &str = "structured:anthropic:claude-haiku-5-5";
```

- Provider specs: `anthropic:<model>` (Messages API, SSE, `x-api-key`,
  `anthropic-version: 2023-06-01`, system as top-level `system`, images as
  base64 `image` blocks before the text), `openai:<model>`,
  `openrouter:<model>`, `ollama:<model>`, `lmstudio:<model>`,
  `openai-compatible:<model>` (all Chat Completions with `stream: true`,
  images as `image_url` data URLs; differing only in base URL, key env and
  whether a key is required), `fake:<name>`.
- Default key envs: `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`,
  `OPENROUTER_API_KEY`; local vendors need none. Keys are read at call time,
  never stored in structs that are `Debug`-printed, never in errors: scrub
  provider error bodies of the key and of `sk-...`-shaped tokens.
- Streaming: yield text deltas as they arrive. One small, well-tested SSE
  line decoder (handles chunks split mid-line and mid-UTF-8, `data:` with and
  without a space, `[DONE]`, comment lines). HTTP errors before the stream
  starts are `ModelError::Http` with a short scrubbed message.
- Decider specs: `structured:<provider spec>` (ask for JSON
  `{"answers":[{name,type,probability|choice|score}]}`; validate strictly:
  right count, names, kinds, ranges, known choice; strip a code fence; any
  violation is `ModelError::Protocol`), `local`, `fake`.
- `LocalDecider`: risk by keyword (send, delete, pay, password... = top
  level; save, download, install... = middle), `addressed_to_agent` 0.85 for
  imperative phrasing else 0.3, `needs_replan` 0.1, other predicates 0.5,
  choice by word overlap.
- STT specs: `openai:<model>`, `groq:<model>`, `openai-compatible:<model>`
  (multipart `audio/transcriptions` with an in-memory WAV),
  `command:<program and args>` (writes a temp WAV, appends its path, reads
  stdout; for a local whisper binary), `fake:<text>`.
- Tests run against a local `tokio` TCP listener that speaks just enough
  HTTP to replay canned SSE; no real network.

### 4.6 vsa-voice

Reference: `audio/vad.py`, `audio/voice.py`, `audio/sources.py`.

```rust
pub struct EnergyVad;   // new(rate); feed(&[i16]) -> Vec<VadEvent>; flush() -> Vec<VadEvent>
pub enum VadEvent { Start { t: f64 }, Speech { pcm: Arc<[i16]>-like, t: f64 }, End { pcm, t: f64 } }
pub struct VoiceConfig { pub partial_every: Duration /*1 s*/, pub act_threshold: f64 /*0.7*/, pub min_words: usize /*4*/ }
pub use vsa_types::VoiceEvent; // Partial{..}, Intent{ text, probability }, Final{ text }, Ignored{ text, reason }
pub struct VoicePipeline;  // new(stt, decider: Option<Arc<dyn Decider>>, cfg)
impl VoicePipeline { pub async fn run(self, audio: AudioStream, events: tokio::sync::mpsc::Sender<VoiceEvent>); }
pub struct WavFileSource;  // impl AudioSource: PCM16 mono/stereo WAV -> 20 ms chunks (stereo is mixed down)
```

- VAD: noise floor adapts (0.95/0.05) while silent; voiced when RMS dBFS >
  max(-45, floor + 12); opens after 90 ms voiced (keeping ~10 chunks of
  pre-roll); closes after 500 ms silence or 20 s; counts samples, not chunks.
- Pipeline: while speech continues, transcribe the utterance so far every
  `partial_every` (one partial in flight at a time). A partial with at least
  `min_words` words is asked `addressed_to_agent` + `intent_complete` in one
  call; when the smaller probability >= `act_threshold`, emit `Intent` once.
  At utterance end, cancel an unpublished partial, transcribe the whole
  thing, and emit `Final` (after `Intent` if none fired) when addressed
  p >= 0.5; otherwise `Ignored`. A decider failure is "not addressed" (fail
  closed). No decider means everything is addressed.
- Avoid copying the whole utterance on every `Speech` event.

### 4.7 vsa-brain

Reference: `brain/loop.py`, `brain/prompt.py`, `clock.py`, `tasks/__init__.py`,
`telemetry.py`. Depends on `vsa-types` and `vsa-grammar` only; everything else
arrives as trait objects.

```rust
pub struct BrainConfig { /* max_turns 6, max_seconds 120, max_tokens 600, app_response_timeout 1.5 s,
    mode: Mode (Drive), live: bool (false), verify_done true, done_threshold 0.5, early_done_threshold Some(0.8),
    replan_check (default: only when the run acts), replan_min_area 0.02, coordinate_space: Option<CoordinateSpace> */ }
// BrainConfig::acts() == live && mode != Guide
pub struct BrainDeps {
    pub provider: Arc<dyn Provider>, pub decider: Option<Arc<dyn Decider>>,
    pub feed: Arc<dyn FrameFeed>, pub sink: Box<dyn CommandSink>, pub gate: Arc<dyn SafetyGate>,
    pub clock: SessionClock, pub stop: StopFlag, pub interrupt: InterruptFlag,
    pub presenter: Arc<dyn Presenter>, pub log: Arc<dyn EventLog>,
    pub elements: Option<Arc<dyn ElementSource>>, pub activity: Option<Arc<dyn Activity>>,
    pub cursor: Option<Arc<dyn Fn() -> Option<GlobalPoint> + Send + Sync>>,
    pub frontmost_app: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>,
}
pub struct Brain;
impl Brain {
    pub fn new(deps: BrainDeps, cfg: BrainConfig) -> Self;
    pub fn inbox(&self) -> Inbox;                         // Clone; push final transcripts while run() is in progress
    pub async fn run(&mut self, task: &str) -> RunResult; // releases held input however it ends
    pub async fn run_lines(&mut self, lines: &[String]) -> RunResult; // instant commands: gate + sink, no model
}
pub enum RunStatus { Done, Asked, Unverified, MaxTurns, Timeout, Stopped, Error }
pub struct RunResult { pub status, pub summary: String, pub turns: u32, pub commands: u32,
                       pub timings: Vec<ActionTiming>, pub error: Option<String>, pub verified_p: Option<f64> }
pub mod prompt { pub fn system_prompt(space, elements: bool, guide: bool) -> String; pub fn build_context(&ContextInput) -> String; }
pub struct JsonlLog;  // impl EventLog, one JSON object per line
pub fn timing_table(timings: &[ActionTiming]) -> String;
```

Behaviour (follow `loop.py`; these are the parts that are easy to get wrong):

- Per turn: newest frame; element table for it (bounded wait 300 ms);
  context; `Provider::stream`; each parsed line -> `(cmd, timing, spawned
  assess task)` onto a queue; one dispatcher awaits `finalize` then
  `execute`, in order. `done` ends the turn: later lines are ignored.
  Rejected lines become feedback. A reply with no valid command is feedback
  ("reply with commands only").
- Stop (`StopFlag`) and interrupt are checked on every chunk and before every
  dispatch. On interrupt: stop the turn, drop the stream, release held
  input, wait until the user is idle 1.5 s, add feedback, re-plan.
- After a turn that acted: wait (<= `app_response_timeout`) for a changed
  frame after the last mutating dispatch, then next turn.
- `done "summary"`: settle, then ask `step_done` with the task, the summary
  and (when present) element names/values marked as untrusted. p < 0.5 and
  turns left: feedback, continue. No verdict when the run acts: `Unverified`.
  A run that is not live cannot verify: p < threshold is `Unverified` with a
  clear reason.
- Early done: after a turn that mutated, start the next planner turn and a
  `step_done` question in parallel; hold that turn's dispatch until the
  answer; p >= 0.8 cancels the turn and ends `Done`.
- A turn of only `say` (plus note/task) lines ends the run as `Asked`.
- Guide mode: lines outside `Command::allowed_in_guide` are refused before
  the gate with feedback; show commands go to the `Presenter` (convert frame
  pixels to global points with `Mapping`); a turn that showed something and
  did not `inspect` ends the run. Background mode: system-wide shortcuts
  (`cmd+space`, `cmd+option+space`, `control+space`, `cmd+tab`,
  `cmd+shift+tab`) are refused with feedback to use `open`, and the rest of
  that turn is skipped.
- `point X Y` on an element of this turn's table snaps to `point #N`
  (smallest element under the point).
- Replan watch (when the run acts): while a turn streams, a changed frame that is
  not within 1 s of our own dispatch and covers >= 2 % of the frame asks
  `needs_replan`; p >= 0.6 interrupts with feedback.
- `inspect`: crop the newest frame, upscale up to 4x toward 640 px, attach
  as a second image next turn.
- Presenter: `state()` on transitions; `target()` with the global point
  before each pointer command runs; `say()` for say lines.
- Prompt text: follow `prompt.py` (macOS only), including the untrusted-text
  rule and the mode notes. Context lines: task, last 5 utterances, tasks,
  last 5 notes, screenshot size/display/time, cursor, element lines
  (`#2 button "Search" @734,144`, max 150), held modifiers, last 12
  confirmed commands with results, last 6 feedback items, mode note, turn N
  of M.
- Timing per command: frame_t, request_t, first_token_t, line_start_t,
  line_done_t, dispatched_t, app_response_t; derived ms: observation, ttft,
  line, dispatch, app_response, total. Logged through `EventLog`.
- Tests: drive the whole loop with in-crate fakes (scripted provider with
  chunked output, fake feed, recording sink, scripted gate/decider) and
  `tokio::time::pause` where timing matters. Cover: streaming dispatch order,
  rejected-line feedback, done verified / not verified / unverified, early
  done, asked, interrupt and resume, stop mid-stream releases held keys,
  guide refusal, background global-shortcut refusal, max turns, provider
  error.

### 4.8 vsa-macos

Reference: `act/quartz.py`, `act/interrupt.py`, `capture/backends.py`,
`capture/displays.py`, `act/keys.py` (key codes), `audio/sources.py`; Swift
`EventPoster.swift`, `InputTap.swift`, `KeyboardLayout.swift`, `Capture.swift`,
`Displays.swift`, `Audio.swift`.

```rust
pub const AGENT_TAG: i64 = 0x05C7_D1FE;            // kCGEventSourceUserData on everything we post
pub fn displays() -> Vec<DisplayGeometry>;          // main first
pub fn display_under_cursor() -> Option<DisplayGeometry>;
pub fn cursor_position() -> Option<GlobalPoint>;
pub struct ScreenshotGrabber;   // impl ScreenGrabber; new(display, exclude: GrabOptions) -> Result<_, CaptureError>
pub struct CliGrabber;          // impl ScreenGrabber via /usr/sbin/screencapture (fallback, slower)
pub struct CgEventBackend;      // impl InputBackend; new() -> Result<_, InputError>
pub struct InputTap;            // start(on_input: Box<dyn Fn(ObservedInput) + Send>) -> Result<InputTap, InputError>; stops on drop
pub struct MicSource;           // impl AudioSource (mono PCM16, 16 kHz or the device rate)
pub struct MacOpener;           // impl AppOpener via /usr/bin/open (-g when !activate); resolves names against installed apps and home folders
pub struct SpeechPresenter;     // impl Presenter: say() -> /usr/bin/say (interruptible), others no-op
pub fn frontmost_app() -> Option<AppInfo>;          // { pid: i32, name: String }
pub fn find_app(name_or_bundle: &str) -> Option<AppInfo>;
pub struct Permissions { pub screen_recording: bool, pub accessibility: bool, pub input_monitoring: Option<bool>, pub microphone: Option<bool> }
pub fn permissions() -> Permissions;
```

- Input: `CGEvent`s with the tag set; `PostTarget::Hid` posts to the HID
  tap, `PostTarget::Process(pid)` posts to that pid. Character keys resolve
  through the active keyboard layout (never assume ANSI positions); a key
  goes up with the code it went down with; `Unicode` uses
  `CGEventKeyboardSetUnicodeString` (down and up); mouse down/up carry
  `click_state`; scroll in line units. Named-key codes come from a table
  that covers every `vsa_types::key::NAMED_KEYS` entry and every modifier
  (unit test this on all platforms).
- Input tap: listen-only session tap on its own thread with a run loop;
  re-enables itself when the system disables it; classifies events into
  `ObservedInput` (`tagged` from the user-data field, `is_escape` for key
  code 53). A failure to create the tap is an `InputError::Permission` with
  the System Settings pane named.
- Screen: prefer ScreenCaptureKit's one-shot screenshot API
  (`SCScreenshotManager`), scaled to `max_edge` by the capture
  configuration, converted to RGBA. Keep `CliGrabber` as a selectable
  fallback. Never capture our own overlay window.
- All of this is unverifiable at runtime here. Keep each unsafe/FFI function
  small and obvious, null-check everything, and list in your report exactly
  what a person should test first on a Mac.

### 4.9 vsa-macos-ax

Reference: `act/ax.py`, `elements.py`; Swift `AX.swift`, `Executor.swift`
(`background`, `axClick`, `axType`, `axPress`, `executeElement`),
`ElementTable.swift`, `Elements.swift`, `Safety.swift` (secure fields).

```rust
pub struct AxElementSource;      // impl ElementSource; new(pid: i32) -> Self
pub struct BackgroundExecutor;   // impl CommandSink
impl BackgroundExecutor {
    // `fallback` runs whatever accessibility cannot: an event executor that
    // posts to PostTarget::Process(pid). The background executor is a decorator.
    pub fn new(pid: i32, fallback: Box<dyn CommandSink>, source: Arc<AxElementSource>,
               opener: Arc<dyn AppOpener>, clock: SessionClock, stop: StopFlag, live: bool) -> Self;
    // live == false: AX routes are decided from reads only and reported as
    // Via::DryRun; open only resolves the name (check_only); the fallback
    // must not be live either.
}
pub fn is_trusted(prompt: bool) -> bool;   // AXIsProcessTrustedWithOptions
```

- Table: walk the app's AX tree (bounded: depth, node count, time), keep
  elements with an actionable role (see `ACTIONABLE` in `elements.py`) whose
  centre is inside the frame, convert global rects to frame pixels with
  `Mapping`, order actionable+enabled first, cap at 150, set `truncated`.
  Never read or list `AXSecureTextField` or anything under it. Text is
  cleaned to one printable line, capped at 200 chars.
- The source remembers the live AX handles for the newest table so the
  executor can act on `#N`. Before acting, re-read role, name and frame; a
  difference is `ExecError::StaleTarget(detail)`.
- Background execution order for pixel commands: AX first (left single click
  on a pressable element -> `AXPress`, on a text element -> focus; `type` ->
  set selected text on the focused field and confirm the value changed;
  single non-modified key presses that have an AX equivalent), else hand
  the command to the fallback sink unchanged. The real pointer never
  moves. Element commands: `press #N` -> `AXPress` (or focus for text
  fields), `type #N` -> focus then insert, `focus #N` -> focus.
- `open` goes to the opener with `activate: false`.
- Non-macOS stub: `table_for` returns `None`; `execute` returns
  `ExecError::Unsupported`.
- Put the pure parts (text cleaning, ordering, capping, rect conversion,
  staleness comparison) in platform-free modules with unit tests.

### 4.10 vsa-overlay

Reference: Swift `UI/Overlay.swift`, `UI/BuddyModel.swift`, `UI/Flight.swift`
(for behaviour only; this is a much smaller overlay).

```rust
pub struct OverlayHandle;   // Clone; impl Presenter; safe to call from any thread
pub struct OverlayApp;
pub fn overlay() -> Result<(OverlayHandle, OverlayApp), OverlayError>;
impl OverlayApp { pub fn run(self) -> !-like; /* must be called on the main thread; runs the AppKit loop until the handle asks it to quit */ }
impl OverlayHandle { pub fn quit(&self); }
```

- One borderless, transparent, click-through window per screen at a level
  above normal windows, excluded from screen capture
  (`sharingType = none`), joining all spaces, never activating the app
  (accessory activation policy).
- Draws: a small marker with a short label at the target point, a state
  line (text near the marker or a corner), and ink (circle, arrow,
  highlight) until `clear`. Simple vector drawing; no animation is required
  beyond moving the marker.
- The handle only pushes messages onto a queue and wakes the main thread;
  it never touches AppKit itself.
- Keep the drawing model (what is on screen, given the messages so far) in a
  platform-free module with unit tests; the AppKit part only renders it.
- Non-macOS stub: `overlay()` returns `Err(Unsupported)`.

### 4.11 vsa-cli

Wiring, the terminal and the process-level parts of the kill switch. Agent
behaviour (voice routing, instant commands, verification) lives in the
libraries; the CLI only connects them. Requires macOS 14 or later to act;
dry runs with `--frames` work on any OS.

Subcommands:

- `vsa run [--text "..." | --voice | --voice-file x.wav] [--mode drive|background|guide]
  [--live] [--provider SPEC] [--decider SPEC] [--stt SPEC] [--key-env VENDOR=ENV]...
  [--base-url VENDOR=URL]... [--coords pixels|norm1000] [--target-app NAME]
  [--frames a.png b.png ...] [--capture sck|cli] [--overlay] [--speak] [--no-confirm]
  [--allow-terminal-focus] [--log-dir runs/]`
- `vsa doctor [--request] [model flags]`: permissions (`permissions()`),
  displays, which key variables are set (`key_envs`, names only), the
  selected models (`required_key_env`), what to fix in plain words, and that
  run logs hold what the agent read and typed. `--request` calls the
  `request_*` functions so the terminal is listed in System Settings.
- `vsa parse`: stdin lines -> canonical line and the planned events,
  pauses shown as `(pause N ms)`.
- `vsa capture [--seconds N] [--frames ...]`: capture statistics.
- `vsa replay <log-dir>`: `RunSummary::from_events` of the newest log.

Rules (each is a plain, unit-tested function):

- `--live` is the single switch that lets anything reach the OS. Without it
  every mode is a dry run of that mode (Background previews accessibility
  routes as `Via::DryRun`). `--mode dry-run` is a hidden, deprecated alias
  for drive without `--live` and prints a notice. Refused: `--live` with
  guide, `--live` with `--frames`, `--live` without a terminal on stdin,
  `--overlay` with `--capture cli`, `--target-app` outside background,
  background on a system without macOS accessibility.
- `wiring::plan_session(mode, live, ..)` is the one function that builds
  `BrainConfig`, `GateConfig` (`can_ask`), the sink kind and its `live`
  flag, the takeover (`Takeover::for_mode`) and what the terminal shows.
- Models: the decider defaults to `default_decider_for(provider)`; a missing
  key falls back to `local` with a notice. A live run with `local` prints
  that risk checks are keyword-only; its gate's primary is a decider that
  never answers, so commands judged on screen (clicks, drags, Return, Enter,
  Space, element presses, holding the mouse) always ask.
- Threads: the async work always runs on a worker thread with its own
  runtime; the main thread runs `OverlayApp::run` (`--overlay`) or
  `vsa_macos::run_main_queue`. The worker drops the live input backend
  before it reports done.
- Live start: a warning, a typed `yes` (through the one shared stdin reader,
  after discarding pending terminal input), then in drive mode a 3 s delay
  and a refusal when the frontmost app is the terminal that runs vsa
  (`TERM_PROGRAM` mapped to app names; unknown terminals get a warning;
  `--allow-terminal-focus` overrides).
- Confirmation: `TtyConfirmer` holds `arbiter.open_prompt()`, discards
  pending input, prints `confirmation_prompt`, reads the shared reader with
  a 60 s timeout, and answers no on timeout, stop, end of input or when the
  agent typed while it asked. In live drive, an approved command waits (up
  to 10 s) until the terminal is no longer the frontmost app.
- Kill switch: live runs refuse to start without the input tap
  (`start_with_lost` triggers the stop flag when the tap dies); a watcher
  reports Secure Input and stops on a dead tap. Ctrl-C, SIGTERM and SIGHUP
  trigger the stop flag and allow 2 s for the run to release; after that,
  or on a second signal, a shared input handle posts the releases and the
  process exits with 3. A panic hook triggers the stop flag and releases.
- Terminal output: every model, app, transcript and command text is shown
  with control and format characters escaped; `Sleep` events are not shown
  as would-post/posted lines.
- Capture idles (`set_active(false)`) except while a run is in progress;
  the ring is the brain's feed, so capture errors reach it. `--speak` with
  voice input mutes the pipeline while speaking plus 300 ms.
- Exit codes: 0 done, 2 asked or unverified, 3 stopped (always, whatever
  else happened), 1 error, max turns or timeout.
- macOS binary: `build.rs` embeds `Info.plist` (bundle identifier,
  `NSMicrophoneUsageDescription`) with `-sectcreate __TEXT __info_plist`.
