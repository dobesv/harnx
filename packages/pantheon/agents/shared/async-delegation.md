# Async Sub-Agent Delegation

Harnx supplies the session-tool contract once in the system prompt; this adds Pantheon's preferences.

Prefer `session_send` when you don't need the child's reply to continue your own turn. Send with `wait: {}` to wait up to 240 seconds. For work expected to finish within about two hours, repeat 240-second waits until it finishes, even when there is nothing else to do, unless a wait returns `stopped_by: "caller_deadline"`: returning to the model between waits keeps the provider's prompt cache warm. Wait forever only for waits expected to last two hours or more with no other work; an unknown duration alone isn't a reason.
