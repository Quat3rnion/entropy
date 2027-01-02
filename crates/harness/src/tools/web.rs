use super::*;

pub(super) fn validate_render_html(html: &str) -> Result<(), ToolError> {
    // Render documents are self-contained. Deny src/href on these tags
    // regardless of encoding or scheme (also covers relative and data URLs).
    // The UI must additionally render HTML in an isolated, network-free frame.
    let tags = regex_lite::Regex::new(
        r#"(?i)<(script|link)(?:[\t\r\n\x0C />])(?:[^"'<>]|"[^"]*"|'[^']*')*"#,
    )
    .expect("render tag regex");
    let attributes =
        regex_lite::Regex::new(r"(?i)(?:[\t\r\n\x0C /]|['\x22])(?:src|href)[\t\r\n\x0C ]*=")
            .expect("render attribute regex");
    if tags
        .find_iter(html)
        .any(|tag| attributes.is_match(tag.as_str()))
    {
        return Err(ToolError::BadArguments(
            "render HTML must not load external scripts or stylesheets".into(),
        ));
    }
    // Refuse the attribute anywhere: tag splitting differs between parsers.
    // A character reference in the value can spell the same word.
    let refresh = regex_lite::Regex::new(
        r#"(?i)http-equiv[\t\r\n\x0C ]*=[\t\r\n\x0C ]*["']?[\t\r\n\x0C ]*(?:refresh|[^"'\t\r\n\x0C >]*&)"#,
    )
    .expect("render refresh regex");
    if refresh.is_match(html) {
        return Err(ToolError::BadArguments(
            "render HTML must not use a meta refresh".into(),
        ));
    }
    Ok(())
}

/// Run the bundled web-search tool. The plugin must exist, be trusted and
/// enabled: capability grants gate network egress, not just intent.
pub(super) fn call_web_search(
    args: &Value,
    ctx: &ToolContext,
    cancellation: Option<&crate::subagents::Cancellation>,
) -> Result<ToolResult, ToolError> {
    let store = ctx
        .services
        .plugins
        .as_ref()
        .ok_or_else(|| ToolError::Workspace("no plugin store".to_string()))?;
    let record = store
        .get(crate::web_search::bundled::ID)
        .map_err(|err| ToolError::Workspace(err.to_string()))?
        .ok_or_else(|| {
            ToolError::Workspace("the web-search plugin is not installed".to_string())
        })?;
    if !record.trusted || !record.enabled {
        return Err(ToolError::Workspace(
            "the web-search plugin is not enabled; an operator must grant its capabilities first"
                .to_string(),
        ));
    }
    let query = string_arg(args, "query")?;
    if query.trim().is_empty() {
        return Err(ToolError::BadArguments("query is required".to_string()));
    }
    if query.chars().count() > 400 {
        return Err(ToolError::BadArguments(
            "query is too long (max 400 characters)".to_string(),
        ));
    }
    let count = args["count"]
        .as_u64()
        .unwrap_or_else(|| record.config["default_count"].as_u64().unwrap_or(5))
        .clamp(1, 10) as usize;
    let mut options = json!({});
    for key in ["freshness", "depth", "categories", "language", "country"] {
        if let Some(value) = args[key].as_str() {
            options[key] = json!(value);
        }
    }
    // The plugin's Lua function does the work: provider selection, request
    // composition over entropy.http, JSON parsing and result shaping. The
    // controller resolves the API key from the environment by declared name
    // and passes it in as data; Lua never reads the environment itself.
    let resolved_key = {
        let var = record.config["api_key_env"].as_str().unwrap_or("");
        if var.trim().is_empty() {
            None
        } else {
            Some(
                std::env::var(var.trim())
                    .map(|value| value.trim().to_string())
                    .unwrap_or_default(),
            )
        }
    };
    let arguments = json!({
        "query": query,
        "count": count,
        "options": options,
        "resolved_key": resolved_key,
    });
    let result = store.call_function_in_run(
        crate::web_search::bundled::ID,
        "entropy_search",
        &arguments,
        cancellation,
    );
    if let Some(reason) = cancellation.and_then(|token| token.reason()) {
        return Err(ToolError::Interrupted(reason));
    }
    let result = result.map_err(|err| ToolError::Workspace(err.to_string()))?;
    let rendered = crate::web_search::render_plugin_result(&result, &query, count);
    Ok(ToolResult {
        output: rendered,
        log_handle: None,
        revision: None,
    })
}

pub(super) fn call_provider_models_list(
    args: &Value,
    ctx: &ToolContext,
) -> Result<ToolResult, ToolError> {
    if !args.as_object().is_some_and(|fields| fields.is_empty()) {
        return Err(ToolError::BadArguments(
            "provider_models_list accepts no arguments.".into(),
        ));
    }
    let saved = ctx
        .services
        .providers
        .and_then(|store| store.list().ok())
        .ok_or_else(|| {
            ToolError::Workspace("The configured provider inventory is unavailable.".into())
        })?;
    let providers: Vec<_> = saved
        .into_iter()
        .map(|provider| {
            let default_model = Some(provider.model).filter(|model| !model.trim().is_empty());
            let mut models = provider.models;
            // Capability markers share the stored list but are not model IDs.
            models.retain(|id| !id.trim().is_empty() && !id.starts_with("capability:"));
            models.extend(default_model.iter().cloned());
            models.sort_unstable();
            models.dedup();
            json!({
                "provider_id": provider.id,
                "name": provider.name,
                "enabled": provider.enabled,
                "default_model": default_model,
                "models": models,
            })
        })
        .collect();
    Ok(ToolResult {
        output: json!({"providers": providers, "inference_verified": false}).to_string(),
        log_handle: None,
        revision: None,
    })
}

pub(super) fn call_provider_capability(
    args: &Value,
    ctx: &ToolContext,
    capability: crate::provider_capabilities::Capability,
    meter: crate::provider_capabilities::Meter<'_>,
    access: Option<&crate::sandbox::WorkspaceAccess>,
    plan_read_only: bool,
) -> Result<ToolResult, ToolError> {
    let Some(store) = ctx.services.providers else {
        return Err(ToolError::Workspace(
            "no provider store; capability tools are unavailable".to_string(),
        ));
    };
    let preferred = args["provider_id"].as_str();
    let outcome = match capability {
        crate::provider_capabilities::Capability::Search => {
            let query = string_arg(args, "query")?;
            let result = crate::provider_capabilities::provider_search_in(
                store, preferred, query, None, meter,
            )?;
            if !result["error"].is_null() {
                return Err(ToolError::Workspace(format!(
                    "provider_web_search provider error: {}",
                    result["error"]
                )));
            }
            crate::provider_capabilities::render_search_result(&result)
        }
        crate::provider_capabilities::Capability::ImageGenerate => {
            if plan_read_only {
                return Err(ToolError::EgressDenied(
                    "plan mode: read only (provider_image_generate)".into(),
                ));
            }
            check_image_dir_write_access(access)?;
            let prompt = string_arg(args, "prompt")?;
            let result = crate::provider_capabilities::provider_image_generate_in(
                store, preferred, prompt, meter,
            )?;
            store_image_and_render(&result, ctx, prompt, access, plan_read_only)?
        }
        crate::provider_capabilities::Capability::ImageEdit => {
            if plan_read_only {
                return Err(ToolError::EgressDenied(
                    "plan mode: read only (provider_image_edit)".into(),
                ));
            }
            let prompt = string_arg(args, "prompt")?;
            let image_path = string_arg(args, "image_path")?;
            // Every workspace mode confines image reads to the selected root;
            // a Managed allowlist narrows the root further.
            let source = workspace_path(&ctx.root, &image_path, access, false)?;
            check_image_dir_write_access(access)?;
            let data = std::fs::read(&source)
                .map_err(|e| ToolError::Workspace(format!("read {image_path}: {e}")))?;
            use base64::Engine;
            let mime = match image_path.rsplit('.').next().unwrap_or("") {
                "jpg" | "jpeg" => "image/jpeg",
                "webp" => "image/webp",
                _ => "image/png",
            };
            let result = crate::provider_capabilities::provider_image_edit_in(
                store,
                preferred,
                prompt,
                mime,
                &base64::engine::general_purpose::STANDARD.encode(&data),
                meter,
            )?;
            store_image_and_render(&result, ctx, prompt, access, plan_read_only)?
        }
    };
    Ok(ToolResult {
        output: outcome,
        log_handle: None,
        revision: None,
    })
}

fn check_image_dir_write_access(
    access: Option<&crate::sandbox::WorkspaceAccess>,
) -> Result<(), ToolError> {
    if let Some(access) = access {
        let allowed = [".png", ".jpg", ".webp", ".gif"]
            .iter()
            .any(|ext| access.can_write(&format!(".entropy-images/gen-000000000000{ext}")));
        if !allowed {
            return Err(ToolError::Workspace(
                "path '.entropy-images/' is denied by the workspace policy".into(),
            ));
        }
    }
    Ok(())
}

/// Store a generated image under the workspace's .entropy-images directory and
/// return a bounded render naming the stored path.
pub(super) fn store_image_and_render(
    result: &Value,
    ctx: &ToolContext,
    prompt: &str,
    access: Option<&crate::sandbox::WorkspaceAccess>,
    plan_read_only: bool,
) -> Result<String, ToolError> {
    if plan_read_only {
        return Err(ToolError::EgressDenied(
            "plan mode: read only (workspace image write)".into(),
        ));
    }
    let data = result["data_base64"].as_str().unwrap_or("");
    let mime = result["mime"].as_str().unwrap_or("image/png");
    use base64::Engine;
    if data.len() > crate::chat_attachments::MAX_BYTES.div_ceil(3) * 4 {
        return Err(ToolError::Workspace("generated image exceeds 10 MB".into()));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| ToolError::Workspace("image provider returned invalid base64".into()))?;
    if bytes.is_empty() || bytes.len() > crate::chat_attachments::MAX_BYTES {
        return Err(ToolError::Workspace(
            "generated image must be between 1 byte and 10 MB".into(),
        ));
    }
    let extension = match mime {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    };
    let name = format!(
        "gen-{}.{}",
        &crate::types::revision_of(&bytes)[..12],
        extension
    );
    let reference = format!(".entropy-images/{name}");
    if let Some(access) = access {
        if !access.can_write(&reference) {
            return Err(ToolError::Workspace(format!(
                "path '{reference}' is denied by the workspace policy"
            )));
        }
    }
    let root = ctx
        .root
        .canonicalize()
        .map_err(|e| ToolError::Io(format!("store workspace image: {e}")))?;
    let dir = root.join(".entropy-images");
    if let Ok(meta) = std::fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(ToolError::BadArguments("path escapes the workspace".into()));
        }
    }
    std::fs::create_dir_all(&dir)
        .map_err(|e| ToolError::Io(format!("store workspace image: {e}")))?;
    let dir_canonical = dir
        .canonicalize()
        .map_err(|e| ToolError::Io(format!("store workspace image: {e}")))?;
    if dir_canonical != root.join(".entropy-images") {
        return Err(ToolError::BadArguments("path escapes the workspace".into()));
    }
    let target = dir_canonical.join(&name);
    if std::fs::symlink_metadata(&target).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(ToolError::BadArguments("path escapes the workspace".into()));
    }
    std::fs::write(&target, &bytes)
        .map_err(|e| ToolError::Io(format!("store workspace image: {e}")))?;
    let mut output = crate::provider_capabilities::render_image_result(result, Some(&reference));
    if let Some((store, session)) = &ctx.services.attachment_scope {
        let record = store
            .store_bytes(session, &name, mime, &bytes, AttachmentKind::Generated)
            .map_err(|e| ToolError::Io(e.to_string()))?;
        let alt: String = prompt
            .chars()
            .map(|c| {
                if c.is_whitespace() || c.is_control() || matches!(c, '[' | ']' | '\\') {
                    ' '
                } else {
                    c
                }
            })
            .take(80)
            .collect();
        let alt = if alt.trim().is_empty() {
            "Generated image"
        } else {
            alt.trim()
        };
        output.push_str(&format!(
            "\nattachment_id: {id}\nembed: ![{alt}](attachment:{id})",
            id = record.id
        ));
    }
    Ok(output)
}
