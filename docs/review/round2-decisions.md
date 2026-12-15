# Round 2: decisions

Findings are in `round2-design-safety.md` (F-/L-/D- ids as written there) and
`round2-macos.md`. Every finding and every "do" verdict on the leftovers is
accepted, with the signatures the reviews give. Notes:

- The gate learns whether its decider can see the screen from the contract
  (`Decider::sees_screen()`); the CLI's string comparison workaround goes away.
- `SafetyGate::finalize` takes one `&Situation { held, receiver }` argument
  (who receives input right now), so the terminal rule lives in the gate.
- One sanitiser for untrusted text lives in `vsa-types`; every other copy of
  the character list is deleted.
- `Takeover::for_mode(Drive, false)` is `Ignore`.
- The default log directory is per user (macOS: `~/Library/Logs/vsa`;
  elsewhere `$XDG_STATE_HOME/vsa` or `~/.local/state/vsa`), created owner-only;
  `--log-dir` overrides it. This reverses the round-1 "declined".
- Terminal identity is compared by bundle identifier, never by display name.
- Declined, as the review recommends: an awaitable on `Activity`, truncating
  an over-limit `run_commands`, context-word changes in the local decider.
