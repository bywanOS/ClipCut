//! AI providers for moment picking and subtitle translation:
//! Gemini, OpenRouter and Groq.
//!
//! Gemini speaks its own generateContent shape; OpenRouter and Groq
//! both speak OpenAI-compatible chat completions. One entry point,
//! [`chat_completion`], hides that: a prompt in, the model's text
//! out. [`list_models`] loads the model ids a key can use, for the
//! Settings model picker.
//!
//! Keys travel in headers (`x-goog-api-key` / `Authorization: Bearer`)
//! and are never logged or put in URLs.

use std::time::Duration;

use crate::moments::DEFAULT_GEMINI_MODEL;
use crate::options::AiProvider;

const TIMEOUT: Duration = Duration::from_secs(120);
const GEMINI_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";
const OPENROUTER_BASE: &str = "https://openrouter.ai/api/v1";
const GROQ_BASE: &str = "https://api.groq.com/openai/v1";

/// Send one prompt to the provider's model and return the reply text.
/// An empty `model` uses the provider's default. The prompt is
/// expected to ask for JSON itself; providers are not forced into a
/// JSON mode because not every model behind OpenRouter accepts one.
pub fn chat_completion(
    provider: AiProvider,
    api_key: &str,
    model: &str,
    prompt: &str,
) -> Result<String, String> {
    let api_key = api_key.trim();
    if api_key.is_empty() {
        return Err(format!(
            "kunci API {} belum diisi di Pengaturan",
            provider.id()
        ));
    }
    let model = if model.trim().is_empty() {
        provider.default_model()
    } else {
        model.trim()
    };
    match provider {
        AiProvider::Gemini => gemini_chat(api_key, model, prompt),
        AiProvider::OpenRouter => {
            openai_chat(OPENROUTER_BASE, "OpenRouter", api_key, model, prompt)
        }
        AiProvider::Groq => openai_chat(GROQ_BASE, "Groq", api_key, model, prompt),
    }
}

/// The model ids this key can use, for the Settings picker. Gemini's
/// list is filtered to models that support generateContent and the
/// `models/` prefix is stripped, so ids can go straight back into
/// [`chat_completion`].
pub fn list_models(provider: AiProvider, api_key: &str) -> Result<Vec<String>, String> {
    let api_key = api_key.trim();
    match provider {
        AiProvider::Gemini => {
            if api_key.is_empty() {
                return Err("kunci API gemini belum diisi di Pengaturan".to_owned());
            }
            let body = get_json(
                &format!("{GEMINI_BASE}/models?pageSize=200"),
                "Gemini",
                &[("x-goog-api-key", api_key)],
            )?;
            parse_gemini_models(&body)
        }
        AiProvider::OpenRouter => {
            // OpenRouter's catalogue is public; the key is sent when
            // there is one so account-scoped models show too.
            let headers: Vec<(&str, String)> = if api_key.is_empty() {
                Vec::new()
            } else {
                vec![("Authorization", format!("Bearer {api_key}"))]
            };
            let borrowed: Vec<(&str, &str)> = headers
                .iter()
                .map(|(name, value)| (*name, value.as_str()))
                .collect();
            let body = get_json(
                &format!("{OPENROUTER_BASE}/models"),
                "OpenRouter",
                &borrowed,
            )?;
            parse_openai_models(&body)
        }
        AiProvider::Groq => {
            if api_key.is_empty() {
                return Err("kunci API groq belum diisi di Pengaturan".to_owned());
            }
            let auth = format!("Bearer {api_key}");
            let body = get_json(
                &format!("{GROQ_BASE}/models"),
                "Groq",
                &[("Authorization", auth.as_str())],
            )?;
            parse_openai_models(&body)
        }
    }
}

/// Parse Gemini's `GET /v1beta/models` body into usable model ids.
pub fn parse_gemini_models(body: &str) -> Result<Vec<String>, String> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| format!("Gemini returned invalid JSON: {error}"))?;
    let models = value
        .get("models")
        .and_then(|models| models.as_array())
        .ok_or_else(|| "Gemini returned no models list".to_owned())?;
    let mut ids: Vec<String> = models
        .iter()
        .filter(|model| {
            model
                .get("supportedGenerationMethods")
                .and_then(|methods| methods.as_array())
                .is_some_and(|methods| {
                    methods
                        .iter()
                        .any(|method| method.as_str() == Some("generateContent"))
                })
        })
        .filter_map(|model| model.get("name").and_then(|name| name.as_str()))
        .map(|name| name.strip_prefix("models/").unwrap_or(name).to_owned())
        .collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// Parse an OpenAI-compatible `GET /models` body (OpenRouter, Groq)
/// into model ids.
pub fn parse_openai_models(body: &str) -> Result<Vec<String>, String> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| format!("provider returned invalid JSON: {error}"))?;
    let data = value
        .get("data")
        .and_then(|data| data.as_array())
        .ok_or_else(|| "provider returned no models list".to_owned())?;
    let mut ids: Vec<String> = data
        .iter()
        .filter_map(|model| model.get("id").and_then(|id| id.as_str()))
        .map(str::to_owned)
        .collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// Parse an OpenAI-compatible chat completions body into the first
/// choice's message text.
pub fn parse_openai_chat(body: &str) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| format!("provider returned invalid JSON: {error}"))?;
    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(|message| message.as_str())
            .unwrap_or("unknown error");
        return Err(format!("provider returned an error: {message}"));
    }
    value
        .get("choices")
        .and_then(|choices| choices.as_array())
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(|content| content.as_str())
        .map(str::to_owned)
        .ok_or_else(|| "provider returned no message text".to_owned())
}

/// Parse a Gemini generateContent body into the first candidate's text.
pub fn parse_gemini_chat(body: &str) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| format!("Gemini returned invalid JSON: {error}"))?;
    value
        .get("candidates")
        .and_then(|candidates| candidates.as_array())
        .and_then(|candidates| candidates.first())
        .and_then(|candidate| candidate.get("content"))
        .and_then(|content| content.get("parts"))
        .and_then(|parts| parts.as_array())
        .and_then(|parts| parts.first())
        .and_then(|part| part.get("text"))
        .and_then(|text| text.as_str())
        .map(str::to_owned)
        .ok_or_else(|| {
            "Gemini returned no text: the response had no candidates (the prompt may have been blocked)"
                .to_owned()
        })
}

fn gemini_chat(api_key: &str, model: &str, prompt: &str) -> Result<String, String> {
    let model = clipcut_speech::tts::normalize_gemini_model(Some(model), DEFAULT_GEMINI_MODEL);
    let url = format!("{GEMINI_BASE}/models/{model}:generateContent");
    let body = serde_json::json!({
        "contents": [{ "parts": [{ "text": prompt }] }],
        "generationConfig": {
            "responseMimeType": "application/json",
            "temperature": 0.3,
        },
    });
    let text = post_json(
        &url,
        "Gemini",
        &[("x-goog-api-key", api_key)],
        &body.to_string(),
    )?;
    parse_gemini_chat(&text)
}

fn openai_chat(
    base: &str,
    label: &str,
    api_key: &str,
    model: &str,
    prompt: &str,
) -> Result<String, String> {
    let body = serde_json::json!({
        "model": model,
        "messages": [{ "role": "user", "content": prompt }],
        "temperature": 0.3,
    });
    let auth = format!("Bearer {api_key}");
    let text = post_json(
        &format!("{base}/chat/completions"),
        label,
        &[("Authorization", auth.as_str())],
        &body.to_string(),
    )?;
    parse_openai_chat(&text)
}

fn post_json(
    url: &str,
    label: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Result<String, String> {
    let agent = ureq::AgentBuilder::new().timeout(TIMEOUT).build();
    let mut request = agent.post(url).set("Content-Type", "application/json");
    for (name, value) in headers {
        request = request.set(name, value);
    }
    read_response(request.send_string(body), label)
}

fn get_json(url: &str, label: &str, headers: &[(&str, &str)]) -> Result<String, String> {
    let agent = ureq::AgentBuilder::new().timeout(TIMEOUT).build();
    let mut request = agent.get(url);
    for (name, value) in headers {
        request = request.set(name, value);
    }
    read_response(request.call(), label)
}

fn read_response(
    response: Result<ureq::Response, ureq::Error>,
    label: &str,
) -> Result<String, String> {
    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let detail = response.into_string().unwrap_or_default();
            let detail: String = detail.chars().take(300).collect();
            return Err(format!("{label} API returned HTTP {code}: {detail}"));
        }
        Err(error) => return Err(format!("Failed to reach the {label} API: {error}")),
    };
    response
        .into_string()
        .map_err(|error| format!("Failed to read the {label} response: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_models_keep_only_generate_content_and_strip_the_prefix() {
        let body = r#"{"models":[
            {"name":"models/gemini-3.5-flash-lite","supportedGenerationMethods":["generateContent","countTokens"]},
            {"name":"models/text-embedding-004","supportedGenerationMethods":["embedContent"]},
            {"name":"models/gemini-2.5-pro","supportedGenerationMethods":["generateContent"]}
        ]}"#;
        assert_eq!(
            parse_gemini_models(body).expect("parse"),
            vec!["gemini-2.5-pro", "gemini-3.5-flash-lite"]
        );
        assert!(parse_gemini_models("{}").is_err());
        assert!(parse_gemini_models("bukan json").is_err());
    }

    #[test]
    fn openai_models_parse_openrouter_and_groq_shapes() {
        let openrouter = r#"{"data":[
            {"id":"google/gemini-2.5-flash","name":"Gemini 2.5 Flash"},
            {"id":"anthropic/claude-sonnet-4","name":"Claude Sonnet 4"}
        ]}"#;
        assert_eq!(
            parse_openai_models(openrouter).expect("parse"),
            vec!["anthropic/claude-sonnet-4", "google/gemini-2.5-flash"]
        );
        let groq = r#"{"object":"list","data":[
            {"id":"llama-3.3-70b-versatile","object":"model","owned_by":"Meta"},
            {"id":"whisper-large-v3","object":"model"}
        ]}"#;
        assert_eq!(
            parse_openai_models(groq).expect("parse"),
            vec!["llama-3.3-70b-versatile", "whisper-large-v3"]
        );
        assert!(parse_openai_models("{}").is_err());
    }

    #[test]
    fn openai_chat_reads_the_first_choice_and_surfaces_errors() {
        let body = r#"{"choices":[{"message":{"role":"assistant","content":"[{\"start\":1}]"}}]}"#;
        assert_eq!(parse_openai_chat(body).expect("parse"), "[{\"start\":1}]");
        let error = r#"{"error":{"message":"model not found","code":404}}"#;
        let message = parse_openai_chat(error).expect_err("error body");
        assert!(message.contains("model not found"), "{message}");
        assert!(parse_openai_chat(r#"{"choices":[]}"#).is_err());
    }

    #[test]
    fn gemini_chat_reads_the_first_candidate() {
        let body = r#"{"candidates":[{"content":{"parts":[{"text":"halo"}]}}]}"#;
        assert_eq!(parse_gemini_chat(body).expect("parse"), "halo");
        assert!(parse_gemini_chat(r#"{"candidates":[]}"#).is_err());
    }

    #[test]
    fn a_missing_key_fails_before_any_request() {
        for provider in [AiProvider::Gemini, AiProvider::OpenRouter, AiProvider::Groq] {
            let error = chat_completion(provider, "  ", "", "prompt").expect_err("no key");
            assert!(error.contains("belum diisi"), "{error}");
        }
        assert!(list_models(AiProvider::Gemini, "").is_err());
        assert!(list_models(AiProvider::Groq, "").is_err());
    }
}
