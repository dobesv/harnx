# Reduce attach and follow memory without changing snapshot protocol

Reduce `harnx-serve` memory used when clients open or follow sessions. Stop retaining or cloning complete durable logs and reconstructed transcripts on observer paths. Resolve history with payload-light references, project payloads a settled group at a time, and stream the existing snapshot representation through backpressured HTTP buffers.

## Issue

https://github.com/dobesv/harnx/issues/3251

## Summary and Scope

- **R1 — Reduce peak and retained observer memory.** Migrated initial attach, local/remote follow, compaction refresh, completion, reconnect, and lag recovery avoid loading or retaining the complete log, a replayed full `Session`, a full `HistorySnapshot`, or a serialized full-snapshot string. Wake-up-only `/events` does zero transcript reconstruction.
- **R2 — Keep client-visible behavior.** Preserve one authoritative `MESSAGES_SNAPSHOT`, existing messages, IDs, reasoning and attachment companions, compaction summaries, surfaces, approvals, interactions, usage, handoffs, and prompt-specific terminal outcomes without protocol or UI changes.
- **R3 — Keep durable/live correctness.** Preserve subscribe-before-read, sequence fencing, periodic durable polling, cancellation, incarnation pinning, and committed-state/terminal recovery across attach and refresh races.
- **R4 — Bound application payload buffering and verify savings.** Use bounded read/serialization buffers and a byte/count-accounted remote application FIFO, with backpressure and cancellation. Account separately for O(entry-count) descriptor/control metadata, largest decoded record/tool round, and existing count-bounded broadcast/NATS subscription buffers.

Non-goals: UI work, progressive rendering, new SSE events or durable entry types, persistent materialized views, disk-backed replay, worker execution `Session` changes, or redesigning standalone `session/get`, `session/history`, legacy history GET, or attachment endpoints.

## Architecture Contracts

1. **Read cut and incarnation binding:** Subscribe first, then capture session metadata `created_at`, log identity (legacy stream `created_at` or cohort location + incarnation), and upper bound `H` (physical sequence on legacy streams; entry number on cohort streams). Bracketing metadata + log reads detects delete/recreate (`ObserverIdentityLost`) and retires stale actors.
2. **Payload-light replay plan:** Keep physical raw order and effective logical order separate using `Raw(seq)` and `Replacement(edit_seq, ordinal)` descriptors. Store archive bounds (`ArchiveBounds`) during the single forward discovery scan so `advance` never re-reads pre-compaction archives. Keep replacement payloads and bodies in JetStream and refetch through a 1-entry cache when projecting.
3. **Incremental projection and streamed SSE output:** Project settled message/tool groups and release payloads before moving on. Serialize `MESSAGES_SNAPSHOT`, reasoning, and attachment sidecars incrementally through a byte-bounded fallible `sse_output` writer (`16 KiB` chunks, `32 KiB` queued bound) with chunk-safe event ownership (`LiveStreamGuard` + `serve_shutdown::output`).
4. **Serve-only bounded admission and follow:** `SessionActor` and `ag_ui_remote_follow` use bounded observer queries (`observed` module) for prompt admission, `CompletionPoller`, interrupt tails, and surface/HITL/compaction requests, keeping CLI/TUI/worker APIs unchanged.
5. **Remote intake cutoff and lag recovery:** One arbiter owns advisory intake and terminal selection. On terminal selection, stop intake atomically and freeze the intake ordinal cutoff / physical terminal fence `T`. Bounded FIFO plus single oversized-item admission prevents stalls; durable polling settles outcomes even when advisories or overflow notices are lost.

## Tasks

- [x] **T1:** Payload-free observer attachment and bounded durable cursors (`ad5d03c19`)
- [x] **T2:** Payload-light descriptor replay plan and shared canonical mutations (`bc39b215c`)
- [x] **T3:** Canonical incremental projection and streamed fallible SSE output (`d1524559d`)
- [x] **T4:** Local observer migration, actor state cleanup, and bounded serve admission/follow (`008d648f0`)
- [x] **T5:** Remote follow migration, bounded intake, and paired resource measurements (`cf8599933`)
- [x] **R1–R11:** Whole-branch cycle-1 review fixes and production coverage (`036f2d253`)
- [x] **F1–F4:** Cycle-2 identity retirement, single-pass archive bounds, and coverage (`e8844472a`)
- [x] **G1–G2:** Guard-authorized incarnation binding (`503 INCARNATION_CHANGED`) and surface coverage (`8dd0760ce`)
- [x] **H1:** Resume resubscribe `503` on retired actor and handoff tests (`e1ac72b07`)
- [x] **I1–I2:** Cohort session-log integration with `main` (`24bc5c12c`), `nats-server 2.15.3` alignment, and 29 cohort write-path tests (`78b861e7b`, `f13b39f63`)
- [x] **P1:** Gate `session_routes.rs` observer test re-exports to `cfg(all(test, unix))` to fix Windows unused-import build error (`b873112e3`)

## Decisions and learnings

- **User scope clarifications:** Memory reduction without wire-protocol or UI changes is the goal. Progressive first-render streaming and protocol capability negotiation were explicitly out of scope.
- **Descriptor multi-pass vs disk replay:** Retaining payload-light descriptors in memory and refetching payloads from JetStream avoids building a disk replay subsystem. Metadata/control strings still scale O(entry-count), and the largest decoded record or assembled tool round sets a working-set floor.
- **Single-pass archive bounds:** Recording `ArchiveBounds { compaction_seq, from_seq, earlier_compaction }` during discovery eliminates the second archive-validation pass on `advance` and refresh paths.
- **Generation binding across HTTP guard and actor:** `guard_session_request` attaches `AuthorizedIncarnation(created_at)` to request extensions; `session/get`, `ag_ui::actor_calls::attach_for_run`, and `resume` verify the attached actor's incarnation and fail closed with HTTP `503` instead of leaking cross-owner state after delete/recreate.
- **Tail-only observed cancellation:** Session-wide cancel captures metadata pin, reads only the retained tail, and folds bounded newer suffixes after append conflicts to stay within the two-second stop budget even on long or damaged histories.
- **Cohort log integration:** `ObserverIdentity` tracks `ObservedLog::{Legacy, Cohort}` and `cohort::tail` entry-number bounds while gating reads with per-page incarnation checks; observed writes use fenced entry numbers. Follow-up before cohort creation is enabled in production: enforce pinned-incarnation `Appended::Moved` rejection on observed writers and switch `/events` ticker to `refresh_identity` for cohort logs.
- **Windows test-reexport gating:** `session_routes.rs` test re-exports (`attach_agent_session`, `session_observer_updates`) are only used by `#[cfg(unix)]` tests in `session_actor_nats_tests.rs`, so gating them under `#[cfg(all(test, unix))]` resolves Windows `x86_64-pc-windows-gnu` unused-import failures while keeping Linux/macOS test coverage unchanged.
- **Paired resource measurements (legacy layout, `nats-server 2.15.3`):** On 16-turn / 256 KiB payload fixtures with 4 stalled followers:
  - Remote retained heap: `83.27 -> 8.45 MiB`; RSS: `437.36 -> 88.93 MiB`
  - Local retained heap: `93.24 -> 8.59 MiB`; RSS: `433.51 -> 85.75 MiB`
  - Wake `/events` retained heap: `55.32 -> 2.79 MiB`; transcript GETs: `332 -> 0`
  - 64-turn attach peak heap: remote `381.57 -> 12.22 MiB`, local `838.44 -> 14.45 MiB`
  - Trade-off: extra JetStream GETs on attach, compaction, and completion (not a throughput fix).
- **Testing & NATS 2.15.3:** Workspace checks pass against `nats-server 2.15.3` (`11,146/11,146` workspace nextest at `78b861e7b`, `3,635` `harnx-runtime` nextest at `f13b39f63`, `850` `harnx-serve` nextest and `x86_64-pc-windows-gnu` workspace check at `b873112e3`, `fmt`, `clippy -D warnings`, `xtask quality`, `check_changesets.py`). `spawn_test_nats_honors_binary_override_and_preserves_guards` was updated so decoy `nats-server` runs without stripping `PATH` needed by shims such as `asdf`.
