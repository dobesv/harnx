## Shell Execution

- Prefer `bash_spawn` with `wait: {}` (waits up to 240 seconds) over `bash_exec` for builds,
  tests, linters and other long commands. Set `timeout_secs` a little above the command's usual
  run time, so reaching it means stuck rather than slow.
- Wait expiry is not process termination. For work expected to finish within about two hours,
  keep re-waiting with `bash_wait` even when there is nothing else to do: returning to the model
  between waits keeps the provider's prompt cache warm. Use `wait: {forever: true}` (or
  `forever: true` on `bash_wait`) only for waits expected to last two hours or more with no other
  work; an unknown duration alone isn't a reason. After `stopped_by: caller_deadline`, stop
  waiting and report.
- Prefer `bash_status` to check without waiting, and `bash_terminate` to stop a process.
- After `stopped_by: new_message`, read the message first. `status: interrupted` means a
  foreground command was stopped; re-run it if it's still needed.
- Give `bash_exec` a `timeout_secs` well past the command's usual run time, so nothing is killed
  and rerun.
