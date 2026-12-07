# Resource Guard

The resource guard prevents too many builds, tests, or GPU jobs from running on the controller host at the same time. Each resource has a number of slots. A run gets a ticket for a slot. Tickets are served in order: first in, first out.

## Resources

| Resource | Default capacity | Use |
| --- | --- | --- |
| build | 4 | Builds and test runs. The controller detects build commands automatically. |
| gpu | 1 | GPU jobs, such as model loads and benchmarks. Agents ask for it with a tool. |
| Custom | You set it | Any other shared item, such as a license server or a test database. |

You cannot remove the build and gpu resources. You can change their capacity. You can add and remove custom resources. A custom resource name has 1 to 40 characters: a lowercase letter first, then lowercase letters, digits, or hyphens. The names settings and tickets are reserved. You can remove a custom resource only when no ticket holds or waits for it.

## Automatic build detection

When an agent runs a shell command, the controller compares the command with the build command list. If the command starts with a prefix from the list, the command waits for a build slot before it starts. The slot is released when the command ends.

The default list contains common build and test commands, for example `cargo build`, `cargo test`, `npm run build`, `python3 -m pytest`, `go test`, and `docker build`. You can change the list in Control Center, Resource guard. Each prefix is one or more words. A word can contain letters, digits, and the characters `_ - . / +`. The list can contain at most 256 prefixes of at most 128 characters each. An empty list turns off automatic detection.

`ENTROPY_BUILD_COMMANDS` sets the first list. It is a comma-separated list of command prefixes in the controller process environment. The controller uses it only until an operator saves the settings in Control Center. After that, the saved list applies, and the panel shows "saved setting" as the source.

## Agent tools

Agents can also hold a slot for work that the controller does not detect automatically.

| Tool | What it does |
| --- | --- |
| `resource_acquire` | Asks for a ticket on a resource. Set exclusive to true to take every slot. The optional maximum hold sets the hold time in seconds. |
| `resource_wait` | Waits for a ticket of this run until the controller grants it, or returns the reason why it ended. |
| `resource_release` | Releases a ticket of this run, or leaves the queue. |
| `resource_status` | Returns capacities, holders, queue positions, wait estimates, and recent history. |
| `resource_run` | Takes a slot, runs one managed shell command, and releases the slot. If the command is also a build command, it takes a build slot too. |

A run can release only its own tickets. The controller releases every ticket of a run when the run ends, also after a crash. After a controller restart, open tickets expire. The controller does not run a command again.

## Quiet host

The quiet host is an exclusive ticket on the build resource. It waits until the current holders finish, then keeps all build slots. Other build commands wait until it ends. Use it for timing measurements and benchmarks. You can turn off the quiet host in the settings.

While an exclusive ticket waits, a short job can use a free slot before it only when the job fits in the backfill limit.

## Settings

Open Control Center, then Resource guard. The panel shows each value and its source: default, environment seed, or saved setting.

| Setting | Range | Default |
| --- | --- | --- |
| Capacity of each resource | 1 to 256 | build 4, gpu 1 |
| Quiet host | on or off | on |
| Build commands | 0 to 256 prefixes | builtin list |
| Default hold time | 1 to 86400 seconds, not more than the maximum | 900 seconds |
| Maximum hold time | 1 to 86400 seconds | 7200 seconds |
| Maximum wait for a slot | 1 to 86400 seconds | 600 seconds |
| Backfill limit | 0 to 120 seconds | 120 seconds |

After the maximum hold time, the controller stops the command. On Linux, an unconfined process group gets TERM, then KILL if it is still active after 15 seconds. Bubblewrap closes the PID namespace when its launcher stops, so commands inside it can stop immediately. A command stopped at the hold limit returns exit code 124. A ticket that waits longer than the maximum wait expires. A waiting ticket or a grant the run did not collect also expires if the run does not poll for 60 seconds.

Get distinct resources in name order. If a ticket is waiting, finish waiting for it or release it before requesting a different ticket. A manual hold supervises the run's ordinary managed shell commands, even if they are not builds. Release the hold when the work ends.

When you lower a capacity, the panel asks you to confirm. Current holders finish normally. New tickets wait until fewer slots are in use than the new capacity. Changed times apply to new tickets.

## Status in context

- A chat or card run tool row shows "Waiting for a build slot, position 3, about 2m 10s" while a command waits, and "Waited 2m 10s for a build slot" after it ran.
- The card inspector shows a note when a run of the card waits for a slot.
- The Resource guard panel shows holders with the card, session, and run names, the queue with positions and wait estimates, and the recent history.

## Roles

Every user who can read the panel can see resources, tickets, and settings. To change a capacity, add or remove a resource, change the settings, or cancel a ticket, you must sign in as an Admin or Owner. This applies also when sign-in is off on the controller. Removing a custom resource and canceling a ticket each need a second press to confirm.

From the command line, `entropy-cli resources status` shows the same data. `entropy-cli resources capacity <name> <number>` adds a resource or changes its capacity, and `entropy-cli resources settings <file>` replaces the settings with a JSON file. `entropy-cli resources remove <name> --yes` and `entropy-cli resources cancel <ticket> --yes` remove a resource and cancel a ticket. These commands use the running controller.

The HTTP routes are `GET /api/resources`, `PUT /api/resources/{name}`, `DELETE /api/resources/{name}`, `PUT /api/resources/settings`, and `POST /api/resources/tickets/{ticket}/cancel`. See the [resource guard reference](https://github.com/Quat3rnion/entropy/blob/main/docs/resource-guard.md) for details.
