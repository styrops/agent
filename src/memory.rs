//! What stays after a conversation: the pages of the memory, which the agent
//! writes itself, and the transcripts. When a conversation becomes too long,
//! a new one begins with a summary.

use std::fmt::Write;
use std::time::Duration;

use cellsh_cell::command::quote;
use serde_json::Value;

use crate::cell::{self, Cell};
use crate::config::Result;
use crate::conversation::{Message, Reply};

const MEMORY: &str = "/memory";
const TRANSCRIPTS: &str = "/transcripts";
const INDEX: &str = "/memory/index.md";

/// The index is in each conversation, so it must stay short.
const MOST_OF_INDEX: usize = 8000;

/// How much of what was found is shown.
const MOST_FOUND: usize = 30;
const MOST_OF_LINE: usize = 300;

/// What the person said is kept word for word, up to so many bytes for one
/// message and for all of them.
const MOST_OF_ONE: usize = 2000;
const MOST_OF_ALL: usize = 8000;

pub const SUMMARIZE: &str = "The conversation is about to become too long. Write the notes with which you go on afterwards, as you will not see what is above any more. Use no tools: answer with the notes only, under these headings:

## The task
What the person wants and why, with what they corrected.
## Known
What was found, decided and done, with exact names, paths, numbers and commands.
## Did not work
What was tried, and why it failed, so that it is not done again.
## Next
What is left, and what you were about to do.

Be exact and short. Tell apart what was done from what was only planned. What the person wrote is kept beside your notes, so do not repeat it. Write \"Nothing\" where there is nothing.";

fn cut(text: &str, most: usize) -> String {
    if text.len() <= most {
        return text.to_string();
    }
    let end = (0..=most).rev().find(|at| text.is_char_boundary(*at)).unwrap_or(0);
    format!("{} [… {} more bytes]", &text[..end], text.len() - end)
}

/// The first thing in a conversation: the day, the programs and the index of the memory.
/// Not in the instructions, since those are the same every day. Also gives
/// the time, for the name of a transcript.
pub fn start(cell: &Cell) -> Result<(String, String)> {
    let index = cell::read(INDEX)?.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    // Only the shell knows the time where the person is.
    let command = "printf '%(%A %-d %B %Y)T\\n%(%Y-%m-%d-%H%M%S)T\\n'; ls /bin /usr/bin 2> /dev/null || true";
    let (output, _) = cell.run(command, Duration::from_secs(60))?;
    let text = output.text();
    let mut lines = text.lines();
    let (Some(today), Some(time)) = (lines.next(), lines.next()) else {
        return Err(format!("the cell does not say what day it is: {}", text.trim()));
    };
    let names: Vec<&str> = lines.filter(|line| !line.is_empty() && !line.ends_with(':')).collect();
    let programs = format!("Programs in the cell: {}.", names.join(", "));
    let first = match index.as_deref().map(str::trim).filter(|index| !index.is_empty()) {
        Some(index) => format!("Today is {today}. {programs}\n\n{INDEX}:\n\n{}", cut(index, MOST_OF_INDEX)),
        None => format!("Today is {today}. {programs} The memory is still empty."),
    };
    Ok((first, format!("{TRANSCRIPTS}/{time}.md")))
}

/// The lines in the memory and the transcripts with the most of the words. The
/// memory comes first, and then what is newer.
pub fn search(cell: &Cell, words: &str) -> Result<Vec<String>> {
    let mut words: Vec<String> = words.split_whitespace().map(str::to_lowercase).collect();
    words.sort_unstable();
    words.dedup();
    if words.is_empty() {
        return Err("there are no words to search for".to_string());
    }
    let patterns: String = words.iter().map(|word| format!(" -e {}", quote(word))).collect();
    let command = format!(
        "mkdir -p {MEMORY} {TRANSCRIPTS} && rg --no-config --no-ignore --hidden --no-heading --null --line-number \
         --ignore-case --fixed-strings{patterns} {MEMORY} {TRANSCRIPTS}"
    );
    let (output, _) = cell.run(&command, Duration::from_secs(60))?;
    // One means that there is nothing.
    if output.code > 1 {
        return Err(output.text().trim().to_string());
    }
    Ok(best(&output.text(), &words))
}

fn best(found: &str, words: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    for line in found.lines() {
        let Some((path, rest)) = line.split_once('\0') else { continue };
        let Some((number, text)) = rest.split_once(':') else { continue };
        // What was found by an earlier search is not worth finding again.
        if text.starts_with(MEMORY) || text.starts_with(TRANSCRIPTS) {
            continue;
        }
        let small = text.to_lowercase();
        let count = words.iter().filter(|word| small.contains(word.as_str())).count();
        lines.push((count, path, number.parse::<u32>().unwrap_or(0), around(text, words)));
    }
    // The names of transcripts begin with their date.
    let is_memory = |path: &str| path.starts_with(MEMORY);
    lines.sort_by(|a, b| (b.0, is_memory(b.1), b.1).cmp(&(a.0, is_memory(a.1), a.1)).then(a.2.cmp(&b.2)));
    let mut texts = std::collections::HashSet::new();
    lines.retain(|line| texts.insert(line.3.clone()));
    lines.truncate(MOST_FOUND);
    lines.into_iter().map(|(_, path, number, text)| format!("{path}:{number}: {text}")).collect()
}

/// The part of a long line where the first word is.
fn around(text: &str, words: &[String]) -> String {
    let chars: Vec<char> = text.trim().chars().collect();
    if chars.len() <= MOST_OF_LINE {
        return chars.into_iter().collect();
    }
    // Case is only changed for each character by itself, so places stay.
    let small: String = chars.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    let at = words.iter().filter_map(|word| small.find(word.as_str())).min().unwrap_or(0);
    let at = small[..at].chars().count();
    let start = at.saturating_sub(MOST_OF_LINE / 3).min(chars.len() - MOST_OF_LINE);
    let part: String = chars[start..start + MOST_OF_LINE].iter().collect();
    format!("{}{part}…", if start > 0 { "…" } else { "" })
}

/// With so many marks that nothing in the text ends it.
fn fenced(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{}\n{fence}\n\n", text.trim_end())
}

/// A message as it is in a transcript.
pub fn transcribe(message: &Message) -> String {
    let mut text = String::new();
    // Writing to a text cannot fail.
    let _ = match message {
        Message::Person(said) => write!(text, "## Person\n\n{said}\n\n"),
        Message::Note(note) => write!(text, "## Note\n\n{note}\n\n"),
        Message::Result { text: result, .. } => write!(text, "Result:\n\n{}", fenced(result)),
        Message::Reply(Reply { text: said, thinking, calls, .. }) => {
            text.push_str("## nucleus\n\n");
            if !thinking.trim().is_empty() {
                let _ = write!(text, "Thinking:\n\n{}", fenced(thinking));
            }
            if !said.trim().is_empty() {
                let _ = write!(text, "{}\n\n", said.trim());
            }
            for call in calls {
                let _ = write!(text, "### {}\n\n", call.name);
                match serde_json::from_str(&call.arguments) {
                    Ok(Value::Object(given)) => {
                        for (name, value) in given {
                            let value = value.as_str().map_or_else(|| value.to_string(), str::to_string);
                            let _ = write!(text, "{name}:\n\n{}", fenced(&value));
                        }
                    }
                    _ => text.push_str(&fenced(&call.arguments)),
                }
            }
            Ok(())
        }
    };
    text
}

/// What a shortened conversation begins with, after [`start`].
pub fn after_summary(summary: Option<&str>, said: &[String], transcript: &str) -> String {
    let mut text =
        String::from("The conversation became too long, so what came before is not shown any more.\n\n");
    // The newest are kept if there is not room for all.
    let (mut kept, mut room) = (Vec::new(), MOST_OF_ALL);
    for one in said.iter().rev() {
        let one = cut(one.trim(), MOST_OF_ONE);
        if one.len() > room {
            break;
        }
        room -= one.len();
        kept.push(one);
    }
    if !kept.is_empty() {
        text.push_str("# What the person wrote\n\n");
        if kept.len() < said.len() {
            let _ =
                write!(text, "({} earlier messages are only in the transcript)\n\n", said.len() - kept.len());
        }
        for one in kept.iter().rev() {
            let _ = writeln!(text, "- {}", one.replace('\n', "\n  "));
        }
        text.push('\n');
    }
    match summary {
        Some(summary) => {
            let _ = write!(text, "# Your notes\n\n{}\n\n", summary.trim());
        }
        None => text.push_str("You wrote no notes.\n\n"),
    }
    let _ = write!(text, "All of it is in {transcript}. Look there if you need something exactly.");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transcript_can_hold_anything() {
        let text = transcribe(&Message::Result { id: "1".to_string(), text: "a ``` b\n````\n".to_string() });
        assert_eq!(text, "Result:\n\n`````\na ``` b\n````\n`````\n\n");
    }

    #[test]
    fn the_best_lines_come_first() {
        let words = ["pump".to_string(), "hot".to_string()];
        let found = "/transcripts/2026-01-01.md\x003:the PUMP was hot\n/transcripts/2026-02-01.md\x007:a pump\n\
            /memory/pumps.md\x001:Pump two\n/transcripts/2026-02-01.md\x009:/memory/pumps.md:1: Pump two\n\
            /transcripts/2026-03-01.md\x002:a pump\n";
        let expected = [
            "/transcripts/2026-01-01.md:3: the PUMP was hot",
            "/memory/pumps.md:1: Pump two",
            "/transcripts/2026-03-01.md:2: a pump",
        ];
        assert_eq!(best(found, &words), expected);
        let long = format!("{}İ the Pump {}", "å".repeat(1000), "x ".repeat(1000));
        let part = around(&long, &words);
        assert!(part.contains("the Pump") && part.chars().count() < 310, "{part}");
        assert_eq!(best("", &words), Vec::<String>::new());
    }

    #[test]
    fn the_words_of_the_person_are_kept() {
        let mut said = vec!["old ".repeat(400); 9];
        said.push("no, pump 2\nand not 3".to_string());
        said.push("å".repeat(3000));
        let text = after_summary(Some("notes"), &said, "/t.md");
        assert!(text.contains("- no, pump 2\n  and not 3\n") && text.contains("more bytes]"), "{text}");
        assert!(text.contains("earlier messages are only in the transcript") && text.len() < 10_000);
    }
}
