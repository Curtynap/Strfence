//! Commands that run in another program, written in any language.
//!
//! The program reads one JSON request per line from its input and writes one JSON answer
//! per line to its output. It stays running between calls.
//!
//! ```text
//! -> {"interface":1,"id":0,"describe":true}
//! <- {"id":0,"interface":1,"commands":[...]}     as printed by `strfence list --json`
//! -> {"id":1,"command":"shout","text":"hi","args":{}}
//! <- {"id":1,"result":{"text":"HI"}}             or {"id":1,"error":"what to fix"}
//! ```

use std::ffi::OsStr;
use std::io::{BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use serde_json::{Map, Value as Json, json};

use crate::lines::{self, Line, read_line};
use crate::{
    Args, Command, Failure, FailureKind, Field, FieldKind, INTERFACE, Limits, Output, Spec, Value,
    manifest,
};

/// Time that a program has for each answer.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Starts `program`, without a shell, and returns the commands it describes.
///
/// The program runs with all of the caller's own permissions.
///
/// # Errors
///
/// Returns a sentence that says what the program did wrong.
pub fn load(program: &OsStr, limits: Limits) -> Result<Vec<Box<dyn Command>>, String> {
    let shown = program.to_string_lossy();
    let connection = Connection::start(program, limits)
        .map_err(|error| format!("cannot start plugin {shown:?}: {error}"))?;
    let describe = json!({"interface": INTERFACE, "describe": true});
    let fail = |problem: String| format!("plugin {shown:?}: {problem}");
    let mut answer = connection
        .ask(describe)
        .map_err(|failure| fail(failure.message().into()))?;
    let interface = answer.remove("interface");
    if interface.as_ref().and_then(Json::as_u64) != Some(INTERFACE) {
        return Err(fail(format!("it does not support interface {INTERFACE}")));
    }
    let Some(Json::Array(commands)) = answer.remove("commands") else {
        return Err(fail("it did not list its commands".into()));
    };
    if !answer.is_empty() {
        return Err(fail("its description has unknown keys".into()));
    }
    if commands.is_empty() {
        return Err(fail("it lists no commands".into()));
    }
    let connection = Arc::new(connection);
    let external = |json| {
        let spec = manifest::from_json(json).map_err(fail)?;
        let connection = Arc::clone(&connection);
        Ok(Box::new(External { spec, connection }) as Box<dyn Command>)
    };
    commands.into_iter().map(external).collect()
}

struct External {
    spec: &'static Spec,
    connection: Arc<Connection>,
}

impl Command for External {
    fn spec(&self) -> &'static Spec {
        self.spec
    }

    fn is_external(&self) -> bool {
        true
    }

    fn run(&self, text: &str, args: &Args, out: &mut Output) -> Result<(), Failure> {
        let request = json!({"command": self.spec.name, "text": text, "args": args.to_json()});
        let mut answer = self.connection.ask(request)?;
        let result = answer.remove("result");
        let error = answer.remove("error");
        match (result, error) {
            (Some(Json::Object(mut result)), None) if answer.is_empty() => {
                if let Some(list) = self.spec.list {
                    let Some(Json::Array(items)) = result.remove(list.name) else {
                        return Err(Failure::contract(format!("left out {:?}", list.name)));
                    };
                    for item in &items {
                        let Json::Object(item) = item else {
                            return Err(Failure::contract("returned an item that is no object"));
                        };
                        out.item(&record(list.fields, item)?)?;
                    }
                }
                out.finish(&record(self.spec.fields, &result)?)
            }
            (None, Some(Json::String(message))) if answer.is_empty() => {
                Err(Failure::new(FailureKind::Usage, message))
            }
            _ => Err(Failure::contract(
                "must return either a result or an error text",
            )),
        }
    }
}

/// Puts a JSON object's values in declared order. [`Output`] checks the rest.
fn record<'a>(
    fields: &'a [Field],
    object: &'a Map<String, Json>,
) -> Result<Vec<(&'a str, Value<'a>)>, Failure> {
    if object.len() != fields.len() {
        return Err(Failure::contract("returned a record with the wrong fields"));
    }
    let value = |field: &'a Field| {
        let value = match (field.kind, object.get(field.name)) {
            (_, Some(Json::Null)) => Value::Missing,
            (FieldKind::Text, Some(Json::String(text))) => Value::Text(text),
            (FieldKind::Flag, Some(Json::Bool(flag))) => Value::Flag(*flag),
            (FieldKind::Count, Some(Json::Number(count))) if count.is_u64() => {
                Value::Count(count.as_u64().unwrap_or_default())
            }
            _ => {
                return Err(Failure::contract(format!(
                    "left out field {:?} or gave it the wrong kind",
                    field.name
                )));
            }
        };
        Ok((field.name, value))
    };
    fields.iter().map(value).collect()
}

/// A running program. Calls take turns.
struct Connection {
    child: Mutex<Child>,
    channel: Mutex<Channel>,
}

struct Channel {
    /// `None` once the program has failed. It is not started again.
    requests: Option<Sender<Vec<u8>>>,
    answers: Receiver<Result<Vec<u8>, Failure>>,
    next_id: u64,
}

impl Connection {
    fn start(program: &OsStr, limits: Limits) -> std::io::Result<Self> {
        let mut child = std::process::Command::new(program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let pipes = child.stdin.take().zip(child.stdout.take());
        let (input, output) = pipes.ok_or_else(|| std::io::Error::other("no pipes"))?;
        let (requests, receive) = channel();
        let (send, answers) = channel();
        let max = lines::longest(limits.max_output);
        thread::spawn(move || relay(&receive, &send, input, output, max));
        Ok(Self {
            child: Mutex::new(child),
            channel: Mutex::new(Channel {
                requests: Some(requests),
                answers,
                next_id: 0,
            }),
        })
    }

    /// Sends one request and returns its answer without the `id`.
    fn ask(&self, mut request: Json) -> Result<Map<String, Json>, Failure> {
        let mut channel = self.channel.lock().unwrap_or_else(PoisonError::into_inner);
        let id = channel.next_id;
        channel.next_id += 1;
        request["id"] = id.into();
        let mut line = request.to_string().into_bytes();
        line.push(b'\n');
        let stopped = |why| Failure::new(FailureKind::Internal, why);
        let Some(requests) = &channel.requests else {
            return Err(stopped("the plugin was stopped after an earlier failure"));
        };
        // If the relay has ended, so has `answers`.
        let _ = requests.send(line);
        let answer = match channel.answers.recv_timeout(TIMEOUT) {
            Ok(answer) => answer,
            Err(RecvTimeoutError::Timeout) => {
                Err(stopped("the plugin took longer than 10 seconds"))
            }
            Err(RecvTimeoutError::Disconnected) => Err(stopped("the plugin stopped")),
        };
        let object = answer.and_then(|answer| {
            let mut object: Map<String, Json> = serde_json::from_slice(&answer)
                .map_err(|_| Failure::contract("must answer with one valid JSON object"))?;
            if object.remove("id") == Some(id.into()) {
                Ok(object)
            } else {
                Err(Failure::contract("must repeat the id of the request"))
            }
        });
        if object.is_err() {
            // Later answers could belong to other requests, so none can be trusted.
            channel.requests = None;
            self.stop();
        }
        object
    }

    fn stop(&self) {
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        // It may have stopped by itself.
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Moves lines on a separate thread, so that a stuck program cannot block the kernel.
fn relay(
    requests: &Receiver<Vec<u8>>,
    answers: &Sender<Result<Vec<u8>, Failure>>,
    mut input: ChildStdin,
    output: ChildStdout,
    max: usize,
) {
    let mut output = BufReader::new(output);
    for request in requests {
        let sent = input.write_all(&request).and_then(|()| input.flush());
        let answer = match sent.and_then(|()| read_line(&mut output, max)) {
            Ok(Line::Text(_)) if !output.buffer().is_empty() => {
                Err(Failure::contract("must answer with exactly one line"))
            }
            Ok(Line::Text(line)) => Ok(line),
            Ok(Line::TooLong) => Err(Failure::limit("the plugin's answer is too large")),
            Ok(Line::End) | Err(_) => {
                Err(Failure::new(FailureKind::Internal, "the plugin stopped"))
            }
        };
        let failed = answer.is_err();
        if answers.send(answer).is_err() || failed {
            return;
        }
    }
}
