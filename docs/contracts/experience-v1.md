# cord-experience/v1 — verified trajectories with their cost

Status: candidate.
Machine-readable contract: [experience-v1.schema.json](experience-v1.schema.json)
(JSON Schema 2020-12). A record that does not validate is not v1.
<!-- check: tests/acceptance/experience-export.sh :: records_validate_against_v1_schema -->

One JSON object per line, one line per recorded session. Two modes share the
schema:

| Mode | Who writes it | Content |
|---|---|---|
| **local** | `cord-plg memory export --experience`, started by the user | pointers and digests only (see Privacy); `environment` and `content` absent |
| **environment** | the environment runtime (`tests/bench/join.py`) for runs it owns | local fields plus `environment`, `content`, `outcome.external`, `cost.tokens` |

vcord states facts and never scores. `outcome.external` comes from the
environment's own tests; any reward is the consumer's. <!-- check: tests/acceptance/experience-export.sh :: record_shape -->

## Fields (normative; the schema is the source of truth)

- `schema` = `"cord-experience/v1"`; `trajectory_id` = `"tr:"` + 16 hex,
  stable for (session, workspace); `mode` = `local | environment`.
- `source`: `host` (string or null), `workspace` (`"ws:"` + 16 hex or null),
  `started`, `ended` (UTC `YYYY-MM-DDTHH:MM:SSZ` or null), `end_kind`
  (`stopped | killed | compacted | null`).
- `steps[]` in hook record order: `t` (integer seconds since `source.started`,
  or since the first event for a session without a start; may step back by a
  second for overlapping calls), `tool`, `kind`
  (`edit | verification | command | read | other`), optional `files`
  (count), `command` (text with `--with-text`, else `"cmd:"` + 16 hex),
  `exit_code` (integer or null), `output_sha256`, `duration_ms` (integer;
  absent when the host did not report it). Verification steps add
  `verification {outcome: pass|fail, by: cord|grammar, rule}`, `redundant`
  and `possibly_redundant` (booleans).
- `outcome`: `verifications` (count), `final_verification`
  (`pass | fail | none`: the last step classified as a verification — **not**
  task success), `fail_to_pass` (boolean), `external` (null in local mode).
- `cost` (all integers or null except where noted): `wall_s` (`ended −
  started`, or the last step's `t`; includes verification time),
  `tool_calls`, `verification_runs`, `verification_time_s` (number, one
  decimal), `redundant_verifications` and `redundant_time_s` (lower bound),
  `possibly_redundant_verifications` and `possibly_redundant_time_s` (upper
  bound), `tokens` (null in local mode).
- `provenance`: `exporter`, `rules_sha256` (the verifier grammar the hooks
  used), `redaction` (`default | with-text`), `exported`.

Verification time is aggregated as exact integer milliseconds before its
one-decimal second display (nearest 100 ms, with 50 ms ties up). Session
partitioning does not change task totals; never sum rounded session displays.
Partial/unknown times remain separate from complete subtotals. Integer
subtotal overflow is an error, not a wrapped or saturated cost.
<!-- check: tests/acceptance/task-report.sh -->
<!-- check: tests/acceptance/environment-experience.py -->

### Environment mode adds

- `environment`: `batch`, `run`, `task` (stable task id), `round` (string or
  null when the session maps to no round — a sub-agent or a set-aside start),
  `arm`, `settings` (object: the run's switches, e.g.
  `{"CORD_PLG_VERIFY_TIERS":"1"}`), `model` (string, or null unless the round used exactly
  one model), `start_state`
  (`"tree:"` + git tree hash of the workspace when the round began, or null
  when the run did not record it).
- `content`: `prompt` (the round's instruction text), `transcript`
  (path of the agent transcript inside the run directory), `final_diff`
  (the round's diff from its start to its end snapshot; prompt, transcript
  and diff are null when the session does not join exactly one round).
- `outcome.external`: `tests_passed`, `tests_total` (integers), `reward`
  (`1` when every test passed, else `0` — the task's own rule, kept as
  given), `agent_timed_out` (boolean).
- `cost.tokens`: `{input, output, cache_read, cache_creation}` — integers,
  reported by the model API for the round, cache counts not included in
  `input`. `cost.agent_wall_s`: the round's agent time in seconds.

## Pairing

Two trajectories are comparable for a preference pair only when they share
`environment.task`, `environment.round` and a non-null equal
`environment.start_state`. Without a start state, rounds after the first
start from different code in different runs; pair them only as a weaker,
labelled signal.

## Privacy

Local mode redacts by default: workspaces become `ws:` + 16 hex and commands
`cmd:` + 16 hex of their SHA-256, files are counted, not named, and no output
or field text is exported. `--with-text` keeps command text; output text is
never exported. Environment mode carries prompts and transcripts of runs the
environment runtime owns; it is never produced from a user's prefix (the
product's exporter writes `mode: local` only). <!-- check: tests/acceptance/experience-export.sh :: record_shape -->
