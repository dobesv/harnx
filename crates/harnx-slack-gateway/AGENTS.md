# Slack gateway guidance

Setup and behavior for users and operators: [Chat with agents in Slack](../../docs/slack-gateway.md)
and [Deploying the Slack gateway](../../docs/deployment/slack-gateway.md). Read
[Following a session from another process](../../docs/development/sessions.md#following-a-session-from-another-process)
and [NATS pitfalls](../../docs/development/nats.md) before you change `src/sync/`,
`src/sweep.rs` or `src/inbox/`.

Several replicas run at once, and any of them can die at any await. The rules
below keep messages and answers from being lost or written by two replicas.

- **A message's path.** `src/slack/socket.rs` stores the event before it
  acknowledges it to Slack. A delivery from the inbox's consumer only says which
  thread to look at: `src/inbox/worker.rs` takes the thread's lease, starts with
  the oldest stored message, and deletes it once it is handled.
- **Handling starts again from the top** after a failure or a crash
  (`src/prompt.rs`). Each step has to find out what an earlier run did. The
  prompt's ID comes from the message, and harnx stores an ID once per session. Once
  the prompt is stored and the agent started, a failed step is only logged.
  Otherwise the message could start a second session if this one is deleted in
  between.
- **A thread stays with its session** until that session is deleted. After a
  hand-off, `src/sync/handoff.rs` opens a thread for the other session, or finds the
  one it has. Every step before the position is saved can run again after a crash, so
  the thread's records come before the note that links to it.
- **Save only what Slack has accepted.** `Writer::store` (`src/sync/writer.rs`)
  leaves out `Reply::unsent()`. A crash then repeats the last piece instead of
  losing it. Rows are the exception, because text mustn't wait for them:
  `SyncRecord::rows` has the rows that Slack should show, and `OpenMessage::rows`
  what it has accepted of them. The next replica sends the difference.
- **The log decides which tool rows there are** (`src/rows.rs`). Live events only add
  detail, such as a call's summary, because a replica that takes over may have missed
  them. Only a sub-agent's row can begin with a live report, since the log says nothing
  about the sub-agent until the call returns. For a call that waited for its end, the
  result in the log has to be enough to show and end the row.
- **A row's details only grow.** Slack replaces a row's title and status, but appends
  the details it gets. A line that was sent can't be changed.
- **A row's details are Markdown, its title is plain text.** `Details::push`
  (`src/rows/line.rs`) escapes what Slack would format. In a title, Slack would show
  the backslashes and entities, so titles go out as they are.
- **Each call that changes rows has a heading for them** (`src/reply/heading.rs`).
  Otherwise Slack writes its own, which is "Something went wrong" once a row has failed.
  A heading alone is never a reason for a call.
- **Count each call once.** `Writer::pass_entry` changes the rows and the position in
  the log in one step, without an await. A call that is counted twice or not at all
  shows as a wrong row. Results may be read twice, also because compaction writes old
  ones again: `Rows::settle` takes only those of running calls.
- **A row's ID is unique for as long as its message is open,** which can be longer than
  a turn. Otherwise a new row changes an old one. `Rows::leave_message` starts the
  numbers over once the turn is over, its message is finished and no rows are left.
- **Rows never cost text.** When Slack has a temporary problem with a call that has
  rows, the text goes without them, and `src/reply/rows_retry.rs` says when to try them
  again. A rate limit is for the method, so the text waits too. If Slack refuses the
  rows, the rest of the reply has none. Only `Reply::end` waits for rows, once and for a
  short time, because Slack fails a row that still runs when its message is finished.
- **Idle pauses running rows** (`Rows::pause`) and doesn't end them. harnx is idle while
  an approval waits, and the result still comes after that.
- **A cleared session ends its rows only if the turn waits for a person** (`Rows::waits`,
  from the log). Nothing follows in the log then. A turn that runs goes on after a clear,
  up to its `TurnEnd`.
- **A row leaves the record** when it is over and Slack has it, or won't get it. A row
  that stays has the sweep look at the session again, unless it is paused.
- **Wait through `Waits::on`** while a thread is followed. It ends a step when the
  lease is lost, or some time after the stop signal, so every step must be safe to
  drop. The step is polled last because a Slack call can start on its first poll.
- **Every write to `harnx_slack` names the revision it replaces,** and reads go to
  the stream's leader. A record this version can't decode is left alone and tried
  again, because a newer replica may have written it. Give new fields a serde
  default.
- **The sync record comes before the prompt.** The sweep only looks at records
  written in the last 24 hours, and it is what repairs lost notices.
- **The sweep announces a session only if a thread may lack something**
  (`src/sweep.rs`). State that a new feature keeps for a thread and has to finish
  later must count there.
- **Live text is a preview.** The log entry has the full text, and `Passage`
  works out what is missing. After a compaction, harnx writes the kept messages to
  the log again; `CopyFilter` (`src/render.rs`) recognizes them, so ask it once for
  each entry, in order, and save it with the position.
- **Times contain each other.** `SOCKETS_TIME` and `PARTS_TIME` in
  `src/service.rs` keep shutdown under Kubernetes' 30 s. A longer limit for
  handlers, the hand-over or the lease has to fit in them.
- **Keep text, tokens and IDs where they belong.** No message text or token in logs
  or errors: use `causes()` for error chains, because serde errors quote what they
  read. No IDs in metric labels.
- `tests/it/data/nats-permissions.conf` is part of the operator documentation. When
  the gateway uses a new subject, stream or bucket, change it and the table in the
  deployment guide. When harnx gets a stream or bucket with a fixed name that the
  gateway doesn't need, add it to the deny list.

Test with `tests/it/fake_slack.rs`, which records calls that overlap. Use real time
with short `SyncTimings`, not a paused clock: the broker, the fake Slack and the
worker run on real sockets. Tests in `tests/it/nats/sync/` start a real worker, so
run `cargo build --workspace --all-targets` first.
