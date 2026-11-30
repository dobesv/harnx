---
harnx: minor
---
Stop agents from fetching the same large tool results again after every compaction.

`harnx_agent_session_history_read` now returns a bounded page (128 KiB by default, with `head_lines`, `tail_lines`, `max_output_bytes` and a continuation), where one call used to return every matching entry in full, and a `call_id` parameter reads one earlier call or result. Its `type` parameter is now `types`, a list, each entry's `text` is the log entry as YAML, and unknown parameters are rejected. After a compaction the summary lists the large results it removed with the arguments that read each one back. A large result the agent already had before a compaction is returned once more with a note and after that as a pointer to the earlier one, and a turn that keeps asking only for results it has been pointed to ends as a repetition stop. `loop_detection.repeated_results` turns the list, the pointers and the stop off, globally or per agent, and `harnx dump session --check-loop-detection` reports what they would have done to a stored session.
