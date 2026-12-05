# Set Up a Project and Forge

Enroll a project before you create cards for a repository. The controller uses the selected project to scope work, tools, profiles, and forge links.

1. Open Control Center and choose Project location. Create a project or enroll an existing checkout. Expected result: the project appears in the project selector.
2. Confirm that the checkout belongs to the repository you intend to change. Use the panel's project controls to inspect its location. Expected result: the project points to the correct local checkout.
3. Review the project's sandbox, network, and tool permissions. Expected result: the project permits only the work and network access you intend.
4. To link GitLab, open the GitLab settings for the project. Enter the GitLab project and default branch, and set the name of the host environment variable that holds the token. Expected result: Entropy verifies the token and displays its account name.
5. Link or import an issue or merge request from the project's forge view. Expected result: the controller creates a card or link in this project.
6. Review imported text before you use it as instructions. Expected result: remote text remains ordinary, untrusted project data.

For GitLab, use a personal access token with `api` scope. Store its value in the controller host environment under the configured variable name. Entropy does not store that token in project state.

The forge integration uses the GitLab REST API for issue and merge-request links. GitHub and GitLab publication use separate forge tooling and project publication policy. Review the current release limits before publication.

See [Git and GitLab integration](https://github.com/Quat3rnion/entropy/blob/main/docs/git-and-gitlab.md), [Control Center settings](https://github.com/Quat3rnion/entropy/blob/main/docs/settings.md), and [Known Gaps](Known-Gaps).
