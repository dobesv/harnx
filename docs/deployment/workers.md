# Deploying worker pools

[Documentation](../README.md) · [Deploy Harnx on Kubernetes](../kubernetes-deployment.md)

Deploy and scale session execution workers.

## harnx-worker Deployment (Scalable Execution Pool)

`harnx-worker` processes execute agent turns, run tool loops, and manage model communication. Workers connect to NATS JetStream, join a shared work queue (`WORK_NOTIFY_<cluster>`), and lease sessions via the `harnx_leases` key-value bucket. Multiple worker pods can run concurrently.

### Critical configuration requirements

A Kubernetes worker pod requires three distinct configuration settings:

1. **`--cluster prod`**: Specifies the session connection cluster profile (`nats_servers/prod.yaml`) used for leases, session logs, and worker coordination.
2. **`HARNX_NATS_URL` and `HARNX_NATS_TOKEN`** (or `HARNX_NATS_USER` and `HARNX_NATS_PASSWORD`, on a broker that names its users): **Mandatory in the pod environment.** Tool discovery is a separate connection that does not read `nats_servers/<cluster>.yaml`. It resolves connection settings strictly from the worker's own process environment. If these variables are omitted, session execution connects, but tool discovery fails.
3. **`HARNX_SERVER_SCOPE=shared`**: Workers and independently deployed tool servers must share the same scope identifier to discover one another.

In Kubernetes, leave `--manage-servers` off (the default). Workers do not spawn local subprocesses for tools; tool servers run in their own containers.

### Worker Deployment manifest

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: harnx-worker
  labels:
    app: harnx-worker
spec:
  replicas: 3
  selector:
    matchLabels:
      app: harnx-worker
  template:
    metadata:
      labels:
        app: harnx-worker
    spec:
      containers:
        - name: harnx-worker
          image: ghcr.io/dobesv/harnx:0.1.0
          command:
            - harnx-worker
            - --cluster
            - prod
            - --worker-id
            - $(POD_NAME)
            - --healthz-addr
            - :8081
            - --metrics-addr
            - :8456
          env:
            - name: POD_NAME
              valueFrom:
                fieldRef:
                  fieldPath: metadata.name
            - name: HARNX_SERVER_SCOPE
              value: shared
            - name: HARNX_NATS_URL
              value: nats://nats.default.svc.cluster.local:4222
            - name: HARNX_NATS_TOKEN
              valueFrom:
                secretKeyRef:
                  name: harnx-secrets
                  key: nats-token
            - name: HARNX_CONFIG_DIR
              value: /etc/harnx/config
            - name: ANTHROPIC_API_KEY
              valueFrom:
                secretKeyRef:
                  name: harnx-secrets
                  key: anthropic-api-key
          ports:
            - containerPort: 8081
              name: healthz
            - containerPort: 8456
              name: metrics
          readinessProbe:
            httpGet:
              path: /healthz
              port: 8081
            initialDelaySeconds: 5
            periodSeconds: 10
          volumeMounts:
            - name: config-volume
              mountPath: /etc/harnx/config
              readOnly: true
      volumes:
        - name: config-volume
          configMap:
            name: harnx-config
```

### Customizing agent packages (pantheon.patch.yaml)

When running agent packages such as Pantheon in Kubernetes, agents often need cluster-specific tools, proxy settings, or git credential instructions. The package provides a cluster-agnostic baseline, while environment customizations live in a patch file sibling to the package directory: `<config_dir>/packages/pantheon.patch.yaml`.

To apply this patch in Kubernetes, mount the patch file into the `harnx-worker` container via a ConfigMap volume:

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: harnx-pantheon-patch
data:
  pantheon.patch.yaml: |
    agents:
      - 'if .name == "atlas" then .use_tools += ["cluster_k8s_tools"] end'
      - 'if .name == "clio" then .prompt += "\n\n## Cluster git\nUse the credentials mounted at /etc/git-creds/helper." end'
```

Add the volume and mount to your `harnx-worker` deployment:

```yaml
          volumeMounts:
            - name: config-volume
              mountPath: /etc/harnx/config
              readOnly: true
            - name: pantheon-patch
              mountPath: /etc/harnx/config/packages/pantheon.patch.yaml
              subPath: pantheon.patch.yaml
              readOnly: true
      volumes:
        - name: config-volume
          configMap:
            name: harnx-config
        - name: pantheon-patch
          configMap:
            name: harnx-pantheon-patch
```

See [Customizing pantheon agents for your environment](../../packages/pantheon/README.md#customizing-pantheon-agents-for-your-environment) in `packages/pantheon/README.md` for full patch syntax, filter examples, and variable override rules.

### Validating the config before it ships

Run `harnx validate` in the CI of the repository that holds these ConfigMaps,
so a misspelled key, a patch that fails or an agent naming a tool that doesn't
exist fails the pull request instead of showing up in a worker's logs. The
tool servers here run as their own Deployments, so CI checks a temporary
config directory that adds `tool_servers/*.yaml` entries for them. See
[Checking a cloud deployment in CI](../configuration/validation.md#checking-a-cloud-deployment-in-ci)
for the workflow.

---
