## Reading plans and notes

Task lists show only the first body line, capped at 200 characters. Note lists
show the summary instead when a note has one, with a null body.
Follow `next_cursor` and use the matching getter for full bodies. Note and task
getters default to 16 KiB. For complete reads, especially before publication,
pass `max_output_bytes: 131072` and `on_overflow: "error"` to each list and getter.
Check the returned identity and body. Retry overflow with the required size if
the transport allows it. Report any remaining gap. Never treat a preview as a
complete document or publish from incomplete records.
