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

/// Sanitize a JSON Schema for older Gemini `parameters` (OpenAPI 3.0 subset)
/// or strict grammar engines that reject union types, `oneOf`, or validation
/// keywords like `additionalProperties` / `default` / `maxLength`.
pub(super) fn sanitize_plain_schema(node: &Value) -> Value {
    let Some(obj) = node.as_object() else {
        return node.clone();
    };
    let mut out = serde_json::Map::new();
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
            | "oneOf"
            | "anyOf"
            | "allOf" => continue,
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
