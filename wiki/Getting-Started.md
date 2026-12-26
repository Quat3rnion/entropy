# Getting Started

Use these steps to set up a controller and run your first card. For package-specific commands, see [Install](Install) and [INSTALL.md](https://github.com/Quat3rnion/entropy/blob/main/INSTALL.md).

1. Choose and verify a distribution. The release packages support SQLite. Expected result: you have a verified package for your platform.
2. Start the controller on a private host or loopback address. Open `/api/health`. Expected result: the response reports `status: "ok"` and the storage and sandbox fields.
3. Open the panel on loopback. In **Control Center → Access**, create the first owner with a password of at least 12 characters. Select **Turn sign-in on**, then **Confirm: everyone must sign in** if sign-in is off. Check that a signed-out browser asks you to sign in. Keep the listener private until that check passes.
4. Add a provider in Control Center, then run its test. Select a provider and model for the required agent route. Expected result: the provider test reports available models, and the route has a usable target.
5. Create a project or import an existing checkout on the Projects page, then create a card with a clear goal and acceptance checks. Expected result: the card appears on that project's board.
6. Review the project's tool policy and sandbox status, then move the card to Ready. Expected result: the card becomes eligible for dispatch; creating it alone does not start a run.
7. Open the card after the run. Review its changes, activity, and checks. Expected result: each check has recorded evidence or shows `not_run`.

Stop if the health check fails, a required provider is unavailable, or the worker sandbox is not ready. A healthy HTTP listener does not prove that worker isolation is available.

To add a reusable agent, open **Control Center → Agents** as an Operator or
higher. Add a global agent for all projects, or select a project and add an
agent for that project only. Set its model, standing instructions, and tool
allowlist in the agent editor. Leave the model empty to let the caller choose.
The allowlist limits which tools the agent can use. It does not grant access.

After you create the agent, a signed-in Admin or Owner can set its **Allow**,
**Ask**, and **Deny** policy in the same editor. Select **Create policy** or
**Save policy** to save the rules separately. The controller applies the policy
to the agent's name. Definitions with the same name share the policy.

You can also ask the orchestrator in a recorded General chat. Check the
proposed definition and approve it before Entropy saves it. Creating an agent
does not start it.

An agent with the edit tool can propose a replacement tool policy. A signed-in
Admin or Owner must review the exact rules before and after the change and
approve the request once. This approval does not change the agent definition.
If the definition or policy changes before Entropy saves the rules, request a
new approval.

## Use mini chat

Open mini chat to ask about the page without leaving it. Mini chat and Chat
use the same conversation. If you change pages while you type, the message
uses the page that is open when you send it.

Select **Page** to check the summary. It can include filters and an excerpt
from the selected card or plan. Clear **Include** to send only your message.
Check excerpts for sensitive text before you send them. The summary becomes
part of the message and can appear in the recorded transcript. Slash commands
do not include the summary.

## Interface blocks in a reply

An agent can put a table, chart or form in a reply as an `openui-lang` block. The panel hides secrets in the values that it draws.

If the panel cannot draw a block, the controller asks the agent to correct it, at most two times for each of your messages. The first
reply that the controller asked about shows **The agent was asked to correct this block.** with the source closed. If the last
attempt is also wrong, the panel shows the error and the source for that attempt. A message that you sent in the meantime goes to the agent first. The controller does not ask when you stop the turn
or when a spending limit is reached. If the request for a correction fails, the turn ends with the first reply and the panel shows
the error and the source.

## Write a message

The message box has one row: **+**, the text and the actions. The text area grows with your text.

1. Select **+** to attach a file, to refer to a file or a card, or to discard the draft.
2. Select **Send**, or press Enter. During a run, **Stop** shows in its place.
3. To send during a run, type your message and select **Queue**. The run continues, and the agent gets the message after it. To interrupt the run with your message, open the menu next to **Queue** and select **Steer**.
4. Select the model name below the box to change the model or the route, or to use an ACP agent.
5. Select the context at the end of that line to open **Chat details**. The panel shows the context, the compactions, the cost, the usage and the keys.

When the controller compacts the history of a session, the line shows **compacted N×**. The number is for the whole session. The panel lists the time and the token counts of each compaction.

## Return to a chat

When you return to Chat or reload the panel, it opens the last recorded chat you viewed in that project. This includes completed chats. Opening the transcript does not restart the run.

In the same tab, going back to Chat also restores your reading position. After a reload, Chat opens at the latest message.

To start with an empty chat, open **Session** and select **New chat**. To turn off automatic restore, clear **Reopen the last chat per project** in **Control Center → Display**.

See [Run a Card](Run-a-Card), [Review and Publish](Review-and-Publish), and [Known Gaps](Known-Gaps) before you use a release workflow. For the full first-sign-in procedure, see the [release install guide](https://github.com/Quat3rnion/entropy/blob/main/INSTALL.md#health-and-first-sign-in).
