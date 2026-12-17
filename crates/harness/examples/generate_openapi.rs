#[path = "../src/contract_output.rs"]
mod contract_output;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let spec = harness::server::openapi_document();
    let path = contract_output::write(
        "openapi.json",
        &format!("{}\n", serde_json::to_string_pretty(&spec)?),
    )?;
    println!("{}", path.display());
    Ok(())
}
