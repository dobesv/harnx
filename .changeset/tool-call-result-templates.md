---
harnx: minor
---

Script tools can define `call_template` and `result_template`; invalid templates fail configuration loading with the tool name. OpenAPI operations can define `x-harnx-call-template` and `x-harnx-result-template`; invalid templates are dropped with a catalog warning.
