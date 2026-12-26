# Orchestrator chat

Chat is a real inference surface over the controller API. It is not a scripted
echo. A conversational message goes to the model selected in the composer.
Built-in slash commands are controller actions. Custom slash commands send
a prompt from a Markdown template to the model.

## Message flow

1. The controller parses slash commands and `$skill` / `@tool` references.
2. Relevant memories are recalled and injected into the system prompt as data.
   Recall uses only global memory and the memory of the current project. See
   [Recall](memory.md#recall).
3. A control hook may block or modify the model request.
4. The provider receives the conversation history and the new message.
5. Token and latency usage is recorded, which makes decode tok/s real.
6. Actions are applied by the controller: set goal, dispatch, pause, cancel,
   ready card, create card, run tool, ask approval.

The response contains `text`, `commands`, `skills`, `tool_calls`, `actions`,
`model` and `error`. `model` names the provider that answered, or is null.
`error` is non-null when no model could answer or a call failed; the UI shows
it distinctly and does not make up a reply.

## Composer

Following OpenChamber's chat patterns, the composer supports:

- `/` slash commands from the controller catalog.
- `$` skills from the loaded extension catalog.
- `@` tool names from `GET /api/tools`, inserted as `@name {}` with the caret
  inside the braces.
- `+` attachments: file picker, drag and drop, and pasted images.
- Enter to send. While a turn runs, Enter queues the message and
  Ctrl/Cmd+Enter interrupts the run with it (steer). Shift+Enter adds a
  newline. Up and Down recall earlier messages. In pickers, use Ctrl+N/P,
  Enter/Tab and Escape.

Select the model name under the message box to select a specific provider and
model, or a saved route. The next message uses that choice in the current
chat. This does not change the provider default or a saved route, or resend
an earlier message. A profile with its own model keeps that binding.

Text that you type before a chat session exists stays in the browser tab, and
goes with the session that you then start. **New chat** keeps the saved draft
of a session. Only **Discard draft** in the `+` menu deletes it. The first
press asks, and the second press deletes.

Text that the agent writes next to tool calls stays in its history. The
transcript records it with the role `assistant_progress`, and Chat shows it in
its place among the tool calls.

The message box has one row: `+`, the text and the actions. The text area
starts with one line and grows with the text to six lines. When the agent is
idle, the action is **Send**. During a run it is **Stop**. When you type
during a run, **Queue** shows next to it, and the menu arrow of **Queue**
offers **Steer**.

The small line below the box shows the model name, and at its end the context
ring with the used share. Select the model name to change the model or the
route, or to use an external ACP agent. An ACP agent in use shows there in
place of the model. Select the context to open **Chat details**: the context,
the compactions, the recorded cost, the usage and the keys.

`compacted N×` next to the context gives the number of compactions in the
whole session. The details list each one with its time and the token counts
before and after it. After an undo, the count leaves out the rows that the
undo took back. An ACP agent does not report its compactions.

## Create an agent

Sign in as an Operator, Admin, or Owner. In a recorded General chat, ask
the orchestrator to create a named agent.
Specify **global** for an agent that every project can use, or **project**
for an agent that only the current project can use. Inspect the proposed
name, scope and prompt in the approval card. Select **Approve** to save
that definition or **Deny** to leave the agent list unchanged.

Decide this request in Chat, not in the general approval list or a messaging
bridge. Approval applies to one request only. It does not replace a definition,
start the agent or give it tool permissions. Agent creation is unavailable
in plan mode.

## Limits

Chat has no turn, time or cost limit of its own. A chat turn that calls tools
many times continues until the model gives a final answer or you select
**Stop**. Subagents that a chat starts follow the same rule. The project
spending limits still apply. The per-project run budget applies to card runs,
their subagents, recipe steps and scheduled prompts, not to chat.

## Edit or delete an agent

General Chat shows `agent_edit` and `agent_delete` to the orchestrator by
default; every proposal still needs its exact approval. Ask the orchestrator
to edit or delete a named agent. A specialist profile or a project agent in a
recorded run can propose a change in its own project only if its tool policy
explicitly allows `agent_edit` or `agent_delete`; a default Allow policy is
not enough there.

Sign in as an Operator, Admin, or Owner. Review the exact before and after
values in Chat, the card run, or **Control Center → Permissions**. Approval
applies once. An edit can change prompts and model choices for future runs.
It does not change the name, scope, or tool grants. Entropy refuses deletion
while the agent is in use or when it cannot check a standing binding. Plan
mode does not offer these changes. From terminal Chat, open Control Center
to review the exact change.

Ask the agent to list providers and models before you choose a model.
`provider_models_list` reads all configured provider names and IDs, their
enabled status, and their saved models. It does not show credentials or
endpoints, refresh the list, or verify that a model can answer.

## Inspect Entropy itself

Chat agents answer questions about Entropy's own state with read-only tools:
`agents_list`, `agent_show`, `tool_catalog`, `settings_show`, `profiles_list`,
`profile_show`, `permissions_show`, `usage_show`, `recipes_list`,
`providers_list`, `provider_test`, `card_transcript_read` and `memory_search`.
They report recorded state and never return secret values; `provider_test` is
the one network call and reuses the controller's provider probe.

The chat prompt carries a built-in guide that maps Entropy concepts to these
tools and states the rule: Entropy's own state and configuration changes
through these tools, not through the source tree, the HTTP API or
entropy-cli. A task no tool covers is reported and stopped. Card workers get a
shorter form of the same rule. The guide is added by the controller, so it
also applies when a saved orchestrator definition overrides the repo prompt.

## Custom slash commands

Put Markdown files in `.entropy/commands` in the project directory, or in
`commands` in the controller state directory for all projects. For example,
`.entropy/commands/review/security.md` is `/review:security`. Use ASCII
letters, digits, dots, dashes and underscores in each name. A project file
takes priority over a global file with the same name. Built-in names cannot
be replaced. The catalog shows conflicts.

Start a file with an optional `---` block of `key: value` lines:

```markdown
---
description: Review one component
argument-hint: <component>
agent: reviewer
model: route:review
subtask: false
---
Review $1 using @docs/checklist.md.
```

`agent` selects a registered agent for this turn. `model` takes a provider
ID or `route:<key>` and overrides the composer selection for this turn.
`subtask` is reserved and has no effect. Use a single line for each value.
Use regular text, single quotes or JSON-style double quotes for strings, and
`true` or `false` for `subtask`.

- `$ARGUMENTS` inserts the argument text. `$1` through `$9` insert individual
  arguments and recognize shell-style quotes and escapes.
- `@path` inserts a UTF-8 file of at most 32 KiB. Use a relative path in the
  enrolled project. Paths outside the project, including symlinks to them,
  are refused.
- `` !`command` `` inserts up to 8 KiB of output from `managed_shell`. The
  selected agent must have permission to use this tool. An Ask policy waits
  for an approval; a Deny policy stops the turn. Arguments and file contents
  are not substituted into shell directives.

Type `/` to load the catalog, use **Preview template** to read a custom
template, and type a space after the command name to show its argument hint.
Preview does not read included files or run commands. The controller reads
the files again on use. Only the new model turn receives the expansion; a
recorded transcript keeps the original message and a command marker. Review
templates from repositories you do not control before you run them.

## Attachments

Uploads go to `POST /api/chat/attachments` with `session_id`, `name`, `mime` and
base64 `data`. The controller stores bytes under the state directory with a
generated id; client names never become paths. The limit is 10 MB. Unsafe names
and invalid base64 are refused. Chips appear at the caret, can be previewed and
removed, and only chips still in the message are sent. Uploaded content may be
sent to the configured model provider.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/chat/attachments?session=` | List records, never bytes. |
| POST | `/api/chat/attachments` | Upload one file. |
| DELETE | `/api/chat/attachments/:id` | Delete one file. |

## Console layout

The chat console uses flat message rows with role accents for user, assistant,
tool and system. Tool cards show the tool name, success or failure, arguments
and a bounded output preview. Action cards show a status and expandable JSON.
The actions of a turn show under its answer. The output speed is in **Chat
details**. Before any recorded usage it shows `unknown`.

## Subagents

Start a message with `@agent-name` and a prompt to send that prompt to the
named agent. The composer lists the agent definitions that apply to the
selected project. The model can also call `task` in chat and card runs. Each
child has a new session and its own model context. It uses the same project
and sandbox rules. Its tool permissions cannot exceed those of its parent.
Approve a child tool call in the parent chat. A child approval is for one
call and cannot change an agent's saved permissions.

A parent can run up to four children at once. A child can delegate until the
third level. The tool returns up to 8 KiB, including the link to the complete
transcript. Expand the nested block to see the work or open the child session.
Child transcripts are read-only in chat. If a chat has no session when the
first task starts, the controller records the current turn in a new parent
session. It cannot recover earlier unrecorded turns.

Stop cancels active children and closes their provider requests. A sandboxed
command that is already running can finish or reach its tool timeout. The
controller does not start another tool or model request after Stop.

The chat stream sends `subagent_started`, `subagent_event` and
`subagent_finished`. A nested event is `{id, event: {type, data}}` and its
`type` and `data` use the same format as a chat event. The task call ID matches
the `id` on the nested block. In a recorded transcript, `subagent` entries hold
JSON with `id`, `session_id`, `agent`, `description`, `status`,
`result_excerpt` and, when finished, `usage`. Use `parent_id` on a child
session to find the parent.

## Usage

`GET /api/usage` returns input, output, cache read and cache write tokens,
cost, latency and record count. `output_tokens_per_second` is output tokens
divided by summed latency across recorded runs. It is an average over recorded
runs, not a streaming rate. It is null when there are no records or no timing
data; the UI then shows `unknown` and explains why.

Session usage includes descendants. Use `GET /api/stats?kind=subagent` for
child work only. The usage export identifies these records with
`kind: "subagent"` and `parent_session_id`. On Stop, a partial record keeps
the reported tokens; if prompt tokens were not reported, it marks the
input estimate with `estimated: true`. Cost can be unknown.
