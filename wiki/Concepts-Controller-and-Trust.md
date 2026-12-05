# Concepts: Controller and Trust

The controller is the source of truth for projects, board state, tool policy, access roles, and run records. The browser is a management surface. It does not grant itself authority.

1. The controller matches each request against its route catalogue. Expected result: unknown operations do not dispatch.
2. The controller checks the caller's role and project scope. Expected result: a request outside that authority is refused.
3. The controller checks tool policy before it runs an allowed tool. Expected result: a call can be allowed, held for approval, or denied.
4. The worker sandbox limits where and how a permitted command runs. Expected result: tool approval does not remove sandbox restrictions.
5. The controller records run results and check evidence. Expected result: absent evidence stays absent instead of appearing as a pass.

Keep the controller on a trusted host. Protect its state directory because it can contain credentials, session records, and project data. Use a trusted HTTPS reverse proxy for remote access. Create the first owner before you expose a new controller on a shared network.

Treat repository files, issue text, plugin packages, and remote tool output as untrusted input. Review code and grants before you enable extensions. Keep SSH keys on the controller host, outside project files and transcripts.

For role and route details, see [Control Center settings](https://github.com/Quat3rnion/entropy/blob/main/docs/settings.md), the [HTTP API reference](https://github.com/Quat3rnion/entropy/blob/main/docs/api-reference.md), and [SECURITY.md](https://github.com/Quat3rnion/entropy/blob/main/SECURITY.md).
