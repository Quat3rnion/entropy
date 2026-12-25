//! Spending control over the same recorded usage and tariffs as Stats.

use crate::agent::{AgentError, InferenceMeasurements};
use crate::controller::Controller;
use crate::notifications::NotificationKind;
use crate::provider_config::ProviderConfig;
use crate::usage::{ToolCount, UsageDetails, UsageRecord, UsageSample};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectLimit {
    pub limit_usd: Option<f64>,
    pub daily_limit_usd: Option<f64>,
    #[serde(default)]
    pub block_unpriced: bool,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CardLimit {
    pub limit_usd: Option<f64>,
}

#[derive(Clone, Copy, Default, Serialize)]
struct Spend {
    known_usd: f64,
    priced_calls: u64,
    unpriced_calls: u64,
}

impl Spend {
    fn add(&mut self, cost: Option<f64>, requests: u64) {
        if let Some(cost) = cost {
            self.known_usd = (self.known_usd + cost).min(f64::MAX);
            self.priced_calls += requests;
        } else {
            self.unpriced_calls += requests;
        }
    }
}

struct Snapshot {
    limits: ProjectLimit,
    total: Spend,
    daily: Spend,
    cards: BTreeMap<String, Spend>,
    parents: BTreeMap<String, String>,
    goals: Vec<crate::goals::Goal>,
    goal_spend: BTreeMap<String, Spend>,
    card_goals: BTreeMap<String, Vec<String>>,
    /// Stored card limit settings, as saved.
    card_limits: BTreeMap<String, String>,
    recipe_limits: BTreeMap<String, f64>,
    now: DateTime<Utc>,
}

pub(crate) struct SpendingBlock {
    pub reason: String,
    pub unsaved_child_edits: bool,
}

fn chain<'a>(
    parents: &'a BTreeMap<String, String>,
    start: &'a str,
) -> impl Iterator<Item = &'a str> {
    let mut seen = BTreeSet::new();
    std::iter::successors(Some(start), |id| parents.get(*id).map(String::as_str))
        .take_while(move |id| seen.insert(*id))
}

impl Snapshot {
    fn read(c: &Controller, project: &str, now: DateTime<Utc>) -> Result<Self, String> {
        let limits = c.board.project_spending(project).map_err(error)?;
        let parents = c.board.spending_parents(project).map_err(error)?;
        let goals = crate::goals::list(&c.schedules, project)?;
        let mut card_goals: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for goal in &goals {
            for id in goal.links.keys() {
                card_goals
                    .entry(id.clone())
                    .or_default()
                    .push(goal.id.clone());
            }
        }
        let (card_limits, recipe_limits) = c.board.all_card_limits().map_err(error)?;
        let mut snapshot = Self {
            card_limits,
            recipe_limits,
            limits,
            total: Spend::default(),
            daily: Spend::default(),
            cards: BTreeMap::new(),
            parents,
            goals,
            goal_spend: BTreeMap::new(),
            card_goals,
            now,
        };
        for_priced_rows(c, project, now, |row, cost| {
            let requests = row.details.requests;
            snapshot.total.add(cost, requests);
            if row.usage.recorded_at.date_naive() == now.date_naive() {
                snapshot.daily.add(cost, requests);
            }
            let mut rollup = BTreeSet::new();
            if let Some(id) = &row.details.card_id {
                for id in chain(&snapshot.parents, id) {
                    snapshot
                        .cards
                        .entry(id.to_string())
                        .or_default()
                        .add(cost, requests);
                    rollup.extend(
                        snapshot
                            .card_goals
                            .get(id)
                            .into_iter()
                            .flatten()
                            .map(String::as_str),
                    );
                }
            }
            if row.details.kind == crate::usage::UsageKind::Schedule {
                rollup.extend(crate::goals::heartbeat_goal(&row.usage.session_id));
            }
            for goal in rollup {
                snapshot
                    .goal_spend
                    .entry(goal.to_owned())
                    .or_default()
                    .add(cost, requests);
            }
        })?;
        Ok(snapshot)
    }

    fn card(&self, id: &str) -> Spend {
        self.cards.get(id).copied().unwrap_or_default()
    }

    fn checks(&self, card: Option<&str>, include_card: bool) -> Result<Vec<Check>, String> {
        self.request_checks(card, include_card, None)
    }

    fn goal_check(&self, goal: &crate::goals::Goal) -> Option<Check> {
        Some(Check {
            key: format!("goal:{}:{}", goal.id, goal.limit_usd?),
            label: "Goal limit",
            limit: goal.limit_usd?,
            spend: self.goal_spend.get(&goal.id).copied().unwrap_or_default(),
        })
    }

    fn request_checks(
        &self,
        card: Option<&str>,
        include_card: bool,
        session: Option<&str>,
    ) -> Result<Vec<Check>, String> {
        let mut checks = Vec::new();
        if let Some(card) = card {
            if let Some(&limit) = self.recipe_limits.get(card) {
                checks.push(Check {
                    key: format!("recipe:{card}:{limit}"),
                    label: "Recipe budget",
                    limit,
                    spend: self.card(card),
                });
            }
            for id in chain(&self.parents, card).skip(usize::from(!include_card)) {
                let saved = match self.card_limits.get(id) {
                    Some(raw) => serde_json::from_str::<CardLimit>(raw).map_err(error)?,
                    None => CardLimit::default(),
                };
                if let Some(limit) = saved.limit_usd {
                    checks.push(Check {
                        key: format!("card:{id}:{limit}"),
                        label: if id == card {
                            "Card limit"
                        } else {
                            "Parent card limit"
                        },
                        limit,
                        spend: self.card(id),
                    });
                }
            }
        }
        if let Some(limit) = self.limits.limit_usd {
            checks.push(Check {
                key: format!("project:{limit}"),
                label: "Project limit",
                limit,
                spend: self.total,
            });
        }
        if let Some(limit) = self.limits.daily_limit_usd {
            checks.push(Check {
                key: format!("daily:{}:{limit}", self.now.date_naive()),
                label: "Daily project limit",
                limit,
                spend: self.daily,
            });
        }
        let mut goal_ids = BTreeSet::new();
        if let Some(card) = card {
            for id in chain(&self.parents, card) {
                goal_ids.extend(
                    self.card_goals
                        .get(id)
                        .into_iter()
                        .flatten()
                        .map(String::as_str),
                );
            }
        }
        goal_ids.extend(session.and_then(crate::goals::heartbeat_goal));
        checks.extend(
            self.goals
                .iter()
                .filter(|g| g.active() && goal_ids.contains(g.id.as_str()))
                .filter_map(|g| self.goal_check(g)),
        );
        Ok(checks)
    }

    fn reason(&self, checks: &[Check]) -> Option<String> {
        checks.iter().find_map(|check| {
            let spend = check.spend;
            let recorded = if spend.unpriced_calls == 0 { format!("${:.8}", spend.known_usd) }
                else { format!("at least ${:.8}, {} unpriced calls", spend.known_usd, spend.unpriced_calls) };
            if check.reached(1.0) || (self.limits.block_unpriced && spend.unpriced_calls > 0) {
                Some(format!("{} (${:.8} USD): recorded spend is {}. An operator can raise the limit or change the unpriced usage policy.",
                    check.label, check.limit, recorded))
            } else {
                None
            }
        })
    }
}

/// Each usage row of the project with its cost, in time order. The rows are
/// read in pages, so that a large ledger is not held in memory.
fn for_priced_rows(
    c: &Controller,
    project: &str,
    now: DateTime<Utc>,
    mut visit: impl FnMut(crate::usage::StatsRecord, Option<f64>),
) -> Result<(), String> {
    let overrides = c.pricing.overrides()?;
    let providers: BTreeMap<_, _> = c
        .providers
        .list()
        .map_err(error)?
        .into_iter()
        .map(|p| (p.id.clone(), p))
        .collect();
    let mut prices = BTreeMap::new();
    c.usage.stats_records_stream(
        Some(project),
        None,
        None,
        None,
        None,
        None,
        now,
        false,
        1024,
        &mut |page| {
            for row in page {
                let provider_id = row.details.provider_id.clone().unwrap_or_default();
                let model_id = row
                    .details
                    .model_id
                    .clone()
                    .unwrap_or_else(|| row.usage.model.clone());
                let provider = providers.get(&provider_id);
                let price = prices
                    .entry((provider_id.clone(), model_id.clone()))
                    .or_insert_with(|| {
                        c.pricing
                            .lookup(&overrides, &provider_id, provider, &model_id)
                    });
                let cost = crate::stats::spending_cost(&row, price, provider);
                visit(row, cost);
            }
            Ok(())
        },
    )
}

fn priced_rows(
    c: &Controller,
    project: &str,
    now: DateTime<Utc>,
) -> Result<Vec<(crate::usage::StatsRecord, Option<f64>)>, String> {
    let mut out = Vec::new();
    for_priced_rows(c, project, now, |row, cost| out.push((row, cost)))?;
    Ok(out)
}

pub(crate) fn session_view(c: &Controller, project: &str, session: &str) -> Result<Value, String> {
    let rows = priced_rows(c, project, Utc::now())?;
    let parents = rows
        .iter()
        .filter_map(|(r, _)| {
            r.details
                .parent_session_id
                .as_ref()
                .map(|p| (r.usage.session_id.clone(), p.clone()))
        })
        .collect();
    let mut spend = Spend::default();
    for (row, cost) in rows {
        if chain(&parents, &row.usage.session_id).any(|id| id == session) {
            spend.add(cost, row.details.requests);
        }
    }
    Ok(json!({"spend":spend}))
}

pub(crate) fn attempt_views(
    c: &Controller,
    project: &str,
    ids: &BTreeSet<&str>,
) -> Result<BTreeMap<String, (Value, BTreeSet<String>)>, String> {
    let mut attempts = BTreeMap::<_, (Spend, BTreeSet<String>)>::new();
    let rows = priced_rows(c, project, Utc::now())?;
    let parents = rows
        .iter()
        .filter_map(|(r, _)| {
            r.details
                .parent_session_id
                .as_ref()
                .map(|p| (r.usage.session_id.clone(), p.clone()))
        })
        .collect();
    let sessions = rows
        .iter()
        .filter(|(r, _)| ids.contains(r.usage.attempt_id.as_str()))
        .map(|(r, _)| (r.usage.session_id.clone(), r.usage.attempt_id.clone()))
        .collect::<BTreeMap<_, _>>();
    for (row, cost) in rows {
        if row.details.requests == 0 {
            continue;
        }
        let Some(attempt) = chain(&parents, &row.usage.session_id).find_map(|s| sessions.get(s))
        else {
            continue;
        };
        let (spend, models) = attempts.entry(attempt.clone()).or_default();
        spend.add(cost, row.details.requests);
        if attempt == &row.usage.attempt_id {
            models.insert(row.details.model_id.unwrap_or(row.usage.model));
        }
    }
    Ok(attempts
        .into_iter()
        .map(|(id, (spend, models))| (id, (json!(spend), models)))
        .collect())
}

struct Check {
    key: String,
    label: &'static str,
    limit: f64,
    spend: Spend,
}

impl Check {
    fn reached(&self, fraction: f64) -> bool {
        let threshold = self.limit * fraction;
        // The pricing catalog uses f64 rates. Allow for round-off at the
        // exact boundary (e.g. three $0.01 requests against a $0.03 limit).
        self.spend.known_usd >= threshold
            || (self.spend.known_usd > 0.0
                && threshold - self.spend.known_usd <= threshold * 8.0 * f64::EPSILON)
    }
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(crate) fn valid(amount: Option<f64>) -> Result<(), String> {
    if amount.is_some_and(|v| !v.is_finite() || v < 0.0) {
        Err("Enter a finite, nonnegative USD amount or leave the limit unset.".into())
    } else {
        Ok(())
    }
}

pub(crate) fn goal_views(c: &Controller, project: &str) -> Result<BTreeMap<String, Value>, String> {
    let s = Snapshot::read(c, project, Utc::now())?;
    Ok(s.goals
        .iter()
        .map(|g| {
            let spend = s.goal_spend.get(&g.id).copied().unwrap_or_default();
            let pause = if g.active() {
                s.reason(&s.request_checks(
                    None,
                    true,
                    Some(&format!("heartbeat:{}:view", g.id)),
                )?)
            } else {
                None
            };
            Ok((g.id.clone(), json!({"spend":spend,"paused":pause})))
        })
        .collect::<Result<_, String>>()?)
}

pub(crate) fn project_view(c: &Controller, id: &str) -> Result<Value, String> {
    let s = Snapshot::read(c, id, Utc::now())?;
    let paused_children_with_edits = c
        .board
        .project_spending_blocks(id)
        .map_err(error)?
        .values()
        .filter(|block| block.unsaved_child_edits)
        .count();
    Ok(
        json!({"limits":s.limits, "spend":s.total, "daily_spend":s.daily,
        "day_utc":s.now.date_naive(), "paused_children_with_edits":paused_children_with_edits,
        "paused_attempts_with_edits":c.board.best_of_paused_edits(id,None).map_err(error)?}),
    )
}

pub(crate) fn save_project(
    c: &Controller,
    id: &str,
    limits: &ProjectLimit,
) -> Result<Value, String> {
    valid(limits.limit_usd)?;
    valid(limits.daily_limit_usd)?;
    let _guard = c.spend_gate.lock().map_err(error)?;
    c.board.save_project_spending(id, limits).map_err(error)?;
    refresh_pauses_in(c, id, |_| true)?;
    project_view(c, id)
}

fn card_summary(s: &Snapshot, id: &str, paused: Option<&SpendingBlock>) -> Result<Value, String> {
    let checks = s.checks(Some(id), true)?;
    let warning = checks
        .iter()
        .any(|check| check.reached(0.8) || check.spend.unpriced_calls > 0);
    Ok(
        json!({"spend":s.card(id), "warning":warning, "paused":paused.map(|b| &b.reason),
        "unsaved_child_edits":paused.is_some_and(|b| b.unsaved_child_edits)}),
    )
}

pub(crate) fn board_view(c: &Controller, project: &str) -> Result<Value, String> {
    let s = Snapshot::read(c, project, Utc::now())?;
    let blocks = c.board.project_spending_blocks(project).map_err(error)?;
    let mut out = BTreeMap::new();
    for card in c.board.cards(project).map_err(error)? {
        let item = card_summary(&s, &card.id, blocks.get(&card.id))?;
        let mut item = item;
        if blocks.contains_key(&card.id) {
            item["paused_attempts_with_edits"] = json!(c
                .board
                .best_of_paused_edits(project, Some(&card.id))
                .map_err(error)?);
        }
        out.insert(card.id, item);
    }
    Ok(json!(out))
}

fn remaining(s: &Snapshot, id: &str) -> Result<Option<f64>, String> {
    if !s.parents.contains_key(id) {
        return Ok(None);
    }
    Ok(s.checks(Some(id), false)?
        .iter()
        .map(|check| (check.limit - check.spend.known_usd).max(0.0))
        .reduce(f64::min))
}

pub(crate) fn card_view(c: &Controller, card: &crate::board::Card) -> Result<Value, String> {
    let s = Snapshot::read(c, &card.project_id, Utc::now())?;
    let blocks = c
        .board
        .project_spending_blocks(&card.project_id)
        .map_err(error)?;
    let mut row = card_summary(&s, &card.id, blocks.get(&card.id))?;
    row["limits"] = json!(c.board.card_spending(&card.id).map_err(error)?);
    row["paused_attempts_with_edits"] = json!(c
        .board
        .best_of_paused_edits(&card.project_id, Some(&card.id))
        .map_err(error)?);
    row["parent_remaining_usd"] = json!(remaining(&s, &card.id)?);
    row["paused_children_with_edits"] = json!(blocks
        .iter()
        .filter(|(id, block)| block.unsaved_child_edits
            && chain(&s.parents, id)
                .skip(1)
                .any(|parent| parent == card.id))
        .count());
    Ok(row)
}

pub(crate) fn save_card(
    c: &Controller,
    card: &crate::board::Card,
    limits: &CardLimit,
) -> Result<Value, String> {
    valid(limits.limit_usd)?;
    let _guard = c.spend_gate.lock().map_err(error)?;
    let s = Snapshot::read(c, &card.project_id, Utc::now())?;
    if limits
        .limit_usd
        .zip(remaining(&s, &card.id)?)
        .is_some_and(|(limit, cap)| limit > cap)
    {
        return Err(
            "A delegated card's limit cannot exceed its parent's remaining spending budget.".into(),
        );
    }
    c.board
        .save_card_spending(&card.id, limits)
        .map_err(error)?;
    refresh_pauses_in(c, &card.project_id, |id| id == card.id)?;
    card_view(c, card)
}

pub(crate) fn refresh_pauses(c: &Controller, project: &str) -> Result<(), String> {
    refresh_pauses_in(c, project, |_| false)
}

fn refresh_pauses_in(
    c: &Controller,
    project: &str,
    may_discard_best_of_edits: impl Fn(&str) -> bool,
) -> Result<(), String> {
    let blocks = c.board.project_spending_blocks(project).map_err(error)?;
    if !blocks.is_empty() {
        let s = Snapshot::read(c, project, Utc::now())?;
        for card in blocks.keys() {
            if !may_discard_best_of_edits(card)
                && c.board
                    .best_of_paused_edits(project, Some(card))
                    .map_err(error)?
                    > 0
            {
                continue;
            }
            if s.reason(&s.checks(Some(card), true)?).is_none() {
                c.board.resume_spending(card, false).map_err(error)?;
            }
        }
    }
    Ok(())
}

fn configured(
    c: &Controller,
    project: &str,
    card: Option<&str>,
    session: Option<&str>,
) -> Result<bool, String> {
    let limits = c.board.project_spending(project).map_err(error)?;
    if limits.limit_usd.is_some() || limits.daily_limit_usd.is_some() {
        return Ok(true);
    }
    if session.and_then(crate::goals::heartbeat_goal).is_some() {
        return Ok(true);
    }
    if let Some(card) = card {
        if c.board.recipe_limit(card).map_err(error)?.is_some() {
            return Ok(true);
        }
        let parents = c.board.spending_parents(project).map_err(error)?;
        let goals = crate::goals::list(&c.schedules, project)?;
        for id in chain(&parents, card) {
            if c.board
                .card_spending(id)
                .map_err(error)?
                .limit_usd
                .is_some()
            {
                return Ok(true);
            }
            if goals
                .iter()
                .any(|g| g.active() && g.limit_usd.is_some() && g.links.contains_key(id))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Read the automatic review spending decision without issuing warnings or
/// consuming a one-request override. Final admission still uses `begin`.
pub(crate) fn review_precheck(c: &Controller, project: &str, card: &str) -> Result<bool, String> {
    if !configured(c, project, Some(card), None)? {
        return Ok(true);
    }
    let snapshot = Snapshot::read(c, project, Utc::now())?;
    let checks = snapshot.request_checks(Some(card), true, None)?;
    Ok(snapshot.reason(&checks).is_none())
}

pub(crate) fn assess(
    c: &Controller,
    project: &str,
    card: Option<&str>,
    session: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Option<String>, String> {
    if !configured(c, project, card, session)? {
        return Ok(None);
    }
    let s = Snapshot::read(c, project, now)?;
    let checks = s.request_checks(card, true, session)?;
    for check in &checks {
        let details = [
            (
                check.reached(0.8),
                "80",
                format!(
                    "{}: recorded spend reached 80% (${:.2} USD limit).",
                    check.label, check.limit
                ),
            ),
            (
                check.spend.unpriced_calls > 0,
                "unpriced",
                format!("{}: recorded spend includes unpriced calls.", check.label),
            ),
        ];
        for (warn, suffix, detail) in details {
            if warn
                && c.board
                    .spending_warning(project, card, &format!("{}:{suffix}", check.key), &detail)
                    .map_err(error)?
            {
                c.notifications.append(
                    NotificationKind::Warning,
                    "Spending limit warning",
                    &detail,
                    card,
                    session,
                )?;
            }
        }
    }
    Ok(s.reason(&checks))
}

pub(crate) use crate::card_run_lifecycle::permit;

/// Stop a card run whose recorded spend has reached the project's per-run
/// cost limit. The spend is the rows of this attempt (its subagents share the
/// attempt ID), priced like Stats, read through the indexed attempt ID.
///
/// - A completed model request or capability call counts at its price.
/// - A row without a result (still in flight, for example for a parallel
///   subagent, or failed with no usage, such as a retried 503) adds nothing
///   known and is not "unpriced": its model has a price.
/// - A completed row whose model or capability has no price is an unknown
///   cost. It is not counted as zero: the limit cannot be checked, so the run
///   stops and names the model.
pub(crate) fn check_run_cost(spend: &RunSpend<'_>, limit: f64) -> Result<(), String> {
    let c = spend.controller;
    let rows = c.usage.attempt_records(spend.attempt)?;
    let overrides = c.pricing.overrides()?;
    let providers: BTreeMap<_, _> = c
        .providers
        .list()
        .map_err(error)?
        .into_iter()
        .map(|p| (p.id.clone(), p))
        .collect();
    let mut known = 0.0_f64;
    let mut unpriced = BTreeSet::new();
    let mut prices = BTreeMap::new();
    for row in rows {
        let provider_id = row.details.provider_id.clone().unwrap_or_default();
        let model_id = row
            .details
            .model_id
            .clone()
            .unwrap_or_else(|| row.usage.model.clone());
        let provider = providers.get(&provider_id);
        let price = prices
            .entry((provider_id.clone(), model_id.clone()))
            .or_insert_with(|| {
                c.pricing
                    .lookup(&overrides, &provider_id, provider, &model_id)
            });
        let sample = &row.usage.sample;
        let capability = is_capability_request(&row.usage.id);
        let no_result = sample.cost.is_none()
            && sample.input_tokens == 0
            && sample.output_tokens == 0
            && sample.cache_read_tokens == 0
            && sample.cache_write_tokens == 0;
        if (row.details.requests == 0 && !capability) || (no_result && row.details.errors > 0) {
            // Unfinished or failed: no measured spend. Its price only
            // matters if the model has none.
            if price.price.is_none() && !capability {
                unpriced.insert(model_id);
            }
            continue;
        }
        match crate::stats::spending_cost(&row, price, provider) {
            Some(cost) => known = (known + cost).min(f64::MAX),
            None => {
                unpriced.insert(model_id);
            }
        }
    }
    let reason = crate::run_budget::RunBudget::cost_reason(limit);
    if !unpriced.is_empty() {
        return Err(format!(
            "{reason}: no price for {}, so the cost of this run cannot be checked. Add a price or remove the cost limit.",
            unpriced.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    let check = Check {
        key: String::new(),
        label: "Run cost limit",
        limit,
        spend: Spend {
            known_usd: known,
            ..Default::default()
        },
    };
    if check.reached(1.0) {
        return Err(format!("{reason}: recorded spend is ${known:.2}."));
    }
    Ok(())
}

/// Per-run usage identity. Its request rows exist before the HTTP effect,
/// are completed before its reply is used, and are not written again at end.
#[doc(hidden)]
pub struct RunSpend<'a> {
    pub(crate) controller: &'a Controller,
    pub(crate) project: &'a str,
    pub(crate) card: Option<&'a str>,
    pub(crate) session: &'a str,
    pub(crate) attempt: &'a str,
    pub(crate) agent: &'a str,
    pub(crate) call_budget: Option<(&'a crate::budget::BudgetLedger, &'a str)>,
    pub(crate) details: UsageDetails,
}

const CAPABILITY_REQUEST: &str = "capability-request-";

pub(crate) fn is_capability_request(id: &str) -> bool {
    id.starts_with(CAPABILITY_REQUEST)
}

impl RunSpend<'_> {
    pub(crate) fn finish_without_charge(&self, id: &str) -> Result<(), AgentError> {
        self.finish(
            id,
            &UsageSample {
                cost: Some(0.0),
                ..Default::default()
            },
            InferenceMeasurements {
                requests: 1,
                errors: 1,
                ..Default::default()
            },
        )
    }

    /// The row was settled at zero when the connector proved no send. Check
    /// current limits before making it pending again; no grant is reused.
    pub(crate) fn resume_unsent_request(&self, id: &str) -> Result<(), AgentError> {
        let c = self.controller;
        let _guard = c
            .spend_gate
            .lock()
            .map_err(error)
            .map_err(AgentError::Tool)?;
        if let Some(reason) = assess(c, self.project, self.card, Some(self.session), Utc::now())
            .map_err(AgentError::Tool)?
        {
            return Err(AgentError::SpendingPaused(reason));
        }
        c.usage
            .rearm_request(id, Utc::now())
            .map_err(AgentError::Tool)
    }
    /// Capabilities share the USD limits, but do not consume a model-call
    /// allowance. The stable key also fences duplicate or unknown effects:
    /// if the intent already exists, the insert fails before any dispatch.
    pub(crate) fn capability(
        &self,
        provider: &ProviderConfig,
        capability: crate::provider_capabilities::Capability,
        call_id: &str,
        dispatch: impl FnOnce() -> Result<Value, String>,
    ) -> Result<Value, crate::tools::ToolError> {
        use crate::tools::ToolError;
        let c = self.controller;
        let id = format!(
            "{CAPABILITY_REQUEST}{}",
            crate::effect::effect_key(&[self.attempt, self.session, capability.key(), call_id,])
        );
        let model = format!("capability:{}", capability.key());
        {
            let _guard = c
                .spend_gate
                .lock()
                .map_err(|e| ToolError::Workspace(e.to_string()))?;
            permit(c, self.project, self.card, Some(self.session), Utc::now()).map_err(
                |e| match e {
                    AgentError::SpendingPaused(reason) => ToolError::SpendingPaused(reason),
                    other => ToolError::Workspace(other.to_string()),
                },
            )?;
            c.usage
                .record_with_details(
                    &UsageRecord {
                        id: id.clone(),
                        session_id: self.session.into(),
                        attempt_id: self.attempt.into(),
                        agent: self.agent.into(),
                        model: format!("{}:{model}", provider.name),
                        sample: UsageSample::default(),
                        recorded_at: Utc::now(),
                    },
                    &UsageDetails {
                        provider_id: Some(provider.id.clone()),
                        model_id: Some(model),
                        errors: 1,
                        ..self.details.clone()
                    },
                )
                .map_err(ToolError::Workspace)?;
        }
        let outcome = dispatch();
        if outcome.is_ok() {
            // Measure a completed unit, not the model's token use.
            self.finish(
                &id,
                &UsageSample::default(),
                InferenceMeasurements::default(),
            )
            .map_err(|e| ToolError::Workspace(e.to_string()))?;
        }
        outcome.map_err(ToolError::Workspace)
    }

    /// Whether the project and card limits allow one more request. Charges
    /// nothing.
    pub(crate) fn allows_request(&self) -> bool {
        permit(
            self.controller,
            self.project,
            self.card,
            Some(self.session),
            Utc::now(),
        )
        .is_ok()
    }

    pub(crate) fn admit(&self) -> Result<(), AgentError> {
        crate::card_run_lifecycle::admit_request(self)
    }

    pub(crate) fn begin(&self, provider: &ProviderConfig) -> Result<String, AgentError> {
        let c = self.controller;
        let _guard = c
            .spend_gate
            .lock()
            .map_err(error)
            .map_err(AgentError::Tool)?;
        self.admit()?;
        let now = Utc::now();
        let id = format!("request-{}", uuid::Uuid::new_v4());
        c.usage
            .record_with_details(
                &UsageRecord {
                    id: id.clone(),
                    session_id: self.session.into(),
                    attempt_id: self.attempt.into(),
                    agent: self.agent.into(),
                    model: format!("{}:{}", provider.name, provider.model),
                    sample: UsageSample::default(),
                    recorded_at: now,
                },
                &UsageDetails {
                    provider_id: Some(provider.id.clone()),
                    model_id: Some(provider.model.clone()),
                    requests: 1,
                    errors: 1,
                    ..self.details.clone()
                },
            )
            .map_err(AgentError::Tool)?;
        Ok(id)
    }

    pub(crate) fn finish(
        &self,
        id: &str,
        sample: &UsageSample,
        metrics: InferenceMeasurements,
    ) -> Result<(), AgentError> {
        self.controller
            .usage
            .finish_request(id, sample, metrics)
            .map_err(AgentError::Tool)?;
        // Warn even if this was the run's last response. Pausing is a
        // separate decision made only when the next request is due.
        assess(
            self.controller,
            self.project,
            self.card,
            Some(self.session),
            Utc::now(),
        )
        .map_err(AgentError::Tool)?;
        Ok(())
    }

    pub(crate) fn finish_tools(
        &self,
        session: &str,
        rows: impl Iterator<Item = (String, String, BTreeMap<String, ToolCount>)>,
    ) -> Result<(), String> {
        self.controller
            .usage
            .finish_request_tools(self.attempt, session, self.details.phase, rows)
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn review_rearmed_intent_moves_into_the_current_spending_day() {
        let dir = Controller::scratch("retry-spend-day");
        check_rearmed_intent_day(&dir);
    }

    #[cfg(all(feature = "surrealdb", not(target_os = "android")))]
    #[test]
    fn storage_rearmed_intent_moves_into_the_current_spending_day() {
        let dir = Controller::scratch("retry-spend-day-surreal");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("storage.toml"), "backend = 'surreal-embedded'\n").unwrap();
        check_rearmed_intent_day(&dir);
    }

    fn check_rearmed_intent_day(dir: &std::path::Path) {
        let c = Controller::open_fixture(dir, 1).unwrap();
        let project = c.board.create_project("retry usage").unwrap().id;
        let spend = RunSpend {
            controller: &c,
            project: &project,
            card: None,
            session: "test",
            attempt: "test",
            agent: "test",
            call_budget: None,
            details: UsageDetails {
                project_id: Some(project.clone()),
                requests: 1,
                errors: 1,
                ..Default::default()
            },
        };
        let now = Utc::now();
        let id = "request-retry-midnight";
        c.usage
            .record_with_details(
                &UsageRecord {
                    id: id.into(),
                    session_id: "test".into(),
                    attempt_id: "test".into(),
                    agent: "test".into(),
                    model: "model".into(),
                    sample: UsageSample {
                        cost: Some(0.0),
                        ..Default::default()
                    },
                    recorded_at: now - chrono::Duration::days(1),
                },
                &spend.details,
            )
            .unwrap();
        spend.resume_unsent_request(id).unwrap();
        let rows = c
            .usage
            .stats_records(
                Some(&project),
                None,
                None,
                None,
                None,
                Some(now),
                Utc::now(),
                false,
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].usage.recorded_at >= now);
        assert_eq!(rows[0].usage.sample.cost, None);
    }
}

#[cfg(test)]
mod run_cost_tests {
    use super::*;
    use crate::pricing::{PriceOverride, Rates};
    use crate::provider_config::{AuthSource, ProviderKind, ProviderProtocol};

    struct Fixture {
        c: Controller,
        project: String,
        provider: String,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = Controller::scratch("run-cost");
            let c = Controller::open_fixture(&dir, 1).unwrap();
            let project = c.board.create_project("run cost").unwrap().id;
            let provider = c
                .providers
                .create_with_protocol(
                    "Priced",
                    ProviderKind::Local,
                    "priced-model",
                    Some("http://127.0.0.1:9"),
                    AuthSource::None,
                    ProviderProtocol::OpenAI,
                )
                .unwrap()
                .id;
            c.pricing
                .set_override(&PriceOverride {
                    provider_id: provider.clone(),
                    model_id: "priced-model".into(),
                    rates: Rates {
                        input: 1_000_000.0,
                        ..Default::default()
                    },
                    free: false,
                })
                .unwrap();
            Self {
                c,
                project,
                provider,
            }
        }

        fn spend(&self) -> RunSpend<'_> {
            RunSpend {
                controller: &self.c,
                project: &self.project,
                card: None,
                session: "session-a",
                attempt: "attempt-a",
                agent: "agent",
                call_budget: None,
                details: UsageDetails {
                    project_id: Some(self.project.clone()),
                    requests: 1,
                    errors: 1,
                    ..Default::default()
                },
            }
        }

        fn row(&self, id: &str, model: &str, tokens: u64, finished: bool) {
            let spend = self.spend();
            self.c
                .usage
                .record_with_details(
                    &UsageRecord {
                        id: id.into(),
                        session_id: "session-a".into(),
                        attempt_id: "attempt-a".into(),
                        agent: "agent".into(),
                        model: format!("Priced:{model}"),
                        sample: UsageSample::default(),
                        recorded_at: Utc::now(),
                    },
                    &UsageDetails {
                        provider_id: Some(self.provider.clone()),
                        model_id: Some(model.into()),
                        ..spend.details.clone()
                    },
                )
                .unwrap();
            if finished {
                self.c
                    .usage
                    .finish_request(
                        id,
                        &UsageSample {
                            input_tokens: tokens,
                            output_tokens: 0,
                            ..Default::default()
                        },
                        InferenceMeasurements {
                            requests: 1,
                            ..Default::default()
                        },
                    )
                    .unwrap();
            }
        }
    }

    #[test]
    fn rows_that_are_still_in_flight_do_not_count_as_unpriced() {
        let f = Fixture::new();
        f.row("request-done", "priced-model", 2, true);
        // Parallel subagents of the same attempt have requests in flight.
        f.row("request-sibling-1", "priced-model", 0, false);
        f.row("request-sibling-2", "priced-model", 0, false);
        check_run_cost(&f.spend(), 5.0).unwrap();
        let error = check_run_cost(&f.spend(), 2.0).unwrap_err();
        assert!(
            error.contains("stopped at $2.00 (project cost limit)"),
            "{error}"
        );
        assert!(!error.contains("no price"), "{error}");
    }

    #[test]
    fn a_failed_request_on_a_priced_model_is_not_unpriced() {
        let f = Fixture::new();
        f.row("request-ok", "priced-model", 1, true);
        // A transient failure: the row was finished with an error and no usage.
        f.row("request-503", "priced-model", 0, false);
        f.c.usage
            .finish_request(
                "request-503",
                &UsageSample::default(),
                InferenceMeasurements {
                    requests: 1,
                    errors: 1,
                    ..Default::default()
                },
            )
            .unwrap();
        check_run_cost(&f.spend(), 5.0).unwrap();
    }

    #[test]
    fn a_model_without_a_price_stops_the_run_and_is_named() {
        let f = Fixture::new();
        f.row("request-free-for-all", "unpriced-model", 3, true);
        let error = check_run_cost(&f.spend(), 5.0).unwrap_err();
        assert!(
            error.contains("project cost limit") && error.contains("unpriced-model"),
            "{error}"
        );
    }

    #[test]
    fn a_completed_capability_call_counts_toward_the_limit() {
        let f = Fixture::new();
        f.c.pricing
            .set_override(&PriceOverride {
                provider_id: f.provider.clone(),
                model_id: "capability:web_search".into(),
                rates: Rates {
                    per_call: Some(3.0),
                    ..Default::default()
                },
                free: false,
            })
            .unwrap();
        let spend = f.spend();
        let id = format!("{CAPABILITY_REQUEST}one");
        f.c.usage
            .record_with_details(
                &UsageRecord {
                    id: id.clone(),
                    session_id: "session-a".into(),
                    attempt_id: "attempt-a".into(),
                    agent: "agent".into(),
                    model: "Priced:capability:web_search".into(),
                    sample: UsageSample::default(),
                    recorded_at: Utc::now(),
                },
                &UsageDetails {
                    provider_id: Some(f.provider.clone()),
                    model_id: Some("capability:web_search".into()),
                    requests: 0,
                    errors: 1,
                    ..spend.details.clone()
                },
            )
            .unwrap();
        f.c.usage
            .finish_request(
                &id,
                &UsageSample::default(),
                InferenceMeasurements::default(),
            )
            .unwrap();
        // One priced model row and one completed capability unit.
        f.row("request-model", "priced-model", 1, true);
        let rows = f.c.usage.attempt_records("attempt-a").unwrap();
        assert_eq!(rows.len(), 2);
        // The capability unit alone is $3, the model turn $1.
        assert!(check_run_cost(&f.spend(), 4.0).is_err());
        check_run_cost(&f.spend(), 4.5).unwrap();
    }
}
