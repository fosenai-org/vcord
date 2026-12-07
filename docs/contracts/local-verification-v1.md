# Local verification continuation v1

`verify operation=submit` with a stable `request_id` admits a local command using
existing task, resource, basis and condition checks. It returns a continuation,
not a pass. `continuation.next_call` contains the execution id, workspace and
canonical task identity for `query`; changing the operation to `cancel` requests
cancellation. Full and compact replies retain this locator. Ordinary `wait`
remains synchronous. The local timeout starts at worker verification admission,
including its native preparation; submit and transport latency are
separate. Stateless CI and configured isolated verifier routes keep their
own behavior. Choose submit for work that can outlast a transport wait.
<!-- check: tests/acceptance/local-verification.sh -->

A one-shot native worker calls the existing verifier and process-group owner.
There is no resident service or additional result store. The existing session
journal contains the immutable submission, worker claim, cancellation intent,
and native observation. Same task/workspace/request identity replays; different
request content conflicts. A query never launches work, changes task binding,
or records another execution. A disconnected client does not cancel work.
<!-- check: tests/acceptance/local-verification.sh -->

The worker revalidates the frozen task, basis and conditions before execution.
Completion retains launch attribution even if a new default task is created.
A new unbound connection can query an old result by its explicit locator;
a connection bound to a different task or a different workspace cannot consume
it. Cancellation is an intent, not a terminal result; the existing executor
terminates its own process group and records the actual result. A completion
that wins the race remains a completion, not a retroactive cancellation.
<!-- check: tests/acceptance/local-verification.sh -->

Only a readable native observation establishes an execution result. Corrupt
sources fail explicitly. Control records are checked against their stored
request digest when read; changing a body while retaining its digest is refused.
This is an integrity check, not authentication against a writer who can rewrite
both the journal and its digests. Accepted or claimed work without a result stays
unconfirmed: this may mean it is running or that the worker died. There is no
automatic retry of a claimed command. The accepted-to-spawn crash window can
leave work unstarted; submitting the same request again launches a worker for
work that no worker has claimed and that has no result or recorded failure,
and the claim is still inserted once, so at most one execution runs. A query
never launches one. A failed spawn or detected worker admission error is
recorded as unavailable when the journal remains writable. A spawn failure
describes that launch attempt (`stage:worker_spawn`), not the whole request's
execution outcome: it remains unconfirmed because another concurrent launcher
may still start a worker. Once a claim exists, a spawn-attempt error does not
override `result_unconfirmed`. Old spawn failures carrying `executed:false`
are projected with the same conservative meaning without rewriting their
journal records. A native result still takes precedence over launch errors.
Two connections submitting the same request at once both receive its handle:
a submitter that finds the source being opened waits for the opener under the
session lock (bounded; past the bound it is refused, never a second writer),
and a source nothing was written to yet is opened, not reported as damaged.
A source whose opener stopped after its first event is read from that event.
Anything else already written is read strictly. A read that meets
a concurrent append is still refused for that call and can be repeated.
This protocol does
not promise exactly-once completion. The automation-only native
`verification-worker --session` entry loads the recorded request, atomically
claims it once and never accepts a supplied command.
<!-- check: tests/acceptance/local-verification.sh -->

Worker launch pins the native bytes it observed; a changed executable is
refused. As for direct-native startup on macOS, replacing the executable
between process loading and self-digest reading is not an atomic identity lock.
Host subscription/UI reconnection and ordinary descendants that escape the
executor's process group are outside this contract. Query latency and command
runtime are measured separately; no wall-time threshold proves task success.
<!-- waiver: explicit platform and host limits; real-host acceptance follows isolated formal-entry acceptance -->
