---
harnx: patch
---
The diff-review UI no longer discards unsaved drafts when GitHub rejects the review server's own credential twice in a row. The server now reports this as `401 authentication_required` instead of `403 repository_access_denied`, so the UI asks you to sign in again and keeps your drafts. Drafts are still cleared when you really lose access to the repository.
