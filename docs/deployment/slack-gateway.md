# Deploying the Slack gateway

[Documentation](../README.md) · [Deploy Harnx on Kubernetes](../kubernetes-deployment.md)

Run `harnx-slack-gateway` next to a worker pool, so that agents of the cluster answer in Slack. [Chat with agents in Slack](../slack-gateway.md) explains the Slack app, the settings and the access rules.

The gateway takes no requests from outside, so it needs no Service and no Ingress. It opens connections to Slack and to NATS. It keeps everything it has to remember in NATS, so it needs no volume of its own.

## Upgrade the workers first

The gateway hears of new text through notices that the workers send. Workers of a release before the one that brought the gateway send none. Prompts sent from elsewhere, and what follows a hand-off, then show up in Slack only after up to 15 minutes, when the gateway looks for sessions it missed. So deploy that release to all workers of the cluster before you start the gateway. For later releases, upgrade the workers before the gateway too.

A new release of the gateway can store how far a thread is in a way that an older one can't read. The older one then leaves that thread to replicas of the new release, and logs `the record … can't be read`. If you go back to the older release, such a thread shows nothing new until you upgrade again.

## Manifest

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: harnx-slack-gateway
data:
  access.yaml: |
    rules:
      - agents: [helper]
        users: ["slack:T0123ABCD:*"]
---
apiVersion: v1
kind: Secret
metadata:
  name: harnx-slack-gateway
stringData:
  bot-token: xoxb-...
  app-token: xapp-...
  shared.yaml: |
    url: nats://nats.default.svc.cluster.local:4222
    user: slack_gateway
    password: "..."
    replicas: 3
    agents:
      - name: helper
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: harnx-slack-gateway
spec:
  replicas: 2
  strategy:
    rollingUpdate:
      maxSurge: 1
      maxUnavailable: 0
  selector:
    matchLabels:
      app: harnx-slack-gateway
  template:
    metadata:
      labels:
        app: harnx-slack-gateway
    spec:
      terminationGracePeriodSeconds: 35
      containers:
        - name: harnx-slack-gateway
          image: ghcr.io/dobesv/harnx:<version>
          command:
            - harnx-slack-gateway
            - --cluster=shared
            - --default-agent=helper
            - --web-url=https://harnx.example.com
            - --bot-token-file=/etc/harnx/slack/bot-token
            - --app-token-file=/etc/harnx/slack/app-token
            - --healthz-addr=:8081
            - --metrics-addr=:8456
          env:
            - name: HARNX_CONFIG_DIR
              value: /etc/harnx/config
          ports:
            - containerPort: 8081
              name: healthz
            - containerPort: 8456
              name: metrics
          readinessProbe:
            httpGet:
              path: /healthz
              port: healthz
            periodSeconds: 5
          volumeMounts:
            - name: config
              mountPath: /etc/harnx/config
              readOnly: true
            - name: slack
              mountPath: /etc/harnx/slack
              readOnly: true
      volumes:
        - name: config
          projected:
            sources:
              - configMap:
                  name: harnx-slack-gateway
              - secret:
                  name: harnx-slack-gateway
                  items:
                    - key: shared.yaml
                      path: nats_servers/shared.yaml
        - name: slack
          secret:
            secretName: harnx-slack-gateway
            items:
              - key: bot-token
                path: bot-token
              - key: app-token
                path: app-token
```

- `agents` in `nats_servers/shared.yaml` lists the agents people may name. The workers have the agents themselves, and the gateway only needs the names. See [Agent Catalog](../nats/workers.md#agent-catalog-static-discovery).
- `replicas` is the number of copies NATS keeps of what the gateway stores. Set it to what the workers use. The gateway doesn't change the stream `HARNX_SLACK_EVENTS` once it exists. To give it more copies later, run `nats stream edit HARNX_SLACK_EVENTS --replicas 3`.
- Tokens, access rules and `users.yaml` are read once at the start. Restart the gateway after a change.

## Replicas

Run two or more. They share the work, and another one goes on with an answer when one stops: at once after an orderly stop, and after about 30 seconds when one was killed.

**Slack allows an app 10 connections in all.** Each replica opens 2, so 5 replicas are the most, counting the extra one of a rolling update. With `maxSurge: 1` that leaves 4. For more replicas, set `--connections 1`. A replica that Slack gives no connection isn't ready.

More replicas follow more threads at the same time, 50 each unless you set `--max-threads`. They don't raise Slack's own limits, which count for the whole app in a workspace.

One NATS account can serve one Slack app only, because all gateways of an account share one stream of messages. Give a second app an account of its own.

## Readiness and shutdown

`/healthz` answers `200` while NATS is connected and at least one connection to Slack is up. That says nothing about the bot token, which connections don't need. So the gateway asks Slack about it once at the start, before it connects to NATS. If Slack doesn't take the token, the process ends with an error that names the setting and Slack's error code, and a rolling update keeps the old replicas. If Slack can't be reached, limits the rate or has another problem, the gateway logs a warning and starts.

`/healthz` turns to `503` when NATS or the last connection to Slack is lost, and back when it returns. The gateway reconnects by itself, so don't use `/healthz` as a `livenessProbe`: during an outage of Slack that would restart all replicas again and again.

If a part of the gateway fails for good, the process stops in order and exits with an error, so that Kubernetes starts it again.

After SIGTERM, the gateway stops being ready, closes its connections to Slack, saves and acknowledges the messages it has just received, lets running work finish and hands its threads over to the other replicas. This takes less than 25 seconds even when neither Slack nor NATS answers, and well under a second when nothing is going on. Exporting the last [traces](../tracing.md) can add 5 seconds. Give the pod a grace period of 30 seconds or more, 35 when it exports traces. A pod that is killed earlier loses no answer, but its threads wait about 30 seconds, and [the last piece of a text can appear twice](../slack-gateway.md#when-something-goes-wrong).

A message that arrives in the very moment a replica stops can wait up to 30 seconds before another one takes it.

## NATS permissions

If your NATS users have restricted permissions, give the gateway a user of its own. [`nats-permissions.conf`](../../crates/harnx-slack-gateway/tests/it/data/nats-permissions.conf) has the complete list, as a `nats-server` config that tests run a gateway with. Take the user `slack_gateway` from that file, change its password, and replace `shared` with the name of your cluster everywhere: in what the user may update, in the subject that wakes workers, and in the deny list.

What the permissions are for:

| Subjects | Purpose |
| --- | --- |
| `harnx.slack_events.>`, and requests and acknowledgements for `HARNX_SLACK_EVENTS` | Slack messages that wait to be handled |
| `$KV.harnx_slack.>` | Which session a thread belongs to, and how much of the session it shows |
| `harnx.session_notices.slack.*`, and requests and acknowledgements for `HARNX_SESSION_NOTICES` | Notices that a followed session has something new |
| `$KV.harnx_sessions.>`, `harnx.session.*.metadata.invalidated` | Creating sessions, and listening to them |
| `$KV.harnx_leases.>` | Leases, so that only one replica writes to a thread |
| `slog.>`, `sessions.*.log`, `cluster.shared.sessions.notify` | Adding prompts to a session, and waking a worker |
| `sessions.*.events` (subscribe) | Live text |
| `$JS.API.STREAM.CREATE.*`, `$JS.API.STREAM.INFO.*` | Opening streams and buckets, and creating those that are missing |
| `$JS.API.STREAM.UPDATE` for `KV_harnx_slack`, `KV_harnx_leases`, `KV_harnx_sessions` and `WORK_NOTIFY_shared` | Bringing the settings of these up to date, for example after you raised `replicas` |
| `$JS.API.STREAM.MSG.GET.*`, `$JS.API.CONSUMER.*`, `$JS.API.DIRECT.GET` for three buckets, `$JS.FC.>`, `_INBOX.>` | Reading session logs, streams and buckets |

### What this login can do

**Whoever has this login can read and change every session in the NATS account.** Streams of session logs get their names at runtime, and a NATS wildcard can't match a part of a name. So the list can't be limited to the sessions of the gateway. In detail, the user can:

- read all session logs, session records, leases and stored Slack messages, and follow the live text of any session
- write prompts and other entries to any session's log, and wake the workers of the gateway's cluster
- write and delete all session records and all leases. That can take a running session away from its worker, or give a session another owner
- change the settings of the four streams it may update, for example so that session records expire
- read any stream that the deny list doesn't name, such as those of your own programs in the same account
- delete consumers of any stream that the deny list doesn't name. Whoever uses such a consumer may then get messages twice or not at all
- read the answers that NATS sends to other clients, because all inboxes begin with `_INBOX.`

The deny list closes the plans, attachments, tool credentials, reviews and other harnx streams that the gateway doesn't need, and the queue of prompts. It has to name each of them. If other programs or other harnx clusters (`WORK_NOTIFY_<cluster>`) use the account, add their streams in the same way.

**The deny list prevents accidents, but doesn't stop an attacker.** The user has to be able to create streams under any name, and NATS doesn't check where a new stream gets its messages. So someone with this login can create a stream that copies the plans or the tool credentials and read that, or one that passes messages on to a subject the user may not write to.

So give the login only to the gateway, and to people who may administer all of harnx in this account. Keep it in a Secret that only they can read, and don't use it for monitoring or for other programs. What must stay safe from the gateway belongs in another NATS account.

### When a permission is missing

A missing permission rarely looks like one. Text may come only at the end of a turn, or a thread may stay silent. Look for `Publish Violation` and `Subscription Violation` in the log of nats-server; each line names the user and the subject.

[JetStream Resources](../nats/storage.md#jetstream-resources) describes the stream and the bucket.

## What to watch

The [metrics of the gateway](../metrics.md#slack-gateway) tell whether people wait. These three are a good start for alerts:

- `harnx_slack_events_waiting` stays above zero: messages aren't handled.
- `harnx_slack_events_total{result="given_up"}` grows: messages failed for 15 minutes. The people who sent them were told, unless Slack didn't take the notice about the failure, or an answer of the gateway itself, such as that there is no agent of that name.
- `harnx_slack_api_errors_total{kind="refused"}` grows: Slack refuses calls, for example because a token was revoked or a scope is missing. The log has Slack's error code.

The log names messages, sessions and threads by their IDs and never has the text of a message or a token at the levels up to `debug`. Don't use `trace` in production, because libraries can log what they send and receive there.
