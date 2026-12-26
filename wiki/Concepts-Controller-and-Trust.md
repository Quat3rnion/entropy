# Concepts: Controller and Trust

The controller is the source of truth for projects, board state, tool policy, access roles, and run records. The browser is a management surface. It does not grant itself authority.

1. The controller matches each request against its route catalogue. Expected result: unknown operations do not dispatch.
2. The controller checks the caller's role and project scope. Expected result: a request outside that authority is refused.
3. The controller checks tool policy before it runs an allowed tool. Expected result: a call can be allowed, held for approval, or denied.
4. For commands that run in the worker sandbox, the sandbox limits where and how they run. Expected result: tool approval does not remove sandbox restrictions.
5. The controller records run results and check evidence. Expected result: absent evidence stays absent instead of appearing as a pass.

On the **Projects** page, **Off (trusted local)** means the project does not request
the worker sandbox. If the controller permits a command to run without it,
the command has the controller account's file access. **Best effort** can
also run without the sandbox if isolation is unavailable and the controller
permits it. **Required** refuses to fall back. When a command runs without
the sandbox, do not rely on the sandbox's filesystem or network restrictions.

A project with specialist profiles is an exception: its commands run in the sandbox without network, whatever the saved setting is. Only a General card run in a trusted local worktree runs on the host. A project without specialist profiles keeps its saved setting, also when another project has specialists. With the sandbox off, its commands can read and write every file of the controller account, also the controller state. With the host network, also in the sandbox, they can reach services on the host. While sign-in is off, they can call the controller API, also for the memory of specialists in other projects. Check each project with the sandbox off or with the host network.

Keep the controller on a trusted host. Protect its state directory because it can contain credentials, session records, and project data. Set up the first owner on loopback and turn sign-in on in **Control Center → Access**. Check that a signed-out browser asks you to sign in. Only then expose the controller through a trusted HTTPS reverse proxy. Let the proxy send `X-Forwarded-Proto: https`, so that the browser sends the session cookie over HTTPS only.

A new password has at least 12 characters. A session ends after 30 days without use, also for a token that a script uses. After 5 wrong passwords from one address, each new try from that address waits some seconds; no account is locked.

A signed-in Owner can open **Access** and select **Change role or password** for a user. The role and the password are two separate operations.

- **Save role** changes only the role. A promotion keeps active sessions and gives them the new role. A demotion ends all sessions for that user. The controller refuses to demote the last Owner.
- **Set password** uses the saved role, never an unsaved role choice. The form shows which role stays in effect. A new password ends every session of that user. If the user is you, you sign out and sign in again.
- **Remove** deletes the user and their sessions. Removing yourself ends your session on every device. The controller refuses to remove the last Owner.

API clients use `PATCH /api/auth/users/{name}/role` to change a role:

```json
{"role":"operator"}
```

Treat repository files, issue text, plugin packages, and remote tool output as untrusted input. Review code and grants before you enable extensions. Keep SSH keys on the controller host, outside project files and transcripts.

For role and route details, see [Control Center settings](https://github.com/Quat3rnion/entropy/blob/main/docs/settings.md), the [HTTP API reference](https://github.com/Quat3rnion/entropy/blob/main/docs/api-reference.md), and [SECURITY.md](https://github.com/Quat3rnion/entropy/blob/main/SECURITY.md).

## Root rights

An agent gets root rights only through a request that an Admin or Owner approves. The controller runs the exact approved script. Sign-in must be on. A sudo password stays in memory only. This does not limit an agent whose commands run outside the sandbox: it can log in as root where a key of the controller user permits it. See [Run a Card](Run-a-Card).
