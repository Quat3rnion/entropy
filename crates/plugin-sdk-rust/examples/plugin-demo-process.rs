#[cfg(not(target_arch = "wasm32"))]
fn main() -> entropy_plugin_sdk::Result<()> {
    use entropy_plugin_sdk::{process, Value};
    use serde_json::json;
    process::serve(
        |sdk| {
            if sdk.granted("hooks:observe") {
                sdk.call("on", json!({"event":"session_start","handler":0}))?;
            }
            if sdk.granted("hooks:control") {
                sdk.call("before", json!({"event":"tool_call","handler":1}))?;
            }
            if sdk.granted("tools") {
                sdk.call(
                    "register",
                    json!({"kind":"tool","name":"check","handler":2,
                    "description":"Read the recorded session","schema":{"type":"object"}}),
                )?;
            }
            Ok(())
        },
        |sdk, handler, args| match handler {
            0 => {
                if sdk.granted("storage") {
                    sdk.call(
                        "storage.set",
                        json!({"key":"session","value":args["session_id"]}),
                    )?;
                }
                let meta = sdk.call("meta", Value::Null)?;
                sdk.call("log", json!({"message":format!("started {}", meta["id"].as_str().unwrap_or_default())}))?;
                Ok(Value::Null)
            }
            1 if args["tool"] == "demo_block" => Ok(json!({"block":true,"reason":"demo blocked"})),
            1 => Ok(Value::Null),
            2 => {
                if args["spin"] == true {
                    loop {
                        std::hint::spin_loop();
                    }
                }
                if args["crash"] == true {
                    if sdk.granted("storage") {
                        sdk.call(
                            "storage.set",
                            json!({"key":"session","value":"not committed"}),
                        )?;
                    }
                    std::process::exit(77);
                }
                if let Some(url) = args["url"].as_str() {
                    if let Err(error) = sdk.call("http", json!({"url":url,"timeout":1})) {
                        return Ok(json!({"error":error}));
                    }
                }
                let session = if sdk.granted("storage") {
                    sdk.call("storage.get", json!({"key":"session"}))?
                } else {
                    Value::Null
                };
                Ok(
                    json!({"session": session, "config": sdk.call("config", Value::Null)?["note"], "meta": sdk.call("meta", Value::Null)?}),
                )
            }
            _ => Err("unknown callback".into()),
        },
    )
}

#[cfg(target_arch = "wasm32")]
fn main() {}
