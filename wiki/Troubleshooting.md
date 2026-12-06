# Troubleshooting

Use the symptom to choose a check. Stop when the result does not match the expected result.

1. **The web panel does not open.** Check whether `ENTROPY_WEB_DIR` points to the panel files. If it is unset, the controller serves only the API. Expected result: the panel loads from the configured directory or a separate proxy.
2. **The health check passes, but a card cannot run.** Check the sandbox status and the host's Bubblewrap and user-namespace support. Expected result: worker isolation reports ready; an HTTP health response alone is not enough.
3. **A provider test fails.** Check the endpoint, model, protocol, and credential source on the controller host. Expected result: the test reports a real connection result and any discovered model IDs.
4. **The provider concurrency controls are unavailable.** If the page says, "This controller does not offer concurrency caps," the controller does not support caps. Use a controller release that supports caps. If the page says, "The controller did not report access for this action," report a controller/panel access-hint issue. Changing a role will not add a missing hint. If the page says, "Needs the admin role," sign in as Admin or Owner. Expected result: the panel shows cap controls and an accurate access hint.
5. **A required check has no result.** Read its status as `not_run`. Do not mark the check passed. Expected result: the card remains unverified until the check runs.
6. **A card is blocked or stalled after an interruption.** Inspect its run and the target system. Do not repeat an effect with an unknown result. Expected result: the operator reconciles the effect before dispatch resumes.
7. **Language-server diagnostics are pending or empty.** Check that the configured server is installed and that its prerequisite is present. A cold Rust project can take longer than the request wait. Expected result: diagnostics report a real result or stay pending; they do not imply a clean project.
   In **Control Center → Language servers**, select **Check installed servers** after you install or move a server. The check looks for the executable as the controller user. It does not start the server. With a remote controller, install the server on the controller host, not on the device that shows the panel. If a program is not accessible, check the permissions on the executable and its parent directories, including the target of any symbolic link. A file on your shell's `PATH` is not necessarily on the controller's `PATH`.
8. **Release verification fails.** Stop. Compare the key, tag, checksum, certificate fingerprint, and provenance with the official release information. Expected result: install only artifacts whose required checks pass.

For a controller error, record the release version, distribution format, affected component, expected result, actual result, and safe reproduction steps. Remove credentials and private data from logs before sharing them.

See [INSTALL.md](https://github.com/Quat3rnion/entropy/blob/main/INSTALL.md), [the install guide](https://github.com/Quat3rnion/entropy/blob/main/docs/install.md), and [SECURITY.md](https://github.com/Quat3rnion/entropy/blob/main/SECURITY.md).
