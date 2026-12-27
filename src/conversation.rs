//! What was said, in a form that belongs to no engine.
//!
//! An engine keeps what it worked out for a prompt and uses it again for the
//! next one, as far as both begin with the same tokens. So a conversation
//! only grows at its end: the instructions, the tools and all messages stay
//! as they were sent. What is new, such as the date or a page of the memory,
//! comes in a message at the end.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Call {
    pub id: String,
    pub name: String,
    /// JSON exactly as the model wrote it.
    pub arguments: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub text: String,
    pub thinking: String,
    pub calls: Vec<Call>,
    /// What an engine wants back as it was, and nobody else understands.
    pub sealed: Vec<Value>,
    /// Which model said it. Only that one gets its thinking back.
    pub model: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Message {
    /// From the person.
    Person(String),
    /// From this program itself, such as what is in the memory.
    Note(String),
    Reply(Reply),
    /// What a tool gave, for the call with this id.
    Result {
        id: String,
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    pub description: String,
    /// The JSON schema of the arguments.
    pub arguments: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Conversation {
    pub instructions: String,
    pub tools: Vec<Tool>,
    messages: Vec<Message>,
}

impl Conversation {
    pub fn new(instructions: String, tools: Vec<Tool>) -> Self {
        Conversation { instructions, tools, messages: Vec::new() }
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// The only way to change it.
    pub fn add(&mut self, message: Message) {
        self.messages.push(message);
    }
}

/// How many tokens a prompt took.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub prompt: u64,
    /// Those of the prompt that the engine still had. `None` if it does not
    /// say.
    pub cached: Option<u64>,
    pub answer: u64,
}
