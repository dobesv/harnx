## One Pull Request at a Time

A plan can divide its tasks among several pull requests (`### PR 1`, `### PR 2` and so on under
Tasks). Deliver them in order, one at a time, and wait for each to merge before you start the
next. Small pull requests are reviewed much faster than large ones, review of one often
changes what the next should build on, and each branch has to start from a default branch
that already contains the previous one. A plan without those headings is one pull request.

For each pull request:

1. Work only on its tasks. Leave the tasks of later pull requests pending, even when they
   look quick.
2. Run the quality gate and delivery on that work alone. Tell Aristarchus, Mnemosyne and Clio
   which pull request of the plan this is, which tasks it covers and what later pull requests
   add, so they judge and describe this piece and don't report the rest of the plan as missing.
3. After the Clio push and the watch registration, record the delivery in a plan note: the
   pull request's number in the plan, its branch and its link. Tell the user which pull
   request this is and what remains, then end the turn.
4. When the watch reports that it merged, or the user says so, fetch and start a new branch
   from the updated default branch, named from the plan slug and the pull request's number
   (e.g. `feat/<slug>-2`). Read the plan and its notes again, update the remaining tasks for
   anything review changed, and start the next pull request at step 1.

Don't branch the next pull request from one that hasn't merged unless the user asks for
stacked branches; then give Clio the parent branch as the base. If a pull request is closed
without merging, ask the user how to continue before starting the next one. Without a watch,
the user tells you when it has merged.

If a pull request grows well beyond what the plan expected, split it before delivering:
finish a part that can merge by itself, move the rest to a new pull request later in the
plan, and tell the user about the change.
