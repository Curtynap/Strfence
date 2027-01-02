//! What a command declares about itself.
//!
//! Terminal help, JSON schemas and MCP tools are all generated from a [`Spec`], and the
//! kernel refuses to start if one breaks a rule listed here.

use serde_json::{Map, Value as Json, json};

/// Version of the plugin interface. It changes only when an existing plugin would break.
pub const INTERFACE: u64 = 1;

/// Names the program uses itself.
const RESERVED_COMMANDS: [&str; 6] = ["batch", "check", "help", "list", "mcp", "version"];
/// Argument names with a fixed meaning in some mode.
const RESERVED_ARGS: [&str; 7] = [
    "help",
    "json",
    "max_input",
    "null",
    "plugin",
    "text",
    "version",
];
/// The largest integer that every JSON reader keeps exact.
pub const MAX_COUNT: u64 = (1 << 53) - 1;

/// A command's complete description.
///
/// Every command is a pure function of its text and arguments. It reads no files, uses no
/// network, keeps nothing between calls, and returns the same result every time.
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    /// Lowercase ASCII letters, digits and `_`, starting with a letter, at most 32 bytes.
    /// The terminal shows `_` as `-`.
    pub name: &'static str,
    /// One line of at most 100 characters.
    pub summary: &'static str,
    /// When to use the command and what its result means. An AI assistant chooses from this.
    pub description: &'static str,
    pub args: &'static [Arg],
    /// The repeated part of the result, if there is one.
    pub list: Option<List>,
    /// The rest of the result. If a flag named `complete` is false, the terminal warns
    /// that the result is only a part.
    pub fields: &'static [Field],
    /// The text field that the terminal prints by default. It is a field of `list` if
    /// there is a list. Without one, the terminal prints every field by name.
    pub prints: Option<&'static str>,
    /// At least one. `strfence list --json` shows them, and `strfence check` runs them.
    pub examples: &'static [Example],
}

/// One argument. Every call passes the command's text as well, so it is not listed.
#[derive(Clone, Copy, Debug)]
pub struct Arg {
    /// Follows the same rules as a command name.
    pub name: &'static str,
    pub help: &'static str,
    pub kind: ArgKind,
    pub need: Need,
}

#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum ArgKind {
    /// On or off. Always [`Need::Optional`], and off when absent.
    Flag,
    /// A whole number from `min` to `max`, which is at most [`MAX_COUNT`].
    Count { min: u64, max: u64 },
    /// Text of at most `max_bytes` bytes.
    Text { max_bytes: usize },
    /// One of these words. Each is one line of text.
    Choice(&'static [&'static str]),
}

#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum Need {
    Required,
    Optional,
    /// The value used when a [`ArgKind::Count`] is absent.
    DefaultCount(u64),
    /// The value used when a [`ArgKind::Text`] or [`ArgKind::Choice`] is absent.
    DefaultText(&'static str),
}

/// A list of records that all have the same fields.
#[derive(Clone, Copy, Debug)]
pub struct List {
    pub name: &'static str,
    pub help: &'static str,
    pub fields: &'static [Field],
}

/// One named value in a result.
#[derive(Clone, Copy, Debug)]
pub struct Field {
    pub name: &'static str,
    pub help: &'static str,
    pub kind: FieldKind,
    /// Whether the value can be missing, which JSON shows as `null`.
    pub optional: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldKind {
    Text,
    Count,
    Flag,
}

/// A call and its exact result.
#[derive(Clone, Copy, Debug)]
pub struct Example {
    pub text: &'static str,
    /// Argument names and values, written as in a terminal. A flag's value is `true`.
    pub args: &'static [(&'static str, &'static str)],
    /// The whole result as JSON.
    pub result: &'static str,
}

impl Spec {
    /// End a description with `..Spec::EMPTY`. It then still compiles when a later
    /// version adds an optional part. The kernel refuses a name or text left empty.
    pub const EMPTY: Self = Self {
        name: "",
        summary: "",
        description: "",
        args: &[],
        list: None,
        fields: &[],
        prints: None,
        examples: &[],
    };

    /// Checks every rule that can be checked without running the command.
    ///
    /// # Errors
    ///
    /// Returns a sentence that names the command and the rule it breaks.
    pub fn validate(&self) -> Result<(), String> {
        self.broken_rule().map_or(Ok(()), |rule| {
            Err(format!("command {:?}: {rule}", self.name))
        })
    }

    fn broken_rule(&self) -> Option<String> {
        if !is_name(self.name) {
            return Some(format!("the name must be {NAME_RULE}"));
        }
        if RESERVED_COMMANDS.contains(&self.name) {
            return Some("the name is reserved".into());
        }
        if !is_line(self.summary) || self.summary.chars().count() > 100 {
            return Some("the summary must be one line of 1 to 100 characters".into());
        }
        let unsafe_to_print = |c: char| c.is_control() && !c.is_whitespace();
        if self.description.trim().is_empty() || self.description.contains(unsafe_to_print) {
            return Some("the description must be text without control characters".into());
        }
        if let Some(rule) = self.broken_arg().or_else(|| self.broken_result()) {
            return Some(rule);
        }
        if self.examples.is_empty() {
            return Some("at least one example is required".into());
        }
        None
    }

    fn broken_arg(&self) -> Option<String> {
        for (index, arg) in self.args.iter().enumerate() {
            let name = arg.name;
            if !is_name(name) {
                return Some(format!("argument {name:?}: the name must be {NAME_RULE}"));
            }
            if RESERVED_ARGS.contains(&name) {
                return Some(format!("argument {name:?}: the name is reserved"));
            }
            if self.args[..index].iter().any(|other| other.name == name) {
                return Some(format!("argument {name:?} is declared twice"));
            }
            if !is_line(arg.help) {
                return Some(format!("argument {name:?}: the help must be one line"));
            }
            let (fits, rule) = match (arg.kind, arg.need) {
                (ArgKind::Flag, need) => (
                    matches!(need, Need::Optional),
                    "a flag cannot be required or have a default",
                ),
                (ArgKind::Count { min, max }, need) => (
                    min <= max
                        && max <= MAX_COUNT
                        && match need {
                            Need::DefaultCount(value) => (min..=max).contains(&value),
                            Need::DefaultText(_) => false,
                            Need::Required | Need::Optional => true,
                        },
                    "min, a default and max must be whole numbers in order, up to 2^53 - 1",
                ),
                (ArgKind::Text { max_bytes }, need) => (
                    match need {
                        Need::DefaultText(text) => text.len() <= max_bytes,
                        Need::DefaultCount(_) => false,
                        Need::Required | Need::Optional => true,
                    },
                    "a default must be text of at most max_bytes bytes",
                ),
                (ArgKind::Choice(words), need) => (
                    !words.is_empty()
                        && words.iter().all(|word| is_line(word))
                        && match need {
                            Need::DefaultText(word) => words.contains(&word),
                            Need::DefaultCount(_) => false,
                            Need::Required | Need::Optional => true,
                        },
                    "choices must be lines of text, and a default one of them",
                ),
            };
            if !fits {
                return Some(format!("argument {name:?}: {rule}"));
            }
        }
        None
    }

    fn broken_result(&self) -> Option<String> {
        let listed = self.list.map_or(&[][..], |list| list.fields);
        if self.list.is_some() && listed.is_empty() {
            return Some("the list has no fields".into());
        }
        if self.list.is_none() && self.fields.is_empty() {
            return Some("the result has no fields".into());
        }
        let list_name = self.list.map(|list| (list.name, list.help));
        let top = self.fields.iter().map(|field| (field.name, field.help));
        let inner = listed.iter().map(|field| (field.name, field.help));
        for names in [
            list_name.into_iter().chain(top).collect::<Vec<_>>(),
            inner.collect(),
        ] {
            for (index, (name, help)) in names.iter().enumerate() {
                if !is_name(name) {
                    return Some(format!("field {name:?}: the name must be {NAME_RULE}"));
                }
                if names[..index].iter().any(|(other, _)| other == name) {
                    return Some(format!("field {name:?} is declared twice"));
                }
                if !is_line(help) {
                    return Some(format!("field {name:?}: the help must be one line"));
                }
            }
        }
        let printable = if self.list.is_some() {
            listed
        } else {
            self.fields
        };
        let prints = |field: &Field| {
            Some(field.name) == self.prints && field.kind == FieldKind::Text && !field.optional
        };
        if self.prints.is_some() && !printable.iter().any(prints) {
            return Some("`prints` must name a text field that is always present".into());
        }
        None
    }

    /// JSON Schema for a call, with the text as the `text` property.
    #[must_use]
    pub fn input_schema(&self) -> Json {
        let mut properties = Map::new();
        properties.insert(
            "text".into(),
            json!({"type": "string", "description": "The text to work on."}),
        );
        let mut required = vec!["text"];
        for arg in self.args {
            let mut schema = match arg.kind {
                ArgKind::Flag => json!({"type": "boolean", "default": false}),
                ArgKind::Count { min, max } => {
                    json!({"type": "integer", "minimum": min, "maximum": max})
                }
                // Text never has more characters than bytes, so this refuses no valid call.
                ArgKind::Text { max_bytes } => json!({"type": "string", "maxLength": max_bytes}),
                ArgKind::Choice(words) => json!({"type": "string", "enum": words}),
            };
            schema["description"] = match arg.kind {
                ArgKind::Text { max_bytes } => format!("{} At most {max_bytes} bytes.", arg.help),
                _ => arg.help.into(),
            }
            .into();
            match arg.need {
                Need::Required => required.push(arg.name),
                Need::Optional => {}
                Need::DefaultCount(value) => schema["default"] = value.into(),
                Need::DefaultText(value) => schema["default"] = value.into(),
            }
            properties.insert(arg.name.into(), schema);
        }
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    }

    /// JSON Schema for the result.
    #[must_use]
    pub fn output_schema(&self) -> Json {
        let mut schema = record_schema(self.fields);
        if let Some(list) = self.list {
            schema["properties"][list.name] = json!({
                "type": "array",
                "description": list.help,
                "items": record_schema(list.fields),
            });
            if let Some(required) = schema["required"].as_array_mut() {
                required.insert(0, list.name.into());
            }
        }
        schema
    }
}

fn record_schema(fields: &[Field]) -> Json {
    let mut properties = Map::new();
    for field in fields {
        let kind = match field.kind {
            FieldKind::Text => "string",
            FieldKind::Count => "integer",
            FieldKind::Flag => "boolean",
        };
        let kind = if field.optional {
            json!([kind, "null"])
        } else {
            json!(kind)
        };
        properties.insert(
            field.name.into(),
            json!({"type": kind, "description": field.help}),
        );
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": fields.iter().map(|field| field.name).collect::<Vec<_>>(),
        "additionalProperties": false,
    })
}

const NAME_RULE: &str = "1 to 32 lowercase ASCII letters, digits or `_`, and start with a letter";

fn is_name(name: &str) -> bool {
    name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub(crate) fn is_line(text: &str) -> bool {
    !text.trim().is_empty() && !text.contains(char::is_control)
}
