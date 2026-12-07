# Plan: the durable task model and a Rust SDK (November 2026)

Asked by the owner (2026-11-14): a Rust SDK for building harnesses that are
not the TUI, modelled on upstream's `packages/durable` (pi-durable). Tracked
in #210.

**Status: done (2026-11-27).** All nine slices are implemented in
`crates/noel-durable`, with upstream-generated fixtures in
`tests/fixtures/ts-parity/durable-*.json`. The journal remains the storage
model, as decided below.

## Why Durable is the model

Durable is a headless engine. It owns storage, conversations, runs, tools
and recovery, and draws nothing. Every front end is a host on top of it:
upstream's examples include print mode (`17-print`), JSON mode (`18-json`),
a coding agent (`25-coding-agent`), a Cloudflare Durable Object (README,
"Sleeping and Waking Up") and Chord objects (`35`-`37`). A program opens a
Harness on storage, submits input to conversations, waits for or watches
the result, and gets the same work back after a crash by opening the same
storage again.

noel already works this way inside: `SessionController` is the one driver
(`docs/spec.md:38`), and RPC mode and the server's workers are two hosts of
it (`crates/noel-core/src/controller.rs:47`). The TUI is a client of the
server. A program cannot be a third host today, and the host has no task
model to program against.

## Where noel stands

Already Durable's (phases 5 and 6 of `docs/roadmap.md`):

- The journal: a record is stored before it is shown; recovery of a torn
  tail, partial output and compaction checkpoints; `JournalStorage` with
  `JsonlFile` and `MemoryJournal` (`crates/noel-core/src/storage.rs`).
- Submissions: `requestId` dedup, steer and follow-up, `continue`,
  `whenIdle: "reject"`, abort, withdraw, resume.
- Run-end rules: `runFailure` reasons, an interrupted request charged to
  `retry`, `restartLimit` counted in the journal, `turn_limit`.
- History ids that survive compaction, the windowed view, `pi.live` v3.
- Replay-safe tools, subagents, the server resuming runs, `noel-client`.

Missing, the part `docs/durable-1.5-audit.md:296-312` set aside as "wait":

| Durable | noel |
|---|---|
| `defineTask`: phases, a checkpoint per phase, recovery | turns and tools only |
| `sleepUntil`, `wake` and `onWake`, an injectable clock (`now`, `setTimer`) | none |
| `defineSignal`, `harness.signal()`, `readSignal` | none |
| Tools that park (`{ sleep }`, `{ wait }`), `api.memo`, `cancel`, `beforeTool` gates that park | none |
| Child tasks, `failFast` / `allSettled` / `any`, bottom-up abort | subagents, not owned tasks |
| `defineDoc`: your own documents in the same commit as entries | none |
| Task graph, `afterRun` tasks, observers and `observeCommits`, `readOnly` | none |
| One Harness holding many conversations, embedded in a program | one session per controller |

And for embedding:

- Provider resolution is `pub(crate)` in the CLI
  (`crates/noel-cli/src/provider.rs:101`); the ssh workspace opener is in
  `crates/noel-cli/src/workspace.rs`.
- `create_provider` refuses a model without a credential unless it is faux
  (`crates/noel-providers/src/lib.rs:243-249`); a local vLLM often has no key.
- `Host::event` gives a borrowed `Event<'_>`; a program wants owned,
  serialisable events it can send across tasks.
- Tools from a program go through a plugin process (`noel-plugin`); there is
  no in-process Rust tool at the `Runtime` level.

## Decisions

- **The task model is ported.** This reverses the audit's "wait" for it.
- **Durable's names and semantics.** `Harness`, `Conversation`,
  `Submission`, tasks, signals, parks and documents keep Durable's meaning,
  so its spec and examples stay the reference. Differences go in the
  non-parity register.
- **Storage stays a journal.** Tasks, signals and documents become journal
  records over `JournalStorage`, not Durable's table store (audit item 10).
  What Durable's `storage-conformance.ts` checks that applies (atomic
  batches with receipts, refused versus unknown, ids that only grow) is
  ported as a conformance suite for `JournalStorage`.
- **One crate for programs.** `crates/noel-durable` is the public API; it
  wraps `noel-core`, `noel-env`, `noel-providers` and `noel-tools`. The CLI,
  RPC mode and the server become hosts of the same API where that removes
  duplication, not as a goal of their own.
- **Not ported:** `StoreStorage`, IndexedDB, Durable Objects and telemetry
  spans. Recorded in the register.
- **Upstream's tagged unions (`32c71a6d4`, 2026-11-20).** Upstream made
  Durable's unions tagged instead of telling them apart with `in` checks:
  `SignalState` (`{ kind: "value", value }` or `{ kind: "expired" }`), tool
  parks (`{ kind: "sleep" | "wait", ... }`, flat), `onYield` results
  (`{ kind: "tasks", tasks }`), wraps, `CommitResult`, and `submit` became
  `admit`. In Rust the tag is the variant, so `SignalState` is
  `Value { value }` | `Expired`; it also carries the same `kind` on the wire
  (`#[serde(tag = "kind")]`, as `ToolPark` does), because a task records its
  signal states in its result and the `taskSignals` golden asserts that form.
  What a task's memo stores for a key (`pi.signal.<name>/<key>`:
  `{ version, value, consumed? }` or `{ expired: true }`) is a separate shape
  that upstream left as records already hold it, and noel's memos already
  match it, so journals written before the port are read as they were.
- **The SDK needed no park port; the golden generator did.** `ToolPark` was
  written tagged from the first (slice 6, after upstream's change), and
  `admit` is noel's name already. What stayed on the old shapes was
  `scripts/ts-parity/durable-fixture.ts`: its `toolParks` scenario returned
  `{ sleep: { ... } }` (nested, untagged), which upstream reads as a plain
  result, so the tool never parked and the scenario's poll never ended, and
  its `onYield` hook returned `{ tasks }` without `kind`, so the review task
  never ran (`runs: 0`). The goldens stopped being generated from 2026-11-28
  and said nothing. Regenerated at `e00d10b5cc01`, 17 of 19 are byte-identical
  to `841dc6050` apart from the recorded commit; `taskSignals` carries the
  tagged `SignalState`, and `onYield` is `runs: 1` again.

## Goldens

The same mechanism as the other parity fixtures: a script in
`scripts/ts-parity/` runs upstream at `TS_REFERENCE_REF` in the fixture
image and writes JSON to `tests/fixtures/ts-parity/`; a Rust test replays it.

- Each fixture runs upstream's own example or test scenario on the faux
  provider and an injected clock, crashes and restarts included, and records
  what a host can observe: submission outcomes, entries, task states and
  outcomes, signal results, wakes and `pi.live`.
- Goldens record behaviour, not ids or timing: ids are normalised to their
  order of first appearance, times to the fake clock.
- `scripts/ts-parity-drift.sh` covers the new fixtures like the others.

## Slices

Each slice keeps `make check` green (and `make e2e` when it touches the TUI,
the client or the server), is committed on its own, and is done when its
goldens pass.

1. **Embedding host.** `Harness::open(storage, options)`,
   `Conversation::submit` returning a `Submission` with `wait()`, an owned
   event stream, an in-process `Tool` trait, `models` built from a caller's
   `ModelSpec`s (a missing key allowed for OpenAI-compatible endpoints), an
   `env(target)` hook, provider and workspace resolution moved out of
   `noel-cli`. Goldens: `13-chat`, `17-print`, `19-inbox`,
   `33-turn-limit-and-continue`.
   Done when a test outside `noel-cli` runs a session to its answer, survives
   a restart with the same `requestId`, and `rpc_parity.rs` still passes.
2. **A Harness of many conversations.** Create, fork and find conversations
   in one Harness; one scheduler; the journal layout across conversations
   decided and written in `docs/spec.md`; a SQLite `JournalStorage`; the
   conformance suite. Goldens: `05-harness`, `07-harness-conversations`,
   `02-forks`, `harness-conversations`.
3. **Tasks.** `define_task` with phases and checkpoints, owners, recovery
   after a crash, the per-task restart limit. Goldens: `11-tasks`,
   `12-recovery`, `harness-tasks`, `harness-tasks-recovery`,
   `harness-restart-failure`.
4. **Sleep and wake.** Stored sleeps, an injectable clock, `wake()` and
   `on_wake` for hosts that are evicted. Goldens: `harness-sleep`.
5. **Signals.** `define_signal`, `signal()` results, an early signal waking a
   sleep. Goldens: `38-signals`, `39-ask-a-person`, `harness-signals`.
6. **Tools that park.** `{ sleep }` and `{ wait }` parks, `memo`, `cancel`,
   `executeTool` without waiting, parks in `beforeTool` gates. Goldens:
   `40-tool-waits-for-webhook`, `41-tool-polls`, `44-approval-gate`,
   `harness-tool-parks`, `harness-tool-gates`.
7. **Child tasks.** Ownership, `failFast` / `allSettled` / `any`,
   `completing`, bottom-up abort; subagents as owned tasks with `notify`.
   Goldens: `23-child-tasks`, `42-parallel-children`, `43-subagent-waits`,
   `harness-park-children`, `harness-ownership`.
8. **Your own documents.** `define_doc`, commits with entries, deferred
   persistence, `conversation_created`. Goldens: `01-documents`,
   `10-extension-state`, `26-plan-mode`, `session-documents`.
9. **Task graph and observers.** `watch_task_graph`, `inspect`,
   `observe_commits`, `read_only`, `afterRun` / `onYield` / `afterTools`
   tasks. Goldens: `harness-task-graph`, `harness-observers`,
   `harness-read-only`, `32-tests-after-edits`, `45-review-on-yield`,
   `46-after-tools-terminate`.

All slices above are complete. The committed parity scenarios cover the
embedding host, conversations and forks, task recovery, sleep, signals,
suspendable tools, child ownership, documents, graph inspection, commit
observation, read-only opening and all three generation hook points.

### What the goldens cover, and what they do not

The nineteen `durable-*.json` goldens are noel's own scenarios, run through
upstream's Harness at the reference commit; nine name an upstream example
they derive from (`13-chat`, `17-print`, `19-inbox`, `33-turn-limit`,
`01-documents`, `46-after-tools`, and the task, signal and park tests). The
slices above list the upstream examples each was meant to be gated by, and
not all of those examples run as goldens. Regenerated at `e00d10b5cc01`
(2026-12-06) after the generator was fixed to speak the tagged unions,
seventeen of the nineteen are byte-identical to `841dc6050` apart from the
recorded commit: the port is faithful for what they exercise.

Upstream has 47 examples (`packages/durable/test/examples`). What noel's
API covers without a golden of its own, and what it does not cover, as of
that commit:

| Upstream example | noel-durable | Golden |
| --- | --- | --- |
| 00 conversation, 01 documents, 02 forks, 05 harness, 07 handles | ported | `chat`, `documents`, `forks`, `harnessMany` |
| 11 tasks, 12 recovery, 13 chat, 17 print, 19 inbox, 33 turn limit | ported | `tasks`, `taskRecovery`, `chat`, `print`, `inbox`, `turnLimit` |
| 23 child tasks, 38 signals, 40/41 parks, 42 parallel children | ported | `childTasks`, `taskSignals`, `toolParks`, `taskSleep` |
| 32 after-run, 45 on-yield, 46 after-tools | ported | `afterRun`, `onYield`, `afterTools` |
| 20 late join, 31 transcript | view; the server's, not the SDK's | none |
| 24 compaction | `noel-core`'s, not the SDK's | none |
| 26 plan mode | **not in the SDK** (documents exist; the read-only mode and the plan document do not) | none |
| 29 tool override and wraps | **not ported** (`wraps`, the tool/section decoration) | none |
| 44 approval gate | gates exist (`GateDecision::Allow`, `Block`, `Park`, used by the driver); the approvals extension, the thing a host writes, does not | none |
| 21/22 subagents, 43 subagent waits | children exist; the subagent tool and its conversation do not | none |
| 34 submit in commit, 36 views, 37 registry, 35 on the store, 28 sandbox, 30 reload, 09 registry reload | **not ported** (the store, Chord objects, registry reload) | none |
| 06 configuration, 08 context, 10 extension state, 14 system prompt, 16 coding tools, 25 coding agent | partly: `noel-core`'s session provides these outside the SDK | none |

The tagged unions of upstream's `32c71a6d4` are complete in the SDK
(`SignalState`, parks, `admit`); `wraps`, `beforeCompact` and
`CommitResult` are not exposed, so there was nothing to tag. Each row marked
**not ported** is a slice of its own: an API in `crates/noel-durable`, a
scenario in `scripts/ts-parity/durable-fixture.ts` that runs upstream's
example beside it, and a golden.

### Plan mode, scoped

Upstream ships plan mode as an example (`26-plan-mode.ts`), not as API: about
forty lines of product code over four primitives. The user switches a
conversation into a read-only planning mode, the agent writes a plan into
the extension's own document, and switching back restores the full tool set.
What those four primitives are, and what noel-durable has:

1. **A conversation-scoped, rewindable, forkable document.** Upstream's
   `defineDoc` declares three axes: `scope` (`session`, `conversation`,
   `task`), `history` (`latest`, or `rewindable`, whose past states stay
   addressable for as-of reads), and for a conversation document `fork`
   (`asOf`, which keeps the document as it was at the fork entry; `current`;
   `initial`), beside `initial`, `migrate` and `checkpointWhen`. noel's
   `define_doc(name, version)` is a typed key-value store with none of
   them. **`history` is ported** (`DocumentHistory::{Latest, Rewindable}`,
   `define_rewindable_doc`): a rewindable document is read as of the latest
   rewind or undo. The design, from what the engine has:

   - The journal already records every `Documents { writes }` in order, and
     the history (`noel-core/src/history.rs`) is a function of the journal
     whose entry ids survive compaction and undo, since an undo is a `Reset`
     marker and not a deletion. A `Documents` record is not an entry but has
     a definite place between entries. So "the document as of entry N" is
     the writes replayed up to the record that made entry N, and is exact.
   - A **rewindable** document is read as of the rewind's entry: `rewind_to`
     truncates messages and leaves `documents` alone, so after an undo a
     latest-only plan is the newest one beside an older transcript.
     `SessionStore::document_timeline` replays the journal once and gives
     the documents as of the latest `Reset` entry; `Runtime::document_value`
     reads by history, and every read path of the SDK (a tool, a task, a
     harness) carries the document's history to it. Read afresh each time,
     so a live session and a reopened one agree; nothing is counted beside
     the journal that could drift from it.
   - A fork **as of** an entry is the same replay up to that entry, into the
     new conversation. **Ported** (`MultiHarness::fork_at`,
     `SessionStore::state_as_of`): the fork's transcript holds the entries
     through the one it is made at, and each document follows its fork rule
     (`DocFork::{AsOf, Current, Initial}` on the `Document`, by name): the
     value at that entry, the value at the end, or nothing. A document's
     state "at an entry" is the state of the commit containing it (spec 3.7):
     a write after the answer's record is not at the answer, which is why a
     plan is written within its turn, by the tool that submits it. A fork at
     the end is the degenerate case. `Conversation::history()` gives the
     entries with their ids, which a fork names. Fixing this showed that a
     fork kept no document at all: the full-state write a fork starts from
     recorded none. It records them now, and a test forks, reopens and reads
     one back.
   - `latest` and `current`/`initial` are the degenerate cases of the same
     replay (the end, the end, nothing).
   - `checkpointWhen` and `migrate` are not in this slice: noel stores whole
     values, not deltas, so there is no base to checkpoint; `migrate` comes
     with a stored `version`, which `define_doc` has.
2. **A tool that commits to the document and ends the run.** `ToolResult`
   has `output`, `is_error` and `park`; upstream's has `control: { terminate }`
   as well, which is how `submit_plan` stops the turn. **To port.**
3. **A prompt section an extension contributes** (`section("plan_mode", ...)`),
   so the model is told it is in plan mode. **To port.**
4. **Reconfiguring a live conversation's agent** (`root.configure({ extensions:
   { add }, tools })`): swap the tool set, add an extension, and have the
   model see the change as a system-prompt diff (`toolsAdded`,
   `toolsRemoved`). This is the primitive the mode *is*; noel's tools are
   fixed at `Harness::open`. **To port, and the largest of the four.**

Slice 10, in that order: `control` on `ToolResult` (done); document history
and fork semantics (done; a `scope` beyond the conversation is not in the
SDK, which has sessions and conversations only); `section`; and
`configure`, with example 26 as its golden. The todo list a harness shows its
user is this same document with a status per step, read by a client; it
belongs to whichever host renders it, not to the SDK, once these four exist.

## First consumer

A control plane that takes a security request, runs noel sessions in
Codewire VMs against models served by vLLM on RunPod, and must not leak a
GPU pod when it crashes. Starting a pod is a tool that memoizes its
idempotency key, parks until the server is ready and stops the pod in
`cancel` (slice 6); each VM's session is an owned child (slice 7).
