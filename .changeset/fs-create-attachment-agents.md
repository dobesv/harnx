---
pantheon: minor
coding: minor
---
Agents that can read files and create attachments can now attach a file from disk with `fs_create_attachment`. This needs a harnx release whose filesystem server has the tool. With an older one agents work as before, but `harnx validate` reports an `unknown-tool` error for each of these agents until you upgrade, or pass `--ignore-tool fs_create_attachment`. Pytheas may write temporary files outside the repository when it works locally, so it can save command output to attach.
