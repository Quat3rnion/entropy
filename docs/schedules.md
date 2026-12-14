# Schedules

A schedule is durable work that repeats on a cadence. It targets either a card
or a raw prompt.

## Targets

- `{"type":"card","id":"<card-id>"}` starts only that card with its owner's
  agent. A schedule can move its Draft card to Ready. It does not clear an
  active hold or resume a paused card. The result and card history explain
  why a scheduled card did not start. When a checkout or slot is not
  available, the occurrence stays due and the controller retries it on a
  later sweep. A permanent refusal records the reason and advances the
  schedule.
- `{"type":"prompt","text":"..."}` sends the text to orchestrator chat with the
  configured model route. The result is the model's reply or an error.
  A scheduled prompt cannot run the native `/dispatch` command.

Legacy schedules that only store `card_id` remain readable and are treated as
card targets.

## Cadence

- `{"type":"interval","seconds":3600}` runs repeatedly from creation or the
  last run.
- `{"type":"daily","time":"09:30"}` runs at the next UTC occurrence.

A schedule has `enabled`, `next_at` and `last_at`. Disabling keeps the record
but removes it from the due set.

## Execution

`POST /api/schedules/:id/run` executes one schedule immediately and returns a
run report: `schedule_id`, `target`, `ok`, `detail` and `at`. A failed run is a
result, not an HTTP error.

`POST /api/schedules/run-due` runs every enabled schedule whose next time has
passed. The server also sweeps due schedules at most once a minute on its
serving loop. Failures are recorded as notifications and receipts; they never
stop the HTTP server.

## Creating a schedule

From the Schedules panel, choose a target from loaded cards or type a prompt,
then choose the cadence. From a card, use **Schedule this card** in the card
inspector; it posts only the cadence and the controller takes the card and
project from the card itself.

Agents can create schedules with the `schedule` tool:

| Action | Arguments |
| --- | --- |
| `create` | `target`, `kind`, optional `project_id`. |
| `list` | optional `project_id`. |
| `run` | `id`; records a run for the next sweep. |
| `enable` | `id`, `enabled`. |
| `delete` | `id`. |

An agent may only schedule inside its own project. A different `project_id` is
refused by the controller. The tool's `run` action records the run and says so;
execution happens on the controller's next sweep.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/schedules?project=` | List schedules. |
| POST | `/api/schedules` | Create `{project_id,target,kind}`. Needs `admin`. |
| POST | `/api/cards/:id/schedule` | Create a card target from a card. Needs `operator`. |
| POST | `/api/schedules/:id/run` | Execute one schedule. Needs `admin`. |
| POST | `/api/schedules/run-due` | Execute all due schedules. Needs `admin`. |
| POST | `/api/schedules/:id/enable` | Set `{enabled}`. Needs `admin`. |
| DELETE | `/api/schedules/:id` | Delete. Needs `admin`. |

## Recipe schedules

A recipe schedule belongs to a project and repeats one recipe run:

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/projects/:project/recipes/schedules` | List recipe schedules. |
| POST | `/api/projects/:project/recipes/:name/schedule` | Create from a recipe and a cadence. |
| POST | `/api/projects/:project/recipes/schedules/:id/run` | Execute one schedule. |
| POST | `/api/projects/:project/recipes/schedules/:id/enable` | Set `{enabled}`. |
| DELETE | `/api/projects/:project/recipes/schedules/:id/delete` | Delete. |

## Roles

Reads of both schedule families need the `viewer` role when sign-in is on.
General schedule writes need `admin`. Recipe schedule writes and card-target
schedule creation need `operator`. This is intentional, not a gap; the route
catalogue and the OpenAPI `x-entropy-role` field are the source of truth. See
[api-reference roles](api-reference.md#roles).
