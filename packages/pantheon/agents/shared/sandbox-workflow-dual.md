## Sandbox environment workflow

You work inside a Kubernetes sandbox: tools run there, not locally. Repositories live under `/workspace/<repo>`; don't clone locally.

- **Delegated (sandbox already bound)**: use it as is; the target repository is already under `/workspace/<repo>`. Don't create a sandbox, clone or call `sandbox_release`. If a tool returns `no sandbox is bound to this session; call sandbox_connect or provide sandbox_id`, report it to the orchestrator.
- **Standalone (no sandbox bound)**: connect or create one with `sandbox_connect`, passing `repos: [{repo_url, branch, path}]` to clone the target repositories into `/workspace/<repo>`, and call `sandbox_release` when the investigation is done.
