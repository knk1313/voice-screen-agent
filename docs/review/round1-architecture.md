# Review round 1: architecture

Scope: design only, read from source at commit `11a238d`. Nothing was built or
run for this review; line numbers are from that commit. Dependency direction
was checked from every `Cargo.toml`: it matches DESIGN section 2 (every crate
depends on `vsa-types`, `vsa-brain` also on `vsa-grammar`, only `vsa-cli` on
all). The problems are in what crosses those edges, not in the edges.

## High

### H1. The brain runs a command whose final verdict is still `Confirm`, in every mode

- Where: `crates/brain/src/dispatch.rs:153-196` (`dispatch`), `crates/brain/src/brain.rs:415` (`run_lines`).
- What: after `finalize`, only `Deny` stops a command. `Confirm` goes to the
  sink and is logged as "would ask user". That is right in dry-run and wrong
  live. It is safe today only because the CLI keeps three separate liveness
  flags in step: `BrainConfig.mode`, `EventExecutor::new(.., live)` and
  `GateConfig.can_ask` (`crates/cli/src/wiring.rs:156`, `:218`). Any other
  `SafetyGate`, or one wrong flag, posts unconfirmed input.
- Fix: in `dispatch`, treat `Confirm` as `Deny` ("not confirmed") when
  `sh.cfg.mode.acts()`; make `run_lines` report it as a problem. State it in
  the `SafetyGate::finalize` doc. Build sink, gate config and `BrainConfig`
  from one function in the CLI so the three flags come from one `Mode`.

### H2. Capture runs flat out for the whole session and copies each frame three times

- Where: `crates/types/src/frame.rs` (`ScreenGrabber::grab`), `crates/capture/src/capturer.rs:156-200`, `crates/macos/src/imp/sck.rs:239-266`, `crates/macos/src/pixels.rs:67`, `crates/capture/src/scale.rs:104`.
- What: 4 grabs a second for as long as the process lives, including while a
  voice session waits for speech. Each grab allocates and fills a CFData copy,
  then a new RGBA `Vec` (about 4 MB at 1280x800, pushed pixel by pixel), and
  each kept frame a third RGB copy for the encoder. The contract forces the
  second one: `grab` returns an owned `RawImage`. The 2 s heartbeat re-encodes
  an unchanged screen forever. The crate doc says "the hot path avoids
  allocation"; it does not.
- Fix:
  - Contract: `fn grab_into(&mut self, max_edge: u32, out: &mut RawImage) -> Result<(), CaptureError>`
    (the capture thread owns one buffer; `to_rgba` writes into it).
  - Keep one RGB scratch `Vec` in `Pipeline` for `encode_jpeg`.
  - Heartbeat keep with `changed == false` and the same size: push a `Frame`
    that reuses the previous `jpeg` (`Bytes` clone), no encode.
  - `Capturer::set_active(&self, bool)` with an idle rate (1 fps) in
    `CaptureConfig`; the brain's run start and end flip it.

### H3. The overlay wakes 30 times a second for nothing

- Where: `crates/overlay/src/imp.rs:36` (`TICK`), `:110` (`pump_events`), `crates/overlay/src/handle.rs`.
- What: the main thread polls AppKit with a 33 ms deadline and then drains
  the queue, forever. DESIGN 4.10 says the handle "wakes the main thread";
  the code documents the opposite choice. An idle agent with `--overlay`
  never sleeps.
- Fix: `OverlayHandle::push` posts an application-defined `NSEvent` (or
  `CFRunLoopWakeUp` on the main run loop) after queueing; the loop waits with
  `distantFuture`. Keep a 1 s timer only for the screen-layout check.

### H4. The CLI holds agent logic, against "wiring only"

- Where: `crates/cli/src/run.rs:86` (`voice_action`, `VoiceState`), `:144` (`Session::instant_lines`), `crates/cli/src/presenters.rs:208` (`describe_event`), `crates/cli/src/wiring.rs:42` (`key_vendor`).
- What: which transcript starts a task, which goes to the inbox, how a
  pointer maps into a frame for an instant click, and what "again" repeats
  are decided in the binary. A second front end would have to copy all of it.
- Fix: see M1, M2, M3 for the three contract changes. Voice routing: move
  `VoiceEvent` to `vsa-types` and the state machine to
  `vsa_brain::VoiceRouter` (the brain already depends on the grammar for
  `instant::match_intent`).

## Medium

### M1. Live terminal output is parsed back out of the brain's log events

- Where: `crates/cli/src/presenters.rs:208-262`, emitted at `crates/brain/src/dispatch.rs:208-224`, `crates/brain/src/turn.rs`.
- What: the CLI matches event kinds (`command`, `denied`, `turn`, ...) and
  field names (`line`, `verdict`, `status`, `via`, `injected`, `events`). They
  are brain internals. `vsa replay` has the same coupling
  (`crates/cli/src/replay_cmd.rs`), softened by `ActionTiming::from_json`.
- Fix: add to `Presenter`, default no-op:
  ```rust
  fn turn(&self, _turn: u32, _frame_seq: u64) {}
  fn command(&self, _cmd: &ParsedCommand, _verdict: &Assessment, _outcome: &ExecOutcome) {}
  fn refused(&self, _line: &str, _reason: &str) {}
  ```
  The brain calls them next to the log lines; `TerminalLog` and
  `describe_event` go away. For replay, export
  `vsa_brain::log::{RUN_START, RUN_DONE, TIMING}` and a
  `RunSummary::from_events`.

### M2. Instant commands travel as strings: Command -> line -> Command

- Where: `crates/grammar/src/instant.rs:400` (`plan`), `crates/brain/src/brain.rs` (`run_lines` re-parses), `crates/cli/src/run.rs:144-166`.
- What: `plan` builds a `Command`, formats it, and `run_lines` parses it
  again. The CLI cannot see the scroll that ran, so after "a little more" it
  stores the previous full amounts with a new time, and the next "again"
  repeats the wrong size.
- Fix:
  ```rust
  // vsa-grammar
  pub fn plan(intent: &Intent, width: u32, height: u32, pointer: Option<Point>)
      -> Result<Vec<ParsedCommand>, InstantError>;
  // vsa-brain: owns LastScroll, the frame wait and the pointer mapping
  pub async fn run_instant(&mut self, text: &str) -> Option<RunResult>; // None: not an instant command
  pub async fn run_commands(&mut self, commands: Vec<ParsedCommand>) -> RunResult; // replaces run_lines
  ```
  `LastScroll` is updated from the `Command::Scroll` that was dispatched.

### M3. Vendor names and the spec grammar live in the CLI

- Where: `crates/cli/src/wiring.rs:23` (`KEY_VENDORS`), `:42` (`key_vendor`, including `"structured"`), `crates/cli/src/doctor.rs:118`.
- What: DESIGN decision 5 says nothing outside `vsa-models` knows a vendor
  name. A vendor added to `vsa-models` silently skips the CLI's missing-key
  check and `doctor`.
- Fix: in `vsa-models`
  ```rust
  pub fn required_key_env(spec: &str, cfg: &ModelConfig) -> Option<String>; // looks through structured:
  pub fn key_envs(cfg: &ModelConfig) -> Vec<(String, String)>;              // (vendor, env) for doctor
  ```
  Delete `key_vendor`, `KEY_VENDORS`; stop exporting `split_spec`.

### M4. Switching the planner is not one string

- Where: `crates/cli/src/args.rs:54`, `crates/models/src/config.rs` (`base_url`), `crates/models/src/openai_compat.rs:128`.
- What:
  - `--decider` defaults to `structured:anthropic:...` whatever `--provider`
    is, so `--provider ollama:x` alone degrades to the `local` decider with a
    notice (or needs an Anthropic key).
  - There is no `--base-url`; `openai-compatible:<model>` has no default URL
    and cannot work from the CLI, and a remote Ollama cannot be reached.
  - `Norm1000` is chosen when the model name contains "gemini", with no
    override from the CLI although `BrainConfig.coordinate_space` exists.
- Fix: default decider = `structured:<provider spec>` when `--decider` is
  absent (`fake:` planners -> `local`); add `--base-url VENDOR=URL` (maps to
  `with_base_url`) and `--coords pixels|norm1000`.

### M5. `ExecOutcome.error` is an untyped string with two styles and copied literals

- Where: `crates/act/src/executor.rs:20,180,183`, `crates/macos-ax/src/exec.rs:25-35`, `crates/macos-ax/src/stub.rs:61`, `crates/types/src/exec.rs:57`.
- What: the doc says "short machine-readable reason"; the values are a mix of
  tokens (`stale_target`, `stopped`, `no_frame_mapping`) and sentences
  ("guide commands need an overlay", `PlanError`'s and `InputError`'s
  `Display`). `"stopped"` and the guide sentence are spelled in two crates.
  The same missing mapping is `no_frame_mapping` in one sink and a sentence
  in the other. The string is also fed to the model as feedback, and the
  prompt names `stale_target`. The brain cannot tell "stopped" from a failure.
- Fix: in `vsa-types`
  ```rust
  #[derive(Clone, Debug, PartialEq, thiserror::Error)]
  pub enum ExecError {
      #[error("stopped")] Stopped,
      #[error("stale_target: {0}")] StaleTarget(String),      // closes macos-ax request 3
      #[error("unknown element #{0}")] UnknownElement(u32),
      #[error("no element table this turn")] NoElementTable,
      #[error("element is disabled")] ElementDisabled,
      #[error("no frame to map coordinates")] NoMapping,
      #[error("{0} commands need another executor")] WrongSink(&'static str),
      #[error("unsupported on this system")] Unsupported,
      #[error("{0}")] Failed(String),
  }
  pub struct ExecOutcome { /* ... */ pub error: Option<ExecError> }
  ```
  Add `ExecOutcome::noop()`; `crates/brain/src/dispatch.rs:39` and the two
  executors each build the same literal by hand.

### M6. Stop and interrupt are polled in five places

- Where: `crates/brain/src/turn.rs:174` (50 ms), `crates/brain/src/brain.rs:441` (100 ms), `crates/brain/src/decide.rs:181` (100 ms, also polls `feed.newest()` although `wait_change_after` exists), `crates/cli/src/run.rs:460` (100 ms, for the whole voice session), `crates/act/src/executor.rs:99` (50 ms slices).
- What: the flags are atomics with no way to wait, so every consumer wrote
  its own sleep loop. Up to 50 ms of stop latency while streaming and ten
  wake-ups a second while only listening.
- Fix: `vsa-types` takes `tokio` with only the `sync` feature (no runtime):
  ```rust
  impl StopFlag      { pub async fn stopped(&self); }   // Notify::notify_waiters() in trigger()
  impl InterruptFlag { pub async fn wait_set(&self); }
  ```
  `replan_watch` waits on `feed.wait_change_after(last_seen_t, ..)`.

### M7. Dry-run means three different things

- Where: `crates/act/src/executor.rs:209`, `crates/brain/src/dispatch.rs:206`, `crates/cli/src/parse_cmd.rs`, `crates/macos-ax/src/exec.rs`, `crates/cli/src/wiring.rs:218-240`.
- What:
  - `Sleep`: DESIGN 4.2 says skipped; the executor returns them in `events`
    without waiting; the brain strips them from the `command` log; `vsa parse`
    prints them. One command shows two event lists.
  - Dry-run always previews Drive. `BackgroundExecutor` has no dry path and
    dry-run gets no element source, so `press #N` is rejected by the parser
    and decision 4 ("dry-run shows exactly what a live run would post") does
    not hold for Background.
  - `released` is logged, and printed as "released held input", when dry-run
    released nothing real.
  - The 15 ms hover pause exists only in the live loop, not in the plan.
- Fix: make "live" orthogonal to the mode. `BrainConfig { mode, live }`,
  `Mode::DryRun` removed, `EventExecutor` and `BackgroundExecutor` both take
  `live` (AX routes return `Via::DryRun` with the route they would take).
  Put the hover `Sleep` in `plan_events`. Keep `Sleep` in `events`
  everywhere and filter in one place (the presenter).

### M8. Canonical lines are built by hand outside the grammar

- Where: `crates/macos-ax/src/exec.rs:69` (`quote`, a copy of `crates/grammar/src/clean.rs:5`), `:90` (`click_command`), `:105` (`type_command`); `crates/brain/src/util.rs:117` (`snap_point`).
- What: "`ParsedCommand.line` is always `format_command(&command)`" is an
  invariant every producer must keep, but `format_command` lives where
  `vsa-macos-ax` may not depend. DESIGN 4.1 also lists the escapes as
  `\" \\ \n`; both copies escape `\r` and `\t` too.
- Fix: move `quote` and `format_command` to `vsa-types` as
  `impl fmt::Display for Command` plus
  `ParsedCommand::canonical(command: Command, index: usize) -> Self`. The
  grammar re-exports them. Delete the copies.

### M9. The element table is read twice per turn, and `table_id` is never checked

- Where: `crates/brain/src/turn.rs` (`read_table`), `crates/brain/src/decide.rs:79` (`app_state`, on every `step_done` and early-done), `crates/macos-ax/src/table.rs` (`SourceCore::read`), `crates/types/src/element.rs`.
- What: each `table_for` is a full AX walk (up to 250 ms and 4000 nodes).
  The second read also replaces the table that `#N` resolves against, between
  the planner seeing ids and the commands running in an early-done overlap.
  `ElementTable.table_id` is documented as "element commands are checked
  against it"; nothing reads it.
- Fix: accept brain request 4:
  ```rust
  /// The newest table already read; never walks the tree.
  fn latest(&self) -> Option<Arc<ElementTable>> { None }
  ```
  `app_state` uses it. Correct the `table_id` doc to "identifies this read in
  logs" (macos-ax request 1 stays declined).

### M10. Two threading models; without the overlay the main queue never runs

- Where: `crates/cli/src/main.rs` (`run_cmd`), `crates/macos/src/imp/layout.rs:22,220-262`.
- What: with `--overlay` the runtime is on a worker and main runs AppKit.
  Without it main blocks in `block_on`, so the layout rebuild queued on the
  main dispatch queue never lands: `pending` stays true and a keyboard-layout
  switch after start is never seen. If the warm-up did not run, the first key
  post waits 1.5 s inside `InputBackend::post`, on the async runtime.
- Fix: always run the async work on the worker thread. Main runs
  `OverlayApp::run` or a new `vsa_macos::run_main_queue(until: impl Fn() -> bool)`.
  One path, tested once.

### M11. One HTTP client per backend; the screenshot is uploaded once per risky command

- Where: `crates/models/src/http.rs:24`, called from `anthropic.rs:51`, `openai_compat.rs:77`, `stt.rs:54`; `crates/safety/src/gate.rs` (`risk`).
- What: planner, structured decider and STT each build a `reqwest::Client`,
  so the decider's first call pays its own TLS handshake to the same host.
  Each risk-checked command of a turn sends the full frame again.
- Fix: `ModelConfig` owns one lazily built client (`Arc<OnceLock<Client>>`)
  that every factory clones. In `RuleGate`, send the image only for pointer
  and element commands (`type`, `press`, `open` are judged from text).

### M12. A final transcription stalls audio intake

- Where: `crates/voice/src/pipeline.rs:286,325` (`finish` awaited inside the loop), `crates/macos/src/imp/mic.rs` (`try_send` drops on a full queue).
- What: STT plus the decider for the final run inline in the pipeline loop.
  Nothing reads the audio stream meanwhile, and the microphone drops chunks
  when its queue fills: the start of the next utterance is lost on a slow STT.
- Fix: run the final as a second in-flight future beside the partial one
  (same `select!`), so the VAD keeps consuming.

### M13. Public surface far wider than what is used

- Where: `crates/models/src/lib.rs`, `crates/macos/src/lib.rs`, `crates/overlay/src/lib.rs`, `crates/brain/src/lib.rs`.
- What: the CLI uses `provider`, `decider`, `stt`, `ModelConfig`,
  `LocalDecider`, two defaults. Also exported: `AnthropicProvider`,
  `OpenAiCompatProvider`, `StructuredDecider`, `HttpStt`, `CommandStt`,
  `SseDecoder`, `SseEvent`, `scrub`, `REDACTED`, `encode_wav`, `risk_level`,
  `KeySource`, `split_spec`. `vsa-macos` exposes eight `pub mod`s
  (`classify`, `cli_grab`, `dsp`, `keycodes`, `opener`, `pixels`, `speech`,
  `windows`); `vsa-overlay` three plus `QUEUE_CAP`; `vsa-brain` `tasks_mut`,
  `Clocks`, `prompt::ContextInput`, `prompt::element_lines`.
- Fix: make them `pub(crate)` (or `#[doc(hidden)]` where a test needs them)
  and keep the factory functions as the API. Concrete provider types being
  public is what lets a caller bypass the spec string.

## Low

### L1. `fit_size` exists twice with different edge rules

- Where: `crates/capture/src/scale.rs:10`, `crates/macos/src/pixels.rs:116`.
- What: the grabber and the capture thread both compute the target size; one
  clamps to at least 1 and to `max_edge`, the other returns degenerate input
  unchanged. If they ever disagree by a pixel, every frame is resampled twice.
- Fix: one `vsa_types::geometry::fit_size`; both call it.

### L2. Limits and tables repeated across crates

- Where: `MAX_LABEL_CHARS` (`grammar/src/parse.rs:17`, `overlay/src/scene.rs:13`); 150 elements (`macos-ax/src/table.rs:21`, `brain/src/prompt.rs:13`); 40 px per scroll line (`act/src/plan.rs` `SCROLL_PX_PER_LINE`, `grammar/src/instant.rs:28` `MIN_REPEAT_PX`); key-combo set matching (`brain/src/util.rs:152`, `safety/src/rules.rs:86`).
- Fix: `vsa_types::limits::{MAX_LABEL_CHARS, MAX_TABLE_ELEMENTS, SCROLL_PX_PER_LINE}`
  and `Command::is_combo(&self, names: &[&str]) -> bool` next to
  `Key::base_name`.

### L3. Takeover in dry-run: three statements, two answers

- Where: `crates/safety/src/arbiter.rs:25` (doc: interrupt in "drive and dry-run"), `crates/cli/src/wiring.rs:148` (dry-run -> `Ignore`), DESIGN 4.3 (`Ignore`: background and guide).
- Fix: keep the CLI's behaviour, correct the doc comment and DESIGN, and move
  the mapping to `Takeover::for_mode(Mode)` in `vsa-safety`.

### L4. `posted_t` is stamped at different moments

- Where: `crates/act/src/executor.rs` (`outcome`: after posting, also for `Noop` and dry-run), `crates/macos-ax/src/exec.rs:349,377,401` (before the AX call).
- What: the brain uses it as `dispatched_t` for the app-response clock and
  for settling.
- Fix: document "after the last event or AX call returned" and stamp there in
  both; `None` for `Noop`.

### L5. Unused or already-granted contract items

- `decide::target()` / `TARGET`: built and answered by the fakes, asked by nobody. Remove until a caller exists.
- `AgentState::Idle` and `Listening`: rendered by three presenters, emitted by nobody. The voice loop should report `Listening` (it prints its own line instead).
- `serde` in `vsa-types` and `vsa-models`: no `Serialize`/`Deserialize` anywhere. Drop the dependency.
- `PostTarget: Hash` was granted in `5ee0b18`; `crates/macos/src/imp/input.rs:27` (`target_key`) still works around it and `docs/contract-requests/macos.md` still asks.
- `InputBackend` "never receives `Sleep`" while `CgEventBackend` handles it (`imp/input.rs:238`): harmless, delete the arm.

### L6. `TerminalConfirmer` lives in the safety library and bypasses the presenter

- Where: `crates/safety/src/confirm.rs:58-64`.
- What: it reads `tokio::io::stdin` (a read that cannot be cancelled: after
  the 60 s timeout the next line the user types is eaten by the stale read)
  and writes to stderr while all other output goes through `Printer`.
- Fix: move it to `vsa-cli`, read through one stdin reader task shared with
  the start-up "yes" prompt, print through `Printer`.

### L7. Binary and build weight

- `regex` with default Unicode tables for a handful of ASCII patterns (`safety/src/rules.rs`, `models/src/redact.rs`, `models/src/local.rs`): use `regex-lite`, or `default-features = false, features = ["std", "perf"]`.
- The workspace `tokio` entry gives every library `rt-multi-thread`, `process`, `fs`, `signal`, `net`. Libraries should name what they use (`sync`, `time`, `rt`); only the CLI needs the rest.
- `AudioSource::start` for the microphone blocks up to 5 s on the runtime (`crates/cli/src/run.rs:474`): wrap in `spawn_blocking`.

### L8. DESIGN.md is behind the code

- Section 1 decision 5 and section 2 ("no logic" in the CLI, no vendor names outside models): not true (H4, M3).
- 4.1: `quote` escapes also `\r`, `\t`; `ParserConfig::pixels`, `GrammarError` exist.
- 4.2: dry-run `Sleep` handling (M7).
- 4.3: takeover table (L3).
- 4.7: `BrainDeps::new`, `Brain::run_from_partial`, `config`, `tasks`, `transcript`; extra `BrainConfig` fields (`element_wait`, `idle_before_resume`, `decision_timeout`, `first_frame_timeout`); notes limit is 10 in `turn.rs`, the text says 5; the `needs_replan` threshold 0.6 and the 1 s own-dispatch window are literals in `decide.rs`, not config.
- 4.8: `warm_keyboard_layout`, `GrabOptions`, `AppInfo` are not listed.
- 4.10: `OverlayApp::run` returns a `Result`; the handle does not wake the main thread (H3).
- 4.11: `--capture sck|cli` exists; `--base-url` does not (M4).

## Contract requests: verdicts

| Request | Verdict | Why |
| --- | --- | --- |
| brain 1: stream timing and token usage | Decline for now | No consumer; `ttft` from first text is the number that matters. Revisit with a cost display. |
| brain 2: `Frame.windows` | Decline | The capture layer cannot know it; it would need a `ScreenGrabber` change for one heuristic. `changed_rect` plus size is enough until a miss is observed. |
| brain 3: drivable `SessionClock` | Decline | `SessionClock` is `Copy` over `Instant`; a drivable clock costs every user an `Arc`. Tests already prove ordering. |
| brain 4: non-waiting element table | Accept | See M9. |
| cli 1: live command output | Accept | See M1 (`Presenter::command`). |
| cli 2: instant plan returns only lines | Accept, wider | See M2 (`Vec<ParsedCommand>`, `Brain::run_instant`). |
| macos-ax 1: table id on element commands | Decline (stands) | One table per turn once M9 removes the second read. Fix the `table_id` doc. |
| macos-ax 2: `Via::AxConfirm`, `AxValue` | Decline (stands) | Log detail only. |
| macos-ax 3: detail on `ExecOutcome` | Accept through M5 | `ExecError::StaleTarget(String)`. |
| macos 1: `PostTarget: Hash` | Done | Remove the workaround and the request (L5). |
| macos 2: warm the layout on main | Done in `main.rs` | The rebuild path still never runs without the overlay (M10). |

## Leave as is

- `vsa-brain` depends on `image` and has its own crop and JPEG encode (`inspect.rs`). Looks like a copy of `vsa-capture`, but frames are kept only as JPEG, so the decode has to happen somewhere, and it runs in `spawn_blocking`.
- `JsonlLog` writes synchronously under a mutex from async code: one small append per event; a writer task would add more than it saves.
- `BackgroundExecutor` as a decorator over a boxed `CommandSink`, with held input tracked only in the fallback: one posting loop, correct.
- Both the executor (on error or stop) and the brain's `SinkGuard` release held input: the second call is a no-op by construction and covers a dropped run future.
- `cmd+space` and `cmd+tab` are "safe" in `vsa-safety` and "refused" in Background mode by the brain: different questions (risk, reachability).
- `Utterance` behind `Arc<RwLock<Vec<i16>>>` with a copy per partial (`to_vec`): one copy a second, at most 640 KB; changing `Stt::transcribe` is not worth it.
- `ObservedInput.t` uses the event's own clock while idle time uses `Instant`: only differences are compared within each.
- Risk checks call the decider in dry-run too: that is what lets dry-run show the verdict.
- `is_yes` twice (`cli/src/run.rs:61` accepts only "yes", `safety/src/confirm.rs:32` accepts "y"): deliberate, the start-up prompt is stricter.
- Capture on a dedicated OS thread with a `Condvar` stop and `catch_unwind`: right for a blocking grabber.
- `FrameRing` on a `watch` channel subscribed before the check: no missed wake-up.
- `fake:` and `local` specs named in CLI messages: they are the offline path, not vendors.
- `SessionClock` passed by value everywhere: `Copy`, one origin.
- The three macOS crates use different binding stacks (`objc2` in two, `core-foundation` plus hand-written externs in `vsa-macos-ax`): untidy, but each is self-contained and nothing crosses.
