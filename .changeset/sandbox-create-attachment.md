---
harnx: minor
---
Agents working in a Kubernetes sandbox can now attach files with `fs_create_attachment`. The gateway reads the file from the pod, up to 100 MiB, and stores it for the calling session.

Update the sandbox image and replace running pods before you update the gateway. Until a pod has the new `harnx-fs-tools` running with `--sandbox-transport`, `fs_create_attachment` returns an error that says so, and the other tools keep working. If the gateway's NATS account is restricted, it needs write access to the attachment store; `docs/deployment/tools.md` lists the permissions. Each 100 MiB transfer adds about 270 MiB to the gateway's peak memory, so raise its memory limit if you expect several at once.

The gateway, and `harnx-fs-tools` when it runs with `--sandbox-transport`, no longer write `rmcp` records to their logs or trace exports, because those contain the contents of transferred files.

The gateway now refuses to start when `--bash-mcp-port` and `--fs-mcp-port` are the same. Give each server its own port.
