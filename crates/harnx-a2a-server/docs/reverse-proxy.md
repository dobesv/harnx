# A2A reverse proxy deployment

[Documentation](../../../docs/README.md) · [harnx-a2a-server](../README.md)

Configure a trusted reverse proxy or Atlassian Forge manifest.

## Deploying Behind a Reverse Proxy

In production, run `harnx-a2a-server` behind a reverse proxy (such as Nginx, Envoy, or Cloudflare).

### Reverse Proxy Responsibilities

1. **Authentication and token verification**: For bearer tokens, built-in verification (`--bearer-jwks-url`, `--bearer-issuer`, `--bearer-audience`) is recommended. If you verify tokens at the reverse proxy instead, configure bearer sources (`forge-fit`, `bearer-claim:CLAIM`) without verification flags; the server will operate in decode-only mode and trust the upstream proxy's validation.
2. **Strip or overwrite identity sources**: When `--user-id-header`, `--group-header`, or `--role-header` are configured, the proxy **must strip or overwrite** the selected headers or cookies on incoming requests from clients. Cookies must contain a proxy-verified user ID, not a token or client-supplied identity. The server doesn't verify cookie signatures.
3. **Disable SSE response buffering**: Streaming responses use Server-Sent Events (`text/event-stream`). The proxy must disable buffer accumulation (e.g. `proxy_buffering off` in Nginx; `X-Accel-Buffering: no` is emitted by the server).
4. **Long route timeouts**: Remote agent turns can run for several minutes. Set proxy read and send timeouts to at least **900 seconds** (15 minutes), matching Forge's SSE stream allowance.
5. **Base URL configuration**: Set `--public-base-url https://agents.example.com` or pass standard forwarding headers (`Host`, `X-Forwarded-Proto`, `X-Forwarded-Host`) so Agent Cards generate reachable public URLs. Set `--public-base-url` in production so the card origin does not depend on request headers.

### Trust Model

Bearer token configuration has two distinct parts:
1. **Identity extraction**: Bearer identity sources (`forge-fit` and `bearer-claim:CLAIM`, configured via `--user-id-header`) read caller identity from the `Authorization: Bearer` token.
2. **Token verification**: Cryptographic verification flags (`--bearer-jwks-url`, `--bearer-issuer`, `--bearer-audience`) validate token signatures and claims against the issuer's JWKS.

**Recommended approach: built-in verification.** The server verifies RS256 signatures against the JWKS endpoint, validates `iss`, `aud`, and `exp`, and checks `nbf`/`iat`. When verifying Forge tokens (whether built-in or at an upstream proxy), **pinning the audience (`aud`) is critical for security**. All Atlassian Forge apps share the same signing keys and JWKS endpoint (`https://forge.cdn.prod.atlassian-dev.net/.well-known/jwks.json`). A token signed by Atlassian is cryptographically valid for any Forge app; only matching `aud` against your app's specific ARI (`ari:cloud:ecosystem::app/<app id>`) prevents tokens from other Forge apps from authenticating against your server.

**AWS ALB cannot verify Forge Invocation Tokens.** ALB rejects a `jwt-validation` listener configuration whose `Issuer` isn't a URL, so it can't be configured for the FIT issuer `forge/invocation-token`. For Forge deployments, use the server's built-in verification.

**Alternative: reverse proxy verification (decode-only mode).** When verification flags are omitted, bearer sources operate in decode-only mode, parsing token payloads without verifying cryptographic signatures or expiration. This is safe only when `harnx-a2a-server` runs in a private network behind a reverse proxy that verifies every incoming token before forwarding requests, with nothing else able to reach the server. If unauthenticated traffic reaches the server directly in decode-only mode, callers can forge identities by sending arbitrary JWT payloads.

### Nginx Configuration Example

```nginx
upstream harnx_a2a {
    server 127.0.0.1:3020;
    keepalive 32;
}

server {
    listen 443 ssl http2;
    server_name agents.example.com;

    # SSL configuration omitted for brevity...

    location / {
        # 1. Reverse proxy to harnx-a2a-server
        proxy_pass http://harnx_a2a;
        proxy_http_version 1.1;

        # 2. Forwarded base URL headers (explicitly overwrite client values)
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;

        # 3. User identity header handling:
        # Strip any client-supplied header and inject the verified identity from auth
        proxy_set_header X-User-Id $authenticated_user_id;

        # 4. SSE streaming settings
        proxy_buffering off;
        proxy_cache off;
        proxy_set_header Connection '';
        chunked_transfer_encoding off;

        # 5. Route timeouts >= 900 seconds
        proxy_connect_timeout 60s;
        proxy_send_timeout 900s;
        proxy_read_timeout 900s;
    }
}
```

## Atlassian Forge Manifest Example

To connect Jira Remote Agents via Forge, define a `rovo:agentConnector` module in your Forge `manifest.yml`. References:
- [Rovo Agent Connector module reference](https://developer.atlassian.com/platform/forge/manifest-reference/modules/rovo-agent-connector/)
- [Integrate remote agents with Jira](https://developer.atlassian.com/platform/forge/remote-agents-in-jira/)

```yaml
modules:
  rovo:agentConnector:
    - key: harnx-jira-agent
      name: Harnx Jira Assistant
      description: Autonomous agent powered by harnx
      productContexts:
        - jira
      protocols:
        agent2Agent:
          version: '1.0'
          jsonRpcTransport:
            endpoint: a2a-endpoint
            streaming: true

  endpoint:
    - key: a2a-endpoint
      remote: harnx-agent-remote
      route: /

remotes:
  - key: harnx-agent-remote
    baseUrl: https://a2a.example.com/agents/jira
    operations:
      - compute
```
