# Contract requests from vsa-cli

Nothing blocks the crate; these are worked around in the CLI.

1. Live command output has no contract. The terminal shows each command, its
   verdict and the OS events it would post (or posted). `Presenter` has no
   call for "a command ran", so the CLI wraps the `EventLog` and prints the
   brain's `command`, `rejected`, `denied`, `turn`, `instant` and other events,
   reading fields such as `line`, `verdict`, `status`, `via`, `injected` and
   `events`. Those names are brain internals: renaming one silently changes
   the terminal output (the CLI's end-to-end tests would catch it). A
   `Presenter::command(&ParsedCommand, &Assessment, &ExecOutcome)` call (with
   a no-op default), or a documented log schema in `vsa-types`, would make
   this a contract.

2. `instant::plan` returns only lines. For "again" / "a little more" the CLI
   cannot know the scroll amount that ran (the scaling is private), so its
   `LastScroll` keeps the previous amounts with a new time. Returning the
   planned `Command` next to the lines (or making the repeat scaling public)
   would let the caller record the exact scroll.
