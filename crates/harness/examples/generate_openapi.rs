use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let spec = harness::server::openapi_document();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/server/openapi.json");
    std::fs::write(path, format!("{}\n", serde_json::to_string_pretty(&spec)?))?;
    Ok(())
}
