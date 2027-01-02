//! Commands that run in another program, written in any language.
//!
//! The program reads one JSON request per line from its input and writes one JSON answer
//! per line to its output. It stays running between calls.
//!
//! ```text
//! -> {"interface":1,"id":407,"describe":true}
//! <- {"id":407,"interface":1,"commands":[...]}   as printed by `strfence list --json`
//! -> {"id":852,"command":"shout","text":"hi","args":{}}
//! <- {"id":852,"result":{"text":"HI"}}           or {"id":852,"error":"what to fix"}
//! ```

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value as Json, json, value::RawValue};

use crate::lines::{self, HALF_CHARACTER, Line, read_line};
use crate::{
    Args, Command, Failure, FailureKind, Field, FieldKind, INTERFACE, Limits, Output, Spec, Value,
    manifest,
};

/// Time that a program has for each answer.
const TIMEOUT: Duration = Duration::from_secs(10);
/// Time that a program has to end after its input has.
const LAST_WORK: Duration = Duration::from_secs(1);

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
        .ask(describe, build_all)
        .map_err(|failure| fail(failure.to_string()))?;
    if let Some(Json::String(error)) = answer.remove("error") {
        return Err(fail(Failure::usage(error).checked().to_string()));
    }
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

    fn end(&self) -> bool {
        self.connection.end()
    }

    fn run(&self, text: &str, args: &Args, out: &mut Output) -> Result<(), Failure> {
        let request = json!({"command": self.spec.name, "text": text, "args": args.to_json()});
        self.connection.ask(request, |mut answer| {
            let result = answer.remove("result");
            let error = answer.remove("error");
            let neither = || Failure::contract("must return either a result or an error text");
            match (result, error) {
                (Some(result), None) if answer.is_empty() => {
                    let result = serde_json::from_str(result.get()).map_err(|_| neither())?;
                    self.read(result, out)
                }
                (None, Some(error)) if answer.is_empty() => match build(error)? {
                    Json::String(message) => Err(Failure::usage(message)),
                    _ => Err(neither()),
                },
                _ => Err(neither()),
            }
        })
    }
}

impl External {
    fn read(&self, mut result: Shallow, out: &mut Output) -> Result<(), Failure> {
        if let Some(list) = self.spec.list {
            let items = result.remove(list.name);
            let items = items.map(|items| serde_json::from_str::<Vec<&RawValue>>(items.get()));
            let Some(Ok(items)) = items else {
                return Err(Failure::contract(format!("left out {:?}", list.name)));
            };
            for item in items {
                let Json::Object(item) = build(item)? else {
                    return Err(Failure::contract("returned an item that is no object"));
                };
                out.item(&record(list.fields, &item)?)?;
            }
        }
        out.finish(&record(self.spec.fields, &build_all(result)?)?)
    }
}

/// A JSON object whose values are checked but not built. Building a long list at once could
/// take 90 times the memory of its JSON.
type Shallow<'a> = BTreeMap<String, &'a RawValue>;

fn build(raw: &RawValue) -> Result<Json, Failure> {
    serde_json::from_str(raw.get()).map_err(|_| {
        let halved = lines::replace_half_characters(raw.get().as_bytes()).is_some();
        Failure::contract(if halved {
            format!("returned {HALF_CHARACTER}")
        } else {
            "returned a value that is too large or nested too deeply".into()
        })
    })
}

fn build_all(object: Shallow) -> Result<Map<String, Json>, Failure> {
    let pairs = object.into_iter();
    pairs.map(|(name, raw)| Ok((name, build(raw)?))).collect()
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
    /// `None` once the program has failed or has to end. It is not started again.
    requests: Option<Sender<Vec<u8>>>,
    answers: Receiver<Result<Vec<u8>, Failure>>,
}

impl Connection {
    fn start(program: &OsStr, limits: Limits) -> std::io::Result<Self> {
        // A name alone would be looked for on PATH.
        let mut child = std::process::Command::new(Path::new(".").join(program))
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
            }),
        })
    }

    /// Sends one request and reads its answer, which is passed on without the `id`.
    fn ask<T>(
        &self,
        mut request: Json,
        read: impl FnOnce(Shallow) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let mut channel = self.channel.lock().unwrap_or_else(PoisonError::into_inner);
        // No program can guess it, so a line that answers nothing or another request is never
        // taken for this answer. Every language can hold a number below 2^31 exactly.
        let id = RandomState::new().build_hasher().finish() >> 33;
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
            Err(RecvTimeoutError::Timeout) => Err(stopped(
                "the plugin took longer than 10 seconds, or did not flush its answer",
            )),
            Err(RecvTimeoutError::Disconnected) => Err(stopped("the plugin stopped")),
        };
        let confirmed = answer.as_ref().map_err(Clone::clone).and_then(|line| {
            let mut object: Shallow = serde_json::from_slice(line)
                .map_err(|_| Failure::contract("must answer with one JSON object in UTF-8"))?;
            match object.remove("id") {
                Some(given) if given.get() == id.to_string() => Ok(object),
                _ => Err(Failure::contract("must repeat the id of the request")),
            }
        });
        if confirmed.is_err() {
            // Later answers could belong to other requests, so none can be trusted.
            channel.requests = None;
            self.stop();
        }
        read(confirmed?)
    }

    /// Ends the program's input, so that it can finish its work. Returns whether it then
    /// ended by itself.
    fn end(&self) -> bool {
        // The relay closes the input when it has no more requests.
        let mut channel = self.channel.lock().unwrap_or_else(PoisonError::into_inner);
        channel.requests = None;
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        let begin = Instant::now();
        while begin.elapsed() < LAST_WORK {
            if !matches!(child.try_wait(), Ok(None)) {
                return true;
            }
            thread::sleep(Duration::from_micros(200));
        }
        drop(child);
        self.stop();
        false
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
        self.end();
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
