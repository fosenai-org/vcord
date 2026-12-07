# Cost echo v0

Status: candidate. Models chase
correctness and never see what it costs; the environment shows it. vcord
states the cost after the run, as a fact; it never blocks a run.
<!-- check: tests/acceptance/cost-echo.sh :: failing_run_echoed -->

After a recorded command or an observed native MCP `verify` receipt, the
PostToolUse hook's `additionalContext` carries cost feedback. Result recognition
(verifier grammar plus declared commands when tiers are on) partitions the
cost; it does not determine whether current command time is visible. Ordinary
commands carry only their current duration/completeness and **test status
unclassified**, and only when that time is not a complete execution.
Recognized verifications and native observations
always carry this run's sentence, and carry the cumulative session view the
first time in a scope and again whenever a fact beyond accumulation changed:

- this run's host-reported time for Bash, or the referenced native execution's
  measured time for MCP (never the MCP wrapper's wall time);
- recognized verification runs and their known measured subtotal;
- other commands, their known subtotal and unknown-duration count, explicitly
  labelled **test status unclassified**. A query and an unrecognized quiet test
  both belong here; their combined time is not a testing total. No inference
  from a command's name grants a verification outcome or completion qualification;
- when the environment sets `CORD_PLG_TIME_BUDGET_S` (seconds), the budget and
  an explicit statement that remaining time is unknown, said when the budget
  first appears in the scope or changes, not on every command. UTC timestamps
  do not provide a reliable elapsed clock across hook processes, so the hook
  does not calculate a percentage or subtract UTC elapsed time from the budget;
  it never claims the budget was crossed.
<!-- check: tests/acceptance/cost-echo.sh :: mcp_native_cost -->
<!-- check: tests/acceptance/cost-echo.sh :: second_run_current_only -->
<!-- check: tests/acceptance/cost-echo.sh :: budget_said_once -->
<!-- check: tests/acceptance/cost-echo.sh :: ordinary_budget_shown -->

The cumulative view is repeated only for a change in what it says beyond the
growing run count and known subtotals: a run with unknown time, an unresolved
observation, a partial return or a command with unknown time entering the
session. Host events are immutable, but referenced native sources are resolved
again on each projection and can become readable or unreadable. Counts alone
do not identify these facts: delivery also compares a digest of unresolved
reference identities/reasons and incomplete-time steps. An equal-count change
repeats the view with an explicit evidence-change notice. The view is delivered
again after compaction (the recovered context lost it) and whenever the hook
state that remembers the last delivery cannot be read: unreadable state never
silences. `memory stats` reports projection-ledger counts and quality figures (`qc`); task reports have a
different verification scope. Neither is a complete live-session cost query.
The `always` diagnostic below can repeat this view on the next verification
observation. Silence changes no record, counter, save, receipt or qualification.
<!-- check: tests/acceptance/cost-echo.sh :: changed_reference_same_count_redelivers -->
<!-- check: tests/acceptance/cost-echo.sh :: default_mode_conserves_references_reuse_and_rerun -->
<!-- check: tests/acceptance/cost-echo.sh :: cumulative_said_first -->
<!-- check: tests/acceptance/cost-echo.sh :: cumulative_not_repeated_on_accumulation -->
<!-- check: tests/acceptance/cost-echo.sh :: unknown_time_run_redelivers_cumulative -->
<!-- check: tests/acceptance/cost-echo.sh :: compaction_redelivers_cumulative -->
<!-- check: tests/acceptance/cost-echo.sh :: silent_runs_still_counted -->

The totals reuse the experience export's steps (`experience::trajectory`).
The live session projection resolves only native references observed in that
session through the existing receipt resolver; it does not copy native events
into the host log or sweep other sessions/tasks into a second ledger. Direct
MCP execution without a host hook still records native facts, but does not
thereby produce this host feedback. Exact milliseconds and unclassified-command
counters are local live-session projection fields; the experience export format
and its recognized-verification cost fields are unchanged.
<!-- check: tests/acceptance/cost-echo.sh :: bash_mcp_shared_total -->
<!-- check: tests/acceptance/cost-echo.sh :: unobserved_sources_not_swept -->

A missing or negative host duration is unknown, never estimated or subtracted.
Subtotals explicitly say **known subtotal** and give counts of unknown-duration
runs/commands and unresolved verification observations. Unknown is not zero;
these projections cannot stand in for full testing time when comparing runs.
Commands never recorded by the host cannot be reconstructed by this projection.
<!-- check: tests/acceptance/cost-echo.sh :: unreported_time -->
<!-- check: tests/acceptance/cost-echo.sh :: unreported_not_counted -->

Wrong task/[world](verification-events-v1.md#world) bindings, altered receipts or missing original facts do not
contribute asserted execution time. The existing reference/attribution refusal
remains visible; cost display cannot grant verification or completion authority.
<!-- check: tests/acceptance/cost-echo.sh :: ('altered-cost', altered, a) -->
<!-- check: tests/acceptance/cost-echo.sh :: ('wrong-work-cost', first_reply, b) -->
<!-- check: tests/acceptance/cost-echo.sh :: missing_source_unknown -->

Each referenced native execution is counted once per observing host session.
Hook retries and repeated references do not add execution time; a cache reuse
says `Reused verification; no new test execution.` A genuine fresh execution,
including a failed one, is counted separately. These local totals are not a
cross-session/global billing total.
<!-- check: tests/acceptance/cost-echo.sh :: native_duplicate_cost_once -->
<!-- check: tests/acceptance/cost-echo.sh :: reuse_no_new_execution -->
<!-- check: tests/acceptance/cost-echo.sh :: genuine_rerun_counted -->
<!-- check: tests/acceptance/cost-echo.sh :: mcp_failed_cost -->

Unclassified commands get a short current-command sentence without reading the
whole session for cost feedback; reads and edits without a command remain
silent. A complete command is recorded but not said, quick or slow, whether it
passed or failed (its duration and failure are already in the tool result); a
partial or unreported time is said. Missing, partial and failed command
observations retain their time semantics in the record. Zero counts are left out of the sentences;
non-zero unknown or unresolved counts are always said. Subsequent cumulative
verification feedback includes these earlier facts. Historical reference failures can therefore be diagnosed on a later
cumulative query, while current reference/attribution checks still run before
recording, including with cost feedback disabled.
<!-- check: tests/acceptance/cost-echo.sh :: unclassified_command_echo -->
<!-- check: tests/acceptance/cost-echo.sh :: unclassified_slow_complete_silent -->
<!-- check: tests/acceptance/cost-echo.sh :: unclassified_cost_conserved -->
<!-- check: tests/acceptance/cost-echo.sh :: unclassified_display_preserves_state -->
<!-- check: tests/acceptance/cost-echo.sh :: ordinary_current_only -->
<!-- check: tests/acceptance/cost-echo.sh :: ordinary_partial_visible_quick_failure_recorded_silently -->
<!-- check: tests/acceptance/cost-echo.sh :: ordinary_budget_shown -->

The ordinary save reminder comes first when due. With serial hooks and readable,
writable advisory state, five recognized Bash verification boundaries produce
five automatic fact saves and one reminder when those saves succeed. The reminder
starts at boundary 2 if its auto-save succeeds, otherwise at the next successful
auto-save. An observed successful agent
save resets the interval; a refused save or changed automatic capsule does not.
The marker shares the existing workspace/session/task scope. A missing marker
means not yet reminded; unavailable state retains diagnostics and may repeat a
reminder. There is no concurrent exactly-once guarantee. Direct MCP verification
observations do not acquire this Bash-only reminder or auto-save policy.
<!-- check: tests/acceptance/cost-echo.sh :: five_verifications_one_reminder -->
<!-- check: tests/acceptance/cost-echo.sh :: five_auto_saves_preserved -->
<!-- check: tests/acceptance/cost-echo.sh :: failed_save_does_not_reset_reminder -->
<!-- check: tests/acceptance/cost-echo.sh :: real_save_resets_reminder -->
<!-- check: tests/acceptance/cost-echo.sh :: reminder_task_session_isolation -->
<!-- check: tests/acceptance/cost-echo.sh :: native_observations_do_not_nudge -->

Reminder suppression does not discharge a save obligation. The Stop and
PreCompact policies remain: at most one Stop refusal per scope, automatic fact
saving before compaction, and durable fields/evidence available through a new
connection. Stop holds the turn only when the scope has no agent save yet or the
workspace changed since the agent's last save (head or uncommitted-change
fingerprint against the basis that save recorded); otherwise the tool saves the
facts of the calls since and lets the turn end. No reminder marker grants
completion or recovery authority.
<!-- check: tests/acceptance/cost-echo.sh :: unchanged_since_save_stop_does_not_hold -->
<!-- check: tests/acceptance/cost-echo.sh :: edited_since_save_stops_once -->
<!-- check: tests/acceptance/cost-echo.sh :: saved_stop_silent -->
<!-- check: tests/acceptance/cost-echo.sh :: compaction_save_preserved -->
<!-- check: tests/acceptance/cost-echo.sh :: new_connection_preserves_four_fields -->

The sentence's size in tokens and any testing-time benefit are not measured
here; this contract sets no token limit and claims no savings.
<!-- waiver: An empirical comparison is still owed; this is not a claim of measured savings. -->

`CORD_PLG_COST_ECHO=always` repeats the cumulative view on every recognized
verification, for cumulative-view diagnostics. Ordinary commands and budget
notices each follow their usual rules. It does not reproduce an earlier
version's presentation. What was last
delivered is display state in the hook state, like the reminder marker, and
changes no record. Budgets use a normalized finite positive value; an observed
removal clears the marker and says the budget is no longer configured, so
restoring the same value is visible again.
<!-- check: tests/acceptance/cost-echo.sh :: always_is_cumulative_diagnostic_only -->
<!-- check: tests/acceptance/cost-echo.sh :: budget_removal_and_restore_visible -->
<!-- check: tests/acceptance/cost-echo.sh :: reuse_no_new_execution -->
<!-- check: tests/acceptance/cost-echo.sh :: cost_switch_only_body -->

`CORD_PLG_COST_ECHO=0` skips the display-only aggregate and formatting as well as
its text. Default/on retains feedback at the granularity above. Recording,
classification, counters, saves, reminders, native receipts and completion
qualification remain the same across the display modes. MCP per-call
duration is available in both modes. Turning the display off removes its
computation as well as its text.
<!-- check: tests/acceptance/cost-echo.sh :: cost_switch_only_body -->
<!-- check: tests/acceptance/cost-echo.sh :: disabled_echo_keeps_cost_facts -->
<!-- check: tests/acceptance/cost-echo.sh :: disabled_echo_skips_projection -->
<!-- check: tests/acceptance/cost-echo.sh :: disabled_echo_keeps_reference_refusal -->

These CLI controls do not prove that a model received or used the sentence.
Whether the sentence reaches the model, and its effect on quality, completion
and total cost, are not established by this contract.
