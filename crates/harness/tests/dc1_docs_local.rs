//! DC1: the local documentation cache. Store, indexer, FTS-only search, and
//! the docs_list / docs_search / docs_read tools, with no network at all.

use harness::controller::Controller;
use harness::docs_cache::{DocsStore, SourceKind};
use harness::fs::FileExplorer;
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use serde_json::json;
use std::fs;
use std::sync::Arc;

fn state_dir(name: &str) -> std::path::PathBuf {
    Controller::scratch(name)
}

fn store(dir: &std::path::Path) -> Arc<DocsStore> {
    Arc::new(DocsStore::open(dir).unwrap())
}

fn fixture_library(dir: &std::path::Path, name: &str) -> (Arc<DocsStore>, i64, std::path::PathBuf) {
    eprintln!("dc1-debug: open store");
    let store = store(dir);
    eprintln!("dc1-debug: store open");
    let folder = dir.join("sources").join(name);
    fs::create_dir_all(folder.join("guide")).unwrap();
    fs::write(
        folder.join("README.md"),
        "# Fixture docs\n\nThis library documents the fixture package.\n",
    )
    .unwrap();
    fs::write(
        folder.join("guide").join("install.md"),
        "# Guide\n\n## Installing\n\nInstall the fixture with the fixture installer.\n\n\
         ## Offline mode\n\nThe fixture works offline from the local cache. No network is needed.\n",
    )
    .unwrap();
    fs::write(
        folder.join("guide").join("page.html"),
        "<html><head><title>Fixture page</title></head><body><main>\
         <h1>Fixture page</h1><p>The fixture page explains <b>offline</b> reading.</p>\
         </main></body></html>",
    )
    .unwrap();
    eprintln!("dc1-debug: add library");
    let library = store
        .add_library(name, SourceKind::Local, folder.to_str().unwrap())
        .unwrap();
    eprintln!("dc1-debug: library added, index local");
    let report = store
        .index_local(library.id, &FileExplorer::new(vec![dir.to_path_buf()]))
        .unwrap();
    eprintln!("dc1-debug: indexed {report:?}");
    assert!(
        report.pages >= 3,
        "fixture library must index its files: {report:?}"
    );
    (store, library.id, folder)
}

fn call_result(
    docs: &Arc<DocsStore>,
    tool: &str,
    args: serde_json::Value,
    egress: NetworkPolicy,
) -> Result<String, harness::tools::ToolError> {
    let registry = ToolRegistry::builtins();
    let root = harness::types::scratch_root();
    let ctx = ToolContext {
        root: root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(root)),
        card_id: "dc1-docs".to_string(),
        owner: "test".to_string(),
        services: ToolServices {
            docs: Some(docs.clone()),
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    };
    registry
        .call(tool, &args, &ctx, &ToolEgress { policy: egress })
        .map(|result| result.output)
}

fn call(docs: &Arc<DocsStore>, tool: &str, args: serde_json::Value) -> String {
    // The docs tools are local: they must work under the Offline policy.
    call_result(docs, tool, args, NetworkPolicy::Offline)
        .unwrap_or_else(|err| panic!("{tool} failed: {err}"))
}

#[test]
fn the_registry_advertises_the_docs_tools() {
    let registry = ToolRegistry::builtins();
    let names = registry.names();
    for tool in ["docs_list", "docs_search", "docs_read"] {
        assert!(names.contains(&tool), "missing builtin tool {tool}");
    }
    assert!(harness::tools::schema("docs_search").is_some());
    assert!(harness::tools::schema("docs_read").is_some());
}

#[test]
fn an_empty_install_reports_an_honest_empty_state() {
    let dir = state_dir("dc1-empty");
    let docs = store(&dir);
    let output = call(&docs, "docs_list", json!({}));
    assert!(output.contains("No documentation libraries"), "{output}");
    let output = call(&docs, "docs_search", json!({"query": "anything"}));
    assert!(output.contains("fts_only"), "{output}");
    assert!(output.to_lowercase().contains("no "), "{output}");
}

#[test]
fn a_local_library_indexes_markdown_and_html() {
    let dir = state_dir("dc1-local");
    let (docs, library, _folder) = fixture_library(&dir, "fixture-docs");
    let output = call(&docs, "docs_list", json!({}));
    assert!(output.contains("fixture-docs"), "{output}");
    assert!(output.contains("local"), "{output}");
    // The store sees the indexed pages and versions.
    let versions = docs.versions(library).unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(docs.page_count(library).unwrap(), 3);
}

#[test]
fn search_returns_ranked_hits_with_heading_paths_and_honest_mode() {
    let dir = state_dir("dc1-search");
    let (docs, _library, _folder) = fixture_library(&dir, "fixture-docs");
    let output = call(&docs, "docs_search", json!({"query": "offline"}));
    assert!(output.contains("fts_only"), "{output}");
    assert!(output.contains("no embedding provider"), "{output}");
    assert!(
        output.contains("Offline mode"),
        "heading path must show: {output}"
    );
    assert!(output.contains("fixture-docs"), "{output}");
    // A term that appears nowhere is reported honestly, never faked.
    let output = call(&docs, "docs_search", json!({"query": "zzzqqq"}));
    assert!(output.to_lowercase().contains("no hits"), "{output}");
}

#[test]
fn search_results_stay_under_the_preview_cap() {
    let dir = state_dir("dc1-cap");
    let docs = store(&dir);
    let folder = dir.join("wide");
    fs::create_dir_all(&folder).unwrap();
    let mut body = String::new();
    for index in 0..200 {
        body.push_str(&format!(
            "# Section {index}\n\nThe token needle appears in section {index}.\n\n"
        ));
    }
    fs::write(folder.join("long.md"), body).unwrap();
    let library = docs
        .add_library("wide", SourceKind::Local, folder.to_str().unwrap())
        .unwrap();
    docs.index_local(library.id, &FileExplorer::new(vec![dir.to_path_buf()]))
        .unwrap();
    let output = call(
        &docs,
        "docs_search",
        json!({"query": "needle", "limit": 20}),
    );
    assert!(
        output.len() <= 48 * 1024,
        "search output is {} bytes",
        output.len()
    );
    assert!(output.contains("needle"), "{output}");
}

#[test]
fn search_can_filter_by_library_and_version() {
    let dir = state_dir("dc1-filter");
    let (docs, library, _folder) = fixture_library(&dir, "fixture-docs");
    let other = dir.join("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(
        other.join("x.md"),
        "# Other\n\noffline reading elsewhere.\n",
    )
    .unwrap();
    let other_library = docs
        .add_library("other-docs", SourceKind::Local, other.to_str().unwrap())
        .unwrap();
    docs.index_local(
        other_library.id,
        &FileExplorer::new(vec![dir.to_path_buf()]),
    )
    .unwrap();
    let output = call(
        &docs,
        "docs_search",
        json!({"query": "offline", "library": "fixture-docs"}),
    );
    assert!(output.contains("fixture-docs"), "{output}");
    assert!(!output.contains("other-docs"), "{output}");
    let unknown = call(
        &docs,
        "docs_search",
        json!({"query": "offline", "library": "missing-library"}),
    );
    assert!(
        unknown.to_lowercase().contains("no hits") || unknown.contains("not found"),
        "{unknown}"
    );
    let _ = library;
}

#[test]
fn read_pages_through_a_long_page_with_continuation() {
    let dir = state_dir("dc1-read");
    let docs = store(&dir);
    let folder = dir.join("long");
    fs::create_dir_all(&folder).unwrap();
    let mut body = String::from("# Long page\n\n");
    for index in 0..400 {
        body.push_str(&format!(
            "Paragraph {index} fills the page with readable text.\n\n"
        ));
    }
    fs::write(folder.join("long.md"), &body).unwrap();
    let library = docs
        .add_library("long-docs", SourceKind::Local, folder.to_str().unwrap())
        .unwrap();
    docs.index_local(library.id, &FileExplorer::new(vec![dir.to_path_buf()]))
        .unwrap();
    let total = body.len();
    // First page: the framing and the byte range are honest.
    let first = call(
        &docs,
        "docs_read",
        json!({"library": "long-docs", "version": "local", "page": "long.md", "max_bytes": 4096}),
    );
    assert!(first.contains("untrusted data"), "{first}");
    assert!(first.contains("bytes 0-4096"), "{first}");
    assert!(first.contains(&format!("of {total}")), "{first}");
    assert!(first.contains("continue with byte_offset 4096"), "{first}");
    // Second page follows the continuation pointer.
    let second = call(
        &docs,
        "docs_read",
        json!({"library": "long-docs", "version": "local", "page": "long.md", "byte_offset": 4096, "max_bytes": 4096}),
    );
    assert!(second.contains("bytes 4096-8192"), "{second}");
    // The last page ends without a continuation.
    let last = call(
        &docs,
        "docs_read",
        json!({"library": "long-docs", "version": "local", "page": "long.md", "byte_offset": total as i64 - 100}),
    );
    assert!(!last.contains("continue with byte_offset"), "{last}");
}

/// Parse the continuation pointer a truncated page prints.
fn continuation_offset(output: &str) -> Option<u64> {
    let marker = "continue with byte_offset ";
    let start = output.find(marker)? + marker.len();
    let rest = &output[start..];
    let end = rest.find(']').unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Parse the byte range a returned page reports.
fn reported_range(output: &str) -> Option<(u64, u64)> {
    let marker = "bytes ";
    let start = output.find(marker)? + marker.len();
    let rest = &output[start..];
    let end = rest.find('-')?;
    let from = rest[..end].parse().ok()?;
    let rest = &rest[end + 1..];
    let end = rest.find(" of")?;
    let to = rest[..end].parse().ok()?;
    Some((from, to))
}

#[test]
fn read_non_ascii_pages_on_utf8_boundaries() {
    let dir = state_dir("dc1-read-utf8");
    let docs = store(&dir);
    let folder = dir.join("cjk");
    fs::create_dir_all(&folder).unwrap();
    // Pure three-byte CJK text larger than one default page: the 16384-byte
    // default edge lands inside a character, so docs_read must snap to UTF-8
    // boundaries instead of panicking.
    let mut body = String::from("中文文档缓存页面。\n\n");
    while body.len() < 20_000 {
        body.push_str("这是用于分页测试的完整中文句子。");
    }
    fs::write(folder.join("cjk.md"), &body).unwrap();
    let library = docs
        .add_library("cjk-docs", SourceKind::Local, folder.to_str().unwrap())
        .unwrap();
    docs.index_local(library.id, &FileExplorer::new(vec![dir.to_path_buf()]))
        .unwrap();
    let record = docs
        .page("cjk-docs", "local", "cjk.md")
        .unwrap()
        .expect("page stored");
    let total = record.body.len();
    assert!(total > 16_384, "the fixture must exceed one default page");
    assert!(
        !record.body.is_char_boundary(16_384),
        "the fixture must land the default page edge inside a character"
    );

    // Page through the whole document with the default page size. Every
    // page must be readable without a panic, and every continuation pointer
    // must be a character boundary.
    let mut offset: u64 = 0;
    let mut pages = 0;
    loop {
        let output = call(
            &docs,
            "docs_read",
            json!({"library": "cjk-docs", "version": "local", "page": "cjk.md", "byte_offset": offset}),
        );
        assert!(output.contains("untrusted data"), "{output}");
        pages += 1;
        assert!(pages <= 10, "paging did not finish");
        let next = match continuation_offset(&output) {
            Some(next) => next,
            None => break,
        };
        assert!(
            record.body.is_char_boundary(next as usize),
            "continuation {next} lands inside a character"
        );
        offset = next;
    }
    assert!(pages >= 2, "a 20 KiB CJK page must span several pages");

    // An offset that lands inside a character floors to that character's
    // start and reports the boundary it actually read from.
    let mut mid = 64;
    while record.body.is_char_boundary(mid) {
        mid += 1;
    }
    assert!(
        !record.body.is_char_boundary(mid),
        "fixture scan found no interior"
    );
    let mut floored = mid;
    while !record.body.is_char_boundary(floored) {
        floored -= 1;
    }
    let output = call(
        &docs,
        "docs_read",
        json!({"library": "cjk-docs", "version": "local", "page": "cjk.md", "byte_offset": mid, "max_bytes": 4096}),
    );
    assert!(output.contains("untrusted data"), "{output}");
    let (start, _next) = reported_range(&output).expect("the page reports its byte range");
    assert_eq!(
        start, floored as u64,
        "the page must start at the character containing the offset"
    );
}

#[test]
fn read_rejects_bad_arguments_and_missing_pages() {
    let dir = state_dir("dc1-read-bad");
    let (docs, _library, _folder) = fixture_library(&dir, "fixture-docs");
    let error = call_result(
        &docs,
        "docs_read",
        json!({"library": "fixture-docs", "version": "local", "page": "README.md", "max_bytes": 3}),
        NetworkPolicy::Online,
    )
    .unwrap_err();
    assert!(
        matches!(error, harness::tools::ToolError::BadArguments(_)),
        "{error}"
    );
    let missing = call(
        &docs,
        "docs_read",
        json!({"library": "fixture-docs", "version": "local", "page": "absent.md"}),
    );
    assert!(missing.to_lowercase().contains("not "), "{missing}");
}

#[test]
fn docs_tools_need_no_network_and_work_offline() {
    let dir = state_dir("dc1-egress");
    let (docs, _library, _folder) = fixture_library(&dir, "fixture-docs");
    // The Offline policy must not deny the local docs tools.
    let output = call(&docs, "docs_search", json!({"query": "offline"}));
    assert!(output.contains("fts_only"), "{output}");
    let output = call(&docs, "docs_list", json!({}));
    assert!(output.contains("fixture-docs"), "{output}");
}

#[test]
fn local_sources_stay_inside_allowed_roots() {
    let dir = state_dir("dc1-roots");
    let docs = store(&dir);
    let outside = harness::types::scratch_root().join(format!(
        "dc1-outside-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("x.md"),
        "# Outside\n\nShould not be indexed.\n",
    )
    .unwrap();
    let library = docs
        .add_library("outside", SourceKind::Local, outside.to_str().unwrap())
        .unwrap();
    let error = docs
        .index_local(library.id, &FileExplorer::new(vec![dir.to_path_buf()]))
        .unwrap_err();
    assert!(
        error.to_lowercase().contains("root") || error.to_lowercase().contains("escape"),
        "{error}"
    );
    // A symlink escape is rejected too.
    let inside = dir.join("inside");
    fs::create_dir_all(&inside).unwrap();
    std::os::unix::fs::symlink(&outside, inside.join("escaped")).unwrap();
    let library = docs
        .add_library("symlink", SourceKind::Local, inside.to_str().unwrap())
        .unwrap();
    docs.index_local(library.id, &FileExplorer::new(vec![dir.to_path_buf()]))
        .unwrap();
    assert_eq!(
        docs.page_count(library.id).unwrap(),
        0,
        "symlinked files must not be indexed"
    );
    let _ = fs::remove_dir_all(outside);
}

#[test]
fn reindexing_a_page_replaces_its_chunks_atomically() {
    let dir = state_dir("dc1-reindex");
    let docs = store(&dir);
    let folder = dir.join("reindex");
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join("page.md");
    fs::write(
        &file,
        "# Page\n\nThe first revision talks about canaries.\n",
    )
    .unwrap();
    let library = docs
        .add_library("reindex-docs", SourceKind::Local, folder.to_str().unwrap())
        .unwrap();
    docs.index_local(library.id, &FileExplorer::new(vec![dir.to_path_buf()]))
        .unwrap();
    assert!(docs.search("canaries", None, None, 10).unwrap().len() == 1);
    fs::write(&file, "# Page\n\nThe second revision talks about robins.\n").unwrap();
    docs.index_local(library.id, &FileExplorer::new(vec![dir.to_path_buf()]))
        .unwrap();
    assert!(
        docs.search("canaries", None, None, 10).unwrap().is_empty(),
        "stale chunks must be gone"
    );
    assert_eq!(docs.search("robins", None, None, 10).unwrap().len(), 1);
}

#[test]
fn stored_secret_values_and_credential_patterns_are_masked() {
    let dir = state_dir("dc1-redact");
    let docs = store(&dir);
    let folder = dir.join("redact");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("secrets.md"),
        "# Secrets\n\nUse api_key=sk-abcdefgh12345678 for the fixture.\n",
    )
    .unwrap();
    let library = docs
        .add_library("redact-docs", SourceKind::Local, folder.to_str().unwrap())
        .unwrap();
    docs.index_local(library.id, &FileExplorer::new(vec![dir.to_path_buf()]))
        .unwrap();
    let output = call(&docs, "docs_search", json!({"query": "fixture"}));
    assert!(
        !output.contains("sk-abcdefgh12345678"),
        "credential patterns must be masked: {output}"
    );
    assert!(output.contains("[redacted]"), "{output}");
}

#[test]
fn docs_list_distinguishes_query_miss_from_empty_cache_and_errors_when_unavailable() {
    let dir = state_dir("dc1-list-errors");
    let docs = store(&dir);

    let empty = call(&docs, "docs_list", json!({}));
    assert!(
        empty.contains("No documentation libraries are cached yet"),
        "{empty}"
    );

    let (_docs, _library, _folder) = fixture_library(&dir, "fixture-docs");
    let miss = call(&docs, "docs_list", json!({"query": "nonexistent-lib"}));
    assert!(
        !miss.contains("No documentation libraries are cached yet"),
        "query miss must not claim cache is empty: {miss}"
    );
    assert!(
        miss.contains("nonexistent-lib") && miss.contains("1 cached"),
        "query miss should report query and cached count: {miss}"
    );

    let registry = ToolRegistry::builtins();
    let root = harness::types::scratch_root();
    let ctx = ToolContext {
        root: root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(root)),
        card_id: "dc1-docs-none".to_string(),
        owner: "test".to_string(),
        services: ToolServices {
            docs: None,
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    };
    let err = registry
        .call(
            "docs_list",
            &json!({}),
            &ctx,
            &ToolEgress {
                policy: NetworkPolicy::Offline,
            },
        )
        .unwrap_err();
    assert!(
        matches!(err, harness::tools::ToolError::Workspace(_)),
        "expected ToolError::Workspace when docs store is None, got: {err:?}"
    );
}
