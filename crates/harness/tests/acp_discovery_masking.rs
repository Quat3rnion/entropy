//! A successful model discovery must not carry a declared value.

#![cfg(unix)]

use harness::acp_client::{discover_model_catalog, AcpAgentRecord, AcpTimeouts};
use harness::controller::Controller;

const NAME: &str = "ACP_CATALOG_SECRET";
const VALUE: &str = "s3cret-catalog-value";

const AGENT: &str = r#"
import json,os,sys
v=os.environ["ACP_CATALOG_SECRET"]
option={"id":"model","name":"Model","category":"model","type":"select","currentValue":"m-"+v,
 "options":[{"value":"m-ok","name":"Name "+v,"description":"Key "+v},{"value":"m-"+v,"name":"Other"}]}
for line in sys.stdin:
 try: m=json.loads(line)
 except ValueError: continue
 meth=m.get("method",""); i=m.get("id")
 if meth=="initialize": r={"protocolVersion":1,"agentCapabilities":{"loadSession":False}}
 elif meth=="session/new": r={"sessionId":"remote-1","configOptions":[option]}
 else: continue
 print(json.dumps({"jsonrpc":"2.0","id":i,"result":r}),flush=True)
"#;

#[test]
fn a_successful_catalog_is_masked_and_offers_no_masked_id() {
    std::env::set_var(NAME, VALUE);
    let dir = Controller::scratch("acp-catalog-mask");
    let checkout = Controller::scratch("acp-catalog-checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    let controller = Controller::open_fixture(&dir, 1).unwrap();
    let project = controller.board.create_project("catalog").unwrap().id;
    let record = AcpAgentRecord {
        name: "catalog-fixture".into(),
        command: "/usr/bin/python3".into(),
        args: vec!["-I".into(), "-c".into(), AGENT.into()],
        env_names: vec![NAME.into()],
    };
    let catalog = discover_model_catalog(
        &controller.board,
        &record,
        &project,
        &checkout,
        &AcpTimeouts::default(),
    )
    .unwrap();
    let text = serde_json::to_string(&catalog).unwrap();
    assert!(!text.contains(VALUE), "{text}");
    let ids: Vec<&str> = catalog.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["m-ok"]);
    assert_eq!(catalog.models[0].name, "Name [REDACTED]");
    assert_eq!(catalog.current_model_id, None);
    drop(controller);
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(checkout).unwrap();
}
