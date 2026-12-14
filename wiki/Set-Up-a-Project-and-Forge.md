# Set Up a Project and Forge

Enroll a project before you create cards for a repository. The controller uses the selected project to scope work, tools, profiles, and forge links.

To enroll an existing folder, use a supported Linux controller, including when you connect from Android. The controller built into the Android app does not enroll existing folders.

1. To create a project or enroll a folder, use the **Projects** page. To set the folder for the current project, open **Control Center → Project location**. Use **Browse** to select a folder from the controller's allowed roots.
2. Submit the enrollment form. Review the selected folder and the option to
   create a root `AGENTS.md`. Entropy selects that option by default when
   the file is missing and the controller supports creation. Clear the
   option to enroll without creating the file. Entropy keeps any existing
   `AGENTS.md`. It does not create a starter that would replace `CLAUDE.md`
   as the active guidance. If the folder is not in a Git repository, select
   **Initialize Git and enroll**. Git uses its configured default branch.
   Entropy does not stage files, create a commit, or add a remote. Check
   that the project points to the selected folder.
3. Review the project's sandbox, network, and tool permissions. Expected result: the project permits only the work and network access you intend.
4. To use the controller host sign-in, run `glab auth login --hostname <host>` as the account that runs the controller. Select **Test connection** in the **Connection** panel on the **GitLab** page. A saved project token takes priority over the controller-host GitLab CLI sign-in. A signed-in Admin or Owner can instead add, replace, or remove a masked project-scoped personal access token with `api` scope in that panel. Save the token. Select **Test connection** separately. When the test succeeds, choose the GitLab project and default branch from the lists. Save the settings. Expected result: the panel shows the connected account, and the project uses the selected GitLab project and branch.
5. To link or import a GitLab item, use the GitLab controls. To link or import a Forgejo, Gitea, or Codeberg item, open **Code > Forge** on a remote controller. Choose an issue or pull request, then link it to a card or create a card. Expected result: the controller saves the link in this project.
6. Review imported text before you use it as instructions. Expected result: remote text remains ordinary, untrusted project data.

**Project location** lists the named remotes from the checkout's local Git configuration. If a remote uses different fetch and push addresses, the panel shows both. The list is read-only. It does not set the project's forge or publication target.

### Edit files and use the host terminal

Sign in as an Admin or Owner. If sign-in is off, connect directly to the
controller on loopback. Do not use this mode on a shared host. Other local
users can also get shell access.

In **Files**, select a text file. The preview masks secrets and can show
only part of a file. Select **Edit file** to load the original text, including
secrets. Check the changes before you select **Save**. If the file changed
on disk, copy your edits before you reload it. Apply them to the new text.

**Terminal** starts a shell in the selected project's folder on the
controller host. Check the working directory before you run commands. The shell runs
as the controller account, outside the agent sandbox. It can access files
and credentials outside the project. Check commands before you paste them.
Changes from the editor and shell affect the checkout directly.

### Publish to a secondary upstream

In **Forge > Secondary upstreams**, add a GitHub or GitLab repository and select **Publish target**. A signed-in Admin or Owner must store a token for this project and repository. The checkout must have a matching Git remote. A mirror label alone does not copy code or permit publication.

When you approve a verified card, leave **Secondary destination** empty to use the primary upstream. Or select one secondary, choose a branch push or a draft pull or merge request, and check the repository and commit before you confirm. This replaces publication to the primary for this approval. Entropy does not merge on the secondary. Create and sign releases outside Entropy.

Secondary publication is not available for patch-only projects or phone workspaces.

If the controller cannot write to the folder before Git initialization starts, correct access and confirm enrollment again. If initialization starts but enrollment fails, check the folder before you try again. If it is now a checkout, enroll it as is. Create the first Git commit before you use features that require a commit or a worktree.

If guidance creation fails, you can enroll again with **Create AGENTS.md if
missing** cleared. Git initialization, if it succeeded, is not undone.

Use `AGENTS.md` for verified commands, conventions, and project constraints.
Agents can maintain this guidance during authorized coding work. The file
does not grant permissions. Keep secrets and notes for individual tasks out
of it.

New GitLab setups do not need a token environment variable. The controller uses a saved project token before its controller-host GitLab CLI sign-in. The panel masks the token, and the controller encrypts it. The controller binds the token to this Entropy project and its enrolled HTTPS origin. If the project has no remote, the configured `ENTROPY_GITLAB_WEB` endpoint supplies the trusted default origin.

Existing GitLab token-variable references still work when the project has no remote or when the configured `ENTROPY_GITLAB_API` and `ENTROPY_GITLAB_WEB` origins match the enrolled origin. For a different enrolled origin, use the saved project token or controller-host GitLab CLI sign-in. The controller uses the personal access token for GitLab connection checks, project discovery, and reading, linking, and importing items.

The token does not provide Git transport or autonomous publication credentials. GitLab publication still uses the GitLab CLI and the configured Git/SSH credentials. Existing publication gates still apply.

## Connect GitHub

Enroll a project with a `github.com` remote. Open **Code > Forge**. On the
controller host, run `gh auth login --hostname github.com` as the account that
runs the controller. Or, as a signed-in Admin or Owner, add a personal access
token in **GitHub connection**. The controller encrypts the token for this
project. It uses the stored token before the host sign-in.

Select **Test connection** to check the account. Saving, replacing, or
removing a token does not contact GitHub. Open a card's **Links** tab to
browse or link a GitHub issue or pull request. This token does not configure
Git transport, CI log access, or publication.

## Connect Forgejo, Gitea, or Codeberg

For a self-hosted Forgejo or Gitea instance, set ENTROPY_FORGE_INSTANCES in the controller host environment. Use a JSON array with one entry per instance.

```json
[
  {
    "kind": "forgejo",
    "base_url": "https://forge.example:8443/forge/",
    "ssh_base_url": "ssh://git@ssh.forge.example:2222/repos/"
  }
]
```

Set kind to forgejo or gitea. Set base_url to the instance's HTTPS web base, not its /api/v1 endpoint. Include its port and path prefix. Do not add a token_env field or a token value. Restart the controller after you change this environment variable.

Do not put Forgejo, Gitea, or Codeberg token values in this JSON or in environment variables. Manage those tokens through the shared panel.

The optional ssh_base_url field applies to SSH clone URLs. Set it only when the project uses SSH. Use ssh:// or git@host:path syntax.

These clone origins match this example:

```text
https://forge.example:8443/forge/owner/repo.git
ssh://git@ssh.forge.example:2222/repos/owner/repo.git
```

Match the clone origin exactly. Its transport, host, port, and path prefix must match the configured base. The SSH user name must also match. A host name alone does not match.

Codeberg uses the built-in preset for https://codeberg.org. Do not add it to the JSON array.

Entropy encrypts each token in controller state. A token is shared by projects that use the same forge provider and exact HTTPS instance URL. The URL's port and path prefix are part of its identity. This does not limit a token to one repository.

Open **Code > Forge** in the shared panel to manage an instance token. A signed-in administrator can add, replace, or remove the token. Confirm removal to clear it. The panel masks the value and reports only whether a token is stored. It does not return the token value. You do not need to create or edit a token file.

The shared panel is intended for Web, Desktop, and Android, including remote and on-phone Android controllers. On-phone coverage here is limited to source lookup, issue and pull request reads, and administrator token management. Use a remote controller for card links and imports. In the native terminal client, press F6 to open **Admin: Forge token**.

In the shared panel, select **Check account** after you save or replace a token. This check is separate from saving the token. If it fails, do not treat the connection as verified.

Without a token, Entropy sends unauthenticated read requests. Public issues and pull requests may load only if the forge allows public API reads.

Entropy uses a project's saved clone URL when one exists. Otherwise, it reads the single local origin from the enrolled checkout. Confirm that this URL points to the intended repository. The origin selects which repository Entropy reads; it does not limit the token to that repository. The forge applies the token's access rules.

For token details, see [Forgejo access token scopes](https://forgejo.org/docs/latest/user/authentication/token-scope/) and [Gitea API usage](https://docs.gitea.com/development/api-usage/).

The GitLab integration uses the GitLab REST API for issue and merge-request links. On remote controllers, the connected Forge view supports issue and pull request reads, links, and imports for Forgejo, Gitea, and Codeberg. It does not support Entropy publication, draft pull requests, automatic merge, or forge wait on these providers. GitHub and GitLab publication use separate forge tooling and project publication policy. Review the current limits before publication.

See [Git and GitLab integration](https://github.com/Quat3rnion/entropy/blob/main/docs/git-and-gitlab.md), [Control Center settings](https://github.com/Quat3rnion/entropy/blob/main/docs/settings.md), and [Known Gaps](Known-Gaps).
