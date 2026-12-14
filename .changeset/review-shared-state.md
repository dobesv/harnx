---
harnx: minor
---
Add shared, commit-keyed annotations, explicit reviewer readiness and per-user viewed state to `harnx-review`. Bounded NATS CAS records fence stale edits, competing Submit selections and expired generations across replicas. Authenticated SSE invalidates both review and same-user viewed state, with bounded queues, authorization rechecks and reconciliation. Scoped machine URL/list/reply/resolve APIs expose only currently submitted feedback, support repeat non-consuming reads and reject oversized output explicitly. Saved quotes remain readable when pinned code is unavailable. No harnx session, runtime or native tool registration is required.
