#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::env;
use std::pin::Pin;

use async_stream::try_stream;
use async_trait::async_trait;
use futures_util::{Stream, StreamExt};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

pub type EventStream = Pin<Box<dyn Stream<Item = Result<ModelEvent>> + Send>>;

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("invalid model reference; expected provider/model: {0}")]
    InvalidModel(String),
    #[error("unknown provider: {0}")]
    UnknownProvider(String),
    #[error("provider {provider} requires environment variable {variable}")]
    MissingCredential { provider: String, variable: String },
    #[error("provider {0} requires a configured base URL")]
    MissingBaseUrl(String),
    #[error("provider protocol is recognized but not available in this build: {0}")]
    UnsupportedProtocol(String),
    #[error("provider returned HTTP {status}: {message}")]
    Http { status: StatusCode, message: String },
    #[error("provider request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("provider stream contained invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, ProviderError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone)]
pub struct ModelRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolDefinition>,
    /// OpenAI-compatible response-format contract. Providers that implement
    /// native structured output pass this object through unchanged.
    pub response_format: Option<Value>,
    pub max_tokens: u32,
    pub temperature: f32,
}

#[derive(Debug, Clone)]
pub enum ModelEvent {
    TextDelta(String),
    ReasoningDelta(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments: String,
    },
    Usage {
        input_tokens: u64,
        output_tokens: u64,
    },
    Finished {
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    OpenAi,
    Anthropic,
    Gemini,
    Ollama,
    Cohere,
    Azure,
    Bedrock,
}

#[derive(Debug, Clone)]
pub struct ProviderSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub protocol: Protocol,
    pub base_url: &'static str,
    pub credential_env: Option<&'static str>,
    pub base_url_env: Option<&'static str>,
}

#[derive(Debug, Clone, Copy)]
pub struct ModelCapabilities {
    pub streaming: bool,
    pub tool_calls: bool,
    pub reasoning: bool,
    pub context_tokens: u64,
}

impl Default for ModelCapabilities {
    fn default() -> Self {
        Self {
            streaming: true,
            tool_calls: true,
            reasoning: false,
            context_tokens: 128_000,
        }
    }
}

#[async_trait]
pub trait ProviderAdapter: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self, model: &str) -> ModelCapabilities;
    async fn list_models(&self) -> Result<Vec<String>>;
    async fn stream(&self, request: ModelRequest) -> Result<EventStream>;
}

pub struct HttpProvider {
    spec: ProviderSpec,
    client: Client,
    key: Option<String>,
    base_url: String,
}

impl HttpProvider {
    pub fn from_model_reference(reference: &str) -> Result<(Self, String)> {
        let (provider, model) = reference
            .split_once('/')
            .ok_or_else(|| ProviderError::InvalidModel(reference.to_owned()))?;
        let spec = catalog()
            .into_iter()
            .find(|item| item.id == provider)
            .ok_or_else(|| ProviderError::UnknownProvider(provider.to_owned()))?;
        let base_url = spec
            .base_url_env
            .and_then(|name| env::var(name).ok())
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| spec.base_url.to_owned());
        if base_url.is_empty() {
            return Err(ProviderError::MissingBaseUrl(provider.to_owned()));
        }
        let key = spec
            .credential_env
            .and_then(|name| env::var(name).ok())
            .filter(|value| !value.trim().is_empty());
        if let Some(variable) = spec.credential_env {
            if key.is_none()
                && spec.protocol != Protocol::Ollama
                && spec.protocol != Protocol::Bedrock
            {
                return Err(ProviderError::MissingCredential {
                    provider: provider.to_owned(),
                    variable: variable.to_owned(),
                });
            }
        }
        Ok((
            Self {
                spec,
                client: Client::builder()
                    .connect_timeout(std::time::Duration::from_secs(15))
                    .build()?,
                key,
                base_url: base_url.trim_end_matches('/').to_owned(),
            },
            model.to_owned(),
        ))
    }

    async fn checked(response: Response) -> Result<Response> {
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status();
        let message = response
            .text()
            .await
            .unwrap_or_else(|_| "provider error body unavailable".to_owned());
        Err(ProviderError::Http {
            status,
            message: redact_error(&message),
        })
    }

    async fn openai_stream(&self, request: ModelRequest) -> Result<EventStream> {
        let endpoint = if self.spec.protocol == Protocol::Azure {
            format!(
                "{}/openai/deployments/{}/chat/completions?api-version={}",
                self.base_url,
                request.model,
                env::var("AZURE_OPENAI_API_VERSION")
                    .unwrap_or_else(|_| "2025-04-01-preview".to_owned())
            )
        } else {
            format!("{}/chat/completions", self.base_url)
        };
        let messages = request
            .messages
            .iter()
            .map(|message| json!({"role": message.role.as_str(), "content": message.content}))
            .collect::<Vec<_>>();
        let tools = request
            .tools
            .iter()
            .map(|tool| json!({"type": "function", "function": {"name": tool.name, "description": tool.description, "parameters": tool.parameters}}))
            .collect::<Vec<_>>();
        let mut body = json!({
            "model": request.model,
            "messages": messages,
            "stream": true,
            "stream_options": {"include_usage": true},
            "max_tokens": request.max_tokens,
            "temperature": request.temperature,
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        if let Some(response_format) = request.response_format {
            body["response_format"] = response_format;
        }
        let mut builder = self.client.post(endpoint).json(&body);
        if let Some(key) = &self.key {
            builder = if self.spec.protocol == Protocol::Azure {
                builder.header("api-key", key)
            } else {
                builder.bearer_auth(key)
            };
        }
        let response = Self::checked(builder.send().await?).await?;
        Ok(sse_events(response, decode_openai))
    }

    async fn anthropic_stream(&self, request: ModelRequest) -> Result<EventStream> {
        let system = request
            .messages
            .iter()
            .filter(|message| matches!(message.role, Role::System))
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let messages = request
            .messages
            .iter()
            .filter(|message| !matches!(message.role, Role::System))
            .map(|message| json!({"role": message.role.as_str(), "content": message.content}))
            .collect::<Vec<_>>();
        let tools = request
            .tools
            .iter()
            .map(|tool| json!({"name": tool.name, "description": tool.description, "input_schema": tool.parameters}))
            .collect::<Vec<_>>();
        let mut body = json!({
            "model": request.model,
            "system": system,
            "messages": messages,
            "stream": true,
            "max_tokens": request.max_tokens,
            "temperature": request.temperature,
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        let response = Self::checked(
            self.client
                .post(format!("{}/messages", self.base_url))
                .header("x-api-key", self.key.as_deref().unwrap_or_default())
                .header("anthropic-version", "2023-06-01")
                .json(&body)
                .send()
                .await?,
        )
        .await?;
        Ok(sse_events(response, decode_anthropic))
    }

    async fn gemini_stream(&self, request: ModelRequest) -> Result<EventStream> {
        let system = request
            .messages
            .iter()
            .filter(|message| matches!(message.role, Role::System))
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let contents = request
            .messages
            .iter()
            .filter(|message| !matches!(message.role, Role::System))
            .map(|message| {
                json!({
                    "role": if matches!(message.role, Role::Assistant) { "model" } else { "user" },
                    "parts": [{"text": message.content}],
                })
            })
            .collect::<Vec<_>>();
        let declarations = request
            .tools
            .iter()
            .map(|tool| json!({"name": tool.name, "description": tool.description, "parameters": tool.parameters}))
            .collect::<Vec<_>>();
        let mut body = json!({
            "systemInstruction": {"parts": [{"text": system}]},
            "contents": contents,
            "generationConfig": {"maxOutputTokens": request.max_tokens, "temperature": request.temperature},
        });
        if !declarations.is_empty() {
            body["tools"] = json!([{"functionDeclarations": declarations}]);
        }
        let response = Self::checked(
            self.client
                .post(format!(
                    "{}/models/{}:streamGenerateContent?alt=sse&key={}",
                    self.base_url,
                    request.model,
                    self.key.as_deref().unwrap_or_default()
                ))
                .json(&body)
                .send()
                .await?,
        )
        .await?;
        Ok(sse_events(response, decode_gemini))
    }

    async fn ollama_stream(&self, request: ModelRequest) -> Result<EventStream> {
        let body = json!({
            "model": request.model,
            "messages": request.messages.iter().map(|message| json!({"role": message.role.as_str(), "content": message.content})).collect::<Vec<_>>(),
            "stream": true,
            "options": {"temperature": request.temperature, "num_predict": request.max_tokens},
            "tools": request.tools.iter().map(|tool| json!({"type":"function", "function":{"name":tool.name,"description":tool.description,"parameters":tool.parameters}})).collect::<Vec<_>>(),
        });
        let response = Self::checked(
            self.client
                .post(format!("{}/api/chat", self.base_url))
                .json(&body)
                .send()
                .await?,
        )
        .await?;
        Ok(json_line_events(response, decode_ollama))
    }

    async fn cohere_stream(&self, request: ModelRequest) -> Result<EventStream> {
        let body = json!({
            "model": request.model,
            "messages": request.messages.iter().map(|message| json!({"role": message.role.as_str(), "content": message.content})).collect::<Vec<_>>(),
            "stream": true,
            "max_tokens": request.max_tokens,
            "temperature": request.temperature,
            "tools": request.tools.iter().map(|tool| json!({"type":"function", "function":{"name":tool.name,"description":tool.description,"parameters":tool.parameters}})).collect::<Vec<_>>(),
        });
        let response = Self::checked(
            self.client
                .post(format!("{}/chat", self.base_url))
                .bearer_auth(self.key.as_deref().unwrap_or_default())
                .json(&body)
                .send()
                .await?,
        )
        .await?;
        Ok(sse_events(response, decode_cohere))
    }
}

#[async_trait]
impl ProviderAdapter for HttpProvider {
    fn id(&self) -> &str {
        self.spec.id
    }

    fn capabilities(&self, model: &str) -> ModelCapabilities {
        ModelCapabilities {
            reasoning: model.contains("reason") || model.starts_with('o'),
            tool_calls: true,
            ..ModelCapabilities::default()
        }
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        if self.spec.protocol == Protocol::Ollama {
            let response = Self::checked(
                self.client
                    .get(format!("{}/api/tags", self.base_url))
                    .send()
                    .await?,
            )
            .await?;
            let body: Value = response.json().await?;
            return Ok(body["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|model| model["name"].as_str().map(str::to_owned))
                .collect());
        }
        Ok(Vec::new())
    }

    async fn stream(&self, request: ModelRequest) -> Result<EventStream> {
        match self.spec.protocol {
            Protocol::OpenAi | Protocol::Azure => self.openai_stream(request).await,
            Protocol::Anthropic => self.anthropic_stream(request).await,
            Protocol::Gemini => self.gemini_stream(request).await,
            Protocol::Ollama => self.ollama_stream(request).await,
            Protocol::Cohere => self.cohere_stream(request).await,
            Protocol::Bedrock => Err(ProviderError::UnsupportedProtocol(
                "AWS Bedrock Converse requires the optional cloud adapter".to_owned(),
            )),
        }
    }
}

#[must_use]
pub fn catalog() -> Vec<ProviderSpec> {
    vec![
        spec(
            "openai",
            "OpenAI",
            Protocol::OpenAi,
            "https://api.openai.com/v1",
            "OPENAI_API_KEY",
            "OPENAI_BASE_URL",
        ),
        spec(
            "openrouter",
            "OpenRouter",
            Protocol::OpenAi,
            "https://openrouter.ai/api/v1",
            "OPENROUTER_API_KEY",
            "OPENROUTER_BASE_URL",
        ),
        spec(
            "deepseek",
            "DeepSeek",
            Protocol::OpenAi,
            "https://api.deepseek.com/v1",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_BASE_URL",
        ),
        spec(
            "zai",
            "Z.AI / GLM",
            Protocol::OpenAi,
            "https://api.z.ai/api/paas/v4",
            "ZAI_API_KEY",
            "ZAI_BASE_URL",
        ),
        spec(
            "moonshot",
            "Moonshot / Kimi",
            Protocol::OpenAi,
            "https://api.moonshot.ai/v1",
            "MOONSHOT_API_KEY",
            "MOONSHOT_BASE_URL",
        ),
        spec(
            "groq",
            "Groq",
            Protocol::OpenAi,
            "https://api.groq.com/openai/v1",
            "GROQ_API_KEY",
            "GROQ_BASE_URL",
        ),
        spec(
            "mistral",
            "Mistral",
            Protocol::OpenAi,
            "https://api.mistral.ai/v1",
            "MISTRAL_API_KEY",
            "MISTRAL_BASE_URL",
        ),
        spec(
            "xai",
            "xAI",
            Protocol::OpenAi,
            "https://api.x.ai/v1",
            "XAI_API_KEY",
            "XAI_BASE_URL",
        ),
        spec(
            "deepinfra",
            "DeepInfra",
            Protocol::OpenAi,
            "https://api.deepinfra.com/v1/openai",
            "DEEPINFRA_API_KEY",
            "DEEPINFRA_BASE_URL",
        ),
        spec(
            "cerebras",
            "Cerebras",
            Protocol::OpenAi,
            "https://api.cerebras.ai/v1",
            "CEREBRAS_API_KEY",
            "CEREBRAS_BASE_URL",
        ),
        spec(
            "together",
            "Together AI",
            Protocol::OpenAi,
            "https://api.together.xyz/v1",
            "TOGETHER_API_KEY",
            "TOGETHER_BASE_URL",
        ),
        spec(
            "perplexity",
            "Perplexity",
            Protocol::OpenAi,
            "https://api.perplexity.ai",
            "PERPLEXITY_API_KEY",
            "PERPLEXITY_BASE_URL",
        ),
        spec(
            "venice",
            "Venice",
            Protocol::OpenAi,
            "https://api.venice.ai/api/v1",
            "VENICE_API_KEY",
            "VENICE_BASE_URL",
        ),
        spec(
            "dashscope",
            "Alibaba DashScope",
            Protocol::OpenAi,
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
            "DASHSCOPE_API_KEY",
            "DASHSCOPE_BASE_URL",
        ),
        spec(
            "vercel",
            "Vercel AI Gateway",
            Protocol::OpenAi,
            "https://ai-gateway.vercel.sh/v1",
            "VERCEL_API_KEY",
            "VERCEL_BASE_URL",
        ),
        spec(
            "custom",
            "Custom OpenAI-compatible",
            Protocol::OpenAi,
            "",
            "ARCHPILOT_API_KEY",
            "ARCHPILOT_BASE_URL",
        ),
        spec(
            "azure",
            "Azure OpenAI",
            Protocol::Azure,
            "",
            "AZURE_OPENAI_API_KEY",
            "AZURE_OPENAI_ENDPOINT",
        ),
        spec(
            "anthropic",
            "Anthropic",
            Protocol::Anthropic,
            "https://api.anthropic.com/v1",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_BASE_URL",
        ),
        spec(
            "google",
            "Google Gemini",
            Protocol::Gemini,
            "https://generativelanguage.googleapis.com/v1beta",
            "GOOGLE_API_KEY",
            "GOOGLE_BASE_URL",
        ),
        spec(
            "cohere",
            "Cohere",
            Protocol::Cohere,
            "https://api.cohere.com/v2",
            "COHERE_API_KEY",
            "COHERE_BASE_URL",
        ),
        ProviderSpec {
            id: "ollama",
            name: "Ollama",
            protocol: Protocol::Ollama,
            base_url: "http://127.0.0.1:11434",
            credential_env: None,
            base_url_env: Some("OLLAMA_BASE_URL"),
        },
        ProviderSpec {
            id: "bedrock",
            name: "AWS Bedrock",
            protocol: Protocol::Bedrock,
            base_url: "",
            credential_env: None,
            base_url_env: None,
        },
    ]
}

fn spec(
    id: &'static str,
    name: &'static str,
    protocol: Protocol,
    base_url: &'static str,
    credential_env: &'static str,
    base_url_env: &'static str,
) -> ProviderSpec {
    ProviderSpec {
        id,
        name,
        protocol,
        base_url,
        credential_env: Some(credential_env),
        base_url_env: Some(base_url_env),
    }
}

fn sse_events(response: Response, decode: fn(&Value) -> Vec<ModelEvent>) -> EventStream {
    Box::pin(try_stream! {
        let mut bytes = response.bytes_stream();
        let mut buffer = String::new();
        while let Some(chunk) = bytes.next().await {
            buffer.push_str(&String::from_utf8_lossy(&chunk?));
            while let Some(boundary) = buffer.find("\n\n") {
                let frame = buffer[..boundary].to_owned();
                buffer.drain(..boundary + 2);
                let data = frame
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect::<Vec<_>>()
                    .join("\n");
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                let value: Value = serde_json::from_str(&data)?;
                for event in decode(&value) {
                    yield event;
                }
            }
        }
        yield ModelEvent::Finished { reason: None };
    })
}

fn json_line_events(response: Response, decode: fn(&Value) -> Vec<ModelEvent>) -> EventStream {
    Box::pin(try_stream! {
        let mut bytes = response.bytes_stream();
        let mut buffer = String::new();
        while let Some(chunk) = bytes.next().await {
            buffer.push_str(&String::from_utf8_lossy(&chunk?));
            while let Some(boundary) = buffer.find('\n') {
                let line = buffer[..boundary].trim().to_owned();
                buffer.drain(..=boundary);
                if line.is_empty() {
                    continue;
                }
                let value: Value = serde_json::from_str(&line)?;
                for event in decode(&value) {
                    yield event;
                }
            }
        }
        yield ModelEvent::Finished { reason: None };
    })
}

fn decode_openai(value: &Value) -> Vec<ModelEvent> {
    let mut events = Vec::new();
    if let Some(text) = value
        .pointer("/choices/0/delta/content")
        .and_then(Value::as_str)
    {
        events.push(ModelEvent::TextDelta(text.to_owned()));
    }
    if let Some(reasoning) = value
        .pointer("/choices/0/delta/reasoning_content")
        .or_else(|| value.pointer("/choices/0/delta/reasoning"))
        .and_then(Value::as_str)
    {
        events.push(ModelEvent::ReasoningDelta(reasoning.to_owned()));
    }
    for call in value
        .pointer("/choices/0/delta/tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        events.push(ModelEvent::ToolCallDelta {
            index: call["index"].as_u64().unwrap_or_default() as usize,
            id: call["id"].as_str().map(str::to_owned),
            name: call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .map(str::to_owned),
            arguments: call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        });
    }
    if let Some(usage) = value.get("usage") {
        events.push(ModelEvent::Usage {
            input_tokens: usage["prompt_tokens"].as_u64().unwrap_or_default(),
            output_tokens: usage["completion_tokens"].as_u64().unwrap_or_default(),
        });
    }
    if let Some(reason) = value
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
    {
        events.push(ModelEvent::Finished {
            reason: Some(reason.to_owned()),
        });
    }
    events
}

fn decode_anthropic(value: &Value) -> Vec<ModelEvent> {
    let mut events = Vec::new();
    if value["type"] == "content_block_delta" {
        if let Some(text) = value.pointer("/delta/text").and_then(Value::as_str) {
            events.push(ModelEvent::TextDelta(text.to_owned()));
        }
        if let Some(partial) = value.pointer("/delta/partial_json").and_then(Value::as_str) {
            events.push(ModelEvent::ToolCallDelta {
                index: value["index"].as_u64().unwrap_or_default() as usize,
                id: None,
                name: None,
                arguments: partial.to_owned(),
            });
        }
    }
    if value["type"] == "content_block_start"
        && value.pointer("/content_block/type") == Some(&Value::String("tool_use".to_owned()))
    {
        events.push(ModelEvent::ToolCallDelta {
            index: value["index"].as_u64().unwrap_or_default() as usize,
            id: value
                .pointer("/content_block/id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            name: value
                .pointer("/content_block/name")
                .and_then(Value::as_str)
                .map(str::to_owned),
            arguments: String::new(),
        });
    }
    if let Some(usage) = value.get("usage") {
        events.push(ModelEvent::Usage {
            input_tokens: usage["input_tokens"].as_u64().unwrap_or_default(),
            output_tokens: usage["output_tokens"].as_u64().unwrap_or_default(),
        });
    }
    events
}

fn decode_gemini(value: &Value) -> Vec<ModelEvent> {
    let mut events = Vec::new();
    for part in value
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(text) = part["text"].as_str() {
            events.push(ModelEvent::TextDelta(text.to_owned()));
        }
        if let Some(call) = part.get("functionCall") {
            events.push(ModelEvent::ToolCallDelta {
                index: 0,
                id: None,
                name: call["name"].as_str().map(str::to_owned),
                arguments: call["args"].to_string(),
            });
        }
    }
    if let Some(usage) = value.get("usageMetadata") {
        events.push(ModelEvent::Usage {
            input_tokens: usage["promptTokenCount"].as_u64().unwrap_or_default(),
            output_tokens: usage["candidatesTokenCount"].as_u64().unwrap_or_default(),
        });
    }
    events
}

fn decode_ollama(value: &Value) -> Vec<ModelEvent> {
    let mut events = Vec::new();
    if let Some(text) = value.pointer("/message/content").and_then(Value::as_str) {
        if !text.is_empty() {
            events.push(ModelEvent::TextDelta(text.to_owned()));
        }
    }
    if value["done"].as_bool() == Some(true) {
        events.push(ModelEvent::Usage {
            input_tokens: value["prompt_eval_count"].as_u64().unwrap_or_default(),
            output_tokens: value["eval_count"].as_u64().unwrap_or_default(),
        });
        events.push(ModelEvent::Finished {
            reason: value["done_reason"].as_str().map(str::to_owned),
        });
    }
    events
}

fn decode_cohere(value: &Value) -> Vec<ModelEvent> {
    let mut events = Vec::new();
    if value["type"] == "content-delta" {
        if let Some(text) = value
            .pointer("/delta/message/content/text")
            .and_then(Value::as_str)
        {
            events.push(ModelEvent::TextDelta(text.to_owned()));
        }
    }
    if value["type"] == "message-end" {
        events.push(ModelEvent::Usage {
            input_tokens: value
                .pointer("/delta/usage/tokens/input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
            output_tokens: value
                .pointer("/delta/usage/tokens/output_tokens")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
        });
    }
    events
}

fn redact_error(message: &str) -> String {
    let mut value = message.chars().take(2_000).collect::<String>();
    for name in catalog().into_iter().filter_map(|spec| spec.credential_env) {
        if let Ok(secret) = env::var(name) {
            if secret.len() >= 8 {
                value = value.replace(&secret, "[REDACTED]");
            }
        }
    }
    value
}

#[must_use]
pub fn available_providers() -> BTreeMap<String, bool> {
    catalog()
        .into_iter()
        .map(|spec| {
            let available = spec.protocol == Protocol::Ollama
                || spec
                    .credential_env
                    .is_some_and(|name| env::var_os(name).is_some());
            (spec.id.to_owned(), available)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_unique_provider_ids() {
        let catalog = catalog();
        let unique = catalog
            .iter()
            .map(|spec| spec.id)
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(catalog.len(), unique.len());
    }

    #[test]
    fn openai_decoder_reconstructs_text_and_tools() {
        let events = decode_openai(
            &json!({"choices":[{"delta":{"content":"hi","tool_calls":[{"index":0,"id":"x","function":{"name":"impact","arguments":"{\\\""}}]}}]}),
        );
        assert!(matches!(&events[0], ModelEvent::TextDelta(value) if value == "hi"));
        assert!(
            matches!(&events[1], ModelEvent::ToolCallDelta { name: Some(name), .. } if name == "impact")
        );
    }
}
