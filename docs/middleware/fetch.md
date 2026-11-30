# Controlled middleware fetch

[Documentation](../README.md) · [Tool Middleware](../middleware-guide.md)

Allow specific HTTP hosts and handle fetch responses.

## Controlled fetch

`fetch URL` (Bash) and `fetch(url)` or `fetch(url=...)` (Python) use the worker's
HTTP client, not BashKit's network builtins. `http`, `curl` and `wget` remain
unavailable, even when a fetch allowlist is configured. `fetch` is a reserved
middleware operation name and cannot also name a helper tool.

`fetch:` accepts a list of exact ASCII DNS names or IP literals. DNS names are
case-insensitive; use punycode for international names and brackets for IPv6,
e.g. `['[::1]']`. No schemes, ports, paths, wildcards or trailing dots are accepted
in the list. Subdomains aren't included: `example.com` doesn't grant
`api.example.com`. Matching uses the parsed URL host, never a substring.
Only this entry's list applies; another entry's grants and `tools:` don't add
network permissions. Replacing an entry replaces its fetch grants too. Changing
grants changes the chain version and invalidates old confirmations.

**A host grant covers HTTP and HTTPS on every port and path of that host.**
Allowlisting a host is an outbound data grant: request paths and query strings
(which can carry tool inputs or session context) travel to allowlisted destinations.
Prefer HTTPS over HTTP to protect request data in transit.

Fetch intentionally permits loopback and private networks for internal policy
services. A DNS grant trusts that hostname's DNS answers, including internal
addresses; don't allowlist domains controlled by untrusted parties or assume
this is a public-IP-only fetch tool. Link-local, unspecified, multicast,
broadcast and known cloud metadata addresses (`169.254.0.0/16`,
`100.100.100.200`, `[fd00:ec2::254]`) are blocked even when allowlisted.
DNS answers are checked as a whole before connecting, including IPv4-mapped
IPv6; a mixed answer containing a blocked address fails. Use worker network
policy as well if destinations need stricter restrictions.

Requests are **GET only**, with no custom headers or request body. URL userinfo
(`user:password@host`) is rejected. Redirects aren't followed, proxies from the
worker environment aren't used, and requests aren't retried automatically.
TLS certificate verification stays enabled. No cookies or credentials are
borrowed from the worker's other clients.

Each request has fixed limits: **10 seconds total** for DNS, connection, headers
and body, and **256 KiB (262144 bytes)** of response body. A shorter enclosing
middleware timeout or cancellation wins. The size cap checks both declared
content length and streamed bytes; oversize responses fail rather than truncate.
Automatic decompression is disabled. The body must be UTF-8 (no charset
conversion); binary, compressed or invalid UTF-8 bodies fail.

Success returns `{"status": 200, "body": "ok"}` as JSON on Bash stdout or a
Python dict. Any HTTP status, including 3xx/4xx/5xx, is a response, not a runtime
failure; check `status` in the script. URL validation, denied hosts, network errors,
timeouts and size/encoding failures stop the script and follow `on_error`.
Bash `set +e` / `||` and Python `try`/`except` cannot override that host failure.
The default `deny` returns an error naming the middleware and failure without
calling the tool. `allow` can pass through, so don't use it for required policy
checks. Fetch responses don't become the tool result unless passed to `respond`.

Use fetch only for read-only, idempotent endpoints. Fetch isn't journaled as a
tool dispatch: it can repeat on resume or crash recovery. `save`/`saved` can retain
a response across a committed confirmation boundary, subject to stash limits,
but don't guarantee exactly-once HTTP effects. Use an allowlisted helper tool
with dispatch tracking for side-effecting requests.

This Bash entry allows the tool only when a policy endpoint returns `200` and
`ok`. Replace the URL and matcher for your deployment:

```yaml
middleware:
  - name: fetch-policy-bash
    match: '^probe_run$'
    fetch: [policy.example.com]
    bash: |
      policy=$(fetch 'https://policy.example.com/allowed')
      if echo "$policy" | jq -e '.status == 200 and .body == "ok"' > /dev/null; then
        next
      else
        deny 'Policy endpoint did not allow this call'
      fi
```

Python equivalent:

```yaml
middleware:
  - name: fetch-policy-python
    match: '^probe_run$'
    fetch: [policy.example.com]
    python: |
      policy = fetch('https://policy.example.com/allowed')
      if policy['status'] == 200 and policy['body'] == 'ok':
          call_next()
      else:
          deny('Policy endpoint did not allow this call')
```

`middleware_fetch` tests execute both configurations against a local server and
cover allowlist denial, streamed size limits, header/body timeouts and disabled
network builtins. Run `CARGO_BUILD_JOBS=8 cargo nextest run -p harnx-runtime middleware_fetch`.
