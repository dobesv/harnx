---
name: review
description: "Use when the user wants to review a pushed branch or commit, or plan and design files, in the browser with harnx-review, or wants you to act on the comments they submitted there."
---

# Reviewing a branch or a plan in the browser

You make a review link, the user comments on the page it opens, and a command
prints their comments once they submit. The tools come from the `harnx-review`
MCP server. Your harness may put a prefix before their names, such as
`mcp__plugin_harnx-review_harnx-review__reviews_link`.

If the tools are missing, or one answers `github_token_unavailable`, use the
`setup` skill of this plugin.

## 1. Make the link

For a branch, push it first, because the page shows what GitHub has. Get the
user's approval for the push if your instructions need it. Then call
`reviews_link` with:

- `repo`: the GitHub `owner/name`;
- `head`: the branch name, not its commit id;
- `base`: the branch the pull request targets. Leave it out for the
  repository's default branch.

For plan or design files, call `reviews_link_plan` with `paths`: the plan
first, then any files to show as its notes. Files must be UTF-8 text in the
directory the session was started in, or in a directory the server was given
with `--plan-dir`. In Claude Code, the plugin adds `~/.claude/plans`, where
plan mode writes its plans.

Keep the result. You need `url` and `wait_command` now, and `generation` with
`repo.id` and `head_sha`, or with `plan_url`, for the replies.

## 2. Give the user the URL

Send the returned `url` exactly as it is. A plan's URL carries an access token,
so give it only to the user. The page works while this session is open. If the
session was restarted, make the link again to get a new URL. Submitted comments
are kept.

## 3. Wait for the feedback

Run the returned `wait_command` in the sandbox, exactly as it is. It only reads
the review store.

- If your harness tells you when a background command exits, as Claude Code
  does, run it in the background and end your turn. It can wait for hours.
- Otherwise, ask the user to tell you when they have submitted, and end your
  turn. Then run the command with ` --timeout-seconds 30` added.

## 4. Act on how the command ended

| Exit code | What to do |
| --- | --- |
| 0 | Feedback was printed. Go to step 5. |
| 1 | Tell the user the error. If it says the review store can't be read, use the `setup` skill. |
| 2 | The command line is wrong. Make the link again and use the new `wait_command`. |
| 3 | No new feedback yet. In the background, run the same command again. If the user said they submitted, ask them to check that the page shows the review as submitted. |

If the command was stopped before it ended, run it again.

## 5. Answer the feedback

The output lists each comment with its `comment_id` and `version`, and the
values that name the review. If it says that the feedback is too large, or cuts
it short, read the rest with `reviews_feedback` and the arguments it prints.

Check for a verdict first. In `reviews_feedback` results with `submissions`,
each reviewer's standing `verdict` is in `reviewers`:

- `approve` is an approval. The approver's open comments are optional. For a
  plan, `approval_note` says how to tell whether the current text was approved.
  In paged results it and `current_plan_version` are beside `text` on each
  page, not in the joined JSON.
- `request_changes` means the changes are needed.
- `comment` is neither, even if there are no comments. A `comment` submitted
  after one of the others leaves that one standing.

Read the `message` of each submission too.

Results without `submissions` have no verdicts. There, a reviewer with
`selected: []` approved. The printed "Review submitted with no comments
(approved)" and "Approved with no comments by ..." say the same. An empty
comment list or a partial page alone never means approval.

Tell the user about an approval. It covers only what was reviewed. Don't wait
again after it, except when:

- the user asks;
- you pushed a commit after it, which needs its own link and wait as in step 6;
- another reviewer's `request_changes` stands;
- results have an `approval_note` and the approval isn't known to be for the
  current version.

Approval of a plan isn't permission to carry it out.

For each comment, except optional ones you don't act on:

1. Make the change, or work out the answer. If you disagree or the comment is
   unclear, say so in the reply instead of guessing.
2. Call `reviews_reply` with `body` and what you did or why you didn't. Pass
   `comment_id`, `version` and `generation`, plus `repo_id` and `head_sha` for a
   branch or `plan_url` for a plan. Use the values from the feedback, even if
   you have pushed new commits since.
3. If the comment is done, call `reviews_resolve` with the same arguments
   without `body`, and the `version` that `reviews_reply` returned. Leave a
   comment open when it needs the user's answer.

If a tool answers `session_not_linked`, make the link again as in step 1, then
retry with the `generation` it returns. For a branch you have pushed to since,
pass the reviewed commit id, `head_sha`, as `head`.

## 6. Wait for the next round

- If you pushed new commits, call `reviews_link` again. A review belongs to one
  commit, so the new commit has its own page. Give the user the new URL and
  wait with the new `wait_command`.
- Otherwise, run the command printed after the feedback, as in step 3. An
  edited plan file keeps its review: tell the user to reload the page.

Stop when an approval ends the waiting, as step 5 says, or the user says they
are finished.
