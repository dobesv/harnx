---
harnx: minor
---

`harnx-review` local and OAuth modes now share one startup path, router and outer request bounds: local API routes enforce the request limit, URL limit and deadline (a timed-out request now answers `504 request_timeout` instead of 503), and `--public-base` defaults to the bound address on a loopback `--addr`. OAuth sign-in and session routes now sit under the same outer bounds, so when the request limit is full or the deadline passes they answer `503 busy` or `504 request_timeout`. Any `127.0.0.0/8` address now counts as a loopback public base, a local write with more than one `x-csrf-token` header is refused, and a panicking listener or tool server now stops the whole process instead of leaving the rest running.
