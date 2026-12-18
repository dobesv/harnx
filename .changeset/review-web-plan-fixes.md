---
harnx: patch
---
Fix plan-review comment retry recovery, selection preservation, and stale submit-conflict notices in `harnx-review`'s browser UI (`review-web`).

Retrying an uncertain plan comment create or same-key rebase now preserves every
uncertain payload candidate in newest-first order across `409` conflicts and
`422` key-reuse responses, stepping back through earlier candidates until the
saved comment is acknowledged without duplicating comments or looping (with a
`Check rev N save` action for out-of-range line drafts), preserves explicit
submit-selection toggles while auto-selecting newly revealed delayed creates,
and replaces stale Submit conflict confirmations with a visible error notice
when a newer revision or generation supersedes them.
