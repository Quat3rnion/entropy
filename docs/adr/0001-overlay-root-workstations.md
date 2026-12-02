# Workstations use a persistent overlay root per agent, without real root

Each agent gets a workstation per project: a writable overlay layer on top of the host's read-only root filesystem, plus a persistent home, mounted by bubblewrap in an unprivileged user namespace. Agents can install user-space tools and change files under the overlay as if it were their own computer, but they never hold real root, and their changes never touch the host. We chose this over a per-command throwaway sandbox (nothing persisted, so agents repeated setup every run) and over a long-lived Docker container per agent (it needs the Docker daemon, which is root-equivalent, and costs much more memory and disk). Docker stays the choice for reusable project environments (see the environments card).

## Consequences

- An unprivileged overlay needs kernel support for overlayfs in user namespaces. The controller checks for it and fails closed when it is not available, in the same way as the sandbox.
- Overlay layers and homes take disk space. They have quotas, the operator can see and reset them, and caches can be pruned.
- Card worktrees stay outside the overlay, so attribution, checkpoints and the verifier keep working unchanged.
