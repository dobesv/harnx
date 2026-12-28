---
harnx: minor
---

Frontends built on `harnx-runtime` can register a listener on a session and follow the session from another process. Workers send a small notice to the new `HARNX_SESSION_NOTICES` stream whenever they start running a session that has a listener, and the new `SessionFollower` reads a session from a saved position. Nothing listens or follows by itself, and sessions without a listener are unaffected. Upgrade the workers before registering listeners, because older workers send no notices. If your NATS users have restricted permissions, both the workers and the listening process need access to that stream: `docs/nats/storage.md` lists the subjects.
