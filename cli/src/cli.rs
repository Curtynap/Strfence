//! The terminal interface.

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;

use serde_json::{Value as Json, json};

use crate::{
    Arg, ArgKind, Args, Command, Failure, INTERFACE, Kernel, Limits, Need, Spec, batch, check,
    commands, manifest, mcp, process,
};

const USAGE: &str = "\
Usage: strfence [--plugin PROGRAM]... [--max-input BYTES] COMMAND [OPTIONS] [FILE]

Reads FILE, or standard input if FILE is missing or is -.

Result options:
  --json    Print the whole result as JSON
  --null    End each printed piece with a NUL byte instead of a separator

Modes:
  batch     Answer one JSON request per line, for use by other programs
  mcp       Serve every command to an AI assistant over MCP
  list      List the commands; with --json, describe them in full
  check     Test every command, including plugins, against its examples
  help      Show this help, or the help for one command
  version   Show the version

--plugin runs PROGRAM with your own permissions. Use only programs you trust.
";

const INCOMPLETE: &str = "the result is incomplete; see `complete` in the command's help";
const MODES: [&str; 6] = ["batch", "check", "help", "list", "mcp", "version"];

fn is_help(word: &OsStr) -> bool {
    word == "--help" || word == "-h"
}

/// Runs the program with the built-in commands and then `plugins`.
///
/// Exits with 0 for success, 2 if the call was wrong, and 1 for any other failure.
pub fn run(plugins: Vec<Box<dyn Command>>) -> ExitCode {
    // A panic message could repeat private text, so only its place is shown.
    std::panic::set_hook(Box::new(|info| {
        let place = info.location().map(ToString::to_string).unwrap_or_default();
        // There is nowhere left to report a failure to write this.
        let _ = writeln!(io::stderr(), "strfence: a command crashed at {place}");
    }));
    let Err(stop) = start(plugins, std::env::args_os().skip(1).collect()) else {
        return ExitCode::SUCCESS;
    };
    match stop {
        Stop::Usage(message) => {
            let _ = writeln!(io::stderr(), "strfence: {message}\nTry: strfence help");
            ExitCode::from(2)
        }
        Stop::Failed(message) => {
            let _ = writeln!(io::stderr(), "strfence: {message}");
            ExitCode::FAILURE
        }
        // The reader has seen enough, as with `strfence ... | head`.
        Stop::Output(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Stop::Output(error) => {
            let _ = writeln!(io::stderr(), "strfence: cannot write: {error}");
            ExitCode::FAILURE
        }
    }
}

enum Stop {
    Usage(String),
    Failed(String),
    Output(io::Error),
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        match failure.kind() {
            crate::FailureKind::Usage => Self::Usage(failure.to_string()),
            _ => Self::Failed(failure.to_string()),
        }
    }
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self::Output(error)
    }
}

fn start(mut plugins: Vec<Box<dyn Command>>, words: Vec<OsString>) -> Result<(), Stop> {
    let mut limits = Limits::default();
    let mut programs = Vec::new();
    let mut words = words.into_iter();
    let name = loop {
        let Some(word) = words.next() else {
            break None;
        };
        if is_help(&word) {
            break Some("help".into());
        }
        let Some(option) = word.to_str().and_then(|word| word.strip_prefix("--")) else {
            break Some(word);
        };
        let (option, value) = split(option);
        match option {
            "version" => break Some("version".into()),
            "plugin" | "max-input" => {
                let value = value.map(OsString::from).or_else(|| words.next());
                let value = value.ok_or_else(|| needs_value(option))?;
                if option == "plugin" {
                    programs.push(value);
                } else {
                    let bytes = value.to_str().and_then(|value| value.parse().ok());
                    limits.max_input = bytes
                        .ok_or_else(|| Stop::Usage("--max-input needs a whole number".into()))?;
                }
            }
            _ => return Err(Stop::Usage(format!("unknown option --{option}"))),
        }
    };
    let words: Vec<_> = words.collect();
    for program in &programs {
        plugins.extend(process::load(program, limits).map_err(Stop::Failed)?);
    }
    let mut all = commands::all();
    all.append(&mut plugins);
    let kernel = Kernel::new(all, limits).map_err(Stop::Failed)?;
    dispatch(&kernel, name.as_deref(), &words)
}

fn dispatch(kernel: &Kernel, name: Option<&OsStr>, words: &[OsString]) -> Result<(), Stop> {
    let mut stdout = io::stdout();
    let name = name.map_or("help".into(), OsStr::to_string_lossy);
    let only_json = |words: &[OsString]| match words {
        [] => Ok(false),
        [word] if word == "--json" => Ok(true),
        _ => Err(Stop::Usage(format!("{name} takes only --json"))),
    };
    let no_words = || match words {
        [] => Ok(()),
        _ => Err(Stop::Usage(format!("{name} takes no options"))),
    };
    if MODES.contains(&&*name) && matches!(words, [word] if is_help(word)) {
        stdout.write_all(overview(kernel).as_bytes())?;
        return Ok(());
    }
    match &*name {
        "help" => match words {
            [] => stdout.write_all(overview(kernel).as_bytes())?,
            [word] if MODES.iter().any(|mode| word == mode) => {
                stdout.write_all(overview(kernel).as_bytes())?;
            }
            [word] => {
                let command = find(kernel, &word.to_string_lossy())?;
                stdout.write_all(help(command.spec()).as_bytes())?;
            }
            _ => return Err(Stop::Usage("help takes one command".into())),
        },
        "version" => {
            no_words()?;
            writeln!(stdout, "strfence {}", env!("CARGO_PKG_VERSION"))?;
        }
        "list" => {
            if only_json(words)? {
                let commands: Vec<_> = kernel
                    .commands()
                    .map(|command| manifest::to_json(command.spec()))
                    .collect();
                let listed = json!({"interface": INTERFACE, "commands": commands});
                writeln!(stdout, "{listed}")?;
            } else {
                stdout.write_all(listing(kernel).as_bytes())?;
            }
        }
        "check" => {
            no_words()?;
            let problems = check(kernel);
            if !problems.is_empty() {
                return Err(Stop::Failed(problems.join("\nstrfence: ")));
            }
            writeln!(stdout, "All {} commands passed", kernel.commands().count())?;
        }
        "batch" => {
            no_words()?;
            batch::serve(kernel, io::stdin(), stdout)?;
        }
        "mcp" => {
            no_words()?;
            mcp::serve(kernel, io::stdin(), stdout)?;
        }
        _ => {
            let command = find(kernel, &name)?;
            let Some(call) = parse(command.spec(), words)? else {
                stdout.write_all(help(command.spec()).as_bytes())?;
                return Ok(());
            };
            let text = read_text(call.file, kernel.limits().max_input)?;
            let result = kernel.run(command, &text, &call.args)?;
            // Standard output alone would make one system call for every line.
            let mut stdout = io::BufWriter::new(stdout);
            print(&mut stdout, command.spec(), &result, call.format)?;
            stdout.flush()?;
        }
    }
    Ok(())
}

fn find<'a>(kernel: &'a Kernel, name: &str) -> Result<&'a dyn Command, Stop> {
    let command = kernel.find(&name.replace('-', "_"));
    command.ok_or_else(|| Stop::Usage(format!("unknown command {name:?}")))
}

fn needs_value(option: &str) -> Stop {
    Stop::Usage(format!("--{option} needs a value"))
}

/// Splits `name=value`.
fn split(option: &str) -> (&str, Option<&str>) {
    option
        .split_once('=')
        .map_or((option, None), |(name, value)| (name, Some(value)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Plain,
    Null,
    Json,
}

struct Call<'a> {
    args: Args,
    file: Option<&'a OsStr>,
    format: Format,
}

/// Reads a command's options, or returns `None` if they ask for help.
fn parse<'a>(spec: &'static Spec, words: &'a [OsString]) -> Result<Option<Call<'a>>, Stop> {
    let mut args = Args::new(spec);
    let mut seen = Vec::new();
    let mut file = None;
    let mut format = Format::Plain;
    let mut words = words.iter();
    let mut options_ended = false;
    while let Some(word) = words.next() {
        if !options_ended && is_help(word) {
            return Ok(None);
        }
        let option = word.to_str().and_then(|word| word.strip_prefix("--"));
        let Some(option) = option.filter(|_| !options_ended) else {
            let single = word.as_encoded_bytes().starts_with(b"-") && word != "-";
            if single && !options_ended {
                return Err(Stop::Usage(format!(
                    "unknown option {word:?}; put -- before a file name that starts with -"
                )));
            }
            if file.replace(word.as_os_str()).is_some() {
                return Err(Stop::Usage("give only one file".into()));
            }
            continue;
        };
        let (name, value) = split(option);
        match (name, value) {
            ("", None) => options_ended = true,
            ("json" | "null", None) => {
                if format != Format::Plain {
                    return Err(Stop::Usage("give only one of --json and --null".into()));
                }
                format = if name == "json" {
                    Format::Json
                } else {
                    Format::Null
                };
            }
            _ => {
                let key = name.replace('-', "_");
                let arg = spec.args.iter().find(|arg| arg.name == key);
                let arg = arg.ok_or_else(|| {
                    let command = spec.name.replace('_', "-");
                    Stop::Usage(format!("{command} has no option --{name}"))
                })?;
                if seen.contains(&arg.name) {
                    return Err(Stop::Usage(format!("--{name} is given twice")));
                }
                seen.push(arg.name);
                let value = match (arg.kind, value) {
                    (ArgKind::Flag, None) => "true",
                    (_, Some(value)) => value,
                    (_, None) => words
                        .next()
                        .ok_or_else(|| needs_value(name))?
                        .to_str()
                        .ok_or_else(|| Stop::Usage(format!("--{name} is not valid UTF-8")))?,
                };
                args.set_word(arg.name, value)?;
            }
        }
    }
    if format == Format::Null && spec.prints.is_none() {
        return Err(Stop::Usage("--null does not work with this command".into()));
    }
    let args = args.complete()?;
    Ok(Some(Call { args, file, format }))
}

fn read_text(file: Option<&OsStr>, max: usize) -> Result<String, Stop> {
    let mut bytes = Vec::new();
    let limit = (max as u64).saturating_add(1);
    let read = match file.filter(|&file| file != "-") {
        Some(file) => File::open(file).and_then(|file| file.take(limit).read_to_end(&mut bytes)),
        None if io::stdin().is_terminal() => {
            return Err(Stop::Usage(
                "give a file, or send text to standard input".into(),
            ));
        }
        None => io::stdin().lock().take(limit).read_to_end(&mut bytes),
    };
    read.map_err(|error| {
        let name = file.map_or("standard input".into(), OsStr::to_string_lossy);
        Stop::Failed(format!("cannot read {name}: {error}"))
    })?;
    if bytes.len() > max {
        return Err(Stop::Failed(format!(
            "the text is larger than {max} bytes; raise it with --max-input"
        )));
    }
    String::from_utf8(bytes).map_err(|error| {
        let offset = error.utf8_error().valid_up_to();
        Stop::Failed(format!("the text is not valid UTF-8 at byte {offset}"))
    })
}

fn print(out: &mut impl Write, spec: &Spec, result: &str, format: Format) -> Result<(), Stop> {
    if format == Format::Json {
        writeln!(out, "{result}")?;
        return Ok(());
    }
    let result: Json = serde_json::from_str(result).map_err(|_| Failure::internal())?;
    let items = spec.list.and_then(|list| result[list.name].as_array());
    if result["complete"] == false {
        // There is nowhere left to report a failure to write this.
        let _ = writeln!(io::stderr(), "strfence: {INCOMPLETE}");
    }
    let Some(printed) = spec.prints else {
        for item in items.into_iter().flatten() {
            let fields = spec.list.map_or(&[][..], |list| list.fields);
            let values: Vec<_> = fields
                .iter()
                .map(|field| plain(&item[field.name]))
                .collect();
            writeln!(out, "{}", values.join("\t"))?;
        }
        for field in spec.fields {
            writeln!(out, "{}: {}", field.name, plain(&result[field.name]))?;
        }
        return Ok(());
    };
    let all = items.map_or(std::slice::from_ref(&result), Vec::as_slice);
    let has_nul = |item: &Json| {
        item[printed]
            .as_str()
            .is_some_and(|text| text.contains('\0'))
    };
    if format == Format::Null && all.iter().any(has_nul) {
        return Err(Stop::Failed(
            "the result contains a NUL byte itself; use --json instead of --null".into(),
        ));
    }
    let Some(items) = items else {
        let text = result[printed].as_str().unwrap_or_default();
        out.write_all(text.as_bytes())?;
        if format == Format::Null {
            out.write_all(b"\0")?;
        } else if !text.ends_with('\n') && io::stdout().is_terminal() {
            out.write_all(b"\n")?;
        }
        return Ok(());
    };
    for (index, item) in items.iter().enumerate() {
        let text = item[printed].as_str().unwrap_or_default();
        if format == Format::Null {
            out.write_all(text.as_bytes())?;
            out.write_all(b"\0")?;
            continue;
        }
        if index > 0 {
            out.write_all(b"---\n")?;
        }
        out.write_all(text.as_bytes())?;
        if !text.ends_with('\n') {
            out.write_all(b"\n")?;
        }
    }
    Ok(())
}

fn plain(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        Json::Null => "-".into(),
        other => other.to_string(),
    }
}

fn listing(kernel: &Kernel) -> String {
    let mut text = String::new();
    for command in kernel.commands() {
        let spec = command.spec();
        // Writing to a `String` does not fail, here and below.
        let _ = writeln!(
            text,
            "  {:<14} {}",
            spec.name.replace('_', "-"),
            spec.summary
        );
    }
    text
}

fn overview(kernel: &Kernel) -> String {
    format!("{USAGE}\nCommands:\n{}", listing(kernel))
}

fn help(spec: &Spec) -> String {
    let name = spec.name.replace('_', "-");
    let mut text = format!(
        "{}\n\nUsage: strfence {name} [OPTIONS] [FILE]\n\n{}\n\nOptions:\n",
        spec.summary,
        wrap(spec.description)
    );
    for arg in spec.args {
        let _ = writeln!(text, "  {}\n      {}", option(arg), arg.help);
    }
    text.push_str("  --json\n      Print the whole result as JSON.\n");
    if spec.prints.is_some() {
        text.push_str("  --null\n      End each printed piece with a NUL byte.\n");
    }
    text.push_str("\nJSON result:\n");
    if let Some(list) = spec.list {
        let _ = writeln!(text, "  {}: {}", list.name, list.help);
        for field in list.fields {
            let _ = writeln!(text, "    {}: {}", field.name, field.help);
        }
    }
    for field in spec.fields {
        let _ = writeln!(text, "  {}: {}", field.name, field.help);
    }
    text
}

/// Breaks a paragraph into lines of at most 80 characters.
fn wrap(text: &str) -> String {
    let mut wrapped = String::new();
    let mut width = 0;
    for word in text.split_whitespace() {
        let len = word.chars().count();
        if width > 0 {
            let fits = width + 1 + len <= 80;
            wrapped.push(if fits { ' ' } else { '\n' });
            width = if fits { width + 1 } else { 0 };
        }
        wrapped.push_str(word);
        width += len;
    }
    wrapped
}

fn option(arg: &Arg) -> String {
    let name = arg.name.replace('_', "-");
    let value = match arg.kind {
        ArgKind::Flag => return format!("--{name}"),
        ArgKind::Count { .. } => "NUMBER".into(),
        ArgKind::Text { .. } => "TEXT".into(),
        ArgKind::Choice(words) => words.join("|"),
    };
    let note = match arg.need {
        Need::Required => "  (required)".into(),
        Need::Optional | Need::DefaultText("") => String::new(),
        Need::DefaultCount(value) => format!("  (default {value})"),
        Need::DefaultText(value) => format!("  (default {value})"),
    };
    format!("--{name} {value}{note}")
}
