//! Cached prices in USD per million tokens or per provider capability call.

use crate::provider_config::{ProviderConfig, ProviderKind, ProviderProtocol};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::oneshot;
use url::{Host, Url};

/// Standard API comparison for Codex models with an exact API catalogue
/// entry. Historical rows identify a saved provider, not its old URL.
pub(crate) struct CodexComparison<'a> {
    providers: BTreeSet<&'a str>,
    prices: BTreeMap<String, Price>,
}

pub(crate) struct CodexUsage<'a> {
    pub id: &'a str,
    pub attempt_id: &'a str,
    pub provider_id: Option<&'a str>,
    pub model_id: Option<&'a str>,
    pub requests: u64,
    pub errors: u64,
    pub estimated: bool,
}

impl CodexComparison<'_> {
    pub(crate) fn cost(
        &self,
        sample: &crate::usage::UsageSample,
        usage: CodexUsage<'_>,
    ) -> Option<f64> {
        if !usage
            .provider_id
            .is_some_and(|id| self.providers.contains(id))
            || sample.cost.is_some()
            || usage.estimated
            || usage.errors != 0
            || usage.requests != 1
        {
            return None;
        }
        let cached = sample
            .cache_read_tokens
            .checked_add(sample.cache_write_tokens)?;
        // Per-request rows store uncached input. Old chat attempts stored the
        // gross prompt count. Multi-request rows cannot select a prompt tier.
        let input = if !usage.id.starts_with("request-") && usage.attempt_id.starts_with("chat-") {
            sample.input_tokens.checked_sub(cached)?
        } else {
            sample.input_tokens
        };
        let prompt = input.checked_add(cached)?;
        if prompt == 0 {
            return None;
        }
        let rates = self.prices.get(usage.model_id?)?.rates(prompt);
        let charge = |tokens, rate: Option<f64>| {
            if tokens == 0 {
                Some(0.0)
            } else {
                Some((tokens as f64 / 1_000_000.0) * rate?)
            }
        };
        let cost = charge(input, Some(rates.input))?
            + charge(sample.output_tokens, Some(rates.output))?
            + charge(sample.cache_read_tokens, rates.cache_read)?
            + charge(sample.cache_write_tokens, rates.cache_write)?;
        cost.is_finite().then_some(cost)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Rates {
    pub input: f64,
    pub output: f64,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
    pub reasoning: Option<f64>,
    /// For a `capability:<key>` entry: USD per search or per image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_call: Option<f64>,
}

impl Rates {
    fn valid(&self) -> bool {
        [
            Some(self.input),
            Some(self.output),
            self.cache_read,
            self.cache_write,
            self.reasoning,
            self.per_call,
        ]
        .into_iter()
        .flatten()
        .all(|v| v.is_finite() && v >= 0.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceOverride {
    pub provider_id: String,
    pub model_id: String,
    #[serde(flatten)]
    pub rates: Rates,
    #[serde(default)]
    pub free: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Limit {
    context: Option<u64>,
    output: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Tier {
    #[serde(rename = "type")]
    kind: String,
    size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TierPrice {
    #[serde(flatten)]
    rates: Rates,
    tier: Tier,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Price {
    #[serde(flatten)]
    rates: Rates,
    #[serde(default)]
    free: bool,
    context_over_200k: Option<Rates>,
    #[serde(default)]
    tiers: Vec<TierPrice>,
    #[serde(default)]
    limit: Option<Limit>,
}

impl Price {
    fn standard_api_comparison(&self) -> Option<Self> {
        let valid = |rates: &Rates| {
            rates.valid()
                && rates.input > 0.0
                && rates.output > 0.0
                && rates.reasoning.is_none()
                && rates.per_call.is_none()
        };
        let mut thresholds = BTreeSet::new();
        if self.free
            || !valid(&self.rates)
            || self.tiers.iter().any(|t| {
                t.tier.kind != "context"
                    || t.tier.size == 0
                    || !thresholds.insert(t.tier.size)
                    || !valid(&t.rates)
            })
        {
            return None;
        }
        // The OpenAI catalogue can duplicate a documented context tier in
        // the older >200K field. Use the explicit threshold (for example
        // 272K for GPT-6.2 Sol). Reject an uncorroborated legacy tariff.
        if let Some(legacy) = &self.context_over_200k {
            if !matches!(self.tiers.as_slice(), [tier] if tier.rates == *legacy) {
                return None;
            }
        }
        let mut price = self.clone();
        price.context_over_200k = None;
        Some(price)
    }

    pub fn rates(&self, prompt_tokens: u64) -> Rates {
        if self.free {
            return Rates::default();
        }
        let large = self
            .context_over_200k
            .as_ref()
            .filter(|_| prompt_tokens > 200_000);
        let tier = self
            .tiers
            .iter()
            .filter(|t| t.tier.kind == "context" && prompt_tokens > t.tier.size)
            .max_by_key(|t| t.tier.size);
        match (large, tier) {
            (Some(rates), None) => rates.clone(),
            (Some(rates), Some(tier)) if tier.tier.size < 200_000 => rates.clone(),
            (_, Some(tier)) => tier.rates.clone(),
            _ => self.rates.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Match {
    pub price: Option<Price>,
    pub source: String,
    pub priced: bool,
}

#[derive(Debug, Deserialize)]
struct CatalogModel {
    cost: Option<Price>,
    limit: Option<Limit>,
    modalities: Option<CatalogModalities>,
}

#[derive(Debug, Deserialize)]
struct CatalogModalities {
    input: Option<Vec<String>>,
    output: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct CatalogProvider {
    api: Option<String>,
    models: BTreeMap<String, CatalogModel>,
}

#[derive(Debug, Default)]
struct PriceBook {
    providers: BTreeMap<String, BTreeMap<String, Price>>,
    chat_models: BTreeMap<String, Vec<String>>,
    hosts: BTreeMap<String, Vec<String>>,
    models_known: usize,
}

impl PriceBook {
    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let raw: BTreeMap<String, CatalogProvider> =
            serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if raw.is_empty() {
            return Err("empty models.dev catalog".into());
        }
        let mut result = Self::default();
        for (id, provider) in raw {
            if let Some(host) = provider.api.as_deref().and_then(endpoint_host) {
                result.hosts.entry(host).or_default().push(id.clone());
            }
            result.models_known += provider
                .models
                .keys()
                .filter(|id| !id.starts_with("capability:"))
                .count();
            let chat = provider
                .models
                .iter()
                .filter(|(id, model)| {
                    !id.trim().is_empty()
                        && !id.starts_with("capability:")
                        && !id.contains(char::is_control)
                        && model.modalities.as_ref().is_none_or(|m| {
                            [&m.input, &m.output].into_iter().all(|modalities| {
                                modalities.as_ref().is_none_or(|modalities| {
                                    modalities.iter().any(|kind| kind == "text")
                                })
                            })
                        })
                })
                .map(|(id, _)| id.clone())
                .collect();
            result.chat_models.insert(id.clone(), chat);
            let models = provider
                .models
                .into_iter()
                .filter_map(|(id, model)| {
                    let mut price = model.cost?;
                    price.limit = model.limit;
                    Some((id, price))
                })
                .collect();
            result.providers.insert(id, models);
        }
        Ok(result)
    }

    fn find(&self, provider: &ProviderConfig, model: &str) -> Option<(String, Price)> {
        let find = |id: &str| {
            let models = self.providers.get(id)?;
            let (key, price) = models.get_key_value(model).or_else(|| {
                models
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(model))
            })?;
            Some((format!("models.dev:{id}/{key}"), price.clone()))
        };
        if provider.kind == ProviderKind::Local
            || provider.endpoint.as_deref().is_some_and(private_endpoint)
        {
            return None;
        }
        if let Some(id) = provider.models_dev_provider.as_deref() {
            return find(id);
        }
        let host = endpoint_host(provider.endpoint.as_deref()?)?;
        let primary = match (host.as_str(), provider.protocol) {
            ("api.openai.com", ProviderProtocol::OpenAI) => Some("openai"),
            ("api.anthropic.com", ProviderProtocol::Anthropic) => Some("anthropic"),
            ("generativelanguage.googleapis.com", ProviderProtocol::Gemini) => Some("google"),
            ("openrouter.ai", ProviderProtocol::OpenAI) => Some("openrouter"),
            _ => None,
        };
        primary
            .and_then(find)
            .or_else(|| self.hosts.get(&host)?.iter().find_map(|id| find(id)))
    }
}

fn private_endpoint(endpoint: &str) -> bool {
    match Url::parse(endpoint).ok().as_ref().and_then(Url::host) {
        Some(Host::Domain(host)) => {
            let host = host.trim_end_matches('.');
            host == "localhost" || host.ends_with(".localhost")
        }
        Some(Host::Ipv4(ip)) => {
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || (ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]))
        }
        Some(Host::Ipv6(ip)) => {
            ip.is_unique_local()
                || ip.is_loopback()
                || ip.is_unicast_link_local()
                || ip.is_unspecified()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|ip| ip.is_private() || ip.is_loopback() || ip.is_link_local())
        }
        None => false,
    }
}

fn endpoint_host(endpoint: &str) -> Option<String> {
    // IP literals and localhost never participate in automatic catalog
    // matching. Known catalog entries use public DNS names.
    match Url::parse(endpoint).ok()?.host()? {
        Host::Domain(host) if host != "localhost" && !host.ends_with(".localhost") => {
            Some(host.trim_end_matches('.').to_string())
        }
        _ => None,
    }
}

#[derive(Default)]
struct Cached {
    book: PriceBook,
    fetched_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
}

#[derive(Serialize)]
pub struct Status {
    pub fetched_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub providers_known: usize,
    pub models_known: usize,
}

pub struct Pricing {
    path: PathBuf,
    url: Option<String>,
    cached: Arc<RwLock<Cached>>,
    refresh: Mutex<Refresh>,
    overrides: Mutex<Connection>,
}

#[derive(Default)]
struct Refresh {
    stopped: bool,
    worker: Option<(oneshot::Sender<()>, JoinHandle<()>)>,
}

impl Pricing {
    pub fn open(dir: &Path) -> Result<Arc<Self>, String> {
        let url = std::env::var("ENTROPY_MODELS_DEV_URL")
            .unwrap_or_else(|_| "https://models.dev/api.json".to_string());
        Self::open_with_url(dir, url)
    }

    pub fn open_with_url(dir: &Path, url: String) -> Result<Arc<Self>, String> {
        Self::open_inner(dir, Some(url))
    }

    pub(crate) fn open_offline(dir: &Path) -> Result<Arc<Self>, String> {
        Self::open_inner(dir, None)
    }

    fn open_inner(dir: &Path, url: Option<String>) -> Result<Arc<Self>, String> {
        let path = dir.join("models-dev.json");
        let mut cached = Cached::default();
        match std::fs::read(&path) {
            Ok(bytes) => match PriceBook::parse(&bytes) {
                Ok(book) => {
                    cached.book = book;
                    cached.fetched_at = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .map(Into::into);
                }
                Err(err) => cached.last_error = Some(err),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => cached.last_error = Some(err.to_string()),
        }
        let overrides = Connection::open(dir.join("pricing.db")).map_err(|e| e.to_string())?;
        let mut overrides = overrides;
        overrides
            .busy_timeout(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        let tx = overrides
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS price_overrides (
                provider_id TEXT NOT NULL, model_id TEXT NOT NULL, input REAL NOT NULL,
                output REAL NOT NULL, cache_read REAL, cache_write REAL, reasoning REAL,
                free INTEGER NOT NULL DEFAULT 0, per_call REAL, PRIMARY KEY (provider_id, model_id)
             );",
        )
        .map_err(|e| e.to_string())?;
        let has_per_call: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('price_overrides') WHERE name='per_call')",
                [],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !has_per_call {
            tx.execute("ALTER TABLE price_overrides ADD COLUMN per_call REAL", [])
                .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(Arc::new(Self {
            path,
            url,
            cached: Arc::new(RwLock::new(cached)),
            refresh: Mutex::new(Refresh::default()),
            overrides: Mutex::new(overrides),
        }))
    }

    pub fn status(&self) -> Status {
        let cached = self.cached.read().unwrap_or_else(|err| err.into_inner());
        Status {
            fetched_at: cached.fetched_at,
            last_error: cached.last_error.clone(),
            providers_known: cached.book.providers.len(),
            models_known: cached.book.models_known,
        }
    }

    /// Read the exact provider entry from the existing cache, including
    /// models without advertised prices. Never starts a network refresh.
    pub(crate) fn cached_chat_models(&self, provider: &str) -> Vec<String> {
        self.cached
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .book
            .chat_models
            .get(provider)
            .cloned()
            .unwrap_or_default()
    }

    pub fn refresh_if_stale(&self) {
        if self
            .status()
            .fetched_at
            .is_none_or(|at| Utc::now() - at >= chrono::Duration::hours(24))
        {
            let _ = self.refresh();
        }
    }

    /// Start a single background refresh. Readers keep the last good index.
    pub fn refresh(&self) -> Result<bool, String> {
        let url = self
            .url
            .clone()
            .ok_or("Pricing refresh is disabled for this controller.")?;
        let mut refresh = self.refresh.lock().unwrap_or_else(|err| err.into_inner());
        if refresh.stopped {
            return Err("Pricing refresh has shut down.".into());
        }
        if refresh
            .worker
            .as_ref()
            .is_some_and(|(_, job)| !job.is_finished())
        {
            return Ok(false);
        }
        if let Some((_, job)) = refresh.worker.take() {
            let _ = job.join();
        }
        let (cancel, stopped) = oneshot::channel();
        let path = self.path.clone();
        let cached = self.cached.clone();
        let job = std::thread::Builder::new()
            .name("models-dev-refresh".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| err.to_string())
                    .and_then(|runtime| {
                        use futures_util::future::{select, Either};
                        runtime.block_on(async {
                            match select(stopped, Box::pin(Self::download(&url))).await {
                                Either::Left(_) => Ok(None),
                                Either::Right((result, _)) => result.map(Some),
                            }
                        })
                    });
                let result = match result {
                    Ok(None) => return,
                    Ok(Some(bytes)) => Self::save(&path, &bytes),
                    Err(err) => Err(err),
                };
                let mut cached = cached.write().unwrap_or_else(|err| err.into_inner());
                match result {
                    Ok(book) => {
                        *cached = Cached {
                            book,
                            fetched_at: Some(Utc::now()),
                            last_error: None,
                        };
                    }
                    Err(err) => cached.last_error = Some(err),
                }
            })
            .map_err(|err| err.to_string())?;
        refresh.worker = Some((cancel, job));
        Ok(true)
    }

    /// Stop accepting refreshes and join any active worker before returning.
    pub fn shutdown(&self) {
        let mut refresh = self.refresh.lock().unwrap_or_else(|err| err.into_inner());
        refresh.stopped = true;
        if let Some((cancel, job)) = refresh.worker.take() {
            let _ = cancel.send(());
            let _ = job.join();
        }
    }

    async fn download(url: &str) -> Result<Vec<u8>, String> {
        const MAX_BYTES: usize = 32 * 1024 * 1024;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| e.without_url().to_string())?;
        let mut response = client
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| e.without_url().to_string())?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| e.without_url().to_string())?
        {
            if chunk.len() > MAX_BYTES - bytes.len() {
                return Err("models.dev catalog exceeds 32 MiB".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    fn save(path: &Path, bytes: &[u8]) -> Result<PriceBook, String> {
        let book = PriceBook::parse(bytes)?;
        let scratch = path.with_extension(format!("{}.new", uuid::Uuid::new_v4()));
        let write = std::fs::write(&scratch, bytes).and_then(|()| std::fs::rename(&scratch, path));
        if let Err(err) = write {
            let _ = std::fs::remove_file(scratch);
            return Err(err.to_string());
        }
        Ok(book)
    }

    pub fn overrides(&self) -> Result<Vec<PriceOverride>, String> {
        let conn = self.overrides.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn.prepare(
            "SELECT provider_id, model_id, input, output, cache_read, cache_write, reasoning, free, per_call
             FROM price_overrides ORDER BY provider_id, model_id"
        ).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(PriceOverride {
                    provider_id: row.get(0)?,
                    model_id: row.get(1)?,
                    rates: Rates {
                        input: row.get(2)?,
                        output: row.get(3)?,
                        cache_read: row.get(4)?,
                        cache_write: row.get(5)?,
                        reasoning: row.get(6)?,
                        per_call: row.get(8)?,
                    },
                    free: row.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
    }

    pub fn set_override(&self, price: &PriceOverride) -> Result<(), String> {
        if price.provider_id.trim().is_empty()
            || price.model_id.trim().is_empty()
            || !price.rates.valid()
        {
            return Err("provider_id, model_id and nonnegative finite rates required".into());
        }
        if price.model_id.starts_with("capability:")
            && !price.free
            && price.rates.per_call.is_none()
        {
            return Err("Set per_call for a provider capability, or mark it free.".into());
        }
        if !price.model_id.starts_with("capability:") && price.rates.per_call.is_some() {
            return Err("per_call applies only to provider capabilities.".into());
        }
        let rates = &price.rates;
        self.overrides.lock().map_err(|e| e.to_string())?.execute(
            "INSERT INTO price_overrides (provider_id, model_id, input, output, cache_read, cache_write, reasoning, free, per_call)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(provider_id, model_id) DO UPDATE SET input=excluded.input, output=excluded.output,
             cache_read=excluded.cache_read, cache_write=excluded.cache_write, reasoning=excluded.reasoning,
             free=excluded.free, per_call=excluded.per_call",
            params![price.provider_id, price.model_id, rates.input, rates.output, rates.cache_read,
                    rates.cache_write, rates.reasoning, price.free, rates.per_call],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(crate) fn per_call(price: &Price) -> Option<f64> {
        if price.free {
            Some(0.0)
        } else {
            price.rates.per_call.filter(|v| v.is_finite() && *v >= 0.0)
        }
    }

    pub fn delete_override(&self, provider: &str, model: &str) -> Result<bool, String> {
        self.overrides
            .lock()
            .map_err(|e| e.to_string())?
            .execute(
                "DELETE FROM price_overrides WHERE provider_id=?1 AND model_id=?2",
                params![provider, model],
            )
            .map(|n| n != 0)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn codex_comparison<'a>(
        &self,
        providers: &'a [ProviderConfig],
    ) -> Option<CodexComparison<'a>> {
        let endpoint = crate::provider_presets::get("codex")?.base_url;
        let providers: BTreeSet<_> = providers
            .iter()
            .filter(|p| {
                p.kind == ProviderKind::Hosted
                    && p.protocol == ProviderProtocol::OpenAI
                    && p.auth.oauth_preset() == Some("codex")
                    && p.endpoint.as_deref() == Some(endpoint)
            })
            .map(|p| p.id.as_str())
            .collect();
        if providers.is_empty() {
            return None;
        }
        let cached = self.cached.read().unwrap_or_else(|err| err.into_inner());
        let chat_models = cached.book.chat_models.get("openai")?;
        let prices: BTreeMap<_, _> = cached
            .book
            .providers
            .get("openai")?
            .iter()
            .filter(|(model, _)| chat_models.binary_search(model).is_ok())
            .filter_map(|(model, price)| Some((model.clone(), price.standard_api_comparison()?)))
            .collect();
        (!prices.is_empty()).then_some(CodexComparison { providers, prices })
    }

    /// The output limit that the catalog gives for the provider's model.
    pub(crate) fn output_limit(&self, provider: &ProviderConfig) -> Option<u64> {
        let cached = self.cached.read().unwrap_or_else(|err| err.into_inner());
        let (_, price) = cached.book.find(provider, &provider.model)?;
        price.limit?.output.filter(|limit| *limit > 0)
    }

    pub fn lookup(
        &self,
        overrides: &[PriceOverride],
        provider_id: &str,
        provider: Option<&ProviderConfig>,
        model: &str,
    ) -> Match {
        let valid =
            |price: &Price| !model.starts_with("capability:") || Self::per_call(price).is_some();
        let unknown = || Match {
            price: None,
            source: "unknown".into(),
            priced: false,
        };
        let override_ = overrides
            .iter()
            .find(|p| p.provider_id == provider_id && p.model_id == model);
        if let Some(p) = override_ {
            let price = Price {
                rates: p.rates.clone(),
                free: p.free,
                context_over_200k: None,
                tiers: vec![],
                limit: None,
            };
            if !valid(&price) {
                return unknown();
            }
            return Match {
                price: Some(price),
                source: "override".into(),
                priced: true,
            };
        }
        let cached = self.cached.read().unwrap_or_else(|err| err.into_inner());
        match provider.and_then(|provider| cached.book.find(provider, model)) {
            Some((source, price)) if valid(&price) => Match {
                price: Some(price),
                source,
                priced: true,
            },
            _ => unknown(),
        }
    }
}

impl Drop for Pricing {
    fn drop(&mut self) {
        self.shutdown();
    }
}
