---
harnx: minor
---
Add GitHub browser OAuth and scoped machine authorization to standalone `harnx-review`. Browser sessions and single-use, browser-bound PKCE flows are encrypted in shared NATS storage; rotating refresh and logout are coordinated across replicas. Repository reads require canonical immutable identity and Contents permission under both user and service credentials, including cached content. Machine keys use hashed, expiring repository/scope grants and cannot authenticate browser raw-content routes. Configure private ingress and `--auth-config`; absent configuration remains fail-closed.
