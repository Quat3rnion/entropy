#[cfg(test)]
mod tests {
    use super::*;
    use tiny_http::{Response, Server};

    #[test]
    fn checkout_uses_the_reviewed_local_and_remote_values_independently() {
        for (local, remote) in [
            (json!("/local/old"), Value::Null),
            (
                Value::Null,
                json!({"profile_id":"old","directory":"/srv/old"}),
            ),
        ] {
            let server = Server::http("127.0.0.1:0").unwrap();
            let base = format!("http://{}", server.server_addr());
            let client = Client::loopback(&base, Auth::SessionCookie("signed-in")).unwrap();
            let fixture = std::thread::spawn(move || {
                let mut req = server
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                assert_eq!(req.url(), "/api/ssh/location");
                let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
                req.respond(Response::empty(409)).unwrap();
                body
            });
            let result = tauri::async_runtime::block_on(dispatch(
                &client,
                "location",
                json!({
                    "project":"p","profile":"new","directory":"/srv/new","approved":true,
                    "expected_directory":local,"expected_ssh_location":remote
                }),
            ));
            assert!(matches!(result, Err(Error::Http(409))));
            assert_eq!(
                fixture.join().unwrap(),
                json!({
                    "project":"p","profile_id":"new","directory":"/srv/new","approved":true,
                    "expected_directory":local,"expected_ssh_location":remote
                })
            );
        }
    }

    #[test]
    fn agent_only_enrollment_preserves_empty_installed_key_list() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let client = Client::loopback(&base, Auth::SessionCookie("signed-in")).unwrap();
        let fixture = std::thread::spawn(move || {
            let mut req = server
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(req.url(), "/api/ssh/profiles");
            let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
            req.respond(Response::empty(403)).unwrap();
            body
        });
        let agent = json!({"key_ref":"SHA256:ref", "public_key":"ssh-ed25519 example"});
        let result = tauri::async_runtime::block_on(dispatch(
            &client,
            "create",
            json!({"project":"p","alias":"build","address":"build.example","user":"ops","port":22,"agent":agent}),
        ));
        assert!(matches!(result, Err(Error::Http(403))));
        assert_eq!(
            fixture.join().unwrap(),
            json!({
                "project_id":"p","alias":"build","name":"build","address":"build.example",
                "user":"ops","port":22,"agent_keys":[agent],"key_refs":[]
            })
        );
    }

    #[test]
    fn only_the_bundled_setup_page_can_send_a_scoped_request() {
        assert!(trusted("ssh", &url::Url::parse(SETUP_URL).unwrap()));
        assert!(!trusted("panel", &url::Url::parse(SETUP_URL).unwrap()));
        assert!(!trusted(
            "ssh",
            &url::Url::parse("https://controller/ssh.html").unwrap()
        ));
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}/base/", server.server_addr());
        let client = Client::loopback(&base, Auth::SessionCookie("signed-in")).unwrap();
        let fixture = std::thread::spawn(move || {
            let req = server
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(req.url(), "/base/api/ssh/profiles/sshprof-1/confirm");
            assert!(req.headers().iter().any(
                |h| h.field.equiv("Cookie") && h.value.as_str() == "entropy_session=signed-in"
            ));
            let mut req = req;
            let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
            assert_eq!(body, json!({"project":"p","fingerprint":"SHA256:sample"}));
            req.respond(Response::empty(403)).unwrap();
        });
        let result = tauri::async_runtime::block_on(dispatch(
            &client,
            "confirm",
            json!({"project":"p","profile":"sshprof-1","fingerprint":"SHA256:sample"}),
        ));
        assert!(matches!(result, Err(entropy_client::Error::Http(403))));
        fixture.join().unwrap();
    }
}
// Only the bundled SSH window can call this command. The controller panel
// remains a separate raw WebView without Tauri IPC.
use entropy_client::{
    Auth, Client, Error, NewSshProfile, SshAgentKey, SshEntryKind, SshLocation, SshLocationChange,
    SshProfile,
};
use entropy_desktop::Config;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager, WebviewWindow};

#[cfg(target_os = "linux")]
const SETUP_URL: &str = "tauri://localhost/ssh.html";
#[cfg(target_os = "windows")]
const SETUP_URL: &str = "http://tauri.localhost/ssh.html";

fn trusted(label: &str, url: &url::Url) -> bool {
    label == "ssh" && url.as_str() == SETUP_URL
}

pub(crate) struct Controller {
    config: Arc<Config>,
    local: bool,
    session: Mutex<Option<[u8; 32]>>,
}

impl Controller {
    pub(crate) fn new(config: Arc<Config>, local: bool) -> Self {
        Self {
            config,
            local,
            session: Mutex::default(),
        }
    }
}

#[cfg(target_os = "linux")]
thread_local! {
    static COOKIES: std::cell::OnceCell<webkit2gtk::CookieManager> = const { std::cell::OnceCell::new() };
}

#[cfg(target_os = "linux")]
pub(crate) fn button(
    app: &AppHandle,
    config: Arc<Config>,
    cookies: webkit2gtk::CookieManager,
    local: bool,
) -> gtk::Button {
    use gtk::prelude::*;
    COOKIES.with(|slot| slot.set(cookies).expect("single controller panel"));
    app.manage(Controller::new(config, local));
    let app = app.clone();
    let button = gtk::Button::with_label("SSH connections…");
    button.connect_clicked(move |_| open(&app));
    button
}

pub(crate) fn open(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("ssh") {
        let _ = window.set_focus();
        return;
    }
    *app.state::<Controller>().session.lock().unwrap() = None;
    if let Err(error) = tauri::webview::WebviewWindowBuilder::new(
        app,
        "ssh",
        tauri::WebviewUrl::App("ssh.html".into()),
    )
    .title("SSH connections")
    .inner_size(520.0, 650.0)
    .on_navigation(|url| trusted("ssh", url))
    .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
    .center()
    .build()
    {
        eprintln!("Cannot open SSH setup: {error}");
    }
}

#[cfg(target_os = "linux")]
fn cookie(app: &AppHandle, config: Arc<Config>) -> Option<String> {
    use webkit2gtk::glib;
    let (send, receive) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        if let Some(cookies) = COOKIES.with(|slot| slot.get().cloned()) {
            glib::MainContext::default().spawn_local(async move {
                let _ = send.send(crate::foreground::session_cookie(&config, &cookies).await);
            });
        }
    })
    .ok()?;
    receive
        .recv_timeout(std::time::Duration::from_secs(5))
        .ok()?
}

#[cfg(target_os = "windows")]
fn cookie(app: &AppHandle, config: Arc<Config>) -> Option<String> {
    crate::win::read_session_cookie(app, &config)
}

async fn current(app: &AppHandle, config: Arc<Config>) -> Option<String> {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || cookie(&app, config))
        .await
        .ok()?
}

fn profile_view(p: SshProfile, project: &str) -> Result<Value, Error> {
    if p.project_id != project {
        return Err(Error::Wire("wrong SSH project"));
    }
    Ok(json!({
        "id":p.id, "project_id":p.project_id, "alias":p.alias,
        "address":p.address, "user":p.user, "port":p.port,
        "pin":p.pin.map(|pin| json!({"fingerprint":pin.fingerprint})),
        "candidate":p.candidate.map(|pin| json!({"fingerprint":pin.fingerprint}))
    }))
}

async fn dispatch(client: &Client, action: &str, input: Value) -> Result<Value, Error> {
    let field = |key: &str| input[key].as_str().ok_or(Error::Configuration);
    Ok(match action {
        "projects" => {
            use entropy_client::Role;
            if !matches!(
                client.access().await?.principal.map(|p| p.role),
                Some(Role::Admin | Role::Owner)
            ) {
                return Err(Error::Http(403));
            }
            Value::Array(
                client
                    .projects()
                    .await?
                    .into_iter()
                    .map(|p| json!({"id":p.id, "name":p.name, "ssh_location":p.ssh_location, "directory":p.directory}))
                    .collect(),
            )
        }
        "keys" => json!(client.installed_ssh_keys().await?),
        "agents" => json!(client.ssh_agent_keys().await?),
        "generate" => {
            let key = client.generate_ssh_key().await?;
            json!({"key_ref":key.key_ref, "public_key":key.public_key})
        }
        "profiles" => {
            let project = field("project")?;
            Value::Array(
                client
                    .ssh_profiles(project)
                    .await?
                    .into_iter()
                    .map(|p| profile_view(p, project))
                    .collect::<Result<_, _>>()?,
            )
        }
        "create" => {
            let project = field("project")?;
            let alias = field("alias")?;
            let (keys, agents) = match (input.get("key"), input.get("agent")) {
                (Some(Value::String(key)), None) if !key.is_empty() => (vec![key.clone()], vec![]),
                (None, Some(agent)) => (
                    vec![],
                    vec![serde_json::from_value::<SshAgentKey>(agent.clone())
                        .map_err(|_| Error::Configuration)?],
                ),
                _ => return Err(Error::Configuration),
            };
            let profile = client
                .new_ssh_profile(&NewSshProfile {
                    project_id: project,
                    name: alias,
                    alias,
                    address: field("address")?,
                    user: field("user")?,
                    port: input["port"]
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .filter(|n| *n != 0)
                        .ok_or(Error::Configuration)?,
                    key_refs: &keys,
                    agent_keys: &agents,
                    jump: input.get("jump").map(|_| field("jump")).transpose()?,
                })
                .await?;
            profile_view(profile, project)?
        }
        "scan" | "confirm" => {
            let project = field("project")?;
            let id = field("profile")?;
            let profile = if action == "scan" {
                client.scan_ssh_profile(project, id).await?
            } else {
                client
                    .confirm_ssh_profile(project, id, field("fingerprint")?)
                    .await?
            };
            if profile.id != id {
                return Err(Error::Wire("wrong SSH profile"));
            }
            profile_view(profile, project)?
        }
        "provision" if input["approved"] == true => {
            let receipt = client
                .provision_ssh_workspace(field("project")?, field("profile")?, true)
                .await?;
            if receipt.project_id != field("project")?
                || receipt.profile_id != field("profile")?
                || receipt.host_fingerprint != field("fingerprint")?
            {
                return Err(Error::Wire("wrong SSH installation"));
            }
            Value::Null
        }
        "browse" => {
            let listing = client
                .browse_ssh_workspace(field("project")?, field("profile")?, field("directory")?)
                .await?;
            let folders: Vec<_> = listing
                .entries
                .into_iter()
                .filter(|e| e.kind == SshEntryKind::Directory)
                .map(|e| e.name)
                .collect();
            json!({"directory":listing.directory, "checkout":listing.checkout, "folders":folders})
        }
        "location" if input["approved"] == true => {
            let expected: Option<SshLocation> = serde_json::from_value(
                input
                    .get("expected_ssh_location")
                    .ok_or(Error::Configuration)?
                    .clone(),
            )
            .map_err(|_| Error::Configuration)?;
            let local = match input.get("expected_directory") {
                Some(Value::Null) => None,
                Some(Value::String(path)) => Some(path.as_str()),
                _ => return Err(Error::Configuration),
            };
            let project = field("project")?;
            let profile_id = field("profile")?;
            let directory = field("directory")?;
            let row = client
                .set_ssh_location(&SshLocationChange {
                    project,
                    profile_id: Some(profile_id),
                    directory: Some(directory),
                    approved: true,
                    expected_directory: local,
                    expected_ssh_location: expected.as_ref(),
                })
                .await?;
            if row.id != project
                || !row
                    .ssh_location
                    .as_ref()
                    .is_some_and(|l| l.profile_id == profile_id && l.directory == directory)
            {
                return Err(Error::Wire("unexpected checkout"));
            }
            json!(row.ssh_location)
        }
        _ => return Err(Error::Unsupported),
    })
}

#[tauri::command]
pub(crate) async fn ssh_request(
    window: WebviewWindow,
    action: String,
    input: Value,
) -> Result<Value, String> {
    if !window.url().is_ok_and(|url| trusted(window.label(), &url)) {
        return Err("Open SSH connections from the app.".into());
    }
    let app = window.app_handle();
    let state = app.state::<Controller>();
    let denied = "Sign in as an Admin or Owner and reopen SSH connections.";
    let session = current(app, state.config.clone()).await.ok_or(denied)?;
    let digest: [u8; 32] = Sha256::digest(&session).into();
    {
        let mut bound = state.session.lock().map_err(|_| denied)?;
        if action == "projects" && bound.is_none() {
            *bound = Some(digest);
        }
        if *bound != Some(digest) {
            return Err(denied.into());
        }
    }
    let auth = Auth::SessionCookie(&session);
    let base = state.config.url().as_str();
    let client = if state.local {
        Client::loopback(base, auth)
    } else {
        Client::new(base, auth)
    }
    .map_err(|_| denied)?;
    let result = dispatch(&client, &action, input).await;
    if current(app, state.config.clone()).await.as_ref() != Some(&session) {
        return Err(denied.into());
    }
    result.map_err(|error| {
        match error {
            Error::Http(401 | 403) => denied,
            Error::Http(400) => {
                "Controller refused the request. Check the connection settings and host key."
            }
            _ => "Cannot verify the result. Check the controller before trying again.",
        }
        .into()
    })
}
