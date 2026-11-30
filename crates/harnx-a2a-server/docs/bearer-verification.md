# A2A bearer token verification

[Documentation](../../../docs/README.md) · [harnx-a2a-server](../README.md)

Enable built-in bearer verification and configure its parameters.

## Built-in Bearer Token Verification

`harnx-a2a-server` can verify bearer tokens directly against a remote JWKS without requiring a verifying proxy upstream.

### Verification CLI Flags

All three flags are required together to enable verification:

| Flag | Value | Description |
|---|---|---|
| `--bearer-jwks-url <URL>` | JWKS URL | Remote JWKS endpoint URL to fetch RS256 public keys. Must use `https`; `http` is only accepted for loopback hosts (testing). Redirects are never followed. |
| `--bearer-issuer <ISSUER>` | Issuer string | Expected `iss` claim in the bearer token (for Forge: `forge/invocation-token`). Must be non-empty. |
| `--bearer-audience <AUDIENCE>` | Audience string | Expected `aud` claim in the bearer token (for Forge: `ari:cloud:ecosystem::app/<app id>`). Must be non-empty. Pinning audience is essential because all Forge apps share signing keys. |

### Verification Example

```sh
harnx-a2a-server \
  --agent jira=team/triage \
  --user-id-header forge-fit \
  --bearer-jwks-url https://forge.cdn.prod.atlassian-dev.net/.well-known/jwks.json \
  --bearer-issuer forge/invocation-token \
  --bearer-audience ari:cloud:ecosystem::app/d0d52620-3203-4cfa-8db5-f2587155f0dd
```

To require a valid token, configure `forge-fit` (or `bearer-claim:CLAIM`) as the only `--user-id-header` source alongside the verification flags:
- When an `Authorization: Bearer` token is present, the verification flags ensure it is verified. An invalid, expired, or unverified token fails closed immediately (HTTP 401 / JSON-RPC `-32000`) with no fallthrough to later sources.
- If a request lacks an `Authorization` header, resolution falls through to subsequent configured sources. Any additional `header:` or `cookie:` source would admit requests lacking a bearer token. With no other sources configured, requests without an `Authorization` header fail resolution and are rejected with HTTP 401.
- Omitting `--user-id-header` entirely runs the server in shared anonymous mode without identity checks.

### Verification Behavior and Parameters

- **Algorithm**: Pinned to `RS256`. Tokens specifying any other algorithm (such as `none` or symmetric `HS256`) are rejected immediately before key lookup.
- **JWKS Transport**: The JWKS URL must use `https`; an `http` URL fails startup unless the host is loopback (`127.0.0.1`, `::1`, `localhost`), which exists for tests. Redirects are never followed, so an endpoint can't be re-pointed or downgraded to a plaintext hop.
- **JWKS Cache and Key Rotation**: Keys are fetched lazily on the first bearer request and cached by key ID (`kid`) for at most 10 minutes after a successful fetch. An unknown `kid` or an expired cache triggers a refresh, even when the `kid` matches a cached key. Refetches are single-flight (concurrent requests share one fetch) and throttled to at most one attempt per 30 seconds, including failed or cancelled attempts, to prevent fetch storms. A refresh replaces the entire cached key set, rejecting rotated-out keys. Expired keys are never served if refresh fails: requests fail closed with no stale-key grace period, so a JWKS outage can't extend trust in a removed or compromised key. Verification resumes after a successful refresh, subject to the same throttle. JWKS requests time out after 5 seconds and response bodies are capped at 1 MiB.
- **JWKS Key Encoding**: RSA `n` and `e` values may carry trailing `=` padding. RFC 7518 says they're unpadded base64url, but Forge's JWKS pads them, so the padding is stripped before the key is built.
- **Claims Validation**:
  - `iss` must match `--bearer-issuer`.
  - `aud` must match `--bearer-audience`. Pinning `aud` is essential because all Forge apps share Atlassian signing keys.
  - `exp` is required; expired tokens are rejected.
  - `nbf` and `iat` are validated when present. Tokens issued in the future are rejected. A present `iat` that isn't a JSON number fails closed.
  - Clock-skew leeway for time claims is 10 seconds (tuned for FIT tokens with ~25-second lifespans).
- **Failure Behavior**:
  - Verification failures fail closed: HTTP 401 Unauthorized with JSON-RPC error code `-32000` and a static reason category (e.g. `bad bearer token signature`, `bearer token is expired`, `jwks fetch failed`).
  - No fallthrough: if a bearer source is selected and an `Authorization: Bearer` token is present, any verification or decoding failure rejects the request immediately. Subsequent identity sources are never tried.
  - Missing `Authorization` header or non-`Bearer` scheme falls through to the next configured identity source.
- **Logging**: JWKS fetch failures and invalid responses are logged at `warn` with a reason category, bounded by the 30-second refetch throttle. Rejection diagnostics, including invalid keys and `jwks unavailable (expired set, refresh throttled)`, are logged at `debug`. Request completion records still report the generic unauthorized error at `info` on `harnx_a2a_server::requests`.
- **Redaction**: Raw tokens, other claim values, and JWKS response payloads are never logged or echoed in error responses. The resolved identity (DN or claim string) is stored as the session or task owner and appears only at `debug` in caller-resolution logs.
- **Startup Validation**:
  - Setting any of `--bearer-jwks-url`, `--bearer-issuer`, or `--bearer-audience` without the others fails startup: `"--bearer-jwks-url, --bearer-issuer and --bearer-audience are all required to enable bearer token verification"`.
  - A non-https `--bearer-jwks-url` on a non-loopback host fails startup: `"--bearer-jwks-url must use https; http is only allowed on loopback hosts"`.
  - An empty or whitespace-only `--bearer-issuer` or `--bearer-audience` fails startup: `"--bearer-issuer must not be empty"` / `"--bearer-audience must not be empty"`.
  - Setting verification flags without a bearer source (`forge-fit` or `bearer-claim:CLAIM`) fails startup: `"bearer verification flags require a bearer identity source; configure --user-id-header forge-fit or bearer-claim:CLAIM"`.
