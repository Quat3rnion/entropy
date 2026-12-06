//! Read-time aggregation over durable usage records and current prices.

use crate::controller::Controller;
use crate::pricing;
use crate::usage::{StatsRecord, ToolCount};
use chrono::{DateTime, Datelike, Days, Duration, NaiveDate, SecondsFormat, Timelike, Utc};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum Bucket {
    Hour,
    Day,
    Week,
}

impl Bucket {
    fn floor(self, t: DateTime<Utc>) -> DateTime<Utc> {
        let date = t.date_naive();
        match self {
            Self::Hour => date.and_hms_opt(t.hour(), 0, 0).unwrap(),
            Self::Day => date.and_hms_opt(0, 0, 0).unwrap(),
            Self::Week => (date - Days::new(t.weekday().num_days_from_monday().into()))
                .and_hms_opt(0, 0, 0)
                .unwrap(),
        }
        .and_utc()
    }

    fn step(self) -> Duration {
        match self {
            Self::Hour => Duration::hours(1),
            Self::Day => Duration::days(1),
            Self::Week => Duration::weeks(1),
        }
    }
}

#[derive(Serialize)]
struct Range {
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    bucket: Bucket,
}

fn date(value: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(value)
        .map(|t| t.with_timezone(&Utc))
        .or_else(|_| {
            NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .map(|t| t.and_hms_opt(0, 0, 0).unwrap().and_utc())
        })
        .ok()
        .filter(|t| (1..9999).contains(&t.year()))
        .ok_or_else(|| format!("invalid date: {value}"))
}

fn ratio(numerator: u64, denominator: u64) -> Option<f64> {
    (denominator > 0).then(|| numerator as f64 / denominator as f64)
}

#[derive(Default, Clone, Copy, Serialize)]
struct Cost {
    input: Option<f64>,
    output: Option<f64>,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
    reasoning: Option<f64>,
    total: Option<f64>,
}

impl Cost {
    fn zero() -> Self {
        Self {
            input: Some(0.0),
            output: Some(0.0),
            cache_read: Some(0.0),
            cache_write: Some(0.0),
            reasoning: Some(0.0),
            total: Some(0.0),
        }
    }

    fn add(&mut self, other: &Self) {
        fn sum(a: Option<f64>, b: Option<f64>) -> Option<f64> {
            match (a, b) {
                (Some(a), Some(b)) => Some(a + b),
                _ => a.or(b),
            }
        }
        self.input = sum(self.input, other.input);
        self.output = sum(self.output, other.output);
        self.cache_read = sum(self.cache_read, other.cache_read);
        self.cache_write = sum(self.cache_write, other.cache_write);
        self.reasoning = sum(self.reasoning, other.reasoning);
        self.total = sum(self.total, other.total);
    }
}

fn price_record<'a>(
    row: &StatsRecord,
    input_tokens: u64,
    price: &'a pricing::Match,
) -> (Cost, &'a str, Option<f64>) {
    let s = &row.usage.sample;
    if crate::spending::is_capability_request(&row.usage.id) {
        let total = (row.details.errors == 0)
            .then(|| price.price.as_ref().and_then(pricing::Pricing::per_call))
            .flatten();
        return (
            Cost {
                total,
                ..Cost::default()
            },
            if total.is_some() {
                &price.source
            } else {
                "unknown"
            },
            None,
        );
    }
    let Some(price_spec) = &price.price else {
        return match s.cost {
            Some(reported) => (
                Cost {
                    total: Some(reported),
                    ..Cost::default()
                },
                "reported",
                None,
            ),
            None => (Cost::default(), "unknown", None),
        };
    };
    let rates = price_spec.rates(
        input_tokens
            .saturating_add(s.cache_read_tokens)
            .saturating_add(s.cache_write_tokens),
    );
    // A provider can fail, or omit usage on a successful response. A known
    // tariff does not make an unmeasured request free.
    if s.cost.is_none() && row.usage.id.starts_with("request-") {
        let no_tokens = s.input_tokens == 0
            && s.output_tokens == 0
            && s.cache_read_tokens == 0
            && s.cache_write_tokens == 0;
        if row.details.errors > 0
            || (no_tokens
                && [
                    Some(rates.input),
                    Some(rates.output),
                    rates.cache_read,
                    rates.cache_write,
                    rates.reasoning,
                ]
                .into_iter()
                .flatten()
                .any(|r| r != 0.0))
        {
            return (Cost::default(), "unknown", None);
        }
    }
    let charge = |tokens: u64, price: f64| (tokens as f64 / 1_000_000.0) * price;
    let read_rate = rates.cache_read.unwrap_or(rates.input);
    let write_rate = rates.cache_write.unwrap_or(rates.input);
    let separate_reason = rates.reasoning.is_some();
    let reasoning_tokens = row.details.reasoning_tokens.min(s.output_tokens);
    let output_tokens = if separate_reason {
        s.output_tokens - reasoning_tokens
    } else {
        s.output_tokens
    };
    let savings = Some(charge(s.cache_read_tokens, rates.input - read_rate));
    if let Some(reported) = s.cost {
        return (
            Cost {
                total: Some(reported),
                ..Cost::default()
            },
            "reported",
            savings,
        );
    }
    let input = charge(input_tokens, rates.input);
    let output = charge(output_tokens, rates.output);
    let cache_read = charge(s.cache_read_tokens, read_rate);
    let cache_write = charge(s.cache_write_tokens, write_rate);
    let reasoning = charge(reasoning_tokens, rates.reasoning.unwrap_or(0.0));
    (
        Cost {
            input: Some(input),
            output: Some(output),
            cache_read: Some(cache_read),
            cache_write: Some(cache_write),
            reasoning: Some(reasoning),
            total: Some(input + output + cache_read + cache_write + reasoning),
        },
        &price.source,
        savings,
    )
}

fn priced_input(
    row: &StatsRecord,
    provider: Option<&crate::provider_config::ProviderConfig>,
) -> u64 {
    let u = &row.usage;
    // Before M60 chat-* attempts stored OpenAI's gross prompt count.
    if u.attempt_id.starts_with("chat-")
        && provider.is_some_and(|p| p.protocol == crate::provider_config::ProviderProtocol::OpenAI)
    {
        u.sample
            .input_tokens
            .saturating_sub(u.sample.cache_read_tokens)
    } else {
        u.sample.input_tokens
    }
}

pub(crate) fn spending_cost(
    row: &StatsRecord,
    price: &pricing::Match,
    provider: Option<&crate::provider_config::ProviderConfig>,
) -> Option<f64> {
    let s = &row.usage.sample;
    if !row.usage.id.starts_with("request-")
        && !crate::spending::is_capability_request(&row.usage.id)
        && s.cost.is_none()
        && s.input_tokens == 0
        && s.output_tokens == 0
        && s.cache_read_tokens == 0
        && s.cache_write_tokens == 0
    {
        let rates = price.price.as_ref()?.rates(0);
        if [
            Some(rates.input),
            Some(rates.output),
            rates.cache_read,
            rates.cache_write,
            rates.reasoning,
        ]
        .into_iter()
        .flatten()
        .any(|r| r != 0.0)
        {
            return None;
        }
        // A failed or unfinished request has no measured cost even if the
        // normal token tariff is zero.
        return (row.details.errors == 0).then_some(0.0);
    }
    price_record(row, priced_input(row, provider), price)
        .0
        .total
        .filter(|cost| cost.is_finite() && *cost >= 0.0)
}

#[derive(Default)]
struct Counts {
    rows: usize,
    requests: u64,
    errors: u64,
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_write: u64,
    cost: Cost,
    api_equivalent_cost: Option<f64>,
    priced: u64,
    tool_calls: u64,
    tool_errors: u64,
    latency: u64,
    timed_output: u64,
    timed_requests: u64,
    ttft: u64,
    ttft_count: u64,
    savings: Option<f64>,
}

impl Counts {
    fn add_comparison(&mut self, cost: Option<f64>) {
        if let Some(cost) = cost {
            self.api_equivalent_cost = Some(self.api_equivalent_cost.unwrap_or(0.0) + cost);
        }
    }

    fn add(&mut self, row: &StatsRecord, input_tokens: u64, cost: &Cost, savings: Option<f64>) {
        let d = &row.details;
        let s = &row.usage.sample;
        self.rows += 1;
        self.requests += d.requests;
        self.errors += d.errors;
        self.input += input_tokens;
        self.output += s.output_tokens;
        self.reasoning += d.reasoning_tokens;
        self.cache_read += s.cache_read_tokens;
        self.cache_write += s.cache_write_tokens;
        self.cost.add(cost);
        if cost.total.is_some() {
            self.priced += d.requests;
        }
        self.tool_calls += d.tool_calls;
        self.tool_errors += d.tool_errors;
        if s.latency_ms > 0 {
            self.latency += s.latency_ms;
            self.timed_requests += d.requests;
            self.timed_output += s.output_tokens;
        }
        if let Some(ttft) = d.ttft_ms {
            self.ttft += ttft;
            self.ttft_count += 1;
        }
        if let Some(savings) = savings {
            self.savings = Some(self.savings.unwrap_or(0.0) + savings);
        }
    }

    fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    fn total(&self) -> Option<f64> {
        self.cost().total
    }

    fn cost(&self) -> Cost {
        if self.rows == 0 {
            Cost::zero()
        } else {
            self.cost
        }
    }

    fn avg_latency(&self) -> Option<f64> {
        ratio(self.latency, self.timed_requests)
    }

    fn avg_ttft(&self) -> Option<f64> {
        ratio(self.ttft, self.ttft_count)
    }

    fn tps(&self) -> Option<f64> {
        ratio(self.timed_output, self.latency).map(|v| v * 1000.0)
    }

    fn series(&self, t: &str) -> Value {
        json!({"t": t, "requests": self.requests, "errors": self.errors,
               "input": self.input, "output": self.output, "reasoning": self.reasoning,
               "cache_read": self.cache_read, "cache_write": self.cache_write,
               "cost": self.total(), "unpriced": self.requests - self.priced,
               "api_equivalent_cost": self.api_equivalent_cost})
    }
}

#[derive(Default)]
struct ProjectCounts<'a> {
    counts: Counts,
    cards: BTreeSet<&'a str>,
    sessions: BTreeSet<&'a str>,
}

#[derive(Default)]
struct ModelCounts {
    counts: Counts,
    label: String,
    price_source: String,
}

fn rank(source: &str) -> u8 {
    match source {
        "reported" => 3,
        "override" => 2,
        "unknown" | "" => 0,
        _ => 1,
    }
}

fn iso(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub(crate) fn report(
    controller: &Controller,
    param: impl Fn(&str) -> Option<String>,
) -> Result<Value, String> {
    let all = match param("range").as_deref() {
        Some("all") => true,
        None => false,
        _ => return Err("range must be all or omitted".into()),
    };
    let from_param = param("from").as_deref().map(date).transpose()?;
    let to = param("to")
        .as_deref()
        .map(date)
        .transpose()?
        .unwrap_or_else(Utc::now);
    let from = from_param.or_else(|| (!all).then(|| to - Duration::days(30)));
    if from.is_some_and(|from| from > to || (!all && to - from > Duration::days(400))) {
        return Err("from must be <= to; range cannot exceed 400 days unless range=all".into());
    }
    let kind = param("kind");
    if kind
        .as_deref()
        .is_some_and(|v| !matches!(v, "chat" | "card" | "schedule" | "subagent"))
    {
        return Err("kind must be chat, card, schedule or subagent".into());
    }
    let requested_bucket = match param("bucket").as_deref() {
        Some("hour") => Some(Bucket::Hour),
        Some("day") => Some(Bucket::Day),
        Some("week") => Some(Bucket::Week),
        None => None,
        _ => return Err("bucket must be hour, day or week".into()),
    };
    let project = param("project").filter(|id| id != "all");
    let provider = param("provider");
    let model = param("model");
    let phase = match param("phase").as_deref() {
        Some("planner") => Some(crate::model_routing::RunPhase::Planner),
        Some("editor") => Some(crate::model_routing::RunPhase::Editor),
        None => None,
        _ => return Err("phase must be planner or editor".into()),
    };
    if [&project, &provider, &model]
        .into_iter()
        .any(|v| v.as_ref().is_some_and(|s| s.trim().is_empty()))
    {
        return Err("empty project, provider or model filter".into());
    }
    let rows = controller.usage.stats_records(
        project.as_deref(),
        provider.as_deref(),
        model.as_deref(),
        kind.as_deref(),
        phase,
        from,
        to,
        true,
    )?;
    let from = from.unwrap_or_else(|| rows.iter().map(|r| r.usage.recorded_at).min().unwrap_or(to));
    let bucket = requested_bucket.unwrap_or_else(|| {
        let duration = to - from;
        if duration <= Duration::days(2) {
            Bucket::Hour
        } else if duration <= Duration::days(90) {
            Bucket::Day
        } else {
            Bucket::Week
        }
    });
    // Explicit hourly all-history queries remain available without permitting
    // dates thousands of years apart to allocate unbounded empty buckets.
    if (to - from).num_seconds() / bucket.step().num_seconds() > 100_000 {
        return Err("too many buckets; choose a larger bucket or shorter range".into());
    }
    let range = Range { from, to, bucket };
    aggregate(controller, &rows, &range, all)
}

fn aggregate(
    controller: &Controller,
    rows: &[StatsRecord],
    range: &Range,
    all: bool,
) -> Result<Value, String> {
    let providers = controller.providers.list().map_err(|e| e.to_string())?;
    let comparison = controller.pricing.codex_comparison(&providers);
    let provider_names: BTreeMap<_, _> = providers.iter().map(|p| (p.id.as_str(), p)).collect();
    let projects = controller.board.projects().map_err(|e| e.to_string())?;
    let project_names: BTreeMap<_, _> = projects
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str()))
        .collect();
    let provider_name = |id: Option<&str>| match id {
        Some(id) => provider_names.get(id).map_or(id, |p| &p.name).to_string(),
        None => "Unknown".into(),
    };
    let overrides = controller.pricing.overrides()?;
    let mut matches = BTreeMap::new();
    let mut total = Counts::default();
    let mut sessions = BTreeSet::new();
    let mut cards = BTreeSet::new();
    let mut buckets = BTreeMap::<DateTime<Utc>, Counts>::new();
    let mut heat = BTreeMap::<NaiveDate, Counts>::new();
    let mut models = BTreeMap::<_, ModelCounts>::new();
    let mut capabilities = BTreeMap::<_, Counts>::new();
    let mut provider_counts = BTreeMap::<_, Counts>::new();
    let mut project_counts = BTreeMap::<_, ProjectCounts>::new();
    let mut kinds = BTreeMap::<_, Counts>::new();
    let mut phases = BTreeMap::<_, Counts>::new();
    let mut agents = BTreeMap::<_, Counts>::new();
    let mut tools = BTreeMap::<_, ToolCount>::new();
    let mut priced_rows = Vec::with_capacity(rows.len());
    for row in rows {
        let d = &row.details;
        let u = &row.usage;
        let provider_id = d.provider_id.as_deref();
        let model_id = d.model_id.as_deref().unwrap_or(&u.model);
        let model = (provider_id, model_id);
        let matched = matches.entry(model).or_insert_with(|| {
            controller.pricing.lookup(
                &overrides,
                provider_id.unwrap_or(""),
                provider_id.and_then(|id| provider_names.get(id).copied()),
                model_id,
            )
        });
        let input_tokens = priced_input(
            row,
            provider_id.and_then(|id| provider_names.get(id).copied()),
        );
        let (cost, source, savings) = price_record(row, input_tokens, matched);
        let api_equivalent = comparison.as_ref().and_then(|price| {
            price.cost(
                &u.sample,
                pricing::CodexUsage {
                    id: &u.id,
                    attempt_id: &u.attempt_id,
                    provider_id,
                    model_id: d.model_id.as_deref(),
                    requests: d.requests,
                    errors: d.errors,
                    estimated: d.estimated,
                },
            )
        });
        let t = range.bucket.floor(u.recorded_at);
        if let Some(capability) = model_id
            .strip_prefix("capability:")
            .filter(|_| crate::spending::is_capability_request(&u.id))
        {
            capabilities
                .entry((provider_id, capability))
                .or_default()
                .add(row, input_tokens, &cost, savings);
        } else {
            priced_rows.push((model, t, row, input_tokens, cost, api_equivalent));
            let model_counts = models.entry(model).or_default();
            if model_counts.label.is_empty() {
                model_counts.label = match provider_id {
                    Some(_) => format!("{}:{model_id}", provider_name(provider_id)),
                    None => u.model.clone(),
                };
            }
            if rank(source) > rank(&model_counts.price_source) {
                model_counts.price_source = source.into();
            }
            model_counts.counts.add(row, input_tokens, &cost, savings);
            model_counts.counts.add_comparison(api_equivalent);
        }
        let provider_group = provider_counts.entry(provider_id).or_default();
        let p = project_counts.entry(d.project_id.as_deref()).or_default();
        if !u.session_id.is_empty() {
            sessions.insert(u.session_id.as_str());
            p.sessions.insert(u.session_id.as_str());
        }
        if let Some(card) = &d.card_id {
            cards.insert(card);
            p.cards.insert(card);
        }
        for group in [
            &mut total,
            buckets.entry(t).or_default(),
            heat.entry(u.recorded_at.date_naive()).or_default(),
            provider_group,
            &mut p.counts,
            kinds.entry(d.kind.as_str()).or_default(),
            agents.entry(u.agent.as_str()).or_default(),
        ] {
            group.add(row, input_tokens, &cost, savings);
            group.add_comparison(api_equivalent);
        }
        if let Some(phase) = d.phase {
            phases
                .entry(phase.as_str())
                .or_default()
                .add(row, input_tokens, &cost, savings);
        }
        for (tool, count) in &d.tools {
            let entry = tools.entry(tool.as_str()).or_default();
            entry.calls += count.calls;
            entry.errors += count.errors;
        }
    }

    let zero = Counts::default();
    let times: Vec<_> = std::iter::successors(Some(range.bucket.floor(range.from)), |&t| {
        Some(t + range.bucket.step())
    })
    .take_while(|&t| t <= range.to)
    .map(|t| (t, iso(t)))
    .collect();
    let series: Vec<_> = times
        .iter()
        .map(|(t, iso)| buckets.get(t).unwrap_or(&zero).series(iso))
        .collect();
    let mut ranked: Vec<_> = models.iter().collect();
    ranked.sort_by_key(|(_, group)| std::cmp::Reverse(group.counts.tokens()));
    let top: BTreeSet<_> = ranked.iter().take(6).map(|(&key, _)| key).collect();
    let mut points = BTreeMap::<(Option<_>, _), Counts>::new();
    for (key, t, row, input_tokens, cost, api_equivalent) in priced_rows {
        let key = top.get(&key).copied();
        let counts = points.entry((key, t)).or_default();
        counts.add(row, input_tokens, &cost, None);
        counts.add_comparison(api_equivalent);
    }
    let model_series = |key, label| {
        let points: Vec<_> = times
            .iter()
            .map(|(t, iso)| {
                let counts = points.get(&(key, *t)).unwrap_or(&zero);
                json!({"t": iso, "cost": counts.total(), "tokens": counts.tokens(),
                       "api_equivalent_cost": counts.api_equivalent_cost})
            })
            .collect();
        json!({"model": label, "points": points})
    };
    let mut series_by_model: Vec<_> = ranked
        .iter()
        .take(6)
        .map(|(&key, group)| model_series(Some(key), group.label.as_str()))
        .collect();
    if ranked.len() > 6 {
        series_by_model.push(model_series(None, "other"));
    }
    ranked.sort_by(|(_, a), (_, b)| {
        let a_cost = a.counts.total().unwrap_or(f64::NEG_INFINITY);
        let b_cost = b.counts.total().unwrap_or(f64::NEG_INFINITY);
        b_cost
            .total_cmp(&a_cost)
            .then_with(|| b.counts.tokens().cmp(&a.counts.tokens()))
    });
    let by_model: Vec<_> = ranked.into_iter().map(|(&(provider, id), model)| {
        let g = &model.counts;
        json!({"provider_id":provider,"provider_name":provider_name(provider),"model_id":id,"label":model.label,
               "requests":g.requests,"errors":g.errors,"input":g.input,"output":g.output,"reasoning":g.reasoning,
               "cache_read":g.cache_read,"cache_write":g.cache_write,"cost":g.cost(),
               "api_equivalent_cost":g.api_equivalent_cost,
               "priced":g.cost.total.is_some(),"price_source":if model.price_source.is_empty() {"unknown"} else {&model.price_source},
               "avg_latency_ms":g.avg_latency(),"avg_ttft_ms":g.avg_ttft(),"output_tps":g.tps()})
    }).collect();
    let by_provider: Vec<_> = provider_counts.iter().map(|(&id, g)| json!({
        "provider_id": id, "name": provider_name(id), "requests": g.requests, "tokens": g.tokens(),
        "cost": g.total(), "priced_share": ratio(g.priced, g.requests),
        "api_equivalent_cost": g.api_equivalent_cost
    })).collect();
    let by_capability: Vec<_> = capabilities
        .iter()
        .map(|(&(provider, key), g)| {
            json!({
                "provider_id":provider, "provider_name":provider_name(provider), "capability":key,
                "requests":g.requests, "errors":g.errors, "cost":g.total(),
                "unpriced_requests":g.requests-g.priced,
            })
        })
        .collect();
    let by_project: Vec<_> = project_counts.iter().map(|(&id, p)| json!({
        "project_id": id, "name": id.map(|id| project_names.get(id).copied().unwrap_or(id)).unwrap_or("Unassigned"),
        "requests": p.counts.requests, "tokens": p.counts.tokens(), "cost": p.counts.total(),
        "cards": p.cards.len(), "sessions": p.sessions.len(), "api_equivalent_cost": p.counts.api_equivalent_cost
    })).collect();
    let by_kind: Vec<_> = kinds
        .iter()
        .map(|(&kind, g)| {
            json!({
                "kind": kind, "requests": g.requests, "tokens": g.tokens(), "cost": g.total(),
                "api_equivalent_cost": g.api_equivalent_cost
            })
        })
        .collect();
    let by_agent: Vec<_> = agents
        .iter()
        .map(|(&agent, g)| {
            json!({
                "agent": agent, "requests": g.requests, "tokens": g.tokens(), "cost": g.total(),
                "api_equivalent_cost": g.api_equivalent_cost
            })
        })
        .collect();
    let by_phase: Vec<_> = phases
        .iter()
        .map(|(&phase, g)| {
            json!({
                "phase":phase, "requests":g.requests, "tokens":g.tokens(), "cost":g.cost()
            })
        })
        .collect();
    let tools: Vec<_> = tools
        .iter()
        .map(|(&tool, counts)| {
            json!({
                "tool": tool, "calls": counts.calls, "errors": counts.errors
            })
        })
        .collect();
    let end = range.to.date_naive();
    let start = if all {
        end - Days::new(364)
    } else {
        range.from.date_naive()
    };
    let heatmap: Vec<_> = std::iter::successors(Some(start), |d| d.succ_opt())
        .take_while(|d| *d <= end)
        .map(|date| {
            let g = heat.get(&date).unwrap_or(&zero);
            json!({"date": date, "requests": g.requests, "tokens": g.tokens(), "cost": g.total(),
                   "api_equivalent_cost": g.api_equivalent_cost})
        })
        .collect();
    let status = controller.pricing.status();
    Ok(json!({
        "range": range,
        "totals": {
            "requests": total.requests, "errors": total.errors, "error_rate": ratio(total.errors, total.requests),
            "sessions": sessions.len(), "cards": cards.len(), "active_days": heat.values().filter(|g| g.requests > 0).count(),
            "input":total.input,"output":total.output,"reasoning":total.reasoning,"cache_read":total.cache_read,
            "cache_write":total.cache_write,"cache_hit_rate":ratio(total.cache_read, total.input + total.cache_read),
            "cache_savings":total.savings.or_else(|| (total.rows == 0).then_some(0.0)), "cost":total.cost(),
            "api_equivalent_cost":total.api_equivalent_cost,
            "priced_requests":total.priced,"unpriced_requests":total.requests - total.priced,
            "tool_calls":total.tool_calls,"tool_errors":total.tool_errors,
            "avg_latency_ms":total.avg_latency(),"avg_ttft_ms":total.avg_ttft(),"output_tps":total.tps()
        },
        "series":series,"series_by_model":series_by_model,"by_model":by_model,"by_provider":by_provider,"by_capability":by_capability,
        "by_project":by_project,"by_kind":by_kind,"by_agent":by_agent,"by_phase":by_phase,"tools":tools,"heatmap":heatmap,
        "pricing":{"source":"models.dev","fetched_at":status.fetched_at,"last_error":status.last_error,
                   "models_known":status.models_known}
    }))
}
