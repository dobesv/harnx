# Attach speed round: fewer serial requests before the first snapshot

Issue: https://github.com/dobesv/harnx/issues/3534. Follows PR #3573 (forward
log reads). Branch `dobesv/attach-speed-round`, from main `17b98a84d`.

## Intent

After #3573, an idle Web UI attach of a 1,283-entry cohort session takes about
499 ms to its first snapshot at a 2.4 ms round trip. The developer chose a
speed round that helps every session before deciding on the compaction index
(PR 2 of the original spec), which would save only about 100 ms because the
turn-state scan keeps reading the whole log. Success: time to first snapshot
roughly halves in the harness, with the same snapshot content, and staging
feels faster once released.

## Where the time goes (measured, then traced to code)

From `ocrfix/after3/idle-t256-w512-d1` (the #3573 build), 80 non-pull requests,
75 of them before the snapshot:

- **8 new NATS connections per attach** (about 81 ms of pauses with nothing in
  flight). `Config::resolve_nats_connection` opens a fresh client on every call
  and reloads the platform trust store each time
  (`harnx-runtime/src/config/nats_split.rs:335-386`,
  `harnx-nats-common/src/connect.rs:262-271, 447-448`). Callers on the attach
  path: `local_observer/load.rs:29`, `session_access.rs:153`,
  `session_actor/cancellation.rs:129`, `nats_session.rs:923`,
  `ag_ui_remote_follow.rs:223`. Staging pods connect in plaintext
  (an in-cluster `nats://` URL with token auth; TLS
  ends at the ALB for outside clients), but a plaintext connect still builds
  an optional TLS config and so reloads the trust store
  (`connect.rs:319-341`). The harness measured about 3.7 ms per connect at
  zero delay, mostly that CPU work, plus a couple of round trips for the
  handshake.
- **Activation recovery before the Subscribe reply** (`history.rs:55` →
  `cancellation.rs:195-217`): 19 requests, 2 connects and 2 prompt-config
  builds on an idle session whose result is only logged.
- **Remote-follow `prepare`** (`ag_ui_remote_follow.rs:219-261`): reloads the
  observer (20 requests, 4 connects), then returns `None` for an idle session.
- **The context-token pass runs before the snapshot** (`ag_ui_local.rs:108-111`)
  but its result is used only by controls written after it
  (`snapshot_source/controls.rs:72`): about 80 ms.
- **Back-to-back metadata validates with no entry read between them**: about 8
  before the snapshot once the two items above are gone.
- **64-entry pulls**: each pass costs one round trip per 64 entries. The same
  constant sets the read-through gap rule in `observer_replay/reader.rs:245`,
  which is why raising it alone slowed wide-entry sessions in #3573.

## Approaches

1. **Targeted cuts on the attach path (chosen).** Remove the serial work above
   without changing what is computed: reuse clients, skip work whose result is
   discarded, reorder one pass, raise the pull size. Each item is small and
   measurable on its own.
2. **Compaction index first (PR 2).** Larger change; saves about 100 ms on the
   test session. Deferred by the developer until staging numbers are in.
3. **A shared long-lived consumer per session actor.** Removes per-pass
   consumer setup, but adds broker state per actor and doesn't touch the
   connects or recovery. Not now.

## Design

1. **One NATS client per cluster in serve.** Cache the connected client per
   cluster key (and resolved server) in serve, and hand it to every attach-path
   caller instead of connecting again: `serve_nats_jetstream`, the read-only
   metadata open in `session_access`, `LocalObserver` loads, and the control
   session opened for recovery. async-nats clients reconnect on their own.
   A client that has failed closed is replaced on the next call. Keep the
   trust-store load once per process for any remaining connects.
2. **Recovery only when there is something to recover.** Decide from the plan
   the actor just refreshed (its activation state) and the `admission_head`
   read; open the control session only when recovery would act. When it acts,
   it still runs before the reply, still captures a fresh cut, and still
   appends only through the pinned observer's fenced append, exactly as now.
3. **Remote-follow `prepare` reuses the subscription's observer.** Keep the
   fresh cut and `SessionObserver::attach` (they catch a prompt admitted
   between Subscribe and here). When the fresh cut's upper bound equals the
   subscription observer's, reuse that observer instead of `load_cut`, so an
   idle attach does no second load.
4. **Context tokens after the snapshot.** Compute context usage after the
   snapshot rows are written, where the controls that use it are written.
5. **Pull size separate from the read-through rule.** A new constant sets the
   messages per pull (512); the byte cap stays 1 MiB, so the per-read memory
   bound is unchanged. The read-through gap rule keeps 64 under its own name.
6. **Drop redundant validates and overlap independent reads.** Skip a
   metadata validate when no entry was read since the last one; keep the
   validate after the last read before data goes out. Run the best-effort lease
   samples and attention repair concurrently with the cut capture and layout.
7. **One pull in flight: measure, keep only if it pays.** Prefetch the next
   pull while the held batch is handed out. It doubles the per-read bound to
   2 MiB, so it ships only if the wide-entry cells (64 and 256 KiB) improve
   clearly.

## Constraints

- No change to snapshot content or generated IDs: `content_sha256` must match
  the #3573 build for every harness cell.
- Appends stay fenced; recovery's fresh-cut decision when it acts is unchanged.
- A session deleted and recreated mid-attach may fail that attach or show stale
  data until reload; nothing cached may keep serving the old incarnation (the
  developer's rule from #3573).
- Memory bounds from #3251/#3573 hold (one batch of at most 1 MiB per read,
  unless item 7 ships with its documented 2 MiB).
- Don't run nextest without `cargo build --workspace --bins` first; never
  `cargo test`.

## Acceptance

- Harness, `--mode idle --width 512`, 1 ms one-way delay: `ready_ms` for 256
  turns drops from about 499 ms to about 250 ms or less, and the fixed
  (non-pull) requests before the snapshot drop from 75 to about 30 or fewer.
  Request counts pinned by `--max-api-requests` in the documented runs.
- Same `content_sha256` as the #3573 build in every cell; wide-entry memory no
  worse.
- Results recorded in `docs/development/attach-request-results.md`.

## Left to the builder

- Where the client cache lives (serve state vs a runtime helper) and how it is
  keyed for managed-local brokers.
- The exact condition under which recovery acts, taken from
  `cancellation.rs` and `observed/recovery.rs` as they are.
- Run the harness at `RUST_LOG=info` for timing; debug logging serializes
  every record and inflates pass times.
