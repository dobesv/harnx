---
harnx: minor
---

Breaking change: harnx-review now picks its mode from `--auth-config`: with an auth config it runs the OAuth service, and without one it runs local mode on a random loopback port. `--local-mode` (`HARNX_REVIEW_LOCAL_MODE`) and `--harnx-tools` (`HARNX_REVIEW_HARNX_TOOLS`) are removed; drop them from command lines and environments. `--addr` (`HARNX_REVIEW_ADDR`) now requires `--auth-config` and fails at argument parsing without it, while OAuth mode still defaults to `127.0.0.1:8086`. OAuth mode always serves the `reviews` toolset and feedback delivery, so its NATS account needs the tool registry and registrations permissions described in the deployment runbook. A non-OAuth service that denied every content route is no longer available.
