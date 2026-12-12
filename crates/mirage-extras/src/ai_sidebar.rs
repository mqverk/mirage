//! BYOK AI sidebar backend.
//!
//! The sidebar never stores a key: [`AiConfig::api_key_ref`] names a vault
//! item, and the key is read from the [`Vault`] at call time. If the reference
//! is empty or the item is missing, [`AiSidebar::complete`] returns
//! [`ExtrasError::NoApiKey`] *before* any socket is opened.
//!
//! Requests are built as plain data ([`AiRequest`]) so they can be inspected
//! and tested without a network. Its `Debug` implementation redacts secrets.

use crate::error::{ExtrasError, ExtrasResult};
use mirage_core::{AiConfig, AiProvider, Vault, VaultError};
use serde_json::{json, Value};
use std::fmt;
use std::time::Duration;

/// Maximum characters of page text sent to the model.
pub const MAX_PAGE_CHARS: usize = 12_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageContext {
    pub url: String,
    pub title: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub text: String,
    pub model: String,
    pub provider: AiProvider,
}

/// A fully-built HTTP request. `Debug` redacts credential headers.
#[derive(Clone, PartialEq)]
pub struct AiRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

impl fmt::Debug for AiRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(name, value)| {
                let lower = name.to_ascii_lowercase();
                if lower == "authorization" || lower == "x-goog-api-key" {
                    (name.as_str(), "[redacted]")
                } else {
                    (name.as_str(), value.as_str())
                }
            })
            .collect();
        f.debug_struct("AiRequest")
            .field("url", &self.url)
            .field("headers", &headers)
            .field("body", &self.body)
            .finish()
    }
}

pub struct AiSidebar {
    config: AiConfig,
    client: reqwest::blocking::Client,
}

impl fmt::Debug for AiSidebar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiSidebar")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl AiSidebar {
    /// Build a sidebar. An empty `base_url` is replaced with the provider's
    /// public endpoint; an empty model is a configuration error.
    pub fn new(mut config: AiConfig) -> ExtrasResult<Self> {
        if config.model.trim().is_empty() {
            return Err(ExtrasError::Config("AI model must not be empty".into()));
        }
        if config.base_url.trim().is_empty() {
            config.base_url = default_base_url(config.provider).to_string();
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent(format!("Mirage/{}", mirage_core::VERSION))
            .build()
            .map_err(|e| ExtrasError::Ai(format!("failed to build HTTP client: {e}")))?;
        Ok(Self { config, client })
    }

    #[must_use]
    pub fn config(&self) -> &AiConfig {
        &self.config
    }

    /// Read the API key named by `api_key_ref` from the vault.
    ///
    /// Returns [`ExtrasError::NoApiKey`] when no reference is configured or the
    /// item is absent/empty; [`ExtrasError::Locked`] when the vault is locked.
    pub fn resolve_key(&self, vault: &dyn Vault) -> ExtrasResult<String> {
        let reference = self.config.api_key_ref.trim();
        if reference.is_empty() {
            return Err(ExtrasError::NoApiKey);
        }
        let item = vault.get(reference).map_err(|e| match e {
            VaultError::Locked => ExtrasError::Locked,
            other => ExtrasError::Ai(format!("vault lookup failed: {other}")),
        })?;
        let key = item.map(|item| item.payload.trim().to_string()).unwrap_or_default();
        if key.is_empty() {
            return Err(ExtrasError::NoApiKey);
        }
        Ok(key)
    }

    /// Build the provider-specific request for a prompt.
    pub fn build_request(&self, key: &str, prompt: &str) -> ExtrasResult<AiRequest> {
        let base = self.config.base_url.trim_end_matches('/');
        match self.config.provider {
            AiProvider::OpenRouter | AiProvider::Groq | AiProvider::LocalOpenAi => {
                Ok(AiRequest {
                    url: format!("{base}/chat/completions"),
                    headers: vec![
                        ("content-type".into(), "application/json".into()),
                        ("authorization".into(), format!("Bearer {key}")),
                    ],
                    body: json!({
                        "model": self.config.model,
                        "messages": [{ "role": "user", "content": prompt }],
                        "temperature": 0.3,
                    }),
                })
            }
            AiProvider::Gemini => Ok(AiRequest {
                url: format!("{base}/models/{}:generateContent", self.config.model),
                headers: vec![
                    ("content-type".into(), "application/json".into()),
                    // Header auth keeps the key out of URLs and error messages.
                    ("x-goog-api-key".into(), key.to_string()),
                ],
                body: json!({
                    "contents": [{ "parts": [{ "text": prompt }] }],
                    "generationConfig": { "temperature": 0.3 },
                }),
            }),
        }
    }

    /// Send a prompt and return the completion text.
    pub fn complete(&self, vault: &dyn Vault, prompt: &str) -> ExtrasResult<Completion> {
        let key = self.resolve_key(vault)?;
        self.send(&key, prompt)
    }

    /// Summarise a page in bullet points.
    pub fn summarize_page(
        &self,
        vault: &dyn Vault,
        page: &PageContext,
    ) -> ExtrasResult<Completion> {
        let prompt = summary_prompt(page);
        self.complete(vault, &prompt)
    }

    fn send(&self, key: &str, prompt: &str) -> ExtrasResult<Completion> {
        let request = self.build_request(key, prompt)?;
        let mut builder = self.client.post(&request.url);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        let response = builder
            .json(&request.body)
            .send()
            .map_err(|e| ExtrasError::Ai(redact(&e.to_string(), key)))?;

        let status = response.status();
        let body = response
            .text()
            .map_err(|e| ExtrasError::Ai(redact(&e.to_string(), key)))?;
        if !status.is_success() {
            let snippet: String = body.chars().take(500).collect();
            return Err(ExtrasError::Ai(format!(
                "provider returned {status}: {}",
                redact(&snippet, key)
            )));
        }
        let value: Value = serde_json::from_str(&body)
            .map_err(|e| ExtrasError::Ai(format!("invalid JSON from provider: {e}")))?;
        let text = extract_completion(self.config.provider, &value)?;
        Ok(Completion {
            text,
            model: self.config.model.clone(),
            provider: self.config.provider,
        })
    }
}

/// Default public endpoint for each provider.
#[must_use]
pub fn default_base_url(provider: AiProvider) -> &'static str {
    match provider {
        AiProvider::OpenRouter => "https://openrouter.ai/api/v1",
        AiProvider::Groq => "https://api.groq.com/openai/v1",
        AiProvider::Gemini => "https://generativelanguage.googleapis.com/v1beta",
        AiProvider::LocalOpenAi => "http://127.0.0.1:11434/v1",
    }
}

/// Build the page-summary prompt, truncating page text on a char boundary.
#[must_use]
pub fn summary_prompt(page: &PageContext) -> String {
    let text: String = page.text.chars().take(MAX_PAGE_CHARS).collect();
    format!(
        "You are the reading assistant inside the Mirage browser. Summarise the page below in 5 concise bullet points, then add one sentence on who it is for. Do not invent facts that are not in the text.\n\nURL: {}\nTitle: {}\n\n---\n{}\n---",
        page.url, page.title, text
    )
}

/// Pull the assistant text out of an OpenAI-compatible or Gemini response.
pub fn extract_completion(provider: AiProvider, value: &Value) -> ExtrasResult<String> {
    let text = match provider {
        AiProvider::OpenRouter | AiProvider::Groq | AiProvider::LocalOpenAi => value
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
            .map(str::to_string),
        AiProvider::Gemini => value
            .get("candidates")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<String>()
            }),
    };
    match text {
        Some(text) if !text.trim().is_empty() => Ok(text),
        _ => Err(ExtrasError::Ai(
            "provider response did not contain completion text".into(),
        )),
    }
}

fn redact(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "[redacted]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirage_core::{VaultItem, VaultItemKind};
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct TestVault {
        items: Mutex<HashMap<String, VaultItem>>,
        unlocked: Mutex<bool>,
    }

    impl TestVault {
        fn new() -> Self {
            Self {
                items: Mutex::new(HashMap::new()),
                unlocked: Mutex::new(true),
            }
        }

        fn with_key(reference: &str, key: &str) -> Self {
            let vault = Self::new();
            vault
                .items
                .lock()
                .unwrap()
                .insert(
                    reference.to_string(),
                    VaultItem {
                        id: reference.to_string(),
                        kind: VaultItemKind::Credential,
                        title: "AI key".into(),
                        payload: key.to_string(),
                        updated_at_unix: 0,
                    },
                );
            vault
        }
    }

    impl Vault for TestVault {
        fn unlock(&self, _password: &str) -> Result<(), VaultError> {
            *self.unlocked.lock().unwrap() = true;
            Ok(())
        }
        fn lock(&self) {
            *self.unlocked.lock().unwrap() = false;
        }
        fn is_unlocked(&self) -> bool {
            *self.unlocked.lock().unwrap()
        }
        fn put(&self, item: VaultItem) -> Result<(), VaultError> {
            self.items.lock().unwrap().insert(item.id.clone(), item);
            Ok(())
        }
        fn get(&self, id: &str) -> Result<Option<VaultItem>, VaultError> {
            if !self.is_unlocked() {
                return Err(VaultError::Locked);
            }
            Ok(self.items.lock().unwrap().get(id).cloned())
        }
        fn list(&self, kind: Option<VaultItemKind>) -> Result<Vec<VaultItem>, VaultError> {
            if !self.is_unlocked() {
                return Err(VaultError::Locked);
            }
            Ok(self
                .items
                .lock()
                .unwrap()
                .values()
                .filter(|item| kind.is_none_or(|k| item.kind == k))
                .cloned()
                .collect())
        }
        fn delete(&self, id: &str) -> Result<(), VaultError> {
            self.items.lock().unwrap().remove(id);
            Ok(())
        }
    }

    fn config(provider: AiProvider, reference: &str) -> AiConfig {
        AiConfig {
            provider,
            base_url: String::new(),
            model: "test-model".into(),
            api_key_ref: reference.into(),
        }
    }

    #[test]
    fn openai_compatible_request_shape() {
        let sidebar = AiSidebar::new(config(AiProvider::OpenRouter, "ai/openrouter")).unwrap();
        let request = sidebar.build_request("sk-secret", "hello").unwrap();
        assert_eq!(request.url, "https://openrouter.ai/api/v1/chat/completions");
        assert!(request
            .headers
            .contains(&("authorization".into(), "Bearer sk-secret".into())));
        assert_eq!(request.body["model"], "test-model");
        assert_eq!(request.body["messages"][0]["content"], "hello");
    }

    #[test]
    fn gemini_uses_header_auth_and_model_path() {
        let sidebar = AiSidebar::new(config(AiProvider::Gemini, "ai/gemini")).unwrap();
        let request = sidebar.build_request("g-key", "hi").unwrap();
        assert_eq!(
            request.url,
            "https://generativelanguage.googleapis.com/v1beta/models/test-model:generateContent"
        );
        assert!(request
            .headers
            .contains(&("x-goog-api-key".into(), "g-key".into())));
        assert!(!request.url.contains("g-key"));
        assert_eq!(request.body["contents"][0]["parts"][0]["text"], "hi");
    }

    #[test]
    fn local_provider_keeps_custom_base_url() {
        let mut cfg = config(AiProvider::LocalOpenAi, "ai/local");
        cfg.base_url = "http://127.0.0.1:8080/v1/".into();
        let sidebar = AiSidebar::new(cfg).unwrap();
        let request = sidebar.build_request("local-key", "hi").unwrap();
        assert_eq!(request.url, "http://127.0.0.1:8080/v1/chat/completions");
    }

    #[test]
    fn empty_key_reference_returns_no_api_key_before_network() {
        let mut cfg = config(AiProvider::OpenRouter, "");
        cfg.base_url = "http://127.0.0.1:1".into();
        let sidebar = AiSidebar::new(cfg).unwrap();
        let vault = TestVault::new();
        let err = sidebar.complete(&vault, "hello").unwrap_err();
        assert!(matches!(err, ExtrasError::NoApiKey));
    }

    #[test]
    fn missing_vault_item_returns_no_api_key() {
        let sidebar = AiSidebar::new(config(AiProvider::Groq, "ai/missing")).unwrap();
        let vault = TestVault::new();
        assert!(matches!(
            sidebar.complete(&vault, "hello"),
            Err(ExtrasError::NoApiKey)
        ));
    }

    #[test]
    fn locked_vault_is_a_typed_error() {
        let sidebar = AiSidebar::new(config(AiProvider::Groq, "ai/key")).unwrap();
        let vault = TestVault::with_key("ai/key", "k");
        vault.lock();
        assert!(matches!(
            sidebar.complete(&vault, "hello"),
            Err(ExtrasError::Locked)
        ));
    }

    #[test]
    fn resolve_key_reads_vault_payload() {
        let sidebar = AiSidebar::new(config(AiProvider::Groq, "ai/key")).unwrap();
        let vault = TestVault::with_key("ai/key", "  secret-value  ");
        assert_eq!(sidebar.resolve_key(&vault).unwrap(), "secret-value");
    }

    #[test]
    fn debug_redacts_credentials() {
        let sidebar = AiSidebar::new(config(AiProvider::OpenRouter, "ai/key")).unwrap();
        let request = sidebar.build_request("sk-very-secret", "hi").unwrap();
        let debug = format!("{request:?}");
        assert!(!debug.contains("sk-very-secret"));
        assert!(debug.contains("[redacted]"));
    }

    #[test]
    fn summary_prompt_truncates_and_includes_metadata() {
        let page = PageContext {
            url: "https://example.com/post".into(),
            title: "A Post".into(),
            text: "z".repeat(MAX_PAGE_CHARS + 500),
        };
        let prompt = summary_prompt(&page);
        assert!(prompt.contains("https://example.com/post"));
        assert!(prompt.contains("A Post"));
        assert_eq!(prompt.matches('z').count(), MAX_PAGE_CHARS);
    }

    #[test]
    fn completion_extraction_handles_both_shapes() {
        let openai = json!({"choices": [{"message": {"content": "hello"}}]});
        assert_eq!(
            extract_completion(AiProvider::OpenRouter, &openai).unwrap(),
            "hello"
        );
        let gemini = json!({"candidates": [{"content": {"parts": [{"text": "a"}, {"text": "b"}]}}]});
        assert_eq!(extract_completion(AiProvider::Gemini, &gemini).unwrap(), "ab");
        assert!(extract_completion(AiProvider::Groq, &json!({})).is_err());
    }

    #[test]
    fn empty_model_is_rejected() {
        let mut cfg = config(AiProvider::Groq, "ai/key");
        cfg.model = "  ".into();
        assert!(matches!(AiSidebar::new(cfg), Err(ExtrasError::Config(_))));
    }

    #[test]
    fn live_completion_is_gated() {
        if std::env::var("MIRAGE_AI_TESTS").ok().as_deref() != Some("1") {
            return;
        }
        let Ok(base) = std::env::var("MIRAGE_AI_BASE_URL") else {
            return;
        };
        let Ok(key) = std::env::var("MIRAGE_AI_KEY") else {
            return;
        };
        let mut cfg = config(AiProvider::LocalOpenAi, "ai/live");
        cfg.base_url = base;
        cfg.model = std::env::var("MIRAGE_AI_MODEL").unwrap_or_else(|_| "test".into());
        let sidebar = AiSidebar::new(cfg).unwrap();
        let vault = TestVault::with_key("ai/live", &key);
        let completion = sidebar.complete(&vault, "Reply with the word pong.").unwrap();
        assert!(!completion.text.trim().is_empty());
    }
}
