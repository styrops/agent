//! The messages of Anthropic.

use serde_json::{Value, json};

use super::{Answer, Ending, Piece, Reader, Request};
use crate::config::{Model, Thinking};
use crate::conversation::{Call, Conversation, Message, Reply};

const VERSION: &str = "2026-10-21";

pub fn request(model: &Model, conversation: &Conversation) -> Request {
    let mut messages: Vec<Value> = Vec::new();
    for message in conversation.messages() {
        let (role, blocks) = match message {
            Message::Person(text) | Message::Note(text) => {
                ("user", vec![json!({"type": "text", "text": text})])
            }
            Message::Result { id, text } => {
                ("user", vec![json!({"type": "tool_result", "tool_use_id": id, "content": text})])
            }
            Message::Reply(reply) => ("assistant", assistant(reply, reply.model == model.model)),
        };
        match messages.last_mut() {
            Some(last) if last["role"] == role => {
                if let Some(content) = last["content"].as_array_mut() {
                    content.extend(blocks);
                }
            }
            _ => messages.push(json!({"role": role, "content": blocks})),
        }
    }
    let tools: Vec<Value> = conversation
        .tools
        .iter()
        .map(|tool| {
            json!({"name": tool.name, "description": tool.description, "input_schema": tool.arguments,
                "eager_input_streaming": true})
        })
        .collect();
    let mut body = json!({
        "model": model.model,
        "max_tokens": model.max_output,
        "stream": true,
        // Keeps what comes before the end, and the start by itself, so that a
        // new conversation finds it too.
        "cache_control": {"type": "ephemeral"},
        "system": [{"type": "text", "text": conversation.instructions, "cache_control": {"type": "ephemeral"}}],
    });
    if !tools.is_empty() {
        body["tools"] = tools.into();
    }
    body["messages"] = messages.into();
    body["thinking"] = match &model.thinking {
        Thinking::Is(false) => json!({"type": "disabled"}),
        _ => json!({"type": "adaptive", "display": "summarized"}),
    };
    if let Thinking::Level(level) = &model.thinking {
        body["output_config"] = json!({"effort": level});
    }
    for (name, value) in &model.extra {
        body[name] = value.clone();
    }
    Request {
        url: format!("{}/messages", model.url.trim_end_matches('/')),
        headers: vec![super::json(), ("anthropic-version".to_string(), VERSION.to_string())],
        body,
    }
}

/// The thinking goes back as it came, and first. Another model could not use
/// it.
fn assistant(reply: &Reply, with_thinking: bool) -> Vec<Value> {
    let mut blocks = if with_thinking { reply.sealed.clone() } else { Vec::new() };
    if !reply.text.is_empty() {
        blocks.push(json!({"type": "text", "text": reply.text}));
    }
    for call in &reply.calls {
        let input: Value = serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));
        blocks.push(json!({"type": "tool_use", "id": call.id, "name": call.name, "input": input}));
    }
    if blocks.is_empty() {
        blocks.push(json!({"type": "text", "text": "(nothing)"}));
    }
    blocks
}

#[derive(Default)]
pub struct Stream {
    answer: Answer,
    /// The block of thinking that is coming.
    block: Option<Value>,
}

impl Reader for Stream {
    fn event(&mut self, data: &Value) -> Result<Vec<Piece>, String> {
        let Stream { answer, block } = self;
        let usage = |usage: &Value, answer: &mut Answer| {
            let count = |name: &str| usage[name].as_u64();
            if let Some(new) = count("input_tokens") {
                let cached = count("cache_read_input_tokens").unwrap_or(0);
                answer.usage.prompt = new + cached + count("cache_creation_input_tokens").unwrap_or(0);
                answer.usage.cached = Some(cached);
            }
            answer.usage.answer = count("output_tokens").unwrap_or(answer.usage.answer);
        };
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        match data["type"].as_str().unwrap_or_default() {
            "error" => return Err(super::error(&data.to_string())),
            "message_start" => usage(&data["message"]["usage"], answer),
            "content_block_start" => {
                let started = &data["content_block"];
                match started["type"].as_str().unwrap_or_default() {
                    "thinking" | "redacted_thinking" => *block = Some(started.clone()),
                    "tool_use" => {
                        let (id, name) = (text(&started["id"]), text(&started["name"]));
                        answer.reply.calls.push(Call { id, name: name.clone(), arguments: String::new() });
                        return Ok(vec![Piece::Call(name)]);
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let delta = &data["delta"];
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        let text = text(&delta["text"]);
                        answer.reply.text.push_str(&text);
                        return Ok(vec![Piece::Text(text)]);
                    }
                    "thinking_delta" => {
                        let text = text(&delta["thinking"]);
                        if let Some(block) = block {
                            block["thinking"] = (self::text(&block["thinking"]) + &text).into();
                        }
                        answer.reply.thinking.push_str(&text);
                        return Ok(vec![Piece::Thinking(text)]);
                    }
                    "signature_delta" => {
                        if let Some(block) = block {
                            block["signature"] = delta["signature"].clone();
                        }
                    }
                    "input_json_delta" => {
                        if let Some(call) = answer.reply.calls.last_mut() {
                            call.arguments.push_str(&text(&delta["partial_json"]));
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => answer.reply.sealed.extend(block.take()),
            "message_delta" => {
                usage(&data["usage"], answer);
                match data["delta"]["stop_reason"].as_str() {
                    Some("max_tokens" | "model_context_window_exceeded") => answer.ending = Ending::TooLong,
                    Some("refusal") => answer.ending = Ending::Refused,
                    Some(_) => answer.ending = Ending::Done,
                    None => {}
                }
            }
            _ => {}
        }
        Ok(Vec::new())
    }

    fn finish(self: Box<Self>) -> Answer {
        let mut answer = self.answer;
        for call in &mut answer.reply.calls {
            // A tool without arguments may come without any.
            if call.arguments.is_empty() {
                call.arguments = "{}".to_string();
            }
        }
        answer
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    const CONFIG: &str = r#"model = "claude"
[models.claude]
engine = "anthropic"
url = "https://api.anthropic.com/v1"
model = "claude-opus-5-6"
context = 200000
thinking = "low"
"#;

    #[test]
    fn thinking_goes_back_as_it_came() {
        let events = [
            json!({"type": "message_start", "message": {"usage":
                {"input_tokens": 5, "cache_read_input_tokens": 90, "cache_creation_input_tokens": 5}}}),
            json!({"type": "content_block_start", "content_block": {"type": "thinking", "thinking": ""}}),
            json!({"type": "content_block_delta", "delta": {"type": "thinking_delta", "thinking": "a pump"}}),
            json!({"type": "content_block_delta", "delta": {"type": "signature_delta", "signature": "xyz"}}),
            json!({"type": "content_block_stop"}),
            json!({"type": "content_block_start", "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "I look."}}),
            json!({"type": "content_block_stop"}),
            json!({"type": "content_block_start", "content_block": {"type": "tool_use", "id": "t1", "name": "run"}}),
            json!({"type": "content_block_delta", "delta": {"type": "input_json_delta", "partial_json": "{\"command\":"}}),
            json!({"type": "content_block_delta", "delta": {"type": "input_json_delta", "partial_json": "\"ls\"}"}}),
            json!({"type": "content_block_stop"}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 7}}),
        ];
        let mut stream = Box::new(Stream::default());
        let pieces: usize = events.iter().map(|event| stream.event(event).unwrap().len()).sum();
        let mut answer = stream.finish();
        assert_eq!((pieces, answer.ending), (3, Ending::Done));
        assert_eq!((answer.usage.prompt, answer.usage.cached, answer.usage.answer), (100, Some(90), 7));

        answer.reply.model = "claude-opus-5-6".to_string();
        let mut conversation = Conversation::new("Be good.".to_string(), crate::tools::all());
        conversation.add(Message::Note("Today".to_string()));
        conversation.add(Message::Person("look".to_string()));
        conversation.add(Message::Reply(answer.reply));
        conversation.add(Message::Result { id: "t1".to_string(), text: "a b".to_string() });
        let mut model = Config::parse(CONFIG).unwrap().model("claude").unwrap();
        let body = request(&model, &conversation).body;
        let roles: Vec<&str> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|message| message["role"].as_str())
            .collect();
        assert_eq!(roles, ["user", "assistant", "user"]);
        assert_eq!(
            body["messages"][1]["content"],
            json!([
                {"type": "thinking", "thinking": "a pump", "signature": "xyz"},
                {"type": "text", "text": "I look."},
                {"type": "tool_use", "id": "t1", "name": "run", "input": {"command": "ls"}},
            ])
        );
        // Another model does not get it.
        model.model = "claude-haiku-5-5".to_string();
        assert!(!request(&model, &conversation).body.to_string().contains("xyz"));
    }
}
