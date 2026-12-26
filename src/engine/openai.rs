//! The chat completions of OpenAI, which most engines have too. They differ
//! in how one says whether to think.

use serde_json::{Map, Value, json};

use super::{Answer, Ending, Piece, Reader, Request};
use crate::config::{Kind, Model, Result, Thinking};
use crate::conversation::{Call, Conversation, Message, Reply};

pub fn request(model: &Model, conversation: &Conversation) -> Request {
    let returns = model.return_thinking.unwrap_or(model.engine != Kind::OpenAi);
    let mut messages = vec![json!({"role": "system", "content": conversation.instructions})];
    // Many templates want a person and the model to take turns.
    let mut said: Option<String> = None;
    for message in conversation.messages() {
        if let Message::Person(text) | Message::Note(text) = message {
            said = Some(said.map_or(text.clone(), |before| format!("{before}\n\n{text}")));
            continue;
        }
        messages.extend(said.take().map(|text| json!({"role": "user", "content": text})));
        messages.push(match message {
            Message::Reply(reply) => assistant(reply, returns && reply.model == model.model),
            Message::Result { id, text } => json!({"role": "tool", "tool_call_id": id, "content": text}),
            Message::Person(_) | Message::Note(_) => continue,
        });
    }
    messages.extend(said.map(|text| json!({"role": "user", "content": text})));
    let tools: Vec<Value> = conversation
        .tools
        .iter()
        .map(|tool| {
            json!({"type": "function", "function": {
                "name": tool.name, "description": tool.description, "parameters": tool.arguments,
            }})
        })
        .collect();
    let mut body = json!({"model": model.model, "messages": messages});
    if !tools.is_empty() {
        body["tools"] = tools.into();
    }
    body["stream"] = true.into();
    body["stream_options"] = json!({"include_usage": true});
    let limit = if model.engine == Kind::OpenAi { "max_completion_tokens" } else { "max_tokens" };
    body[limit] = model.max_output.into();
    think(model, &mut body);
    for (name, value) in &model.extra {
        body[name] = value.clone();
    }
    Request {
        url: format!("{}/chat/completions", model.url.trim_end_matches('/')),
        headers: vec![super::json()],
        body,
    }
}

fn think(model: &Model, body: &mut Value) {
    match (model.engine, &model.thinking) {
        // These hand it to the template of the model.
        (Kind::Vllm | Kind::Sglang | Kind::LlamaCpp, thinking) => {
            let mut values = Map::new();
            values.insert("enable_thinking".to_string(), (*thinking != Thinking::Is(false)).into());
            if let Thinking::Level(level) = thinking {
                values.insert("reasoning_effort".to_string(), level.as_str().into());
            }
            body["chat_template_kwargs"] = values.into();
        }
        (_, Thinking::Level(level)) => body["reasoning_effort"] = level.as_str().into(),
        // OpenAI has models that do not know the field.
        (Kind::OpenAi, Thinking::Is(false)) => {}
        (_, Thinking::Is(false)) => body["reasoning_effort"] = "none".into(),
        (_, Thinking::Is(true)) => body["reasoning_effort"] = "high".into(),
    }
}

fn assistant(reply: &Reply, with_thinking: bool) -> Value {
    let mut message = json!({"role": "assistant", "content": reply.text});
    if with_thinking && !reply.thinking.is_empty() {
        message["reasoning_content"] = reply.thinking.as_str().into();
    }
    if !reply.calls.is_empty() {
        let call = |call: &Call| {
            json!({"id": call.id, "type": "function",
                "function": {"name": call.name, "arguments": call.arguments}})
        };
        message["tool_calls"] = reply.calls.iter().map(call).collect();
    }
    message
}

#[derive(Default)]
pub struct Stream(Answer);

impl Reader for Stream {
    fn event(&mut self, data: &Value) -> Result<Vec<Piece>> {
        if !data["error"].is_null() {
            return Err(super::error(&data.to_string()));
        }
        let Stream(answer) = self;
        let mut pieces = Vec::new();
        let count = |value: &Value| value.as_u64();
        if let Some(prompt) = count(&data["usage"]["prompt_tokens"]) {
            answer.usage.prompt = prompt;
            answer.usage.answer = count(&data["usage"]["completion_tokens"]).unwrap_or(0);
            let cached = count(&data["usage"]["prompt_tokens_details"]["cached_tokens"]);
            answer.usage.cached = cached.or(answer.usage.cached);
        }
        // llama.cpp also says it here.
        answer.usage.cached = answer.usage.cached.or(count(&data["timings"]["cache_n"]));
        let choice = &data["choices"][0];
        let delta = &choice["delta"];
        let text = |name: &str| delta[name].as_str().filter(|text| !text.is_empty()).map(str::to_string);
        if let Some(thinking) = text("reasoning_content").or_else(|| text("reasoning")) {
            answer.reply.thinking.push_str(&thinking);
            pieces.push(Piece::Thinking(thinking));
        }
        if let Some(text) = text("content") {
            answer.reply.text.push_str(&text);
            pieces.push(Piece::Text(text));
        }
        for part in delta["tool_calls"].as_array().into_iter().flatten() {
            let calls = &mut answer.reply.calls;
            let index = part["index"].as_u64().map_or(calls.len(), |index| index as usize);
            // They come one after the other. One that skips some is broken.
            if index > calls.len() {
                return Err("the engine sent a tool call without its beginning".to_string());
            }
            if index == calls.len() {
                calls.push(Call { id: String::new(), name: String::new(), arguments: String::new() });
            }
            let call = &mut calls[index];
            let given = |value: &Value| value.as_str().unwrap_or_default().to_string();
            call.id.push_str(&given(&part["id"]));
            let name = given(&part["function"]["name"]);
            if !name.is_empty() {
                call.name.push_str(&name);
                pieces.push(Piece::Call(call.name.clone()));
            }
            call.arguments.push_str(&given(&part["function"]["arguments"]));
        }
        match choice["finish_reason"].as_str() {
            Some("length") => answer.ending = Ending::TooLong,
            Some("content_filter") => answer.ending = Ending::Refused,
            Some(_) => answer.ending = Ending::Done,
            None => {}
        }
        Ok(pieces)
    }

    fn finish(self: Box<Self>) -> Answer {
        self.0
    }
}
