use harness::gitlab::{ForgeApiError, ForgeItem, GitLab, GitLabEndpoints};
use std::time::Duration;
use tiny_http::{Header, Response, Server, StatusCode};

fn endpoints(server: &Server) -> GitLabEndpoints {
    let web = format!("http://{}", server.server_addr());
    GitLabEndpoints {
        api: format!("{web}/api/v4"),
        web,
    }
}

#[test]
fn stored_pat_does_not_redirect_and_sanitizes_errors() {
    let source = Server::http("127.0.0.1:0").unwrap();
    let target = Server::http("127.0.0.1:0").unwrap();
    let auth = GitLab::from_stored_pat("private-synthetic-value", endpoints(&source)).unwrap();
    let location = format!("{}/receive", endpoints(&target).web);
    let worker = std::thread::spawn(move || {
        for (status, body) in [
            (302, "private-synthetic-value"),
            (500, "private-synthetic-value"),
            (200, r#"{"message":"401 private-synthetic-value"}"#),
            (200, "["),
            (
                200,
                r#"[{"id":7,"url":"https://example.test/private-synthetic-value","private-synthetic-value":"nested"}]"#,
            ),
            (200, r#"{"id":12,"body":"private-synthetic-value"}"#),
        ] {
            let request = source
                .recv_timeout(Duration::from_secs(60))
                .unwrap()
                .unwrap();
            if body.contains(r#""id":12"#) {
                assert_eq!(request.method().as_str(), "POST");
                assert_eq!(request.url(), "/api/v4/projects/g%2Fp/issues/9/notes");
            } else {
                assert_eq!(request.method().as_str(), "GET");
            }
            assert!(request.headers().iter().any(|header| {
                header.field.equiv("PRIVATE-TOKEN")
                    && header.value.as_str() == "private-synthetic-value"
            }));
            let mut response = Response::from_string(body).with_status_code(StatusCode(status));
            if status == 302 {
                response.add_header(Header::from_bytes("Location", location.as_str()).unwrap());
            }
            if body.starts_with("[{") {
                assert_eq!(request.url(), "/api/v4/projects?per_page=50&page=1");
                response.add_header(Header::from_bytes("X-Next-Page", "3").unwrap());
            }
            request.respond(response).unwrap();
        }
    });
    for status in [302, 500, 401] {
        let error = auth.whoami().unwrap_err();
        match (status, &error) {
            (401, ForgeApiError::Unauthorized) => {}
            (_, ForgeApiError::Http(actual, _)) => assert_eq!(status, *actual),
            _ => panic!("unexpected error type"),
        }
        assert!(!format!("{error:?} {error}").contains("private-synthetic-value"));
    }
    assert!(matches!(auth.whoami(), Err(ForgeApiError::Decode(_))));
    assert!(auth.issue("a%2F..%2F..%2Fuser", 1).is_err());
    assert!(auth.issue("a%5c..%5cuser", 1).is_err());
    assert!(auth.issue("a%XX", 1).is_err());
    assert!(auth.issue("a?scope=", 1).is_err());
    let (projects, next) = auth.projects(None, 1).unwrap();
    assert_eq!(projects[0]["id"], 7);
    assert_eq!(projects[0]["url"], "https://example.test/[redacted]");
    assert_eq!(projects[0]["[redacted]"], "nested");
    assert_eq!(next, Some(3));
    assert!(auth
        .update_issue("g%2Fp", 9, Some("close"), None, None)
        .is_err());
    assert!(auth.merge("g%2Fp", 9).is_err());
    let note = auth
        .comment("g%2Fp", ForgeItem::Issue, 9, "task done")
        .unwrap();
    assert_eq!(note.body, "[redacted]");
    assert!(target
        .recv_timeout(Duration::from_millis(100))
        .unwrap()
        .is_none());
    worker.join().unwrap();
}

#[test]
#[cfg(unix)]
fn explicit_glab_uses_only_its_host_login_and_preserves_pages() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let child_env = "ENTROPY_TEST_EXPLICIT_GLAB_CHILD";
    if std::env::var_os(child_env).is_some() {
        let auth = GitLab::from_glab("gitlab.com").unwrap();
        assert_eq!(auth.whoami().unwrap().username, "host-login");
        let (notes, next) = auth.comments("g%2Fp", ForgeItem::Issue, 9, 1).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].body, "a note");
        assert_eq!(next, Some(2));
        assert!(matches!(
            auth.issue("g%2Fp", 404),
            Err(ForgeApiError::NotFound(_))
        ));
        let error = auth.issue("g%2Fp", 500).unwrap_err();
        assert!(!format!("{error:?} {error}").contains("private-synthetic-value"));
        assert!(auth.issue("x/:repo?host=elsewhere", 9).is_err());
        assert!(auth.issue("g%2Fp?scope=", 9).is_err());
        let status = auth.status("g/p", 9).unwrap();
        assert_eq!(status.checks.len(), 2);
        assert_eq!(status.checks[1].name, "test");
        let tail = auth.failed_log("g/p", &status.checks[1]).unwrap().unwrap();
        assert_eq!(tail.len(), 4096);
        assert!(tail.ends_with("test log\n"));
        assert!(auth
            .comment("g%2Fp", ForgeItem::Issue, 9, "do not send")
            .is_err());
        assert!(GitLab::from_glab("--help").is_err());
        assert!(GitLab::from_glab("gitlab.com/elsewhere").is_err());
        assert!(GitLab::from_glab("gitlab.com:8443").is_err());
        return;
    }

    let scratch =
        harness::types::scratch_root().join(format!("gitlab-read-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&scratch).unwrap();
    let glab = scratch.join("glab");
    fs::write(
        &glab,
        r#"#!/bin/sh
[ "$#" = 6 ] && [ "$1" = api ] && [ "$2" = --hostname ] && [ "$3" = gitlab.com ] && [ "$4" = --include ] && [ "$5" = -- ] || exit 1
[ -z "${GITLAB_TOKEN+x}${GITLAB_ACCESS_TOKEN+x}${OAUTH_TOKEN+x}${CI_JOB_TOKEN+x}${GITLAB_HOST+x}${GITLAB_URI+x}${GITLAB_URL+x}${GLAB_ENABLE_CI_AUTOLOGIN+x}${GIT_DIR+x}${GLAB_DEBUG_HTTP+x}" ] || exit 2
[ "$PWD" != "$ENTROPY_TEST_GLAB_REPO" ] || exit 3
case "$6" in
  user) printf 'HTTP/2.0 200 OK\nContent-Type: application/json\r\n\r\n{"username":"host-login"}' ;;
  'projects/g%2Fp/issues/9/notes?per_page=50&page=1')
    printf 'HTTP/2.0 200 OK\nX-Next-Page: 2\r\n\r\n[{"id":1,"body":"a note"},{"id":2,"system":true}]' ;;
  projects/g%2Fp/issues/404)
    printf 'HTTP/2.0 404 Not Found\n\r\n{"message":"404 missing"}'; exit 1 ;;
  projects/g%2Fp/issues/500)
    printf 'HTTP/2.0 200 OK\n\r\n{"error":"private-synthetic-value"}' ;;
  projects/g%2Fp/merge_requests/9)
    printf 'HTTP/2.0 200 OK\n\r\n{"state":"opened","sha":"abc","head_pipeline":{"id":42,"status":"failed"}}' ;;
  'projects/g%2Fp/pipelines/42/jobs?per_page=100&page=1')
    printf 'HTTP/2.0 200 OK\nLink: <https://ignored.example/jobs?per_page=100&page=3>; rel="next"\r\n\r\n[{"name":"build","status":"success"}]' ;;
  'projects/g%2Fp/pipelines/42/jobs?per_page=100&page=3')
    printf 'HTTP/2.0 200 OK\nX-Next-Page:\r\n\r\n[{"name":"test","status":"failed","web_url":"https://gitlab.com/g/p/-/jobs/314"}]' ;;
  projects/g%2Fp/jobs/314/trace)
    printf 'HTTP/2.0 200 OK\nContent-Type: text/plain\r\n\r\n'
    /usr/bin/dd if=/dev/zero bs=1048576 count=5 2>/dev/null
    printf 'test log\n' ;;
  *) printf 'HTTP/2.0 200 OK\n\r\n{"iid":9}' ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&glab, fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "explicit_glab_uses_only_its_host_login_and_preserves_pages",
        ])
        .current_dir(&scratch)
        .env(child_env, "1")
        .env("ENTROPY_TEST_GLAB_REPO", &scratch)
        .env("PATH", &scratch)
        .envs(
            [
                "GITLAB_TOKEN",
                "GITLAB_ACCESS_TOKEN",
                "OAUTH_TOKEN",
                "CI_JOB_TOKEN",
                "GITLAB_HOST",
                "GITLAB_URI",
                "GITLAB_URL",
                "GLAB_ENABLE_CI_AUTOLOGIN",
                "GIT_DIR",
                "GLAB_DEBUG_HTTP",
            ]
            .map(|name| (name, "ambient-synthetic-value")),
        )
        .output()
        .unwrap();
    fs::remove_dir_all(scratch).unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
