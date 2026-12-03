wit_bindgen::generate!({
    path: "../../sdk/plugin-wit",
    world: "plugin",
    pub_export_macro: true,
});

pub use entropy::plugin::sdk;

use crate::{json, Result, Value};

pub fn granted(name: &str) -> bool {
    sdk::grants().iter().any(|grant| grant == name)
}

pub fn config() -> Result<Value> {
    decode(&sdk::config())
}

pub fn meta() -> Result<Value> {
    decode(&sdk::meta())
}

pub fn storage_get(key: &str) -> Result<Option<Value>> {
    sdk::storage_get(key)?
        .map(|value| decode(&value))
        .transpose()
}

pub fn storage_set(key: &str, value: &Value) -> Result<()> {
    sdk::storage_set(key, &value.to_string())
}

pub fn decode(input: &str) -> Result<Value> {
    json::from_str(input).map_err(|error| error.to_string())
}
