---
harnx: patch
---
Reduce server attach and follow memory by retaining history descriptors instead of full transcripts, streaming existing snapshots with backpressure, and bounding remote advisory buffering. Preserve snapshot schema, prompted initial-attach behavior, compaction, cancellation and prompt-specific completion. Wake-up event subscriptions no longer fetch transcript payloads. Standalone history APIs and worker execution sessions keep their existing materialized contracts.
