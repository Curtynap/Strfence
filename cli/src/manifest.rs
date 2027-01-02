//! The JSON form of a [`Spec`], which plugin programs send and `strfence list` prints.

use serde_json::{Map, Value as Json, json};

use crate::{Arg, ArgKind, Example, Field, FieldKind, List, Need, Spec};

pub fn to_json(spec: &Spec) -> Json {
    let list = spec.list.map(
        |list| json!({"name": list.name, "help": list.help, "fields": fields_json(list.fields)}),
    );
    let examples: Vec<_> = spec
        .examples
        .iter()
        .map(|example| {
            let args: Map<_, _> = example
                .args
                .iter()
                .map(|&(name, word)| (name.to_owned(), word_json(spec, name, word)))
                .collect();
            let result: Json = serde_json::from_str(example.result).unwrap_or_default();
            json!({"text": example.text, "args": args, "result": result})
        })
        .collect();
    json!({
        "name": spec.name,
        "summary": spec.summary,
        "description": spec.description,
        "args": spec.args.iter().map(arg_json).collect::<Vec<_>>(),
        "list": list,
        "fields": fields_json(spec.fields),
        "prints": spec.prints,
        "examples": examples,
    })
}

/// Turns an example's word into the JSON that a call needs.
fn word_json(spec: &Spec, name: &str, word: &str) -> Json {
    let arg = spec.args.iter().find(|arg| arg.name == name);
    let json = match arg.map(|arg| arg.kind) {
        Some(ArgKind::Flag) => word.parse().ok().map(Json::Bool),
        Some(ArgKind::Count { .. }) => word.parse::<u64>().ok().map(Json::from),
        _ => None,
    };
    json.unwrap_or_else(|| word.into())
}

fn arg_json(arg: &Arg) -> Json {
    let mut json = match arg.kind {
        ArgKind::Flag => json!({"type": "flag"}),
        ArgKind::Count { min, max } => json!({"type": "count", "min": min, "max": max}),
        ArgKind::Text { max_bytes } => json!({"type": "text", "max_bytes": max_bytes}),
        ArgKind::Choice(words) => json!({"type": "choice", "choices": words}),
    };
    json["name"] = arg.name.into();
    json["help"] = arg.help.into();
    match arg.need {
        Need::Required => json["required"] = true.into(),
        Need::Optional => {}
        Need::DefaultCount(value) => json["default"] = value.into(),
        Need::DefaultText(value) => json["default"] = value.into(),
    }
    json
}

fn fields_json(fields: &[Field]) -> Json {
    let field = |field: &Field| {
        let kind = match field.kind {
            FieldKind::Text => "text",
            FieldKind::Count => "count",
            FieldKind::Flag => "flag",
        };
        json!({
            "name": field.name,
            "help": field.help,
            "type": kind,
            "optional": field.optional,
        })
    };
    fields.iter().map(field).collect()
}

/// Reads one command's description, and keeps it for the life of the program.
///
/// Any key that is missing, misspelled or of the wrong type is an error.
pub fn from_json(json: Json) -> Result<&'static Spec, String> {
    let mut object = Object::new(json, "the command")?;
    let args = object.array("args")?;
    let args = args
        .into_iter()
        .map(read_arg)
        .collect::<Result<Vec<_>, _>>()?;
    let list = match object.take("list") {
        None | Some(Json::Null) => None,
        Some(list) => {
            let mut list = Object::new(list, "the list")?;
            let read = List {
                name: list.text("name")?,
                help: list.text("help")?,
                fields: read_fields(list.array("fields")?)?,
            };
            list.end()?;
            Some(read)
        }
    };
    let examples = object.array("examples")?;
    let examples = examples
        .into_iter()
        .map(|example| read_example(example, &args))
        .collect::<Result<Vec<_>, _>>()?;
    let spec = Spec {
        name: object.text("name")?,
        summary: object.text("summary")?,
        description: object.text("description")?,
        args: keep_all(args),
        list,
        fields: read_fields(object.array("fields")?)?,
        prints: object.optional_text("prints")?,
        examples: keep_all(examples),
    };
    object.end()?;
    Ok(Box::leak(Box::new(spec)))
}

fn read_arg(json: Json) -> Result<Arg, String> {
    let mut object = Object::new(json, "an argument")?;
    let kind = match object.text("type")? {
        "flag" => ArgKind::Flag,
        "count" => ArgKind::Count {
            min: object.count("min")?,
            max: object.count("max")?,
        },
        "text" => ArgKind::Text {
            max_bytes: usize::try_from(object.count("max_bytes")?).map_err(|e| e.to_string())?,
        },
        "choice" => {
            let words = object.array("choices")?.into_iter().map(|word| match word {
                Json::String(word) => Ok(keep(word)),
                _ => Err("choices must be text".to_owned()),
            });
            ArgKind::Choice(keep_all(words.collect::<Result<Vec<_>, _>>()?))
        }
        _ => return Err("an argument's type must be flag, count, text or choice".into()),
    };
    let required = object.optional_flag("required")?;
    let need = match object.take("default") {
        None | Some(Json::Null) if required => Need::Required,
        None | Some(Json::Null) => Need::Optional,
        Some(_) if required => return Err("a required argument cannot have a default".into()),
        Some(Json::String(text)) => Need::DefaultText(keep(text)),
        Some(Json::Number(number)) => {
            Need::DefaultCount(number.as_u64().ok_or("a default must be a whole number")?)
        }
        Some(_) => return Err("a default must be text or a whole number; a flag has none".into()),
    };
    let arg = Arg {
        name: object.text("name")?,
        help: object.text("help")?,
        kind,
        need,
    };
    object.end()?;
    Ok(arg)
}

fn read_fields(fields: Vec<Json>) -> Result<&'static [Field], String> {
    let read = |json| {
        let mut object = Object::new(json, "a field")?;
        let field = Field {
            name: object.text("name")?,
            help: object.text("help")?,
            kind: match object.text("type")? {
                "text" => FieldKind::Text,
                "count" => FieldKind::Count,
                "flag" => FieldKind::Flag,
                _ => return Err("a field's type must be text, count or flag".to_owned()),
            },
            optional: object.optional_flag("optional")?,
        };
        object.end()?;
        Ok(field)
    };
    let fields = fields
        .into_iter()
        .map(read)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(keep_all(fields))
}

fn read_example(json: Json, declared: &[Arg]) -> Result<Example, String> {
    let mut object = Object::new(json, "an example")?;
    let text = object.text("text")?;
    let args = match object.take("args") {
        None => Map::new(),
        Some(Json::Object(args)) => args,
        Some(_) => return Err("an example's args must be an object".into()),
    };
    let args = args.into_iter().map(|(name, value)| {
        let arg = declared.iter().find(|arg| arg.name == name);
        let word = match (arg.map(|arg| arg.kind), value) {
            (Some(ArgKind::Text { .. } | ArgKind::Choice(_)), Json::String(text)) => text,
            (Some(ArgKind::Flag), value @ Json::Bool(_)) => value.to_string(),
            (Some(ArgKind::Count { .. }), Json::Number(count)) if count.is_u64() => {
                count.to_string()
            }
            _ => return Err(format!("an example's argument {name:?} is wrong")),
        };
        Ok((keep(name), keep(word)))
    });
    let args = keep_all(args.collect::<Result<Vec<_>, _>>()?);
    let result = object.take("result").ok_or("an example needs a result")?;
    object.end()?;
    Ok(Example {
        text,
        args,
        result: keep(result.to_string()),
    })
}

/// Keeps a description for the life of the program. Each plugin is described once.
fn keep(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

fn keep_all<T>(items: Vec<T>) -> &'static [T] {
    Box::leak(items.into_boxed_slice())
}

/// A JSON object whose every key must be used.
struct Object {
    keys: Map<String, Json>,
    what: &'static str,
}

impl Object {
    fn new(json: Json, what: &'static str) -> Result<Self, String> {
        match json {
            Json::Object(keys) => Ok(Self { keys, what }),
            _ => Err(format!("{what} is not a JSON object")),
        }
    }

    fn take(&mut self, key: &str) -> Option<Json> {
        self.keys.remove(key)
    }

    fn wrong(&self, key: &str, wants: &str) -> String {
        format!("{} needs {key:?}, which must be {wants}", self.what)
    }

    fn text(&mut self, key: &str) -> Result<&'static str, String> {
        self.optional_text(key)?
            .ok_or_else(|| self.wrong(key, "text"))
    }

    fn optional_text(&mut self, key: &str) -> Result<Option<&'static str>, String> {
        match self.take(key) {
            None | Some(Json::Null) => Ok(None),
            Some(Json::String(text)) => Ok(Some(keep(text))),
            Some(_) => Err(self.wrong(key, "text")),
        }
    }

    fn count(&mut self, key: &str) -> Result<u64, String> {
        let count = self.take(key).and_then(|json| json.as_u64());
        count.ok_or_else(|| self.wrong(key, "a whole number"))
    }

    fn optional_flag(&mut self, key: &str) -> Result<bool, String> {
        match self.take(key) {
            None => Ok(false),
            Some(Json::Bool(flag)) => Ok(flag),
            Some(_) => Err(self.wrong(key, "true or false")),
        }
    }

    fn array(&mut self, key: &str) -> Result<Vec<Json>, String> {
        match self.take(key) {
            Some(Json::Array(items)) => Ok(items),
            _ => Err(self.wrong(key, "a list")),
        }
    }

    fn end(self) -> Result<(), String> {
        match self.keys.keys().next() {
            None => Ok(()),
            Some(key) => Err(format!("{} has an unknown key {key:?}", self.what)),
        }
    }
}
