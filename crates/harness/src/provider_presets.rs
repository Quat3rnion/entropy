//! Provider metadata only. This catalog does not configure or contact providers.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WireKind {
    OpenAI,
    Anthropic,
    Gemini,
    Bedrock,
    Cohere,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthFlow {
    ApiKey {
        header: String,
    },
    #[serde(rename = "oauth_device")]
    OAuthDevice {
        /// Browser authorization URL, if supplied by the preset. Codex uses
        /// this slot for its legacy polling URL before the token exchange.
        authorize: String,
        device: String,
        token: String,
        scope: String,
    },
    #[serde(rename = "oauth_pkce")]
    OAuthPkce {
        authorize: String,
        token: String,
        scope: String,
    },
    ServiceAccount,
    Local,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProviderPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: WireKind,
    pub base_url: &'static str,
    pub auth: AuthFlow,
    /// Verification status from the catalog, not a live Entropy check.
    pub verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<crate::provider_oauth::SignInKind>,
}

#[derive(Clone, Copy)]
enum AuthSpec {
    Key(&'static str),
    OAuth,
    Local,
}

use AuthSpec::{Key, Local, OAuth};
use WireKind::{Anthropic, Bedrock, Cohere, Gemini, OpenAI};

struct Entry(
    &'static str,
    &'static str,
    WireKind,
    &'static str,
    AuthSpec,
    bool,
);

impl Entry {
    fn preset(&self) -> ProviderPreset {
        let &Self(id, name, kind, base_url, auth, verified) = self;
        let auth = match auth {
            Key(header) => AuthFlow::ApiKey {
                header: header.into(),
            },
            OAuth => crate::provider_oauth::metadata(id).expect("OAuth preset must have a spec"),
            Local => AuthFlow::Local,
        };
        ProviderPreset {
            id,
            name,
            kind,
            base_url,
            auth,
            verified,
            sign_in: crate::provider_oauth::sign_in_kind(id),
        }
    }
}

const BEARER: AuthSpec = Key("bearer");
const X_API_KEY: AuthSpec = Key("x-api-key");
const AZURE_URL: &str = "https://<resource>.openai.azure.com/openai/v1";
const HF_URL: &str = "https://router.huggingface.co/v1";
const DASHSCOPE_URL: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";
const GEMINI_CLI_URL: &str = "https://cloudcode-pa.googleapis.com";

#[rustfmt::skip]
static CATALOG: &[Entry] = &[
    Entry("openai", "OpenAI", OpenAI, "https://api.openai.com", BEARER, true),
    Entry("deepseek", "DeepSeek", OpenAI, "https://api.deepseek.com", BEARER, true),
    Entry("kimi", "Moonshot Kimi", OpenAI, "https://api.moonshot.ai/v1", BEARER, true),
    Entry("zai", "Z.ai", OpenAI, "https://api.z.ai/api/paas/v4", BEARER, true),
    Entry("zai-coding", "Z.ai Coding Plan", OpenAI, "https://api.z.ai/api/coding/paas/v4", BEARER, true),
    Entry("openrouter", "OpenRouter", OpenAI, "https://openrouter.ai/api/v1", OAuth, true),
    Entry("xai", "xAI", OpenAI, "https://api.x.ai/v1", BEARER, true),
    Entry("mistral", "Mistral", OpenAI, "https://api.mistral.ai/v1", BEARER, true),
    Entry("deepinfra", "DeepInfra", OpenAI, "https://api.deepinfra.com/v1/openai", BEARER, true),
    Entry("nebius", "Nebius Token Factory", OpenAI, "https://api.tokenfactory.nebius.com/v1", BEARER, true),
    Entry("cerebras", "Cerebras", OpenAI, "https://api.cerebras.ai/v1", BEARER, true),
    Entry("dashscope", "Alibaba DashScope", OpenAI, DASHSCOPE_URL, BEARER, true),
    Entry("dashscope-coding", "Alibaba Coding Plan (international)", OpenAI, "https://coding-intl.dashscope.aliyuncs.com/v1", BEARER, true),
    Entry("azure", "Azure OpenAI / Foundry v1", OpenAI, AZURE_URL, Key("api-key"), true),
    Entry("huggingface", "Hugging Face Router", OpenAI, HF_URL, BEARER, true),
    Entry("local", "Local server (custom URL)", OpenAI, "", Local, true),

    Entry("anthropic", "Anthropic", Anthropic, "https://api.anthropic.com", X_API_KEY, true),
    Entry("kimi-messages", "Moonshot Kimi (Messages)", Anthropic, "https://api.moonshot.ai/anthropic", BEARER, true),
    Entry("deepseek-messages", "DeepSeek (Messages)", Anthropic, "https://api.deepseek.com/anthropic", X_API_KEY, true),
    Entry("zai-messages", "Z.ai (Messages)", Anthropic, "https://api.z.ai/api/anthropic", BEARER, true),
    Entry("zai-china-messages", "Z.ai China (Messages)", Anthropic, "https://open.bigmodel.cn/api/anthropic", BEARER, true),
    Entry("minimax-messages", "MiniMax (Messages)", Anthropic, "https://api.minimax.io/anthropic", BEARER, true),
    Entry("openrouter-messages", "OpenRouter (Messages)", Anthropic, "https://openrouter.ai/api/v1/messages", BEARER, true),
    Entry("ark-messages", "Volcengine Ark (Messages)", Anthropic, "https://ark.cn-beijing.volces.com/api/compatible/v1/messages", BEARER, true),

    Entry("gemini", "Google Gemini", Gemini, "https://generativelanguage.googleapis.com", Key("x-goog-api-key"), true),
    Entry("gemini-cli", "Gemini CLI (Code Assist)", Gemini, GEMINI_CLI_URL, OAuth, true),
    Entry("bedrock-native", "AWS Bedrock (native)", Bedrock, "https://bedrock-runtime.us-east-1.amazonaws.com", BEARER, true),
    Entry("cohere", "Cohere", Cohere, "https://api.cohere.com", BEARER, true),

    Entry("codex", "Codex (ChatGPT subscription)", OpenAI, "https://chatgpt.com/backend-api/codex", OAuth, true),
    Entry("claude", "Claude subscription", Anthropic, "https://api.anthropic.com", OAuth, true),
    Entry("hugging_face", "Hugging Face (device sign-in)", OpenAI, HF_URL, OAuth, true),
    Entry("entra", "Azure OpenAI (Entra device sign-in)", OpenAI, AZURE_URL, OAuth, true),
    Entry("google_vertex", "Google Vertex AI", Gemini, "https://us-central1-aiplatform.googleapis.com", OAuth, true),
    Entry("github_copilot", "GitHub Copilot", OpenAI, "https://api.githubcopilot.com", OAuth, true),
    Entry("qwen_code", "Qwen Code", OpenAI, "https://api.qwen.ai/compatible-mode/v1", OAuth, true),
    Entry("kimi_code", "Kimi Code", OpenAI, "https://api.kimi.com/coding/v1", OAuth, true),
    // Keep the earlier public preset ID as an alias for clients that saved it.
    Entry("gemini_cli", "Gemini CLI (Code Assist)", Gemini, GEMINI_CLI_URL, OAuth, true),
];

pub fn presets() -> Vec<ProviderPreset> {
    CATALOG.iter().map(Entry::preset).collect()
}

pub fn get(id: &str) -> Option<ProviderPreset> {
    CATALOG
        .iter()
        .find(|entry| entry.0 == id)
        .map(Entry::preset)
}

pub fn oauth_flows() -> Vec<ProviderPreset> {
    CATALOG
        .iter()
        .filter(|entry| matches!(entry.4, OAuth))
        .map(Entry::preset)
        .collect()
}
