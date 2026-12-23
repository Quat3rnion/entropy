use super::*;

impl Api {
    pub(super) fn handle_memory(
        &self,
        operation: crate::server::routes::Memory,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Memory::*;
        let routes::Call {
            parts, path, body, ..
        } = *call;
        match operation {
            GetMemoryGraph => {
                let filter = crate::memory_graph::MemoryFilter {
                    scope: parse_memory_scope(query_param(path, "scope").as_deref()),
                    kind: parse_memory_kind(query_param(path, "kind").as_deref()),
                    tag: query_param(path, "tag"),
                    include_inactive: query_param(path, "inactive").as_deref() == Some("1"),
                    limit: query_param(path, "limit")
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(0),
                };
                match self.controller.memory.graph(&filter) {
                    Ok(graph) => ok(json!(graph)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetMemoryDreams => {
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(20);
                match self.controller.memory.dreams(limit) {
                    Ok(runs) => ok(json!(runs)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostMemoryDreamsIdRestore => {
                let id = &parts[3];
                let runs = match self.controller.memory.dreams(0) {
                    Ok(runs) => runs,
                    Err(err) => return bad(&err.to_string()),
                };
                let Some(run) = runs.into_iter().find(|run| run.id == *id) else {
                    return not_found(id);
                };
                if !run.applied {
                    return bad("dream run was only a preview");
                }
                // Report what actually happened: count real successes and keep
                // every failure visible instead of echoing the requested counts.
                let mut restored = 0usize;
                let mut failed: Vec<Value> = Vec::new();
                for entry in &run.preimages {
                    match self.controller.memory.upsert(entry) {
                        Ok(_) => restored += 1,
                        Err(err) => failed.push(json!({
                            "phase": "restore",
                            "id": entry.id,
                            "error": err.to_string(),
                        })),
                    }
                }
                let mut retracted = 0usize;
                for created in &run.created {
                    match self.controller.memory.retract(created) {
                        Ok(_) => retracted += 1,
                        Err(err) => failed.push(json!({
                            "phase": "retract",
                            "id": created,
                            "error": err.to_string(),
                        })),
                    }
                }
                ok(json!({
                    "id": id,
                    "restored": restored,
                    "retracted": retracted,
                    "failed": failed,
                }))
            }
            GetMemoryStats => match self.controller.memory.stats() {
                Ok(stats) => ok(json!(stats)),
                Err(err) => bad(&err.to_string()),
            },
            GetMemoryRecall => {
                let filter = crate::memory_graph::MemoryFilter {
                    scope: parse_memory_scope(query_param(path, "scope").as_deref()),
                    limit: query_param(path, "limit")
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(8),
                    ..crate::memory_graph::MemoryFilter::default()
                };
                match self
                    .controller
                    .memory
                    .recall(query_param(path, "q").as_deref().unwrap_or(""), &filter)
                {
                    Ok(hits) => ok(json!(hits)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetMemoryExplainId => {
                let id = &parts[3];
                match self.controller.memory.explain(id) {
                    Ok(explanation) => ok(json!(explanation)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetMemoryChainId => {
                let id = &parts[3];
                let to = query_param(path, "to");
                let depth = query_param(path, "depth")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(4);
                let nodes = query_param(path, "nodes")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(16);
                match self
                    .controller
                    .memory
                    .chain(id, to.as_deref(), depth, nodes)
                {
                    Ok(chain) => ok(json!(chain)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetMemoryLinks => {
                let direction = query_param(path, "direction").unwrap_or_else(|| "both".into());
                let parsed = match direction.as_str() {
                    "incoming" => crate::memory_graph::LinkDirection::Incoming,
                    "outgoing" => crate::memory_graph::LinkDirection::Outgoing,
                    _ => crate::memory_graph::LinkDirection::Both,
                };
                match self
                    .controller
                    .memory
                    .links(query_param(path, "from").as_deref().unwrap_or(""), parsed)
                {
                    Ok(links) => ok(json!(links)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostMemoryLinksRemove => {
                #[derive(serde::Deserialize)]
                struct Unlink {
                    from: String,
                    to: String,
                    #[serde(default = "default_kind")]
                    kind: crate::memory_graph::LinkKind,
                }
                fn default_kind() -> crate::memory_graph::LinkKind {
                    crate::memory_graph::LinkKind::RelatesTo
                }
                let link: Unlink = match serde_json::from_str(body) {
                    Ok(link) => link,
                    Err(err) => return bad(&err.to_string()),
                };
                match self
                    .controller
                    .memory
                    .unlink(&link.from, &link.to, link.kind)
                {
                    Ok(()) => ok(json!({"removed": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostMemoryLinks => {
                let link: crate::memory_graph::MemoryLink = match serde_json::from_str(body) {
                    Ok(link) => link,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.memory.link(&link) {
                    Ok(saved) => (201, serde_json::to_string(&saved).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostMemoryEntriesIdRetract => {
                let id = &parts[3];
                match self.controller.memory.retract(id) {
                    Ok(()) => ok(json!({"id": id, "retracted": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PutMemoryEntriesId => {
                let id = &parts[3];
                // The entry ignores unknown fields, so read the precondition
                // from the raw body.
                let mut payload: Value = match serde_json::from_str(body) {
                    Ok(payload) => payload,
                    Err(err) => return bad(&err.to_string()),
                };
                let expected = match payload
                    .as_object_mut()
                    .and_then(|fields| fields.remove("expected_updated_at"))
                {
                    None | Some(Value::Null) => None,
                    Some(value) => {
                        match serde_json::from_value::<chrono::DateTime<chrono::Utc>>(value) {
                            Ok(at) => Some(at),
                            Err(_) => return bad("expected_updated_at must be an RFC 3339 time"),
                        }
                    }
                };
                let mut entry: crate::memory_graph::MemoryEntry =
                    match serde_json::from_value(payload) {
                        Ok(entry) => entry,
                        Err(err) => return bad(&err.to_string()),
                    };
                entry.id = id.to_string();
                let saved = match expected {
                    Some(at) => self.controller.memory.replace(&entry, at),
                    None => self.controller.memory.upsert(&entry),
                };
                use crate::memory_graph::MemoryError;
                match saved {
                    Ok(saved) => ok(json!(saved)),
                    Err(err @ MemoryError::Changed(_)) => conflict(&err.to_string()),
                    Err(err @ MemoryError::NotFound(_)) => not_found(&err.to_string()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostMemoryEntries => {
                let mut entry: crate::memory_graph::MemoryEntry = match serde_json::from_str(body) {
                    Ok(entry) => entry,
                    Err(err) => return bad(&err.to_string()),
                };
                entry.id.clear();
                match self.controller.memory.upsert(&entry) {
                    Ok(saved) => (201, serde_json::to_string(&saved).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            DeleteMemoryEntriesId => {
                let id = &parts[3];
                match self.controller.memory.delete(id) {
                    Ok(()) => ok(json!({"id": id, "deleted": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetMemoryEntriesId => {
                let id = &parts[3];
                match self.controller.memory.get(id) {
                    Ok(Some(entry)) => ok(json!(entry)),
                    Ok(None) => not_found(id),
                    Err(err) => bad(&err.to_string()),
                }
            }
        }
    }
}
