#[cfg(target_arch = "wasm32")]
mod wasm {
    use entropy_plugin_sdk::{
        config, decode, export, granted, meta, sdk, storage_get, storage_set, Guest, Value,
    };
    use serde_json::json;
    struct Demo;
    impl Guest for Demo {
        fn setup() -> Result<(), String> {
            if granted("hooks:observe") {
                sdk::on("session_start", 0)?;
            }
            if granted("hooks:control") {
                sdk::before("tool_call", 1)?;
            }
            if granted("tools") {
                sdk::register(&sdk::Tool {
                    kind: "tool".into(),
                    name: "check".into(),
                    description: "Read the recorded session".into(),
                    schema_json: r#"{"type":"object"}"#.into(),
                    handler: 2,
                })?;
            }
            Ok(())
        }

        fn handle(handler: u32, input: String) -> Result<String, String> {
            let args = decode(&input)?;
            let output = match handler {
                0 => {
                    if granted("storage") {
                        storage_set("session", &args["session_id"])?;
                    }
                    sdk::log(&format!(
                        "started {}",
                        meta()?["id"].as_str().unwrap_or_default()
                    ))?;
                    Value::Null
                }
                1 if args["tool"] == "demo_block" => {
                    json!({"block": true, "reason": "demo blocked"})
                }
                1 => Value::Null,
                2 => {
                    if args["spin"] == true {
                        loop {
                            std::hint::spin_loop();
                        }
                    }
                    if args["crash"] == true {
                        if granted("storage") {
                            storage_set("session", &json!("not committed"))?;
                        }
                        core::arch::wasm32::unreachable();
                    }
                    if let Some(url) = args["url"].as_str() {
                        if let Err(error) = sdk::http(url, &[], 1) {
                            return Ok(json!({"error": error}).to_string());
                        }
                    }
                    let session = if granted("storage") {
                        storage_get("session")?.unwrap_or(Value::Null)
                    } else {
                        Value::Null
                    };
                    json!({"session": session, "config": config()?["note"], "meta": meta()?})
                }
                _ => return Err("unknown callback".into()),
            };
            Ok(output.to_string())
        }
    }
    export!(Demo with_types_in entropy_plugin_sdk);
}
