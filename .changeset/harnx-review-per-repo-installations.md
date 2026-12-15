---
harnx: minor
---
`harnx-review` no longer requires `--github-installation-id` with a GitHub App backend. Without it, the service looks up each repository's App installation, caches the repository's binding for 30 minutes, and keeps one installation token per installation, so one deployment can review repositories across several accounts the App is installed on. An explicit installation id keeps the previous single-installation behavior with no lookups. Automatic mode trusts every account that installs the App, so keep the App private or pin the installation id.
