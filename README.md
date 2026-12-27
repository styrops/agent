# agent

An agent that runs in a cell of [cellsh](https://github.com/styrops/cellsh). You say what you want
done. It writes files, runs programs and scripts, and remembers what it learned for the next time.

It is a program like the others in the cell. It can do what you could do there and nothing
else, and it only reaches its model if your rules allow it.

It is small on purpose: one loop, five tools, no plugins.

## Start

With cellsh from [`dists`](https://github.com/styrops/dists), the agent is in each cell already, and needs no
package. It still needs the rules below.

You need `cellsh`, a cell, and a model that can use tools. `make package` builds the agent, which
expects the `cellsh` repository beside this one, and prints the line to install it with:

    cellsh install work agent-0.0.1.bank --publisher ...

1. Go to the cell with `cellsh work` and type `agent`. The first time it makes an example of
   `/etc/agent.toml`. Say there which model to use, with `vim /etc/agent.toml`:

       model = "local"

       [models.local]
       engine = "vllm"
       url = "http://127.0.0.1:8000/v1"
       model = "name-of-the-model"
       context = 32768

2. Type `agent rules`. It prints the rules that let it ask this model. Nothing in a cell can
   change rules, so put them in the folder of the cell yourself, look at them, and let them count:

       cellsh rules apply work

3. In the cell, see if the model can do what is needed, and then begin:

       agent check
       agent

`agent "check the pumps"` does one task and ends. The answer goes to the output, and what it does
on the way to the errors. `--continue` goes on with the last conversation, and `--model NAME` takes
another model. From outside, `cellsh work -a` starts it at once, and `cellsh work -a "check the pumps"` gives it
one task.

## Its part

All agents have the same [instructions](src/instructions.md). What only the one in this cell should know goes in
`/etc/prompt.md`, such as "You look after the pumps in hall 2. Never change a valve." It is added to the instructions
in each new conversation. With `cellsh up`, write it as `prompt` in `cells.yaml`.

A prompt is a wish. What the agent cannot do is only sure in the rules.

## While it works

You can go on writing. It sees that after the step it is in. `/help` shows all commands, such as
`/memory`, `/services`, `/cells`, `/compact` and `/model`. `!ls /` runs a command yourself, and the agent sees
what it gave. Esc stops it. `cellsh stop work` from another terminal does too.

Close the terminal, and it goes on without you. `cellsh attach work` comes back.

## What it can do

| Tool     | What it does                                                   |
|----------|----------------------------------------------------------------|
| `run`    | runs a command line, in a session of its own                   |
| `read`   | reads a file                                                   |
| `write`  | writes a file                                                  |
| `edit`   | replaces text in a file                                        |
| `search` | finds lines in the memory and in earlier conversations         |

At the start of each conversation it is told which programs the cell has, also those from packages.

With the program `cron` it can plan 5 commands at most, each at least 10 minutes apart. cellsh keeps
to that, not the agent. Your own schedule can wake it too, with a line such as
`0 6 * * * agent "check the pumps"`.

It can also write a script and let it run all the time as a
[service](https://github.com/styrops/cellsh/blob/main/docs/SERVICES.md), such as one that sends a
value every ten seconds. That goes on when the agent has ended, and needs no model.

## Answering other cells

If the cell is in a [network](https://github.com/styrops/cellsh/blob/main/docs/NETWORKS.md), it can
answer what other cells ask with `cell msg`. Make it a service in the cell, with the file
`/etc/systemd/system/agent.service`:

    [Unit]
    Description=Answers other cells
    [Service]
    ExecStart=agent serve
    Restart=on-failure
    RestartSec=10
    [Install]
    WantedBy=multi-user.target

    systemctl enable --now agent

Add who may ask to `agent.rules`, outside of the cell, and apply it:

    accept PUT lead /message
      body text up to 4000
      reply text up to 8000
      answer within 10 minutes
      at most 20 per hour

Each cell has a conversation of its own, which begins anew after an hour of silence. `journalctl -u
agent` shows what was asked and done. A cell that may ask can also have scripts and services made
here, and nobody approves that. The other rules of this cell limit what those can reach.

## What it remembers

- **The memory** is `/memory` in the cell: short pages in Markdown that link to each other, which
  the agent writes itself. Each conversation begins with `/memory/index.md`. You can change the
  pages too, and see in the history who wrote what.
- **The transcripts** are in `/transcripts`: each conversation in full, with all that tools gave.
- **When a conversation becomes too long**, the agent writes notes for itself, and goes on with
  those, what you wrote, and the last steps. The transcript still has everything.

Passwords that you type in a conversation end up in the transcript, so do not.

## Models

| Setting           | Meaning                                                                   |
|-------------------|---------------------------------------------------------------------------|
| `engine`          | `strata`, `vllm`, `sglang`, `llama.cpp`, `ollama`, `openai` or `anthropic` |
| `context`         | tokens for all that is sent and answered                                  |
| `max-output`      | tokens for one answer, 8192 if not given                                  |
| `thinking`        | `false`, `true` or a level such as `"low"`. `false` if not given          |
| `return-thinking` | whether the model gets its earlier thinking back                          |
| `extra`           | more fields for each request, such as `{ temperature = 0.2 }`             |

Only `strata` was tried with a real model so far. The others follow the documentation of the
engines. Some models refuse `thinking = false` and say so. Give them a level.

If a model wants a key, give it to cellsh with `cellsh login add`. The agent never sees it.

**The cache.** An engine keeps what it worked out for a prompt, and uses it again as far as the
next one begins in the same way. So the agent only ever adds to the end of a conversation, and a test
checks that. The status line shows how much was cached, and `agent check` measures it. vLLM and
SGLang only say it with `--enable-prompt-tokens-details` and `--enable-cache-report`. Try
`thinking` both ways: with some engines, a model that does not think is slower, since less of the
prompt can be used again.

## What keeps it in

The cell does. The agent is WebAssembly and has no way to open a connection or to see a file of the
computer. It can change its memory, its transcripts and `/etc/agent.toml`, and the history of the
cell shows that. It cannot change the rules, the log of requests, the programs or your schedule.

What it has read can be sent to its model, so choose one whose owner you trust.

## The code

| File              | What it is                                                     |
|-------------------|----------------------------------------------------------------|
| `agent.rs`        | the loop, and how a conversation is shortened                  |
| `conversation.rs` | what was said, in a form that belongs to no engine             |
| `engine/`         | one adapter for each form of request                           |
| `ask.rs`          | sends a request and reads the stream                           |
| `tools.rs`        | the tools                                                      |
| `memory.rs`       | the first message, the search, transcripts and summaries       |
| `cell.rs`         | files, commands and waiting, with `cellsh-cell`                |
| `ui.rs`           | the screen, with `cellsh-tui`                                  |
| `package/`        | what makes it a package                                        |

There are no threads in a cell. While the agent waits for a model or a command, it looks after the
keys and the screen in between.

`make test` runs the agent in a real cell with an engine that says what the test wants.

MIT license.
