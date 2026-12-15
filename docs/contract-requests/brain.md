# Contract requests from vsa-brain

Nothing blocks the crate; these are worked around locally.

1. Provider timing and usage. `Provider::stream` returns only text, so the
   brain cannot record when response headers arrived (the reference's
   "transport" clock) or input/output token counts. The brain measures
   `ttft` from request to first text instead and logs no token usage. A
   small `StreamInfo { headers_t, input_tokens, output_tokens }` side
   channel (or a final non-text stream item) would restore both.

2. Window-count change on frames. The reference never treats a screen change
   as "small" when the number of windows changed (a dialog or sheet matters
   however few pixels it covers). `Frame` has no window count, so the
   replan watch only uses `changed_rect` and the frame size. An optional
   `windows: Option<u32>` on `Frame` would close that gap.

3. `SessionClock` is built on `std::time::Instant`, so it does not follow
   tokio's paused clock in tests. Loop tests therefore prove ordering with
   fake-side `tokio::time::Instant` stamps and only check that session-clock
   timing marks are monotonic. A clock that can be driven (or built from
   `tokio::time::Instant`) would let tests assert exact millisecond clocks.

4. `ElementSource` has only the waiting `table_for(frame)`. The `step_done`
   question wants "the newest table, never waiting" (the reference's
   `for_frame`); the brain uses `table_for` with the 300 ms element bound
   and drops tables read for an older frame.
