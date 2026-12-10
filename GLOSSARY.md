# Entropy

Entropy is a self-hosted harness where agents do development and sysadmin work on kanban cards, under an operator's control.

## Runs

**Card run lifecycle**:
The sequence that admits a card attempt, runs its phases, checks the result,
and hands off the outcome. It records which effects can continue after an
interruption and which need operator reconciliation.

**Run context**:
The identity, authority, and settings that apply to one phase of a run.
A child run can add limits, but cannot remove the limits it inherits.

**Tool call policy**:
The rules that determine which tools a run can see and whether a call is
allowed, needs operator approval, or is denied.
_Avoid_: sandbox (the sandbox confines execution after a call is allowed)

## Controller

**Route catalogue**:
The authoritative list of controller HTTP operations, their access rules,
and their request and response shapes.

## Memory

**Memory mode**:
The profile setting that selects classic memory or event-log memory for a run.

**Event log (L2)**:
The ordered record of redacted events available to event-log memory. It is
separate from the records that control work on a card.

**Cited fact (L0)**:
A short statement with references to events that support it. An accepted
fact can enter run context; a stale fact cannot.

**Episode summary (L1)**:
A description of a completed run that points to its range in the event log.

**Purge tombstone**:
A record that an event was removed. It does not contain the event's content.

## Workstations

**Platform capabilities**:
The features a controller or launcher can use on its platform, such as a
worker sandbox, shell tools, Git, and Docker workers. A supported feature can
still be unavailable if a required program or service is not ready.

**Workspace mode**:
The project setting that fixes the file access an agent and its worker
commands have. `trusted_local`, the default, keeps the earlier behaviour.
`folder` confines file tools and worker subprocesses to one
controller-selected root and adds no host mounts. `managed` adds
per-agent and per-project rules and directory mounts. A run that carries a
policy it cannot enforce is refused; it never runs unconfined.
_Avoid_: sandbox mode (that setting chooses the isolation mechanism)

**Eligible host roots**:
The list of host directories that the owner sets for the managed workspace
mode. A host grant can only mount a directory under one of these roots.
Only an admin can change the list.

**Host grant**:
A per-agent managed workspace rule that mounts one host directory into a
sandboxed worker command. A grant is read-only by default; a live write to
the host needs an explicit opt-in and never happens in plan mode. Mounted
content is never part of the Git patch.

**Workstation**:
The persistent, isolated computer an agent sees: its own root filesystem layer, its home, and its terminals. There is one workstation per agent per project, and it lasts across sessions and card runs.
_Avoid_: container, VM, box, sandbox (the sandbox is how the controller confines a command, not what the agent sees)

**Home**:
The agent's own writable home folder on its workstation. User-space tools, caches and dotfiles persist there.
_Avoid_: profile dir, user dir

**Terminal**:
A named shell context in a session. It keeps its terminal state between commands, but each command still runs as a new, short-lived process. A session has the terminal `default`, and the agent can open other named terminals, up to four in total.
_Avoid_: shell session, console, pty

**Terminal state**:
What a terminal remembers between commands: the working folder, the exported environment variables, the shell functions and aliases, and the shell options. Background processes and secret values are never part of it.
_Avoid_: environment (that word alone means only variables)

**Terminal profile**:
The setup that runs when a terminal starts, before the session's own changes. A project defines it in a file in the repository.
_Avoid_: rc file, init script

**Terminal brief**:
The short description of an agent's terminals and workstation given at the start of a session or card run.
_Avoid_: status dump, environment report

## Messaging

**Inbox**:
The folder in an agent's home where files sent to it in messages are delivered.
_Avoid_: downloads, drop folder

**Transferred file**:
A file attached to an agent message. The controller stores it once by content and delivers it to each recipient's inbox.
_Avoid_: upload, attachment (attachment means a file the operator adds to chat)

## Recipes

**Recipe**:
A named, versioned TOML workflow. It defines the inputs, agent, permitted
tools, prompts, checks, and optional approval gates for repeatable work.

**Recipe run**:
One execution of a recipe on a card. It keeps the parameter values, version,
and exact content hash of the recipe and its sub-recipes.

**Recipe check**:
A command that supplies an exit code and output as evidence. If the command
did not run, its state is `not_run`.

**Host**:
A registered SSH target. A VM guest is a host with a `vm` tag, not a
hypervisor API target.

**Runbook**:
A controller-trusted recipe that defines typed dry-run, apply, health and
rollback steps for a host.

**Dry run**:
A read-only check that records planned changes and a fingerprint of the
target state. An operator must approve that exact result before apply.
