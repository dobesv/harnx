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

### Deployment and Service manifest (Baked image)

The standard image `ghcr.io/dobesv/harnx:<version>` packages the Web UI at `/usr/local/share/harnx/web-assets` and sets `ENV HARNX_WEB_ASSETS=/usr/local/share/harnx/web-assets`. It serves the UI immediately with no extra volume mounts.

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
            - --healthz-addr
            - :8081
            - --metrics-addr
            - :8456
          env:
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
    - name: metrics
      port: 8456
      targetPort: 8456
```

---
