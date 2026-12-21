# Admission prompt scan (PR 2 of #3591): design

## Intent

Before serve appends a prompt, `append_observer_prompt` asks
`invocation_prompt_seq_view` for the newest prompt in the log bound to the
prompt's invocation, to refuse late steering into a finished invocation. The
scan walks earlier prompts newest first and, for each, reads the prompt's
binding and then the admission record it names: two serial leader reads. A
fresh invocation owns no earlier prompt, so every new prompt reads every
earlier prompt's records. Measured after #3596 on a 256-turn session at a
2.4 ms round trip: 257 serial reads, 0.61 s of the 1.76 s from prompt to the
first model request. Sessions whose prompts were all admitted pay two reads
per prompt. About 15 worker callers use the same function; there the newest
prompt usually matches at once.

## Goals

- Same answers as today for every caller: the newest effective prompt whose id
  is the invocation id or whose binding names it (counted only while the
  invocation's admission record exists), else the raw root fallback.
- One read per earlier prompt instead of two, issued in parallel batches, so a
  full 257-prompt scan takes about 11 round trips.
- A scan whose newest prompt matches still costs one binding read.

## Non-goals

- Reducing the number of reads below one per earlier prompt (would need a
  stored lower bound in the admission record: a format change).
- The worker's repeated whole-log reads (the next PR).

## Approaches

1. **Bindings only, growing parallel batches (chosen by the developer).**
2. Record the log tail in each admission record and stop the scan there.
   Rejected for now: changes the stored record, needs every reservation path,
   old records still scan fully.
3. Skip the scan when the prompt starts its own invocation. Rejected: only
   helps serve, and its safety rests on steering/root-append race reasoning.

## Design

- `admission()` refuses a record whose invocation id differs from its key, and
  a binding is created once and never rewritten. So "prompt P's admission
  belongs to X" is exactly "P's binding names X and X's admission record
  exists". The scan reads `prompt_admission_binding` per candidate and reads
  X's record once, memoised, shared with the root fallback.
- Candidates are read newest first in batches of 1, 2, 4, 8, 16, then 32 at a
  time. A candidate whose id is X needs no read and ends the batch. Results
  are judged in order, so a read error or a speculative read after the first
  match never changes the answer.
- Behaviour change: a corrupt admission record of some other invocation no
  longer fails the scan, because the scan no longer reads it.
- The scan moves to its own module, `nats_session_metadata/admission/prompt_scan.rs`.

## Verification

- Same results as before: newest match among mixed bindings, a binding to X
  without X's record, the root fallback.
- A newest-prompt match makes one binding read and one admission read.
- A 200-prompt scan with no match makes 200 binding reads plus one admission
  read, with more than one read in flight.
- Re-measure t256 at a 2.4 ms round trip.
