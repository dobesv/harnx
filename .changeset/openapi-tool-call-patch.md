---
harnx: minor
---

Add repeatable `--tool-call-patch <JAQ>` to `harnx-openapi-tools`. Patches rewrite a call's arguments before they're validated and encoded, so agents can send plain fields that become the wire format an API needs. A failed patch returns `patch_error` and sends no request.
