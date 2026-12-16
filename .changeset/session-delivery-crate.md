---
harnx: patch
---
Session route capture and prompt delivery moved out of harnx-review into a new `harnx-session-delivery` crate, so other tool servers can prompt a session after its tool call returns. `capture_route` reads a session's worker lease, `SessionDelivery::deliver_text` appends a prompt under an admission id and wakes the worker (steering a running turn); delivering the same admission id again replays the existing prompt and wakes the worker again. harnx-review's behavior is unchanged.
