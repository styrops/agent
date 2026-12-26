//! Engines that run models. Each takes a conversation and gives a reply in a
//! form of its own. Only the files here know about those.

mod anthropic;
mod openai;

use serde_json::Value;

use crate::config::{Kind, Model, Result};
use crate::conversation::{Conversation, Reply, Usage};

/// A piece of a reply, to show while it comes.
#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    Text(String),
    Thinking(String),
    /// A tool call has begun.
    Call(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ending {
    /// The stream ended too early.
    #[default]
    None,
    Done,
    /// The reply was longer than it may be.
    TooLong,
    Refused,
}

#[derive(Debug, Default)]
pub struct Answer {
    pub reply: Reply,
    pub usage: Usage,
    pub ending: Ending,
}

/// Reads an answer from the events of a stream.
pub trait Reader {
    /// Takes the data of one event, and gives what is new.
    fn event(&mut self, data: &Value) -> Result<Vec<Piece>>;
    fn finish(self: Box<Self>) -> Answer;
}

/// Says that the body is JSON.
fn json() -> (String, String) {
    ("content-type".to_string(), "application/json".to_string())
}

/// The address and what is sent there.
pub struct Request {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

pub fn request(model: &Model, conversation: &Conversation) -> Request {
    match model.engine {
        Kind::Anthropic => anthropic::request(model, conversation),
        _ => openai::request(model, conversation),
    }
}

pub fn reader(model: &Model) -> Box<dyn Reader> {
    match model.engine {
        Kind::Anthropic => Box::new(anthropic::Stream::default()),
        _ => Box::new(openai::Stream::default()),
    }
}

/// The message in an error, which engines put in different places.
pub fn error(body: &str) -> String {
    let json: Value = serde_json::from_str(body).unwrap_or_default();
    let places = [&json["error"]["message"], &json["error"], &json["message"], &json["detail"]];
    let text = places.iter().find_map(|place| place.as_str()).unwrap_or(body);
    text.chars().take(500).collect()
}
