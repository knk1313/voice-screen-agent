# voice-screen-agent: design

A voice and screen agent for macOS. You say or type what you want; a planner
model looks at the screen and writes one command per line; each line passes a
safety gate and runs the moment it is complete; fresh frames flow back.

It is an independent Rust implementation of the behaviour of Freefall (MIT,
see `NOTICE`): the command grammar, the planner prompt, the decision
questions, the safety rules and the default thresholds follow it. The
"Reference:" lines below name the parts of Freefall (Python brain in
`src/freefall`, Swift client in `app/Sources`) each crate follows; the code
is new Rust, not a transliteration.

## 1. The loop

```
ScreenGrabber -> ChangeGate -> FrameRing ----newest frame----+
                                                             v
user text / voice -> (instant command?) -> Brain turn: context + system prompt
                                                             v
                                   Provider.stream() -> LineParser (per line)
                                                             v
      SafetyGate.assess (concurrent) -> finalize (in order, held + receiver)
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
   The concurrent assessment is only for the commands before the first one
   that acts (`Command::is_mutating`). Once the reply has acted, a command
   whose risk depends on the screen (`Command::judged_on_screen`: pointer
   presses, element presses, every key press that is not a safe one) is
   assessed by the dispatcher, in order, on the newest frame after the
   screen settled (a changed frame after the last action, or two captures
   that confirmed it unchanged, at most `app_response_timeout`); no frame
   that shows the screen after the action, or a frame of another size or
   display, ends the reply. Invariant: such a command runs only on a screen
   that was judged for it. After the verdict and before the run, one check
   compares the frame it was judged on with the newest frame (after a
   prompt: the first frame that shows the screen after the answer): around
   its target points, or the whole frame for a key press
   (`replan_min_area`). Changed without a prompt: judged again on the new
   frame, at most twice, then dropped with the rest of the reply. Changed
   after a prompt, or no frame: dropped with the rest of the reply, and
   asked again when written again. Dry runs skip the check (their screen
   never changes). Trade-off: a reply of several clicks runs slower (one
   decider call per click, more when the screen keeps changing), and an
   animated screen can cost a turn.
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
   is given. A decider says whether it looks at the screen
   (`Decider::sees_screen`); the offline `local` one does not, so it never
   clears an on-screen command or verifies a live `done`.

## 2. Crates and layering

```
vsa-cli  (bin `vsa`: flags, terminal I/O, the start-up "yes", signals)
vsa-app  (bin `vsa-menubar`: the menu bar app; see PHASE2.md)
  |
vsa-runtime  (one session: models, capture, tap, arbiter, gate, sink, brain per task)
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
  dependency (`vsa-grammar`). Only `vsa-runtime` and the front ends on top
  of it (`vsa-cli`, `vsa-app`) depend on everything. No other
  sideways dependencies: if two crates need to share something, it belongs in
  `vsa-types`.
- Contracts in `vsa-types` that several crates rely on:
  - `ScreenGrabber::grab_into(&mut self, max_edge, out: &mut RawImage) -> Result<(), CaptureError>`
    (the caller owns one reusable buffer); `geometry::fit_size` is the one
    size rule.
  - `SafetyGate::finalize(&self, cmd, assessment, now: &Situation<'_>)` with
    `Situation { held: &HeldState, receiver: Option<&AppRef> }` (what the
    agent holds and the app the input would reach right now;
    `AppRef { pid, name, bundle_id }`). A result of `Confirm` means "could
    not ask" and is never executed live. `Assessment.unjudged` marks a
    `Confirm` nobody could judge (`Assessment::unjudged(reason)`), and
    `Assessment.asked` one the gate asked the user about (the confirmer was
    called), whichever rule raised it.
  - `Command::judged_on_screen()` and `Command::is_safe_press()`, over the
    one list of safe keys and combos (`key::{SAFE_KEYS, SAFE_COMBOS}`): the
    gate and the brain share the predicate.
  - `Decider::sees_screen()` (default true; the offline heuristic says false).
  - `HeldState::apply(&OsEvent)`: the one rule for tracking held input.
  - `InputBackend::settle(&mut self)` (default no-op): called after each
    command, and after the releases of an error or a stop, so a backend can
    restore state it changed (the CGEvent backend puts the keyboard input
    source back after typed text).
  - `text::{is_hidden_format, is_hidden_or_control, escape_hidden}`: the one
    sanitiser for untrusted text shown to people (`\u{..}` escapes).
  - `ExecOutcome.error: Option<ExecError>` (typed; its `Display` is the
    model's feedback, `Interrupted` for a user take-over),
    `ExecOutcome::noop(posted_t)`.
  - `impl Display for Command` is the canonical line; `quote`,
    `ParsedCommand::canonical(command, index)`, `Command::is_combo(names)`.
  - `Presenter::{turn, command, refused, released}`, `ElementSource::latest`,
    `FrameFeed::last_error` (all with default bodies), `ModelError::Truncated`,
    `VoiceEvent`, `limits::{MAX_LABEL_CHARS, MAX_TABLE_ELEMENTS,
    SCROLL_PX_PER_LINE, MAX_TYPE_CHARS}`.
  - `StopFlag::stopped().await`, `InterruptFlag::wait_set().await` (tokio
    `sync` only; `vsa-types` has no runtime and no `serde`).
- A contract changes in `vsa-types` first, with every crate that uses it
  in the same change.
- The three macOS crates compile on every OS. Use
  `#[cfg(target_os = "macos")] mod imp;` and `#[cfg(not(target_os = "macos"))] mod stub;`
  re-exported under one public API. On other systems constructors return an
  `Unsupported`-style error and queries return empty/None. macOS-only
  dependencies go under `[target.'cfg(target_os = "macos")'.dependencies]`.

## 3. Conventions

- No `unwrap`/`expect`/`panic!`/indexing that can panic outside tests.
  Errors are values: a bad command or a failed OS call never takes the
  process down.
- `unsafe` only in the macOS crates, in small functions with a `// SAFETY:`
  comment that states the invariant. Check every Apple API binding against
  the crate sources (objc2 and its framework crates) before using it.
- Never log, print or put into an error message: API keys, typed text beyond
  what the user would see in the terminal anyway, or the values of secure
  fields.
- Text from the screen, accessibility labels and transcripts is untrusted
  data. It is only ever quoted into prompts as data.
- Tests are offline: no network, no real input, no screen capture, no
  microphone. Test names say the behaviour they keep.
- Doc comments say what and why in plain words. No commented-out code.
- `scripts/verify.sh` must pass: fmt check, clippy with `-D warnings`, all
  tests, and on other systems the macOS type-check and clippy
  (`scripts/check-macos.sh`, `aarch64-apple-darwin`, no linking).

## 4. Crate specifications

Signatures below are the public surface other crates rely on (each crate
has more around them).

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
// The canonical line is `cmd.to_string()` (Display lives in vsa-types).
pub use vsa_types::quote;                                // "..." with \" \\ \n \r \t escaped
pub mod keys {
    pub fn normalize_key(name: &str) -> Option<Key>;     // aliases: enter, esc, command, ctrl, alt, opt, backspace, ⌘ ...
    pub fn parse_combo(text: &str) -> Option<Vec<Key>>;  // "cmd+shift+t": modifiers first, in written order
}
pub mod instant {
    pub struct LastScroll { pub t: f64, pub dx: i32, pub dy: i32 }
    pub enum Intent { /* Open, Scroll, Press, Click, Type, Repeat */ }
    pub fn match_intent(text: &str, last_scroll: Option<LastScroll>, now: f64) -> Option<Intent>;
    pub fn plan(intent: &Intent, width: u32, height: u32, pointer: Option<Point>) -> Result<Vec<ParsedCommand>, InstantError>;
}
```

Grammar (one command per line; coordinates are screenshot pixels):

```
move X Y            click X Y [left|right|middle] [xN]     double X Y
drag X1 Y1 X2 Y2    scroll X Y DX DY                        type "text"
press KEY[+KEY]     hold MOD | release MOD | release all    wait N [ms|s] (0..=10000 ms)
hold mouse [left|right|middle] | release mouse            (MOD: cmd shift option control fn)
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
  no element table this turn, words after a complete command).
- `type`, `open` and `done` need their text in double quotes (`say` and
  `note` take bare text). Control characters other than `\n`, `\r`, `\t`
  (and U+2028/2029) are rejected in `type`, `say`, `note`, `done` and
  `task add`; format characters pass (sinks escape what they show).
- Limits: type text <= 2000 chars, labels <= 40 chars, open names <= 60
  printable chars, click count 1..=3, element ids 1..=9999.
- `Norm1000`: numbers are validated on a 0..=1000 grid, then converted to
  frame pixels (`int(v/1000*size)`, clamped to `size-1`; lengths at least 1;
  circle radius scaled by the mean of width and height; scroll DX DY are
  amounts and are not scaled). `line` is the pixel form, `source` what the
  model wrote.
- `ParsedCommand.line` is always `command.to_string()`.
  `source` is `Some(cleaned original)` only when it differs.
- `parse.rs` dispatches; one module per family (`pointer`, `keys`,
  `strings`, `guide`).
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
    pub fn with_interrupt(self, interrupt: InterruptFlag) -> Self; // a take-over ends the command: ExecError::Interrupted
}
```

- Event plans match the reference: click = move, then down/up per click with
  `click_state` 1..n; drag = move, down, 50 ms, 8 interpolated drags 12 ms
  apart, up; scroll = move + scroll in line units (40 screenshot px per
  line, sign flipped, at least one line when non-zero); type = `Unicode`
  events of at most 20 UTF-16 units, never splitting a surrogate pair; press
  = modifiers down in order, each main key down/up, modifiers up in reverse,
  with accumulated flags; hold/release update `held`; `move` while a button
  is held is a drag. A move followed by a press gets a 15 ms `Sleep`
  (`HOVER_MS`) in the plan so the target sees hover.
- Pointer commands without a mapping are a `PlanError`. Element and guide
  commands are not this executor's: it reports
  `ExecError::WrongSink("element")` / `WrongSink("guide")`.
- Non-input commands (say, note, task, done, inspect) return `Via::Noop`.
- `live == false`: nothing is posted, `via: DryRun`, every planned event is
  returned (`Sleep`s included) but nothing waits. `open` in dry-run calls
  the opener with `check_only`.
- `live == true`: posts in order to `target`; sleeps on `Sleep`; checks
  `StopFlag` (and the interrupt flag, when given) before every event and
  stops with `ExecError::Stopped` / `Interrupted`; on any error, stop or
  interrupt, releases everything held. Tracks held keys/button from what
  was actually posted (`HeldState::apply`). After each command's events
  (and after the releases on an error or stop path) it calls the backend's
  `settle()`; dry runs never do. `open` uses the opener (`activate: true`).
  `RecordingBackend::settles()` counts the calls for tests.
- The executor blocks briefly (sleeps, posting): do the posting inside
  `tokio::task::spawn_blocking` or keep sleeps async; never block the runtime
  for the length of a drag.

### 4.3 vsa-safety

Reference: `safety/gate.py`, `safety/killswitch.py`, `act/interrupt.py`
(arbiter logic only), Swift `InputTap.swift` for the pointer-tolerance idea.

```rust
pub struct GateConfig { pub threshold: f64 /*0.6*/, pub timeout: Duration /*2.5 s*/, pub levels: u8 /*5*/,
                        pub confirmations: bool /*true*/, pub can_ask: bool /* live && mode != Guide */,
                        pub own_terminal: Vec<i32> /* pids of the terminal running vsa */,
                        pub receiver_expected: bool /* the run reads the receiver before each command */ }
pub struct RuleGate;  // impl SafetyGate
impl RuleGate {
    pub fn new(cfg: GateConfig, decider: Option<Arc<dyn Decider>>, fallback: Option<Arc<dyn Decider>>,
               confirmer: Option<Arc<dyn Confirmer>>) -> Self;
}
pub fn is_terminal_app(app: &AppRef) -> bool;           // by bundle identifier, never by name
pub enum Takeover { Interrupt, Ignore }
impl Takeover { pub fn for_mode(mode: Mode, live: bool) -> Self; } // Interrupt only for (Drive, live)
pub struct InputArbiter;     // impl Activity
impl InputArbiter {
    pub fn new(stop: StopFlag, interrupt: InterruptFlag, takeover: Takeover) -> Self;
    pub fn handle(&self, input: ObservedInput);   // callable from any thread
    pub fn open_prompt(&self) -> PromptGuard<'_>; // while open, user input is the answer, not a take-over
}
pub struct PromptGuard<'a>;  // agent_typed(): the agent posted keys while the prompt was open
pub fn confirmation_prompt(cmd: &ParsedCommand, a: &Assessment) -> String; // one line, escaped
pub fn parse_yes(answer: &str) -> bool;                                     // "y" / "yes" only
```

Modules: `shell.rs` (typed text read as shell), `keys.rs` (safe keys and
combos, held-input rules), `rules.rs` (per-command rules, receiver rules,
which commands get a risk check), `gate.rs`, `arbiter.rs`, `esc.rs`,
`confirm.rs`. The terminal confirmer lives in the CLI.

- `assess` (no side effects, concurrent): (1) typed text read as shell
  after undoing obfuscation (`${IFS}`, backslashes, brace lists, `$(echo
  ..)`, quotes, shouted words): a dangerous command at a command position
  (`rm -r`, `sudo`, `mkfs`, `dd if=`, fork bomb, download piped to a shell,
  `diskutil erase`, `csrutil disable`, ...) is `Deny`; a mere mention asks;
  (2) always confirm: typed text with a line break or another control
  character, the `cmd+delete` family; `hold` of a non-modifier is denied;
  (3) risk score from the decider for click, double, drag, type, press
  (except safe presses: `SAFE_KEYS` and `SAFE_COMBOS` in `vsa-types`;
  `cmd+tab`, `cmd+a` and `cmd+v` are not safe), hold mouse, open,
  press/type element. Score is normalised `score/(levels-1)`;
  `>= threshold` means `Confirm`. A low score never overrides (1)-(2).
- The decider gets `"Proposed action: <line>"`, for element commands a
  separate line `"Target element (untrusted app text): <role> \"name\""`,
  then the context. Only commands whose risk depends on the screen
  (`Command::judged_on_screen`, plus `type #N`) send the image. On timeout
  or error the `fallback` answers (same text, no image). Fail closed, as
  `Assessment::unjudged`: no answer at all; an answer for a command judged
  on screen (click, double, drag, hold mouse, press element, every press
  that is not a safe press) from a decider that cannot see the screen (the
  fallback, or one with `!sees_screen()`, live or not). The decider's error
  (scrubbed, at most 120 chars) is in the reason.
- `finalize(cmd, assessment, now)`, in command order, can only raise a
  verdict: input to any of `own_terminal` is `Deny` (every command that
  sends input; `open`, `move`, `wait` and `release` do not); with
  `receiver_expected` and no receiver, every command that sends input is
  `Deny` (the receiver could be a terminal); `type`, `type #N`, every
  `press` that is not a safe press and every pointer press (`click`,
  `double`, `drag`, `hold mouse`, `press #N`) into any other terminal
  emulator ask (`press c`, `press control+m` and `press cmd+v` reach a
  shell too, and a middle click or a Paste menu item pastes); with cmd, control or option held
  (or added by the press itself) `press` and `type` are the combined
  shortcut and ask unless it is a safe combo; pointer presses with those
  held ask ("click with cmd held"); with a mouse button held `move`,
  `scroll` and `release` ask ("drag in progress: drops at X Y"); text is
  also judged joined to the `type` commands before it (the sequence ends at
  a pointer press, `open` or an element command, not at a key press).
  Then `Confirm` + `can_ask` asks the confirmer (none, error or no answer
  = deny; `asked` is set when it was called); `Confirm` + `!can_ask` is returned unchanged (the brain reports
  "would ask" when not live and denies it when live).
  `confirmations == false` turns a judged `Confirm` into `Allow` and an
  unjudged one into `Deny`; deny rules hold.
- `InputArbiter::handle`: tagged events are ignored entirely. A second Esc
  key-down within 1 s triggers `StopFlag` ("Esc pressed twice"). Any other
  untagged event records user activity and, with `Takeover::Interrupt`, sets
  the interrupt flag, unless a prompt is open. Small pointer drift must not
  count: mouse moves only count after 3 move events within 300 ms (keys,
  clicks and scrolls count at once).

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
impl FrameRing {
    pub fn push(&self, frame: Frame) -> SharedFrame;   // assigns seq
    pub fn mark_verified(&self, t: f64);
    pub fn set_error(&self, error: Option<String>);    // FrameFeed::last_error: failing right now
}
pub struct CaptureConfig { pub fps: f64 /*4*/, pub idle_fps: f64 /*1*/, pub max_edge: u32 /*1280*/,
                           pub jpeg_quality: u8 /*70*/, pub threshold: f32, pub heartbeat: Duration,
                           pub join_wait: Duration /*2 s*/, pub permission_backoff: Duration /*1 s*/ }
pub struct Capturer;          // start(grabber, ring: Arc<FrameRing>, clock, cfg) -> Capturer; stops on drop
impl Capturer {
    pub fn stats(&self) -> CaptureStats;
    pub fn set_active(&self, active: bool);            // fps vs idle_fps; becoming active wakes at once
    pub fn last_failure(&self) -> Option<String>;      // sticky, for the session summary
}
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
- The capture thread survives grab errors (records `last_failure` and the
  ring's error, keeps going), never panics, and stops promptly on drop: it
  waits at most `join_wait` for a stuck grab. A permission error is
  reported once, clearly, and retried after `permission_backoff`.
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
pub struct LocalDecider;  // offline heuristics for every standard question; sees_screen() == false
pub const DEFAULT_PROVIDER: &str = "anthropic:claude-haiku-5-5";
pub fn default_decider_for(provider_spec: &str) -> String;   // structured:<spec>, local for fake:
pub fn required_key_env(spec: &str, cfg: &ModelConfig) -> Option<String>;
pub fn key_envs(cfg: &ModelConfig) -> Vec<(String, String)>;
pub fn is_fake_spec(spec: &str) -> bool;                      // a test double: refused live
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
  starts are `ModelError::Http` with a short scrubbed message. A reply
  that stopped for any reason but a normal end (`end_turn`,
  `stop_sequence`, `stop`, or none) ends with `ModelError::Truncated`.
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
pub struct MuteGate;       // Clone; mute()/unmute()/is_muted(): the pipeline drops audio while muted
impl MuteGate { pub async fn unmute_after(&self, is_speaking: impl Fn() -> bool, tail: Duration); }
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
- `MuteGate`: a mute drops the utterance being heard. `unmute_after`
  (spawned for the voice session) sleeps until the next `mute`, then checks
  speech every 50 ms and unmutes once it has been quiet for `tail`.

### 4.7 vsa-brain

Reference: `brain/loop.py`, `brain/prompt.py`, `clock.py`, `tasks/__init__.py`,
`telemetry.py`. Depends on `vsa-types` and `vsa-grammar` only; everything else
arrives as trait objects.

```rust
pub struct BrainConfig { /* max_turns 30, max_seconds 300, autonomy Ask, auto_pause 3 s, max_tokens 600, app_response_timeout 1.5 s,
    mode: Mode (Drive), live: bool (false), verify_done true, done_threshold 0.5, early_done_threshold Some(0.8),
    replan_check (default: only when the run acts), replan_min_area 0.02, coordinate_space: Option<CoordinateSpace>,
    element_wait 300 ms, idle_before_resume 1.5 s, decision_timeout 8 s, first_frame_timeout 5 s,
    max_commands_per_turn 12, stale_frame_limit 5 s, replan_threshold 0.6, own_dispatch_window 1 s */ }
// BrainConfig::acts() == live && mode != Guide
pub struct BrainDeps {
    pub provider: Arc<dyn Provider>, pub decider: Option<Arc<dyn Decider>>,
    pub feed: Arc<dyn FrameFeed>, pub sink: Box<dyn CommandSink>, pub gate: Arc<dyn SafetyGate>,
    pub clock: SessionClock, pub stop: StopFlag, pub interrupt: InterruptFlag,
    pub presenter: Arc<dyn Presenter>, pub log: Arc<dyn EventLog>,
    pub elements: Option<Arc<dyn ElementSource>>, pub activity: Option<Arc<dyn Activity>>,
    pub cursor: Option<CursorFn>,               // Fn() -> Option<GlobalPoint>
    pub frontmost_app: Option<FrontmostAppFn>,  // Fn() -> Option<String> (display name, for `open` checks)
    pub receiver: Option<ReceiverFn>,           // Fn() -> Option<AppRef>: who gets input now (read before finalize)
    pub can_act: Option<CanActFn>,              // Fn() -> Result<(), String>: checked before input is posted
}
// BrainDeps::new(provider, feed, sink, gate): everything else empty
pub struct Brain;
impl Brain {
    pub fn new(deps: BrainDeps, cfg: BrainConfig) -> Self;
    pub fn inbox(&self) -> Inbox;                         // Clone; push final transcripts while a run is in progress
    pub async fn run(&mut self, task: &str) -> RunResult; // releases held input however it ends
    pub async fn run_request(&mut self, text: &str) -> RunResult;         // instant command, else run()
    pub async fn run_instant(&mut self, text: &str) -> Option<RunResult>; // gate + sink on one frame, no model
    pub fn is_instant(&self, text: &str) -> bool;
}
pub async fn run_voice(brain: &mut Brain, events: mpsc::Receiver<VoiceEvent>,
                       on: impl FnMut(VoiceNotice<'_>)) -> Option<RunStatus>; // routes with a VoiceRouter
pub fn status_text(verdict: &Assessment, outcome: &ExecOutcome) -> String;   // "ok", "error: ..", ", would ask user"
pub enum RunStatus { Done, Asked, Unverified, MaxTurns, Timeout, Stopped, Error }
pub struct RunResult { pub status, pub summary: String, pub turns: u32, pub commands: u32,
                       pub timings: Vec<ActionTiming>, pub error: Option<String>, pub verified_p: Option<f64> }
pub mod prompt { pub fn system_prompt(space, elements: bool, guide: bool) -> String; pub fn build_context(&ContextInput) -> String; }
pub struct JsonlLog;  // impl EventLog, one JSON object per line; in_dir() creates the folder owner-only
pub struct RunSummary; // from_events(&[Value]): a run read back from its log
pub fn timing_table(timings: &[ActionTiming]) -> String;
```

Behaviour (as `loop.py`, with the safety additions described here):

- Per turn: newest frame and its element table (bounded wait 300 ms), read
  once: the planner, an early `step_done` and every `#N` use that pair.
  Context; `Provider::stream`; each parsed line -> `(cmd, timing, spawned
  assess task)` onto a queue; one dispatcher awaits `finalize` then
  `execute`, in order. `finalize` gets the held input and the receiver
  (`BrainDeps.receiver`) read at that moment. `done` ends the turn: later
  lines are ignored. Rejected lines become feedback. A reply with no valid
  command is feedback ("reply with commands only").
- Stop (`StopFlag`) and interrupt are awaited (never polled) around every
  wait of a turn and checked before every dispatch. On interrupt: stop the
  turn, drop the stream, release held input, wait until the user is idle
  1.5 s, add feedback, re-plan. A command the user cut short reports
  `ExecError::Interrupted`.
- Before a command that posts input runs in a run that acts, `can_act` is
  checked (not for `wait` and `release`); on `Err` held input is released,
  the command is skipped with that reason and the rest of the turn is
  dropped.
- Once the turn has acted, a command judged on screen is assessed on a
  fresh frame (decision 2 in section 1); the producer does not start an
  assessment for it.
- The screen check of decision 2 (`Dispatcher::screen_still_as_judged`)
  runs for every allowed command judged on screen in a run that acts. When
  the gate asked (`Assessment.asked`, also for a prompt raised by a
  `finalize` rule) it waits (at most `app_response_timeout`) for a frame
  that shows the screen after the answer (newer than it, or confirmed
  unchanged by the capture's `verified_t`); otherwise it takes the newest
  frame. The same frame: run. Otherwise it compares a 96 px box around
  each target point (both ends of a drag), or for a key press the share of
  96 px tiles that changed against `replan_min_area` (mean luma
  difference). No approval is carried to a later turn.
- Time spent at a confirmation prompt does not count against
  `max_seconds`: every `finalize` of a run that acts holds the pause guard.
  `Paused` is reported only by a run that can ask.
- When the dispatcher drops the rest of a reply (screen moved, `open`,
  `can_act`), the producer stops reading the reply at once.
- In a live drive run, a successful `open` ends the turn: the opened app
  comes to the front some time after `open` returns, and input written
  after it in the same reply could reach the app that was in front.
- A live run refuses to plan when the newest frame (or its last
  verification) is older than `stale_frame_limit`, with or without a
  capture error (the error, when there is one, explains it).
- After a turn that acted: wait (<= `app_response_timeout`) for a changed
  frame after the last mutating dispatch, or two captures that confirmed
  the screen unchanged after it, then next turn.
- `done "summary"`: settle, read a fresh element table, then ask
  `step_done` with the task, the summary and (when the table fits the
  frame) element names/values marked as untrusted. p < 0.5 and turns left:
  feedback, continue. When the run acts: no verdict is `Unverified` (with
  the decider's last error), and a decider that cannot see the screen is
  never asked (`Unverified`, "no model that can see the screen checked
  it"). A run that is not live cannot verify: p < threshold is
  `Unverified` with a clear reason.
- Early done: after a turn that mutated, with a decider that sees the
  screen, start the next planner turn and a `step_done` question in
  parallel; hold that turn's dispatch until the answer; p >= 0.8 cancels
  the turn and ends `Done`.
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
  before each pointer command runs; `say()` for say lines (not repeated as
  `command()`); `released()` with the releases a live run posted.
- Prompt text: follow `prompt.py` (macOS only), including the untrusted-text
  rule and the mode notes. Context lines: task, last 5 utterances, tasks,
  last 5 notes, screenshot size/display/time, cursor, element lines
  (`#2 button "Search" @734,144`, max 150), held modifiers, last 12
  confirmed commands with results, last 6 feedback items, mode note, turn N
  of M.
- Timing per command: frame_t, request_t, first_token_t, line_start_t,
  line_done_t, dispatched_t, app_response_t; derived ms: observation, ttft,
  line, dispatch, app_response, total. Logged through `EventLog`.
- Tests drive the whole loop with in-crate fakes (scripted provider with
  chunked output, fake feed, recording sink, scripted gate/decider) under
  `tokio::time::pause` where timing matters: streaming dispatch order,
  rejected-line feedback, done verified / not verified / unverified, early
  done, asked, interrupt and resume, stop mid-stream releases held keys,
  guide refusal, background global-shortcut refusal, max turns, provider
  error, the frame each command is judged on, approvals. `vsa-cli`'s
  `tests/agent_loop.rs` runs the same loop with the real gate, executor and
  frame ring.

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
pub struct ScreenshotGrabber;   // impl ScreenGrabber; new(display, GrabOptions) -> Result<_, CaptureError>; invalidator() -> FilterInvalidator
pub struct CliGrabber;          // impl ScreenGrabber via /usr/sbin/screencapture (fallback, slower)
pub struct CgEventBackend;      // impl InputBackend (settle() restores the input source); new() -> Result<_, InputError>
pub fn take_restore_failure() -> bool;              // giving the input source back failed since the last call
pub struct InputTap;            // start_with_lost(on_input, on_lost) -> Result<InputTap, InputError>; is_alive(); stops on drop
pub struct MicSource;           // impl AudioSource (mono PCM16, 16 kHz or the device rate)
pub struct MacOpener;           // impl AppOpener via /usr/bin/open (-g when !activate); resolves names against installed apps and home folders
pub struct SpeechPresenter;     // impl Presenter: say() -> /usr/bin/say (interruptible), others no-op
pub struct AppInfo { pub pid: i32, pub name: String, pub bundle_id: Option<String> } // same_app(): pid or bundle id, never the name
impl From<AppInfo> for AppRef;
pub fn frontmost_app() -> Option<AppInfo>;          // NSWorkspace, else the front visible window's owner; may be the terminal
pub fn frontmost_app_excluding(skip_pids: &[i32]) -> Option<AppInfo>;
pub fn host_terminal() -> Option<AppInfo>;          // parent chain, then __CFBundleIdentifier, then TERM_PROGRAM
pub fn default_target_app() -> Option<AppInfo>;     // frontmost, skipping host_terminal()
pub fn activate_app(pid: i32) -> bool;              // blocks up to ~3 s: call from spawn_blocking
pub fn find_app(name_or_bundle: &str) -> Option<AppInfo>;
pub struct Permissions { pub screen_recording: bool, pub accessibility: bool, pub input_monitoring: Option<bool>, pub microphone: Option<bool> }
pub fn permissions() -> Permissions;                // queries only
pub struct PermissionNeeds { screen_recording, accessibility, input_monitoring, microphone: bool }
pub fn missing_permissions(&Permissions, &PermissionNeeds) -> Vec<MissingPermission>;
pub fn request_missing(&PermissionNeeds) -> Vec<MissingPermission>; // asks for each, returns all still missing
pub fn request_screen_recording() -> bool; pub fn request_accessibility() -> bool;
pub fn request_input_monitoring() -> bool; pub fn request_microphone(wait: Duration) -> Option<bool>;
pub fn secure_input_active() -> bool;               // keys are hidden from the tap
pub fn run_main_queue(until: impl Fn() -> bool);    // main thread, whenever the overlay loop is not running
pub fn warm_keyboard_layout();
```

- Typed text and input methods: before system-wide text with a composing
  input method or input mode active, the ASCII-capable source is selected
  and the user's source restored after the command (or 400 ms after the
  last text event); a plain keyboard layout, ASCII-capable or not
  (Russian, Greek), passes text through and is never switched. Text posted
  to one process (Background) never switches: it fails instead when the
  source would compose it.
- Microphone: an audio configuration change restarts capture on a fresh
  `AVAudioEngine` (the old one may keep the old input format); the tap
  follows a changed buffer rate by rebuilding its resampler; failed
  restarts are retried 3 s apart and three failures end the stream.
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
- None of this has run on a Mac yet; it is type-checked and linted for
  `aarch64-apple-darwin`. Each unsafe/FFI function is small and null-checks
  what it gets back. `docs/MAC-TESTPLAN.md` is the ordered plan for the
  first session on a Mac.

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
    pub fn with_front_check(self, front: Arc<dyn Fn() -> Option<i32> + Send + Sync>) -> Self;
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
  moves. With `with_front_check(f)` (the CLI passes the frontmost app's
  pid), a pointer press at screenshot coordinates (`click`, `double`,
  `drag`, `hold mouse`) fails with "the target app is not in front: use
  #N" unless the target app is in front: the screenshot shows the app in
  front, so the planner and the gate judged another app's pixels. Element commands: `press #N` -> `AXPress` (or focus for text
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
impl OverlayApp {
    pub fn on_windows_changed(self, f: Box<dyn Fn() + Send>) -> Self; // after our windows change (the grabber's FilterInvalidator)
    pub fn run(self) -> Result<(), OverlayError>; // main thread only; returns when the handle asks it to quit
}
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
- The handle only pushes messages onto a queue and wakes the main thread
  (an application-defined event); it never touches AppKit itself. The loop
  sleeps until the next expiry, a wake-up or the 1 s screen check, and
  services the main dispatch queue meanwhile (what `run_main_queue` does
  without the overlay).
- Keep the drawing model (what is on screen, given the messages so far) in a
  platform-free module with unit tests; the AppKit part only renders it.
- Non-macOS stub: `overlay()` returns `Err(Unsupported)`.

### 4.11 vsa-cli

Wiring, the terminal and the process-level parts of the kill switch. Agent
behaviour (voice routing, instant commands, verification, the terminal
rule of the gate) lives in the libraries; the CLI only connects them.
Requires macOS 14 or later to act; dry runs with `--frames` work on any OS.

Modules: `args` (flags and their rules), `session` (runtime options from
the flags, `Session::build` / `Session::run` on top of `vsa_runtime`),
`run` (exit codes, report, text and voice runs), `focus` (the host
terminal), `confirm` (`TtyConfirmer`), `killswitch` (signals, panic hook),
`presenters`, `term`, `threads`, and one file per other subcommand. The
session wiring (`plan_session`, models, gate, sink, receiver,
`SharedInput`, the input tap) lives in `vsa-runtime` (section 5).

Subcommands:

- `vsa run [--text "..." | --voice | --voice-file x.wav] [--mode drive|background|guide]
  [--live] [--provider SPEC] [--decider SPEC] [--stt SPEC] [--key-env VENDOR=ENV]...
  [--base-url VENDOR=URL]... [--coords pixels|norm1000] [--target-app NAME]
  [--frames a.png b.png ...] [--capture sck|cli] [--overlay] [--speak]
  [--autonomy auto|ask] [--stop-key esc|esc-twice] [--max-turns N] [--max-seconds S]
  [--auto-pause S] [--allow-terminal-focus] [--log-dir DIR] [--save-frames DIR]
  [--allow-fake-live]`
  (`--save-frames` writes every frame the planner could see as
  `frame-NNNNNN.jpg`, owner-only; `--allow-fake-live` lets a live run use a
  scripted planner or speech-to-text)
- `vsa doctor [--request] [model flags]`: permissions (`permissions()`),
  displays, which key variables are set (`key_envs`, names only), the
  selected models (`required_key_env`), what to fix in plain words, and
  where run logs go and that they hold what the agent read and typed.
  `--request` calls the `request_*` functions so the terminal is listed in
  System Settings, the microphone last, waiting up to 60 s for its answer
  (the prompt goes away when the process exits).
- `vsa parse [--width W --height H]`: stdin lines -> canonical line and the
  planned events, pauses shown as `(pause N ms)`.
- `vsa capture [--seconds N] [--frames ...] [--capture sck|cli] [--save DIR]`:
  capture statistics; `--save` writes every kept frame into DIR as
  `frame-NNNNNN.jpg` (the JPEG the planner would get; folder `0700`, files
  `0600`).
- `vsa replay [DIR]`: `RunSummary::from_events` of the newest log in DIR
  (default: the default log folder).

Rules (each is a plain, unit-tested function):

- `--live` is the single switch that lets anything reach the OS. Without it
  every mode is a dry run of that mode (Background previews accessibility
  routes as `Via::DryRun`). `--mode dry-run` is a hidden, deprecated alias
  for drive without `--live` and prints a notice. Refused: `--live` with
  guide, `--live` with `--frames`, `--live` without a terminal on stdin or
  on stdout (prompts are printed there), `--live` with a `fake:` planner or
  speech-to-text or with `--fake-reply` unless `--allow-fake-live`,
  `--overlay` with `--capture cli`, `--target-app` outside background,
  background on a system without macOS accessibility.
- `vsa_runtime::wiring::plan_session(mode, live, ..)` is the one function
  that builds `BrainConfig`, `GateConfig` (`can_ask`, `autonomy`), the sink
  kind and the takeover (`Takeover::for_mode`, the same in both
  autonomies); `SessionPlan::{acts, show_targets}` derive the rest.
- Models: the decider defaults to `default_decider_for(provider)`; a missing
  key falls back to `local` with a notice. A live run refuses a test-double
  decider (`is_fake_spec`). When the decider cannot see the screen
  (`!sees_screen()`) a live `--autonomy ask` run prints that risk checks are
  keyword-only and that commands judged on screen ask; the gate does this
  itself. A live `--autonomy auto` run prints one start-up line saying what
  still holds.
- Default log folder: `~/Library/Logs/vsa` on macOS, `$XDG_STATE_HOME/vsa`
  or `~/.local/state/vsa` elsewhere (`./runs` only without a home folder),
  created owner-only; `--log-dir` overrides it, `vsa replay` uses the same
  default.
- Threads: the async work always runs on a worker thread with its own
  runtime; the main thread runs `OverlayApp::run` (`--overlay`) or
  `vsa_macos::run_main_queue`. The worker drops the live input backend
  before it reports done, and reports done from a drop guard, so a panic on
  the worker also ends the main loop.
- Live start: every missing permission is asked for and named at once
  (`request_missing`) before anything else; Screen Recording is decided by
  ScreenCaptureKit (with `--capture sck` a probe grabber is made first, and
  when it works a preflight that says otherwise is ignored); then a warning, a typed `yes`
  (raced with the stop flag). The app in front when the `yes` arrives and
  `host_terminal()` identify the terminal that runs vsa (by pid and bundle
  id, never by name; over ssh only the host lookup counts). Drive: a 3 s
  countdown, then a refusal when the terminal is in front or the front app
  cannot be told apart from it (`--allow-terminal-focus` turns it into a
  warning). Background: `--target-app`, or after the same countdown
  `default_target_app()`; a target that is the host terminal is refused.
- Gate wiring: `GateConfig.own_terminal` holds the host terminal's pid and
  the pid of the app the "yes" was typed in (cleared by
  `--allow-terminal-focus`); `BrainDeps.receiver` is the frontmost app in a
  live drive run and the target app in background mode, so every command is
  checked against the app it would reach, and `receiver_expected` is set
  whenever a run that acts has that hook. `BrainDeps.can_act` refuses input
  while Secure Input is on or the input tap is dead.
- Confirmation: `TtyConfirmer` records the frontmost app, holds
  `arbiter.open_prompt()`, prints `confirmation_prompt` through the shared
  reader (pending input discarded before the prompt and again 300 ms after),
  waits up to 60 s, and answers no on timeout, stop, end of input or when
  the agent typed while it asked. In live drive, after a yes it brings the
  recorded app back with `activate_app` (from `spawn_blocking`) while the
  guard is still open, and gives it 150 ms for its key window; when that
  app is unknown, was the terminal, or does not come back, the command
  does not run.
- Kill switch: live runs refuse to start without the input tap
  (`start_with_lost` triggers the stop flag when the tap dies); dry runs
  start it only when Input Monitoring is already granted. A watcher reports
  Secure Input and stops on a dead tap. Ctrl-C, SIGTERM and SIGHUP trigger
  the stop flag and allow 2 s for the run to release; after that, or on a
  second signal, the shared input handle posts the releases and the process
  exits with 3. SIGQUIT and Ctrl-Z stop the run and release at once, then
  take their default action (SIGQUIT drops the backend first, which gives
  the input source back; Ctrl-Z closes the overlay first). A panic hook triggers the stop flag and
  releases. `SharedInput` keeps what is held under its own lock; when the
  backend stays busy for 800 ms the releases go through a fresh backend.
  Every release path calls the backend's `settle()`, also when nothing is
  held. A failed restore of the input source is printed once.
- Terminal output: every model, app, transcript and command text goes
  through `vsa_types::text::escape_hidden`; command outcomes use
  `vsa_brain::status_text`; released input is shown as `released: cmd, left
  button`; `Sleep` events are not shown as would-post/posted lines. Writes
  ignore a closed stdout or stderr (no panic on SIGHUP or a closed pipe).
- Capture idles (`set_active(false)`) except while a run is in progress;
  the ring is the brain's feed, so capture errors reach it. `--speak` with
  voice input mutes the pipeline while speaking plus 300 ms
  (`MuteGate::unmute_after`). A microphone stream that ends without a stop
  is reported ("the microphone stopped").
- Exit codes: 0 done, 2 asked or unverified, 3 stopped (always, whatever
  else happened), 1 error, max turns or timeout.
- macOS binary: `build.rs` embeds `Info.plist` (bundle identifier,
  `NSMicrophoneUsageDescription`) with `-sectcreate __TEXT __info_plist`,
  each word after its own `-Xlinker` (a comma in the path is safe).
  ScreenCaptureKit is linked normally (not weak), so the binary needs
  macOS 14.

## 5. Phase 2: the runtime, autonomy, elements in Drive mode, URLs

See `docs/PHASE2.md` for the decisions.

### 5.1 vsa-runtime

```rust
pub struct RuntimeOptions { provider, decider, stt, mode, live, autonomy, stop_key, target_app,
    max_turns /*30*/, max_seconds /*300*/, auto_pause /*3 s*/, key_lookup, key_envs, base_urls,
    log_dir, confirmer, host_app_pid, coords, frames, capture, fake_replies, allow_fake_live,
    microphone, notice, invalidator }                       // Default: auto, esc-twice, Haiku
impl Runtime {
    pub fn start(options: RuntimeOptions, presenter: Arc<dyn Presenter>) -> Result<Runtime, RuntimeError>;
    pub async fn run(&self, text: &str) -> RunResult;        // one task, instant commands included
    pub async fn run_voice(&self, audio, mute, on) -> Result<Option<RunStatus>, RuntimeError>;
    pub fn stop(&self); pub fn stop_handle(&self) -> StopHandle; pub fn is_running(&self) -> bool;
    pub fn shutdown(self);                                   // also on drop
    pub fn set_protected_pids(&self, Vec<i32>); pub fn set_target(&self, Option<AppInfo>);
    pub fn set_confirmer(&self, Option<Arc<dyn Confirmer>>); pub fn arbiter(&self) -> Arc<InputArbiter>;
}
pub enum RuntimeError { MissingKey { env }, Permission { what, fix }, Unsupported(String), Other(String) }
```

- Lives for the session: the models, the frame ring and capture thread, the
  input tap, one `InputArbiter`, one interrupt flag and, live, one input
  backend installed in `SharedInput` (every task's executor posts through a
  new handle on it, so the kill switch releases what any task holds).
- Per task: a stop flag (`StopHandle` keeps the current one; a flag that
  was triggered while idle is replaced when a task starts, so a stop
  between tasks never reaches the next one; the arbiter is pointed at the
  task's flag with `InputArbiter::set_stop`), a log file
  (`JsonlLog::in_dir_numbered`), the sink, the gate (fresh typed-text
  sequence state) and the brain. One task runs at a time.
- Protected pids: `host_app_pid` (the app hosting the agent's UI) plus what
  the front end adds (the CLI: its terminal and the app the "yes" was typed
  in). A run that acts refuses input to them (`GateConfig::own_terminal`),
  and no run reads their accessibility tree.
- The CLI keeps argument rules, the typed "yes", the countdown and the
  terminal-in-front refusal, the y/N `TtyConfirmer` (set with
  `set_confirmer`, only in `--autonomy ask`), signals and the panic hook.

### 5.2 Autonomy

`vsa_types::Autonomy { Auto, Ask }`, carried by `BrainConfig` and
`GateConfig` (both default to `Ask`; the runtime and the CLI default to
`Auto`).

- `Ask` is phase 1 unchanged.
- `Auto`, in the gate: no risk call (`assess` runs the fixed rules only),
  and `finalize` turns every remaining `Confirm` into `Allow`. What stays
  `Deny`: dangerous shell text (alone or joined over `type` commands), input
  to a protected pid, an unknown receiver when one is expected, `hold` of a
  non-modifier. An always-confirm rule that needs no decider (the
  cmd+delete family, text with a line break or control character, with
  held keys too) sets `Assessment::pause`.
- `Auto`, in the brain: no judging again on a frame after the reply's last
  action, no "screen still as judged" check, no early `step_done`, no replan
  watch. A line is assessed (rules only) and dispatched the moment it
  parses; `done` is verified once. Before a command with `pause`, a run
  that acts calls `Presenter::pausing(cmd, reason, seconds)` and waits
  `auto_pause` (0: no wait); a stop or an interrupt (the user's own input,
  `Takeover::Interrupt` in live drive, as in `Ask`) skips the command.

### 5.3 Elements in Drive mode

- `vsa_macos_ax::DriveElementSource::new(front)`: every turn, `front()`
  names the frontmost app's pid (`None` for a protected pid); one
  `SourceCore` per app, replaced when the app changes, with
  `AXManualAccessibility` requested for it. Walk budget 0.8 s; the brain's
  `element_wait` is 1 s in Drive with elements. Not with `--frames` (the
  table would describe another screen).
- Browser pages: inside an `AXWebArea` a subtree is visited only where it
  overlaps the web area's frame (the viewport) and an element is listed only
  when its centre is inside it (content scrolled away still reports frames,
  often over the toolbar). An unnamed control takes its name from the static
  text inside it (Chrome puts a link's text in a child), which is then not
  listed. `max_candidates` bounds actionable elements; context text has its
  own bound. Order within each group (actionable and enabled, disabled,
  text): the front window first, page content before toolbar chrome when
  the focused element is a web area or inside one, named before unnamed,
  then reading order; cap 150.
- `vsa_macos_ax::DriveExecutor` wraps the drive event executor: pixel
  commands pass through. `press #N` / `click #N`: the element is checked
  again (gone, moved, renamed, disabled); a plain control (button,
  checkbox, radio button, tab, menu item, pop-up, disclosure triangle) with
  `AXPress` and nothing held is pressed through accessibility; anything else
  (links, text fields, a held modifier) is a left click at its centre with
  the real pointer. `type #N "..."`: a click at the centre, then `type`.
  `focus #N`: `AXFocused`, or a click for a text field that will not take
  it. A dry run decides the same route and reports `Via::DryRun`.
- The prompt lists `click #N | press #N`, `type #N`, `focus #N` and says to
  prefer `#N` when the target is in the list and pixels otherwise.

### 5.4 URLs

- `vsa_types::url`: `looks_like_url` (a scheme and a colon) and
  `check_web_url` (http or https, a host, at most 2048 characters, no
  whitespace, control or invisible characters). The grammar takes
  `open "https://..."` under that rule and refuses every other scheme; app
  and folder names keep their 60-character cap.
- `MacOpener` resolves such text to `OpenTarget::Url` and runs
  `/usr/bin/open <url>` (`-g <url>` when not activating), one argument, no
  shell, never starting with `-`. A dry run only checks.
- The brain does not expect an app named after a URL in front at `done`.
- The prompt: prefer a direct URL when a web app has one, with Google
  Calendar's `render?action=TEMPLATE&text=..&dates=..&details=..&location=..`
  form as the example (URL-encoded, local times), and that the event is
  saved only by clicking Save; for multi-step web tasks, look at the next
  screenshot instead of long waits, use cmd+l and tab where reliable, and
  write one or two commands when the next depends on what appears.

### 5.5 Small fixes

The timing table pads the command column by display width (East Asian
wide characters count as two, `vsa_types::text::display_width`); the unused
workspace `regex` entry is gone; `.gitignore` covers `.env*`.
