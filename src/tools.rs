//! What the agent can do. All of it happens in the cell.

use std::time::Duration;

use cellsh_tui::{Line, diff};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::cell::{self, Cell, Cut};
use crate::config::Result;
use crate::conversation::{Call, Tool};
use crate::memory;

/// The most characters of a result that the model sees.
const MOST: usize = 24_000;

const USUAL_TIME: u64 = 120;
const LONGEST_TIME: u64 = 3600;

/// What a tool did.
#[derive(Debug, Default)]
pub struct Done {
    /// For the model.
    pub text: String,
    /// For the person.
    pub lines: Vec<Line<'static>>,
    /// In a few words, such as an exit code.
    pub outcome: String,
    pub failed: bool,
    /// Somebody ended it, here or with `cellsh stop`.
    pub stopped: bool,
}

/// The same for all conversations, so that engines have worked them out
/// already.
pub fn all() -> Vec<Tool> {
    let tool = |name: &str, description: &str, properties: Value, required: Value| Tool {
        name: name.to_string(),
        description: description.to_string(),
        arguments: json!({"type": "object", "properties": properties, "required": required}),
    };
    let path = json!({"type": "string", "description": "The whole path, such as /memory/index.md"});
    vec![
        tool(
            "run",
            "Runs a command line in the cell and gives its output and exit code. Long output is cut in the middle. If you need all of it, write it to a file and look at parts.",
            json!({
                "command": {"type": "string"},
                "seconds": {"type": "integer", "description": "How long it may take. 120 if not given, at most 3600"},
            }),
            json!(["command"]),
        ),
        tool(
            "read",
            "Reads a text file.",
            json!({
                "path": path,
                "from": {"type": "integer", "description": "The first line to read. The first line of the file is 1"},
                "lines": {"type": "integer", "description": "How many lines to read"},
            }),
            json!(["path"]),
        ),
        tool(
            "write",
            "Writes a whole file, and makes the folders it is in. What was in the file is replaced.",
            json!({"path": path, "text": {"type": "string"}}),
            json!(["path", "text"]),
        ),
        tool(
            "edit",
            "Replaces text in a file. The old text must be exactly as in the file and be there only once, so give enough of what is around it.",
            json!({"path": path, "old": {"type": "string"}, "new": {"type": "string"}}),
            json!(["path", "old", "new"]),
        ),
        tool(
            "search",
            "Searches the memory and all earlier conversations, and gives the lines that fit best. Read around a line with `read` to see more.",
            json!({"words": {"type": "string", "description": "A few words that would be in the text, such as names. Not a question"}}),
            json!(["words"]),
        ),
    ]
}

#[derive(Deserialize)]
struct Run {
    command: String,
    seconds: Option<u64>,
}

#[derive(Deserialize)]
struct Read {
    path: String,
    from: Option<usize>,
    lines: Option<usize>,
}

#[derive(Deserialize)]
struct Write {
    path: String,
    text: String,
}

#[derive(Deserialize)]
struct Search {
    words: String,
}

#[derive(Deserialize)]
struct Edit {
    path: String,
    old: String,
    new: String,
}

fn arguments<T: DeserializeOwned>(call: &Call) -> Result<T> {
    serde_json::from_str(&call.arguments).map_err(|error| format!("the arguments are not right: {error}"))
}

/// What a call is about, in one line for the person.
pub fn title(call: &Call) -> String {
    let given: Value = serde_json::from_str(&call.arguments).unwrap_or_default();
    ["command", "path", "words"]
        .iter()
        .find_map(|name| given[name].as_str())
        .map_or_else(|| call.arguments.clone(), str::to_string)
}

/// Keeps the beginning and the end of a long text.
fn shorten(text: &str) -> String {
    let count = text.chars().count();
    if count <= MOST {
        return text.to_string();
    }
    let place = |at: usize| text.char_indices().nth(at).map_or(text.len(), |(at, _)| at);
    let (first, last) = (place(MOST * 2 / 3), place(count - MOST / 3));
    format!("{}\n\n[{} characters are left out here]\n\n{}", &text[..first], count - MOST, &text[last..])
}

fn whole_path(path: &str) -> Result<String> {
    if path.contains('\0') || path.is_empty() || path.ends_with('/') {
        return Err("that is not the path of a file".to_string());
    }
    Ok(if path.starts_with('/') { path.to_string() } else { format!("/{path}") })
}

fn text_of(path: &str) -> Result<String> {
    let bytes = cell::read(path)?.ok_or_else(|| format!("there is no file {path}"))?;
    String::from_utf8(bytes).map_err(|_| format!("{path} is not a text file"))
}

fn changed(old: &str, new: &str, text: String) -> Done {
    let (lines, added, removed) = diff(old, new);
    Done { text, lines, outcome: format!("+{added} −{removed}"), ..Done::default() }
}

pub fn run(cell: &Cell, command: &str, seconds: Option<u64>) -> Result<Done> {
    let seconds = seconds.unwrap_or(USUAL_TIME).clamp(1, LONGEST_TIME);
    let (output, cut) = cell.run(command, Duration::from_secs(seconds))?;
    // Somebody ended the session from outside.
    let cut = cut.or((output.code == 130).then_some(Cut::Stopped));
    let shown = output.text();
    let shown = shown.trim_end();
    let mut text = if shown.is_empty() { "(no output)".to_string() } else { shorten(shown) };
    let took = format!("{:.1} s", output.took.as_secs_f64());
    let outcome = match cut {
        Some(Cut::Stopped) => "stopped".to_string(),
        Some(Cut::TooLong) => format!("took longer than {seconds} s"),
        None if output.code == 0 => format!("ok  {took}"),
        None => format!("exit {}  {took}", output.code),
    };
    match cut {
        Some(Cut::Stopped) => text.push_str("\n[the person stopped it]"),
        Some(Cut::TooLong) => text.push_str(&format!("\n[stopped after {seconds} seconds]")),
        None if output.code != 0 => text.push_str(&format!("\n[exit code {}]", output.code)),
        None => {}
    }
    let lines = shown.lines().map(|line| Line::from(line.to_string())).collect();
    let failed = cut.is_some() || output.code != 0;
    Ok(Done { text, lines, outcome, failed, stopped: cut == Some(Cut::Stopped) })
}

fn call_tool(cell: &Cell, call: &Call) -> Result<Done> {
    match call.name.as_str() {
        "run" => {
            let Run { command, seconds } = arguments(call)?;
            run(cell, &command, seconds)
        }
        "read" => {
            let Read { path, from, lines } = arguments(call)?;
            let path = whole_path(&path)?;
            let text = text_of(&path)?;
            let count = text.lines().count();
            let (from, most) = (from.unwrap_or(1).max(1), lines.unwrap_or(usize::MAX));
            let part: Vec<&str> = text.lines().skip(from - 1).take(most).collect();
            let outcome = format!("{} of {count} lines", part.len());
            let shown = if part.len() == count { text } else { part.join("\n") };
            let text = if shown.is_empty() { format!("(nothing. {outcome})") } else { shorten(&shown) };
            Ok(Done { text, lines: Vec::new(), outcome, ..Done::default() })
        }
        "write" => {
            let Write { path, text } = arguments(call)?;
            let path = whole_path(&path)?;
            let old = cell::read(&path)?.unwrap_or_default();
            cell::write(&path, text.as_bytes(), false)?;
            Ok(changed(&String::from_utf8_lossy(&old), &text, format!("Wrote {path}")))
        }
        "edit" => {
            let Edit { path, old, new } = arguments(call)?;
            let path = whole_path(&path)?;
            let before = text_of(&path)?;
            if old.is_empty() || old == new {
                return Err("the old text must be there, and be another than the new one".to_string());
            }
            match before.matches(&old).count() {
                1 => {}
                0 => return Err(format!("the old text is not in {path}. Read the file again")),
                count => {
                    return Err(format!(
                        "the old text is there {count} times. Give more of what is around it"
                    ));
                }
            }
            let after = before.replacen(&old, &new, 1);
            cell::write(&path, after.as_bytes(), false)?;
            Ok(changed(&before, &after, format!("Changed {path}")))
        }
        "search" => {
            let Search { words } = arguments(call)?;
            let found = memory::search(cell, &words)?;
            let outcome = format!("{} lines", found.len());
            let text = if found.is_empty() { "Nothing was found.".to_string() } else { found.join("\n") };
            Ok(Done { text, lines: found.into_iter().map(Line::from).collect(), outcome, ..Done::default() })
        }
        name => Err(format!("there is no tool {name}")),
    }
}

/// Does what the model asks for. What goes wrong is told to the model.
pub fn call(cell: &Cell, call: &Call) -> Done {
    call_tool(cell, call).unwrap_or_else(|error| Done {
        text: format!("Error: {error}"),
        lines: vec![Line::from(error)],
        outcome: "failed".to_string(),
        failed: true,
        stopped: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_output_is_cut_in_the_middle() {
        assert_eq!(shorten("å"), "å");
        let text = format!("start{}end", "å".repeat(MOST));
        let short = shorten(&text);
        assert!(short.starts_with("start") && short.ends_with("end"));
        assert!(short.contains("[8 characters are left out here]"));
    }

    #[test]
    fn paths_are_whole() {
        assert_eq!(whole_path("a/b").unwrap(), "/a/b");
        assert!(whole_path("/a/").is_err() && whole_path("").is_err());
    }
}
