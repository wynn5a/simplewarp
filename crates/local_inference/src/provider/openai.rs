//! The OpenAI Chat Completions API.
//!
//! This schema also covers OpenRouter, Google's OpenAI-compatible endpoint, and local servers
//! such as Ollama, LM Studio, and vLLM, so it is the fallback for any custom endpoint.
//!
//! Reference shape of a streaming reply:
//!
//! ```text
//! data: {"choices":[{"delta":{"content":"Hello"}}]}
//! data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1",
//!        "function":{"name":"grep","arguments":"{\"queries\""}}]}}]}
//! data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}
//! data: {"choices":[],"usage":{"prompt_tokens":812,"completion_tokens":40}}
//! data: [DONE]
//! ```

use serde_json::{Value, json};

use crate::config::ProviderTarget;
use crate::convert::Turn;
use crate::prompt::Prompt;
use crate::provider::{Delta, StopReason, TokenUsage};
use crate::tools::ToolSchema;

pub fn headers(target: &ProviderTarget) -> Vec<(&'static str, String)> {
    vec![("authorization", format!("Bearer {}", target.api_key))]
}

/// OpenAI caches a request prefix of 1024 tokens or more on its own, with no marker to set. All
/// that matters is that the prefix stays the same from one request to the next, which is why the
/// current state goes at the very end. See [`Prompt`].
///
/// A prompt's `max_output_tokens` is not sent: OpenAI's reasoning models reject `max_tokens`, even
/// behind a custom endpoint, and their `max_completion_tokens` counts reasoning too, so a cap that
/// fits a summary can be spent on thinking alone.
pub fn build_body(
    target: &ProviderTarget,
    prompt: &Prompt,
    turns: &[Turn],
    tools: &[ToolSchema],
) -> Value {
    let mut messages = vec![json!({ "role": "system", "content": prompt.system })];
    for turn in turns {
        push_messages(&mut messages, turn, target.is_custom);
    }
    push_current_state(&mut messages, &prompt.current_state);

    let tools = tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.input_schema,
                },
            })
        })
        .collect::<Vec<_>>();

    let mut body = json!({
        "model": target.model,
        "stream": true,
        "stream_options": { "include_usage": true },
        "messages": messages,
    });
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
    }
    body
}

fn push_messages(messages: &mut Vec<Value>, turn: &Turn, is_custom: bool) {
    match turn {
        Turn::User(text) => messages.push(json!({ "role": "user", "content": text })),
        Turn::Assistant {
            text,
            reasoning,
            tool_calls,
        } => {
            let mut message = json!({ "role": "assistant" });
            // The API rejects an assistant message with neither content nor tool calls, so an
            // empty text still goes out as an explicit null when tool calls are present.
            message["content"] = if text.is_empty() {
                Value::Null
            } else {
                Value::String(text.clone())
            };
            if !tool_calls.is_empty() {
                message["tool_calls"] = Value::Array(
                    tool_calls
                        .iter()
                        .map(|call| {
                            json!({
                                "id": call.id,
                                "type": "function",
                                "function": {
                                    "name": call.name,
                                    // The API takes the arguments as a JSON string, not an object.
                                    "arguments": call.arguments.to_string(),
                                },
                            })
                        })
                        .collect(),
                );
                // A reasoning model in thinking mode can refuse a conversation where an assistant
                // message that called a tool arrives without the thinking that led to the call.
                // DeepSeek behind a LiteLLM gateway answers 400 with
                // "`reasoning_content` in the thinking mode must be passed back to the API".
                //
                // The field only has to be present: an empty string is accepted, so a reply that
                // streamed no thinking still round-trips. It is sent to custom endpoints only,
                // because it is outside the official schema and a first-party provider may
                // reject an unknown message field.
                if is_custom {
                    message["reasoning_content"] = Value::String(reasoning.clone());
                }
            }
            messages.push(message);
        }
        // Each tool result is its own message, unlike Anthropic, which groups them.
        Turn::ToolResults(results) => {
            for result in results {
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": result.id,
                    "content": result.content,
                }));
            }
        }
    }
}

/// Adds the current state to the last user message, or after the tool results when the
/// conversation ends with them.
///
/// It is not sent as a second user message in a row, because the chat template of some local
/// models requires the roles to alternate.
fn push_current_state(messages: &mut Vec<Value>, current_state: &str) {
    if current_state.is_empty() {
        return;
    }
    match messages.last_mut() {
        Some(last) if last["role"] == "user" => {
            if let Some(text) = last["content"].as_str() {
                last["content"] = Value::String(format!("{text}\n\n{current_state}"));
            }
        }
        _ => messages.push(json!({ "role": "user", "content": current_state })),
    }
}

pub fn parse_event(data: &str) -> Vec<Delta> {
    if data.trim() == "[DONE]" {
        // The reply already ended with a `finish_reason`. A second stop here would end it twice.
        return Vec::new();
    }
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return Vec::new();
    };

    // Not part of the OpenAI schema, but OpenRouter and several compatible servers report a failure
    // after the stream opened as a chunk with an `error` object.
    let error = &value["error"];
    if error.is_object() {
        let code = match &error["code"] {
            Value::String(code) => code.clone(),
            Value::Number(code) => code.to_string(),
            _ => error["type"].as_str().unwrap_or_default().to_string(),
        };
        let message = error["message"]
            .as_str()
            .filter(|message| !message.is_empty())
            .unwrap_or("the reply failed without an error message")
            .to_string();
        return vec![Delta::Error { code, message }];
    }

    let mut deltas = Vec::new();
    // The usage chunk comes last and usually has no choices, but some servers attach `usage` to
    // the chunk that carries the `finish_reason`.
    if let Some(usage) = usage(&value["usage"]) {
        deltas.push(Delta::Usage(usage));
    }

    let Some(choice) = value["choices"]
        .as_array()
        .and_then(|choices| choices.first())
    else {
        return deltas;
    };
    let delta = &choice["delta"];

    if let Some(text) = delta["content"].as_str()
        && !text.is_empty()
    {
        deltas.push(Delta::Text(text.to_string()));
    }

    // Not part of the OpenAI schema, but OpenRouter and several local servers put reasoning here.
    if let Some(text) = delta["reasoning"]
        .as_str()
        .or(delta["reasoning_content"].as_str())
        && !text.is_empty()
    {
        deltas.push(Delta::Reasoning(text.to_string()));
    }

    if let Some(calls) = delta["tool_calls"].as_array() {
        for call in calls {
            let index = call["index"].as_u64().unwrap_or(0) as usize;
            let function = &call["function"];
            // A call opens with an id and a name, then streams its arguments in later events
            // that carry the index alone.
            if let (Some(id), Some(name)) = (call["id"].as_str(), function["name"].as_str()) {
                deltas.push(Delta::ToolCallStart {
                    index,
                    id: id.to_string(),
                    name: name.to_string(),
                });
            }
            if let Some(fragment) = function["arguments"].as_str()
                && !fragment.is_empty()
            {
                deltas.push(Delta::ToolCallArguments {
                    index,
                    fragment: fragment.to_string(),
                });
            }
        }
    }

    if let Some(reason) = choice["finish_reason"].as_str() {
        deltas.push(Delta::Stop(stop_reason(reason)));
    }

    deltas
}

fn usage(usage: &Value) -> Option<TokenUsage> {
    if !usage.is_object() {
        return None;
    }
    let count = |value: &Value| value.as_u64().unwrap_or(0) as u32;
    Some(TokenUsage {
        input: count(&usage["prompt_tokens"]),
        output: count(&usage["completion_tokens"]),
        cache_read: count(&usage["prompt_tokens_details"]["cached_tokens"]),
        cache_write: 0,
        reasoning: count(&usage["completion_tokens_details"]["reasoning_tokens"]),
    })
}

fn stop_reason(reason: &str) -> StopReason {
    match reason {
        "stop" => StopReason::EndTurn,
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "length" => StopReason::MaxTokens,
        // Zhipu / z.ai.
        "model_context_window_exceeded" => StopReason::ContextWindowExceeded,
        _ => StopReason::Other,
    }
}

#[cfg(test)]
#[path = "openai_tests.rs"]
mod tests;
