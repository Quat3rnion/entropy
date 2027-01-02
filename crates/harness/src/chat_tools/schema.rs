use super::*;

/// Recursively normalize a JSON Schema node so array properties always declare
/// `items` and object nodes without `properties` declare an empty object map.
pub(super) fn normalize_schema_node(node: &mut Value) {
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    if obj.get("type").and_then(Value::as_str) == Some("array") && !obj.contains_key("items") {
        obj.insert("items".into(), json!({"type": "string"}));
    }
    if obj.get("type").and_then(Value::as_str) == Some("object")
        && !obj.contains_key("properties")
        && !obj.contains_key("additionalProperties")
    {
        obj.insert("properties".into(), json!({}));
    }
    if let Some(properties) = obj.get_mut("properties").and_then(Value::as_object_mut) {
        for prop in properties.values_mut() {
            normalize_schema_node(prop);
        }
    }
    if let Some(items) = obj.get_mut("items") {
        normalize_schema_node(items);
    }
    for combiner in ["oneOf", "anyOf", "allOf"] {
        if let Some(list) = obj.get_mut(combiner).and_then(Value::as_array_mut) {
            for branch in list {
                normalize_schema_node(branch);
            }
        }
    }
}

/// Merge one sanitized property schema into `target`, combining `enum` values
/// and distinct descriptions when multiple union branches declare the same key.
fn merge_plain_property(target: &mut serde_json::Map<String, Value>, key: String, incoming: Value) {
    let Some(existing) = target.get_mut(&key) else {
        target.insert(key, incoming);
        return;
    };
    let (Some(existing_obj), Some(incoming_obj)) = (existing.as_object_mut(), incoming.as_object())
    else {
        return;
    };
    if let (Some(existing_enum), Some(incoming_enum)) = (
        existing_obj.get_mut("enum").and_then(Value::as_array_mut),
        incoming_enum_array(incoming_obj),
    ) {
        for item in incoming_enum {
            if !existing_enum.contains(item) {
                existing_enum.push(item.clone());
            }
        }
    }
    if let Some(in_desc) = incoming_obj.get("description").and_then(Value::as_str) {
        let in_desc = in_desc.trim();
        if !in_desc.is_empty() {
            match existing_obj.get("description").and_then(Value::as_str) {
                Some(ex_desc) if !ex_desc.trim().is_empty() => {
                    if ex_desc.trim() != in_desc && !ex_desc.contains(in_desc) {
                        existing_obj.insert(
                            "description".into(),
                            json!(format!("{ex_desc} / {in_desc}")),
                        );
                    }
                }
                _ => {
                    existing_obj.insert("description".into(), json!(in_desc));
                }
            }
        }
    }
    if let Some(in_props) = incoming_obj.get("properties").and_then(Value::as_object) {
        let ex_props = existing_obj
            .entry("properties")
            .or_insert_with(|| json!({}));
        if let Some(ex_props) = ex_props.as_object_mut() {
            for (sub_k, sub_v) in in_props {
                merge_plain_property(ex_props, sub_k.clone(), sub_v.clone());
            }
        }
    }
}

fn incoming_enum_array(obj: &serde_json::Map<String, Value>) -> Option<&Vec<Value>> {
    obj.get("enum").and_then(Value::as_array)
}

fn summarize_branch(branch: &serde_json::Map<String, Value>) -> Option<String> {
    if branch.get("type").and_then(Value::as_str) == Some("object")
        || branch.get("properties").is_some_and(Value::is_object)
    {
        let props = branch.get("properties").and_then(Value::as_object);
        let required: Vec<&str> = branch
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let keys: Vec<String> = if !required.is_empty() {
            required
                .into_iter()
                .map(|key| {
                    if let Some(tag) = props
                        .and_then(|p| p.get(key))
                        .and_then(|s| s.get("enum"))
                        .and_then(Value::as_array)
                        .filter(|items| items.len() == 1)
                        .and_then(|items| items[0].as_str())
                    {
                        format!("{key}={tag:?}")
                    } else {
                        key.to_string()
                    }
                })
                .collect()
        } else if let Some(props) = props {
            props.keys().cloned().collect()
        } else {
            return None;
        };
        return Some(format!("{{{}}}", keys.join(", ")));
    }
    if let Some(values) = branch.get("enum").and_then(Value::as_array) {
        if values.len() == 1 {
            return Some(values[0].to_string());
        }
    }
    branch
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Sanitize a JSON Schema for older Gemini `parameters` (OpenAPI 3.0 subset)
/// or strict grammar engines that reject union types, `oneOf`, or validation
/// keywords like `additionalProperties` / `default` / `maxLength`.
pub(super) fn sanitize_plain_schema(node: &Value) -> Value {
    let Some(obj) = node.as_object() else {
        return node.clone();
    };
    let mut out = serde_json::Map::new();
    let mut union_props = serde_json::Map::new();
    let mut branch_summaries = Vec::new();
    for (key, value) in obj {
        match key.as_str() {
            "additionalProperties"
            | "default"
            | "minItems"
            | "maxItems"
            | "maxLength"
            | "minLength"
            | "minimum"
            | "maximum"
            | "allOf" => continue,
            "oneOf" | "anyOf" => {
                let Some(branches) = value.as_array() else {
                    continue;
                };
                let has_object_branch = branches.iter().any(|branch| {
                    branch.as_object().is_some_and(|b| {
                        b.get("type").and_then(Value::as_str) == Some("object")
                            || b.get("properties").is_some_and(Value::is_object)
                    })
                });
                if !has_object_branch {
                    continue;
                }
                for branch in branches {
                    if let Some(branch_obj) = branch.as_object() {
                        if let Some(summary) = summarize_branch(branch_obj) {
                            branch_summaries.push(summary);
                        }
                    }
                    let sanitized_branch = sanitize_plain_schema(branch);
                    if let Some(props) = sanitized_branch
                        .as_object()
                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("object"))
                        .and_then(|b| b.get("properties"))
                        .and_then(Value::as_object)
                    {
                        for (prop_key, prop_val) in props {
                            merge_plain_property(
                                &mut union_props,
                                prop_key.clone(),
                                prop_val.clone(),
                            );
                        }
                    }
                }
            }
            "type" => {
                if let Some(types) = value.as_array() {
                    let chosen = if types.iter().any(|t| t == "string") {
                        "string"
                    } else {
                        types.first().and_then(Value::as_str).unwrap_or("string")
                    };
                    out.insert(key.clone(), json!(chosen));
                } else {
                    out.insert(key.clone(), value.clone());
                }
            }
            "properties" => {
                if let Some(props) = value.as_object() {
                    let sanitized: serde_json::Map<String, Value> = props
                        .iter()
                        .map(|(k, v)| (k.clone(), sanitize_plain_schema(v)))
                        .collect();
                    out.insert(key.clone(), Value::Object(sanitized));
                }
            }
            "items" => {
                out.insert(key.clone(), sanitize_plain_schema(value));
            }
            _ => {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    if !union_props.is_empty() {
        let props = out.entry("properties").or_insert_with(|| json!({}));
        if let Some(props_obj) = props.as_object_mut() {
            for (k, v) in union_props {
                merge_plain_property(props_obj, k, v);
            }
        }
        out.insert("type".into(), json!("object"));
    }
    if !branch_summaries.is_empty() {
        let summary = branch_summaries.join(" | ");
        let desc = match out.get("description").and_then(Value::as_str) {
            Some(existing) if !existing.trim().is_empty() => {
                format!("{existing} (variants: {summary})")
            }
            _ => format!("Variants: {summary}"),
        };
        out.insert("description".into(), json!(desc));
    }
    if !out.contains_key("type") {
        if out.contains_key("properties") {
            out.insert("type".into(), json!("object"));
        } else if out.contains_key("items") {
            out.insert("type".into(), json!("array"));
        } else {
            out.insert("type".into(), json!("string"));
        }
    }
    Value::Object(out)
}

/// Tool schemas in our neutral shape ({name, description, input_schema}) with
/// nested array/object properties normalized for all providers.
pub(super) fn normalized(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            let mut tool = tool.clone();
            if let Some(schema) = tool.get_mut("input_schema") {
                normalize_schema_node(schema);
            }
            tool
        })
        .collect()
}

pub(super) fn system_text(messages: &[ModelMessage]) -> String {
    messages
        .iter()
        .filter_map(|message| match message {
            ModelMessage::System(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}
