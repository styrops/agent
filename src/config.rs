//! Which models there are, and how each wants to be asked. Whether one can be
//! reached is decided by the rules of the cell, which are not in it.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::cell;

pub type Result<T> = std::result::Result<T, String>;

/// Where the models are written down.
pub const PATH: &str = "/etc/nucleus.toml";

pub const EXAMPLE: &str = r#"# The models that nucleus can use. The first line says which one it takes.
model = "local"

[models.local]
# strata, vllm, sglang, llama.cpp, ollama, openai or anthropic
engine = "vllm"
url = "http://127.0.0.1:8000/v1"
model = "name-of-the-model"
# The size of the context, in tokens.
context = 32768
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum Kind {
    #[serde(rename = "strata")]
    Strata,
    #[serde(rename = "vllm")]
    Vllm,
    #[serde(rename = "sglang")]
    Sglang,
    #[serde(rename = "llama.cpp")]
    LlamaCpp,
    #[serde(rename = "ollama")]
    Ollama,
    #[serde(rename = "openai")]
    OpenAi,
    #[serde(rename = "anthropic")]
    Anthropic,
}

/// Whether the model thinks before it answers, or how much.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Thinking {
    Is(bool),
    Level(String),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Model {
    /// The name in the file.
    #[serde(skip)]
    pub name: String,
    pub engine: Kind,
    pub url: String,
    pub model: String,
    /// Tokens for all that is sent and answered.
    pub context: u64,
    #[serde(default = "max_output")]
    pub max_output: u64,
    #[serde(default = "no_thinking")]
    pub thinking: Thinking,
    /// Whether earlier thinking is sent back. A model whose template keeps it
    /// needs that, or the cache ends where it is missing.
    pub return_thinking: Option<bool>,
    /// More fields for each request, such as the temperature.
    #[serde(default)]
    pub extra: Map<String, Value>,
}

fn max_output() -> u64 {
    8192
}

fn no_thinking() -> Thinking {
    Thinking::Is(false)
}

impl Model {
    /// How many tokens may be used before the conversation is shortened.
    pub fn room(&self) -> u64 {
        self.context.saturating_sub(self.max_output) * 3 / 4
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The one to begin with.
    pub model: String,
    pub models: BTreeMap<String, Model>,
}

impl Config {
    /// Reads the file, or makes one to begin with.
    pub fn load() -> Result<Self> {
        let Some(bytes) = cell::read(PATH)? else {
            cell::write(PATH, EXAMPLE.as_bytes(), false)?;
            return Err(format!(
                "there was no {PATH}, so now there is an example. Say there which model to use, as with:\n\n\
                 vim {PATH}\n\nThen `nucleus rules` prints the rules that it needs"
            ));
        };
        Config::parse(&String::from_utf8_lossy(&bytes)).map_err(|error| format!("{PATH}: {error}"))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let mut config: Config = toml::from_str(text).map_err(|error| error.to_string())?;
        for (name, model) in &mut config.models {
            model.name.clone_from(name);
            if model.room() < 2000 {
                return Err(format!("the model {name} needs a larger context, or a smaller max-output"));
            }
        }
        config.model(&config.model)?;
        Ok(config)
    }

    pub fn model(&self, name: &str) -> Result<Model> {
        self.models.get(name).cloned().ok_or_else(|| {
            let names: Vec<&str> = self.models.keys().map(String::as_str).collect();
            format!("there is no model {name}. There is: {}", names.join(", "))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_is_right() {
        let config = Config::parse(EXAMPLE).unwrap();
        let model = config.model("local").unwrap();
        assert_eq!(
            (model.name.as_str(), model.engine, model.thinking),
            ("local", Kind::Vllm, Thinking::Is(false))
        );
        assert!(Config::parse(&EXAMPLE.replace("context", "contxt")).is_err());
        assert!(
            Config::parse(&EXAMPLE.replace("= \"local\"", "= \"other\""))
                .unwrap_err()
                .contains("There is: local")
        );
    }
}
