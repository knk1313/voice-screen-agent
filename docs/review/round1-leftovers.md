# Round 1: leftovers

Problems found in library crates while reworking `vsa-cli`. They were not
patched (except where noted) because they are outside the CLI's scope.

## Patched because the workspace gate needed it

- **vsa-act** `src/executor.rs`: a stray doc comment ("Model-facing text when
  the user took over...") was left above `EventExecutor` with an empty line
  after it, so `cargo clippy --workspace -- -D warnings` failed
  (`empty_line_after_doc_comments`). The line was deleted; nothing else
  changed.

## Open

1. **vsa-grammar, S-M7 (parser part).** `say`, `note` and `done` still
   accept control characters: `say "\x1b]0;owned\x07"` parses as a command.
   The terminal is safe (the CLI escapes everything it prints), but the
   overlay, speech and the log still receive the raw text. Reject C0/C1
   controls in those strings.
2. **vsa-safety: `sanitize` is private.** The CLI needs the same rule for all
   terminal output and keeps a copy of the format-character list in
   `crates/cli/src/term.rs`. Export `sanitize` (or move it to `vsa-types`)
   and delete the copy.
3. **vsa-safety: no "blind primary" option (S-H6).** When the only decider is
   the offline keyword heuristic, the gate scores clicks and Return as 0 and
   allows them. The CLI works around it in live runs by giving the gate a
   primary decider that never answers, so the gate's "primary failed"
   branch makes every on-screen-judged command `Confirm`. A `GateConfig`
   flag such as `screen_blind_primary` would say this directly and give a
   better reason text than "risk model unavailable (no screen-aware model
   did not answer)".
4. **vsa-safety: takeover in drive dry runs.** `Takeover::for_mode(Drive, false)`
   is `Interrupt`, while the architecture review (A-L3) asked to keep the
   CLI's earlier behaviour (dry runs ignore takeover). With the tap on, the
   user's own typing interrupts a drive dry run's turns. Decide which is
   intended and align the doc comment, DESIGN 4.3 and the code.
5. **DESIGN 4.3** still lists `TerminalConfirmer` in `vsa-safety` and the
   old takeover table; the confirmer now lives in the CLI (`TtyConfirmer`).
6. **vsa-models `LocalDecider` (S-M6).** Only the proposed `press` line is
   stripped of key names. A context line that repeats an earlier
   `press delete` (the gate's recent-commands context) still contributes
   the word "delete".
7. **S-C1, re-activate the previous app.** The review suggested
   re-activating the app that was in front before a confirmation prompt. The
   CLI instead waits (up to 10 s) after a yes until the terminal is no longer
   the frontmost app, and drops the command otherwise. Re-activating would
   need an "activate by pid" call in `vsa-macos` (the opener resolves names
   only).
8. **vsa-brain: release is not presented.** `released` is only a log event;
   the terminal no longer shows "released held input" after a stop because
   the CLI no longer reads log events (A-M1). A `Presenter::released(events)`
   hook (default no-op) would restore it.
9. **S-L10: default log folder.** `--log-dir` still defaults to `./runs`
   relative to the current directory (documented in `--help`, `vsa doctor`
   and the README, as decided). A per-user state folder remains a better
   default.
