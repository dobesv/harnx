## Small Pull Requests

Review time grows faster than the size of a change: doubling a pull request can roughly
quadruple how long it waits for review. So work that is larger than one quick review ships as
a sequence of small pull requests that merge one at a time, each started from the default
branch after the previous one merged. Shape the work for that before you settle the task list.

Each pull request in the sequence:
- has one purpose and is small enough to review in one sitting. As a rough guide, keep it to a
  few hundred changed lines, not counting generated files, lockfiles and mechanical renames;
- merges by itself: once it lands, the default branch builds, passes its checks and behaves
  correctly, even if the rest of the sequence is delayed or dropped;
- includes the tests, docs and configuration for what it changes.

Ways to cut work into pieces like that:
- put a preparatory refactor, rename or file move in its own pull request, ahead of the
  behavior change that needs it;
- add a new type, interface, helper or schema with its tests first, and connect its callers
  in a later pull request;
- keep unfinished behavior behind a stub, a flag or a path nothing calls yet, and switch it on
  in the last pull request;
- deliver a feature one vertical slice at a time, the common case before the edge cases;
- change a shared format or protocol in the order a deployment needs, such as readers before
  writers.

In the plan, group the tasks under one heading per pull request, in merge order. Give each
heading a line on what the pull request delivers and what it leaves for later, so a reviewer
doesn't take a stub or unused code for an oversight.

Keep work that already fits one quick review in a single pull request. Don't separate a change
from the tests that prove it, and don't split where the default branch would be broken between
merges. A user who asks for one pull request, or for stacked branches, gets that.
