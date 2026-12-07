# Resource guard

The resource guard limits concurrent heavy work on the controller host. It
keeps strict FIFO tickets per resource in the controller state (SQLite). It
does not use the host resource-queue store. The operator guide is the wiki
page `wiki/Resource-Guard.md`.

## Model

- A resource has a name, a capacity (1 to 256), and a source for the capacity
  (`default` or `saved`). `build` (capacity 4) and `gpu` (capacity 1) are
  builtin and cannot be removed. Custom names match
  `^[a-z][a-z0-9-]{0,39}$`; `settings` and `tickets` are reserved. A custom
  resource can be removed only when no ticket holds or waits for it.
- A ticket belongs to a run (`run_id`, optional `session_id`, `card_id` and
  `tool_call_id`). States: `waiting`, `held`, `stopping` (cancel requested;
  process cleanup still owns the slot), `released`, `canceled`, `expired` (also when the maximum
  hold time ends a hold).
- An exclusive ticket (the quiet host on `build`) waits until current holders
  finish and then takes every slot. While it waits, a shorter job can take a
  free slot only when its hold fits in the backfill limit.
- On Linux an unconfined command gets TERM, then KILL after a 15-second
  grace period if descendants remain in that process session. Do not
  detach an unconfined process into a new session. Bubblewrap ends the PID namespace
  when its launcher stops, so sandboxed subprocesses may be killed
  immediately. Docker uses its container stop and removal operations. A
  standalone Dockerfile build runs in its own process group, with the
  Buildx plugin. A stop sends TERM, then KILL, to that group before the slot
  is released. A restart stops the group of an expired ticket. A
  command stopped at the maximum hold reports exit code 124.
- Acquire distinct resources in name order. If a ticket is waiting, finish
  waiting for it or release it before requesting a different ticket. A manual
  hold supervises ordinary managed shell commands in its run until the hold
  ends; verification starts with fresh slots.
- A waiting ticket expires after the maximum wait, or after 60 seconds
  without a poll from its run, whichever comes first. The controller releases
  the tickets of a run when the run ends. After a controller restart, open
  tickets of the old process expire with the reason "Controller restarted; no
  command was replayed." No effect is replayed.

## Build detection

A managed shell command that starts with a prefix from `build_commands` waits
for a `build` slot before it runs. A prefix is one or more words of ASCII
letters, digits and `_ - . / +`, at most 128 characters, at most 256 prefixes.
An empty list turns detection off. `ENTROPY_BUILD_COMMANDS` (comma-separated)
seeds the list until the settings are saved once; then the saved list applies.

## Settings

`GET /api/resources` returns `settings`, `settings_source` (`default`, `env`
or `saved` per key) and `settings_env` (the variable name when a value comes
from the environment). `PUT /api/resources/settings` takes the full object:

| Key | Range | Default |
| --- | --- | --- |
| `quiet_enabled` | boolean | `true` |
| `build_commands` | list | builtin list |
| `default_hold_seconds` | 1 to 86400, not more than the maximum | 900 |
| `max_hold_seconds` | 1 to 86400 | 7200 |
| `max_wait_seconds` | 1 to 86400 | 600 |
| `backfill_seconds` | 0 to 120 | 120 |

## API and roles

| Route | Role |
| --- | --- |
| `GET /api/resources` | Viewer |
| `PUT /api/resources/{name}` `{capacity}` | signed-in Admin or Owner |
| `DELETE /api/resources/{name}` | signed-in Admin or Owner |
| `PUT /api/resources/settings` | signed-in Admin or Owner |
| `POST /api/resources/tickets/{ticket}/cancel` | signed-in Admin or Owner |

The write routes need a session also when optional sign-in is off. Every
route returns the full snapshot.

## Agent tools

`resource_acquire` (`resource`, `exclusive`, `max_hold_seconds`),
`resource_wait` (`ticket`), `resource_release` (`ticket`), `resource_status`
and `resource_run` (`resource`, `exclusive`, `max_hold_seconds` and the
managed shell arguments; a command that matches a build prefix also takes a
`build` slot, also on a custom or `gpu` resource). Acquire, wait and release return one ticket as
JSON; status returns the snapshot.

## Web panel

Control Center, Resource guard (`web/src/components/ResourcesPanel.svelte`,
helpers in `web/src/lib/resources.js`) shows capacities with their source,
holders by card, session and run, the queue with positions and estimates, the
history and the settings. A capacity decrease asks for confirmation. Tool rows
show the `resource_wait` stream event and the recorded `resource_wait` key of
a tool entry ("Waiting for a build slot, position 3, about 2m 10s", "Waited
2m 10s for a build slot"). The card inspector reads the snapshot and shows a
note while a run of the card waits.
