# Deploy Harnx on Kubernetes

[Documentation](README.md)

Deploy the frontend, worker pool, NATS, and tool servers as separate components. Use the overview first, then the manifest reference for the component you are deploying.

| I want to… | Read |
| --- | --- |
| Check prerequisites, NATS routing, ingress, versions, and startup diagnostics | [Kubernetes architecture and diagnostics](deployment/overview.md) |
| Deploy the HTTP frontend and configure its cluster connection | [Deploying harnx-serve](deployment/serve.md) |
| Choose baked assets or an OCI image volume for split assets | [Deploying Web UI assets](deployment/web-assets.md) |
| Deploy and scale session execution workers | [Deploying worker pools](deployment/workers.md) |
| Plan the timing receipt cutover and rollback boundaries | [Timing receipt compatibility rollout](deployment/timing-rollout.md) |
| Run the Slack gateway against the cluster's workers | [Deploying the Slack gateway](deployment/slack-gateway.md) |
| Deploy native tool servers and the Kubernetes sandbox gateway | [Deploying tool servers](deployment/tools.md) |
| Deploy the review tool server on shared NATS (permissions, workers, private ingress, Kubernetes manifests) | [Deploying harnx-review](deployment/review.md) |

## Section index

Existing section links are kept here; each link opens the topic page.

- <a id="architecture"></a>[Architecture](deployment/overview.md#architecture)
- <a id="prerequisites"></a>[Prerequisites](deployment/overview.md#prerequisites)
- <a id="nats-connection-configuration"></a>[NATS Connection Configuration](deployment/overview.md#nats-connection-configuration)
- <a id="harnx-serve-deployment"></a>[harnx-serve Deployment](deployment/serve.md#harnx-serve-deployment)
  - <a id="cluster-configuration-configmap"></a>[Cluster configuration ConfigMap](deployment/serve.md#cluster-configuration-configmap)
  - <a id="deployment-and-service-manifest-baked-image"></a>[Deployment and Service manifest (Baked image)](deployment/serve.md#deployment-and-service-manifest-baked-image)
- <a id="web-ui-assets-two-deployment-paths"></a>[Web UI Assets: Two Deployment Paths](deployment/web-assets.md#web-ui-assets-two-deployment-paths)
  - <a id="path-1-baked-image-simplest-works-on-any-kubernetes-version"></a>[Path 1: Baked image (simplest, works on any Kubernetes version)](deployment/web-assets.md#path-1-baked-image-simplest-works-on-any-kubernetes-version)
  - <a id="path-2-oci-image-volume-kubernetes-133-split-assets"></a>[Path 2: OCI image volume (Kubernetes 1.33+, split assets)](deployment/web-assets.md#path-2-oci-image-volume-kubernetes-133-split-assets)
- <a id="harnx-worker-deployment-scalable-execution-pool"></a>[harnx-worker Deployment (Scalable Execution Pool)](deployment/workers.md#harnx-worker-deployment-scalable-execution-pool)
  - <a id="critical-configuration-requirements"></a>[Critical configuration requirements](deployment/workers.md#critical-configuration-requirements)
  - <a id="worker-deployment-manifest"></a>[Worker Deployment manifest](deployment/workers.md#worker-deployment-manifest)
  - <a id="customizing-agent-packages-pantheonpatchyaml"></a>[Customizing agent packages (pantheon.patch.yaml)](deployment/workers.md#customizing-agent-packages-pantheonpatchyaml)
  - <a id="validating-the-config-before-it-ships"></a>[Validating the config before it ships](deployment/workers.md#validating-the-config-before-it-ships)
- <a id="timing-receipt-compatibility-cutover-and-rollback"></a>[Timing receipt compatibility cutover and rollback](deployment/timing-rollout.md#timing-receipt-compatibility-cutover-and-rollback)
  - <a id="scope-and-release-gates"></a>[Scope and release gates](deployment/timing-rollout.md#scope-and-release-gates)
  - <a id="full-stop-upgrade"></a>[Full-stop upgrade](deployment/timing-rollout.md#full-stop-upgrade)
  - <a id="rollback-retain-compatible-readers"></a>[Rollback: retain compatible readers](deployment/timing-rollout.md#rollback-retain-compatible-readers)
  - <a id="receipt-bearing-verification"></a>[Receipt-bearing verification](deployment/timing-rollout.md#receipt-bearing-verification)
- <a id="tool-servers"></a>[Tool Servers](deployment/tools.md#tool-servers)
  - <a id="stateless-tools-harnx-time-tools"></a>[Stateless tools: harnx-time-tools](deployment/tools.md#stateless-tools-harnx-time-tools)
  - <a id="filesystem-and-shell-tools-use-sandbox-gateway"></a>[Filesystem and shell tools: use sandbox gateway](deployment/tools.md#filesystem-and-shell-tools-use-sandbox-gateway)
  - <a id="external-mcp-servers-harnx-mcp-bridge"></a>[External MCP servers: harnx-mcp-bridge](deployment/tools.md#external-mcp-servers-harnx-mcp-bridge)
- <a id="startup-diagnostics"></a>[Startup Diagnostics](deployment/overview.md#startup-diagnostics)
- <a id="version-pinning"></a>[Version Pinning](deployment/overview.md#version-pinning)
- <a id="a2a-backends-behind-ingress"></a>[A2A backends behind ingress](deployment/overview.md#a2a-backends-behind-ingress)
