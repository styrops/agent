//! Tries whether a model can do what the agent needs of it.

use serde_json::json;

use crate::ask::{Failure, ask};
use crate::cell::Cell;
use crate::config::{Kind, Model, Result};
use crate::conversation::{Conversation, Message, Reply, Tool, Usage};
use crate::engine::Answer;

/// The rules that let a cell ask this model, for the person to look at.
pub fn rules(model: &Model) -> String {
    let (site, path) = match model.url.split_once("://").and_then(|(kind, rest)| {
        rest.split_once('/').map(|(host, path)| (format!("{kind}://{host}"), format!("/{path}")))
    }) {
        Some((site, path)) => (site, path.trim_end_matches('/').to_string()),
        None => (model.url.clone(), String::new()),
    };
    let name = serde_json::Value::from(model.model.as_str());
    let request = crate::engine::request(model, &Conversation::new(String::new(), crate::tools::all()));
    let mut fields = String::new();
    for (field, value) in request.body.as_object().into_iter().flatten() {
        let kind = match field.as_str() {
            "model" => name.to_string(),
            "stream" => "yes".to_string(),
            "max_tokens" | "max_completion_tokens" => format!("whole number 1 to {value}"),
            "tools" => "optional anything".to_string(),
            _ => "anything".to_string(),
        };
        fields.push_str(&format!("    {field} {kind}\n"));
    }
    let end = if model.engine == Kind::Anthropic { "messages" } else { "chat/completions" };
    format!(
        "common.rules:\n\nsite model {site}\n  local\n\nagent.rules:\n\nallow POST model {path}/{end}\n  body\n{fields}\n\
         These files are in the folder `rules` of the cell, outside of it. `cellsh rules apply NAME` lets\n\
         them count. Leave out `local` if the model is not in your own network. If it wants a key, give it to cellsh\n\
         with `cellsh login add`, and name it below `site`."
    )
}

fn fresh(tools: Vec<Tool>, text: String) -> Conversation {
    let mut conversation =
        Conversation::new("You are being tested. Do exactly what is asked.".to_string(), tools);
    conversation.add(Message::Person(text));
    conversation
}

fn cached(usage: Usage) -> String {
    match usage.cached {
        Some(cached) => format!("{cached} of {} tokens were cached", usage.prompt),
        None => format!("{} tokens, and the engine does not say how many were cached", usage.prompt),
    }
}

/// Asks a few things, and says what came. True if the model can be used.
pub fn check(cell: &Cell, model: &Model) -> Result<bool> {
    let send = |conversation: &Conversation| -> std::result::Result<Answer, Failure> {
        ask(cell, model, conversation, &mut |_| {}, &mut |why| println!("          {why}. It asks again"))
    };
    println!("{} is {} at {}", model.name, model.model, model.url);
    let first = match send(&fresh(Vec::new(), "Answer with the word ready and nothing else.".to_string())) {
        Err(failure @ Failure::NotAllowed) => {
            return Err(format!("{failure}"));
        }
        answer => answer.map_err(|failure| failure.to_string())?,
    };
    let answers = first.reply.text.to_lowercase().contains("ready");
    println!("answers   {}", if answers { "yes" } else { "not as asked" });
    println!("thinks    {}", if first.reply.thinking.is_empty() { "no" } else { "yes" });

    let number = Tool {
        name: "number".to_string(),
        description: "Gives the number of a pump.".to_string(),
        arguments: json!({"type": "object", "properties": {"pump": {"type": "string"}}, "required": ["pump"]}),
    };
    // Long enough that engines which only keep whole parts of it keep some.
    let filler: String = (0..900).map(|line| format!("Line {line}: nothing happened.\n")).collect();
    let question =
        format!("{filler}\nUse the tool to find the number of the pump \"north\", and then say it.");
    let mut conversation = fresh(vec![number], question);
    let mut last = Usage::default();
    for step in 0..3 {
        let answer = send(&conversation).map_err(|failure| failure.to_string())?;
        last = answer.usage;
        let Reply { calls, text, .. } = &answer.reply;
        match step {
            0 => {
                let is_right = calls.len() == 1
                    && calls[0].name == "number"
                    && serde_json::from_str::<serde_json::Value>(&calls[0].arguments)
                        .is_ok_and(|given| given["pump"] == "north");
                println!("tools     {}", if is_right { "yes" } else { "no" });
                if !is_right {
                    println!(
                        "\nThe agent needs a model that can use tools. The engine may need a setting for that."
                    );
                    return Ok(false);
                }
                let id = calls[0].id.clone();
                conversation.add(Message::Reply(answer.reply));
                conversation.add(Message::Result { id, text: "7341".to_string() });
            }
            1 => {
                println!(
                    "results   {}",
                    if text.contains("7341") { "yes" } else { "it did not use what the tool gave" }
                );
                println!("cache     {} in the second request", cached(last));
                conversation.add(Message::Reply(answer.reply));
                conversation.add(Message::Person("Say it once more.".to_string()));
            }
            _ => println!("          {} in the third", cached(last)),
        }
    }
    if last.cached.is_some_and(|cached| cached * 10 < last.prompt * 7) {
        println!("\nMuch of each prompt is worked out again. Look at `thinking` and `return-thinking`.");
    }
    Ok(answers)
}
