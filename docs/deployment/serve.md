# Deploying harnx-serve

[Documentation](../README.md) · [Deploy Harnx on Kubernetes](../kubernetes-deployment.md)

Deploy the HTTP frontend and configure its cluster connection.

## harnx-serve Deployment

`harnx-serve` provides the Web UI and HTTP endpoints (`/v1/embeddings`, `/v1/rerank`).

In Kubernetes, pass `--addr 0.0.0.0:8000` so pods and ingress controllers can reach the server (it defaults to `127.0.0.1:8000`).

Set `HARNX_SERVE_PUBLIC_URL` to the address users open the Web UI at, such as `https://harnx.example.com`. harnx-serve records each session's Web UI address so agents can link to it; without this setting it infers the address from each request's `X-Forwarded-Host`, `X-Forwarded-Proto` and `Host` headers, which only works when the ingress forwards the original host. Setting it later corrects the addresses inferred before.

To run `harnx-serve` against your external cluster, set `HARNX_NATS_SERVER=<name>` (e.g. `remote`) and mount `nats_servers/<name>.yaml` into the configuration directory (`HARNX_CONFIG_DIR`). The server reads connection parameters from that file, which can use `${HARNX_NATS_URL}` and `${HARNX_NATS_TOKEN}` expansion.

Setting only `HARNX_NATS_URL` and `HARNX_NATS_TOKEN` on a front-end no longer joins the cluster. When `HARNX_NATS_SERVER` is unset, `harnx-serve` treats sessions as local (`__local__`), ignores operator `HARNX_NATS_URL` and `HARNX_NATS_TOKEN` for its own routing, and self-hosts a local broker instead. In container environments without `nats-server` installed, that startup fails. Even if a local broker binary were present, sessions would stay confined to the pod instead of routing to your shared `harnx-worker` pool.

### Cluster configuration ConfigMap

The `config-volume` mounts `/etc/harnx/config` from the `harnx-config` ConfigMap. Provide `nats_servers/remote.yaml` inside that directory (matching `HARNX_NATS_SERVER=remote`). Using `${VAR}` expansion keeps credentials in secrets:

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: harnx-config
data:
  # Mounts into /etc/harnx/config/nats_servers/remote.yaml
  remote.yaml: |
    url: "${HARNX_NATS_URL}"
    token: "${HARNX_NATS_TOKEN}"
```

Keep `HARNX_NATS_URL` and `HARNX_NATS_TOKEN` in `env:` on the deployment: `remote.yaml` expands them at connection time, and child worker/tool-server processes still rely on them for transport.

### Deployment, Service, and Ingress manifest (Baked image)

The standard image `ghcr.io/dobesv/harnx:<version>` packages the Web UI at `/usr/local/share/harnx/web-assets` and sets `ENV HARNX_WEB_ASSETS=/usr/local/share/harnx/web-assets`. It serves the UI immediately with no extra volume mounts.

The manifest below enables the optional [separate attachment origin](#separate-attachment-origin) on port `8001` (`--attachment-addr 0.0.0.0:8001`). If you leave `HARNX_SERVE_ATTACHMENT_BASE` unset, omit `--attachment-addr`, the attachment env vars, the `attachments` port, and the `harnx-serve-attachments` Ingress. Both hosts need TLS: the example references certificate Secrets `harnx-tls` and `harnx-files-tls` (create them yourself or with cert-manager). If TLS terminates in front of the cluster instead, drop the `tls` blocks, but both hosts must still be served over HTTPS.

<a id="deployment-and-service-manifest-baked-image"></a>

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: harnx-serve
  labels:
    app: harnx-serve
spec:
  replicas: 1
  selector:
    matchLabels:
      app: harnx-serve
  template:
    metadata:
      labels:
        app: harnx-serve
    spec:
      containers:
        - name: harnx-serve
          image: ghcr.io/dobesv/harnx:0.1.0
          command:
            - harnx-serve
            - --addr
            - 0.0.0.0:8000
            - --attachment-addr
            - 0.0.0.0:8001
            - --healthz-addr
            - :8081
            - --metrics-addr
            - :8456
          env:
            - name: HARNX_SERVE_PUBLIC_URL
              value: https://harnx.example.com
            - name: HARNX_SERVE_ATTACHMENT_BASE
              value: https://harnx-files.example/
            - name: HARNX_SERVE_ATTACHMENT_SECRET
              valueFrom:
                secretKeyRef:
                  name: harnx-secrets
                  key: attachment-secret
            - name: HARNX_NATS_SERVER
              value: remote
            - name: HARNX_NATS_URL
              value: nats://nats.default.svc.cluster.local:4222
            - name: HARNX_NATS_TOKEN
              valueFrom:
                secretKeyRef:
                  name: harnx-secrets
                  key: nats-token
            - name: HARNX_CONFIG_DIR
              value: /etc/harnx/config
          ports:
            - containerPort: 8000
              name: http
            - containerPort: 8001
              name: attachments
            - containerPort: 8081
              name: healthz
            - containerPort: 8456
              name: metrics
          readinessProbe:
            httpGet:
              path: /healthz
              port: 8081
            initialDelaySeconds: 2
            periodSeconds: 5
          volumeMounts:
            - name: config-volume
              mountPath: /etc/harnx/config
              readOnly: true
      volumes:
        - name: config-volume
          configMap:
            name: harnx-config
            items:
              - key: remote.yaml
                path: nats_servers/remote.yaml
---
apiVersion: v1
kind: Service
metadata:
  name: harnx-serve
  labels:
    app: harnx-serve
spec:
  type: ClusterIP
  selector:
    app: harnx-serve
  ports:
    - name: http
      port: 8000
      targetPort: 8000
    - name: attachments
      port: 8001
      targetPort: 8001
    - name: metrics
      port: 8456
      targetPort: 8456
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: harnx-serve
spec:
  tls:
    - hosts:
        - harnx.example.com
      secretName: harnx-tls
  rules:
    - host: harnx.example.com
      http:
        paths:
          - path: /
            pathType: Prefix
            backend:
              service:
                name: harnx-serve
                port:
                  name: http
---
# A separate Ingress so access logging can be turned off for the attachment
# host alone: its paths carry live signed links.
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: harnx-serve-attachments
  annotations:
    nginx.ingress.kubernetes.io/enable-access-log: "false"
spec:
  tls:
    - hosts:
        - harnx-files.example
      secretName: harnx-files-tls
  rules:
    - host: harnx-files.example
      http:
        paths:
          - path: /
            pathType: Prefix
            backend:
              service:
                name: harnx-serve
                port:
                  name: attachments
```

## Separate attachment origin

When `HARNX_SERVE_ATTACHMENT_BASE` (`--attachment-base` / `serve_attachment_base`) is unset, `GET /v1/cid/<cid>?preview` and `?preview=2` serve `text/html` inline on the primary origin without a `Content-Security-Policy` sandbox so interactive mockups work, which exposes the primary origin's cookies, `localStorage`, and `/v1/agents` API to scripts inside that HTML. Setting an attachment base moves previews of non-allowlisted types (`text/html`, `image/svg+xml`, `application/pdf`, `application/octet-stream`, and unknown types) onto a second listener bound to `--attachment-addr` (`HARNX_SERVE_ATTACHMENT_ADDR` / `serve_attachment_addr`, default `127.0.0.1:8001`). Safe allowlisted types—raster images (`image/png`, `image/jpeg`, `image/gif`, `image/webp`), any `text/*` other than `text/html`, and structured-data types (`application/json`, `application/ld+json`, `application/xml`, `application/yaml`, `application/x-yaml`, `application/toml`)—and all non-preview `/v1/cid` downloads or in-page fetches stay on the primary origin.

### Configuration and secret sharing

- **`serve_public_url` is required:** Set `HARNX_SERVE_PUBLIC_URL` (or `--public-url` / `serve_public_url`) whenever an attachment base is set. Startup fails without it because `harnx-serve` checks that the two hosts differ and redirects expired links back to the primary origin.
- **Root origin only:** `HARNX_SERVE_ATTACHMENT_BASE` must be `https://` (or loopback `http://` for local testing) with path `/`, and no credentials, query, fragment, or wildcards (`*`).
- **Shared signing secret:** Provide at least 32 bytes (UTF-8 after trimming, no control characters) through either `HARNX_SERVE_ATTACHMENT_SECRET` (for example via `secretKeyRef`, shown above) or a mounted file via `HARNX_SERVE_ATTACHMENT_SECRET_FILE` / `--attachment-secret-file` (at most 4 KiB). Setting both a direct secret and a file, or setting an address or secret without a base, fails startup. Every `harnx-serve` replica must use the exact same secret so signed redirects minted by one pod verify on another.
- **Bind address:** Like `--addr`, `--attachment-addr` defaults to loopback (`127.0.0.1:8001`). Pass `--attachment-addr 0.0.0.0:8001` in Kubernetes so the Service and Ingress can reach the second listener.

### Domain isolation, cookies, and ingress

- **Hard requirement — no shared cookies:** The attachment host **must never** receive primary-origin cookies (such as SSO or `oauth2-proxy` session cookies). Do not set cookies with a `Domain` attribute covering both hosts (for example `Domain=.example.com` across `harnx.example.com` and `files.example.com`).
- **Use a separate registrable domain:** Pick an unrelated domain such as `harnx-files.example`, not a subdomain of a cookie-bearing parent domain (`files.harnx.example.com`), because a subdomain can read or overwrite parent-domain cookies. `harnx-serve` rejects using the same hostname as `serve_public_url` even on a different port, because browsers do not isolate cookies by port.
- **Preserve the `Host` header:** The attachment listener compares the request's `:authority` or `Host` hostname (case-insensitive, ignoring port) against `HARNX_SERVE_ATTACHMENT_BASE` and returns `404` on mismatch or missing host. Configure your ingress or reverse proxy to forward the original `Host` header (the default for `ingress-nginx`).
- **Required — no attachment-host paths in access logs:** Signed links are bearer credentials: the path (`/v1/cid/<exp>/<sig>/<encoded-cid>`) grants access to the attachment for up to 10 minutes. `harnx-serve` itself logs only `/v1/cid/<redacted>`. Before serving previews, disable access logs for the attachment host or redact its paths in your ingress, reverse proxy, and CDN logs. With `ingress-nginx`, put the attachment host on its own Ingress with `nginx.ingress.kubernetes.io/enable-access-log: "false"`, as in the example above; that annotation applies to every host on the Ingress, which is why the primary host stays on a separate one.
- **Optional edge auth (`oauth2-proxy`):** The signed path token is the credential for the attachment listener, so `oauth2-proxy` is not required on the attachment host. You may still front the attachment domain with `oauth2-proxy` as optional defense in depth—provided it uses its own isolated cookie domain and never shares cookies with the primary domain.
- **Sharing a host with `harnx-review`:** `harnx-serve`'s attachment base is root-only (`/`). To share one attachment hostname with [`harnx-review`](review.md#plan-review), keep `HARNX_SERVE_ATTACHMENT_BASE` at `/` (for example `https://harnx-files.example/`), configure a path prefix on `harnx-review` (`--attachment-base https://harnx-files.example/review/`), and route `/v1/cid/` to `harnx-serve` (`8001`) and `/review/` to `harnx-review` (`8087`) at ingress.

### Expiry bounce, clocks, and cache rollout

- **10-minute links and automatic refresh:** Signed attachment links expire after 10 minutes (`600` seconds). Reloading an open attachment tab after expiry bounces via `303 See Other` back to `<serve_public_url>/v1/cid/<encoded-cid>?preview=refresh` (preserving any path prefix in `serve_public_url`), where the primary origin re-authorizes the user and redirects to a fresh signed link. Only a replica with an attachment base treats `?preview=refresh` as a preview; any other replica, including one running an older version, serves it as a sandboxed download, so the bounce never runs the HTML on the primary origin. Tampered or malformed links receive `404`.
- **Keep replica clocks synced (NTP):** Run NTP on nodes hosting `harnx-serve` replicas. Clock skew can expire links early or make a freshly minted link look expired on another replica, causing a redirect bounce loop until the browser aborts the chain.
- **Expired proxy sessions:** If the user's SSO/proxy session on the primary host has expired when an attachment link bounces back for refresh, existing primary-host proxy behavior applies: whether login returns the user to the attachment URL depends on your proxy.
- **Rollout and rollback order:** First upgrade every replica to a version with this feature, with the attachment base still unset. Then, with the attachment Service port and Ingress in place, set the same `HARNX_SERVE_ATTACHMENT_BASE` and secret on every replica in one rollout. While that rollout runs, replicas without the base keep serving `?preview=2` HTML on the primary origin as before, the attachment Service may route a signed link to a replica that isn't listening on `8001` yet (the browser gets a gateway error; retry once the rollout finishes), and an expired-link bounce (`?preview=refresh`) that lands on such a replica gets a sandboxed download, never primary-origin HTML. To roll back, unset the base on every replica (or roll back the version) before removing the attachment Ingress; open attachment tabs then stop refreshing, and the bounce still fails closed.
- **Rollout caveat for cached rules-off previews:** Before this feature (when access rules were disabled), `?preview` and `?preview=2` media responses on the primary origin were served with `Cache-Control: public, max-age=31536000, immutable`. The `303` redirect itself is never cached (`Cache-Control: private, no-store`), so isolation takes effect on new fetches that reach `harnx-serve`. Purge CDN or shared proxy caches on cutover; note that purging shared caches does not clear previews already cached in users' browsers, which remain served from browser cache on the primary origin until they expire or the user clears their cache.

---
