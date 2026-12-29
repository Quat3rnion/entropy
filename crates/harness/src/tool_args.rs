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

/// Local models frequently serialize integer, number, or boolean tool
/// arguments as JSON strings (e.g. `"offset": "200"`, `"replace_all": "true"`).
/// Coerce those strictly according to the tool's declared JSON Schema so tools
/// never silently fall back to defaults like `offset = 0`.
fn coerce_schema_scalars(tool: &str, args: &mut Map<String, Value>) {
    let Some(schema) = crate::tools::schema(tool) else {
        return;
    };
    let Some(properties) = schema["input_schema"]["properties"].as_object() else {
        return;
    };
    for (key, value) in args.iter_mut() {
        let Some(raw) = value.as_str() else {
            continue;
        };
        let Some(prop_type) = properties.get(key).and_then(|prop| prop["type"].as_str()) else {
            continue;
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
}
