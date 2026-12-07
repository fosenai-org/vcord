# Prompt source v1

Every consumer of a recorded prompt reads its source from one rule set,
`prompt-source/v1` (`rust/src/prompt_source.rs`). The rule looks at the stored
text only. A host hands vcord a single prompt string, and a wrapper tag in it
shows what the text looks like, not who wrote it: the same bytes can be a host
injection or something the user pasted. vcord therefore never strips a wrapper
to treat the rest as the user's words, and the stored event is not rewritten;
older records are classified when read.
<!-- check: tests/acceptance/prompt-source.sh -->

| Class | Rule | Instruction | Authorizes |
|---|---|---|---|
| `user` | no known wrapper anywhere | yes | yes, when the stored text is complete |
| `unknown` | a known wrapper (`<system-reminder>`, `<side-sessions-event>`, `<pasted_content`, `<cross-session-message`, `<task-notification>`, `<agent-message`) appears inside | yes | no |
| `host_notification` | recorded as a host notification, or the text starts with `<task-notification>` | no | no |
| `cross_session` | the text starts with `<cross-session-message` or `<agent-message` | no | no |
<!-- check: tests/acceptance/prompt-source.sh -->

A stored record is complete only when it is not truncated and its recorded
digest is the digest of its stored text; a missing, malformed or mismatching
digest never authorizes. Only complete `user` text grants anything: it sets an
accepted relation, revokes or lifts one, and confirms a project version.
Text of unknown source is material. Citing it records a proposed relation with
`source.kind = material`; a proposed boundary does not block, and the agent may
withdraw that proposal. A revoke or lift cited only from material is refused
with `structure_source_not_authorizing`. A confirmation refused on unknown
source says why and points to an entry that records the user's words alone (for
example the terminal), instead of asking the user to type the same line again;
that diagnosis applies only within the proposal's own task scope.
`confirm-project` matches the whole text, byte for byte.
<!-- check: tests/acceptance/prompt-source.sh -->

Every recorded prompt keeps its place in the task's history. A relation whose
source is a record that is no longer an instruction can still be ordered against
a later lift, so a legitimate lift after an upgrade works; that record itself is
no longer quotable.
<!-- check: tests/acceptance/prompt-source.sh -->

Host notifications and other agents' messages are not instructions: they are
not quotable, and the report does not count them as received instructions. The
report states how many instructions were of unknown source and how many host or
agent records it left out, with the rule version. History keeps every recorded
prompt and host notification, verbatim, with its source class and recorded kind.
<!-- check: tests/acceptance/prompt-source.sh -->

Not covered by v1: recovering the user's part of a mixed string. That needs the
host to provide a verifiable boundary (a separate user field); until a host does,
its mixed prompts stay `unknown`. Prompt records are limited to 16 KiB, and a
truncated prompt never authorizes. Classifying a source proves nothing about the
person behind it (see project-context-v1).
<!-- waiver: limits of v1, not behavior; unit tests in rust/src/prompt_source.rs cover truncation; host-provided user fields are not supported yet -->
