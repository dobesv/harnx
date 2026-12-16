---
harnx: minor
pantheon: minor
---
harnx-review can serve a `reviews` harnx toolset over NATS with `reviews_link`, `reviews_reply` and `reviews_resolve`. Local mode always serves it; hosted replicas opt in with `--harnx-tools` and set `--session-cluster` for routing. `reviews_link` records the calling session in the new `harnx_review_registrations` bucket, and a Submit that changes a reviewer's ready selection then prompts every linked session with the submitted feedback, the same way any harnx client sends a prompt. A link is tied to the session's creation time, so a session deleted and recreated under the same id doesn't inherit it. In hosted mode the tools act with the service's GitHub reach; see the deployment runbook for the NATS permissions they need. `NatsSession::new_with_resolved_replicas` is now public so harnx-review can do that. Pantheon adds a `reviews` tool server (`linger: never`), gives Atlas and Sisyphus the tools, and their prompts describe the `reviews_*` review workflow when the worker has those tools registered, and the bash `review_*` workflow otherwise.

Release archives for harnx-review now build in their own release job on every platform: linking the harnx runtime for these tools roughly tripled its link memory, and next to harnx-worker it would have pushed the shared job past the runners' 16 GB.
