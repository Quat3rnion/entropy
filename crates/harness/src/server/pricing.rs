use super::*;

impl Api {
    pub(super) fn handle_pricing(
        &self,
        operation: crate::server::routes::Pricing,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Pricing::*;
        let routes::Call {
            parts, path, body, ..
        } = *call;
        match operation {
            GetPricing => {
                let mut status = json!(self.controller.pricing.status());
                match self.controller.pricing.overrides() {
                    Ok(overrides) => {
                        status["overrides"] = json!(overrides);
                        ok(status)
                    }
                    Err(err) => bad(&err),
                }
            }
            GetPricingLookup => {
                let Some((provider, model)) = pricing_keys(path) else {
                    return bad("provider and model are required");
                };
                let config = match self.controller.providers.get(&provider) {
                    Ok(config) => config,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.pricing.overrides() {
                    Ok(overrides) => ok(json!(self.controller.pricing.lookup(
                        &overrides,
                        &provider,
                        config.as_ref(),
                        &model,
                    ))),
                    Err(err) => bad(&err),
                }
            }
            PutPricingOverrides => {
                let price: crate::pricing::PriceOverride = match serde_json::from_str(body) {
                    Ok(price) => price,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.pricing.set_override(&price) {
                    Ok(()) => ok(json!(price)),
                    Err(err) => bad(&err),
                }
            }
            DeletePricingOverrides => {
                let Some((provider, model)) = pricing_keys(path) else {
                    return bad("provider and model are required");
                };
                match self.controller.pricing.delete_override(&provider, &model) {
                    Ok(deleted) => ok(json!({"deleted": deleted})),
                    Err(err) => bad(&err),
                }
            }
            PostPricingRefresh => match self.controller.pricing.refresh() {
                Ok(started) => (202, json!({"queued": started}).to_string()),
                Err(err) => bad(&err),
            },
            GetUsage => {
                use crate::usage::UsageSelection;
                let session = query_param(path, "session");
                let agent = query_param(path, "agent");
                let selection = if let Some(id) = session.as_deref() {
                    UsageSelection::Session(id)
                } else if let Some(id) = agent.as_deref() {
                    UsageSelection::Agent(id)
                } else {
                    UsageSelection::All
                };
                let providers = match self.controller.providers.list() {
                    Ok(providers) => providers,
                    Err(err) => return bad(&err.to_string()),
                };
                let comparison = self.controller.pricing.codex_comparison(&providers);
                match self
                    .controller
                    .usage
                    .summary_selected(selection, comparison.as_ref())
                {
                    Ok((summary, api_equivalent_cost)) => {
                        let mut summary = json!(summary);
                        summary["api_equivalent_cost"] = json!(api_equivalent_cost);
                        ok(summary)
                    }
                    Err(err) => bad(&err),
                }
            }
            GetUsageExport => match self.controller.usage.export_json() {
                // export_json already returns a JSON array; wrapping it as a
                // string avoids re-parsing the whole export into memory.
                Ok(export) => (200, format!("{{\"records\":{export}}}")),
                Err(err) => bad(&err),
            },
            GetTraces => match self.controller.traces.list() {
                Ok(traces) => ok(json!(traces)),
                Err(err) => bad(&err),
            },
            GetTracesSummaries => {
                // An absent bound falls back to the default page; a present but
                // invalid bound is rejected instead of silently reading page one.
                // The storage layer clamps a valid limit to SUMMARY_LIMIT_MAX.
                let limit = match query_param(path, "limit") {
                    None => crate::traces::TRACE_SUMMARY_PAGE_SIZE,
                    Some(value) => match value.parse() {
                        Ok(parsed) => parsed,
                        Err(_) => return bad("limit must be a non-negative integer"),
                    },
                };
                let offset = match query_param(path, "offset") {
                    None => 0,
                    Some(value) => match value.parse() {
                        Ok(parsed) => parsed,
                        Err(_) => return bad("offset must be a non-negative integer"),
                    },
                };
                if let Some(session) =
                    query_param(path, "session").filter(|value| !value.is_empty())
                {
                    // Targeted lookup: one session's summary, independent of the
                    // global page a caller may be reading.
                    return match self.controller.traces.find_summary(&session) {
                        Ok(found) => ok(json!(crate::traces::TraceSummaryPage {
                            total: usize::from(found.is_some()),
                            sessions: found.into_iter().collect(),
                            limit,
                            offset,
                        })),
                        Err(err) => bad(&err),
                    };
                }
                match self.controller.traces.list_summaries(limit, offset) {
                    Ok(page) => ok(json!(page)),
                    Err(err) => bad(&err),
                }
            }
            GetTracesTraceId => {
                let trace_id = &parts[2];
                match self.controller.traces.get(trace_id) {
                    Ok(Some(trace)) => ok(json!(trace)),
                    Ok(None) => not_found(trace_id),
                    Err(err) => bad(&err),
                }
            }
            GetTracesTraceIdExportJsonl => {
                let trace_id = &parts[2];
                let format = &parts[4];
                let exported = match *format {
                    "jsonl" => self.controller.traces.export_jsonl(trace_id),
                    "markdown" | "md" => self.controller.traces.export_markdown(trace_id),
                    _ => return bad("unsupported trace export format"),
                };
                match exported {
                    Ok(text) => (200, text),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
