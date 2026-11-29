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
}

#[derive(Clone, Copy)]
enum AuthSpec {
    Key(&'static str),
    Device(&'static str, &'static str, &'static str, &'static str),
    Pkce(&'static str, &'static str, &'static str),
    Local,
}

use AuthSpec::{Device, Key, Local, Pkce};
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
            Device(authorize, device, token, scope) => AuthFlow::OAuthDevice {
                authorize: authorize.into(),
                device: device.into(),
                token: token.into(),
                scope: scope.into(),
            },
            Pkce(authorize, token, scope) => AuthFlow::OAuthPkce {
                authorize: authorize.into(),
                token: token.into(),
                scope: scope.into(),
            },
            Local => AuthFlow::Local,
        };
        ProviderPreset {
            id,
            name,
            kind,
            base_url,
            auth,
            verified,
        }
    }
}

const BEARER: AuthSpec = Key("bearer");
const X_API_KEY: AuthSpec = Key("x-api-key");
const AZURE_URL: &str = "https://<resource>.openai.azure.com/openai/v1";
const HF_URL: &str = "https://router.huggingface.co/v1";
const DASHSCOPE_URL: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";
const GEMINI_CLI_URL: &str = "https://cloudcode-pa.googleapis.com";
const GOOGLE_AUTHORIZE: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN: &str = "https://oauth2.googleapis.com/token";
const GEMINI_CLI_PASTE: AuthSpec = Pkce(
    GOOGLE_AUTHORIZE,
    GOOGLE_TOKEN,
    "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile",
);

#[rustfmt::skip]
static CATALOG: &[Entry] = &[
    Entry("openai", "OpenAI", OpenAI, "https://api.openai.com", BEARER, true),
    Entry("deepseek", "DeepSeek", OpenAI, "https://api.deepseek.com", BEARER, true),
    Entry("kimi", "Moonshot Kimi", OpenAI, "https://api.moonshot.ai/v1", BEARER, true),
    Entry("zai", "Z.ai", OpenAI, "https://api.z.ai/api/paas/v4", BEARER, true),
    Entry("zai-coding", "Z.ai Coding Plan", OpenAI, "https://api.z.ai/api/coding/paas/v4", BEARER, true),
    Entry("openrouter", "OpenRouter", OpenAI, "https://openrouter.ai/api/v1", BEARER, true),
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
    Entry("gemini-cli", "Gemini CLI (Code Assist, unofficial)", Gemini, GEMINI_CLI_URL, GEMINI_CLI_PASTE, true),
    Entry("bedrock-native", "AWS Bedrock (native)", Bedrock, "https://bedrock-runtime.us-east-1.amazonaws.com", BEARER, true),
    Entry("cohere", "Cohere", Cohere, "https://api.cohere.com", BEARER, true),

    // Tokomotion documents paste sign-in, not a verified ChatGPT device grant.
    Entry("chatgpt", "ChatGPT (unverified device metadata)", OpenAI, "https://api.openai.com", Device(
        "https://api.openai.com/api/accounts/authorize",
        "https://api.openai.com/oauth/device/code",
        "https://api.openai.com/api/accounts/oauth/token",
        "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
    ), false),
    Entry("codex", "Codex (private/legacy route)", OpenAI, "https://chatgpt.com/backend-api/codex", Device(
        "https://auth.openai.com/api/accounts/deviceauth/token",
        "https://auth.openai.com/api/accounts/deviceauth/usercode",
        "https://auth.openai.com/oauth/token",
        "openid profile email offline_access api.connectors.read api.connectors.invoke",
    ), false),
    Entry("claude", "Claude (browser PKCE)", Anthropic, "https://api.anthropic.com", Pkce(
        "https://claude.ai/oauth/authorize",
        "https://platform.claude.com/v1/oauth/token",
        "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload",
    ), false),
    Entry("hugging_face", "Hugging Face (device sign-in)", OpenAI, HF_URL, Device(
        "https://huggingface.co/oauth/authorize",
        "https://huggingface.co/oauth/device",
        "https://huggingface.co/oauth/token",
        "inference-api",
    ), true),
    Entry("entra", "Azure OpenAI (Entra device sign-in)", OpenAI, AZURE_URL, Device(
        "https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize",
        "https://login.microsoftonline.com/{tenant}/oauth2/v2.0/devicecode",
        "https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token",
        "https://cognitiveservices.azure.com/.default offline_access",
    ), true),
    Entry("google_vertex", "Google Vertex AI (browser PKCE)", Gemini, "https://us-central1-aiplatform.googleapis.com", Pkce(
        GOOGLE_AUTHORIZE, GOOGLE_TOKEN, "https://www.googleapis.com/auth/cloud-platform",
    ), false),
    Entry("github_copilot", "GitHub Copilot (unofficial device sign-in)", OpenAI, "https://api.githubcopilot.com", Device(
        "https://github.com/login/device",
        "https://github.com/login/device/code",
        "https://github.com/login/oauth/access_token",
        "read:user",
    ), false),
    Entry("qwen_code", "Qwen Code (unofficial device sign-in)", OpenAI, DASHSCOPE_URL, Device(
        "",
        "https://chat.qwen.ai/api/v1/oauth2/device/code",
        "https://chat.qwen.ai/api/v1/oauth2/token",
        "openid profile email model.completion",
    ), false),
    Entry("kimi_code", "Kimi Code (unofficial device sign-in)", OpenAI, "https://api.kimi.com/coding/v1", Device(
        "",
        "https://auth.kimi.com/api/oauth/device_authorization",
        "https://auth.kimi.com/api/oauth/token",
        "",
    ), false),
    Entry("gemini_cli", "Gemini CLI (OAuth paste, unofficial)", Gemini, GEMINI_CLI_URL, GEMINI_CLI_PASTE, false),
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
        .filter(|entry| matches!(entry.4, Device(..) | Pkce(..)))
        .map(Entry::preset)
        .collect()
}
