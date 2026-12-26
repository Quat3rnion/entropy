# Unreleased

This file lists changes since [v0.5.4](v0.5.4.md). Copy it into the release notes of the next version.

- **Folders without Git:** Cards now run, verify, go to review and get approval in a plain folder, in a repository with no commit, and in a subfolder of a repository. Entropy never initializes or commits in these folders. Review shows the files before and after. The verification command runs in the folder and says so. Worktrees, best-of, delegation, automatic review and publication say that they need a Git repository with a commit.
- **Folder import:** A plain folder no longer needs Git. Git initialization is now a choice. The home folder, the folders above it and `/` cannot be imported without Git.
- **Work without file changes:** A card that did its work with commands, for example server administration, can finish after the reminder with `NO_CHANGE: commands - ...`. You read the evidence and approve.
- **Repository map:** A folder without a Git commit no longer adds a warning to the run.
- **Unreachable providers:** The error now says that the server is not reachable and how to run the card again.
- **Default check:** `cargo test` is the default only when the project root has a `Cargo.toml`. Other projects without a check command show `not_run`. A Cargo check or the default of the `tests` and `diagnostics` tools never takes a manifest from a parent folder.
- **Waits for the operator:** A worker that ends with `BLOCKED: <action>` now holds the card with that action, as a `question` does. You get one notification. Your answer returns the card to Ready.
- **Checking:** A card that runs its check shows **Checking** and the command.
- **Subfolder projects:** A project that is a subfolder of a repository now runs in folder mode. It no longer has worktrees, best-of, delegation, automatic review or publication. Import the repository root to use them. Earlier versions verified the edits of such a project at the wrong paths.
- **Unchecked candidates:** A candidate without a check cannot be approved for publication, and a best-of attempt without a check is not verified.

## Root requests

- An agent in chat or in a card run can ask to run one exact script as root, on the controller computer or on a machine over SSH. The tool is `root_request`. A signed-in Admin or Owner reads the script and approves each request. The controller runs the script one time.
- The `sudo` password stays in memory for at most 30 minutes, for one card or chat session and one machine. Entropy does not store it.
- Windows controllers and Android do not have this function.
- A run that waits for a root request blocks its card with "Waiting for you: root on <machine>".
- The Linux server process is not dumpable. `/proc/<pid>/exe`, the memory and the environment of the controller are no longer readable without root, and it writes no core file. A script that compares the running binary needs `sudo`.
- Root requests need sign-in. The output of a root script is not shown to the Viewer role.
- A root password is accepted only from the controller computer or over HTTPS. Set `ENTROPY_TRUSTED_PROXY` for a reverse proxy on another address.
