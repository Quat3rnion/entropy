//! 6.13: registry reads are bounded and a failed sync never stores part of it.

use harness::registry_index::{RegistryEndpoints, RegistryIndex};
use tiny_http::{Header, Response, Server, StatusCode};

/// Mirrors the response limit in registry_index.rs.
const LIMIT: usize = 8 * 1024 * 1024;

/// Serve fixed responses by URL path until the test process ends.
fn serve(routes: Vec<(&'static str, String, &'static str)>) -> String {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let routes: Vec<(&'static str, String, &'static str)> = routes
        .into_iter()
        .map(|(path, body, kind)| (path, body.replace("{BASE}", &base), kind))
        .collect();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let url = request.url().to_string();
            let path = url.split('?').next().unwrap_or("").to_string();
            let found = routes.iter().find(|(route, _, _)| *route == path);
            let response = match found {
                Some((_, body, kind)) => Response::from_string(body.clone())
                    .with_header(Header::from_bytes("Content-Type", *kind).unwrap()),
                None => Response::from_string("not found").with_status_code(StatusCode(404)),
            };
            if request.respond(response).is_err() {
                break;
            }
        }
    });
    base
}

fn endpoints(base: &str) -> RegistryEndpoints {
    RegistryEndpoints {
        skills_site: base.to_string(),
        github_raw: base.to_string(),
        mcp_registry: base.to_string(),
        mcp_market: base.to_string(),
    }
}

#[test]
fn oversized_sitemap_is_refused_with_a_clear_limit() {
    let big = "x".repeat(LIMIT + 1);
    let base = serve(vec![("/sitemap.xml", big, "application/xml")]);
    let index = RegistryIndex::open_in_memory(endpoints(&base)).unwrap();
    let report = index.sync_skills(0, 1);
    let error = report
        .error
        .expect("an oversized sitemap must fail the sync");
    assert!(
        error.contains("limit"),
        "error must name the limit: {error}"
    );
    assert_eq!(report.stored, 0, "an oversized read stores nothing");
    assert!(index.search("", None, None, 10, 0).unwrap().is_empty());
}

#[test]
fn failed_tail_map_stores_no_earlier_maps() {
    let big = "x".repeat(LIMIT + 1);
    let base = serve(vec![
        (
            "/sitemap.xml",
            "<sitemapindex><sitemap><loc>{BASE}/sitemap-skills-1.xml</loc></sitemap><sitemap><loc>{BASE}/sitemap-skills-2.xml</loc></sitemap></sitemapindex>".to_string(),
            "application/xml",
        ),
        (
            "/sitemap-skills-1.xml",
            "<urlset><url><loc>{BASE}/acme/tools/release-check</loc></url></urlset>".to_string(),
            "application/xml",
        ),
        ("/sitemap-skills-2.xml", big, "application/xml"),
    ]);
    let index = RegistryIndex::open_in_memory(endpoints(&base)).unwrap();
    let report = index.sync_skills(0, 4);
    assert!(report.error.is_some(), "the oversized tail map must fail");
    assert_eq!(report.stored, 0, "a failed sync leaves no partial install");
    assert!(index.search("", None, None, 10, 0).unwrap().is_empty());
}
