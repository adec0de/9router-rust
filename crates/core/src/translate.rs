//! Translasi format antar API AI: OpenAI Chat Completions <-> Anthropic Messages,<br>
//! OpenAI <-> OpenAI Responses, OpenAI <-> Gemini native.
//! Gateway memakai modul ini agar client (Claude Code, Codex, OpenCode, …) bisa memakai
//! provider upstream apa pun tanpa peduli format aslinya. Konversi yang tidak terpetakan
//! dibuang secara eksplisit (bukan diam-diam dikarang).

use crate::error::{CoreError, CoreResult};
use serde_json::{json, Value};

/// Usage ternormalisasi dari respons upstream mana pun.
#[derive(Debug, Default, Clone, Copy)]
pub struct Usage {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
}

/// Ekstrak usage dari berbagai bentuk respons (OpenAI, Anthropic, Gemini, Responses).
pub fn extract_usage(v: &Value) -> Usage {
    let u = v.get("usage").cloned().unwrap_or(Value::Null);
    let num = |keys: &[&str]| -> i64 {
        for k in keys {
            if let Some(n) = u.get(*k).and_then(|x| x.as_i64()) {
                return n;
            }
        }
        0
    };
    let prompt = num(&[
        "prompt_tokens",
        "input_tokens",
        "promptTokenCount",
        "inputTokens",
    ]);
    let completion = num(&[
        "completion_tokens",
        "output_tokens",
        "candidatesTokenCount",
        "outputTokens",
    ]);
    let mut total = num(&["total_tokens", "totalTokenCount"]);
    if total == 0 {
        total = prompt + completion;
    }
    // Gemini: usageMetadata di level atas, promptTokenCount/candidatesTokenCount.
    let meta = v.get("usageMetadata").cloned().unwrap_or(Value::Null);
    let mnum = |keys: &[&str]| -> i64 {
        for k in keys {
            if let Some(n) = meta.get(*k).and_then(|x| x.as_i64()) {
                return n;
            }
        }
        0
    };
    Usage {
        prompt_tokens: if prompt == 0 {
            mnum(&["promptTokenCount"])
        } else {
            prompt
        },
        completion_tokens: if completion == 0 {
            mnum(&["candidatesTokenCount"])
        } else {
            completion
        },
        total_tokens: if total == 0 {
            mnum(&["totalTokenCount"])
        } else {
            total
        },
        cache_read_tokens: num(&[
            "cache_read_input_tokens",
            "cacheReadInputTokens",
            "cached_tokens",
        ]),
        cache_write_tokens: num(&["cache_creation_input_tokens", "cacheCreationInputTokens"]),
    }
}

/// Estimasi kasar token dari teks semua pesan (untuk /messages/count_tokens).
pub fn estimate_tokens_text(text: &str) -> i64 {
    crate::rtk::estimate_tokens(text)
}

/// Ambil teks dari content OpenAI (string atau array blok text/input_text).
pub fn content_to_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b.get("type").and_then(|v| v.as_str()) {
                Some("text") | Some("input_text") | Some("output_text") => b
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Konversi satu pesan OpenAI -> blok Anthropic (mengembalikan role + content blocks).
fn openai_message_to_anthropic(msg: &Value) -> Option<(String, Value)> {
    let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("user");
    if role == "system" {
        return None; // system dipisah oleh pemanggil
    }
    if role == "tool" {
        let text = content_to_text(msg.get("content").unwrap_or(&Value::Null));
        let tool_use_id = msg
            .get("tool_call_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        return Some((
            "user".into(),
            json!([{"type":"tool_result","tool_use_id":tool_use_id,"content":text}]),
        ));
    }
    let mut blocks: Vec<Value> = Vec::new();
    match msg.get("content") {
        Some(Value::String(text)) if !text.is_empty() => {
            blocks.push(json!({"type":"text","text":text}))
        }
        Some(Value::Array(parts)) => {
            for part in parts {
                match part.get("type").and_then(|v| v.as_str()) {
                    Some("text") | Some("input_text") => {
                        blocks.push(json!({"type":"text","text":part.get("text").and_then(|v| v.as_str()).unwrap_or("")}))
                    }
                    Some("image_url") => {
                        let url = part.pointer("/image_url/url").and_then(|v| v.as_str()).unwrap_or_default();
                        if let Some(data) = url.strip_prefix("data:") {
                            let (mime, b64) = data.split_once(';').map(|(m, rest)| (m.to_string(), rest.strip_prefix("base64,").unwrap_or(rest).to_string())).unwrap_or_default();
                            blocks.push(json!({"type":"image","source":{"type":"base64","media_type":mime,"data":b64}}));
                        } else if !url.is_empty() {
                            blocks.push(json!({"type":"image","source":{"type":"url","url":url}}));
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    if let Some(tool_calls) = msg.get("tool_calls").and_then(|v| v.as_array()) {
        for tc in tool_calls {
            let args_raw = tc
                .pointer("/function/arguments")
                .and_then(|v| v.as_str())
                .unwrap_or("{}");
            let args: Value = serde_json::from_str(args_raw).unwrap_or(json!({}));
            blocks.push(json!({
                "type":"tool_use",
                "id": tc.get("id").and_then(|v| v.as_str()).unwrap_or_default(),
                "name": tc.pointer("/function/name").and_then(|v| v.as_str()).unwrap_or_default(),
                "input": args
            }));
        }
    }
    if blocks.is_empty() {
        blocks.push(json!({"type":"text","text":""}));
    }
    Some((role.to_string(), Value::Array(blocks)))
}

/// Payload OpenAI chat -> payload Anthropic Messages untuk `model` upstream tertentu.
pub fn openai_to_anthropic(payload: &Value, upstream_model: &str) -> CoreResult<Value> {
    let messages = payload
        .get("messages")
        .and_then(|v| v.as_array())
        .ok_or_else(|| CoreError::InvalidModel("messages array required".into()))?;
    let mut system_parts: Vec<String> = Vec::new();
    let mut out_messages: Vec<Value> = Vec::new();
    for msg in messages {
        if msg.get("role").and_then(|v| v.as_str()) == Some("system") {
            system_parts.push(content_to_text(msg.get("content").unwrap_or(&Value::Null)));
            continue;
        }
        if let Some((role, content)) = openai_message_to_anthropic(msg) {
            out_messages.push(json!({"role": role, "content": content}));
        }
    }
    // Gabungkan pesan berurutan dengan role sama (Anthropic menolak role ganda berurutan).
    let mut merged: Vec<Value> = Vec::new();
    for m in out_messages {
        let role = m
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if let Some(last) = merged
            .last_mut()
            .filter(|l: &&mut Value| l.get("role").and_then(|v| v.as_str()) == Some(role.as_str()))
        {
            if let (Some(a), Some(b)) = (
                last.get_mut("content").and_then(|v| v.as_array_mut()),
                m.get("content").and_then(|v| v.as_array()),
            ) {
                a.extend(b.iter().cloned());
            }
            continue;
        }
        merged.push(m);
    }
    let max_tokens = payload
        .get("max_tokens")
        .or_else(|| payload.get("max_completion_tokens"))
        .and_then(|v| v.as_i64())
        .unwrap_or(4096);
    let mut req = json!({
        "model": upstream_model,
        "messages": merged,
        "max_tokens": max_tokens,
    });
    if !system_parts.is_empty() {
        req["system"] = Value::String(system_parts.join("\n\n"));
    }
    for key in ["temperature", "top_p", "stream", "stop"] {
        if let Some(v) = payload.get(key) {
            req[key] = v.clone();
        }
    }
    if let Some(stop) = payload.get("stop") {
        req["stop_sequences"] = match stop {
            Value::String(s) => json!([s.clone()]),
            Value::Array(a) => Value::Array(a.clone()),
            _ => stop.clone(),
        };
        req.as_object_mut().unwrap().remove("stop");
    }
    if let Some(tools) = payload.get("tools").and_then(|v| v.as_array()) {
        let converted: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let f = t.get("function")?;
                Some(json!({
                    "name": f.get("name").and_then(|v| v.as_str()).unwrap_or_default(),
                    "description": f.get("description").and_then(|v| v.as_str()).unwrap_or_default(),
                    "input_schema": f.get("parameters").cloned().unwrap_or(json!({"type":"object"}))
                }))
            })
            .collect();
        if !converted.is_empty() {
            req["tools"] = Value::Array(converted);
        }
    }
    Ok(req)
}

/// Respons Anthropic Messages -> OpenAI chat.completion.
pub fn anthropic_to_openai(resp: &Value, requested_model: &str) -> Value {
    let mut text = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    if let Some(blocks) = resp.get("content").and_then(|v| v.as_array()) {
        for b in blocks {
            match b.get("type").and_then(|v| v.as_str()) {
                Some("text") => text.push_str(b.get("text").and_then(|v| v.as_str()).unwrap_or_default()),
                Some("tool_use") => tool_calls.push(json!({
                    "id": b.get("id").and_then(|v| v.as_str()).unwrap_or_default(),
                    "type": "function",
                    "function": {
                        "name": b.get("name").and_then(|v| v.as_str()).unwrap_or_default(),
                        "arguments": b.get("input").map(|v| v.to_string()).unwrap_or_else(|| "{}".into())
                    }
                })),
                _ => {}
            }
        }
    }
    let finish = match resp.get("stop_reason").and_then(|v| v.as_str()) {
        Some("tool_use") => "tool_calls",
        Some("max_tokens") => "length",
        _ => "stop",
    };
    let usage = extract_usage(resp);
    let mut msg = json!({"role":"assistant","content": if text.is_empty() { Value::Null } else { Value::String(text) }});
    if !tool_calls.is_empty() {
        msg["tool_calls"] = Value::Array(tool_calls);
    }
    json!({
        "id": resp.get("id").and_then(|v| v.as_str()).unwrap_or("chatcmpl-9router").to_string(),
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": requested_model,
        "choices": [{"index":0,"message":msg,"finish_reason":finish}],
        "usage": {"prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"total_tokens":usage.total_tokens}
    })
}

/// Payload OpenAI chat -> OpenAI Responses request.
pub fn openai_to_responses(payload: &Value, upstream_model: &str) -> Value {
    let mut input: Vec<Value> = Vec::new();
    let mut instructions = String::new();
    if let Some(messages) = payload.get("messages").and_then(|v| v.as_array()) {
        for msg in messages {
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("user");
            let text = content_to_text(msg.get("content").unwrap_or(&Value::Null));
            if role == "system" {
                if !instructions.is_empty() {
                    instructions.push('\n');
                }
                instructions.push_str(&text);
            } else if role == "tool" {
                input.push(json!({"type":"function_call_output","call_id":msg.get("tool_call_id").and_then(|v| v.as_str()).unwrap_or_default(),"output":text}));
            } else {
                input.push(json!({"role":role,"content":[{"type": if role=="assistant" {"output_text"} else {"input_text"},"text":text}]}));
            }
        }
    }
    let mut req = json!({"model":upstream_model,"input":input});
    if !instructions.is_empty() {
        req["instructions"] = Value::String(instructions);
    }
    for key in ["temperature", "top_p", "stream", "tools", "tool_choice"] {
        if let Some(v) = payload.get(key) {
            req[key] = v.clone();
        }
    }
    if let Some(mt) = payload
        .get("max_tokens")
        .or_else(|| payload.get("max_completion_tokens"))
    {
        req["max_output_tokens"] = mt.clone();
    }
    req
}

/// Respons OpenAI Responses -> OpenAI chat.completion.
pub fn responses_to_openai(resp: &Value, requested_model: &str) -> Value {
    let mut text = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    if let Some(output) = resp.get("output").and_then(|v| v.as_array()) {
        for item in output {
            match item.get("type").and_then(|v| v.as_str()) {
                Some("function_call") => tool_calls.push(json!({
                    "id": item.get("call_id").and_then(|v| v.as_str()).unwrap_or_default(),
                    "type": "function",
                    "function": {
                        "name": item.get("name").and_then(|v| v.as_str()).unwrap_or_default(),
                        "arguments": item.get("arguments").and_then(|v| v.as_str()).unwrap_or("{}")
                    }
                })),
                _ => {
                    if let Some(content) = item.get("content").and_then(|v| v.as_array()) {
                        for c in content {
                            if let Some(t) = c.get("text").and_then(|v| v.as_str()) {
                                text.push_str(t);
                            }
                        }
                    }
                }
            }
        }
    }
    if text.is_empty() {
        if let Some(t) = resp.get("output_text").and_then(|v| v.as_str()) {
            text = t.to_string();
        }
    }
    let usage = extract_usage(resp);
    let mut msg = json!({"role":"assistant","content": if text.is_empty() { Value::Null } else { Value::String(text) }});
    if !tool_calls.is_empty() {
        msg["tool_calls"] = Value::Array(tool_calls);
    }
    json!({
        "id": resp.get("id").and_then(|v| v.as_str()).unwrap_or("chatcmpl-9router").to_string(),
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": requested_model,
        "choices": [{"index":0,"message":msg,"finish_reason":"stop"}],
        "usage": {"prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"total_tokens":usage.total_tokens}
    })
}

/// Payload OpenAI chat -> Gemini generateContent request.
pub fn openai_to_gemini(payload: &Value) -> Value {
    let mut contents: Vec<Value> = Vec::new();
    let mut system_parts: Vec<String> = Vec::new();
    if let Some(messages) = payload.get("messages").and_then(|v| v.as_array()) {
        for msg in messages {
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("user");
            let text = content_to_text(msg.get("content").unwrap_or(&Value::Null));
            if role == "system" {
                system_parts.push(text);
                continue;
            }
            contents.push(json!({
                "role": if role == "assistant" { "model" } else { "user" },
                "parts": [{"text": text}]
            }));
        }
    }
    let mut req = json!({"contents": contents});
    if !system_parts.is_empty() {
        req["systemInstruction"] = json!({"parts":[{"text": system_parts.join("\n\n")}]});
    }
    let mut gen = serde_json::Map::new();
    for (from, to) in [
        ("temperature", "temperature"),
        ("top_p", "topP"),
        ("max_tokens", "maxOutputTokens"),
        ("max_completion_tokens", "maxOutputTokens"),
    ] {
        if let Some(v) = payload.get(from) {
            gen.insert(to.to_string(), v.clone());
        }
    }
    if !gen.is_empty() {
        req["generationConfig"] = Value::Object(gen);
    }
    req
}

/// Respons Gemini generateContent -> OpenAI chat.completion.
pub fn gemini_to_openai(resp: &Value, requested_model: &str) -> Value {
    let mut text = String::new();
    if let Some(candidates) = resp.get("candidates").and_then(|v| v.as_array()) {
        if let Some(first) = candidates.first() {
            if let Some(parts) = first.pointer("/content/parts").and_then(|v| v.as_array()) {
                for p in parts {
                    if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                        text.push_str(t);
                    }
                }
            }
        }
    }
    let usage = extract_usage(resp);
    json!({
        "id": "chatcmpl-9router",
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": requested_model,
        "choices": [{"index":0,"message":{"role":"assistant","content":text},"finish_reason":"stop"}],
        "usage": {"prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"total_tokens":usage.total_tokens}
    })
}

/// Pesan Anthropic (/v1/messages masuk) -> payload OpenAI chat internal.
pub fn anthropic_request_to_openai(payload: &Value) -> CoreResult<Value> {
    let messages = payload
        .get("messages")
        .and_then(|v| v.as_array())
        .ok_or_else(|| CoreError::InvalidModel("messages required".into()))?;
    let mut out: Vec<Value> = Vec::new();
    if let Some(sys) = payload.get("system") {
        out.push(json!({"role":"system","content": content_to_text(sys)}));
    }
    for msg in messages {
        let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("user");
        match msg.get("content") {
            Some(Value::String(text)) => out.push(json!({"role":role,"content":text})),
            Some(Value::Array(blocks)) => {
                let mut text_parts: Vec<String> = Vec::new();
                let mut tool_calls: Vec<Value> = Vec::new();
                let mut tool_results: Vec<Value> = Vec::new();
                for b in blocks {
                    match b.get("type").and_then(|v| v.as_str()) {
                        Some("text") => text_parts.push(b.get("text").and_then(|v| v.as_str()).unwrap_or_default().to_string()),
                        Some("tool_use") => tool_calls.push(json!({
                            "id": b.get("id").and_then(|v| v.as_str()).unwrap_or_default(),
                            "type":"function",
                            "function":{"name":b.get("name").and_then(|v| v.as_str()).unwrap_or_default(),"arguments":b.get("input").map(|v| v.to_string()).unwrap_or_else(|| "{}".into())}
                        })),
                        Some("tool_result") => tool_results.push(json!({
                            "role":"tool",
                            "tool_call_id": b.get("tool_use_id").and_then(|v| v.as_str()).unwrap_or_default(),
                            "content": content_to_text(b.get("content").unwrap_or(&Value::Null))
                        })),
                        _ => {}
                    }
                }
                out.extend(tool_results);
                if role == "assistant" {
                    let mut m = json!({"role":"assistant","content": text_parts.join("\n")});
                    if !tool_calls.is_empty() {
                        m["tool_calls"] = Value::Array(tool_calls);
                    }
                    out.push(m);
                } else if !text_parts.is_empty() {
                    out.push(json!({"role":"user","content": text_parts.join("\n")}));
                }
            }
            _ => {}
        }
    }
    let mut req = json!({"messages": out});
    if let Some(m) = payload.get("model") {
        req["model"] = m.clone();
    }
    if let Some(mt) = payload.get("max_tokens") {
        req["max_tokens"] = mt.clone();
    }
    for key in ["temperature", "top_p", "stream"] {
        if let Some(v) = payload.get(key) {
            req[key] = v.clone();
        }
    }
    Ok(req)
}

/// Respons OpenAI chat -> bentuk Anthropic Messages (untuk client /v1/messages).
pub fn openai_to_anthropic_response(resp: &Value, upstream_model: &str) -> Value {
    let choice = resp
        .get("choices")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or(Value::Null);
    let msg = choice.get("message").cloned().unwrap_or(Value::Null);
    let mut blocks: Vec<Value> = Vec::new();
    if let Some(text) = msg.get("content").and_then(|v| v.as_str()) {
        if !text.is_empty() {
            blocks.push(json!({"type":"text","text":text}));
        }
    }
    if let Some(tcs) = msg.get("tool_calls").and_then(|v| v.as_array()) {
        for tc in tcs {
            let args_raw = tc
                .pointer("/function/arguments")
                .and_then(|v| v.as_str())
                .unwrap_or("{}");
            let args: Value = serde_json::from_str(args_raw).unwrap_or(json!({}));
            blocks.push(json!({
                "type":"tool_use",
                "id": tc.get("id").and_then(|v| v.as_str()).unwrap_or_default(),
                "name": tc.pointer("/function/name").and_then(|v| v.as_str()).unwrap_or_default(),
                "input": args
            }));
        }
    }
    let usage = extract_usage(resp);
    json!({
        "id": resp.get("id").and_then(|v| v.as_str()).unwrap_or("msg_9router").to_string(),
        "type": "message",
        "role": "assistant",
        "model": upstream_model,
        "content": blocks,
        "stop_reason": if msg.get("tool_calls").is_some() { "tool_use" } else { "end_turn" },
        "usage": {"input_tokens":usage.prompt_tokens,"output_tokens":usage.completion_tokens}
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_to_anthropic_extracts_system_and_tools() {
        let p = json!({
            "messages":[
                {"role":"system","content":"be brief"},
                {"role":"user","content":"hi"},
                {"role":"assistant","content":null,"tool_calls":[{"id":"t1","type":"function","function":{"name":"read","arguments":"{\"path\":\"x\"}"}}]},
                {"role":"tool","tool_call_id":"t1","content":"file body"}
            ],
            "tools":[{"type":"function","function":{"name":"read","description":"read file","parameters":{"type":"object"}}}]
        });
        let r = openai_to_anthropic(&p, "claude-sonnet-4-5").unwrap();
        assert_eq!(r["system"], "be brief");
        assert_eq!(r["messages"][1]["content"][0]["type"], "tool_use");
        assert_eq!(r["messages"][2]["content"][0]["type"], "tool_result");
        assert_eq!(r["tools"][0]["input_schema"]["type"], "object");
    }

    #[test]
    fn roundtrip_responses_and_gemini_usage() {
        let resp = json!({"id":"resp_1","output":[{"type":"message","content":[{"type":"output_text","text":"hello"}]}],"usage":{"input_tokens":5,"output_tokens":2}});
        let oai = responses_to_openai(&resp, "gpt-x");
        assert_eq!(oai["choices"][0]["message"]["content"], "hello");
        assert_eq!(extract_usage(&resp).total_tokens, 7);
        let gem = json!({"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1,"totalTokenCount":4}});
        assert_eq!(extract_usage(&gem).prompt_tokens, 3);
        assert_eq!(
            gemini_to_openai(&gem, "gemini-x")["choices"][0]["message"]["content"],
            "hi"
        );
    }
}
