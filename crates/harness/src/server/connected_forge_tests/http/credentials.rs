use super::*;

#[test]
fn admin_owns_the_shared_instance_credential_and_connected_reads_use_its_latest_token() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let other_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    other_listener.set_nonblocking(true).unwrap();
    let base = instance(&listener);
    let other_base = instance(&other_listener);
    let controller =
        Controller::open_fixture(&Controller::scratch("forge-credential-http"), 1).unwrap();
    let enroll = |name, base, repo| {
        let project = controller.board.create_project(name).unwrap();
        controller
            .board
            .set_project_location(
                &project.id,
                "/enrolled",
                Some(&format!("{base}/Team/{repo}.git")),
                None,
            )
            .unwrap()
    };
    let project = enroll("Primary project", &base, "Repo");
    let peer = enroll("Shared instance project", &base, "Peer");
    let other = enroll("Other instance project", &other_base, "Repo");
    let mut api = Api::new(Arc::new(controller));
    api.require_auth = false;
    configure(&mut api, &[&base, &other_base]);
    let session = |name, role| {
        let password = "fixture-password-39";
        api.controller
            .auth
            .set_password(name, role, password)
            .unwrap();
        api.controller
            .auth
            .authenticate(name, password)
            .unwrap()
            .unwrap()
            .token
    };
    let admin = session("Admin", Role::Admin);
    let operator = session("Operator", Role::Operator);
    let viewer = session("Viewer", Role::Viewer);
    let current = format!("/api/projects/{}/forge/connected", project.id);
    let credential = format!("{current}/credential");
    let remove = format!("{credential}/remove");
    let whoami = format!("{current}/whoami");
    let peer_credential = format!("/api/projects/{}/forge/connected/credential", peer.id);
    let other_credential = format!("/api/projects/{}/forge/connected/credential", other.id);
    let key = format!("connected:forgejo:{base}/Team/Repo");
    let peer_key = format!("connected:forgejo:{base}/Team/Peer");
    let other_key = format!("connected:forgejo:{other_base}/Team/Repo");
    let put = json!({"repository_key":key,"token":TOKEN});
    let unset = json!({"repository_key":key});
    let a = Some(admin.as_str());
    for (method, path, body) in [
        ("GET", &credential, Value::Null),
        ("PUT", &credential, put.clone()),
        ("POST", &remove, unset.clone()),
    ] {
        request(&api, method, path, body.clone(), None, 401);
        for token in [&viewer, &operator] {
            request(&api, method, path, body.clone(), Some(token), 403);
        }
    }
    let status = |path| request(&api, "GET", path, Value::Null, a, 200);
    assert_eq!(
        status(&credential),
        json!({"repository_key":key,"stored":false})
    );
    for invalid in [
        json!({"repository_key":peer_key,"token":TOKEN}),
        json!({"repository_key":key,"token":TOKEN,"endpoint":"https://redirect.invalid"}),
        json!({"repository_key":key,"token":format!("{TOKEN}\r\n")}),
    ] {
        request(&api, "PUT", &credential, invalid, a, 400);
    }
    assert_eq!(
        request(&api, "PUT", &credential, put, a, 200),
        json!({"repository_key":key,"stored":true})
    );
    assert_eq!(
        status(&peer_credential),
        json!({"repository_key":peer_key,"stored":true})
    );
    assert_eq!(
        status(&other_credential),
        json!({"repository_key":other_key,"stored":false})
    );
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    // Anonymous API mode is retained for ordinary connected reads; the
    // Admin credential routes require explicit sign-in even in that mode.
    let verify = |expected: Option<&'static str>| {
        let (upstream_status, reply, status) = if expected.is_some() {
            (200, json!({"login":"confirmed-account"}), 200)
        } else {
            (401, json!({"error":"UPSTREAM_ERROR_DETAIL"}), 400)
        };
        let upstream = serve_with_token(
            listener.try_clone().unwrap(),
            vec![("/prefix/api/v1/user", upstream_status, "", reply)],
            expected,
            |_| {},
        );
        let account = request(&api, "GET", &whoami, Value::Null, None, status);
        if status == 200 {
            assert_eq!(
                account,
                json!({"username":"confirmed-account","repository_key":key})
            );
        }
        upstream.join().unwrap();
    };
    verify(Some(TOKEN));
    let rotation = json!({"repository_key":peer_key,"token":ROTATED_TOKEN});
    assert_eq!(
        request(&api, "PUT", &peer_credential, rotation, a, 200),
        json!({"repository_key":peer_key,"stored":true})
    );
    verify(Some(ROTATED_TOKEN));
    request(
        &api,
        "POST",
        &remove,
        json!({"repository_key":other_key}),
        a,
        400,
    );
    assert_eq!(
        status(&credential),
        json!({"repository_key":key,"stored":true})
    );
    assert_eq!(
        request(&api, "POST", &remove, unset, a, 200),
        json!({"repository_key":key,"stored":false})
    );
    assert_eq!(
        status(&peer_credential),
        json!({"repository_key":peer_key,"stored":false})
    );
    verify(None);
    assert_eq!(
        other_listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn phone_project_forge_allowlist_does_not_bypass_signed_in_admin() {
    let mut controller =
        Controller::open_fixture(&Controller::scratch("forge-credential-phone"), 1).unwrap();
    controller.platform = crate::platform::PlatformCapabilities::android_for_test();
    let project = controller.board.create_project("Phone project").unwrap();
    let mut api = Api::new(Arc::new(controller));
    api.require_auth = false;
    configure(&mut api, &[]);
    let forge = format!("/api/projects/{}/forge", project.id);
    let credential = format!("{forge}/connected/credential");
    assert_eq!(
        request(
            &api,
            "GET",
            &format!("{forge}/source"),
            Value::Null,
            None,
            200
        ),
        json!({"github":null,"connected":null,"secondaries":[]})
    );
    for endpoint in ["whoami", "issues", "pulls"] {
        assert!(request(
            &api,
            "GET",
            &format!("{forge}/connected/{endpoint}"),
            Value::Null,
            None,
            400
        )["error"]
            .as_str()
            .unwrap()
            .contains("no connected forge"));
    }
    for (method, path) in [
        ("GET", credential.clone()),
        ("PUT", credential.clone()),
        ("POST", format!("{credential}/remove")),
    ] {
        request(&api, method, &path, Value::Null, None, 401);
    }
    for (method, path) in [
        ("GET", format!("{forge}/github/issues")),
        ("GET", format!("{forge}/activity")),
        ("POST", format!("{forge}/sync")),
        ("GET", format!("{forge}/connected/unknown")),
        ("POST", credential),
    ] {
        assert_eq!(
            request(&api, method, &path, Value::Null, None, 400)["error"],
            crate::platform::PHONE_REFUSAL
        );
    }
}
