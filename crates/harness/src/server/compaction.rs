use super::*;

impl Api {
    pub(super) fn handle_compaction(
        &self,
        operation: crate::server::routes::Compaction,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Compaction::*;
        let routes::Call { body, .. } = *call;
        match operation {
            PostCompaction => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let messages: Vec<crate::compaction::CompactMessage> =
                    match serde_json::from_value(payload["messages"].clone()) {
                        Ok(messages) => messages,
                        Err(err) => return bad(&err.to_string()),
                    };
                let method = parse_compaction_method(payload["method"].as_str().unwrap_or("soft"));
                let result =
                    crate::compaction::compact(&messages, method, payload["focus"].as_str());
                ok(json!(result))
            }
            PostCompactionShake => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let messages: Vec<crate::compaction::CompactMessage> =
                    match serde_json::from_value(payload["messages"].clone()) {
                        Ok(messages) => messages,
                        Err(err) => return bad(&err.to_string()),
                    };
                let target = match payload["target"].as_str().unwrap_or("elide") {
                    "images" => crate::compaction::ShakeTarget::Images,
                    "thinking" => crate::compaction::ShakeTarget::Thinking,
                    _ => crate::compaction::ShakeTarget::Elide,
                };
                ok(json!(crate::compaction::shake(&messages, target)))
            }
        }
    }
}
