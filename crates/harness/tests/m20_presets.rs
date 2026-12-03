use std::collections::BTreeSet;

use harness::provider_presets::{get, oauth_flows, presets, AuthFlow, WireKind};

#[test]
fn lookup_is_exact_and_returns_an_owned_preset() {
    let mut openai = get("openai").expect("OpenAI preset");
    assert_eq!(openai.kind, WireKind::OpenAI);
    assert_eq!(openai.base_url, "https://api.openai.com");
    assert!(openai.verified);
    assert!(presets().contains(&openai));
    assert_eq!(
        openai.auth,
        AuthFlow::ApiKey {
            header: "bearer".into()
        }
    );
    openai.auth = AuthFlow::Local;
    assert_ne!(get("openai"), Some(openai));
    assert!(get("OpenAI").is_none());
    assert!(get("not-a-provider").is_none());
}

#[test]
fn roster_has_unique_ids_and_exact_verified_base_urls() {
    use WireKind::{Anthropic, Bedrock, Cohere, Gemini, OpenAI};

    #[rustfmt::skip]
    let required = [
        ("openai", OpenAI, "https://api.openai.com"),
        ("deepseek", OpenAI, "https://api.deepseek.com"),
        ("kimi", OpenAI, "https://api.moonshot.ai/v1"),
        ("zai", OpenAI, "https://api.z.ai/api/paas/v4"),
        ("zai-coding", OpenAI, "https://api.z.ai/api/coding/paas/v4"),
        ("openrouter", OpenAI, "https://openrouter.ai/api/v1"),
        ("xai", OpenAI, "https://api.x.ai/v1"),
        ("mistral", OpenAI, "https://api.mistral.ai/v1"),
        ("deepinfra", OpenAI, "https://api.deepinfra.com/v1/openai"),
        ("nebius", OpenAI, "https://api.tokenfactory.nebius.com/v1"),
        ("cerebras", OpenAI, "https://api.cerebras.ai/v1"),
        ("dashscope", OpenAI, "https://dashscope.aliyuncs.com/compatible-mode/v1"),
        ("dashscope-coding", OpenAI, "https://coding-intl.dashscope.aliyuncs.com/v1"),
        ("azure", OpenAI, "https://<resource>.openai.azure.com/openai/v1"),
        ("huggingface", OpenAI, "https://router.huggingface.co/v1"),
        ("local", OpenAI, ""),
        ("anthropic", Anthropic, "https://api.anthropic.com"),
        ("kimi-messages", Anthropic, "https://api.moonshot.ai/anthropic"),
        ("deepseek-messages", Anthropic, "https://api.deepseek.com/anthropic"),
        ("zai-messages", Anthropic, "https://api.z.ai/api/anthropic"),
        ("zai-china-messages", Anthropic, "https://open.bigmodel.cn/api/anthropic"),
        ("minimax-messages", Anthropic, "https://api.minimax.io/anthropic"),
        ("openrouter-messages", Anthropic, "https://openrouter.ai/api/v1/messages"),
        ("ark-messages", Anthropic, "https://ark.cn-beijing.volces.com/api/compatible/v1/messages"),
        ("gemini", Gemini, "https://generativelanguage.googleapis.com"),
        ("gemini-cli", Gemini, "https://cloudcode-pa.googleapis.com"),
        ("bedrock-native", Bedrock, "https://bedrock-runtime.us-east-1.amazonaws.com"),
        ("cohere", Cohere, "https://api.cohere.com"),
    ];
    let all = presets();
    let ids: BTreeSet<_> = all.iter().map(|preset| preset.id).collect();
    assert_eq!(all.len(), 37);
    assert_eq!(ids.len(), all.len(), "duplicate preset IDs");
    for (id, kind, url) in required {
        let preset = get(id).unwrap_or_else(|| panic!("missing preset: {id}"));
        assert!(preset.verified, "{id}");
        assert_eq!((preset.kind, preset.base_url), (kind, url), "{id}");
        match id {
            "gemini-cli" | "openrouter" => {
                assert!(matches!(preset.auth, AuthFlow::OAuthPkce { .. }))
            }
            "local" => assert_eq!(preset.auth, AuthFlow::Local),
            _ => {
                let header = match id {
                    "azure" => "api-key",
                    "anthropic" | "deepseek-messages" => "x-api-key",
                    "gemini" => "x-goog-api-key",
                    _ => "bearer",
                };
                assert_eq!(
                    preset.auth,
                    AuthFlow::ApiKey {
                        header: header.into()
                    },
                    "{id}"
                );
            }
        }
    }
}

#[test]
fn oauth_lists_the_device_and_pkce_presets() {
    let oauth = oauth_flows();
    let ids: BTreeSet<_> = oauth.iter().map(|preset| preset.id).collect();
    assert_eq!(oauth.len(), 11);
    assert_eq!(
        ids,
        BTreeSet::from([
            "openrouter",
            "codex",
            "claude",
            "hugging_face",
            "entra",
            "google_vertex",
            "github_copilot",
            "qwen_code",
            "kimi_code",
            "gemini_cli",
            "gemini-cli",
        ])
    );
    for preset in oauth {
        let id = preset.id;
        assert_eq!(get(id).as_ref(), Some(&preset));
        match preset.auth {
            AuthFlow::OAuthDevice {
                authorize,
                device,
                token,
                scope,
            } => {
                let (expected_device, expected_token) = match id {
                    "codex" => {
                        assert!(preset.verified);
                        assert!(
                            scope.is_empty(),
                            "Codex device init sends only the client ID"
                        );
                        assert_eq!(
                            authorize,
                            "https://auth.openai.com/api/accounts/deviceauth/token"
                        );
                        (
                            "https://auth.openai.com/api/accounts/deviceauth/usercode",
                            "https://auth.openai.com/oauth/token",
                        )
                    }
                    "hugging_face" => {
                        assert_eq!(scope, "inference-api");
                        (
                            "https://huggingface.co/oauth/device",
                            "https://huggingface.co/oauth/token",
                        )
                    }
                    "entra" => {
                        assert_eq!(
                            scope,
                            "https://cognitiveservices.azure.com/.default offline_access"
                        );
                        (
                            "https://login.microsoftonline.com/{tenant}/oauth2/v2.0/devicecode",
                            "https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token",
                        )
                    }
                    "github_copilot" => (
                        "https://github.com/login/device/code",
                        "https://github.com/login/oauth/access_token",
                    ),
                    "qwen_code" => (
                        "https://auth.qwen.ai/api/oauth/device/code",
                        "https://auth.qwen.ai/api/oauth/token",
                    ),
                    "kimi_code" => (
                        "https://auth.kimi.com/api/oauth/device_authorization",
                        "https://auth.kimi.com/api/oauth/token",
                    ),
                    _ => panic!("{id} is not a device preset"),
                };
                assert_eq!(
                    (device.as_str(), token.as_str()),
                    (expected_device, expected_token),
                    "{id}"
                );
            }
            AuthFlow::OAuthPkce {
                authorize,
                token,
                scope,
            } => match id {
                "claude" => {
                    assert!(preset.verified);
                    assert_eq!(authorize, "https://claude.com/cai/oauth/authorize");
                    assert_eq!(token, "https://platform.claude.com/v1/oauth/token");
                }
                "openrouter" => {
                    assert_eq!(authorize, "https://openrouter.ai/auth");
                    assert_eq!(token, "https://openrouter.ai/api/v1/auth/keys");
                    assert!(scope.is_empty());
                }
                "google_vertex" | "gemini_cli" | "gemini-cli" => {
                    assert_eq!(authorize, "https://accounts.google.com/o/oauth2/v2/auth");
                    assert_eq!(token, "https://oauth2.googleapis.com/token");
                    if id == "google_vertex" {
                        assert_eq!(scope, "https://www.googleapis.com/auth/cloud-platform");
                    } else {
                        assert!(scope
                            .split_whitespace()
                            .any(|s| s == "https://www.googleapis.com/auth/cloud-platform"));
                    }
                }
                _ => panic!("{id} is not a PKCE preset"),
            },
            _ => panic!("{id} is not an OAuth preset"),
        }
    }
}

#[test]
fn catalog_fields_contain_metadata_only() {
    for (index, preset) in presets().iter().enumerate() {
        let mut fields = vec![preset.id, preset.name, preset.base_url];
        let mut urls = vec![preset.base_url];
        match &preset.auth {
            AuthFlow::ApiKey { header } => {
                assert!(
                    matches!(
                        header.as_str(),
                        "bearer" | "x-api-key" | "api-key" | "x-goog-api-key"
                    ),
                    "preset {index}: unexpected header"
                );
                fields.push(header);
            }
            AuthFlow::OAuthDevice {
                authorize,
                device,
                token,
                scope,
            } => {
                urls.extend([authorize.as_str(), device, token]);
                fields.extend([authorize.as_str(), device, token, scope]);
            }
            AuthFlow::OAuthPkce {
                authorize,
                token,
                scope,
            } => {
                urls.extend([authorize.as_str(), token]);
                fields.extend([authorize.as_str(), token, scope]);
            }
            AuthFlow::Local | AuthFlow::ServiceAccount => {}
        }
        for url in urls {
            assert!(
                url.is_empty()
                    || (url.starts_with("https://") && !url.contains(['@', '?', '#', '%', '='])),
                "preset {index}: URL has unexpected components"
            );
        }
        for field in fields {
            let credential_like = field
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                .any(|word| {
                    [
                        "sk-",
                        "sk_",
                        "hf_",
                        "ghp_",
                        "gho_",
                        "github_pat_",
                        "AIza",
                        "eyJ",
                        "AKIA",
                        "app_",
                    ]
                    .iter()
                    .any(|prefix| word.starts_with(prefix))
                        || word.len() > 32
                });
            assert!(
                field.is_ascii()
                    && !field.contains(['\n', '\r', '=', '"'])
                    && !field.to_ascii_lowercase().contains("bearer ")
                    && !credential_like,
                "preset {index}: possible credential value"
            );
        }
    }
}

#[test]
fn wire_kinds_use_lowercase_serde_names() {
    for (kind, name) in [
        (WireKind::OpenAI, "openai"),
        (WireKind::Anthropic, "anthropic"),
        (WireKind::Gemini, "gemini"),
        (WireKind::Bedrock, "bedrock"),
        (WireKind::Cohere, "cohere"),
    ] {
        assert_eq!(serde_json::to_value(kind).unwrap(), name);
        assert_eq!(
            serde_json::from_value::<WireKind>(name.into()).unwrap(),
            kind
        );
    }
}
