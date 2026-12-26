//! An agent that runs in a cell of cellsh.

mod agent;
mod ask;
mod cell;
mod check;
mod config;
mod conversation;
mod engine;
mod memory;
mod serve;
mod tools;
mod ui;

use std::cell::RefCell;
use std::io::{IsTerminal, Write};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use agent::{Agent, Command, Event};
use cell::Cell;
use cellsh_tui::plain;
use config::{Config, Result};
use engine::Piece;

const USAGE: &str = "\
usage: nucleus [--continue] [--model NAME]         work with the agent
       nucleus [--continue] [--model NAME] TASK    do one task, and end
       nucleus serve [--model NAME]                answer what other cells write with `cell msg`
       nucleus check [--model NAME]                try whether a model can be used
       nucleus rules [--model NAME]                the rules that the cell needs for it";

#[derive(Default)]
struct Arguments {
    words: Vec<String>,
    goes_on: bool,
    model: Option<String>,
}

fn arguments() -> Result<Arguments> {
    let mut found = Arguments::default();
    let mut given = std::env::args().skip(1);
    while let Some(argument) = given.next() {
        match argument.as_str() {
            "--continue" => found.goes_on = true,
            "--model" => found.model = Some(given.next().ok_or(USAGE)?),
            option if option.starts_with('-') => return Err(USAGE.to_string()),
            _ => found.words.push(argument),
        }
    }
    Ok(found)
}

/// Shows a task without a screen. The answer goes to the output, and what the
/// agent does on the way to the errors.
#[derive(Default)]
struct Plain {
    answer: String,
    is_well: bool,
    /// Why it is not.
    failure: String,
}

impl Plain {
    fn happened(&mut self, event: Event) {
        match event {
            Event::Piece(Piece::Text(text)) => self.answer.push_str(&text),
            Event::Again(why) => {
                self.answer.clear();
                eprintln!("{}. It asks again", plain(&why));
            }
            Event::Tool { name, title } => {
                // What came before a tool was not the answer.
                for line in std::mem::take(&mut self.answer).trim().lines() {
                    eprintln!("{}", plain(line));
                }
                eprintln!("{name}: {}", plain(&title));
            }
            Event::ToolDone { outcome, .. } => eprintln!("  {}", plain(&outcome)),
            Event::Note(text) => eprintln!("{}", plain(&text)),
            Event::Failed(why) => {
                eprintln!("nucleus: {why}");
                self.failure = why;
            }
            Event::Ready(is_well) => {
                let is_terminal = std::io::stdout().is_terminal();
                for line in self.answer.trim().lines() {
                    let line = if is_terminal { plain(line) } else { line.to_string() };
                    // Whoever read this may be gone.
                    let _ = writeln!(std::io::stdout(), "{line}");
                }
                self.is_well = is_well;
            }
            _ => {}
        }
    }
}

fn work() -> Result<bool> {
    let Arguments { words, goes_on, model } = arguments()?;
    let text = words.join(" ");
    if text == "help" {
        println!("{USAGE}");
        return Ok(true);
    }
    let config = Config::load()?;
    let model = config.model(model.as_ref().unwrap_or(&config.model))?;
    match text.as_str() {
        "check" => return check::check(&Cell::new(Rc::default(), || {}), &model),
        "rules" => {
            println!("{}", check::rules(&model));
            return Ok(true);
        }
        "serve" => return serve::serve(&model).map(|()| true),
        _ => {}
    }
    let is_there = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if text.is_empty() && !is_there {
        return Err("there is no terminal here, so give it a task".to_string());
    }
    let stop = Rc::default();
    let (commands, received) = channel();
    let (sender, events) = channel();
    if !text.is_empty() {
        let shown = Rc::new((RefCell::new(Plain::default()), events));
        let show = |shown: &(RefCell<Plain>, Receiver<Event>)| {
            shown.1.try_iter().for_each(|event| shown.0.borrow_mut().happened(event));
        };
        let attended = Rc::clone(&shown);
        let cell = Cell::new(stop, move || show(&attended));
        let mut agent = Agent::new(cell, model, goes_on, received, sender)?;
        // Cannot fail, since the agent has the other end.
        let _ = commands.send(Command::Ask(text));
        agent.work();
        show(&shown);
        let is_well = shown.0.borrow().is_well;
        return Ok(is_well);
    }
    // Before the screen, so that an error stays to be read.
    let ui = ui::Ui::new(Rc::clone(&stop), config, model.clone(), commands);
    let front = Rc::new(RefCell::new(None::<ui::Front>));
    let attended = Rc::clone(&front);
    let cell = Cell::new(stop, move || {
        if let Some(front) = &mut *attended.borrow_mut() {
            front.attend(Duration::ZERO);
        }
    });
    let mut agent = Agent::new(cell, model, goes_on, received, sender)?;
    front.replace(Some(ui::Front::new(ui, events).map_err(|error| error.to_string())?));
    loop {
        if let Some(front) = &mut *front.borrow_mut() {
            front.attend(Duration::from_secs(1));
            if front.ui.over {
                break;
            }
        }
        while agent.work() {
            if front.borrow().as_ref().is_none_or(|front| front.ui.over) {
                break;
            }
        }
    }
    // Gives the terminal back.
    front.replace(None);
    Ok(true)
}

fn main() -> ExitCode {
    match work() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("nucleus: {error}");
            ExitCode::FAILURE
        }
    }
}
