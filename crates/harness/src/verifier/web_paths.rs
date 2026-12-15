//! Conservative web-only classification of a sealed candidate diff.
//!
//! When the full diff from the original base to the sealed candidate
//! touches ordinary web source files and nothing else, the verifier may run
//! its bounded web checks on the clean checkouts. The mandatory Rust check
//! on the candidate is never replaced; each result is labelled separately.
//! Everything unexpected fails closed: Git errors, an empty diff, any
//! non-web or unknown path, mixed changes, nonregular files, type changes,
//! symlink changes, manifests, policies, configs, scripts, hidden paths
//! and repository instructions.

use std::path::Path;

/// Areas under `web/` whose ordinary files may qualify.
const WEB_AREAS: [&str; 3] = ["src", "test", "dist"];

/// Extensions of ordinary web source files. Scripts, docs, images, fonts,
/// lockfiles and other shapes fail closed.
const WEB_EXTENSIONS: [&str; 10] = [
    "js", "mjs", "cjs", "jsx", "ts", "tsx", "svelte", "css", "json", "html",
];

/// Manifests that stay ineligible even under an allowed area.
const DENIED_FILE_NAMES: [&str; 3] = ["package.json", "package-lock.json", "npm-shrinkwrap.json"];

/// Git file mode of an ordinary tracked file: regular and non-executable.
const REGULAR_MODE: &[u8] = b"100644";

/// True only when every path in `base..candidate` is an ordinary web source
/// file and the diff is not empty. Uses the raw, NUL-separated diff with
/// renames disabled so every record is one path of one kind.
pub(super) fn eligible(repo: &Path, base: &str, candidate: &str, mode: super::GitMode) -> bool {
    let result = mode.command(repo).and_then(|mut command| {
        command
            .args([
                "diff",
                "--raw",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                base,
                candidate,
                "--",
            ])
            .output()
            .map_err(|error| error.to_string())
            .map(|output| (output.status.success(), output.stdout))
    });
    match result {
        Ok((true, stdout)) => classify(&stdout),
        _ => false,
    }
}

/// Every record must describe an ordinary web file, and there must be at
/// least one record. A trailing empty field after the final NUL is expected;
/// anything else malformed fails closed.
fn classify(raw: &[u8]) -> bool {
    let mut fields = raw.split(|byte| *byte == 0);
    let mut seen = false;
    while let Some(meta) = fields.next() {
        if meta.is_empty() {
            return seen && fields.next().is_none();
        }
        let Some(path) = fields.next() else {
            return false;
        };
        if !ordinary_record(meta) || !ordinary_path(path) {
            return false;
        }
        seen = true;
    }
    // A record without its terminating NUL means truncated output.
    false
}

/// One `--raw` record header: `:<oldmode> <newmode> <oldsha> <newsha>
/// <status>`. Only an add, a delete or a modify of regular 100644 files
/// qualifies. Type changes (T), renames, copies and anything else fail
/// closed, and so do symlinks (120000), gitlinks (160000) and executable
/// bits, because their modes are not 100644.
fn ordinary_record(meta: &[u8]) -> bool {
    if meta.first() != Some(&b':') {
        return false;
    }
    let meta = &meta[1..];
    let mut fields = meta.split(|byte| *byte == b' ');
    let (Some(old), Some(new), Some(_), Some(_), Some(status)) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        return false;
    };
    if fields.next().is_some() {
        return false;
    }
    match status.first() {
        Some(b'A') => new == REGULAR_MODE,
        Some(b'D') => old == REGULAR_MODE,
        Some(b'M') => old == REGULAR_MODE && new == REGULAR_MODE,
        _ => false,
    }
}

/// An ordinary tracked path: `web/<src|test|dist>/<file>` with an allowed
/// extension. Hidden components, absolute or traversing paths, backslashes,
/// control characters, manifests, tsconfig files and `*.config.*` build
/// configuration all fail closed.
fn ordinary_path(raw: &[u8]) -> bool {
    let Ok(path) = std::str::from_utf8(raw) else {
        return false;
    };
    if path.is_empty()
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        return false;
    }
    let components: Vec<&str> = path.split('/').collect();
    if components.iter().any(|component| {
        component.is_empty()
            || *component == "."
            || *component == ".."
            || component.starts_with('.')
    }) {
        return false;
    }
    if components.len() < 3 || components[0] != "web" || !WEB_AREAS.contains(&components[1]) {
        return false;
    }
    let file = components[components.len() - 1];
    if DENIED_FILE_NAMES.contains(&file)
        || file.starts_with("tsconfig")
        || file.contains(".config.")
    {
        return false;
    }
    match file.rsplit_once('.') {
        Some((_, extension)) => WEB_EXTENSIONS.contains(&extension),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::GitMode;
    use super::eligible;
    use crate::fixture::DisposableRepo;

    /// Run a Git command and require success, returning trimmed stdout.
    fn git_out(repo: &DisposableRepo, args: &[&str]) -> String {
        let output = repo.git(args);
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("Git output is valid UTF-8")
            .trim()
            .to_owned()
    }

    /// A fixture baseline committed together with a small web tree: the
    /// original base of a candidate.
    fn sealed_base() -> (DisposableRepo, String) {
        let repo = DisposableRepo::new("web-paths");
        // Drop the fixture's uncommitted maintainer edit so the base is clean.
        repo.git_ok(&["checkout", "--", "config.rs"]);
        repo.write("web/src/main.js", "export const mode = 'base';\n");
        repo.write("web/src/App.svelte", "<h1>base</h1>\n");
        repo.write("web/test/main.test.js", "export {};\n");
        repo.write("web/dist/index.html", "<!doctype html>\n");
        repo.git_ok(&["add", "-A"]);
        let tree = git_out(&repo, &["write-tree"]);
        let base = git_out(&repo, &["commit-tree", &tree, "-m", "base"]);
        (repo, base)
    }

    /// Seal edits on top of `parent` the way the rework seal does: write
    /// the attributed content (`None` deletes), record the tree and commit
    /// it onto the parent.
    fn seal(repo: &DisposableRepo, parent: &str, edits: &[(&str, Option<&str>)]) -> String {
        for (path, content) in edits {
            match content {
                Some(content) => repo.write(path, content),
                None => {
                    let target = repo.path(path);
                    if target.is_dir() {
                        std::fs::remove_dir_all(&target).expect("remove sealed directory");
                    } else {
                        std::fs::remove_file(&target).expect("remove sealed file");
                    }
                }
            }
        }
        repo.git_ok(&["add", "-A"]);
        let tree = git_out(repo, &["write-tree"]);
        git_out(
            repo,
            &["commit-tree", &tree, "-p", parent, "-m", "candidate"],
        )
    }

    #[test]
    fn an_ordinary_web_only_candidate_is_eligible() {
        let (repo, base) = sealed_base();
        let candidate = seal(
            &repo,
            &base,
            &[
                (
                    "web/src/main.js",
                    Some("export const mode = 'candidate';\n"),
                ),
                ("web/src/App.svelte", None),
                (
                    "web/test/main.test.js",
                    Some("export {};\nexport const extra = 1;\n"),
                ),
                (
                    "web/dist/index.html",
                    Some("<!doctype html>\n<html></html>\n"),
                ),
                ("web/test/fixtures/data.json", Some("{}\n")),
                ("web/test/browser/run.cjs", Some("module.exports = {};\n")),
                ("web/src/util.ts", Some("export const value = 1;\n")),
            ],
        );
        assert!(eligible(&repo.root, &base, &candidate, GitMode::Standard));
    }

    #[test]
    fn a_candidate_with_any_non_web_path_is_not_eligible() {
        for edits in [
            vec![("crates/harness/src/lib.rs", Some("pub fn lib() {}\n"))],
            vec![(
                "app.rs",
                Some("pub fn add(a: i32, b: i32) -> i32 { a - b }\n"),
            )],
            vec![("docs/plan.md", Some("plan\n"))],
            vec![("web/package.json", Some("{\"name\": \"web\"}\n"))],
            vec![("web/vite.config.js", Some("export default {};\n"))],
            vec![("web/README.md", Some("docs\n"))],
        ] {
            let (repo, base) = sealed_base();
            let candidate = seal(&repo, &base, &edits);
            assert!(!eligible(&repo.root, &base, &candidate, GitMode::Standard));
        }
    }

    #[test]
    fn manifests_configs_scripts_and_hidden_paths_are_not_eligible() {
        for edits in [
            vec![("web/src/package.json", Some("{}\n"))],
            vec![("web/src/settings.config.js", Some("export default {};\n"))],
            vec![("web/test/tsconfig.json", Some("{}\n"))],
            vec![("web/test/browser/scratch.sh", Some("#!/bin/sh\nexit 0\n"))],
            vec![("web/src/.hidden.js", Some("export {};\n"))],
            vec![("web/src/notes.md", Some("instructions\n"))],
        ] {
            let (repo, base) = sealed_base();
            let candidate = seal(&repo, &base, &edits);
            assert!(!eligible(&repo.root, &base, &candidate, GitMode::Standard));
        }
    }

    #[test]
    fn a_mixed_web_and_non_web_candidate_is_not_eligible() {
        let (repo, base) = sealed_base();
        let candidate = seal(
            &repo,
            &base,
            &[
                (
                    "web/src/main.js",
                    Some("export const mode = 'candidate';\n"),
                ),
                ("crates/harness/src/lib.rs", Some("pub fn lib() {}\n")),
            ],
        );
        assert!(!eligible(&repo.root, &base, &candidate, GitMode::Standard));
    }

    #[test]
    fn an_empty_candidate_diff_is_not_eligible() {
        let (repo, base) = sealed_base();
        let tree = git_out(&repo, &["write-tree"]);
        let candidate = git_out(&repo, &["commit-tree", &tree, "-p", &base, "-m", "empty"]);
        assert!(!eligible(&repo.root, &base, &candidate, GitMode::Standard));
    }

    #[test]
    fn a_rename_between_ordinary_web_paths_stays_eligible() {
        let (repo, base) = sealed_base();
        // With renames disabled this records as a delete plus an add.
        let candidate = seal(
            &repo,
            &base,
            &[
                ("web/src/main.js", None),
                (
                    "web/test/moved-main.js",
                    Some("export const mode = 'moved';\n"),
                ),
            ],
        );
        assert!(eligible(&repo.root, &base, &candidate, GitMode::Standard));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_and_mode_changes_are_not_eligible() {
        use std::os::unix::fs::PermissionsExt;
        // A regular web file replaced by a symlink.
        let (repo, base) = sealed_base();
        std::fs::remove_file(repo.path("web/src/App.svelte")).expect("remove file");
        std::os::unix::fs::symlink("../main.js", repo.path("web/src/App.svelte"))
            .expect("create symlink");
        repo.git_ok(&["add", "-A"]);
        let tree = git_out(&repo, &["write-tree"]);
        let candidate = git_out(&repo, &["commit-tree", &tree, "-p", &base, "-m", "symlink"]);
        assert!(!eligible(&repo.root, &base, &candidate, GitMode::Standard));

        // An executable bit on a tracked web file.
        let (repo, base) = sealed_base();
        std::fs::set_permissions(
            repo.path("web/src/main.js"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("set mode");
        repo.git_ok(&["add", "-A"]);
        let tree = git_out(&repo, &["write-tree"]);
        let candidate = git_out(&repo, &["commit-tree", &tree, "-p", &base, "-m", "mode"]);
        assert!(!eligible(&repo.root, &base, &candidate, GitMode::Standard));
    }

    #[test]
    fn an_invalid_revision_fails_closed() {
        let (repo, base) = sealed_base();
        assert!(!eligible(
            &repo.root,
            &base,
            "0000000000000000000000000000000000000000",
            GitMode::Standard
        ));
        assert!(!eligible(&repo.root, "", &base, GitMode::Standard));
    }

    #[test]
    fn a_rework_candidate_is_judged_against_the_original_base() {
        // The predecessor carries the first worker's web-only edits. The
        // rework seals its new edits on top of that tree but commits them
        // onto the original base and publishes the full diff against it,
        // exactly like verify_rework does.
        let (repo, base) = sealed_base();
        seal(
            &repo,
            &base,
            &[(
                "web/src/main.js",
                Some("export const mode = 'predecessor';\n"),
            )],
        );
        let rework_web = seal(
            &repo,
            &base,
            &[(
                "web/test/main.test.js",
                Some("export {};\nexport const extra = 1;\n"),
            )],
        );
        assert!(eligible(&repo.root, &base, &rework_web, GitMode::Standard));

        let rework_mixed = seal(
            &repo,
            &base,
            &[
                ("web/src/main.js", Some("export const mode = 'rework';\n")),
                ("crates/harness/src/lib.rs", Some("pub fn lib() {}\n")),
            ],
        );
        assert!(!eligible(
            &repo.root,
            &base,
            &rework_mixed,
            GitMode::Standard
        ));
    }
}
