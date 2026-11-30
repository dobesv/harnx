# Async Sub-Agent Delegation

Harnx supplies the session-tool contract once in the system prompt for the available
subagent tools. Use those instructions for handles, deadlines, results, metadata and paging.

Prefer asynchronous delegation when you do not need the child's reply to continue your
own turn. Send with `wait: {}` to wait up to 240 seconds. For work expected to finish within
roughly two hours, repeat 240-second waits until it finishes, even when there is nothing
else to do. Returning to the model between waits can keep its prompt cache warm and avoid
paying to reprocess the full context after a long idle wait; savings depend on the provider's
cache lifetime and pricing. Reserve `wait: {forever: true}` for waits expected to last
roughly two hours or longer with no other work to do; an unknown duration alone is not a
reason to use it.

Leave `timeout_secs` omitted so the child's execution deadline follows the target agent's
policy. Never invent a shortened run limit. Read new messages before waiting again; report
what you have when your own deadline is near. A blocked child needs the user's answer
through its own endpoint: continue other work or report the needed input instead of spinning.
