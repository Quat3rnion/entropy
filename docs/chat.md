# Orchestrator chat

Chat is a real inference surface over the controller API. It is not a scripted
echo. A conversational message goes to the model selected in the composer;
slash commands remain deterministic control intents.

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
