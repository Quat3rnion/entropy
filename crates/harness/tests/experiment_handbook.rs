use harness::controller::Controller;
use serde_json::json;

#[test]
fn only_approved_content_can_replace_the_searchable_snapshot() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::fs;
    let state = Controller::scratch("amd-mirror");
    let c = Controller::open_fixture(&state, 1).unwrap();
    let p = c.board.create_project("local mirror").unwrap();
    let owner = c
        .auth
        .setup_owner("owner", "fixture-owner")
        .unwrap()
        .unwrap();
    let op = |req| c.manage_handbook(&owner.token, &p.id, req);
    let lookup = |term: &str| {
        c.experiment(
            &owner.token,
            &p.id,
            json!({"op":"handbook","target":"gfx1151","query":term}),
        )
        .unwrap()
    };
    c.experiment(&owner.token, &p.id, json!({"op":"enable","enabled":true}))
        .unwrap();
    let old = lookup("LDS");
    let mirror = state.join("approved-mirror");
    fs::create_dir(&mirror).unwrap();
    let key = Ed25519KeyPair::from_seed_unchecked(&[21; 32]).unwrap();
    let policy = json!({"source":{"kind":"local","path":mirror},"sdk":"=0.3.0","target":"gfx1151",
        "publishers":[{"id":"test","key":STANDARD.encode(key.public_key().as_ref())}]});
    op(json!({"op":"source","policy":policy})).unwrap();
    // Sorted keys make this fixture independent of serde_json's map features.
    let bytes=br#"{"documents":[{"body":"testopcode details","kind":"procedure","revision":"1","source":"mirror","target":"gfx1151","title":"Example"}],"sdk":"0.3.0","target":"gfx1151","tools":[],"version":"1.0.0"}"#;
    let mut manifest = json!({"publisher":"test","payload":serde_json::from_slice::<serde_json::Value>(bytes).unwrap(),
        "signature":STANDARD.encode(key.sign(bytes).as_ref())});
    fs::write(mirror.join("manifest.json"), manifest.to_string()).unwrap();
    let result = op(json!({"op":"refresh"})).unwrap();
    assert_ne!(old["snapshot"], result["snapshot"]);
    let refreshed = lookup("testopcode");
    assert_eq!(refreshed["hits"][0]["revision"], "1");
    manifest["payload"]["version"] = json!("1.0.1");
    fs::write(mirror.join("manifest.json"), manifest.to_string()).unwrap();
    assert!(op(json!({"op":"refresh"})).is_err());
    assert_eq!(lookup("testopcode"), refreshed);
    op(json!({"op":"rollback","snapshot":old["snapshot"]})).unwrap();
    assert_eq!(lookup("LDS"), old);
}

#[test]
fn the_offline_handbook_is_project_scoped_and_cited() {
    let c = Controller::open_fixture(&Controller::scratch("experiment-handbook"), 1).unwrap();
    let p = c.board.create_project("kernels").unwrap();
    let auth = c
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    let call = |request| c.experiment(&auth.token, &p.id, request);
    let query = json!({"op":"handbook","target":"gfx1151","query":"LDS"});
    assert!(call(query.clone()).is_err());
    call(json!({"op":"enable","enabled":true})).unwrap();
    let results = call(query.clone()).unwrap();
    let hits = results["hits"].as_array().unwrap();
    assert!(!hits.is_empty());
    for doc in hits {
        assert_eq!(doc["target"], "gfx1151");
        for key in ["title", "body", "kind", "revision", "source"] {
            assert!(!doc[key].as_str().unwrap().is_empty());
        }
    }
    let other = call(json!({"op":"handbook","target":"gfx0000","query":"LDS"})).unwrap();
    assert_eq!(other["hits"], json!([]));
    let invalid = json!({"op":"handbook","target":"gfx1151","query":"LDS","snapshot":"unknown"});
    assert!(call(invalid).is_err());
    assert_eq!(call(query).unwrap(), results);
}
