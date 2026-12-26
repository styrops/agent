//! What the person sees: the conversation above, which stays in the terminal,
//! and below it what happens now and a field to type in.

use std::collections::VecDeque;
use std::io;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use cellsh_tui::{
    Buffer, Event as Pressed, Input, Key, Line, Position, Rect, Screen, Span, Stylize, Terminal, markdown,
    wrap,
};

use crate::agent::{Command, Event};
use crate::cell::{self, Cell};
use crate::config::{Config, Model, Result};
use crate::conversation::Usage;
use crate::engine::Piece;

const HELP: &str = "\
Write what you want done. You can go on writing while it works.

/memory      the index of the memory, or /memory PAGE
/cron        what the cell does by itself, and when
/services    what runs in it all the time
/cells       the other cells, and what they are there for
/compact     shorten the conversation now
/new         begin a new conversation
/model       the models, or /model NAME to use another one
/exit        end, also with Ctrl-D
!COMMAND     run something in the cell yourself; the agent sees what it gave

Esc          stop what it does
Alt-Enter    a new line, also Ctrl-J
Ctrl-O       show long output in full, or only its beginning";

/// Lines of output that are shown before the rest is left out.
const FEW: usize = 6;
const FEW_OF_DIFF: usize = 30;
const WAVES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub struct Ui {
    /// To run something that takes no time.
    cell: Cell,
    /// Set to stop what the agent does.
    stop: Rc<std::cell::Cell<bool>>,
    config: Config,
    model: Model,
    commands: Sender<Command>,
    input: Input,
    /// Said while the agent works, and not heard yet.
    waiting: VecDeque<String>,
    /// How many commands are not done.
    open: usize,
    since: Instant,
    /// What comes of a reply.
    text: String,
    thinks: bool,
    doing: String,
    usage: Usage,
    room: u64,
    shows_all: bool,
    /// The last output that was not shown in full.
    folded: Vec<Line<'static>>,
    printed: Vec<Line<'static>>,
    pub over: bool,
}

fn short(tokens: u64) -> String {
    if tokens < 10_000 { tokens.to_string() } else { format!("{}k", tokens / 1000) }
}

/// Puts a mark before the first line and spaces before the others.
fn marked(mark: Span<'static>, lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    let place = |(at, mut line): (usize, Line<'static>)| {
        line.spans.insert(0, if at == 0 { mark.clone() } else { Span::raw("  ") });
        line
    };
    lines.into_iter().enumerate().map(place).collect()
}

fn cut(text: &str, most: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    let is_whole = line.chars().count() <= most && text.lines().count() < 2;
    if is_whole { line.to_string() } else { line.chars().take(most).chain(['…']).collect() }
}

impl Ui {
    pub fn new(
        stop: Rc<std::cell::Cell<bool>>,
        config: Config,
        model: Model,
        commands: Sender<Command>,
    ) -> Self {
        let title = Line::from(vec!["nucleus ".bold(), format!("with {}", model.name).dim()]);
        let help = Line::from("/help says what you can do".dim());
        Ui {
            room: model.room(),
            cell: Cell::new(Rc::default(), || {}),
            stop,
            config,
            model,
            commands,
            input: Input::default(),
            waiting: VecDeque::new(),
            open: 0,
            since: Instant::now(),
            text: String::new(),
            thinks: false,
            doing: String::new(),
            usage: Usage::default(),
            shows_all: false,
            folded: Vec::new(),
            printed: vec![title, help, Line::default()],
            over: false,
        }
    }

    fn print(&mut self, lines: Vec<Line<'static>>) {
        self.printed.extend(lines);
        self.printed.push(Line::default());
    }

    fn give(&mut self, command: Command) {
        if self.open == 0 {
            self.since = Instant::now();
        }
        self.open += 1;
        if self.commands.send(command).is_err() {
            self.over = true;
        }
    }

    fn print_reply(&mut self) {
        let text = std::mem::take(&mut self.text);
        (self.thinks, self.doing) = (false, String::new());
        if !text.trim().is_empty() {
            self.print(marked("● ".cyan(), markdown(text.trim())));
        }
    }

    fn said(&mut self, text: &str) {
        let lines = text.lines().map(|line| Line::from(line.to_string().bold())).collect();
        self.print(marked("› ".blue(), lines));
    }

    pub fn happened(&mut self, event: Event) {
        match event {
            Event::Heard(text) => {
                self.waiting.pop_front();
                self.open = self.open.saturating_sub(1);
                self.said(&text);
            }
            Event::Piece(Piece::Text(text)) => {
                self.text.push_str(&text);
                self.thinks = false;
            }
            Event::Piece(Piece::Thinking(_)) => self.thinks = true,
            Event::Piece(Piece::Call(name)) => self.doing = format!("prepares {name}"),
            Event::Again(why) => {
                self.text.clear();
                self.print(vec![format!("{why}. It asks again").yellow().into()]);
            }
            Event::Reply => self.print_reply(),
            Event::Tool { name, title } => self.doing = format!("{name} {}", cut(&title, 60)),
            Event::ToolDone { name, title, outcome, lines, failed } => {
                self.doing.clear();
                self.tool_done(&name, &title, outcome, lines, failed);
            }
            Event::Usage { usage, room } => (self.usage, self.room) = (usage, room),
            Event::Compacting => self.doing = "shortens the conversation".to_string(),
            Event::Compacted => {
                self.doing.clear();
                self.usage = Usage::default();
                self.print(vec!["the conversation was shortened. All of it is in /transcripts".dim().into()]);
            }
            Event::Note(text) => self.print(vec![text.yellow().into()]),
            Event::Failed(why) => {
                // As far as it came.
                self.print_reply();
                self.print(why.lines().map(|line| line.to_string().red().into()).collect());
            }
            Event::Ready(_) => {
                self.open = self.open.saturating_sub(1);
                (self.thinks, self.doing) = (false, String::new());
            }
        }
    }

    fn tool_done(
        &mut self,
        name: &str,
        title: &str,
        outcome: String,
        lines: Vec<Line<'static>>,
        failed: bool,
    ) {
        let mark = if failed { "● ".red() } else { "● ".green() };
        let mut titles = title.lines();
        let first = titles.next().unwrap_or_default().to_string();
        let outcome = if failed { outcome.red() } else { outcome.dim() };
        let mut shown =
            vec![Line::from(vec![mark, format!("{name} ").bold(), first.into(), "  ".into(), outcome])];
        shown.extend(titles.map(|line| Line::from(format!("  {line}"))));
        let few = if matches!(name, "write" | "edit") { FEW_OF_DIFF } else { FEW };
        let count = lines.len();
        let indented = |line: Line<'static>| {
            let is_plain = line.spans.len() == 1;
            let mut line = line;
            line.spans.insert(0, Span::raw("  "));
            if is_plain { line.dim() } else { line }
        };
        let lines: Vec<_> = lines.into_iter().map(indented).collect();
        if self.shows_all || count <= few + 1 {
            shown.extend(lines);
        } else {
            shown.extend(lines.iter().take(few).cloned());
            shown.push(format!("  … {} more lines, Ctrl-O shows them", count - few).dim().into());
            self.folded = lines;
        }
        self.print(shown);
    }

    fn enter(&mut self) -> Result<()> {
        let text = self.input.take().trim().to_string();
        if let Some(command) = text.strip_prefix('!') {
            if !command.trim().is_empty() {
                self.give(Command::Run(command.trim().to_string()));
            }
            return Ok(());
        }
        let Some(command) =
            text.strip_prefix('/').filter(|command| !command.contains('/') || command.starts_with("memory"))
        else {
            if !text.is_empty() {
                if self.open == 0 {
                    self.said(&text);
                } else {
                    self.waiting.push_back(text.clone());
                }
                self.give(Command::Ask(text));
            }
            return Ok(());
        };
        let (name, rest) = command.split_once(char::is_whitespace).unwrap_or((command, ""));
        match (name, rest.trim()) {
            ("help", _) => self.print(HELP.lines().map(|line| Line::from(line.to_string())).collect()),
            ("exit" | "quit", _) => self.over = true,
            ("compact", _) => self.give(Command::Compact),
            ("new", _) => {
                self.usage = Usage::default();
                self.give(Command::New);
                self.print(vec!["a new conversation".dim().into()]);
            }
            ("memory", page) => {
                let page = if page.is_empty() { "index.md" } else { page };
                let path = format!("/memory/{}", page.trim_start_matches("/memory/"));
                let bytes = cell::read(&path)?.ok_or_else(|| format!("there is no {path} yet"))?;
                self.print(markdown(&String::from_utf8_lossy(&bytes)));
            }
            (what @ ("cron" | "services" | "cells"), _) => {
                let (command, nothing) = match what {
                    "cron" => ("cron list", "nothing is planned"),
                    "services" => ("systemctl list-units", "there are no services"),
                    _ => ("cell list", "there are no other cells"),
                };
                let (output, _) = self.cell.run(command, Duration::from_secs(10))?;
                let text = match output.text() {
                    text if text.is_empty() => nothing.to_string(),
                    text => text,
                };
                self.print(text.lines().map(|line| Line::from(line.to_string())).collect());
            }
            ("model", "") => {
                let line = |(name, model): (&String, &Model)| {
                    let mark = if *name == self.model.name { "› " } else { "  " };
                    Line::from(vec![
                        mark.into(),
                        name.clone().bold(),
                        format!("  {} at {}", model.model, model.url).dim(),
                    ])
                };
                self.print(self.config.models.iter().map(line).collect());
            }
            ("model", name) => {
                self.model = self.config.model(name)?;
                self.room = self.model.room();
                self.print(vec![format!("it uses {name} from now on").dim().into()]);
                self.give(Command::Model(Box::new(self.model.clone())));
            }
            _ => return Err(format!("there is no /{name}. /help shows what there is")),
        }
        Ok(())
    }

    pub fn pressed(&mut self, event: Pressed) {
        match event {
            Pressed::End => self.over = true,
            Pressed::Paste(text) => self.input.insert(&text),
            Pressed::Size(..) => {}
            Pressed::Key(Key::Enter) => {
                if let Err(why) = self.enter() {
                    self.print(vec![why.red().into()]);
                }
            }
            Pressed::Key(Key::Escape | Key::Ctrl('c')) if self.open > 0 => {
                self.stop.set(true);
                self.doing = "stops".to_string();
            }
            Pressed::Key(Key::Ctrl('c' | 'd')) if self.input.is_empty() => self.over = true,
            Pressed::Key(Key::Ctrl('c')) => self.input.set(""),
            Pressed::Key(Key::Ctrl('o')) => {
                self.shows_all = !self.shows_all;
                let folded = std::mem::take(&mut self.folded);
                if self.shows_all && !folded.is_empty() {
                    self.print(folded);
                }
            }
            Pressed::Key(key) => {
                self.input.press(key);
            }
        }
    }

    fn status(&self) -> Line<'static> {
        let used = self.usage.prompt + self.usage.answer;
        let mut parts = vec![self.model.name.clone(), format!("{}% full", used * 100 / self.room.max(1))];
        if let (Some(cached), 1..) = (self.usage.cached, self.usage.prompt) {
            let part = cached * 100 / self.usage.prompt;
            parts.push(format!("{} tokens, {part}% cached", short(self.usage.prompt)));
        }
        if self.shows_all {
            parts.push("shows all output".to_string());
        }
        Line::from(parts.join(" · ").dim())
    }

    /// The lines below, and where the cursor is.
    fn below(&self, columns: usize, rows: usize) -> (Vec<Line<'static>>, Position) {
        let mut lines = Vec::new();
        let mut typed = Vec::new();
        let (field, cursor) = self.input.lines(columns.saturating_sub(2));
        // The part of the field around the cursor, if it is long.
        let room = (rows / 3).max(1);
        let skip = (cursor.1 + 1).saturating_sub(room);
        for (at, line) in field.into_iter().enumerate().skip(skip).take(room) {
            typed.push(Line::from(vec![if at == 0 { "› ".blue() } else { "  ".into() }, line.into()]));
        }
        if self.open > 0 {
            let coming: Vec<Line> = markdown(self.text.trim_start())
                .iter()
                .flat_map(|line| wrap(line, columns.saturating_sub(2), 0))
                .collect();
            let room = rows.saturating_sub(typed.len() + self.waiting.len() + 5);
            let skip = coming.len().saturating_sub(room);
            if !coming.is_empty() {
                lines.extend(marked("● ".cyan(), coming.into_iter().skip(skip).collect()));
                lines.push(Line::default());
            }
            let wave = WAVES[(self.since.elapsed().as_millis() / 100) as usize % WAVES.len()];
            let doing = match self.doing.as_str() {
                "" if self.thinks => "thinks",
                "" if self.text.is_empty() => "waits for the model",
                "" => "writes",
                doing => doing,
            };
            let doing = format!("{doing}  {} s · Esc stops it", self.since.elapsed().as_secs());
            lines.push(Line::from(vec![format!("{wave} ").cyan(), doing.dim()]));
            lines.extend(
                self.waiting.iter().map(|text| Line::from(format!("  next: {}", cut(text, 60)).dim())),
            );
        }
        let row = lines.len() + cursor.1 - skip;
        lines.extend(typed);
        lines.push(self.status());
        (lines, Position::new(cursor.0 as u16 + 2, row as u16))
    }

    pub fn draw<W: io::Write>(&mut self, screen: &mut Screen<W>, size: (u16, u16)) -> io::Result<()> {
        self.printed.drain(..).for_each(|line| screen.print(line));
        let (lines, cursor) = self.below(usize::from(size.0), usize::from(size.1));
        screen.draw(size, lines.len() as u16, |area: Rect, buffer: &mut Buffer| {
            // If there is no room for all, the end matters most.
            let skip = lines.len().saturating_sub(usize::from(area.height));
            for (row, line) in lines.iter().skip(skip).enumerate() {
                buffer.set_line(0, row as u16, line, area.width);
            }
            cursor.y.checked_sub(skip as u16).map(|y| Position::new(cursor.x, y))
        })
    }
}

/// The screen and the keyboard, with what is shown.
pub struct Front {
    pub ui: Ui,
    events: Receiver<Event>,
    terminal: Terminal,
    screen: Screen<io::Stdout>,
}

impl Front {
    pub fn new(ui: Ui, events: Receiver<Event>) -> io::Result<Self> {
        Ok(Front { ui, events, terminal: Terminal::open()?, screen: Screen::below(io::stdout()) })
    }

    fn look(&mut self, longest: Duration) -> io::Result<()> {
        self.events.try_iter().for_each(|event| self.ui.happened(event));
        self.ui.draw(&mut self.screen, self.terminal.size())?;
        let mut longest = longest;
        while let Some(event) = self.terminal.event(longest)? {
            self.ui.pressed(event);
            longest = Duration::ZERO;
        }
        Ok(())
    }

    /// Shows what is new and takes the keys, for no longer than this if there
    /// are none.
    pub fn attend(&mut self, longest: Duration) {
        // Without a screen nobody is there any more.
        if self.look(longest).is_err() {
            self.ui.over = true;
        }
        if self.ui.over {
            self.ui.stop.set(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;
    use crate::config::EXAMPLE;

    fn ui() -> (Ui, Receiver<Command>) {
        let config = Config::parse(EXAMPLE).unwrap();
        let model = config.model("local").unwrap();
        let (sender, receiver) = channel();
        (Ui::new(Rc::default(), config, model, sender), receiver)
    }

    fn shown(ui: &mut Ui) -> String {
        let above: Vec<String> = ui.printed.drain(..).map(|line| line.to_string()).collect();
        let below: Vec<String> = ui.below(60, 20).0.iter().map(ToString::to_string).collect();
        format!("{}\n==\n{}", above.join("\n"), below.join("\n"))
    }

    fn say(ui: &mut Ui, text: &str) {
        ui.pressed(Pressed::Paste(text.to_string()));
        ui.pressed(Pressed::Key(Key::Enter));
    }

    #[test]
    fn a_conversation_is_shown() {
        let (mut ui, commands) = ui();
        say(&mut ui, "check the pump");
        assert!(matches!(commands.try_recv(), Ok(Command::Ask(text)) if text == "check the pump"));
        ui.happened(Event::Piece(Piece::Text("I **look**".to_string())));
        let text = shown(&mut ui);
        assert!(
            text.contains("› check the pump") && text.contains("● I look") && text.contains("writes"),
            "{text}"
        );
        say(&mut ui, "and the valve");
        assert!(shown(&mut ui).contains("next: and the valve"));
        ui.happened(Event::Reply);
        ui.happened(Event::Heard("and the valve".to_string()));
        let lines = (0..20).map(|number| Line::from(format!("line {number}"))).collect();
        let (name, title, outcome) = ("run".to_string(), "ls /".to_string(), "ok  0.1 s".to_string());
        ui.happened(Event::ToolDone { name, title, outcome, lines, failed: false });
        let text = shown(&mut ui);
        assert!(text.contains("● run ls /  ok  0.1 s") && text.contains("… 14 more lines"), "{text}");
        assert!(!text.contains("line 6") && !text.contains("next:"), "{text}");
        ui.pressed(Pressed::Key(Key::Ctrl('o')));
        assert!(shown(&mut ui).contains("line 19"));
        ui.pressed(Pressed::Key(Key::Escape));
        assert!(ui.stop.get() && !ui.over);
        ui.happened(Event::Piece(Piece::Text("half of".to_string())));
        ui.happened(Event::Failed("stopped".to_string()));
        assert!(shown(&mut ui).contains("● half of"));
        ui.happened(Event::Ready(false));
        assert!(!shown(&mut ui).contains("Esc stops"));
        ui.pressed(Pressed::Key(Key::Ctrl('d')));
        assert!(ui.over);
    }

    #[test]
    fn commands_are_not_said_to_the_agent() {
        let (mut ui, commands) = ui();
        say(&mut ui, "/hlp");
        assert!(shown(&mut ui).contains("there is no /hlp"));
        say(&mut ui, "/model other");
        assert!(shown(&mut ui).contains("There is: local"));
        assert!(commands.try_recv().is_err());
        say(&mut ui, "/var/log is full");
        assert!(matches!(commands.try_recv(), Ok(Command::Ask(_))));
        say(&mut ui, "!ls /");
        assert!(matches!(commands.try_recv(), Ok(Command::Run(command)) if command == "ls /"));
    }
}
