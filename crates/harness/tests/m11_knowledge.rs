use chrono::Utc;
use harness::knowledge::{
    Artifact, ArtifactKind, KnowledgeSource, KnowledgeStore, Note, PlanStatus, Todo,
};
use serde_json::json;
use uuid::Uuid;

fn note(project: &str, title: &str, body: &str) -> Note {
    let now = Utc::now();
    Note {
        id: String::new(),
        project_id: project.into(),
        title: title.into(),
        body: body.into(),
        source: KnowledgeSource::Chat,
        chat_ref: Some("session/message".into()),
        revision: String::new(),
        created_at: now,
        updated_at: now,
    }
}

#[test]
fn note_updates_require_current_revision_and_survive_reopen() {
    let path =
        std::path::Path::new("/arboretum").join(format!("m11-knowledge-{}.sqlite", Uuid::new_v4()));
    let store = KnowledgeStore::open(&path).unwrap();
    let original = store
        .upsert_note(&note("alpha", "Summary", "**First draft**"), None)
        .unwrap();
    Uuid::parse_str(&original.id).unwrap();
    assert_eq!(original.revision.len(), 64);
    let other = KnowledgeStore::open(&path).unwrap();
    let mut edit = other.notes("alpha").unwrap().pop().unwrap();
    assert_eq!(edit, original);
    edit.body = "Second draft".into();
    edit.source = KnowledgeSource::Human;
    assert!(other.upsert_note(&edit, None).is_err());
    let saved = other.upsert_note(&edit, Some(&original.revision)).unwrap();
    assert_ne!(saved.revision, original.revision);
    assert_eq!(saved.id, original.id);
    assert_eq!(saved.created_at, original.created_at);
    assert!(store
        .upsert_note(&original, Some(&original.revision))
        .is_err());
    edit.project_id = "beta".into();
    assert!(store.upsert_note(&edit, Some(&saved.revision)).is_err());
    drop(other);
    drop(store);

    let reopened = KnowledgeStore::open(&path).unwrap();
    assert_eq!(reopened.notes("alpha").unwrap(), vec![saved]);
    assert!(reopened.notes("beta").unwrap().is_empty());
    drop(reopened);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn only_one_writer_can_replace_a_note_at_the_same_revision() {
    let path =
        std::path::Path::new("/arboretum").join(format!("m11-knowledge-{}.sqlite", Uuid::new_v4()));
    let store = KnowledgeStore::open(&path).unwrap();
    let initial = store
        .upsert_note(&note("alpha", "Summary", "Initial"), None)
        .unwrap();
    let agent_store = KnowledgeStore::open(&path).unwrap();
    let human_store = KnowledgeStore::open(&path).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let writer = |store: &KnowledgeStore, body: &str| {
        let mut edit = initial.clone();
        edit.body = body.into();
        barrier.wait();
        store.upsert_note(&edit, Some(&initial.revision))
    };
    let results = std::thread::scope(|scope| {
        let agent = scope.spawn(|| writer(&agent_store, "Agent edit"));
        let human = scope.spawn(|| writer(&human_store, "Human edit"));
        [agent.join().unwrap(), human.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter_map(|result| result.as_ref().err())
            .next()
            .unwrap(),
        "note revision conflict"
    );
    let winner = results.into_iter().find_map(Result::ok).unwrap();
    assert_eq!(store.notes("alpha").unwrap(), vec![winner]);
    drop(agent_store);
    drop(human_store);
    drop(store);
    std::fs::remove_file(path).unwrap();
}

fn todo(project: &str, text: &str, plan_id: Option<&str>, dependencies: &[&str]) -> Todo {
    let now = Utc::now();
    Todo {
        id: String::new(),
        project_id: project.into(),
        text: text.into(),
        done: false,
        plan_id: plan_id.map(str::to_owned),
        dependencies: dependencies.iter().map(|id| (*id).into()).collect(),
        created_at: now,
        updated_at: now,
    }
}

#[test]
fn ready_todos_require_completed_dependencies_in_the_same_plan() {
    let store = KnowledgeStore::open_in_memory().unwrap();
    let plan = store.create_plan("alpha", "Build", "").unwrap();
    let other = store.create_plan("alpha", "Other", "").unwrap();
    let plan_id = Some(plan.id.as_str());
    let mut first = store
        .upsert_todo(&todo("alpha", "Build", plan_id, &[]))
        .unwrap();
    let second = store
        .upsert_todo(&todo("alpha", "Verify", plan_id, &[&first.id]))
        .unwrap();
    let third = store
        .upsert_todo(&todo("alpha", "Report", plan_id, &[&first.id, &second.id]))
        .unwrap();
    store
        .upsert_todo(&todo("alpha", "Unlinked", None, &[]))
        .unwrap();
    assert!(store
        .upsert_todo(&todo("alpha", "Unlinked", None, &[&first.id]))
        .is_err());
    assert!(store
        .upsert_todo(&todo("alpha", "Wrong plan", Some(&other.id), &[&first.id]))
        .is_err());
    assert!(store
        .upsert_todo(&todo("beta", "Wrong project", plan_id, &[]))
        .is_err());
    assert_eq!(store.todos("alpha", None).unwrap().len(), 4);
    assert_eq!(store.todos("alpha", plan_id).unwrap().len(), 3);
    assert_eq!(
        store.ready_todos("alpha", &plan.id).unwrap(),
        vec![first.clone()]
    );
    assert!(store.ready_todos("beta", &plan.id).unwrap().is_empty());

    let mut cyclic = first.clone();
    cyclic.dependencies.push(third.id.clone());
    assert!(store.upsert_todo(&cyclic).is_err());
    let mut moved = first.clone();
    moved.plan_id = Some(other.id);
    assert!(store.upsert_todo(&moved).is_err());

    first.done = true;
    store.upsert_todo(&first).unwrap();
    assert_eq!(
        store.ready_todos("alpha", &plan.id).unwrap(),
        vec![second.clone()]
    );
    let mut second = second;
    second.done = true;
    store.upsert_todo(&second).unwrap();
    assert_eq!(store.ready_todos("alpha", &plan.id).unwrap(), vec![third]);
}

#[test]
fn plan_review_binds_approval_and_execution_to_the_current_revision() {
    use PlanStatus::*;

    let store = KnowledgeStore::open_in_memory().unwrap();
    let draft = store.create_plan("alpha", "Build", "Old steps").unwrap();
    assert_eq!(draft.status, Draft);
    let id = draft.id.as_str();
    let advance = |status| store.set_plan_status(id, status, None, None, None);
    let review = |status, revision, rationale| {
        store.set_plan_status(id, status, Some("human"), Some(revision), rationale)
    };
    assert!(advance(InProgress).is_err());
    assert!(review(Approved, &draft.revision, Some("Skip proposal")).is_err());
    assert_eq!(advance(Proposed).unwrap().status, Proposed);
    assert_eq!(advance(Proposed).unwrap().status, Proposed);
    assert!(review(Approved, "stale", Some("Outdated")).is_err());
    assert!(review(Approved, &draft.revision, Some(" ")).is_err());
    assert!(store
        .set_plan_status(
            id,
            Approved,
            None,
            Some(&draft.revision),
            Some("Missing reviewer")
        )
        .is_err());

    let requested = review(ChangesRequested, &draft.revision, Some("Add a check")).unwrap();
    assert_eq!(requested.reviewed_revision, Some(draft.revision.clone()));
    assert_eq!(requested.reviewer.as_deref(), Some("human"));
    assert_eq!(requested.rationale.as_deref(), Some("Add a check"));
    assert!(advance(InProgress).is_err());
    assert!(review(Approved, &draft.revision, Some("No new proposal")).is_err());

    let edited = store
        .set_plan_markdown(id, "New steps", &draft.revision)
        .unwrap();
    assert_ne!(edited.revision, draft.revision);
    assert_eq!(edited.status, Draft);
    assert_eq!(edited.reviewed_revision, None);
    assert!(store
        .set_plan_markdown(id, "Stale steps", &draft.revision)
        .is_err());
    advance(Proposed).unwrap();
    assert!(review(Approved, &draft.revision, Some("Outdated")).is_err());
    let approved = review(Approved, &edited.revision, Some("Checks added")).unwrap();
    assert_eq!(approved.status, Approved);
    assert_eq!(
        review(Approved, &edited.revision, Some("Checks added")).unwrap(),
        approved
    );
    assert!(review(Approved, &edited.revision, Some("Different decision")).is_err());
    assert!(advance(Verified).is_err());
    assert!(store
        .set_plan_markdown(id, "Unreviewed steps", &edited.revision)
        .is_err());
    assert!(store
        .set_plan_status(id, InProgress, None, Some("stale"), None)
        .is_err());
    advance(InProgress).unwrap();
    let verified = advance(Verified).unwrap();
    assert_eq!(verified.status, Verified);
    assert_eq!(verified.revision, approved.revision);
    assert_eq!(verified.reviewed_revision, Some(edited.revision));
    assert_eq!(verified.reviewer.as_deref(), Some("human"));
    assert_eq!(verified.rationale.as_deref(), Some("Checks added"));
    assert_eq!(store.plan(id).unwrap(), Some(verified));
    assert!(advance(Draft).is_err());

    let artifacts = store.artifacts("alpha", "plan", id).unwrap();
    assert_eq!(artifacts.len(), 6);
    assert!(artifacts.iter().all(|artifact| {
        artifact.kind == ArtifactKind::PlanReview
            && artifact.revision.as_deref() == Some(artifact.reference.as_str())
    }));
    assert!(artifacts.iter().any(|artifact| {
        artifact.reference == draft.revision
            && artifact.summary.contains("changes_requested")
            && artifact.summary.contains("Add a check")
    }));
    assert!(artifacts.iter().any(|artifact| {
        artifact.reference == approved.revision
            && artifact.summary.contains("approved")
            && artifact.summary.contains("human")
            && artifact.summary.contains("Checks added")
    }));
}

#[test]
fn artifacts_are_immutable_and_listed_by_project_and_owner() {
    let store = KnowledgeStore::open_in_memory().unwrap();
    let artifact = Artifact {
        id: "evidence".into(),
        project_id: "alpha".into(),
        owner_kind: "todo".into(),
        owner_id: "step".into(),
        kind: ArtifactKind::CommandOutput,
        reference: "docs/evidence/check.txt".into(),
        summary: "Checks passed".into(),
        revision: Some("checked-revision".into()),
        created_at: Utc::now(),
    };
    assert_eq!(store.upsert_artifact(&artifact).unwrap(), artifact);
    assert_eq!(store.upsert_artifact(&artifact).unwrap(), artifact);
    let mut conflicting = artifact.clone();
    conflicting.kind = ArtifactKind::Log;
    assert!(store.upsert_artifact(&conflicting).is_err());
    let mut conflicting = artifact.clone();
    conflicting.project_id = "beta".into();
    assert!(store.upsert_artifact(&conflicting).is_err());
    assert_eq!(
        store.artifacts("alpha", "todo", "step").unwrap(),
        vec![artifact]
    );
    assert!(store.artifacts("alpha", "plan", "step").unwrap().is_empty());
    assert!(store
        .artifacts("alpha", "todo", "other")
        .unwrap()
        .is_empty());
    assert!(store.artifacts("beta", "todo", "step").unwrap().is_empty());
}

#[test]
fn pins_are_idempotent_and_session_scoped() {
    let store = KnowledgeStore::open_in_memory().unwrap();
    let note = store
        .upsert_note(&note("alpha", "Context", ""), None)
        .unwrap();
    let plan = store.create_plan("alpha", "Build", "").unwrap();
    store.pin("session-1", "note", &note.id).unwrap();
    store.pin("session-1", "note", &note.id).unwrap();
    store.pin("session-2", "plan", &plan.id).unwrap();
    assert_eq!(
        store.pinned("session-1").unwrap(),
        vec![("note".into(), note.id)]
    );
    assert_eq!(
        store.pinned("session-2").unwrap(),
        vec![("plan".into(), plan.id)]
    );
    assert!(store.pinned("session-3").unwrap().is_empty());
}

#[test]
fn search_matches_across_sections_in_one_project() {
    let store = KnowledgeStore::open_in_memory().unwrap();
    let hit_note = store
        .upsert_note(&note("alpha", "Guide", "Check the cache"), None)
        .unwrap();
    let hit_todo = store
        .upsert_todo(&todo("alpha", "Clear Cache", None, &[]))
        .unwrap();
    let hit_plan = store
        .create_plan("alpha", "Build", "# CACHE fixture")
        .unwrap();
    store
        .upsert_note(&note("alpha", "Unrelated", "No match"), None)
        .unwrap();
    store
        .upsert_note(&note("beta", "Cache", "Other project"), None)
        .unwrap();
    store
        .upsert_todo(&todo("beta", "Cache", None, &[]))
        .unwrap();
    store.create_plan("beta", "Cache", "").unwrap();
    assert_eq!(
        store.search("alpha", "cache").unwrap(),
        json!({
            "notes": [hit_note], "todos": [hit_todo], "plans": [hit_plan]
        })
    );
    assert_eq!(
        store.search("alpha", "%").unwrap(),
        json!({
            "notes": [], "todos": [], "plans": []
        })
    );
}
