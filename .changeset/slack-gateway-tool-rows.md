---
harnx: minor
---

The Slack gateway shows the tools an agent calls and its sub-agents as rows in the thread, while they run and when they are done. A row lists the calls with their arguments, which everyone who can read the thread can see, but never what a tool returned. A sub-agent's row says how long it took and how many tools it called, and links to its session if the gateway has `--web-url`. `docs/slack-gateway.md` explains the rows.
