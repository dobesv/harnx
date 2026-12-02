# Script mode: forward image markers printed to stdout to the model

> Images from inner calls whose attachment marker line reaches a successful bash script's final stdout are forwarded to the model as image parts (#3200). No new command.

## Summary

A `bash` script can read images (inner-call images already become session media at `/attachments/<cid>` with a marker line), but it couldn't put one in front of the model because the `bash` tool result was a single text block. This change makes stdout the opt-in channel, the way it works in a real shell: when an image marker produced by an inner call in a run appears as a complete line in the script's final stdout, and the script succeeds, the `bash` result gets a `resource_link` image block after the unchanged text report. The engine's existing tool-result image path then delivers it to the model like a direct `fs_read` image. Redirecting or capturing the output (`> /dev/null`, `x=$(…)`, `-o json`) keeps the image away from the model. Agents that only have tools in `bash_tools` (the script-only trial in #2830) can then view screenshots, diagrams and rendered output without a new `show` command.

## Issue

https://github.com/dobesv/harnx/issues/3200

## Design and Requirements

- **R1 Eligible images:** Image media (`image/*`) that an inner call in the current `bash` run returned to the script, either as a stored inline image (`[attachment: <cid> (<mime>, <formatted size>)] path=/attachments/<cid>`) or a passed-through `cid:media:` `resource_link` (`[attachment: <cid> <mime>]`). Candidates are registered from the outcome returned to the script after `classify_output` (including `partial_result` on recoverable inner errors), excluding user-only media, non-image media, discarded outputs, and JSON mirrors/nested values.
- **R2 Matching:** A marker matches only when a complete line of captured final stdout equals a registered marker for the run verbatim (with trailing incomplete fragments ignored when `stdout_truncated` is set). Prose, JSON (`-o json`), bare CIDs/paths, and stderr never match.
- **R3 Payload:** When the script succeeds (`status == "ok"`, `exit_code == 0`, not aborted), `content[0]` keeps the text report and `content[1..]` holds `resource_link` blocks (`cid:media:<cid>`, camelCase `mimeType`) in first-occurrence order, deduplicated by emitted CID. Operator commands (`full_payload`) match and forward nothing.
- **R4 Integrity and resolution:** Stored-inline candidates are emitted as-is. Pass-through links are resolved only when matched on a successful run using bounded reads (`get_media_bounded`, max 5 MiB + 1 byte), checking the blob's stored MIME (not the link's claim) and actual byte size, and re-storing through `MediaStore::store` as canonical `data:<mime>;base64,<STANDARD>` so hydration digest validation succeeds.
- **R5 Admission and limits:** At most 8 images, 5 MiB per image, 20 MiB total, 16 pass-through link resolutions, and a shared 30-second deadline (`LINK_RESOLUTION_TIMEOUT`) across link fetches/stores per run (constants). Deduplication by source CID and by canonical data-URL SHA-256 happens before limit checks so repeated images do not consume quota or get misreported as drops; invalid/oversized drops do not consume forwarding quota. Drop notes are added to the report per category.
- **R6 Failed scripts:** On non-zero exit, timeout, or execution-limit error, nothing is fetched or attached; if markers matched, one note reports how many distinct matched markers were not forwarded because the script failed. Resolution runs inside the parent-abort `select!` race in `BashOutcome::prepare`.
- **R7 Output budget:** Compute serialized `link_bytes` (including JSON separators) before building the report, then build the report in all overflow modes (`Outline`, `HeadTail`, `Auto`, `minimal_overflow_payload`) with `max_output_bytes.saturating_sub(link_bytes)` and append the links.
- **R8–R11:** Respect existing 1 MiB stdout capture cap, keep non-vision parity with direct `fs_read` (`guard_images` → fallback or error), preserve `content[0].text` readers and interrupted replay, and document stdout forwarding and opt-out in the `bash` description within `< 1100` fixed tokens.

## Tasks

- [x] **T1:** Per-run image candidate registry (`crates/harnx-runtime/src/bash_inner.rs`, `bash_inner/images.rs`, `bash_inner/media.rs`, `crates/harnx-script/src/commands/render.rs`) — completed
- [x] **T2:** Select markers from stdout and append image links to successful `bash` results (`crates/harnx-runtime/src/bash_provider.rs`, `bash_provider/images.rs`, `bash_provider/attachments.rs`, `bash_provider/overflow.rs`, `crates/harnx-script/src/fs_attachments.rs`, `tests/it/nats_worker/image_attachments/native/script_mode.rs`) — completed
- [x] **T3:** Description, docs and changeset (`crates/harnx-script/src/description.rs` + snapshot, `crates/harnx-script/README.md`, `crates/harnx-fetch-tools/README.md`, `docs/development/script-tools.md`, `.changeset/script-mode-show-image.md`) — completed

## Decisions and learnings

- **User decisions:**
  - Replaced a dedicated `show` command with forwarding inner-call image markers that reach final stdout of a successful script; scripts that only pass an image to another tool opt out by redirecting or capturing output (`> /dev/null`, `$(…)`, `-o json`).
  - Non-vision models keep the existing direct `fs_read` behavior (`guard_images` → model fallback or `IncompatibleInput` error).
- **Provenance and marker formatting:**
  - `InnerMedia::prepare` returns in-memory `Vec<StoredBlock>` provenance only for blocks written by this run's `MediaStore::store` at top-level `content` or `partial_result.content`, so look-alike text blocks returned by tools cannot spoof Stored candidates.
  - `harnx_script::commands::{media_block_marker, is_assistant_visible}` are exposed so `bash_inner` and `render.rs` share a single pass-through marker formatter.
  - Registry (`MAX_IMAGE_CANDIDATES = 256`) is filled in `InnerCallRun::settle` after `classify_evaluation` and shared across shell commands and Python `tools.*`.
- **Resolution, deduplication, and digest safety:**
  - `NatsAttachmentFetcher::fetch_with_type` uses `get_media_bounded` and returns the blob's stored MIME type instead of discarding it, while `AttachmentFetcher::fetch_with_type` defaults to `None` for compatibility.
  - Because `attachment_create` hashes raw decoded bytes while session attachment hydration (`validate_attachment_digest`) hashes `data:<mime>;base64,<STANDARD>`, pass-through links are validated and re-stored via `MediaStore::store` before emitting their CID.
  - `Admission::admit_link` skips already-shown source CIDs before lookup, checks store/fetcher availability, the 30-second shared resolution deadline (`LINK_RESOLUTION_TIMEOUT`), and the 16-lookup cap, fetches bytes with `timeout_at`, computes the canonical data-URL SHA-256 to skip duplicates against already-forwarded CIDs before checking count/size/total limits, checks room before calling `MediaStore::store` (also under `timeout_at`), emits one aggregate `log::warn!` per run on timeout, and records `Drops::deadline` with `"attachment-link lookups ran past their 30-second limit"`.
  - Operator commands (`full_payload`) construct an empty `StdoutImages` so they never fetch, store, note, or emit image links.
- **Budget and overflow behavior:**
  - Subtracting `link_bytes` from `max_output_bytes` across all report modes ensures `content[0]` matches the legacy builder at the reduced cap, and image notes survive `minimal_overflow_payload`.
- **Quality gate and documentation updates:**
  - Refactored helpers (`InnerCallExecutor::fork_options`, `InnerCallRun::settle`, `BashProvider::finish`, `BashOutcome::render_header`, `BashOutcome::render_trace`, `complete_lines`, `media_link_fields`) and kept `images.rs` under 300 lines (`srp_module`) to clear all `rustqual` findings with zero `qual:allow` suppressions.
  - Updated repository docs (`docs/development/quality.md`, `docs/development/testing.md`, `docs/development/script-tools.md`, `docs/development/identity-and-storage.md`, `docs/agents/tools.md`, `crates/harnx-script/README.md`).
