# Hosts and Runbooks

Use hosts and runbooks for typed maintenance tasks on a registered SSH target. Keep SSH credentials on the controller host.

1. Turn on sign-in in Control Center. Expected result: access to host configuration requires an authenticated user.
2. Add a dedicated SSH key file under the controller state's `ssh-keys/` directory. Keep the directory private and the key readable only by the controller account. Expected result: Entropy can list the key file name without exposing its contents.
3. Add a host and select the key and allowed runbooks. Scan the host's Ed25519 key and compare its fingerprint through a trusted channel. Expected result: Entropy pins the exact host key you approved.
4. Start a typed dry run. Review its planned changes and target fingerprint. Expected result: the card contains a read-only plan for that host.
5. Approve the exact result, then select Apply changes. Expected result: the controller applies only the approved plan and records health results. A package upgrade can run for 60 minutes, and a Compose change for 30 minutes. After that, the run has an unknown outcome.
6. If apply or rollback has an unknown outcome, inspect the host before you take another action. Expected result: you do not replay an uncertain SSH effect.

Only controller-library and bundled recipes can operate on hosts. Project recipes cannot add host authority. Agents can request a dry run and read its state, but they cannot pass SSH commands, read keys, approve, apply, or roll back.

An unknown apply or rollback result needs manual inspection. This release has no in-panel reconciliation for an unknown SSH effect or replacement for a pinned host key.

See the [recipe and runbook guide](https://github.com/Quat3rnion/entropy/blob/main/docs/recipes.md#host-runbooks) before you register a host.
