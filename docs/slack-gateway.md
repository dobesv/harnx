# Chat with agents in Slack

[Documentation](README.md)

`harnx-slack-gateway` connects a Slack app to your harnx agents. You send the app a direct message, and an agent answers in the thread under it while the answer is still being written. Each thread is one harnx session, which you can also open in the Web UI or the terminal.

This page covers the Slack app, the settings, who may use what, and what people see in Slack. To run the gateway on a cluster, read [Deploying the Slack gateway](deployment/slack-gateway.md) too.

## Create the Slack app

1. Open [Your Apps](https://api.slack.com/apps), choose **Create New App**, then **From a manifest**, and pick the workspace.
2. Paste this manifest. Change the names and the description if you like.

   ```yaml
   display_information: { name: Harnx }
   features:
     app_home: { messages_tab_enabled: true, messages_tab_read_only_enabled: false }
     agent_view: { agent_description: Chat with harnx agents. }
     bot_user: { display_name: Harnx }
   oauth_config:
     scopes: { bot: [assistant:write, chat:write, im:history] }
   settings:
     socket_mode_enabled: true
     interactivity: { is_enabled: true }
     event_subscriptions: { bot_events: [message.im] }
   ```

3. Under **Basic Information**, create an app-level token with the scope `connections:write`. It starts with `xapp-`. Save it in a file.
4. Under **Install App**, install the app in the workspace. Save the bot token, which starts with `xoxb-`, in another file.

Make both files readable only by the user that runs the gateway.

The gateway opens its connections to Slack itself (Socket Mode), so it needs no public address and no signing secret.

What each part of the manifest is for:

| Part | Needed for |
| --- | --- |
| `chat:write` | Streaming answers, posting messages and showing that the agent is working |
| `im:history` | The event `message.im`, which carries the direct messages |
| `assistant:write` | Showing the app as an agent in Slack. None of the calls the gateway makes needs it |
| `connections:write`, on the app-level token | Opening Socket Mode connections |
| `app_home` | The app's **Messages** tab, where people write to it |
| `agent_view` | Showing the app as an agent. Slack offers new apps no other kind of agent view |
| `interactivity` | Nothing yet. It is for buttons in a later version |

Slack puts some features for agents in paid plans only.

## Try it on your computer

You need `harnx-slack-gateway`, `harnx-worker` and `nats-server`, and at least one [agent](agent-guide.md) that works in the terminal.

```sh
harnx-slack-gateway \
  --bot-token-file ~/slack/bot-token \
  --app-token-file ~/slack/app-token \
  --default-agent helper \
  --allow-everyone
```

`--allow-everyone` lets everyone in the Slack workspace use every agent, with the tools those agents have on your computer. Use it only in a workspace where that is fine, and otherwise write [access rules](#who-may-use-which-agent) first.

The gateway uses the same local broker as `harnx` and starts a worker of its own. When its log says `connected to harnx cluster`, send the app a direct message. If Slack doesn't take the bot token, the gateway ends at once and says so.

## Settings

Most flags have an environment variable too. The flag wins when both are set.

| Flag | Variable | Meaning |
| --- | --- | --- |
| `--bot-token-file` | `HARNX_SLACK_BOT_TOKEN_FILE` | File with the bot token |
| `--app-token-file` | `HARNX_SLACK_APP_TOKEN_FILE` | File with the app-level token |
| `--default-agent` | `HARNX_SLACK_DEFAULT_AGENT` | Agent that answers when a message names no other. Required |
| `--cluster` | `HARNX_SLACK_CLUSTER` | Cluster whose workers run the agents, from `nats_servers/<cluster>.yaml`. The default is the local cluster |
| `--web-url` | `HARNX_SLACK_WEB_URL` | Address of the Web UI, such as `https://harnx.example.com`. Without it, messages have no links to sessions |
| `--access-rules` | `HARNX_ACCESS_RULES` | Access rules file. The default is `access.yaml` in the harnx config directory |
| `--allow-everyone` | `HARNX_SLACK_ALLOW_EVERYONE` | Start without access rules. Has no effect when there are some |
| `--max-threads` | `HARNX_SLACK_MAX_THREADS` | How many threads this process keeps up to date at the same time. The default is 50, and the others wait |
| `--connections` | `HARNX_SLACK_CONNECTIONS` | Connections to Slack, 1 to 10. The default is 2 |
| `--healthz-addr` | `HARNX_HEALTHZ_ADDR` | Address for [health checks](healthz.md) |
| `--metrics-addr` | none | Address for [metrics](metrics.md#slack-gateway) |

Give the tokens in files. `HARNX_SLACK_BOT_TOKEN` and `HARNX_SLACK_APP_TOKEN` can hold them instead, but then they stay readable in `/proc/<pid>/environ` for as long as the gateway runs, even though it blanks its own copy. Programs it starts, such as the local worker, don't get them. Giving a token both ways is an error. No flag takes a token itself, because other processes can see command lines.

An agent can be used if it is installed in the gateway's own config directory or listed under `agents` in the cluster's `nats_servers` file. The gateway doesn't start when the default agent is neither.

The gateway reaches Slack directly. It doesn't use `HTTPS_PROXY`.

## Who may use which agent

The gateway refuses to start without [access rules](configuration/access-control.md), unless you pass `--allow-everyone`. It reads them, and `users.yaml`, once at the start.

To harnx, a person in Slack is `slack:<team>:<user>`, for example `slack:T0123ABCD:U0456EFGH`. To find the IDs, open Slack in a browser: the address of a workspace has the team ID (`https://app.slack.com/client/T0123ABCD/...`), and a person's profile has **Copy member ID** in its menu.

```yaml
# access.yaml
rules:
  - agents: [helper]
    users: ["slack:T0123ABCD:*"]
  - agents: [coder]
    groups: [developers]
```

```yaml
# users.yaml
- name: Alice
  identities: ["slack:T0123ABCD:U0456EFGH", "alice@example.com"]
  groups: [developers]
```

With this [`users.yaml`](configuration/identity.md#user-aliases-usersyaml), Alice may use `coder`, and can open their Slack sessions in a Web UI that knows them as `alice@example.com`.

Things to know:

- The scope `prompt` is needed to start a session, and lets a person use sessions they started. To answer in a thread that someone else started, a person needs `admin` for its agent.
- **Rules see an agent's bare name.** Agents of the gateway's cluster are called `coder` here, not `coder@shared`, as in a `harnx-serve` that has the cluster as its default. So if you share one `access.yaml` with a process for which `coder` is an agent on your computer, the same rule also opens the cluster's agent of that name.
- A hand-off opens a thread for the new session only if the person who began the old thread may use the new session. For that they need access to the new agent, and the session must be theirs, unless they have `admin` for that agent. If not, the old thread only says that the work was handed off.
- The gateway says the same about an agent that doesn't exist and one that a person may not use, so nobody can find out which agents there are.

## Talk to an agent

Each message you send to the app outside a thread starts a new session with the default agent. A reply in the thread goes to the same session. If the agent is still working, it gets your reply during its work.

To use another agent, begin the first message with its name:

```text
harnx/coder: why does the build fail?
```

An agent from a package has the package in its name, as in `harnx/dev/coder:`. The prefix counts only in the message that starts the session. The thread keeps its agent from then on.

### What else shows up in a thread

| You see | It means |
| --- | --- |
| The "working" sign under the thread | The agent has your message. The sign goes when the turn ends. If Slack doesn't take that call for several seconds, the sign stays until the thread's next turn ends, or for an hour |
| A row such as _Running a command ×2, Reading a file_ | The agent uses [tools](#tools-and-sub-agents) |
| A row with the name of an agent | A [sub-agent](#tools-and-sub-agents) does part of the work |
| A quote that begins with **From another client:** | Someone sent the session a prompt from the Web UI or the terminal, or an agent handed it more work. The quote has its first 500 characters, and the answer follows |
| _Waiting for an answer in the session._ | The agent asks for an approval or an answer. Give it in the Web UI or the terminal |
| _Handed off to coder._ | The agent passed the work to another agent. The link leads to the thread of that agent's session |
| A new message _Handed off from helper to coder._ | The thread below it belongs to the session that goes on with the work. It begins with a quote of what `helper` asked `coder` to do |
| _The earlier session was deleted, so this starts a new one._ | You replied in a thread whose session is gone. The new session knows nothing of what was said before |
| _(error: ...)_ | The turn failed, for example because the model wasn't available |

With `--web-url`, the messages about hand-offs and waiting link to the session.

**Work someone starts elsewhere appears in the thread too.** The thread follows the session, not only your messages. If you open the session in the Web UI and ask something there, the prompt and the answer are posted to the Slack thread, where everyone who can read the thread sees them. This is a known issue without a setting to turn it off. Start a new session in the Web UI for what shouldn't appear in Slack.

**A thread stays with its session.** After a hand-off, the new session gets a thread of its own in the same conversation. Reply there to talk to the new agent. A reply in the old thread still goes to the old one. If the new session existed before, its thread leaves out what was said before the hand-off. If it has a thread in this conversation already, it goes on there.

There is no new thread when you may not use the new session, for example because it belongs to someone else. The same goes for a session that is on another cluster, was deleted or can't be read. Then the old thread only has the note.

A long answer continues in a new message after about 11,000 characters, 50 rows or 9 minutes. Slack doesn't allow much more.

### Tools and sub-agents

Tool calls share a row until the agent writes something, starts a sub-agent or ends its turn. Until then the row is shown as running, even if all its calls are done. It lists what each call does, or the call's arguments. Only harnx's own tools have a title like _Running a command_. Other tools show their name. Long lines are cut, and a very long list ends with _…more calls not listed_.

**Everyone who can read the thread can see these arguments,** for example the text of a command. In a direct message that is only you. What a tool returns is never in the row. If a tool reports an error or the call is blocked, the row gets a line that begins with _Failed:_ and is marked as failed at its end. It doesn't say what the error was. Look in the session for that. A shell command that ran and ended with an error isn't marked, so a row without a mark doesn't mean that the command worked.

A sub-agent has a row of its own. At its end the row says how it went, for example _done · 1m 5s · 3 tool calls_. The tools it calls have no rows, but the call that starts it is listed in a tool row, with the request to the sub-agent. With `--web-url`, the row links to the sub-agent's session.

A heading above the rows of a message says what goes on. It is the title of the newest row that runs. Once none runs, it counts the rows, for example _4 steps, 1 failed_. _Working…_ means that the agent goes on in another message, and _Waiting…_ that it waits for someone.

Some titles end with a note:

| Note | It means |
| --- | --- |
| (continued below) | The message is full or too old, but the work goes on. The row comes again in the next message when there is news |
| (waiting) | The agent waits, for example for an approval. The row goes on in a new message after that |
| (stopped) | The turn ended before a call had a result, for example because someone cancelled it, or cleared the session while it waited for an approval |
| (still running) | The turn is over, but the sub-agent may still be working. This row doesn't change any more, so look in the sub-agent's session |

### When something goes wrong

- **Slack limits how often an app may call it.** The gateway waits as long as Slack asks and goes on. Text then arrives in bigger pieces and later, but none is lost. Slack allows about 20 new streamed messages per minute in a workspace, so when many people write at once, some answers start late.
- **Slack has a problem with the rows of tools and sub-agents.** The text goes on without them. They come later, or not at all, and a row in an older message may look as if it still runs or as failed, whatever became of the call. Look in the session if it matters. If Slack refuses them, the rest of the answer has no rows.
- **A message can't be handled.** The gateway keeps trying for 15 minutes, and later messages in the same thread wait. Then it says what became of the message:

  | It says | What to do |
  | --- | --- |
  | I couldn't pass your message on. Please send it again. | Send it again |
  | I saved your message, but couldn't start the agent. Send me another message to try again. | Send any other message. The agent gets both |
  | I'm not sure your message got through. Check the thread before you send it again. | Look for an answer first. Otherwise the agent may get it twice |

- **No gateway runs.** A message sent while no gateway is connected can be lost, because Slack doesn't keep it for long. One that a gateway has received waits in NATS for up to 24 hours.
- **The gateway crashes in the middle of an answer.** Another replica, or the same one after its restart, goes on with it about 30 seconds later. The last piece of the text can then appear twice: about a second of live text, or up to 2,000 bytes of text that came at once. The newest lines of a row can appear twice too. A crash during a hand-off can leave a second _Handed off from helper to coder._ message, to which nothing is added. Stopping a gateway in the ordinary way repeats nothing.
- **NATS takes no writes for a while.** The gateway can't save how far a thread is, so after each failure it sends the last piece of text again. It waits longer each time, from 5 seconds up to 5 minutes. Each replica counts for itself, so with several replicas the text can come more often. During a hand-off, each failure can leave another _Handed off from helper to coder._ message to which nothing is added.
- **A deleted session that is created again under the same ID** refuses prompts for up to an hour. The gateway gives each new session an ID of its own, so this happens only if you create the session again by hand.

## Not supported yet

- Channels, mentions and group messages. The app answers only in direct messages.
- Files, images and forwarded messages. The gateway uses the text of a message with a file and says that it left out the file. If there is no text, it asks for some.
- Approving, answering an agent's question and stopping a turn from Slack. Use the Web UI or the terminal.
- Choosing an agent from a menu.
- Edited and deleted messages. An edit doesn't reach the agent.
- Several workspaces. Run one gateway for each workspace's app, with a NATS account of its own, because the gateways of one account share their work.
