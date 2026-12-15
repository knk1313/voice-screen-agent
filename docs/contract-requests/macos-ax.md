# Contract requests from vsa-macos-ax

Nothing blocks the crate; these are worked around locally.

1. Element commands carry no table id. `Command::PressElement` / `TypeElement`
   / `FocusElement` (or `ParsedCommand`) could carry the `ElementTable::table_id`
   they were parsed against. Today the background executor resolves `#N`
   against the newest table it read, which is right as long as the brain reads
   one table per turn and dispatches that turn's commands before the next read.
   With the id, a command written against an older table could be refused
   precisely instead of relying on the stale check (role, name, frame).

2. `Via` has no variant for an AX confirm/cancel action (Return -> `AXConfirm`,
   Escape -> `AXCancel` on the focused element) or for a whole-value write
   (`AXValue`) as opposed to a selection insert. The executor reports them as
   `Via::AxPress` and `Via::AxInsert`. Separate variants (`AxConfirm`,
   `AxValue`) would make logs exact.

3. `ExecOutcome` has no field for a detail string. A stale element could say
   why ("label changed", "frame changed", "element gone"); today only
   `error: "stale_target"` is reported.

4. The planner signature `vsa_act::plan_events` returns `PlanError`; the
   background executor takes an injected
   `Fn(&Command, Option<&Mapping>, &mut HeldState) -> Result<Vec<OsEvent>, String>`
   so that it need not depend on `vsa-act`. An `EventPlanner` trait in
   `vsa-types` would let the CLI pass it without a closure adapter.
