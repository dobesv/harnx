# Overlap Aristarchus specialist passes and judge completed findings earlier

## Summary

Aristarchus reviews wait at four barriers: group specialists, global reviewers, Calliope, then Judges. This plan lets Judges assess finished findings while other specialists still run, then lets Urania, Terpsichore and Calliope read the change early. It first makes votes safe to collect incrementally and builds a kit to compare the schedules. Review depth, specialist selection and voting rules stay unchanged.

## Issue

https://github.com/dobesv/harnx/issues/3814 (complements #3098, which owns review depth)

## Context

### Goals and Non-Goals

Requirements:

- **R1** As each specialist finishes, its findings go to the Judges in bounded batches without waiting for other specialists. Findings from a running specialist are never judged. Batches name note IDs and findings; they never repeat the plan.
- **R2** Urania, Terpsichore and Calliope read the change once scope and revision are known, then run a required final pass over peer notes, including cross-group contracts.
- **R3** A vote counts only for the finding revision the Judge assessed. Changed evidence needs fresh votes from all three Judges.
- **R4** Before synthesis, Aristarchus reconciles roster, note pages, gaps, observed revision, finding revisions and votes. Late and Judge-discovered findings go to all three Judges. Retries never create duplicate findings or votes.
- **R5** At most 8 child calls are live at once, Judges included. Voting rules, single retry and partial-review safeguards stay as they are.
- **R6** Compare sequential and overlapping schedules on the same changes (multi-group integration bug, late blocker, repaired finding, missing vote, clean review), reporting time to first Judge work, median/p90 time to completion, peak concurrency, tokens and extra calls.
- **R7** An overlapping schedule ships only if it finds the same verified blockers with the same material coverage, counts no stale votes and never approves with required work missing.

Examples:

- `nemesis-g1` finishes with a blocker while `opis-g2` runs: all three Judges get Nemesis's finding; nothing from `opis-g2` goes until it settles too.
- A Judge confirms `nemesis-g1-F1` at `rev` 1; Nemesis corrects evidence and sets `rev` 2. Old vote is stale; all three Judges vote again.
- Aeacus fails twice and misses a vote: review is partial, names the gap and can't APPROVE.
- Every specialist publishes empty findings: no Judge starts.

Non-goals: review profiles or fewer Judges (#3098), specialist selection changes, a "wait for any" runtime tool, production validators/schedulers, a user-facing schedule setting, and tests pinning prompt prose.

### Repository Knowledge

Checked at `bd4c78262`. `shared/` means `packages/pantheon/agents/shared/`.

- **Schedule**: `shared/aristarchus.md` Phase 2 runs 2a (group Muses, Laocoön), 2b (Urania, Terpsichore), 2c (Calliope). Phase 3 waits for every specialist note before Judges. Only `packages/pantheon/agents/aristarchus.md` includes this file.
- **Notes**: `shared/review-records.md` (included by 17 agents) defines finding, vote and page formats. Reassessing one finding previously meant rewriting the whole vote chain.
- **Ordering**: `shared/calliope.md` ("You run after the other Muses") is the only specialist prompt depending on order. `shared/terpsichore.md` already works without waiting. Judge cores (`minos.md`, `rhadamanthus.md`, `aeacus.md`) assume no phase order.
- **Waiting**: `crates/harnx-engine/src/tool/interaction.rs` joins parallel waits so they return with the slowest; default 240 s can hide a finished specialist.
- **Workers**: 8 activations per worker (`nats_worker/daemon.rs`). Parallel reviews compete for those slots.
- **Notes API**: `plans_update_note` takes no expected revision, so the format carries its own `rev`.
- **Templates**: conditionals in `shared/*.md` aren't evaluated.
- **History**: #3185 (`03cab39d6`) added phases and cap of 8; #3399 (`e052c1287`) replaced scripts/validators with plan notes. Both choices stay.
- **Parallel work**: #3815 may touch `shared/aristarchus.md`, `shared/pytheas.md`, `review-records.md` and `REVIEW.md`. Check and rebase before each PR.
- **Stale docs**: `docs/agents/prompts.md` ("Evaluating Review Judgment") calls Calliope Phase 2b.
- **Telemetry**: `docs/tracing.md` documents OpenObserve queries; `harnx list sessions --json` gives `parent_session_id`. Sub-agent usage is under its own session.
- **Repo rules**: use `cargo xtask test`, never `cargo test`; don't test prompt prose; eval kit lives in `scripts/` (not `packages/pantheon/`).

### Decisions and Design

**User decision**: full comparison — 3 scenarios × 3 repeats × 3 schedules (27 end-to-end reviews) plus seeded resumes (~9.5–12 h serial if fixtures take 21–26 min). First 18 decide PR 3; PR 4 can be dropped after.

**Planner choices**: cap of 8 covers all live children including Judges; schedules are package versions (baseline = default branch after PR 1); PR 3 keeps specialist order so early judging is measured separately from early reading.

[Flow and timeline diagram](visual-43d48d8e333cf4fd2cedf7a869138c69a57630b9fc09e4984869f56250b08bd7.html): check where Judges overlap specialists, and what happens to a missing or stale vote.

#### D1. Finding revisions and votes

- Finding may carry integer `rev` (absent = 1). Owner adds 1 whenever `path`, `category`, `evidence`, `impact`, `fix` or linked evidence changes (including citation repairs), or after rechecking a finding materially affected by a code change. Changed linked evidence uses a fresh note ID.
- Published findings are never deleted or renumbered. To withdraw one, update `evidence` and raise `rev`; Judges vote `reject`.
- Votes copy the `rev` assessed (absent = 1), so old plans still match.
- `discourse-<judge>` lists newest votes first. To add votes, the Judge copies root `verdicts`, `referrals` (if any) and `next` into a fresh continuation (splitting across several if over 8 KiB), writes extra new pages last-to-first ahead of the copy, and updates the root last so interrupted writes leave earlier votes intact.
- Current vote per finding: first entry in the chain matching both `id` and `rev`; others are history. Repeated votes after retries are harmless.
- Before voting, the Judge checks `rev` against the assignment when one is named. On mismatch it casts no vote and reports the mismatch; Aristarchus queues current `rev`.
- One writer per `discourse-<judge>`: one Judge session with one prompt outstanding. Replacement starts only after prior prompt settles. If root update outcome is unknown, reread root before writing again.
- First batch creates root directly.
- Judge-discovered issues go in `referrals` on any discourse page with `<judge>-R<n>` ID unused in that Judge's whole chain. Aristarchus copies each into `findings-referrals` under that ID, adds it to the roster and sends it to all three Judges. Before synthesis (including after resume), verify roster inclusion and three current votes.
- `review-result` entries keep `rev`.

Rejected: rewriting the whole vote chain per batch, and one root note per batch.

#### D2. Roster

Aristarchus writes `review-roster` before dispatching specialists, listing each expected `findings-<reviewer>` note, and updates it before dispatching added or split assignments. Listed missing notes are coverage gaps after specialists finish. Older plans without a roster use review tasks (plus note listing to catch Judge-created `findings-*` notes).

#### D3. Early judging (PR 3)

- **Eligible findings**: only from specialists whose prompt has settled and whose `findings-<reviewer>` note is valid. Aristarchus checks IDs and repairs unclear evidence before sending.
- **Batches**: up to 25 findings (`note ID`, `finding ID`, `rev`). Every Judge gets every finding; batches needn't match across Judges.
- **One batch per Judge at a time**, one session per Judge. Send immediately when a Judge finishes and eligible findings wait; never send empty batches.
- **Slots**: required specialists first in phase order, then Judge batches. Never cancel running children.
- **Live count**: live from dispatch until wait/status reports settlement. Expired wait leaves child live. Aristarchus tracks count.
- **Lost receipts**: record intent before dispatch, then handle. If handle is missing and unrecoverable from tool results/history, keep slot occupied and don't resend. Once all known handles settle and no other work can start, wait up to 30 more minutes total for unknown ones, then finish partial naming each unknown dispatch as a material gap (even if notes look complete). Findings from unknown specialists stay unjudged. Only case where synthesis may start with a child possibly live.
- **Dispatch/wait**: send without inline wait, observe prompts; mark settled children, dispatch ready specialists, then Judge batches. Wait at most 60 s per round while settlement could unlock work, else 240 s. Overrides `shared/async-delegation.md` in `shared/aristarchus.md` only.
- **Ready to start**: later phase starts once all dependencies settled with a valid note or recorded gap after single retry; uses existing notes and lists missing ones in `gaps`.
- **Independence**: Judges don't read each other's `discourse-*` notes.
- **Retries**: confirm earlier prompt ended and read root before retrying; resend only findings lacking a current vote.
- **Resume**: record session ID, latest prompt ID and assigned batch in each reviewer and Judge task body.

#### D4. Reconciliation (PR 3)

Pytheas records a snapshot in `metadata`/`pr-metadata` at review start (base/head SHAs plus diff/untracked digest for local edits). After specialists settle, before synthesis:

1. Read every roster note and page; record missing notes, skipped scope and gaps.
2. Check cross-group scope concerns; route any Judge referrals to all three Judges.
3. Match every finding's `id`/`rev` to each Judge's current vote; ask once for missing/stale ones, then record remaining gaps.
4. Wait until no child is live; if any child added a finding, referral or `rev`, repeat step 1 for changed records.
5. Have Pytheas compare current change to snapshot; if matching, synthesize.
6. If changed, record new snapshot, update roster before reassigning, raise `rev` on affected findings and repeat step 1. If it moves twice, stop chasing, record unreviewed difference as a gap and finish partial.

Missing first snapshot or final comparison after one retry is a material gap. Synthesis requires no live children (except D3 lost-receipt rule), matching snapshot and three current votes per finding. Material gaps make the result partial, which can never APPROVE.

#### D5. Early reading (PR 4)

- Spare slots (after required specialists and Judge batches) go to early reads for selected Urania, Terpsichore and Calliope assignments. Without spare slots, run one ordinary pass.
- Early read writes `draft-<reviewer>` (not in roster, not coverage, never judged).
- Final pass continues the same session once peers settle (Urania/Terpsichore after 2a; Calliope after 2a and global reviewers), reads peer notes by ID, checks cross-group contracts, drops covered items and writes `findings-<reviewer>`.
- If early read is still running when peers settle, wait for settlement then send final pass as a new prompt taking a normal slot. Keep early reads brief. If session is lost, start fresh from the draft.
- Failed early read isn't retried; reviewer runs its ordinary final pass (with single retry).

#### D6. Comparison

- **Scenarios**: `multi-group-contract` (group contract change breaks another group's consumer), `late-blocker` (group defect + change-wide defect likely found in global pass; note if found before first Judge batch), `clean` (small tested correct change across two groups).
- **Seeded plans** (once per schedule): `missing-vote`, `repaired-finding` (`rev` 2 vs `rev` 1 votes), `late-finding` (one unvoted finding among voted ones).
- **Extra checks** (PR 3 only): `stale-assignment` (assign `rev` 1 when note holds `rev` 2), `exhausted-retry` (failed twice, no third try, partial, no APPROVE), `local-edit` (edit file after first Judge dispatch with HEAD unchanged).
- **Controls**: same harnx binary, models, settings and caller request; only package prompts differ. One review at a time on one worker; pinned in `eval-protocol`. No GitHub remote; local review only.
- **Run order**: PR 2 runs baseline once per scenario. PR 3 alternates new, baseline, new, baseline, new per scenario. PR 4 adds 9 (weaker comparison noted in report).
- **Budget**: 27 end-to-end launches (3 PR 2, 15 PR 3, 9 PR 4) and 12 seeded runs (3 per PR + 3 extra checks in PR 3), counting failures, tracked in an external ledger mirrored in `eval-protocol`. Ask before exceeding.
- **Inconclusive/reporting**: failed, unfinished or missing-telemetry runs stay in report and out of medians; don't replace without approval. Medians/p90 cover complete results only (p90 descriptive at n=9).
- **Quality gate**: every planted blocker confirmed in every overlapping run (evidence checked, not path alone); recorded decision on every gap-flagged APPROVE; material gap + APPROVE fails.
- **Speed**: report median time and token deltas plainly; user decides whether to merge.

## Prerequisites

- PR 1 has none.
- PR 2–4 live runs need provider credentials, `nats-server` on `PATH`, and local OpenObserve/OTLP store per `docs/tracing.md`.
- PRs merge in order from default branch.

## Tasks

### PR 1: Make votes safe to add in batches, with the schedule unchanged

Delivers D1 and D2. Judges still start after all specialists; PR 3 changes that.

- [x] T1 (completed): Add finding revisions, prepended vote pages and an always-present roster
  - Files: `packages/pantheon/agents/shared/review-records.md`, `packages/pantheon/agents/shared/aristarchus.md`, `packages/pantheon/REVIEW.md`, `docs/agents/prompts.md`, `crates/harnx-runtime/tests/it/bash_script_mode/review_scale.rs`, `.changeset/review-vote-revisions.md`
  - Changes: R3 and roster part of R4; keeps immutable continuations. Produces `rev`, `discourse-<judge>` and `review-roster` contracts.
  - Acceptance: scale test adds a second vote batch via real plan tools under 8 KiB, keeps earlier votes readable, selects newest matching `rev`, rejects `rev` 1 vote for `rev` 2 finding, matches absent `rev`, reads mid-update chain intact, splits over-budget copied root, preserves referrals, and removes whole-chain rewrite instructions.

### PR 2: Add the comparison kit

- [ ] T2 (pending): Build the plan checker and seeded cases
  - Depends on: T1
  - Files: `scripts/aristarchus-eval/check_plan.py`, `seeds/`, `test_check_plan.py`, `.github/workflows/ci.yaml`, `.config/affected.toml`
  - Changes: Python 3 stdlib checker enforcing duplicate IDs, missing roster/votes on complete/APPROVE, stale `rev`, invalid rejects, missing referrals/gaps/reviewers/changed-files, malformed/looping pages, and flagging gap-bearing APPROVEs.

- [ ] T3 (pending): Build fixtures, runner and metrics; run the baseline once per scenario
  - Depends on: T2
  - Files: `scripts/aristarchus-eval/scenarios/`, `run.py`, `metrics.py`, `test_metrics.py`, `test_run.py`, `README.md`
  - Changes: temp Git fixture repos, isolated `HARNX_CONFIG_DIR`, seeded plans via `plans_add_plan`/`plans_add_note`, non-model preflight, D6 budget ledger, timing/concurrency/token metrics. Run 3 baselines + 3 seeds into `eval-baseline`.

### PR 3: Start the Judges early

- [ ] T4 (pending): Dispatch Judge batches during specialist work and reconcile before synthesis
  - Depends on: T1, T3
  - Files: `shared/aristarchus.md`, `shared/review-records.md`, `shared/{minos,rhadamanthus,aeacus}.md`, `scripts/aristarchus-eval/{seeds,run.py,tests}`, `docs/agents/prompts.md`, `packages/pantheon/REVIEW.md`, `.changeset/<slug>.md`
  - Changes: R1, R4, R5; D3 batches/slots/lost-receipts, D4 reconciliation snapshot, three extra checks. Run 6 baseline + 9 PR 3 reviews + seeds + extra checks into `eval-early-judging`.

**Checkpoint:** report time/token comparison after PR 3 and ask whether to continue with PR 4.

### PR 4: Start Urania, Terpsichore and Calliope early

- [ ] T5 (pending): Add early reads with required final passes (needs user's checkpoint answer)
  - Depends on: T4 and checkpoint answer
  - Files: `shared/{aristarchus,review-records,calliope,urania,terpsichore}.md`, `docs/agents/prompts.md`, `.changeset/<slug>.md`
  - Changes: R2 within R5; `draft-<reviewer>` early reads + final passes. Run 9 reviews + 3 seeds into `eval-early-reading`.

## Success Criteria

| Requirement | Tasks | Evidence |
|---|---|---|
| R1 | T4 | Session dumps and timing table |
| R2 | T5 | Session dumps and peer-note reads |
| R3 | T1, T2 | Scale test, `repaired-finding` resume |
| R4 | T1, T2, T4 | Checker, `missing-vote` and `late-finding` resumes |
| R5 | T4, T5 | Peak live children; voting rules unchanged |
| R6 | T3, T4, T5 | `eval-*` notes and PR summaries |
| R7 | T2, T4, T5 | Checker and planted-blocker evidence check |

## Decisions and learnings

### User decisions and delegated choices

- Approved full comparison: 3 scenarios × 3 repeats × 3 schedules = 27 end-to-end reviews + seeded resumes (first 18 decide PR 3; last 9 optional via PR 4).
- Limit of 8 covers all live children including Judges; review depth and voting rules unchanged.
- Planner choices: `rev` on findings/votes, prepended vote pages, roster for every review, 25-finding batches, 60 s wait while work can start, package versions as comparison arms, kit in `scripts/aristarchus-eval/`, baseline split across PR 2/3.
- After review: early read settles before final pass is sent; seeded runs rose from 9 to 12 for `stale-assignment`, `exhausted-retry` and `local-edit`.
- User decision after plan review: Judges get findings as each specialist completes, never from a still-running specialist (prompt settled, not just note present).

### Repository research at `bd4c78262`

- Isolated package: `HARNX_CONFIG_DIR` temp dir linking `packages/pantheon`, unset `HARNX_CONFIG_FILE` and `HARNX_NATS_SERVER` (`packages/pantheon/README.md`, `docs/environment-variables.md`). `crates/harnx/src/test_utils/interrupt.rs` also sets `HARNX_DATA_DIR`/`HARNX_STATE_DIR` (data dir isolation unverified). Working dir selects reviewed repo.
- Plans outside session: `harnx call tool plans_add_plan|plans_add_note|plans_list_notes|plans_get_note '<json>' --json` (ownership unverified).
- Sessions: `harnx list sessions --json`, `harnx info session`, `harnx dump session --format json` (JSONL fields unverified).
- Tokens: OpenObserve `chat` spans per `docs/tracing.md`; telemetry env must be set before worker starts.
- Script tests live in `.github/workflows/ci.yaml` next to `scripts/test_check_changesets.py`, excluded from Rust CI there and in `.config/affected.toml`. Precedent: `scripts/observer-memory/`.
- `review_scale.rs` drives real plan note tools without a model and enforces 8 KiB limit.
- #3399/#3400 flagged revision drift, empty notes read as coverage, stale overwrites and duplicate note IDs. #3098 description is partly stale (Highlights now go to Judges; no unchanged-round path).

### T1 record contract (for T2 and later tasks)

Instructions: `packages/pantheon/agents/shared/review-records.md`, routing: `shared/aristarchus.md`, test helpers: `crates/harnx-runtime/tests/it/bash_script_mode/review_scale/votes.rs`.

- **Finding**: `id`, `path`, `category`, `evidence`, `impact`, `fix`, optional int `rev` (absent = 1). Raise `rev` on field/linked-evidence change or material code recheck; never delete/renumber (withdraw in `evidence` + raise `rev`).
- **`discourse-<judge>`**: root `{judge, verdicts, referrals?, next}`, continuations `{verdicts, referrals?, next}`; `verdicts` may be empty.
- **Vote**: `{id, rev?, vote, reason, category?}` (`rev` absent = 1; `vote`: `confirm`|`adjust`|`reject`; `category` only for `adjust`). Walk from root via `next`; first matching `id` + `rev` is current. Duplicates harmless.
- **`referrals`**: ordinary findings with `<judge>-R<n>` unused in Judge's whole chain, allowed on any page.
- **`findings-referrals`**: `{reviewer: "referrals", findings, gaps, next}`, written by Aristarchus with same IDs; authoritative for `rev` comparisons (checkers compare referrals on Judge pages directly, since copies may be corrected).
- **`review-roster`**: `{notes: ["findings-nemesis-g1", ...], next}`, written before dispatch; skipped Muses omitted; missing listed note is pending during specialist work, coverage gap after.
- **`review-result`** entries keep any `rev`. Continuation IDs are free-form; follow `next`.
- **Post-review updates**:
  - First dispatch names no `rev` (Judge votes on what it reads); mismatch rule applies only when assignment names `rev`.
  - Withdrawn findings get `reject`; voting/verdict rules unchanged.
  - Same referral ID for two different issues: keep older, ask Judge to re-refer newer with unused ID, else record gap. Identical repeats harmless.
  - Paging, root update and unknown-outcome steps cover referrals as well as votes; referral-only batches allowed.
  - Older plans: list notes and add any `findings-*` root the roster misses; votes matching no finding are gaps.
- **For T4 (D3)**: save session and prompt handles in `discourse-<judge>` task on dispatch so a resumed coordinator can confirm settlement before replacing a Judge session; record gap if unconfirmable.
- **Test notes**: root under 8 KiB fits one continuation (dropping `judge`), so split test starts from an over-budget raw write. Rust test covers records only; agent behavior needs T2/T3 eval. Sandbox uses `PROTOC=/usr/bin/protoc` and writable `HARNX_STATE_DIR` for `harnx validate`.
