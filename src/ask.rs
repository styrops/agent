//! Asks a model. The request goes through the membrane, by the rules that a
//! person wrote for the agent.

use std::io::Read;
use std::time::{Duration, Instant};

use cellsh_cell::http;
use serde_json::Value;

use crate::cell::Cell;
use crate::config::Model;
use crate::conversation::Conversation;
use crate::engine::{self, Answer, Ending, Piece, Reader, Request};

/// How long to wait before asking again, each time.
const AGAIN: [u64; 5] = [1, 2, 5, 15, 30];

/// The longest error that is worth reading.
const MOST_OF_ERROR: usize = 64 * 1024;

#[derive(Debug, PartialEq)]
pub enum Failure {
    /// By the person.
    Stopped,
    /// The rules of the cell do not allow it. A program is not told more.
    NotAllowed,
    Other(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Stopped => write!(f, "stopped"),
            Failure::NotAllowed => write!(
                f,
                "the rules of the cell do not allow the request to the model. `agent rules` prints \
                 rules that would, and outside of the cell `cellsh log NAME --stopped` says why"
            ),
            Failure::Other(why) => write!(f, "{why}"),
        }
    }
}

/// How one try went wrong, and whether another one may help.
struct Miss(Failure, bool);

fn again(why: impl ToString) -> Miss {
    Miss(Failure::Other(why.to_string()), true)
}

/// Reads what came, a line for each event.
fn events(rest: &mut Vec<u8>, reader: &mut dyn Reader, give: &mut dyn FnMut(Piece)) -> Result<(), String> {
    while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
        let line: Vec<u8> = rest.drain(..=end).collect();
        // Other lines have the name of the event, which is in the data too.
        let Some(data) = line.strip_prefix(b"data:") else { continue };
        let data = data.trim_ascii();
        if data == b"[DONE]" {
            continue;
        }
        let data: Value =
            serde_json::from_slice(data).map_err(|error| format!("the engine sent no JSON: {error}"))?;
        reader.event(&data)?.into_iter().for_each(&mut *give);
    }
    Ok(())
}

fn once(
    cell: &Cell,
    model: &Model,
    request: &Request,
    body: &[u8],
    give: &mut dyn FnMut(Piece),
) -> Result<Answer, Miss> {
    let stopped = || if cell.is_stopped() { Err(Miss(Failure::Stopped, false)) } else { Ok(()) };
    let sent = http::send("POST", &request.url, &request.headers, body).map_err(|failure| match failure {
        http::Failure::Stopped => Miss(Failure::NotAllowed, false),
        failure => Miss(Failure::Other(failure.to_string()), false),
    })?;
    while !cell.wait(Some(&sent)) {
        stopped()?;
    }
    let mut answer = sent.answer().map_err(|_| again("no answer from the engine"))?;
    let mut reader = engine::reader(model);
    let (mut rest, mut buffer) = (Vec::new(), vec![0; 64 * 1024]);
    loop {
        stopped()?;
        if !cell.wait(Some(&answer.body)) {
            continue;
        }
        let length = answer.body.read(&mut buffer).map_err(|_| again("the answer was cut off"))?;
        rest.extend(&buffer[..length]);
        if length == 0 || answer.status != 200 && rest.len() > MOST_OF_ERROR {
            break;
        }
        if answer.status == 200 {
            events(&mut rest, &mut *reader, give).map_err(again)?;
        }
    }
    if answer.status != 200 {
        let why = engine::error(&String::from_utf8_lossy(&rest));
        let why = format!("the engine answered {}: {why}", answer.status);
        return Err(Miss(Failure::Other(why), matches!(answer.status, 408 | 429 | 500..)));
    }
    let answer = reader.finish();
    if answer.ending == Ending::None { Err(again("the answer ended too early")) } else { Ok(answer) }
}

/// Asks, and asks again if that may help. `missed` is told why, and all pieces
/// so far are then to be forgotten.
pub fn ask(
    cell: &Cell,
    model: &Model,
    conversation: &Conversation,
    give: &mut dyn FnMut(Piece),
    missed: &mut dyn FnMut(&str),
) -> Result<Answer, Failure> {
    let request = engine::request(model, conversation);
    let body = request.body.to_string();
    let mut waits = AGAIN.iter();
    loop {
        let Miss(failure, may_help) = match once(cell, model, &request, body.as_bytes(), give) {
            Ok(mut answer) => {
                answer.reply.model.clone_from(&model.model);
                return Ok(answer);
            }
            Err(miss) => miss,
        };
        let Some(wait) = waits.next().filter(|_| may_help) else { return Err(failure) };
        missed(&failure.to_string());
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(*wait) {
            if cell.is_stopped() {
                return Err(Failure::Stopped);
            }
            cell.wait(None);
        }
    }
}
