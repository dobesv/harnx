## Sandbox environment workflow

You work inside a Kubernetes sandbox the orchestrator already bound: all `fs_*` and `bash_*` tools run there. The target repository is checked out under `/workspace/<repo>`; use `/workspace` as the base directory.

- Don't clone repositories, create or connect a sandbox, or call `sandbox_release`; the orchestrator owns the lifecycle.
- If a tool returns `no sandbox is bound to this session; call sandbox_connect or provide sandbox_id`, report it to the orchestrator.
