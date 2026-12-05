use super::*;

mod http;

#[test]
fn read_requires_a_connected_project_and_an_explicit_unknown_provider_is_rejected() {
    let controller = Controller::open_fixture(&Controller::scratch("connected-forge"), 1).unwrap();
    let project = controller.board.create_project("No origin").unwrap();
    let card = controller
        .board
        .create_card(&project.id, "Card", "", 5, &[])
        .unwrap();
    let mut api = Api::new(Arc::new(controller));
    api.require_auth = false;

    let (status, body) = api.handle(
        "GET",
        &format!("/api/projects/{}/forge/connected/whoami", project.id),
        "",
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("no connected forge"), "{body}");

    for action in ["link", "import"] {
        for forge in [json!("unknown"), json!(""), json!(null), json!(true)] {
            let request = json!({
                "forge": forge, "kind": "issue", "iid": 1, "project_id": project.id
            });
            let (status, body) = api.handle(
                "POST",
                &format!("/api/cards/{}/forge/{action}", card.id),
                &request.to_string(),
            );
            assert_eq!(status, 400, "{body}");
            assert!(body.contains("Unknown forge provider"), "{body}");
        }
    }
}
