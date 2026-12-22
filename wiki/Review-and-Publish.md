# Review and Publish

Review the recorded changes before you approve publication. Verification and approval are separate decisions.

1. Open the card's review view. Inspect the patch, changed files, and card history. Expected result: you understand the proposed change and its source.
2. Review each required check. Open its result and compare it with the acceptance criteria. Expected result: every required check has a result; missing evidence remains `not_run`.
3. Check the current candidate and target branch before approval. Expected result: you know which verified commit the publication request will use.
4. Approve only when the patch and evidence meet the card's criteria. Expected result: the controller records review approval and queues publication according to project policy.
5. Inspect the publication result in the card. Expected result: the card records the forge outcome or a reason that publication did not complete.

After a merge, the controller fetches the target branch and moves your local default branch only if this is a clean fast-forward. It never stashes, resets or switches branches. It does not overwrite untracked or ignored files, and it needs Git 2.46 or later. A `publish.base_updated`, `publish.base_kept` or `publish.base_fetch_failed` card event tells you what happened.

Project publication policy can select a local patch, a draft pull or merge request, human approval, or auto-merge. The controller publishes an approved, verified commit; an agent cannot approve or publish its own card through board tools.

Review the target on GitHub or GitLab when the policy requires an operator or maintainer action. A failed pipeline can return work to Ready. A missing or stale check does not pass.

Project-scoped publisher credentials and several live publication cases remain unqualified in v0.1.0. Read [Known Gaps](Known-Gaps) before you enable publication. For exact behavior, see [Git and GitLab integration](https://github.com/Quat3rnion/entropy/blob/main/docs/git-and-gitlab.md), [the settings guide](https://github.com/Quat3rnion/entropy/blob/main/docs/settings.md), and [the release notes](https://github.com/Quat3rnion/entropy/blob/main/docs/release-notes/v0.1.0.md).
