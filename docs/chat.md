# Orchestrator chat

Chat is a real inference surface over the controller API. It is not a scripted
echo. A conversational message goes to the model selected in the composer.
Built-in slash commands are controller actions. Custom slash commands send
a prompt from a Markdown template to the model.

## Message flow

1. The controller parses slash commands and `$skill` / `@tool` references.
2. Relevant memories are recalled and injected into the system prompt as data.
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
- Enter to send, Shift+Enter for a newline, Ctrl/Cmd+Enter to send, Up and Down
  for history, and Ctrl+N/P, Enter/Tab and Escape in pickers.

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
A recent-actions strip stays inside the console. The decode speed indicator is
a small floating element on the composer, not part of the global header. Before
any recorded usage it shows `unknown`.

## Usage

`GET /api/usage` returns input, output, cache read and cache write tokens,
cost, latency and record count. `output_tokens_per_second` is output tokens
divided by summed latency across recorded runs. It is an average over recorded
runs, not a streaming rate. It is null when there are no records or no timing
data; the UI then shows `unknown` and explains why.
