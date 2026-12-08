# vcord — Active Memory / Active Focus

[中文说明](README.zh-CN.md)

vcord's goal is to let an agent hold the whole goal, structure, relations and
boundaries of its task while it works. When the agent decides, vcord supplies
the goal, basis and experience currently in force; it keeps actions serving the
whole goal, pushes for correction when the work drifts, and shows the real
cost. Resuming across sessions is only one of the cases it covers. This goal is
open: tell us in Issues where vcord falls short of it, or help move it forward.

vcord keeps a coding agent's current goal, requirements, boundaries, open
obligations and evidence outside the model's context window. It hands them
back at the points where the agent decides, checks claims of "done" against
recorded verification, and shows what each check cost.

When a new window opens, the agent can read back the saved goal, boundaries
and next step; you can see which checks ran, how long they took, and what is
still open.

vcord runs locally as one native program. Agents reach it through host hooks,
three MCP tools, or the command line.

## The problem

Coding agents on long tasks repeat a few patterns:

| Pattern | What it looks like | What vcord does |
|---|---|---|
| Correct at any cost | The full test suite runs again and again until the session times out | After each recorded run, the agent is told how long it took; a check whose inputs did not change can be reused instead of rerun |
| "Done" without evidence | "Fixed, tests pass", with no run on record | `verify` runs the check and records command, exit code, output and the task it belongs to; obligations close with evidence |
| Forgetting | After compaction, a new window or another agent, an earlier boundary is gone | State lives outside the window and comes back at session start, including after compaction |
| Locally right, globally off | Every step is right; the work has drifted from the goal | Goal and boundaries are an explicit, versioned structure; edits that cross a boundary are stopped before they happen (Claude Code) |
| Starting over | Each session re-learns the project and asks again what the user already said | A stable task id and an immutable snapshot to continue from |

Instructions alone rarely change these habits; an agent told to "run the full
suite once at the end" may still run it ten times. vcord changes what the agent
sees and what it can do instead.

## How it works

- **State outside the window.** Each save writes an immutable snapshot (a
  *capsule*, named by its SHA-256) next to an append-only event log. The
  current task is a checked pointer to the latest capsule; indexes, the first
  screen and reports are rebuilt from the same records.
  [Session contract](docs/contracts/session-v1.md) ·
  [checkpoint format](docs/contracts/workspace-checkpoint-v3-classified-expiry.md)
- **A first screen with a budget.** At session start the agent gets the goal,
  next step, boundaries, open obligations and constraints within a byte
  budget. Anything left out is named, with the exact command or tool call that
  reads it. [MCP server contract](docs/contracts/mcp-server-v0.md)
- **The user's words are the authority.** Requirements and boundaries come
  from what the user said, with the quote kept. What the agent infers stays a
  proposal until the user confirms it; an agent cannot lift a boundary on its
  own. [Task structure](docs/contracts/task-structure-v0.md)
- **Recorded verification.** `verify` runs a declared check and keeps the
  command, exit code, output tail, time span and task. Results are bound to
  the code they ran against (Git commit and uncommitted changes).
  [Verification events](docs/contracts/verification-events-v1.md) ·
  [local verification](docs/contracts/local-verification-v1.md)
- **Visible cost.** After a recorded command the agent sees its duration, and
  the session total when that view changes. Cost is stated, never used to
  block. [Cost echo](docs/contracts/cost-echo-v0.md)
- **Reports at delivery.** `vcord memory report` states what the work
  verified, what is open, and what it cost.
  [Task report](docs/contracts/task-report-v0.md)

Choose report labels with `vcord config report-language en`, `zh`, or `auto`.
The default, `auto`, follows the latest conversation instruction and uses English
in the terminal. Use `vcord --lang zh memory report` for a single terminal
report. Task names, progress and quoted evidence keep their original wording.


## Hosts and entry points

The installer wires the hosts it finds. Each part (instructions, hooks, MCP)
is configured and reported on its own.

| Host event | What vcord does | Claude Code | Codex |
|---|---|---|---|
| Session start | Gives the first screen | yes | yes |
| User prompt | Records the user's words; delivers the task structure when it changed | yes | yes |
| Before a tool | Stops an edit tool that would cross a boundary | yes | no |
| After a tool | Records the action, recognises verification, echoes cost | yes | yes |
| Before compaction | Saves a continuation point | yes | yes |
| Message display | Expands a `Cord report:` line into the delivery report | yes | no |
| Stop | Reminds the agent to save when work is unsaved | yes | yes |

The table lists the events this version of vcord configures. Before use,
check that your host has hooks enabled and trusts them.

MCP tools, for any MCP host: `memory_start` (read the current state),
`memory_save` (send only what changed; the rest is inherited) and `verify`.
The command line reads and writes the same state: `vcord start --agent`,
`vcord memory save`, `vcord memory details`, `vcord memory report` and more
(`vcord --help`).

## Install

The public installer uses the first nonempty value of `LC_ALL`, `LC_MESSAGES`, and `LANG`. Chinese locales use Chinese. Other or missing locales use English, including when macOS Terminal does not set locale variables. To save a preference, run `sh install.sh TAG --lang en` or `--lang zh` with your release tag. Upgrades keep the saved choice. For one command, use `vcord --lang en doctor`.

Requirements: macOS on Intel or Apple Silicon (a Rosetta terminal is
detected), Python 3 for installation and management, and Git for Git
workspaces. Normal use needs no Rust toolchain.

Until the first release is available, [build and install from source](#build-from-source).

For a published version, pick a release on the [releases page](https://github.com/fosenai-org/vcord/releases)
and run its install command, which has this form with `TAG` replaced by the
release's version:

```text
curl -fsSL https://github.com/fosenai-org/vcord/releases/download/TAG/install.sh | sh -s -- TAG
```

The installer picks the package for your Mac and checks its digest, its file
list and both native binaries before it runs anything; if a check fails it
stops without touching an existing install. A new install goes to `~/.vcord`;
an existing `~/.cord-plg` install stays where it is. `cord-plg` remains a
compatible name for the same command.

```sh
vcord status
vcord doctor
```

Running the installer over an install it owns upgrades it in place: task state
(checkpoints, sessions, ledger) is carried over and the previous files are kept
in a backup next to the install. An install it does not own is refused.

**Uninstall.** `vcord uninstall` removes the whole install directory,
including all task state, and the host entries the installer wrote. Copy the
install directory somewhere else first if you want to keep the state.

Details, including what each check does and does not establish:
[installation guide](docs/standalone-install.md) (Chinese) and
[distribution](docs/distribution.md).

### Build from source

```sh
scripts/make-private-pack.sh --out ../vcord-pack
../vcord-pack/install
```

`--out` must name a directory that does not exist yet. The pack's installer
chooses the install directory the same way as above. The build needs Python 3 and Rust 1.95.0, and runs offline from `Cargo.lock`
once the dependencies are fetched; see [distribution](docs/distribution.md).
To run the public checks on a copy of this source, see
[public source](docs/public-source.md).

## Terms

| Term | Meaning |
|---|---|
| capsule | An immutable snapshot of the task: goal, constraints, open obligations, evidence, next step. Named by its SHA-256 and linked to the one before it |
| basis | The state a result was observed on: Git commit, uncommitted changes, or dataset digest |
| open obligation | Something the task still owes. It is never dropped silently; closing it needs evidence |
| boundary | A limit the user set, such as "do not change tests/". Only the user's own words can lift it |
| first screen | What the agent reads at session start, within a byte budget; what does not fit is named with a way to read it |
| `verify` | A check run by vcord and kept on record, so "tests pass" points at an actual run |

## Known limitations

- **Effect is not established.** The mechanisms above constrain the declared
  path; they do not stop every wrong choice or arbitrary shell command inside a
  host. We have compared results with and without vcord in limited settings.
  The evidence so far is not enough to say that it generally reduces
  forgetting, wrong completion claims or total cost.
- **Shell writes are observed, not blocked.** Boundaries stop edit tools before
  the edit; a file written through a shell command is recorded afterwards.
  Codex has no pre-edit hook, so nothing is stopped there before the edit.
- **First screens can differ between entries.** For the same saved point, the
  command line and hook may show different obligations from the MCP screen.
  Each screen shows or names every obligation; to see them all, read what the
  current entry's `Omitted` notice names.
- **`memory stats` counts; it does not measure savings.** It reports sessions,
  first-screen size, validity and closures. Time or tokens saved need paired
  runs with and without vcord.
- **macOS packages only.** The one-line installer serves macOS. Other systems
  can build from source; release checks do not cover them.

## License

Apache License 2.0; see [LICENSE](LICENSE) and [NOTICE](NOTICE).
Third-party components keep their own licenses, listed in
[THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt).
