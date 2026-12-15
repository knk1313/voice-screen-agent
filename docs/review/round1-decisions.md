# Round 1: decisions

Findings are in `round1-architecture.md` (A-), `round1-safety.md` (S-) and
`round1-macos.md` (X-). Everything in those files is accepted unless listed
under "Declined" here. This file fixes the contract changes so that all crates
move the same way.

## Contract changes (vsa-types)

1. **Live is orthogonal to mode (A-M7).** `Mode` is `Drive | Background | Guide`
   (default `Drive`); there is no `Mode::DryRun`. Whether anything reaches the
   OS is a separate `live: bool` everywhere (`BrainConfig.live`, executors,
   `GateConfig.can_ask` derives from it). A dry run of Background previews
   Background (AX routes report `Via::DryRun`). `Mode::acts()` is removed;
   callers ask `live && mode != Guide`. Provide `Mode::takes_over_on_input()`
   is NOT added: takeover policy lives in `vsa-safety` (`Takeover::for_mode`).
2. **Typed executor errors (A-M5).** `ExecError` enum as proposed, plus
   `ExecOutcome::noop(posted_t)`. `ExecOutcome.error: Option<ExecError>`.
   The model-facing feedback text is `ExecError`'s `Display`.
3. **Canonical lines live in vsa-types (A-M8).** `impl Display for Command`
   (the canonical line), `pub fn quote(&str) -> String`, and
   `ParsedCommand::canonical(command, index)`. `vsa-grammar` re-exports
   `quote` and keeps `format_command` as a thin wrapper.
4. **Presenter gets structured progress (A-M1).**
   `fn turn(&self, turn: u32, frame_seq: u64) {}`,
   `fn command(&self, cmd: &ParsedCommand, verdict: &Assessment, outcome: &ExecOutcome) {}`,
   `fn refused(&self, line: &str, reason: &str) {}`, all default no-op.
5. **`ScreenGrabber::grab_into(&mut self, max_edge: u32, out: &mut RawImage) -> Result<(), CaptureError>`**
   replaces `grab` (A-H2).
6. **Awaitable flags (A-M6).** `StopFlag::stopped(&self).await`,
   `InterruptFlag::wait_set(&self).await` (tokio `sync` feature only).
7. **`ElementSource::latest(&self) -> Option<Arc<ElementTable>>`** (default
   `None`): the newest table already read, never walks the tree (A-M9).
8. **`VoiceEvent` moves to vsa-types** (`audio.rs`) so the brain can route it (A-H4).
9. **Shared limits and helpers (A-L1, A-L2).** `vsa_types::limits::{MAX_LABEL_CHARS,
   MAX_TABLE_ELEMENTS, SCROLL_PX_PER_LINE, MAX_TYPE_CHARS}`,
   `geometry::fit_size`, `Command::is_combo(&self, names: &[&str]) -> bool`.
10. **`SafetyGate::finalize(&self, cmd, assessment, held: &HeldState)`**:
    finalize runs in command order, so it is where held modifiers are known
    (S-C2). A result of `Confirm` means "could not ask": callers must not
    execute it when live (A-H1, S-M1).
11. **`ModelError::Truncated`**: a provider yields it as the last stream item
    when the reply hit the token limit; the brain then discards the
    unterminated tail instead of flushing it (S-M2).
12. **`FrameFeed::last_error(&self) -> Option<String>`** (default `None`) so the
    brain can refuse to plan on a stale screen when capture is failing (S-M8).
13. Removed: `decide::target`/`TARGET` (no caller), the `serde` dependency of
    `vsa-types` (A-L5). `AgentState::Listening`/`Idle` stay and the voice loop
    emits them.

## Cross-crate rules

- `hold` accepts modifier keys and `mouse` only; any other key is rejected by
  the grammar with a reason (S-C2). While cmd, control or option is held by
  the agent, `type` and non-safe `press` are judged as the combined shortcut
  by the gate.
- `Sleep` events stay in `ExecOutcome.events` everywhere; the hover pause is
  part of the plan; only presenters filter them for display (A-M7).
- `posted_t` is stamped after the last event or AX call returned; `None` for
  no-ops (A-L4).
- The terminal confirmer moves to `vsa-cli` (A-L6); `vsa-safety` keeps the
  `Confirmer` trait use only. Before any prompt the CLI discards pending
  terminal input and requires a real tty (S-C1, S-M9).
- Voice routing (`VoiceRouter`) and instant-command bookkeeping move into
  `vsa-brain`; the CLI only connects streams (A-H4, A-M2).
- Vendor knowledge stays in `vsa-models`: `required_key_env(spec, cfg)`,
  `key_envs(cfg)`; the CLI default decider is `structured:<provider spec>`
  (`local` for `fake:`), with `--base-url VENDOR=URL` and
  `--coords pixels|norm1000` (A-M3, A-M4).
- The async work always runs on a worker thread; the main thread runs the
  overlay loop or `vsa_macos::run_main_queue` (A-M10, X-M6).

## Declined

- A-M13 only partly: make concrete model types and helper modules
  `pub(crate)`; keep the platform-free helper modules of `vsa-macos` public
  but `#[doc(hidden)]` is not needed (they are tested in-crate): make them
  private modules.
- Contract requests brain 1-3, macos-ax 1-2: declined as in the review table.
- S-L10 (logs keep typed text): documented in the README, not changed.
- X-L11 (resampler low-pass): accepted as is for speech.
