---
harnx: patch
coding: patch
pantheon: patch
---
`jira-auth-hook.py` now decodes the `go-keyring-base64:` and `go-keyring-encoded:` values that acli stores in the macOS keychain, instead of sending them to Atlassian as the API token.
