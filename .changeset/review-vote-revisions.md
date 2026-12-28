---
pantheon: patch
---

Aristarchus reviews now track which version of a finding each Judge assessed. A corrected finding gets a higher `rev`, and only votes on that revision count. Judges add later votes ahead of the earlier ones instead of rewriting them all, and an interrupted write leaves the earlier votes readable.

Every review also writes a `review-roster` note listing the specialist notes it expects, so a missing note shows up as a coverage gap. Issues the Judges find themselves are recorded in `findings-referrals` and need votes from all three Judges. Older review plans still work: records without `rev` count as revision 1.
