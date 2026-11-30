# Make Pantheon's implementers a model ladder and move agents off GLM 5.3: work summary

Written at delivery from the conversation that did the work, the branch's three checkpoint commits and its diff; no plan was written before the work. The branch was then squashed and rebased onto a main that had rewritten the same prompts in a tighter style (#3113), so the prompt text in the final commit differs from the checkpoints.

## Goal

The developer asked for a review of the model chains in `packages/*/agents/*.md`: whether each agent's models fit its job, whether the provider order makes sense, and whether GLM 5.3 was a poor first choice because its cache reads are expensive. The review turned into a redesign of the implementer agents once it showed that they were the same agent under different names.

## What was done

- **Implementer ladder.** Hermes, Arachne, Hephaestus and Plato are general implementers with the same tools, one step apart in model strength on every provider. Atlas and Sisyphus pick the lowest rung that fits and default to Hephaestus.
- **Arachne** is new and replaces Athena. It starts on Sonnet 5.5 and has the working rules Athena's prompt never had, including when to stop and hand a task to a stronger agent.
- **Hephaestus** is the default implementer, on Opus 5.5 at default effort first. Its prompt gained the role guidance the other implementers had: find the cause before fixing, finish a refactor at every call site, and say when the task as described would give a worse result.
- **Hestia** is removed. Hermes takes its chores and its optional direct MiniMax fallback.
- **Agents that started on GLM 5.3** moved: Metis, Urania and Nemesis to Opus 5.5, Opis to Sol 6.2, Mnemosyne and Tyche to Gemini 4 Hydrogen. Rhadamanthus stays.
- **Smaller fixes.** Compactors try Bedrock Luna third. Erato and Iris fall back to Kimi K3 on Bedrock. Hermes's Bedrock fallback is Luna instead of MiniMax M2.5. Apollo lost a stray `plans_list_tasks`.
- `MODELS.md` records the ladder, the measured cost per route and why Rhadamanthus stays on GLM.

## Verification

- The 21 shipped-agent tests (`agent_prompt_rendering`) pass; they load every agent, resolve every model in every chain, and run the fallback loop with each provider available alone.
- Build, format check, clippy, the quality gate and the changeset check pass.
- The full workspace suite passed on the final rebased tree: 10,045 tests. Three earlier runs each failed one timing test unrelated to the change while the machine was heavily loaded (load average up to 72); those tests are recorded in #3130.
- No live model call was made on the new chains. Tool calling for OpenAI models through the package's Bedrock client rests on the developer's earlier testing, not on a probe in this work.
- The independent review tool skips Markdown, which is nearly all of this change, so no independent review covered it.

## Decisions

- **GLM 5.3 is not removed for cost.** The developer suspected its cache-read price made it expensive. The agent measured 14 days of one developer's sessions and found Bedrock GLM the second-cheapest route per input token, because Bedrock reads 94–98% of input from cache while the OpenAI route read 73–78% and Claude 84–89% plus writes. Agents moved off GLM for fit, not price.
- **Athena is retired rather than repurposed.** The developer first considered keeping Athena as the lower-middle rung, then chose a new name. The agent recommended it because reusing the name for a weaker role would silently change behavior for anyone whose patches target `athena`.
- **The lower-middle agent is named Arachne and starts on Sonnet 5.5.** The agent proposed Arachne, Pygmalion, Cyclops and Icarus, and proposed Gemini Hydrogen first as the cheapest route. The developer chose Arachne and Sonnet, preferring a Claude model to a Gemini one for implementation work for now.
- **Hephaestus is the default, on Opus 5.5 at default effort.** The developer's choice: the default model should be Opus at default thinking, and Hephaestus should keep its name as the upper-middle rung.
- **Hestia is dropped.** The developer's choice; it duplicated Hermes and the name is less well known.
- **Rhadamanthus stays on GLM 5.3.** The developer's choice, so the three Judges run on three model families.
- **Metis on Opus, Mnemosyne on Gemini.** The developer's choices: Metis steers the planner, and Gemini writes well. The agent picked Hydrogen for Mnemosyne to match the other writing agents; Neon was the alternative.
- **Urania and Nemesis on Opus, Opis on Sol, Tyche on Hydrogen.** The agent proposed this split after the developer said Gemini might suit some reviewers; the developer approved it. Reason: Tyche writes checklists, Urania and Nemesis need the most judgment, and Opis on Sol keeps a review from sending three specialists to Claude at once.
- **Hermes's Bedrock fallback is Luna.** The agent wanted a tool-calling probe first; the developer said they had already tested OpenAI models on Bedrock with tools, so no probe was run.
- **Hestia's direct MiniMax fallback moved to Hermes.** The agent's choice, so the package's MiniMax client isn't left unused.
- **Anthropic models are not used through Bedrock; OpenAI models are.** The developer's rule.
- **Deferred:** sweeping the test suite for load-sensitive deadlines (#3130), and re-measuring Sol's cache rate now that main makes reusable Responses instructions cache-eligible.

## Learnings

- The seven implementers had the same 34 tools and the same agent file body. Their core prompts differed by about 20 lines, and Athena's was 16 lines with none of the working rules, although it was the most-used implementer.
- GLM was never chosen for these agents on its merits. When the package was first published, every Gemini and GPT assignment was kept and Claude was replaced with GLM 5 on ten agents; later refreshes only bumped the version, and the first model policy justified it afterwards as model diversity.
- List prices misjudge an agent's cost. What matters is how much input the provider serves from cache, and that differs by provider as harnx runs them. Measure before moving an agent to save money.
- The orchestrators routed by task label, and usage showed they couldn't tell Athena from Hephaestus: tasks sent to each were the same size.
- Bedrock's MiniMax M2.5 stops at 8K output tokens, and GLM 5.3 can't read images, which matters for agents that write files or read screenshots.
- A change under `packages/` selects the whole workspace's tests, and timing-sensitive broker tests fail on a busy machine.
- Main tightened every Pantheon prompt (#3113) while this branch was open. The routing tables became "route to the first match" lists and the implementers' prompts lost their long shared sections, so this branch's prompt changes were rewritten in that style during the rebase rather than merged line by line.
