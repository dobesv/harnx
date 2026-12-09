# Deploying Web UI assets

[Documentation](../README.md) · [Deploy Harnx on Kubernetes](../kubernetes-deployment.md)

Choose baked assets or an OCI image volume for split assets.

The manifest below reuses `harnx-config` and `harnx-secrets` from the
[frontend deployment](serve.md#cluster-configuration-configmap). Pin the server
and asset images to the same release; see [Version Pinning](overview.md#version-pinning).
For asset detection failures, see [Startup Diagnostics](overview.md#startup-diagnostics).

## Web UI Assets: Two Deployment Paths

### Path 1: Baked image (simplest, works on any Kubernetes version)

Run `ghcr.io/dobesv/harnx:<version>`. The Web UI files are baked into `/usr/local/share/harnx/web-assets` and `HARNX_WEB_ASSETS` is preset in the image environment. No extra configuration, volumes, or init containers are required.

### Path 2: OCI image volume (Kubernetes 1.33+, split assets)

On Kubernetes clusters with the `ImageVolume` feature gate enabled (beta in Kubernetes 1.33+), you can mount `ghcr.io/dobesv/harnx-web-assets:<version>` directly as a read-only OCI image volume.

The standalone assets image is built `FROM scratch` containing only static files at `/web-assets`. Because Kubernetes mounts the image filesystem directly into the container, no shell, utilities, init containers, or copy steps are needed:

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: harnx-serve-image-volume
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
            - name: HARNX_WEB_ASSETS
              value: /web-assets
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
            - name: web-assets-volume
              mountPath: /web-assets
              readOnly: true
            - name: config-volume
              mountPath: /etc/harnx/config
              readOnly: true
      volumes:
        - name: web-assets-volume
          image:
            reference: ghcr.io/dobesv/harnx-web-assets:0.1.0
            pullPolicy: IfNotPresent
        - name: config-volume
          configMap:
            name: harnx-config
            items:
              - key: remote.yaml
                path: nats_servers/remote.yaml
```

---
