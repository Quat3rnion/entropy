//! Some providers send every optional field of a tool. An empty optional ID or
//! filter means that the field is absent. So does a paging field that holds its
//! neutral value. A required field stays as sent, so the tool refuses it.
//!
//! The lists are explicit. A field is not listed when its absence does more
//! than the empty value does, or when the empty value is content.

use serde_json::{Map, Value};
use std::borrow::Cow;

/// Optional IDs, filters and names per tool: `""` or `null` means absent.
fn optional(tool: &str) -> &'static [&'static str] {
    match tool {
        "board_create_card" | "delegate" => &["parent_id"],
        // An empty title is never valid, so it cannot change a card.
        "board_update_card" => &["title"],
        "board_inspect" => &["card_id", "status"],
        "docs_list" => &["query"],
        "docs_search" => &["library", "version"],
        "plugin_settings" => &["plugin_id"],
        "permissions_show" => &["agent"],
        "handbook_search" => &["snapshot"],
        "schedule" => &["id"],
        "ast" => &["lang"],
        "memory_search" | "agent_show" | "skill_view" => &["scope"],
        "card_transcript_read" => &["session_id"],
        "managed_shell" | "terminal" => &["terminal"],
        "diagnostics" => &["path", "text", "command"],
        "tests" => &["command"],
        "grep" => &["glob", "mode"],
        "web_search" => &["freshness", "depth"],
        "secret_request" => &["save_as", "placeholder"],
        "provider_web_search" | "provider_image_generate" | "provider_image_edit" => {
            &["provider_id"]
        }
        "notify" => &["level", "body"],
        "mcp" => &["server", "scope", "tool"],
        "runbook" => &["host_id", "recipe", "card_id"],
        "browser" => &["url", "selector"],
        _ => &[],
    }
}

/// Paging and limit fields whose value 0 means "use the default".
fn zero_is_default(tool: &str) -> &'static [&'static str] {
    match tool {
        "read" => &["limit", "max_bytes"],
        "docs_read" => &["max_bytes"],
        "docs_search"
        | "board_inspect"
        | "memory_search"
        | "card_transcript_read"
        | "event_memory_search"
        | "event_memory_read" => &["limit"],
        "browser" | "editor_read" => &["limit"],
        "grep" => &["head_limit"],
        "web_fetch" => &["max_chars"],
        "web_search" => &["count"],
        "repo_map" => &["budget"],
        "managed_shell" => &["timeout"],
        "forge_wait" => &["timeout_minutes"],
        _ => &[],
    }
}

pub(crate) fn normalize<'a>(tool: &str, args: &'a Value) -> Cow<'a, Value> {
    let Some(object) = args.as_object() else {
        return Cow::Borrowed(args);
    };
    let mut out = object.clone();
    coerce_schema_scalars(tool, &mut out);
    for key in optional(tool) {
        if out
            .get(*key)
            .is_some_and(|value| value.is_null() || value.as_str() == Some(""))
        {
            out.remove(*key);
        }
    }
    if tool == "ast" && out.get("action").and_then(Value::as_str) == Some("search") {
        for key in ["glob", "rewrite"] {
            if out
                .get(key)
                .is_some_and(|value| value.is_null() || value.as_str() == Some(""))
            {
                out.remove(key);
            }
        }
    }
    for key in zero_is_default(tool) {
        if out
            .get(*key)
            .is_some_and(|value| value.is_null() || value.as_u64() == Some(0))
        {
            out.remove(*key);
        }
    }
    if tool == "read" {
        one_paging_family(&mut out);
    }
    if out == *object {
        Cow::Borrowed(args)
    } else {
        Cow::Owned(Value::Object(out))
    }
}

fn tool_schema(tool: &str) -> Option<Value> {
    if let Some(schema) = crate::tools::schema(tool) {
        return Some(schema);
    }
    if crate::agent_change_tool::is_tool(tool) {
        return Some(crate::agent_change_tool::schema(tool));
    }
    if crate::extension_change_tool::is_tool(tool) {
        return Some(crate::extension_change_tool::schema(tool));
    }
    None
}

/// Local models frequently serialize integer, number, or boolean tool
/// arguments as JSON strings (e.g. `"offset": "200"`, `"replace_all": "true"`).
/// Coerce those strictly according to the tool's declared JSON Schema (including
/// nested objects, arrays, and union object branches) so tools never silently
/// fall back to defaults like `offset = 0`.
fn coerce_schema_scalars(tool: &str, args: &mut Map<String, Value>) {
    let Some(schema) = tool_schema(tool) else {
        return;
    };
    coerce_object(&schema["input_schema"], args);
}

fn branch_matches_discriminator(branch: &Value, map: &Map<String, Value>) -> bool {
    let Some(props) = branch.get("properties").and_then(Value::as_object) else {
        return true;
    };
    for (key, prop) in props {
        let Some(values) = prop.get("enum").and_then(Value::as_array) else {
            continue;
        };
        if values.len() == 1 {
            if let (Some(expected), Some(actual)) =
                (values[0].as_str(), map.get(key).and_then(Value::as_str))
            {
                if actual != expected {
                    return false;
                }
            }
        }
    }
    true
}

fn coerce_object(schema: &Value, map: &mut Map<String, Value>) {
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (key, value) in map.iter_mut() {
            if let Some(prop_schema) = properties.get(key) {
                coerce_value(prop_schema, value);
            }
        }
    }
    for combiner in ["oneOf", "anyOf"] {
        if let Some(branches) = schema.get(combiner).and_then(Value::as_array) {
            for branch in branches {
                if branch_matches_discriminator(branch, map) {
                    coerce_object(branch, map);
                }
            }
        }
    }
}

fn coerce_value(schema: &Value, value: &mut Value) {
    match value {
        Value::String(raw) => {
            let Some(prop_type) = schema.get("type").and_then(Value::as_str) else {
                return;
            };
            let trimmed = raw.trim();
            match prop_type {
                "integer" => {
                    if let Ok(n) = trimmed.parse::<i64>() {
                        *value = Value::Number(n.into());
                    } else if let Ok(n) = trimmed.parse::<u64>() {
                        *value = Value::Number(n.into());
                    }
                }
                "number" => {
                    if let Ok(n) = trimmed.parse::<f64>() {
                        if let Some(num) = serde_json::Number::from_f64(n) {
                            *value = Value::Number(num);
                        }
                    }
                }
                "boolean" => {
                    if trimmed.eq_ignore_ascii_case("true") {
                        *value = Value::Bool(true);
                    } else if trimmed.eq_ignore_ascii_case("false") {
                        *value = Value::Bool(false);
                    }
                }
                _ => {}
            }
        }
        Value::Object(map) => coerce_object(schema, map),
        Value::Array(items) => {
            if let Some(item_schema) = schema.get("items") {
                for item in items {
                    coerce_value(item_schema, item);
                }
            }
        }
        _ => {}
    }
}

/// `read` has line paging and byte paging. When a call holds both, drop the
/// family that only holds defaults. Two real positions stay an error.
fn one_paging_family(args: &mut Map<String, Value>) {
    let has = |args: &Map<String, Value>, key: &str| args.contains_key(key);
    let set = |args: &Map<String, Value>, key: &str| {
        args.get(key)
            .is_some_and(|value| !value.is_null() && value.as_u64() != Some(0))
    };
    let lines = has(args, "offset") || has(args, "limit");
    let bytes = has(args, "byte_offset") || has(args, "max_bytes");
    if !(lines && bytes) {
        return;
    }
    let artifact = args
        .get("path")
        .and_then(Value::as_str)
        .is_some_and(|path| path.starts_with(crate::grep::PREFIX));
    let by_bytes = set(args, "byte_offset")
        || (!set(args, "offset") && (artifact || (!has(args, "limit") && has(args, "max_bytes"))));
    if by_bytes {
        if !set(args, "offset") {
            args.remove("offset");
            args.remove("limit");
        }
    } else if !set(args, "byte_offset") {
        args.remove("byte_offset");
        args.remove("max_bytes");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn check(tool: &str, sent: Value, expected: Value) {
        assert_eq!(*normalize(tool, &sent), expected, "{tool} {sent}");
    }

    #[test]
    fn empty_optional_values_are_absent_and_required_ones_stay() {
        check(
            "board_create_card",
            json!({"title":"", "parent_id":""}),
            json!({"title":""}),
        );
        check("docs_list", json!({"query":""}), json!({}));
        check("plugin_settings", json!({"plugin_id":null}), json!({}));
        check("agent_show", json!({"name":""}), json!({"name":""}));
    }

    #[test]
    fn an_empty_value_never_widens_a_write() {
        for (tool, sent) in [
            ("docs_refresh", json!({"library":"a", "version":""})),
            ("dream", json!({"apply":true, "scope":""})),
            ("board_update_card", json!({"card_id":"", "goal":""})),
            ("ast", json!({"action":"rewrite", "glob":"", "rewrite":""})),
            (
                "attributed_edit",
                json!({"path":"a", "old_string":"", "after":""}),
            ),
        ] {
            check(tool, sent.clone(), sent);
        }
    }

    #[test]
    fn read_keeps_one_paging_family() {
        let all = |offset: u64, limit: u64, byte: u64, max: u64| json!({"path":"a", "offset":offset, "limit":limit, "byte_offset":byte, "max_bytes":max});
        check(
            "read",
            all(0, 2000, 0, 16384),
            json!({"path":"a", "offset":0, "limit":2000}),
        );
        check("read", all(0, 0, 0, 0), json!({"path":"a", "offset":0}));
        check(
            "read",
            all(0, 0, 0, 16384),
            json!({"path":"a", "byte_offset":0, "max_bytes":16384}),
        );
        check(
            "read",
            all(0, 2000, 8, 100),
            json!({"path":"a", "byte_offset":8, "max_bytes":100}),
        );
        check(
            "read",
            all(1, 0, 8, 0),
            json!({"path":"a", "offset":1, "byte_offset":8}),
        );
        check(
            "read",
            json!({"path":"a", "byte_offset":0}),
            json!({"path":"a", "byte_offset":0}),
        );
    }

    #[test]
    fn coerce_schema_scalars_recurses_into_nested_objects_and_arrays() {
        check(
            "question",
            json!({"questions": [{"question": "Continue?", "header": "Confirm", "options": [{"label": "Yes", "description": "Proceed"}], "multiple": "true"}]}),
            json!({"questions": [{"question": "Continue?", "header": "Confirm", "options": [{"label": "Yes", "description": "Proceed"}], "multiple": true}]}),
        );
        check(
            "memory",
            json!({"target": "memory", "operations": [{"action": "add", "content": "fact", "salience": "0.75", "confidence": "0.9"}]}),
            json!({"target": "memory", "operations": [{"action": "add", "content": "fact", "salience": 0.75, "confidence": 0.9}]}),
        );
        check(
            "agent_message",
            json!({"tool": {"tool": "read", "id": "42", "limit": "10"}}),
            json!({"tool": {"tool": "read", "id": 42, "limit": 10}}),
        );
        check(
            "delegate",
            json!({"children": [{"title": "t", "goal": "g", "deliverable": "d", "owner": "w", "budget": {"bounded": "true", "max_calls": "5"}}]}),
            json!({"children": [{"title": "t", "goal": "g", "deliverable": "d", "owner": "w", "budget": {"bounded": true, "max_calls": 5}}]}),
        );
        check(
            "schedule",
            json!({"action": "create", "kind": {"type": "interval", "seconds": "300"}, "target": {"type": "prompt", "text": "hi"}, "id": ""}),
            json!({"action": "create", "kind": {"type": "interval", "seconds": 300}, "target": {"type": "prompt", "text": "hi"}}),
        );
        check(
            "agent_edit",
            json!({"name": "w", "scope": "project", "permissions": {"default": "allow", "rules": [{"tool": "read", "permission": "allow", "literal": "true"}]}}),
            json!({"name": "w", "scope": "project", "permissions": {"default": "allow", "rules": [{"tool": "read", "permission": "allow", "literal": true}]}}),
        );
        check("permissions_show", json!({"agent": ""}), json!({}));
        check(
            "handbook_search",
            json!({"target": "gfx1151", "query": "LDS", "snapshot": ""}),
            json!({"target": "gfx1151", "query": "LDS"}),
        );
        check(
            "ast",
            json!({"action": "search", "pattern": "fn $F()", "lang": "", "glob": "", "rewrite": ""}),
            json!({"action": "search", "pattern": "fn $F()"}),
        );
        check(
            "schedule",
            json!({"action": "list", "id": ""}),
            json!({"action": "list"}),
        );
    }
}
