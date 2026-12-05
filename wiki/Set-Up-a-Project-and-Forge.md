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
4. To link GitLab, open the GitLab settings for the project. Enter the GitLab project and default branch, and set the name of the host environment variable that holds the token. Expected result: Entropy verifies the token and displays its account name.
5. Link or import an issue or merge request from the project's forge view. Expected result: the controller creates a card or link in this project.
6. Review imported text before you use it as instructions. Expected result: remote text remains ordinary, untrusted project data.

If the controller cannot write to the folder before Git initialization starts, correct access and confirm enrollment again. If initialization starts but enrollment fails, check the folder before you try again. If it is now a checkout, enroll it as is. Create the first Git commit before you use features that require a commit or a worktree.

If guidance creation fails, you can enroll again with **Create AGENTS.md if
missing** cleared. Git initialization, if it succeeded, is not undone.

Use `AGENTS.md` for verified commands, conventions, and project constraints.
Agents can maintain this guidance during authorized coding work. The file
does not grant permissions. Keep secrets and notes for individual tasks out
of it.

For GitLab, use a personal access token with `api` scope. Store its value in the controller host environment under the configured variable name. Entropy does not store that token in project state.

The forge integration uses the GitLab REST API for issue and merge-request links. GitHub and GitLab publication use separate forge tooling and project publication policy. Review the current release limits before publication.

See [Git and GitLab integration](https://github.com/Quat3rnion/entropy/blob/main/docs/git-and-gitlab.md), [Control Center settings](https://github.com/Quat3rnion/entropy/blob/main/docs/settings.md), and [Known Gaps](Known-Gaps).
