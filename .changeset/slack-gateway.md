---
harnx: minor
---

The new `harnx-slack-gateway` lets people chat with harnx agents in Slack direct messages. Each thread is a session, and the answer appears in the thread while the agent writes it. `harnx/<agent>:` at the start of a message picks an agent other than the default one. Several gateways can share the work, and another one goes on with an answer when one stops. Access follows `access.yaml` and `users.yaml`, where a person in Slack is `slack:<team>:<user>`. Upgrade the workers before you start a gateway on a cluster. `docs/slack-gateway.md` explains the Slack app and the settings, and `docs/deployment/slack-gateway.md` how to run it on Kubernetes. Channels, files, approvals and stopping a turn from Slack aren't supported yet.
