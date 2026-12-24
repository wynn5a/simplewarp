//! Recognizes a provider telling us the request did not fit in the model's context window.
//!
//! Providers report it as an ordinary 400 (some as a 413 or 422), or as an error event inside a
//! stream, with little but the error's code and wording to tell it from any other bad request. A
//! wrong match turns a fixable request error into a "context window exceeded" one, so a body is
//! matched only on a code or a phrase that means this failure.

use serde_json::Value;

/// The codes given only to a request that is too long: OpenAI's (Chat Completions and Responses),
/// and Zhipu's / z.ai's.
const OVERFLOW_CODES: [&str; 2] = ["context_length_exceeded", "1261"];

/// Wordings of a throttled request, some of which also talk about too many tokens.
const THROTTLED: [&str; 7] = [
    "rate limit",
    "rate_limit",
    "too many requests",
    "throttl",
    "per minute",
    "per day",
    "please wait",
];

/// True when an HTTP error response says the request exceeded the context window.
pub fn is_overflow_response(status: u16, body: &str) -> bool {
    let entries = error_entries(body);
    match status {
        400 | 422 => entries
            .iter()
            .any(|(code, message)| is_overflow_error(code, message)),
        // The request itself is too large, however the server words it. Groq also answers 413 when
        // a request goes over the tokens allowed per minute.
        413 => !entries
            .iter()
            .any(|(code, message)| is_throttled(code) || is_throttled(message)),
        _ => false,
    }
}

/// True when an error reported inside a stream says the request exceeded the context window.
pub fn is_overflow_error(code: &str, message: &str) -> bool {
    OVERFLOW_CODES.contains(&code) || (!is_throttled(message) && is_overflow_message(message))
}

fn is_throttled(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    THROTTLED.iter().any(|wording| text.contains(wording))
}

fn is_overflow_message(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    // Anthropic: "prompt is too long: 215000 tokens > 200000 maximum".
    message.starts_with("prompt is too long")
        // Anthropic, older models: "input length and `max_tokens` exceed context limit: 188240 +
        // 21333 > 200000, decrease input length or `max_tokens` and try again".
        || message.contains("exceed context limit")
        // OpenAI Chat Completions and OpenAI-compatible servers such as vLLM: "This model's
        // maximum context length is 128000 tokens. However, your messages resulted in ...". Mistral:
        // "Prompt contains 140000 tokens ... too large for model with 131072 maximum context
        // length".
        || message.contains("maximum context length")
        // OpenAI Responses: "Your input exceeds the context window of this model."
        || message.contains("exceeds the context window")
        // Gemini: "The input token count (1234567) exceeds the maximum number of tokens allowed
        // (1048576)."
        || (message.contains("input token count") && message.contains("exceeds the maximum"))
        // Zhipu / z.ai: "Prompt exceeds max length", or "Prompt 超长", when a gateway drops the code.
        || message.starts_with("prompt exceeds max length")
        || message.starts_with("prompt 超长")
        // Ollama: "prompt too long; exceeded max context length by 100 tokens".
        || message.starts_with("prompt too long")
        // xAI: "This model's maximum prompt length is 131072 but the request contains 537812 tokens".
        || message.contains("maximum prompt length is")
        // Groq: "Please reduce the length of the messages or completion."
        || message.contains("reduce the length of the messages")
        // Kimi: "Your request exceeded model token limit: 262144 (requested: 300000)".
        || message.contains("exceeded model token limit")
        // MiniMax: "invalid params, context window exceeds limit".
        || message.contains("context window exceeds limit")
        // GitHub Copilot: "prompt token count of 140000 exceeds the limit of 128000".
        || (message.contains("prompt token count") && message.contains("exceeds the limit"))
        // Amazon Bedrock: "Input is too long for requested model."
        || message.contains("input is too long for requested model")
        // llama.cpp: "the request exceeds the available context size, try increasing it".
        || message.contains("exceeds the available context size")
        // LM Studio: "... tokens to keep from the initial prompt is greater than the context length".
        || message.contains("greater than the context length")
        // Compatible servers that put the code, or a generic wording, in the message.
        || message.contains("context_length_exceeded")
        || message.contains("context length exceeded")
        || message.contains("model_context_window_exceeded")
        || message.contains("too many tokens")
        || message.contains("token limit exceeded")
}

/// The `(code, message)` of every error object in a body.
///
/// Providers nest the error differently: `{"error": {...}}` (OpenAI, Anthropic, Gemini), a bare
/// `{"code", "message"}` object (vLLM and other compatible servers), or a one-element array of
/// either (Gemini's OpenAI-compatible surface). Ollama and LM Studio give the message alone as
/// `{"error": "..."}`. A code may be a string or a number.
fn error_entries(body: &str) -> Vec<(String, String)> {
    let Ok(value) = serde_json::from_str::<Value>(body.trim()) else {
        return Vec::new();
    };
    let objects = match value {
        Value::Array(items) => items,
        other => vec![other],
    };
    objects
        .iter()
        .flat_map(|object| [&object["error"], object])
        .filter_map(|error| match error {
            Value::String(message) => Some((String::new(), message.clone())),
            Value::Object(error) => {
                let code = match error.get("code") {
                    Some(Value::String(code)) => code.clone(),
                    Some(Value::Number(code)) => code.to_string(),
                    _ => String::new(),
                };
                let message = error.get("message").and_then(Value::as_str);
                Some((code, message.unwrap_or_default().to_string()))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
#[path = "overflow_tests.rs"]
mod tests;
