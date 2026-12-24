---
harnx: patch
---
An open review page in `harnx-review` no longer skips its 15-second reconciliation when that falls due at the same moment as the access recheck. Before, the recheck cancelled the reconciliation, so a change whose live notification was lost could take another 15 seconds to show up.
