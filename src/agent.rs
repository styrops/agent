//! The loop: ask the model, do what it wants, and ask again until it answers.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender};

use cellsh_tui::Line;
use serde::{Deserialize, Serialize};

use crate::ask::{Failure, ask};
use crate::cell::{self, Cell};
use crate::config::{Model, Result};
use crate::conversation::{Conversation, Message, Usage};
use crate::engine::{Ending, Piece};
use crate::{memory, tools};

const INSTRUCTIONS: &str = include_str!("instructions.md");

/// What the person tells the agent of this cell in particular. `prompt` in the
/// `cells.yaml` of cellsh ends up there.
const PROMPT: &str = "/etc/prompt.md";

/// So that nobody finds out a day later that it went round in circles.
const MOST_STEPS: usize = 200;

/// To go on with the last conversation later.
const LAST: &str = "/var/lib/agent/last.json";

/// Texts have more bytes than this for each token, so it is a careful guess.
const BYTES_PER_TOKEN: usize = 3;

/// What the person wants.
#[derive(Debug)]
pub enum Command {
    Ask(String),
    /// A command line that the person runs. The agent sees what it gave.
    Run(String),
    Compact,
    Model(Box<Model>),
    /// Begins a new conversation.
    New,
}

/// What happens, for whoever shows it.
#[derive(Debug)]
pub enum Event {
    /// The person said this while the agent worked, and now it knows.
    Heard(String),
    Piece(Piece),
    /// What came of the reply is to be forgotten. It is asked for again.
    Again(String),
    Reply,
    Tool {
        name: String,
        title: String,
    },
    ToolDone {
        name: String,
        title: String,
        outcome: String,
        lines: Vec<Line<'static>>,
        failed: bool,
    },
    /// Tokens of the last request, and how many of the room are used.
    Usage {
        usage: Usage,
        room: u64,
    },
    Compacting,
    Compacted,
    /// Something to tell the person.
    Note(String),
    Failed(String),
    /// Waits for the person. True if all went well.
    Ready(bool),
}

/// What is kept, to go on later with exactly the same prompt.
#[derive(Serialize, Deserialize)]
struct Saved {
    conversation: Conversation,
    /// All that the person said, also what is not shown to the model any more.
    said: Vec<String>,
    transcript: String,
    /// How many of the messages are in the transcript.
    written: usize,
    /// What the last request took, and how many messages it had.
    usage: Usage,
    counted: usize,
}

pub struct Agent {
    cell: Cell,
    model: Model,
    now: Saved,
    commands: Receiver<Command>,
    /// Those that have to wait until the task is done.
    later: VecDeque<Command>,
    events: Sender<Event>,
    /// Whether one can go on with it later, when the agent has ended.
    stays: bool,
}

fn size(message: &Message) -> usize {
    match message {
        Message::Person(text) | Message::Note(text) | Message::Result { text, .. } => text.len(),
        Message::Reply(reply) => {
            let calls: usize =
                reply.calls.iter().map(|call| call.arguments.len() + call.name.len() + 40).sum();
            reply.text.len() + reply.thinking.len() + calls
        }
    }
}

/// The same for all agents, and then what is only for this one.
fn instructions() -> Result<String> {
    let prompt = cell::read(PROMPT)?.unwrap_or_default();
    let prompt = String::from_utf8_lossy(&prompt);
    Ok(match prompt.trim() {
        "" => INSTRUCTIONS.to_string(),
        prompt => format!("{INSTRUCTIONS}\n# Your part\n\nThe person who made this cell says:\n\n{prompt}\n"),
    })
}

impl Saved {
    fn new(cell: &Cell) -> Result<Self> {
        let mut conversation = Conversation::new(instructions()?, tools::all());
        let (first, transcript) = memory::start(cell)?;
        conversation.add(Message::Note(first));
        Ok(Saved {
            conversation,
            said: Vec::new(),
            transcript,
            written: 0,
            usage: Usage::default(),
            counted: 0,
        })
    }

    /// About how many tokens the next request takes.
    fn tokens(&self) -> u64 {
        let messages = self.conversation.messages();
        let mut new: usize = messages.iter().skip(self.counted).map(size).sum();
        if self.counted == 0 {
            let tools: usize = self.conversation.tools.iter().map(|tool| tool.description.len() + 400).sum();
            new += self.conversation.instructions.len() + tools;
        }
        self.usage.prompt + self.usage.answer + (new / BYTES_PER_TOKEN) as u64
    }
}

impl Agent {
    pub fn new(
        cell: Cell,
        model: Model,
        goes_on: bool,
        commands: Receiver<Command>,
        events: Sender<Event>,
    ) -> Result<Self> {
        let now = if goes_on {
            let bytes = cell::read(LAST)?.ok_or("there is no conversation to go on with")?;
            serde_json::from_slice(&bytes).map_err(|error| format!("{LAST}: {error}"))?
        } else {
            Saved::new(&cell)?
        };
        Ok(Agent { cell, model, now, commands, later: VecDeque::new(), events, stays: true })
    }

    /// For a conversation with another cell. The last one of the person stays
    /// what it is.
    pub fn for_cell(
        cell: Cell,
        model: Model,
        from: &str,
        commands: Receiver<Command>,
        events: Sender<Event>,
    ) -> Result<Self> {
        let mut now = Saved::new(&cell)?;
        // Another conversation may begin in the same second.
        now.transcript = now.transcript.replace(".md", &format!("-{from}.md"));
        Ok(Agent { cell, model, now, commands, later: VecDeque::new(), events, stays: false })
    }

    fn tell(&self, event: Event) {
        // Nobody listens any more when the agent ends.
        let _ = self.events.send(event);
    }

    /// Does the next thing that the person wants. False if there is nothing.
    pub fn work(&mut self) -> bool {
        let Some(command) = self.later.pop_front().or_else(|| self.commands.try_recv().ok()) else {
            return false;
        };
        let went = self.follow(command);
        let kept = self.keep();
        let is_well = went.is_ok() && kept.is_ok();
        for failure in [went, kept].into_iter().filter_map(|result| result.err()) {
            self.tell(Event::Failed(failure));
        }
        self.tell(Event::Ready(is_well));
        true
    }

    fn follow(&mut self, command: Command) -> Result<()> {
        // What was stopped is the task before.
        self.cell.stop.set(false);
        match command {
            Command::Ask(text) => self.answer(text),
            Command::Run(command) => {
                self.tell(Event::Tool { name: "!".to_string(), title: command.clone() });
                let done = tools::run(&self.cell, &command, Some(u64::MAX))?;
                let note =
                    format!("The person ran this in the cell:\n\n{command}\n\nIt gave:\n\n{}", done.text);
                self.now.conversation.add(Message::Note(note));
                let (outcome, lines, failed) = (done.outcome, done.lines, done.failed);
                self.tell(Event::ToolDone { name: "!".to_string(), title: command, outcome, lines, failed });
                Ok(())
            }
            Command::Compact => self.compact().map_err(|failure| failure.to_string()),
            Command::Model(model) => {
                self.model = *model;
                Ok(())
            }
            Command::New => {
                self.keep()?;
                self.now = Saved::new(&self.cell)?;
                Ok(())
            }
        }
    }

    /// Adds what is new to the transcript.
    fn write_down(&mut self) -> Result<()> {
        let messages = self.now.conversation.messages();
        // A conversation that has not begun leaves nothing.
        if messages.iter().all(|message| matches!(message, Message::Note(_))) {
            return Ok(());
        }
        let new: String = messages[self.now.written..].iter().map(memory::transcribe).collect();
        if !new.is_empty() {
            cell::write(&self.now.transcript, new.as_bytes(), true)?;
            self.now.written = messages.len();
        }
        Ok(())
    }

    /// Writes down all that is needed to go on later.
    fn keep(&mut self) -> Result<()> {
        self.write_down()?;
        if self.now.written == 0 || !self.stays {
            return Ok(());
        }
        let text = serde_json::to_vec(&self.now).map_err(|error| error.to_string())?;
        cell::write(LAST, &text, false)
    }

    fn hear(&mut self, text: String) {
        self.now.said.push(text.clone());
        self.now.conversation.add(Message::Person(text));
    }

    /// Takes in what the person said meanwhile. True if there was something.
    fn listen(&mut self) -> bool {
        let mut heard = false;
        while let Ok(command) = self.commands.try_recv() {
            if let Command::Ask(text) = command {
                self.tell(Event::Heard(text.clone()));
                self.hear(text);
                heard = true;
            } else {
                self.later.push_back(command);
            }
        }
        heard
    }

    fn answer(&mut self, text: String) -> Result<()> {
        self.hear(text);
        for _ in 0..MOST_STEPS {
            let went = self.step();
            // Something may end the agent at any time.
            self.write_down()?;
            match went {
                Ok(true) => {}
                Ok(false) if self.listen() => {}
                Ok(false) => return Ok(()),
                Err(Failure::Stopped) => {
                    self.now.conversation.add(Message::Note("The person stopped you here.".to_string()));
                    return Err("stopped".to_string());
                }
                Err(failure) => return Err(failure.to_string()),
            }
            self.listen();
        }
        Err(format!("it stopped after {MOST_STEPS} steps. Say \"go on\" if it should"))
    }

    fn ask(&self, conversation: &Conversation) -> std::result::Result<crate::engine::Answer, Failure> {
        ask(&self.cell, &self.model, conversation, &mut |piece| self.tell(Event::Piece(piece)), &mut |why| {
            self.tell(Event::Again(why.to_string()))
        })
    }

    /// Asks once and does what the model wants. False if it wants nothing.
    fn step(&mut self) -> std::result::Result<bool, Failure> {
        if self.now.tokens() > self.model.room() {
            self.compact()?;
        }
        let mut answer = self.ask(&self.now.conversation)?;
        self.tell(Event::Reply);
        // Broken arguments would make each later request fail with some
        // engines. The model is told below what was wrong.
        let calls = answer.reply.calls.clone();
        for call in &mut answer.reply.calls {
            let is_whole = serde_json::from_str::<serde_json::Map<_, _>>(&call.arguments).is_ok();
            if !is_whole {
                call.arguments = "{}".to_string();
            }
        }
        let is_empty = answer.reply.text.trim().is_empty() && calls.is_empty();
        self.now.conversation.add(Message::Reply(answer.reply));
        (self.now.usage, self.now.counted) = (answer.usage, self.now.conversation.messages().len());
        self.tell(Event::Usage { usage: answer.usage, room: self.model.room() });
        match answer.ending {
            Ending::TooLong if calls.is_empty() => {
                self.tell(Event::Note(
                    "the answer was cut, since it became longer than max-output".to_string(),
                ));
            }
            Ending::Refused => return Err(Failure::Other("the model refused to answer".to_string())),
            _ if is_empty => return Err(Failure::Other("the model gave an empty answer".to_string())),
            _ => {}
        }
        let goes_on = !calls.is_empty();
        let mut stopped = false;
        for call in calls {
            let title = tools::title(&call);
            stopped = stopped || self.cell.is_stopped();
            // Each call needs a result, whatever happened.
            let text = if stopped {
                "The person stopped you before this was done.".to_string()
            } else {
                self.tell(Event::Tool { name: call.name.clone(), title: title.clone() });
                let done = tools::call(&self.cell, &call);
                stopped = done.stopped;
                let (outcome, lines, failed) = (done.outcome, done.lines, done.failed);
                self.tell(Event::ToolDone { name: call.name.clone(), title, outcome, lines, failed });
                done.text
            };
            self.now.conversation.add(Message::Result { id: call.id, text });
        }
        if stopped || self.cell.is_stopped() { Err(Failure::Stopped) } else { Ok(goes_on) }
    }

    /// Begins a shorter conversation with what matters of this one.
    fn compact(&mut self) -> std::result::Result<(), Failure> {
        let messages = self.now.conversation.messages();
        let kept = recent(messages, self.model.room() as usize * BYTES_PER_TOKEN / 5);
        if messages.len() - kept.len() < 3 {
            return Err(Failure::Other("the conversation is still too short for that".to_string()));
        }
        let kept: Vec<Message> = kept.iter().map(without_thinking).collect();
        // Nothing may be lost if this goes wrong.
        self.keep().map_err(Failure::Other)?;
        self.tell(Event::Compacting);
        // Asked at the end of the conversation as it is, so that the engine
        // still has nearly all of the prompt.
        let mut whole = self.now.conversation.clone();
        whole.add(Message::Note(memory::SUMMARIZE.to_string()));
        let mut summary = None;
        for _ in 0..2 {
            let answer = ask(&self.cell, &self.model, &whole, &mut |_| {}, &mut |_| {});
            match answer {
                Ok(answer) if !answer.reply.text.trim().is_empty() => {
                    self.tell(Event::Usage { usage: answer.usage, room: self.model.room() });
                    summary = Some(answer.reply.text);
                    break;
                }
                Ok(_) => {}
                Err(Failure::Other(why)) => self.tell(Event::Note(format!("no summary: {why}"))),
                Err(failure) => return Err(failure),
            }
        }
        let still_shown = kept.iter().filter(|message| matches!(message, Message::Person(_))).count();
        let said = &self.now.said[..self.now.said.len().saturating_sub(still_shown)];
        // The instructions and tools are the same as before, and still known.
        let mut next = Conversation::new(
            self.now.conversation.instructions.clone(),
            self.now.conversation.tools.clone(),
        );
        next.add(Message::Note(memory::start(&self.cell).map_err(Failure::Other)?.0));
        next.add(Message::Note(memory::after_summary(summary.as_deref(), said, &self.now.transcript)));
        let note = next.messages()[1].clone();
        kept.into_iter().for_each(|message| next.add(message));
        // The transcript has the messages already, but not the summary.
        cell::write(&self.now.transcript, memory::transcribe(&note).as_bytes(), true)
            .map_err(Failure::Other)?;
        self.now.written = next.messages().len();
        self.now.conversation = next;
        (self.now.usage, self.now.counted) = (Usage::default(), 0);
        self.tell(Event::Compacted);
        Ok(())
    }
}

/// The last messages, up to a size, but at least the last one of the person if
/// nothing came after it. They do not begin with a result, which would have
/// lost its call.
fn recent(messages: &[Message], most: usize) -> &[Message] {
    let (mut start, mut used) = (messages.len(), 0);
    for (at, message) in messages.iter().enumerate().rev() {
        used += size(message);
        let is_last = messages[at + 1..].is_empty() && matches!(message, Message::Person(_));
        if used > most && !is_last {
            break;
        }
        if !matches!(message, Message::Result { .. }) {
            start = at;
        }
    }
    &messages[start..]
}

/// Thinking belongs to the conversation that it was made in.
fn without_thinking(message: &Message) -> Message {
    let mut message = message.clone();
    if let Message::Reply(reply) = &mut message {
        reply.thinking.clear();
        reply.sealed.clear();
    }
    message
}
