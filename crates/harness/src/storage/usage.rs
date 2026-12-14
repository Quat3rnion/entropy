use super::*;
use crate::storage::surreal::{composite, time, Db};
use serde_json::{json, Value};
use std::collections::HashSet;

type Phase = crate::model_routing::RunPhase;
type ToolRows<'a> = dyn Iterator<Item = (String, String, BTreeMap<String, ToolCount>)> + 'a;

#[derive(Debug)]
pub(super) struct SurrealStorage(Db);

impl SurrealStorage {
    pub(super) fn new(db: Db) -> Self {
        Self(db)
    }

    fn summary(
        &self,
        condition: &str,
        params: Value,
        comparison: Option<&CodexComparison<'_>>,
    ) -> Result<(UsageSummary, Option<f64>), String> {
        #[derive(Deserialize)]
        struct Row {
            sample: UsageSample,
            estimated: bool,
            id: Option<String>,
            attempt_id: Option<String>,
            provider_id: Option<String>,
            model_id: Option<String>,
            requests: Option<u64>,
            errors: Option<u64>,
        }
        let extra = if comparison.is_some() {
            ", data.usage.id AS id, data.usage.attempt_id AS attempt_id,
               data.details.provider_id AS provider_id, data.details.model_id AS model_id,
               data.details.requests AS requests, data.details.errors AS errors"
        } else {
            ""
        };
        let rows: Vec<Row> = self.0.read().value(
            &format!("SELECT data.usage.sample AS sample, data.details.estimated AS estimated{extra} FROM entropy_usage {condition}"),
            params,
        )?;
        let mut total = UsageSample {
            cost: Some(0.0),
            ..UsageSample::default()
        };
        let mut estimated = false;
        let mut api_equivalent = None;
        let records = rows.len();
        for row in rows {
            let cost = comparison.and_then(|prices| {
                prices.cost(
                    &row.sample,
                    CodexUsage {
                        id: row.id.as_deref()?,
                        attempt_id: row.attempt_id.as_deref()?,
                        provider_id: row.provider_id.as_deref(),
                        model_id: row.model_id.as_deref(),
                        requests: row.requests?,
                        errors: row.errors?,
                        estimated: row.estimated,
                    },
                )
            });
            if let Some(cost) = cost {
                *api_equivalent.get_or_insert(0.0) += cost;
            }
            total = total
                .checked_add(&row.sample)
                .ok_or("usage ledger: summary counter overflow")?;
            estimated |= row.estimated;
        }
        if total.cost.is_some_and(|cost| !cost.is_finite()) {
            return Err("usage ledger: summary cost overflow".into());
        }
        Ok((
            UsageSummary {
                input_tokens: total.input_tokens,
                output_tokens: total.output_tokens,
                cache_read_tokens: total.cache_read_tokens,
                cache_write_tokens: total.cache_write_tokens,
                cost: if records == 0 { None } else { total.cost },
                latency_ms: total.latency_ms,
                records,
                estimated,
            },
            api_equivalent,
        ))
    }
}

fn validate_counters(counters: impl IntoIterator<Item = u64>) -> Result<(), String> {
    if counters
        .into_iter()
        .any(|count| i64::try_from(count).is_err())
    {
        return Err("usage ledger: counter exceeds signed integer range".into());
    }
    Ok(())
}

fn validate_sample(sample: &UsageSample) -> Result<(), String> {
    validate_counters([
        sample.input_tokens,
        sample.output_tokens,
        sample.cache_read_tokens,
        sample.cache_write_tokens,
        sample.latency_ms,
    ])
}

impl UsageStorage for SurrealStorage {
    fn record_with_details(
        &self,
        record: &UsageRecord,
        details: &UsageDetails,
    ) -> Result<(), String> {
        if record.sample.cost.is_some_and(|cost| !cost.is_finite()) {
            return Err("usage ledger: cost must be finite".into());
        }
        validate_sample(&record.sample)?;
        validate_counters(
            [
                details.reasoning_tokens,
                details.tool_calls,
                details.tool_errors,
                details.requests,
                details.errors,
                details.ttft_ms.unwrap_or_default(),
            ]
            .into_iter()
            .chain(
                details
                    .tools
                    .values()
                    .flat_map(|count| [count.calls, count.errors]),
            ),
        )?;
        self.0.transaction(|tx| {
            let seq = tx.next("usage")?;
            tx.exec(
                "CREATE ONLY type::record('entropy_usage', $id) SET at=$at, seq=$seq, data=$data RETURN NONE",
                json!({
                    "id": record.id,"at":time(record.recorded_at),"seq":seq,
                    "data": {"usage":record,"details":details}
                }),
            )
        })
    }

    fn finish_request(
        &self,
        id: &str,
        sample: &UsageSample,
        metrics: crate::agent::InferenceMeasurements,
    ) -> Result<(), String> {
        if sample
            .cost
            .is_some_and(|cost| !cost.is_finite() || cost < 0.0)
        {
            return Err("usage ledger: invalid reported cost".into());
        }
        validate_sample(sample)?;
        validate_counters([
            metrics.reasoning_tokens,
            metrics.errors,
            metrics.ttft_ms.unwrap_or_default(),
        ])?;
        self.0.transaction(|tx| {
            let updated: Option<String> = tx.value(
                "UPDATE ONLY type::record('entropy_usage', $id)
                 SET data.usage.sample=$sample, data.details.reasoning_tokens=$reasoning, data.details.errors=$errors,
                     data.details.ttft_ms=$ttft, data.details.estimated=$estimated RETURN VALUE data.usage.id",
                json!({"id":id,"sample":sample,"reasoning":metrics.reasoning_tokens,"errors":metrics.errors,
                       "ttft":metrics.ttft_ms,"estimated":metrics.estimated}),
            )?;
            if updated.is_none() {
                return Err("usage ledger: request intent not found".into());
            }
            Ok(())
        })
    }

    fn rearm_request(&self, id: &str, at: DateTime<Utc>) -> Result<(), String> {
        self.0.transaction(|tx| {
            let updated: Option<String> = tx.value(
                "UPDATE ONLY type::record('entropy_usage', $id)
                 SET at=$at, data.usage.recorded_at=$recorded_at, data.usage.sample.cost=$cost
                 WHERE data.details.errors=1 AND data.usage.sample.cost=0
                 RETURN VALUE data.usage.id",
                json!({"id":id,"at":time(at),"recorded_at":at,"cost":null}),
            )?;
            if updated.is_none() {
                return Err("usage ledger: retry intent is not settled as unsent".into());
            }
            Ok(())
        })
    }

    fn finish_tools(
        &self,
        attempt: &str,
        session: &str,
        phase: Option<Phase>,
        rows: &mut ToolRows<'_>,
    ) -> Result<(), String> {
        self.0.transaction(|tx| {
            tx.exec(
                "UPDATE entropy_usage SET data.usage.session_id=$sid
                 WHERE data.usage.attempt_id=$attempt AND data.usage.session_id!=$sid AND data.details.phase=$phase RETURN NONE",
                json!({"attempt":attempt,"sid":session,"phase":phase}),
            )?;
            for (provider, model, tools) in rows {
                if tools.is_empty() {
                    continue;
                }
                let latest: Vec<StatsRecord> = tx.value(
                    "SELECT VALUE data FROM entropy_usage WHERE data.usage.attempt_id=$attempt AND data.details.provider_id=$provider
                     AND data.details.model_id=$model AND data.details.phase=$phase ORDER BY seq DESC LIMIT 1",
                    json!({"attempt":attempt,"provider":provider,"model":model,"phase":phase}),
                )?;
                let Some(mut row) = latest.into_iter().next() else { continue };
                if tools.keys().any(|tool| row.details.tools.contains_key(tool)) {
                    return Err("usage ledger: duplicate tool count".into());
                }
                let sum = |f: fn(&ToolCount) -> u64| {
                    tools.values().map(f).try_fold(0_u64, u64::checked_add)
                        .filter(|&count| i64::try_from(count).is_ok())
                        .ok_or("usage ledger: tool counters exceed signed integer range")
                };
                row.details.tool_calls = sum(|tool| tool.calls)?;
                row.details.tool_errors = sum(|tool| tool.errors)?;
                row.details.tools.extend(tools);
                tx.exec("UPDATE ONLY type::record('entropy_usage', $id) SET data.details=$details RETURN NONE",
                    json!({"id":row.usage.id,"details":row.details}))?;
            }
            Ok(())
        })
    }

    fn backfill(
        &self,
        sessions: &crate::sessions::SessionRegistry,
        providers: &[crate::provider_config::ProviderConfig],
    ) -> Result<(), String> {
        self.0.transaction(|tx| {
            let ids: Vec<String> = tx.value(
                "SELECT VALUE data.usage.session_id FROM entropy_usage WHERE data.details.project_id=NULL OR data.details.kind='other'
                 GROUP BY data.usage.session_id", json!({}),
            )?;
            for id in ids {
                let Some(session) = sessions.get(&id).map_err(ledger_error)? else { continue };
                tx.exec(
                    "UPDATE entropy_usage
                     SET data.details.project_id=(data.details.project_id ?? $project),
                         data.details.kind=(IF data.details.kind!='other' THEN data.details.kind
                            ELSE IF $card!=NULL THEN 'card'
                            ELSE IF data.usage.agent='orchestrator' OR $agent='orchestrator' THEN 'chat'
                            ELSE 'other' END),
                         data.details.card_id=(data.details.card_id ?? $card)
                     WHERE data.usage.session_id=$id AND (data.details.project_id=NULL OR data.details.kind='other') RETURN NONE",
                    json!({"id":id,"project":Some(&session.project).filter(|p| !p.is_empty()),
                           "card":session.card_id,"agent":session.agent}),
                )?;
            }
            for (name, id) in backfill_provider_names(providers) {
                let prefix = format!("{name}:");
                tx.exec(
                    "UPDATE entropy_usage SET data.details.provider_id=$id, data.details.model_id=string::slice(data.usage.model,$length)
                     WHERE data.details.provider_id=NULL AND string::starts_with(data.usage.model,$prefix)
                     AND string::len(data.usage.model)>$length RETURN NONE",
                    json!({"id":id,"prefix":prefix,"length":prefix.chars().count()}),
                )?;
            }
            Ok(())
        })
    }

    fn stats_records(
        &self,
        project: Option<&str>,
        provider: Option<&str>,
        model: Option<&str>,
        kind: Option<&str>,
        phase: Option<Phase>,
        from: Option<DateTime<Utc>>,
        to: DateTime<Utc>,
        with_tools: bool,
    ) -> Result<Vec<StatsRecord>, String> {
        let mut records = Vec::new();
        self.stats_records_stream(
            project,
            provider,
            model,
            kind,
            phase,
            from,
            to,
            with_tools,
            usize::MAX,
            &mut |page| {
                records.extend(page);
                Ok(())
            },
        )?;
        Ok(records)
    }

    fn stats_records_stream(
        &self,
        project: Option<&str>,
        provider: Option<&str>,
        model: Option<&str>,
        kind: Option<&str>,
        phase: Option<Phase>,
        from: Option<DateTime<Utc>>,
        to: DateTime<Utc>,
        with_tools: bool,
        page_size: usize,
        sink: StatsPageSink,
    ) -> Result<(), String> {
        // OFFSET paging rescans from the start, so small pages are quadratic
        // in the ledger size; 10k rows keep the total scan near linear while
        // bounding one page to roughly 100 MB.
        let page = page_size.clamp(10_000, 1 << 20);
        let mut sql = String::from("SELECT VALUE data FROM entropy_usage WHERE at <= $to");
        for (enabled, condition) in [
            (from.is_some(), " AND at >= $from"),
            (project.is_some(), " AND data.details.project_id=$project"),
            (
                provider.is_some(),
                " AND data.details.provider_id=$provider",
            ),
            (
                model.is_some(),
                " AND (data.details.model_id ?? data.usage.model)=$model",
            ),
            (kind.is_some(), " AND data.details.kind=$kind"),
            (phase.is_some(), " AND data.details.phase=$phase"),
        ] {
            if enabled {
                sql.push_str(condition);
            }
        }
        sql.push_str(" ORDER BY at, id LIMIT $limit START $offset");
        self.0.snapshot(|tx| {
            let mut offset = 0usize;
            loop {
                let mut rows: Vec<StatsRecord> = tx.value(
                    &sql,
                    json!({
                        "project":project,"provider":provider,"model":model,"kind":kind,"phase":phase,
                        "from":from.map(time),"to":time(to),"limit":page as i64,"offset":offset as i64,
                    }),
                )?;
                let count = rows.len();
                if count == 0 {
                    return Ok(());
                }
                for row in &mut rows {
                    if !with_tools || row.details.tool_calls == 0 {
                        row.details.tools.clear();
                    }
                }
                sink(rows)?;
                if count < page {
                    return Ok(());
                }
                offset += count;
            }
        })
    }

    fn attempt_records(&self, attempt: &str) -> Result<Vec<StatsRecord>, String> {
        let mut rows: Vec<StatsRecord> = self.0.read().value(
            "SELECT VALUE data FROM entropy_usage WHERE data.usage.attempt_id=$attempt ORDER BY at, id",
            json!({"attempt":attempt}),
        )?;
        for row in &mut rows {
            row.details.tools.clear();
        }
        Ok(rows)
    }

    fn record_context(&self, snapshot: &ContextSnapshot) -> Result<(), String> {
        self.0.read().upsert(
            "entropy_context",
            &composite(&[&snapshot.scope, &snapshot.scope_id]),
            snapshot,
        )
    }

    fn contexts(&self, scope: &str, ids: &[String]) -> Result<Vec<ContextSnapshot>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let keys: Vec<_> = ids.iter().map(|id| composite(&[scope, id])).collect();
        let rows: Vec<ContextSnapshot> = self.0.read().value(
            "SELECT VALUE data FROM $keys.map(|$key| type::record('entropy_context', $key)) WHERE data != NONE", json!({"keys":keys}),
        )?;
        let rows: BTreeMap<_, _> = rows
            .into_iter()
            .map(|row| (row.scope_id.clone(), row))
            .collect();
        Ok(ids.iter().filter_map(|id| rows.get(id).cloned()).collect())
    }

    fn summary_selected(
        &self,
        selection: UsageSelection<'_>,
        comparison: Option<&CodexComparison<'_>>,
    ) -> Result<(UsageSummary, Option<f64>), String> {
        let session_id = match selection {
            UsageSelection::All => return self.summary("", json!({}), comparison),
            UsageSelection::Agent(agent) => return self.summary(
                "WHERE data.usage.agent=$agent", json!({"agent":agent}), comparison
            ),
            UsageSelection::Session("chat") => return self.summary(
                "WHERE data.usage.session_id='chat' OR string::starts_with(data.usage.session_id,'chat:')", json!({}), comparison
            ),
            UsageSelection::Session(session_id) => session_id,
        };
        let mut family = HashSet::from([session_id.to_string()]);
        let mut frontier = vec![session_id.to_string()];
        while !frontier.is_empty() {
            let children: Vec<String> = self.0.read().value(
                "SELECT VALUE data.usage.session_id FROM entropy_usage WHERE data.details.parent_session_id IN $parents",
                json!({"parents":frontier}),
            )?;
            frontier = children
                .into_iter()
                .filter(|child| family.insert(child.clone()))
                .collect();
        }
        self.summary(
            "WHERE data.usage.session_id IN $family",
            json!({"family":family}),
            comparison,
        )
    }

    fn export_json(&self) -> Result<String, String> {
        self.0.snapshot(|tx| {
            // Serialize record by record: the intermediate value vector would
            // double peak memory on large ledgers.
            let mut out = String::from("[");
            let mut first = true;
            let mut offset = 0usize;
            loop {
                let rows: Vec<StatsRecord> = tx.value(
                "SELECT VALUE data FROM entropy_usage ORDER BY at, id LIMIT $limit START $offset",
                json!({"limit": 10_000i64, "offset": offset as i64}),
            )?;
                let count = rows.len();
                for record in rows {
                    if !first {
                        out.push(',');
                    }
                    first = false;
                    let mut row = json!(record.usage);
                    if let Some(parent) = record.details.parent_session_id {
                        row["kind"] = json!(record.details.kind);
                        row["parent_session_id"] = json!(parent);
                    }
                    if record.details.estimated {
                        row["estimated"] = json!(true);
                    }
                    out.push_str(&serde_json::to_string(&row).map_err(ledger_error)?);
                    if out.len() >= crate::usage::MAX_EXPORT_BYTES {
                        return Err(format!(
                            "usage export exceeds the {} byte limit",
                            crate::usage::MAX_EXPORT_BYTES
                        ));
                    }
                }
                if count < 10_000 {
                    break;
                }
                offset += count;
            }
            out.push(']');
            Ok(out)
        })
    }
}
