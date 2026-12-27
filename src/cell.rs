//! What the agent uses of the cell that it runs in: files, commands, and time
//! to wait. While it waits, somebody else can look after the screen.

use std::cell::{Cell as Value, RefCell};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use cellsh_cell::command;

use crate::config::Result;

/// How often the screen is looked after, while something else goes on.
const LOOK: Duration = Duration::from_millis(40);

/// More output than this is not kept.
const MOST: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct Cell {
    /// Set when the person wants to stop.
    pub stop: Rc<Value<bool>>,
    attend: Rc<RefCell<dyn FnMut()>>,
    attended: Rc<Value<Instant>>,
}

#[derive(Debug, Default)]
pub struct Output {
    pub code: i32,
    /// All that it wrote, in the order that it came.
    pub bytes: Vec<u8>,
    pub took: Duration,
}

impl Output {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

/// How something ended that did not end by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// By the person.
    Stopped,
    TooLong,
}

impl Cell {
    /// `attend` is called again and again while the agent waits. It must not
    /// wait itself.
    pub fn new(stop: Rc<Value<bool>>, attend: impl FnMut() + 'static) -> Self {
        let attended = Rc::new(Value::new(Instant::now()));
        Cell { stop, attend: Rc::new(RefCell::new(attend)), attended }
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.get()
    }

    /// Waits a little, for something new if there is a thing to wait for.
    pub fn wait(&self, other: Option<&dyn AsFd>) -> bool {
        let is_there = cellsh_cell::wait(other, LOOK).other;
        if !is_there || self.attended.get().elapsed() >= LOOK {
            (self.attend.borrow_mut())();
            self.attended.set(Instant::now());
        }
        is_there
    }

    /// Runs a command in a session of its own.
    pub fn run(&self, line: &str, longest: Duration) -> Result<(Output, Option<Cut>)> {
        let start = Instant::now();
        let mut command = command::run(line).map_err(|failure| failure.to_string())?;
        let (mut output, mut buffer) = (Output::default(), vec![0; 64 * 1024]);
        loop {
            let cut = if self.is_stopped() {
                Some(Cut::Stopped)
            } else {
                (start.elapsed() > longest).then_some(Cut::TooLong)
            };
            if cut.is_some() {
                // This ends it.
                drop(command);
                output.took = start.elapsed();
                return Ok((output, cut));
            }
            if self.wait(Some(&command)) {
                let length = command.read(&mut buffer).map_err(|error| error.to_string())?;
                if length == 0 {
                    break;
                }
                let room = MOST.saturating_sub(output.bytes.len()).min(length);
                output.bytes.extend(&buffer[..room]);
            }
        }
        output.code = command.status();
        output.took = start.elapsed();
        Ok((output, None))
    }
}

/// Reads a file. `None` if there is none.
pub fn read(path: &str) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{path}: {error}")),
    }
}

/// Writes a file and makes the folders it is in. With `more`, adds to its end.
pub fn write(path: &str, bytes: &[u8], more: bool) -> Result<()> {
    let write = || {
        if let Some(folder) = Path::new(path).parent() {
            fs::create_dir_all(folder)?;
        }
        let mut file = OpenOptions::new().create(true).write(true).append(more).truncate(!more).open(path)?;
        file.write_all(bytes)
    };
    write().map_err(|error| format!("{path}: {error}"))
}
