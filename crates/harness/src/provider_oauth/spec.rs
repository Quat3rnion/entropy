//! Fixed vendor destinations. Operator settings supply app registration, not token URLs.
use crate::provider_config::ProviderProtocol;
use crate::provider_presets::AuthFlow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Vendor {
    Hf,
    Entra,
    Vertex,
    Router,
    Claude,
    Codex,
    Copilot,
    Qwen,
    Kimi,
    Gemini,
    Antigravity,
}

#[derive(Clone, Copy)]
pub(crate) enum Flow {
    Device {
        start: &'static str,
        verify: &'static str,
    },
    Browser {
        authorize: &'static str,
        paste: Option<&'static str>,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct Spec {
    pub vendor: Vendor,
    pub flow: Flow,
    pub token: &'static str,
    pub scope: &'static str,
    pub client: &'static str,
    pub installed_app_secret: Option<&'static str>,
    pub revoke: Option<&'static str>,
    pub protocol: ProviderProtocol,
}

const GOOGLE_AUTH: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_REVOKE: &str = "https://oauth2.googleapis.com/revoke";
const CLOUD_PLATFORM: &str = "https://www.googleapis.com/auth/cloud-platform";
const CODE_ASSIST_SCOPE: &str = concat!(
    "https://www.googleapis.com/auth/cloud-platform ",
    "https://www.googleapis.com/auth/userinfo.email ",
    "https://www.googleapis.com/auth/userinfo.profile",
);

impl Spec {
    pub fn get(id: &str) -> Option<Self> {
        use Flow::{Browser, Device};
        use ProviderProtocol::{Anthropic, Gemini as GeminiWire, OpenAI};
        use Vendor::*;
        let (vendor, flow, token, scope, client, installed_app_secret, revoke, protocol) = match id {
            "hugging_face" => (Hf, Device {
                start: "https://huggingface.co/oauth/device",
                verify: "https://huggingface.co/oauth/authorize",
            }, "https://huggingface.co/oauth/token", "inference-api", "", None, None, OpenAI),
            "entra" => (Entra, Device {
                start: "https://login.microsoftonline.com/{tenant}/oauth2/v2.0/devicecode",
                verify: "",
            }, "https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token",
                "https://cognitiveservices.azure.com/.default offline_access", "", None, None, OpenAI),
            "google_vertex" => (Vertex, Browser { authorize: GOOGLE_AUTH, paste: None },
                GOOGLE_TOKEN, CLOUD_PLATFORM, "", None, Some(GOOGLE_REVOKE), GeminiWire),
            "openrouter" => (Router, Browser { authorize: "https://openrouter.ai/auth", paste: None },
                "https://openrouter.ai/api/v1/auth/keys", "", "", None, None, OpenAI),
            "claude" => (Claude, Browser {
                authorize: "https://claude.com/cai/oauth/authorize",
                paste: Some("https://platform.claude.com/oauth/code/callback"),
            }, "https://platform.claude.com/v1/oauth/token",
                "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload",
                "9d1c250a-e61b-44d9-88ed-5944d1962f5e", None, None, Anthropic),
            "codex" => (Codex, Device {
                start: "https://auth.openai.com/api/accounts/deviceauth/usercode",
                verify: "https://auth.openai.com/codex/device",
            }, "https://auth.openai.com/oauth/token", "", "app_EMoamEEZ73f0CkXaXp7hrann",
                None, Some("https://auth.openai.com/oauth/revoke"), OpenAI),
            "github_copilot" => (Copilot, Device {
                start: "https://github.com/login/device/code",
                verify: "https://github.com/login/device",
            }, "https://github.com/login/oauth/access_token", "read:user", "Iv1.b507a08c87ecfe98",
                None, None, OpenAI),
            "qwen_code" => (Qwen, Device {
                start: "https://auth.qwen.ai/api/oauth/device/code",
                verify: "https://chat.qwen.ai/authorize",
            }, "https://auth.qwen.ai/api/oauth/token", "model:invoke profile:read",
                "qwen-code-cli", None, Some("https://auth.qwen.ai/api/oauth/revoke"), OpenAI),
            "kimi_code" => (Kimi, Device {
                start: "https://auth.kimi.com/api/oauth/device_authorization",
                verify: "",
            }, "https://auth.kimi.com/api/oauth/token", "", "17e5f671-d194-4dfb-9706-5516cb48c098",
                None, None, OpenAI),
            "gemini-cli" | "gemini_cli" => (Gemini, Browser {
                authorize: GOOGLE_AUTH,
                paste: Some("https://codeassist.google.com/authcode"),
            }, GOOGLE_TOKEN, CODE_ASSIST_SCOPE,
                "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com",
                // Public installed-app credential from Gemini CLI oauth2.ts.
                Some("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"), Some(GOOGLE_REVOKE), GeminiWire),
            // Read-only migration path for previously stored refresh pairs.
            "antigravity" => (Antigravity, Browser {
                authorize: GOOGLE_AUTH,
                paste: Some("http://localhost:51121/oauth-callback"),
            }, GOOGLE_TOKEN, CODE_ASSIST_SCOPE,
                "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com",
                Some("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"), Some(GOOGLE_REVOKE), GeminiWire),
            _ => return None,
        };
        Some(Self {
            vendor,
            flow,
            token,
            scope,
            client,
            installed_app_secret,
            revoke,
            protocol,
        })
    }

    pub fn registration(self) -> bool {
        matches!(self.vendor, Vendor::Hf | Vendor::Entra | Vendor::Vertex)
    }

    /// Whether a completed new sign-in can supply a model catalogue: a supported
    /// models probe endpoint or an exact models.dev fallback. Gemini CLI and
    /// Antigravity have neither, so their sign-in can never add a provider.
    pub fn catalogue_available(self) -> bool {
        self.models_dev_key().is_some()
            || !matches!(self.vendor, Vendor::Gemini | Vendor::Antigravity)
    }

    pub(super) fn models_dev_key(self) -> Option<&'static str> {
        // Match the exact service, not another endpoint with the same brand.
        // Azure uses resource-specific deployment IDs, not catalogue model IDs.
        match self.vendor {
            Vendor::Router => Some("openrouter"),
            Vendor::Copilot => Some("github-copilot"),
            Vendor::Hf => Some("huggingface"),
            Vendor::Kimi => Some("kimi-code-plan-cn"), // api.kimi.com, not kimi.ai
            Vendor::Claude => Some("anthropic"),
            Vendor::Vertex => Some("google-vertex"),
            Vendor::Codex | Vendor::Qwen | Vendor::Entra | Vendor::Gemini | Vendor::Antigravity => {
                None
            }
        }
    }

    pub fn unofficial(self) -> bool {
        !self.registration() && self.vendor != Vendor::Router
    }

    pub fn metadata(self) -> AuthFlow {
        match self.flow {
            Flow::Device { start, verify } => AuthFlow::OAuthDevice {
                authorize: (if self.vendor == Vendor::Codex {
                    CODEX_POLL
                } else {
                    verify
                })
                .into(),
                device: start.into(),
                token: self.token.into(),
                scope: self.scope.into(),
            },
            Flow::Browser { authorize, .. } => AuthFlow::OAuthPkce {
                authorize: authorize.into(),
                token: self.token.into(),
                scope: self.scope.into(),
            },
        }
    }
}

pub(super) const CODEX_POLL: &str = "https://auth.openai.com/api/accounts/deviceauth/token";
pub(super) const CODEX_REDIRECT: &str = "https://auth.openai.com/deviceauth/callback";
pub(super) const COPILOT_TOKEN: &str = "https://api.github.com/copilot_internal/v2/token";
pub(super) const CODE_ASSIST_LOAD: &str =
    "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
