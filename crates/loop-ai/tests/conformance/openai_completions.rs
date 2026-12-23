//! OpenAI Chat Completions (`/chat/completions`) through the shared scenarios.

use loop_ai::{
    InputModality, Model, ModelCost, OpenAICompletionsAdapter, SharedApiAdapter,
    API_OPENAI_COMPLETIONS,
};
use loop_test_support::RecordedRequest;
use serde_json::{json, Value};

use crate::harness::{self, Call, Caps, HttpFailure, WireFixture};

pub struct Completions;

fn chunk(delta: Value, finish: Option<&str>) -> String {
    harness::sse(
        None,
        &json!({
            "id": "chatcmpl-1",
            "model": "gpt-test",
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        }),
    )
}

fn text_chunks(chunks: &[&str]) -> String {
    chunks
        .iter()
        .map(|c| chunk(json!({"content": c}), None))
        .collect()
}

const DONE: &str = "data: [DONE]\n\n";

impl WireFixture for Completions {
    fn adapter(&self) -> SharedApiAdapter {
        harness::shared(OpenAICompletionsAdapter::new())
    }

    fn model(&self, base_url: &str) -> Model {
        Model {
            id: "gpt-test".into(),
            name: "GPT Test".into(),
            api: API_OPENAI_COMPLETIONS.into(),
            provider: harness::PROVIDER.into(),
            base_url: base_url.into(),
            reasoning: true,
            thinking_level_map: None,
            input: vec![InputModality::Text],
            cost: ModelCost::default(),
            context_window: 128_000,
            max_tokens: 4096,
            headers: None,
            compat: None,
        }
    }

    fn caps(&self) -> Caps {
        Caps {
            reasoning_signatures: false,
            cache_writes: false,
            stream_errors: true,
            reasoning_tokens: true,
        }
    }

    fn text(&self, chunks: &[&str]) -> String {
        format!(
            "{}{}{DONE}",
            text_chunks(chunks),
            chunk(json!({}), Some("stop"))
        )
    }

    fn max_tokens(&self, text: &str) -> String {
        format!(
            "{}{}{DONE}",
            text_chunks(&[text]),
            chunk(json!({}), Some("length"))
        )
    }

    fn tool_calls(&self, calls: &[Call]) -> String {
        let mut body = String::new();
        for (i, (id, name, args)) in calls.iter().enumerate() {
            body += &chunk(
                json!({"tool_calls": [{"index": i, "id": id, "type": "function",
                    "function": {"name": name, "arguments": ""}}]}),
                None,
            );
            // Arguments arrive in two pieces.
            let (a, b) = args.split_at(args.len() / 2);
            for piece in [a, b] {
                body += &chunk(
                    json!({"tool_calls": [{"index": i, "function": {"arguments": piece}}]}),
                    None,
                );
            }
        }
        body + &chunk(json!({}), Some("tool_calls")) + DONE
    }

    fn thinking(&self, thinking: &str, text: &str) -> String {
        let (a, b) = thinking.split_at(4);
        format!(
            "{}{}{}{}{DONE}",
            chunk(json!({"reasoning_content": a}), None),
            chunk(json!({"reasoning_content": b}), None),
            text_chunks(&[text]),
            chunk(json!({}), Some("stop"))
        )
    }

    fn usage(&self, text: &str) -> String {
        let prompt = harness::USAGE_INPUT + harness::USAGE_CACHE_READ;
        let usage = json!({
            "id": "chatcmpl-1",
            "choices": [],
            "usage": {
                "prompt_tokens": prompt,
                "completion_tokens": harness::USAGE_OUTPUT,
                "total_tokens": prompt + harness::USAGE_OUTPUT,
                "prompt_tokens_details": {"cached_tokens": harness::USAGE_CACHE_READ},
                "completion_tokens_details": {"reasoning_tokens": harness::USAGE_REASONING},
            },
        });
        format!(
            "{}{}{}{DONE}",
            text_chunks(&[text]),
            chunk(json!({}), Some("stop")),
            harness::sse(None, &usage)
        )
    }

    fn malformed(&self, chunks: &[&str]) -> String {
        let (first, rest) = chunks.split_first().unwrap();
        format!(
            "{}data: {{\"choices\": [{{\"delta\"\n\n{}{}{DONE}",
            text_chunks(&[first]),
            text_chunks(rest),
            chunk(json!({}), Some("stop"))
        )
    }

    fn stream_error(&self) -> Option<String> {
        let error = json!({
            "error": {"code": 502, "message": "mock provider failure"},
            "choices": [{"index": 0, "delta": {}, "finish_reason": "error"}],
        });
        Some(text_chunks(&["Hel"]) + &harness::sse(None, &error) + DONE)
    }

    fn http_error(&self, failure: HttpFailure) -> (u16, String) {
        let error = |status: u16, kind: &str, message: &str| {
            (
                status,
                json!({"error": {"message": message, "type": kind, "code": kind}}).to_string(),
            )
        };
        match failure {
            HttpFailure::Unauthorized => error(
                401,
                "invalid_api_key",
                "Incorrect API key provided: test-key***123.",
            ),
            HttpFailure::Forbidden => error(
                403,
                "model_not_found",
                "Project does not have access to model gpt-test",
            ),
            HttpFailure::RateLimited => error(
                429,
                "rate_limit_exceeded",
                "Rate limit reached for requests",
            ),
            HttpFailure::ServerError => error(500, "server_error", "The server had an error"),
            HttpFailure::ContextTooLong => error(
                400,
                "context_length_exceeded",
                "This model's maximum context length is 128000 tokens. However, your messages resulted in 130000 tokens.",
            ),
        }
    }

    fn api_key<'a>(&self, request: &'a RecordedRequest) -> Option<&'a str> {
        request.header("authorization")?.strip_prefix("Bearer ")
    }

    fn replayed_tool_calls(&self, body: &Value) -> Vec<(String, String, Value)> {
        messages(body)
            .filter_map(|m| m["tool_calls"].as_array())
            .flatten()
            .map(|c| {
                (
                    c["id"].as_str().unwrap_or_default().to_string(),
                    c["function"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    serde_json::from_str(c["function"]["arguments"].as_str().unwrap_or("null"))
                        .unwrap_or(Value::Null),
                )
            })
            .collect()
    }

    fn tool_results(&self, body: &Value) -> Vec<(String, String)> {
        messages(body)
            .filter(|m| m["role"] == "tool")
            .map(|m| {
                (
                    m["tool_call_id"].as_str().unwrap_or_default().to_string(),
                    m["content"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    fn replayed_signatures(&self, _body: &Value) -> Vec<String> {
        // Chat Completions has no reasoning signatures to send back.
        Vec::new()
    }
}

fn messages(body: &Value) -> impl Iterator<Item = &Value> {
    body["messages"].as_array().into_iter().flatten()
}

crate::conformance_suite!(Completions);

#[tokio::test]
async fn mid_stream_errors_keep_partial_text() {
    let cases = [
        (
            Completions.stream_error().unwrap(),
            Some("error"),
            "HTTP 502 Bad Gateway: mock provider failure",
        ),
        (
            text_chunks(&["Hel"]) + &chunk(json!({}), Some("error")) + DONE,
            Some("error"),
            "model stream error: the response failed",
        ),
        (
            text_chunks(&["Hel"])
                + &harness::sse(None, &json!({"error": {"message": "upstream failed"}}))
                + DONE,
            None,
            "model stream error: upstream failed",
        ),
        (
            chunk(json!({"content":"Hel"}), Some("content_filter"))
                + &harness::sse(None, &json!({"error": {"message": "upstream failed"}}))
                + DONE,
            Some("content_filter"),
            "model stream error: upstream failed",
        ),
    ];
    for (body, raw_stop_reason, message) in cases {
        let rig = harness::Rig::sse(&Completions, body);
        let run = rig
            .run(
                &loop_ai::Context::default(),
                loop_ai::SimpleStreamOptions::default(),
            )
            .await;
        assert_eq!(run.message.stop_reason, loop_ai::StopReason::Error);
        assert_eq!(run.message.raw_stop_reason.as_deref(), raw_stop_reason);
        assert_eq!(run.message.error_message.as_deref(), Some(message));
        assert_eq!(run.text(), "Hel");
    }
}

async fn run_filtered(body: String, expected_text: &str) -> harness::Run {
    let rig = harness::Rig::sse(&Completions, body + DONE);
    let run = rig.run(&Default::default(), Default::default()).await;
    harness::assert_contract(&run, &rig.model);
    assert_eq!(run.message.stop_reason, loop_ai::StopReason::Error);
    assert_eq!(
        run.message.raw_stop_reason.as_deref(),
        Some("content_filter")
    );
    assert_eq!(
        run.message.error_message.as_deref(),
        Some("the response stopped early (content_filter)")
    );
    assert_eq!(run.text(), expected_text);
    run
}

#[tokio::test]
async fn content_filter_keeps_partial_text() {
    run_filtered(
        text_chunks(&["Partial answer"]) + &chunk(json!({}), Some("content_filter")),
        "Partial answer",
    )
    .await;
}

#[tokio::test]
async fn content_filter_without_text_reports_the_reason() {
    run_filtered(chunk(json!({}), Some("content_filter")), "").await;
}

#[tokio::test]
async fn refusal_streams_as_text() {
    let body = chunk(
        json!({"role":"assistant","content":null,"refusal":"Provider"}),
        None,
    ) + &chunk(json!({"refusal":" "}), None)
        + &chunk(json!({"refusal":"declines this request."}), Some("stop"))
        + DONE;
    let rig = harness::Rig::sse(&Completions, body);
    let run = rig.run(&Default::default(), Default::default()).await;
    harness::assert_contract(&run, &rig.model);
    assert_eq!(
        run.text_deltas(),
        ["Provider", " ", "declines this request."]
    );
    assert_eq!(run.text(), "Provider declines this request.");
    assert_eq!(run.message.stop_reason, loop_ai::StopReason::Stop);
    assert_eq!(run.message.raw_stop_reason.as_deref(), Some("stop"));
    assert_eq!(run.message.error_message, None);
}

#[tokio::test]
async fn content_filter_keeps_refusal_on_finish_frame() {
    run_filtered(
        chunk(
            json!({"content":"Partial. ", "refusal":"Declined."}),
            Some("content_filter"),
        ),
        "Partial. Declined.",
    )
    .await;
}

#[tokio::test]
async fn content_filter_survives_another_choices_stop() {
    let choices = json!({"choices": [
        {"index":0, "delta":{"content":"Partial"}, "finish_reason":"content_filter"},
        {"index":1, "delta":{}, "finish_reason":"stop"}
    ]});
    run_filtered(harness::sse(None, &choices), "Partial").await;
}

#[tokio::test]
async fn content_filter_keeps_trailing_usage() {
    let usage = json!({"choices":[], "usage":{"prompt_tokens":11, "completion_tokens":3}});
    let run = run_filtered(
        chunk(json!({}), Some("content_filter")) + &harness::sse(None, &usage),
        "",
    )
    .await;
    assert_eq!(run.message.usage.input, 11);
    assert_eq!(run.message.usage.output, 3);
    assert_eq!(run.message.usage.total_tokens, 14);
}

#[tokio::test]
async fn content_filter_explains_incomplete_tool_arguments() {
    let delta =
        json!({"tool_calls":[{"index":0,"id":"t","function":{"name":"noop","arguments":"{"}}]});
    run_filtered(
        chunk(delta, None) + &chunk(json!({}), Some("content_filter")),
        "",
    )
    .await;
}

#[tokio::test]
async fn premature_eof_keeps_reasoning_and_fails() {
    let rig = harness::Rig::sse(
        &Completions,
        chunk(json!({"reasoning_content":"partial"}), None),
    );
    let run = rig
        .run(
            &loop_ai::Context::default(),
            loop_ai::SimpleStreamOptions::default(),
        )
        .await;
    assert_eq!(run.message.stop_reason, loop_ai::StopReason::Error);
    assert_eq!(run.message.content.len(), 1);
}

#[tokio::test]
async fn incomplete_tool_arguments_are_never_successful() {
    let body = chunk(
        json!({"tool_calls":[{"index":0,"id":"t","function":{"name":"noop","arguments":"{\"x\":1"}}]}),
        Some("tool_calls"),
    ) + DONE;
    let rig = harness::Rig::sse(&Completions, body);
    let run = rig
        .run(
            &loop_ai::Context::default(),
            loop_ai::SimpleStreamOptions::default(),
        )
        .await;
    assert_eq!(run.message.stop_reason, loop_ai::StopReason::Error);
}
