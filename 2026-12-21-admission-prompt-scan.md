# Admission prompt scan Implementation Plan

**Goal:** Make `invocation_prompt_seq_view` read one binding per earlier prompt, in growing parallel batches, with unchanged results.

**Architecture:** Move the scan into `nats_session_metadata/admission/prompt_scan.rs`. Read `prompt_admission_binding` for each candidate, newest first, in batches of 1, 2, 4, 8, 16, 32; judge results in order; read the invocation's own admission record at most once and reuse it for the root fallback.

**Tech Stack:** Rust, tokio, futures, async-nats 0.53, NATS 2.15.3, cargo-nextest.

**Spec:** `docs/superpowers/specs/2026-12-21-admission-prompt-scan-design.md`

## Global Constraints

- Callers and the function signature don't change.
- Reads stay leader reads (`leader_value`).
- Batch sizes 1, 2, 4, 8, 16, then 32 (`MAX_PARALLEL_BINDING_READS = 32`).
- No issue numbers in code comments. No AI attribution trailers. Never commit `docs/superpowers/`. Never `git stash`. Stage files by name.
- Never `cargo test`; `cargo build --workspace --bins` before nextest.

## Review Focus

1. A read error on a candidate after the first match must not fail the scan.
2. A candidate whose id is the invocation id must match without a read.
3. A binding to X while X's admission record is missing must not match, and the fallback must still find the raw root.

---

### Task 1: Batched binding scan

**Files:**
- Create: `crates/harnx-runtime/src/nats_session_metadata/admission/prompt_scan.rs`, `.../admission/prompt_scan_tests.rs`
- Modify: `crates/harnx-runtime/src/nats_session_metadata/admission.rs` (remove the old body, declare the module)

- [ ] **Step 1: Write the broker tests** in `prompt_scan_tests.rs`:
  - `newest_prompt_bound_to_the_invocation_wins`: rows p1→A, p2→B, p3→A, p4→C (each with an admission record); scanning for A returns p3's sequence; a row whose id is `A` itself after p4 returns that row's sequence.
  - `a_binding_without_its_admission_record_does_not_count`: p1→A, p2→A with no record for A, and a row with id `A` at sequence 1; returns 1 through the root fallback.
  - `a_newest_match_reads_one_binding`: on 50 prompts with the newest bound to A, the tapped requests are exactly 2 `STREAM.MSG.GET.KV_harnx_sessions`.
  - `a_scan_with_no_match_reads_each_binding_once_in_parallel`: 200 prompts bound to other invocations with records; scanning for a fresh X makes 201 MSG.GETs and more than one is in flight at a time.
- [ ] **Step 2:** Run `cargo nextest run -p harnx-runtime -E 'test(/prompt_scan/)'`. Expected: the request-count and parallel tests FAIL.
- [ ] **Step 3:** Implement the scan in `prompt_scan.rs`.
- [ ] **Step 4:** Run `cargo nextest run -p harnx-runtime -E 'test(/prompt_scan|admission|dispatch|steering|fixed_admission/)'`. Expected: all pass.
- [ ] **Step 5:** Full pipeline, changeset, commit `perf(admission): read prompt bindings in parallel batches`.

### Task 2: Measure (controller)

- [ ] Rebuild release with the baseline flags and re-run t16/t64/t256 × 0/1 ms; compare with the #3596 numbers.

## Decisions and learnings

Written from the conversation, the branch's commits, the independent reviews (Gemini neon, GPT) and the request timelines measured before and after.

### Decisions

- **Fix the admission scan before the worker's repeated log reads.** The developer chose this scope after the agent's measurement showed that the scan, not the worker, was the largest remaining cost. The worker's one-log-view change is deferred to a later PR.
- **Read bindings only, in batches that double from 1 to 32.** Two alternatives were rejected. Storing a lower bound in each admission record would change the stored record format and need every reservation path. Skipping the scan for fresh invocations helps only serve and rests on reasoning about races between steering and the root prompt. The developer approved the agent's proposal.
- **Read the invocation's own admission record once and reuse it for the root fallback.** The equivalence holds because `admission()` refuses a record whose id differs from its key, and bindings are create-only. Accepted behaviour change: a corrupt record of another invocation no longer fails the scan.
- **Judge results in order as they arrive (`FuturesOrdered`), not after the whole batch.** Both independent reviewers raised this: with `join_all`, a match could wait out an older read's 15 s retry budget.
- **Split the measurement harness's `kv_meta_get` label.** The agent decided this: only the `/meta` key keeps the label, and the session bucket's other keys are counted as `kv_session_get`.

### Learnings

- The old label counted every session-bucket get as a "session metadata get". That made the #3591 analysis blame metadata polling. The real cost was 257 serial reads of prompt bindings in serve's admission. Call-stack logging on the leader read, matched to the tap by timestamp, found it.
- `cargo xtask quality` resolves calls by name across the workspace. A helper method named `record` and a `new` constructor on a private struct made the gate flag 17 untouched functions in other files. Renaming them cleared it.
- On the shared machine, end-to-end timings swung 2× under other sessions' load (load average 25–50 on 24 cores). Measuring the scan's own span in the request timeline, with the builds run alternately, gave a stable comparison: at t256 with a 2.5 ms round trip, the scan took 1,110 ms on main and 61 ms on this branch.
