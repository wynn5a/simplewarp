use super::*;

#[test]
fn an_anthropic_prompt_that_is_too_long_overflows() {
    let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 215032 tokens > 200000 maximum"},"request_id":"req_011CUz"}"#;
    assert!(is_overflow_response(400, body));
}

#[test]
fn an_openai_chat_completions_overflow_is_matched_by_its_code() {
    let body = r#"{"error":{"message":"This model's maximum context length is 128000 tokens. However, your messages resulted in 131072 tokens. Please reduce the length of the messages.","type":"invalid_request_error","param":"messages","code":"context_length_exceeded"}}"#;
    assert!(is_overflow_response(400, body));
}

#[test]
fn an_openai_responses_overflow_is_matched() {
    let body = r#"{"error":{"message":"Your input exceeds the context window of this model. Please adjust your input and try again.","type":"invalid_request_error","param":"input","code":"context_length_exceeded"}}"#;
    assert!(is_overflow_response(400, body));
}

#[test]
fn a_compatible_server_overflow_without_a_code_is_matched_by_its_wording() {
    let body = r#"{"object":"error","message":"This model's maximum context length is 32768 tokens. However, you requested 40100 tokens (36004 in the messages, 4096 in the completion). Please reduce the length of the messages or completion.","type":"BadRequestError","param":null,"code":400}"#;
    assert!(is_overflow_response(400, body));
}

#[test]
fn a_gemini_overflow_is_matched_in_an_array_body() {
    let body = r#"[{"error":{"code":400,"message":"The input token count (1196265) exceeds the maximum number of tokens allowed (1048575).","status":"INVALID_ARGUMENT"}}]"#;
    assert!(is_overflow_response(400, body));
}

#[test]
fn a_gemini_overflow_is_matched_in_an_object_body() {
    let body = r#"{"error":{"code":400,"message":"The input token count (1196265) exceeds the maximum number of tokens allowed (1048575).","status":"INVALID_ARGUMENT"}}"#;
    assert!(is_overflow_response(400, body));
}

#[test]
fn other_bad_requests_do_not_overflow() {
    for body in [
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"max_tokens: 200000 > 128000, which is the maximum allowed number of output tokens for claude-opus-5-5"}}"#,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.0.tool_result: unexpected `tool_use_id` found in `tool_result` blocks"}}"#,
        r#"{"error":{"message":"Invalid value for 'tool_choice'.","type":"invalid_request_error","param":"tool_choice","code":"invalid_value"}}"#,
        r#"{"error":{"message":"The model `gpt-9` does not exist or you do not have access to it.","type":"invalid_request_error","param":null,"code":"model_not_found"}}"#,
        r#"[{"error":{"code":400,"message":"API key not valid. Please pass a valid API key.","status":"INVALID_ARGUMENT"}}]"#,
        "not json, but says prompt is too long",
        "",
    ] {
        assert!(!is_overflow_response(400, body), "{body}");
    }
}

#[test]
fn other_statuses_do_not_overflow() {
    let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 215032 tokens > 200000 maximum"}}"#;
    for status in [401, 429, 500, 529] {
        assert!(!is_overflow_response(status, body), "{status}");
    }
}

#[test]
fn an_in_stream_error_overflows_by_code_or_wording() {
    assert!(is_overflow_error(
        "context_length_exceeded",
        "Your input exceeds the context window of this model."
    ));
    assert!(is_overflow_error(
        "",
        "This model's maximum context length is 65536 tokens."
    ));
    assert!(!is_overflow_error(
        "server_error",
        "The server had an error."
    ));
    assert!(!is_overflow_error(
        "rate_limit_exceeded",
        "Rate limit reached."
    ));
}

#[test]
fn an_older_anthropic_input_and_max_tokens_overflow_is_matched() {
    let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"input length and `max_tokens` exceed context limit: 188240 + 21333 > 200000, decrease input length or `max_tokens` and try again"}}"#;
    assert!(is_overflow_response(400, body));
}

#[test]
fn an_overflow_is_matched_in_each_providers_wording() {
    for message in [
        "Prompt exceeds max length",
        "Prompt 超长",
        "Request 181818 input tokens exceeds the model's maximum context length 202752",
        "This model's maximum prompt length is 131072 but the request contains 537812 tokens",
        "Please reduce the length of the messages or completion.",
        "the request exceeds the available context size, try increasing it",
        "tokens to keep from the initial prompt is greater than the context length",
        "prompt token count of 140000 exceeds the limit of 128000",
        "invalid params, context window exceeds limit",
        "Your request exceeded model token limit: 262144 (requested: 300000)",
        "Prompt contains 140000 tokens, too large for model with 131072 maximum context length",
        "prompt too long; exceeded max context length by 100 tokens",
        "Input is too long for requested model.",
    ] {
        let nested = serde_json::json!({"error": {"message": message}}).to_string();
        assert!(is_overflow_response(400, &nested), "{message}");
        let bare = serde_json::json!({"error": message}).to_string();
        assert!(is_overflow_response(400, &bare), "{message}");
    }
}

#[test]
fn a_zhipu_overflow_is_matched_by_its_code() {
    assert!(is_overflow_response(
        400,
        r#"{"error":{"code":"1261","message":"reworded"}}"#
    ));
    assert!(!is_overflow_response(
        400,
        r#"{"error":{"code":"1210","message":"Invalid API parameter, please check the documentation."}}"#
    ));
}

#[test]
fn a_request_that_is_too_large_overflows_unless_it_was_throttled() {
    assert!(is_overflow_response(
        413,
        r#"{"type":"error","error":{"type":"request_too_large","message":"Request exceeds the maximum size"}}"#
    ));
    assert!(is_overflow_response(413, ""));
    assert!(!is_overflow_response(
        413,
        r#"{"error":{"message":"Request too large for model `m` on tokens per minute (TPM): Limit 6000, Requested 9000, please reduce your message size and try again.","type":"tokens","code":"rate_limit_exceeded"}}"#
    ));
}

#[test]
fn a_throttled_request_does_not_overflow() {
    for message in [
        "ThrottlingException: Too many tokens, please wait before trying again.",
        "Rate limit reached: token limit exceeded",
        "Too many tokens per day",
    ] {
        let body = serde_json::json!({"error": {"message": message}}).to_string();
        assert!(!is_overflow_response(400, &body), "{message}");
        assert!(!is_overflow_error("", message), "{message}");
    }
}
