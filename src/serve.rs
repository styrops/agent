//! Answers other cells, as a service without a person. Each of them has a
//! conversation of its own, so it can ask further.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use cellsh_cell::http::Failure;
use cellsh_cell::mailbox;
use cellsh_tui::plain;
use serde_json::Value;

use crate::Plain;
use crate::agent::{Agent, Command, Event};
use crate::cell::Cell;
use crate::config::{Model, Result};

/// The box that `cell msg` writes to.
const BOX: &str = "message";

/// After this a message begins a new conversation.
const REST: Duration = Duration::from_hours(1);

/// The rules in the documentation let answers of this length through.
const MOST: usize = 8000;

struct Talk {
    agent: Agent,
    commands: Sender<Command>,
    shown: Rc<(RefCell<Plain>, Receiver<Event>)>,
    last: Instant,
}

fn show(shown: &(RefCell<Plain>, Receiver<Event>)) {
    shown.1.try_iter().for_each(|event| shown.0.borrow_mut().happened(event));
}

impl Talk {
    fn new(model: &Model, from: &str) -> Result<Self> {
        let (commands, received) = channel();
        let (sender, events) = channel();
        let shown = Rc::new((RefCell::default(), events));
        let attended = Rc::clone(&shown);
        let cell = Cell::new(Rc::default(), move || show(&attended));
        let agent = Agent::for_cell(cell, model.clone(), from, received, sender)?;
        Ok(Talk { agent, commands, shown, last: Instant::now() })
    }

    /// The error is one that the other cell may read.
    fn answer(&mut self, from: &str, text: &str) -> Result<String> {
        self.shown.0.replace(Plain::default());
        // Cannot fail, since the agent has the other end.
        let _ = self.commands.send(Command::Ask(format!("The cell {from} writes to you:\n\n{text}")));
        self.agent.work();
        show(&self.shown);
        self.last = Instant::now();
        let shown = self.shown.0.borrow();
        if shown.is_well { Ok(shown.answer.trim().to_string()) } else { Err(shown.failure.clone()) }
    }
}

fn cut(text: &str) -> String {
    const END: &str = " [… the rest is left out]";
    if text.chars().count() <= MOST {
        return text.to_string();
    }
    text.chars().take(MOST - END.chars().count()).collect::<String>() + END
}

/// Goes on until something ends it.
pub fn serve(model: &Model) -> Result<()> {
    let mut talks: BTreeMap<String, Talk> = BTreeMap::new();
    println!("answers other cells");
    loop {
        let request = mailbox::take(BOX).map_err(|failure| match failure {
            Failure::Stopped => format!(
                "this cell is in no network, or its nucleus.rules has no `accept PUT CELL /{BOX}`. \
                 `cell --help` shows such rules"
            ),
            failure => format!("no more messages: {failure}"),
        })?;
        let text = match serde_json::from_str(&request.body) {
            Ok(Value::String(text)) => text,
            _ => request.body.clone(),
        };
        let from = request.from.clone();
        println!("{from} writes: {}", plain(&text));
        talks.retain(|_, talk| talk.last.elapsed() < REST);
        let went = match talks.remove(&from) {
            Some(talk) => Ok(talk),
            None => Talk::new(model, &from),
        };
        let went = went.and_then(|mut talk| {
            let answer = talk.answer(&from, &text);
            talks.insert(from.clone(), talk);
            answer
        });
        let (status, said) = match went {
            Ok(answer) => (200, answer),
            Err(why) => {
                eprintln!("nucleus: no answer for {from}: {why}");
                // What went wrong here is for the person of this cell.
                (500, "nucleus could not answer. The journal of its service says why".to_string())
            }
        };
        if let Err(failure) = request.answer(status, &Value::from(cut(&said)).to_string()) {
            eprintln!("nucleus: the answer did not reach {from}: {failure}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_answers_are_cut() {
        assert_eq!(cut("å"), "å");
        let text = cut(&"å".repeat(MOST + 1));
        assert!(text.chars().count() == MOST && text.ends_with("left out]"));
    }
}
