//! The agent in a real cell with its rules, and an engine that says what the
//! test wants. `make test` builds the program first.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;

/// What the engine answers: a status, and either an error or events.
type Script = Vec<(u16, Vec<Value>)>;

struct Test {
    folder: TempDir,
    asked: Arc<Mutex<Vec<Value>>>,
}

fn says(text: &str) -> (u16, Vec<Value>) {
    (200, vec![delta(json!({"content": text})), end("stop")])
}

fn calls(name: &str, arguments: &str) -> (u16, Vec<Value>) {
    let (first, second) = arguments.split_at(arguments.len() / 2);
    let start = json!({"index": 0, "id": "call-1", "function": {"name": name, "arguments": first}});
    let rest = json!({"index": 0, "function": {"arguments": second}});
    let thinking = delta(json!({"reasoning_content": "hm"}));
    (
        200,
        vec![
            thinking,
            delta(json!({"tool_calls": [start]})),
            delta(json!({"tool_calls": [rest]})),
            end("tool_calls"),
        ],
    )
}

fn delta(delta: Value) -> Value {
    json!({"choices": [{"index": 0, "delta": delta, "finish_reason": null}]})
}

fn end(reason: &str) -> Value {
    json!({"choices": [{"index": 0, "delta": {}, "finish_reason": reason}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 5, "prompt_tokens_details": {"cached_tokens": 90}}})
}

/// Answers one request after the other, and keeps what was asked.
fn engine(script: Script, asked: Arc<Mutex<Vec<Value>>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut script = script.into_iter();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            asked.lock().unwrap().push(serde_json::from_slice(&body).unwrap());
            let (status, mut events) = script.next().unwrap_or((500, Vec::new()));
            for event in events.iter_mut().filter(|event| !event["usage"].is_null()) {
                event["usage"]["prompt_tokens"] = (length / 3).into();
            }
            let body: String = events.iter().map(|event| format!("data: {event}\n\n")).collect();
            write!(
                stream,
                "HTTP/1.1 {status} x\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    port
}

impl Test {
    fn new(context: u64, script: Script) -> Self {
        let asked = Arc::default();
        let port = engine(script, Arc::clone(&asked));
        let test = Test { folder: tempfile::tempdir().unwrap(), asked };
        let config = format!(
            "model = \"fake\"\n[models.fake]\nengine = \"vllm\"\nurl = \"http://127.0.0.1:{port}/v1\"\n\
             model = \"fake\"\ncontext = {context}\nmax-output = 1000\nextra = {{ temperature = 0 }}\n"
        );
        let cellsh = |args: &[&str]| {
            let output = test.cellsh(args);
            assert!(output.status.success(), "{args:?}: {}", text(&output.stderr));
            text(&output.stdout)
        };
        cellsh(&["new", "work"]);
        let (key, package) = (test.path("key"), test.path("nucleus.bank"));
        let build = concat!(env!("CARGO_MANIFEST_DIR"), "/package/build.sh");
        let program = std::env::var("CELLSH").expect("CELLSH has to say where cellsh is");
        let args = [&program, key.to_str().unwrap(), "1.0.0", package.to_str().unwrap()];
        let said = text(&test.command(build, &args).stdout);
        let publisher = said.split("--publisher ").nth(1).unwrap().trim();
        cellsh(&["install", "work", package.to_str().unwrap(), "--publisher", publisher]);
        assert!(text(&test.nucleus(&["hello"]).stderr).contains("now there is an example"));
        std::fs::write(test.path("config.toml"), config).unwrap();
        cellsh(&[
            "work",
            "-c",
            &format!(
                "echo {} > /etc/nucleus.toml",
                quote(&std::fs::read_to_string(test.path("config.toml")).unwrap())
            ),
        ]);
        test
    }

    /// Lets the agent ask the engine, with the rules that nucleus proposes.
    fn with_rules(self) -> Self {
        let rules = text(&self.nucleus(&["rules"]).stdout);
        let (common, rest) = rules.split_once("nucleus.rules:").unwrap();
        let agent = rest.split("These files").next().unwrap();
        let folder = self.path("data/cellsh/cells/work/rules");
        std::fs::write(folder.join("common.rules"), common.replace("common.rules:", "")).unwrap();
        std::fs::write(folder.join("nucleus.rules"), agent).unwrap();
        let output = self.cellsh(&["rules", "apply", "work"]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        self
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn command(&self, program: &str, args: &[&str]) -> Output {
        let mut command = Command::new(program);
        command.args(args);
        for (name, folder) in [("CONFIG", "config"), ("DATA", "data"), ("STATE", "state")] {
            command.env(format!("XDG_{name}_HOME"), self.path(folder));
        }
        command.env("XDG_RUNTIME_DIR", self.folder.path()).output().unwrap()
    }

    fn cellsh(&self, args: &[&str]) -> Output {
        let program = std::env::var("CELLSH").expect("CELLSH has to say where cellsh is");
        self.command(&program, args)
    }

    fn nucleus(&self, args: &[&str]) -> Output {
        let words: Vec<String> = args.iter().map(|arg| quote(arg)).collect();
        self.cellsh(&["work", "-c", &format!("nucleus {}", words.join(" "))])
    }

    fn run(&self, command: &str) -> String {
        text(&self.cellsh(&["work", "-c", command]).stdout)
    }

    fn asked(&self) -> Vec<Value> {
        self.asked.lock().unwrap().clone()
    }
}

fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Whether the second request begins with all of the first one, which is what
/// makes it fast.
fn goes_on(first: &Value, second: &Value) {
    let (before, after) = (first["messages"].as_array().unwrap(), second["messages"].as_array().unwrap());
    assert!(before.len() < after.len());
    assert_eq!(before[..], after[..before.len()]);
    for (name, value) in first.as_object().unwrap() {
        assert!(name == "messages" || second[name] == *value, "{name}");
    }
}

#[test]
fn a_task_is_done_in_the_cell() {
    let script = vec![
        calls("write", r#"{"path": "/it's/a.sh",  "text": "echo made $((40+2))\n"}"#),
        calls("run", r#"{"command": "\"/it's/a.sh\"; exit 3"}"#),
        calls("edit", r#"{"path": "/it's/a.sh", "old": "made", "new": "done"}"#),
        calls("edit", r#"{"path": "/it's/a.sh", "old": "made", "new": "done"}"#),
        calls("run", r#"{"command": "broken"#),
        (503, vec![]),
        says("It is **42**."),
        says("Yes."),
    ];
    let test = Test::new(32768, script).with_rules();
    let output = test.nucleus(&["make it"]);
    assert_eq!((text(&output.stdout), output.status.code()), ("It is **42**.\n".to_string(), Some(0)));
    assert_eq!(test.run("cat \"/it's/a.sh\""), "echo done $((40+2))\n");
    let asked = test.asked();
    let last = asked[6]["messages"].as_array().unwrap();
    let results: Vec<&str> = last
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["content"].as_str().unwrap())
        .collect();
    assert_eq!(results[1], "made 42\n[exit code 3]");
    assert!(results[3].contains("the old text is not in"), "{results:?}");
    assert!(results[4].contains("the arguments are not right"), "{results:?}");
    // The arguments go back exactly as they came, and thinking too.
    assert!(last[2]["tool_calls"][0]["function"]["arguments"].as_str().unwrap().contains(r#"a.sh",  "text"#));
    assert_eq!(last[2]["reasoning_content"], "hm");
    assert!(
        last[1]["content"].as_str().unwrap().contains("rg, rm, sleep, systemctl, timeout, vi")
            && !last[1]["content"].as_str().unwrap().contains("not supported")
            && last[1]["content"].as_str().unwrap().contains(", nucleus"),
        "{}",
        last[1]
    );

    // Also when it goes on later.
    let output = test.nucleus(&["--continue", "really?"]);
    assert_eq!(text(&output.stdout), "Yes.\n");
    let asked = test.asked();
    assert_eq!(asked[5], asked[6]);
    for at in [0, 1, 2, 3, 4, 6] {
        goes_on(&asked[at], &asked[at + 1]);
    }
    let transcript = test.run("cat /transcripts/*");
    for part in ["## Person\n\nmake it", "echo made $((40+2))", "made 42", "It is **42**.", "really?", "Yes."]
    {
        assert_eq!(transcript.matches(part).count(), 1, "{part}: {transcript}");
    }
}

#[test]
fn each_cell_can_have_a_prompt() {
    let test = Test::new(32768, vec![says("Yes."), says("Arr."), says("Arr again.")]).with_rules();
    let system = |asked: &Value| asked["messages"][0]["content"].as_str().unwrap().to_string();
    test.nucleus(&["hello"]);
    test.run("echo 'You talk like a pirate.' > /etc/prompt.md");
    test.nucleus(&["hello"]);
    test.nucleus(&["--continue", "again"]);
    let asked = test.asked();
    let (without, with) = (system(&asked[0]), system(&asked[1]));
    assert!(!without.contains("Your part"));
    assert!(with.starts_with(&without) && with.ends_with("says:\n\nYou talk like a pirate.\n"), "{with}");
    goes_on(&asked[1], &asked[2]);
}

#[test]
fn a_long_conversation_is_shortened() {
    let long = r#"{"command": "echo {1..1400}"}"#;
    let script = vec![
        calls("run", long),
        calls("run", long),
        calls("run", long),
        says("## The task\nCount, and the code is 7341."),
        says("Done."),
    ];
    let test = Test::new(11000, script).with_rules();
    let output = test.nucleus(&["count, but never past pump 9"]);
    assert_eq!(text(&output.stdout), "Done.\n", "{}", text(&output.stderr));
    let asked = test.asked();
    assert_eq!(asked.len(), 5);
    // The summary is asked for where the engine has the rest already.
    goes_on(&asked[2], &asked[3]);
    assert!(asked[3]["messages"].to_string().contains("about to become too long"));
    // The new one begins like all others, and has what matters.
    let (first, next) = (&asked[0], &asked[4]);
    assert_eq!((&first["tools"], &first["messages"][0]), (&next["tools"], &next["messages"][0]));
    let shown = next["messages"].to_string();
    assert!(shown.len() < asked[3]["messages"].to_string().len() / 2);
    for part in ["never past pump 9", "the code is 7341", "/transcripts/"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    let transcript = test.run("cat /transcripts/*");
    assert_eq!(transcript.matches("1399 1400").count(), 3);
    assert!(transcript.contains("the code is 7341") && transcript.contains("Done."));
}

#[test]
fn nothing_is_asked_without_rules() {
    let test = Test::new(32768, vec![says("no")]);
    let output = test.nucleus(&["hello"]);
    let shown = text(&output.stderr);
    assert!(!output.status.success() && shown.contains("do not allow the request"), "{shown}");
    assert_eq!(test.asked().len(), 0);
    let log = text(&test.cellsh(&["log", "work", "--stopped"]).stdout);
    assert!(log.contains("/usr/bin/nucleus") && log.contains("there are no rules"), "{log}");
}

#[test]
fn it_can_plan_a_command() {
    let plan = |command: &str| calls("run", &json!({ "command": command }).to_string());
    let script = vec![
        plan("cron add @daily '/a.sh >> /a.log'; cron add '* * * * *' /b.sh; cron list; cron drop 1"),
        says("Planned."),
    ];
    let test = Test::new(32768, script).with_rules();
    let output = test.nucleus(&["plan it"]);
    let gone = test.cellsh(&["cron", "list", "work"]);
    test.cellsh(&["stop", "work"]);
    assert_eq!(text(&output.stdout), "Planned.\n");
    let last = test.asked().pop().unwrap()["messages"].to_string();
    assert!(last.contains("Runs for the first time") && last.contains("every 10 min at most"), "{last}");
    assert!(last.contains("  1  @daily  /a.sh >> /a.log") && last.contains("Took away"), "{last}");
    assert!(text(&gone.stdout).contains("is off"));
}

#[test]
fn it_finds_what_was_said_before() {
    let script = vec![says("Noted."), calls("search", r#"{"words": "seals cabinet"}"#), says("K-17")];
    let test = Test::new(32768, script).with_rules();
    test.nucleus(&["The seals are in cabinet K-17"]);
    assert_eq!(text(&test.nucleus(&["where are they?"]).stdout), "K-17\n");
    let last = test.asked().pop().unwrap();
    assert!(!last["messages"][1].to_string().contains("K-17"));
    let found = last["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
    assert!(found.contains("/transcripts/") && found.contains("The seals are in cabinet K-17"), "{found}");
}

#[test]
fn it_answers_other_cells() {
    let look = "cell msg other hi; echo \"[$?]\"; cell broadcast hi; echo \"[$?]\"; cell list";
    let script = vec![
        calls("run", &json!({ "command": look }).to_string()),
        says("All is well."),
        says("Since noon."),
    ];
    let test = Test::new(32768, script).with_rules();
    let cellsh = |args: &[&str]| {
        let output = test.cellsh(args);
        assert!(output.status.success(), "{args:?}: {}", text(&output.stderr));
        text(&output.stdout)
    };
    cellsh(&["new", "other"]);
    cellsh(&["network", "new", "hall"]);
    for cell in ["work", "other"] {
        cellsh(&["network", "add", "hall", cell]);
    }
    cellsh(&["network", "purpose", "hall", "other", "Looks after the pump"]);
    let content = "  body text up to 4000\n  reply text up to 8000\n";
    let rules = |cell: &str, program: &str, rules: String| {
        let file = test.path(&format!("data/cellsh/cells/{cell}/rules/{program}.rules"));
        let before = std::fs::read_to_string(&file).unwrap_or_default();
        std::fs::write(file, before + "\n" + &rules).unwrap();
        cellsh(&["rules", "apply", cell]);
    };
    rules("work", "nucleus", format!("accept PUT other /message\n{content}  answer within 1 minute\n"));
    rules("work", "cell", format!("allow PUT cell://other/message\n{content}"));
    rules("other", "cell", format!("allow PUT cell://work/message\n{content}"));
    rules("other", "mailbox", format!("accept PUT work /message\n{content}"));

    let unit = "[Service]\\nExecStart=nucleus serve\\n";
    test.run(&format!(
        "mkdir -p /etc/systemd/system; printf '{unit}' > /etc/systemd/system/agent.service; systemctl start agent"
    ));
    // Somebody there would answer, so the question could go round for ever.
    let program = std::env::var("CELLSH").unwrap();
    let mut takes = Command::new(program);
    for (name, folder) in [("CONFIG", "config"), ("DATA", "data"), ("STATE", "state")] {
        takes.env(format!("XDG_{name}_HOME"), test.path(folder));
    }
    let mut takes = takes
        .env("XDG_RUNTIME_DIR", test.folder.path())
        .args(["other", "-c", "timeout 20 mailbox take message '\"went round\"'"])
        .spawn()
        .unwrap();
    let ask = |words: &str| text(&test.cellsh(&["other", "-c", &format!("cell msg work '{words}'")]).stdout);
    let answers = [ask("how is it?"), ask("since when?")];
    let journal = cellsh(&["services", "work", "log", "agent"]);
    let _ = takes.kill();
    let _ = takes.wait();
    cellsh(&["stop", "work"]);
    cellsh(&["stop", "other"]);
    cellsh(&["network", "stop"]);

    assert_eq!(answers, ["All is well.\n", "Since noon.\n"], "{journal}");
    let asked = test.asked();
    // Both belong to one conversation.
    goes_on(&asked[0], &asked[1]);
    goes_on(&asked[1], &asked[2]);
    let last = asked[2]["messages"].as_array().unwrap();
    assert!(last[1]["content"].as_str().unwrap().contains("The cell other writes to you:\n\nhow is it?"));
    let found = last.iter().find(|message| message["role"] == "tool").unwrap()["content"].as_str().unwrap();
    assert!(!found.contains("went round"), "{found}");
    assert!(found.contains("other: it goes back to a cell that led to it\n[1]"), "{found}");
    assert!(found.contains("cannot be sent to all\n[1]"), "{found}");
    assert!(found.contains("(this cell)") && found.contains("Looks after the pump"), "{found}");
    assert!(journal.contains("other writes: how is it?") && journal.contains("All is well."), "{journal}");
}
