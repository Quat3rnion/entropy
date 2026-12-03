// External fixtures use a dedicated database per test. The root account is
// for fixture setup and cleanup; the controller receives a database account.
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

pub struct Fixture {
    client: reqwest::blocking::Client,
    sql_url: String,
    root: String,
    password: String,
    namespace: String,
}

impl Fixture {
    #[allow(dead_code)]
    pub fn for_stats(path: &Path) -> Option<Self> {
        if std::env::var("ENTROPY_TEST_STATS_EXTERNAL").as_deref() != Ok("1") {
            return None;
        }
        Some(Self::prepare(path).expect("set ENTROPY_TEST_SURREAL_URL for external stats tests"))
    }

    pub fn prepare(path: &Path) -> Option<Self> {
        let required = std::env::var("ENTROPY_REQUIRE_SURREAL").as_deref() == Ok("1");
        let Ok(url) = std::env::var("ENTROPY_TEST_SURREAL_URL") else {
            assert!(
                !required,
                "ENTROPY_REQUIRE_SURREAL=1 but ENTROPY_TEST_SURREAL_URL is missing"
            );
            eprintln!("External SurrealDB not run: set ENTROPY_TEST_SURREAL_URL and test root credentials.");
            return None;
        };
        let root =
            std::env::var("ENTROPY_TEST_SURREAL_USER").expect("set ENTROPY_TEST_SURREAL_USER");
        let password = std::env::var("ENTROPY_TEST_SURREAL_PASSWORD")
            .expect("set ENTROPY_TEST_SURREAL_PASSWORD");
        let namespace = format!("m105_{}", uuid::Uuid::new_v4().simple());
        let account_password = uuid::Uuid::new_v4().simple().to_string();
        let mut sql_url = url::Url::parse(&url).expect("test SurrealDB URL");
        let scheme = if matches!(sql_url.scheme(), "wss" | "https") {
            "https"
        } else {
            "http"
        };
        sql_url.set_scheme(scheme).unwrap();
        sql_url.set_path("/sql");
        let fixture = Self {
            client: reqwest::blocking::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
            sql_url: sql_url.to_string(),
            root,
            password,
            namespace,
        };
        fixture
            .run(&format!(
                "DEFINE NAMESPACE {}; USE NS {}; DEFINE DATABASE entropy; USE DB entropy;
             DEFINE USER entropy ON DATABASE PASSWORD '{}' ROLES OWNER;",
                fixture.namespace, fixture.namespace, account_password,
            ))
            .unwrap();
        harness::storage::configure(
            path,
            "surreal-external",
            &[
                url,
                fixture.namespace.clone(),
                "entropy".into(),
                "every".into(),
            ],
        )
        .unwrap();
        harness::storage::save_credentials(path, "entropy", &account_password).unwrap();
        Some(fixture)
    }

    #[allow(dead_code)]
    pub fn export(&self) -> String {
        let mut url = url::Url::parse(&self.sql_url).unwrap();
        url.set_path("/export");
        self.client
            .get(url)
            .header("Surreal-NS", &self.namespace)
            .header("Surreal-DB", "entropy")
            .basic_auth(&self.root, Some(&self.password))
            .send()
            .and_then(|response| response.error_for_status())
            .and_then(|response| response.text())
            .expect("export the external test database")
    }

    fn run(&self, query: &str) -> Result<(), String> {
        let rows: Vec<Value> = self
            .client
            .post(&self.sql_url)
            .basic_auth(&self.root, Some(&self.password))
            .header("Accept", "application/json")
            .body(query.to_owned())
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json())
            .map_err(|e| e.to_string())?;
        if let Some(failure) = rows.into_iter().find(|row| row["status"] != "OK") {
            return Err(format!(
                "SurrealDB fixture query failed: {}",
                failure["result"]
            ));
        }
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = self.run(&format!("REMOVE NAMESPACE IF EXISTS {};", self.namespace)) {
            eprintln!("SurrealDB test cleanup: {error}");
        }
    }
}
