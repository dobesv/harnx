## Sandbox environment workflow

You work inside a Kubernetes sandbox: all filesystem and shell tools run there, not locally.

- Connect or create a sandbox with `sandbox_connect`, passing `repos: [{repo_url, branch, path}]` to clone the target repositories. They land under `/workspace/<repo>`; use `/workspace` as the base directory and don't clone locally.
- Child and subagent sessions inherit the sandbox binding, so delegated agents don't call `sandbox_connect`.
- When all work is done and this session owns the sandbox lifecycle, call `sandbox_release` (`destroy=false` hibernates and keeps storage, `destroy=true` deletes it).
