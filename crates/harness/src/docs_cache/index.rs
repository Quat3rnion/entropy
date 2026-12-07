//! The indexer: turns local Markdown and HTML files into stored pages with
//! chunks and full-text rows. Pure file reads plus the existing HTML
//! converter; no network in this milestone.

use crate::docs_cache::store::{
    CheckState, DocsStore, IndexReport, Library, VersionOrigin, VersionState,
};
use crate::fs::FileExplorer;
use std::path::{Path, PathBuf};

impl DocsStore {
    /// Index a local folder source into the library's `local` version.
    pub fn index_local(
        &self,
        library_id: i64,
        explorer: &FileExplorer,
    ) -> Result<IndexReport, String> {
        let library = self
            .library(library_id)
            .ok_or_else(|| "docs store: unknown library".to_string())?;
        index_local(self, &library, explorer)
    }
}

/// Index a local folder source into its library's `local` version.
///
/// The folder must sit inside one of the allowed picker roots; symlink
/// escapes are skipped, never followed. Markdown files are stored as text;
/// HTML files pass through the `web_fetch` converter and are stored as
/// Markdown. PDF files are counted as skipped until DC5 lands.
pub(crate) fn index_local(
    store: &DocsStore,
    library: &Library,
    explorer: &FileExplorer,
) -> Result<IndexReport, String> {
    if library.kind != crate::docs_cache::store::SourceKind::Local {
        return Err("only local libraries index from a folder".into());
    }
    let folder = explorer
        .browse_path(&library.source_ref)
        .map_err(|err| err.to_string())?;
    if !folder.is_dir() {
        return Err(format!(
            "docs store: local source {} is not a directory",
            library.source_ref
        ));
    }
    let version_id = store.ensure_version(
        library.id,
        "local",
        VersionState::Indexed,
        VersionOrigin::Manual,
    )?;
    let mut report = IndexReport {
        pages: 0,
        bytes: 0,
        skipped: 0,
    };
    let mut files = Vec::new();
    collect_files(&folder, &mut files)?;
    files.sort();
    for path in files {
        let relative = path
            .strip_prefix(&folder)
            .unwrap_or(path.as_path())
            .to_string_lossy()
            .replace('\\', "/");
        let extension = path
            .extension()
            .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        match extension.as_str() {
            "md" | "markdown" => {
                let Ok(body) = std::fs::read_to_string(&path) else {
                    report.skipped += 1;
                    continue;
                };
                let title = markdown_title(&body, &path);
                store
                    .store_page(
                        version_id,
                        &relative,
                        "text/markdown",
                        &title,
                        &body,
                        None,
                        None,
                        CheckState::Ok,
                    )
                    .map_err(|err| err.to_string())?;
                report.pages += 1;
                report.bytes += body.len();
            }
            "html" | "htm" => {
                let Ok(raw) = std::fs::read_to_string(&path) else {
                    report.skipped += 1;
                    continue;
                };
                let base = url::Url::from_directory_path(&folder).map_err(|()| {
                    "docs store: the local source path is not absolute".to_string()
                })?;
                let target = base.join(&relative).unwrap_or_else(|_| base.clone());
                let (title, body) = match crate::web_fetch::html_to_markdown(&raw, &target) {
                    Ok(converted) => converted,
                    Err(_) => {
                        report.skipped += 1;
                        continue;
                    }
                };
                let title = if title.trim().is_empty() {
                    path.file_stem()
                        .map(|stem| stem.to_string_lossy().to_string())
                        .unwrap_or_default()
                } else {
                    title
                };
                store
                    .store_page(
                        version_id,
                        &relative,
                        "text/html",
                        &title,
                        &body,
                        None,
                        None,
                        CheckState::Ok,
                    )
                    .map_err(|err| err.to_string())?;
                report.pages += 1;
                report.bytes += body.len();
            }
            "pdf" => report.skipped += 1,
            _ => {}
        }
    }
    Ok(report)
}

/// Walk a folder without following symlinks. Hidden folders, `target` and
/// `node_modules` are skipped, like the file explorer does.
fn collect_files(folder: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut stack = vec![folder.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let read = std::fs::read_dir(&dir).map_err(|err| err.to_string())?;
        for entry in read {
            let entry = entry.map_err(|err| err.to_string())?;
            let path = entry.path();
            let file_type = entry.file_type().map_err(|err| err.to_string())?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() {
                out.push(path);
            }
            // Symlinked entries are skipped: a symlink can escape the allowed
            // root and must never widen the local source.
        }
    }
    Ok(())
}

/// Title for a Markdown page: the first ATX heading, else the file stem.
fn markdown_title(body: &str, path: &Path) -> String {
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hashes) {
            let rest = &trimmed[hashes..];
            if rest.starts_with([' ', '\t']) {
                let title = rest.trim().trim_end_matches('#').trim_end();
                if !title.is_empty() {
                    return title.chars().take(256).collect();
                }
            }
        }
        break;
    }
    path.file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docs_cache::store::SourceKind;

    #[test]
    fn a_local_source_outside_the_roots_is_refused() {
        let dir =
            crate::types::scratch_root().join(format!("dc1-index-refused-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = DocsStore::open_in_memory().unwrap();
        let library = store
            .add_library("outside", SourceKind::Local, "/nonexistent-folder")
            .unwrap();
        let explorer = FileExplorer::new(vec![dir.clone()]);
        let error = index_local(&store, &library, &explorer).unwrap_err();
        assert!(error.contains("root"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
