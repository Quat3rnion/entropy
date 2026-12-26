# Unreleased

This file lists changes since [v0.5.3](v0.5.3.md). Copy it into the release notes of the next version.

- **Android:** **Check address** now refuses a controller address that does not serve the operator panel, and the app does not save it. A saved controller without a panel shows **Try again** and **Switch controller** in place of the raw API answer.
- **Android:** The controller page no longer has an empty area below its tab bar: the app now applies the system insets one time. The address bar and the **Not encrypted** line use less height.
- **Discovery:** A controller without `ENTROPY_WEB_DIR` no longer advertises itself with mDNS. If a separate proxy serves the panel, enter the address of the proxy. `ENTROPY_MDNS=1` still forces the advertisement.

## Sandbox setting and tool arguments

- The sandbox setting of a project now applies when only other projects have specialist profiles. Before, one specialist in any project made every project run commands in the sandbox without network. Check each project that has `sandbox.mode` `off`: its commands now run as the controller user and can read and write all files of that user, also the controller state. Check also each project with `sandbox.network` `host`, with mode `required` or `best_effort`: while sign-in is off, its sandboxed commands can call the controller API, also for the memory of specialists in other projects.
- A project with specialist profiles still runs its commands in the sandbox without network, except a General card run in a trusted local worktree. The notice in the command result now says this.
- On a controller that stores SSH keys, a project with `sandbox.mode` `off` and no specialist profiles now refuses commands, as on a controller without specialists. Set the mode to `required`.
- Agents of registered ACP clients stay in the sandbox. In a project without specialist profiles they now get the network that the project saves.
- The project settings API and `settings_show` report `effective_sandbox`.
- A tool call with an empty optional ID or filter, or with default paging values, is no longer refused. An empty command of `tests` or `diagnostics` now runs the default command.
- With the sandbox off on Linux, `managed_shell` now keeps the working directory and shell state between commands, and the result says that the command ran on the host as the controller user.
- `board_update_card` with an empty `acceptance_checks` or `labels` list no longer removes the entries. Use `clear` to remove them.

## Chat on a phone and the model picker

- **Chat on a phone:** Zen shows one header row, and the messages get most of the screen. **Chat options** holds the view switches, active jobs and the profile. The message field starts with one line and grows with the text. **Stop** keeps its place.
- **Model picker:** the model name comes first and in full. The provider follows and shortens first when there is not much room. The pickers for agents, phases, best-of and experiments use the same order.
- **Cost:** calls without a price show as "3 calls unpriced" in place of "at least $0.00".

## Interface blocks

- A valid `openui-lang` block no longer fails to draw when a statement has a name such as `secrets`, `token` or `password`. The panel now hides secrets after it reads the block.
- When a chat reply has a block that the panel cannot draw, the controller asks the agent to correct it, at most two times for each operator message. The request is a `system` row in the transcript and uses model tokens.
- The `render` tool now refuses a wrong `ui` program before it shows anything or sends a notification.
- A turn that was corrected returns only the corrected reply in its final answer, for example in `entropy-cli`. The transcript keeps both replies.

## Chat turns and model context

- A Codex subscription model no longer ends its turn after a comment such as "Next up is ...". Entropy now keeps the phase of each assistant message and sends it back. It sends at most 3 follow-up requests in a row without a tool call.
- Within a turn, Entropy sends the reasoning data of Codex and Anthropic models back to the same model.
- The saved thinking level of a model is now sent to the provider. Before, Entropy stored it and did not use it. Check the levels that you saved: a level that the model does not accept now makes the request fail, and higher levels can cost more. The store also accepts `xhigh` and `max`.
- Entropy asks again, at most 3 times in a row, after an empty reply or a tool stop without a call. Then the turn fails. A turn whose tools already ran does not fail: Entropy asks one more time and then ends the turn with a note. A refusal or a content filter fails at once. Before, these turns showed as completed.
- OpenAI-compatible servers (llama.cpp, Halogen, DeepSeek, OpenRouter) now get their own reasoning back with the tool calls of the turn.
- Gemini thought signatures and call IDs now go back within a turn.
- A later chat turn now shows the model its earlier tool calls and results, shortened. This makes requests larger in long chats. After a profile change in a session, only the text of earlier turns goes to the model. If you change the provider in a session, the new provider receives the earlier tool results, within the local-only and offline rules.
- The orchestrator and worker prompts now tell the agent to carry on until the goal is reached. A custom system prompt of an agent does not change.

## Message box and compactions

- **Chat:** The message box is now one row with one small line below it. It leaves more room for the messages on a phone and on the desktop. The box shows only the actions that apply: **Send**, or **Stop** during a run, and **Queue** when you type during a run. **Steer** is in the menu next to **Queue**. The keys are the same.
- **Chat:** The text area starts with one line and grows with the text to six lines. The resize handle is gone. The panel did not save a height, so there is nothing to change.
- **Chat:** Usage, output speed, calls without a price and the help for the keys are now in **Chat details**. Select the context at the end of the line to open it. **Discard draft** is in the **+** menu. The choice of an ACP agent is in the model picker.
- **Compactions:** Chat shows how often the controller compacted the history of the session, with the time and the token counts of each compaction. A card shows **Compacted N×** on the board, and its overview shows the total and the number for each run.
- **API:** `GET /api/sessions/:id` includes `compactions` for the whole session. `GET /api/projects/:id/context` includes `compactions` for the cards.

## Worker sandbox in the panel

- **Control Center → Project workflow → Worker sandbox** now shows the setting that applies to commands, next to the saved setting. If specialist profiles, the offline or local-only setting or stored SSH keys overrule the saved setting, the panel gives the reason and what you can do. It gives a warning when commands are refused.
- The panel gives a warning before and after you save the mode **Off (trusted local)**: commands then run on the host as the controller user.
- The Projects page now calls its sandbox line **Saved sandbox**, because it shows the saved setting only.
- The sandbox mode **Trusted local** is now called **Off (trusted local)**. The saved value stays `off`.

## Provider requests

- **Context:** facts and skills now join the conversation of a run when they change and stay there. Before, each request held them at its end.
- **Timeouts:** a model reply that streams now fails after 900 seconds without data, or after 6 hours in all. A maintenance turn (goal heartbeat or message wake) has 30 minutes. A **Request timeout** that you set stays the limit of the whole request.
- **Prompt cache:** Codex, OpenAI and Azure requests now keep the earlier part of the request unchanged, and Codex requests carry a stable session key. Claude requests now set cache marks. The same applies to Claude and Alibaba models on OpenRouter. A cache write costs more than plain input, and a cache read costs much less.
- **Output limit:** for a context window above 32,768 tokens, the reply budget is now a quarter of the window, at most 65,536 tokens, and not more than the output limit of the model. Smaller windows keep 4,096 tokens. Without a known window, the budget is 16,384 tokens for Claude, Gemini and models with a known output limit, and 4,096 for others. A card worker or a chat turn doubles it once after a reply that reaches it. Codex gets no limit from Entropy and keeps the earlier reserve. A larger budget can cost more, and it makes compaction start earlier.
- An API key for `api.openai.com/v1` or an Azure `/openai/v1` endpoint now uses the Responses API. If the host refuses it, Entropy uses chat completions. Other hosts and custom paths do not change.
- If a provider refuses a newer request field with HTTP 400, Entropy sends the earlier request form one time. If that works and the refusal named a field that is not a limit, or the Responses path was missing, Entropy uses that form for the provider and model until the controller restarts, and sends you one notification. In other cases it keeps the form only for that run.
- A Gemini provider now needs a model. Before, an empty model used `gemini-2.5-flash`.
- A refused, blocked or unknown stop of Claude or Gemini no longer shows as completed, and its tool calls do not run.
- A turn of an external ACP agent that does not end with `end_turn` now shows as failed. A card run of this type does not go to Review.
- A new sign-in provider now retries a refused request 2 times. Change **Retries** in the provider settings to stop this. Existing providers do not change.
- A sign-in provider now shows reply text while the model writes it.
- Copilot requests now state when a tool result started them, and when they hold images.
