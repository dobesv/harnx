---
harnx: minor
pantheon: minor
---
`github_pr_watch_pull_request` can watch a branch before its pull request exists. Pass `repo` and `branch`, plus `head_owner` for a branch in a fork and `base` to pick the branch it merges into. With no open pull request the watch reports `waiting_for_pr` and sends the session a message once one is opened, with everything already on it. The watch stops on its own when the pull request is merged or closed, or when the branch has several open pull requests, and the message says so. `github_pr_unwatch_pull_request` takes the same branch arguments and no longer needs the pull request to be open, and `github_pr_list_pull_request_watches` shows each watch's status and branch. Atlas and Sisyphus now register the watch from Clio's branch right after pushing, before the stability wait, and no longer unwatch merged or closed pull requests.
