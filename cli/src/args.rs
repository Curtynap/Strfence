//! Checked argument values.

use serde_json::{Map, Value as Json};

use crate::{ArgKind, Failure, Need, Spec};

/// The arguments of one call, already checked against the command's [`Spec`].
#[derive(Clone)]
pub struct Args {
    spec: &'static Spec,
    /// One value for each declared argument, in the same order.
    values: Vec<Given>,
}

#[derive(Clone)]
enum Given {
    Missing,
    Flag(bool),
    Count(u64),
    Text(String),
}

impl Args {
    /// Starts with every default in place.
    pub(crate) fn new(spec: &'static Spec) -> Self {
        let default = |arg: &crate::Arg| match (arg.kind, arg.need) {
            (ArgKind::Flag, _) => Given::Flag(false),
            (_, Need::DefaultCount(value)) => Given::Count(value),
            (_, Need::DefaultText(value)) => Given::Text(value.into()),
            _ => Given::Missing,
        };
        Self {
            spec,
            values: spec.args.iter().map(default).collect(),
        }
    }

    /// Sets an argument from JSON.
    fn set_json(&mut self, name: &str, value: Json) -> Result<(), Failure> {
        let index = self.index(name)?;
        let given = match (self.spec.args[index].kind, value) {
            // Clients often send `null` for an argument they leave out.
            (_, Json::Null) => return Ok(()),
            (ArgKind::Flag, Json::Bool(flag)) => Given::Flag(flag),
            (ArgKind::Count { .. }, Json::Number(number)) => {
                let count = number.as_u64().or_else(|| whole(number.as_f64()?));
                Given::Count(count.ok_or_else(|| self.expected(index))?)
            }
            (ArgKind::Text { .. } | ArgKind::Choice(_), Json::String(text)) => Given::Text(text),
            _ => return Err(self.expected(index)),
        };
        self.store(index, given)
    }

    /// Sets an argument from a terminal word. A flag takes `true` or `false`.
    pub(crate) fn set_word(&mut self, name: &str, word: &str) -> Result<(), Failure> {
        let index = self.index(name)?;
        let given = match self.spec.args[index].kind {
            ArgKind::Flag => word.parse().ok().map(Given::Flag),
            ArgKind::Count { .. } => word.parse().ok().map(Given::Count),
            ArgKind::Text { .. } | ArgKind::Choice(_) => Some(Given::Text(word.into())),
        };
        self.store(index, given.ok_or_else(|| self.expected(index))?)
    }

    /// Reads a whole JSON object of arguments.
    pub(crate) fn from_json(
        spec: &'static Spec,
        object: Map<String, Json>,
    ) -> Result<Self, Failure> {
        let mut args = Self::new(spec);
        for (name, value) in object {
            args.set_json(&name, value)?;
        }
        args.complete()
    }

    /// Checks that nothing required is missing.
    pub(crate) fn complete(self) -> Result<Self, Failure> {
        for (arg, value) in self.spec.args.iter().zip(&self.values) {
            if matches!(arg.need, Need::Required) && matches!(value, Given::Missing) {
                return Err(Failure::usage(format!("argument {} is required", arg.name)));
            }
        }
        Ok(self)
    }

    fn store(&mut self, index: usize, given: Given) -> Result<(), Failure> {
        let fits = match (self.spec.args[index].kind, &given) {
            (ArgKind::Count { min, max }, Given::Count(count)) => (min..=max).contains(count),
            (ArgKind::Text { max_bytes }, Given::Text(text)) => text.len() <= max_bytes,
            (ArgKind::Choice(words), Given::Text(text)) => words.contains(&text.as_str()),
            _ => true,
        };
        if !fits {
            return Err(self.expected(index));
        }
        self.values[index] = given;
        Ok(())
    }

    fn index(&self, name: &str) -> Result<usize, Failure> {
        let found = self.spec.args.iter().position(|arg| arg.name == name);
        found.ok_or_else(|| {
            let names: Vec<_> = self.spec.args.iter().map(|arg| arg.name).collect();
            let known = if names.is_empty() {
                "it takes only the text".into()
            } else {
                format!("besides the text it takes {}", names.join(", "))
            };
            Failure::usage(format!(
                "{} has no argument {:?}; {known}",
                self.spec.name,
                strfence::truncate_str(name, 64).text()
            ))
        })
    }

    fn expected(&self, index: usize) -> Failure {
        let arg = &self.spec.args[index];
        let wants = match arg.kind {
            ArgKind::Flag => "true or false".into(),
            ArgKind::Count { min, max } => format!("a whole number from {min} to {max}"),
            ArgKind::Text { max_bytes } => format!("text of at most {max_bytes} bytes"),
            ArgKind::Choice(words) => format!("one of {}", words.join(", ")),
        };
        Failure::usage(format!("argument {} must be {wants}", arg.name))
    }

    fn get(&self, name: &str) -> Result<&Given, Failure> {
        let found = self.spec.args.iter().position(|arg| arg.name == name);
        found.map(|index| &self.values[index]).ok_or_else(|| {
            Failure::contract(format!("read argument {name:?}, which it does not declare"))
        })
    }

    /// Returns whether a flag is on.
    ///
    /// # Errors
    ///
    /// Fails if the command did not declare a flag with this name.
    pub fn flag(&self, name: &str) -> Result<bool, Failure> {
        match self.get(name)? {
            Given::Flag(flag) => Ok(*flag),
            _ => Err(wrong_kind(name)),
        }
    }

    /// Returns a number, or `None` if an optional one is absent.
    ///
    /// # Errors
    ///
    /// Fails if the command did not declare a count with this name.
    pub fn count(&self, name: &str) -> Result<Option<u64>, Failure> {
        match self.get(name)? {
            Given::Count(count) => Ok(Some(*count)),
            Given::Missing if self.is(name, |kind| matches!(kind, ArgKind::Count { .. })) => {
                Ok(None)
            }
            _ => Err(wrong_kind(name)),
        }
    }

    /// Returns a number that is required or has a default.
    ///
    /// # Errors
    ///
    /// Fails if the command did not declare such a count with this name.
    pub fn need_count(&self, name: &str) -> Result<u64, Failure> {
        self.count(name)?.ok_or_else(|| wrong_kind(name))
    }

    /// Returns a text or choice, or `None` if an optional one is absent.
    ///
    /// # Errors
    ///
    /// Fails if the command did not declare a text or choice with this name.
    pub fn text(&self, name: &str) -> Result<Option<&str>, Failure> {
        let is_text = |kind| matches!(kind, ArgKind::Text { .. } | ArgKind::Choice(_));
        match self.get(name)? {
            Given::Text(text) => Ok(Some(text)),
            Given::Missing if self.is(name, is_text) => Ok(None),
            _ => Err(wrong_kind(name)),
        }
    }

    /// Returns a text or choice that is required or has a default.
    ///
    /// # Errors
    ///
    /// Fails if the command did not declare such a text or choice with this name.
    pub fn need_text(&self, name: &str) -> Result<&str, Failure> {
        self.text(name)?.ok_or_else(|| wrong_kind(name))
    }

    fn is(&self, name: &str, test: impl Fn(ArgKind) -> bool) -> bool {
        let mut args = self.spec.args.iter();
        args.any(|arg| arg.name == name && test(arg.kind))
    }

    /// Every argument with a value, as JSON.
    pub(crate) fn to_json(&self) -> Map<String, Json> {
        let pairs = self.spec.args.iter().zip(&self.values);
        pairs
            .filter_map(|(arg, value)| {
                let json = match value {
                    Given::Missing => return None,
                    Given::Flag(flag) => Json::from(*flag),
                    Given::Count(count) => Json::from(*count),
                    Given::Text(text) => Json::from(text.as_str()),
                };
                Some((arg.name.to_owned(), json))
            })
            .collect()
    }
}

fn wrong_kind(name: &str) -> Failure {
    Failure::contract(format!(
        "read argument {name:?} as a kind it did not declare"
    ))
}

/// Reads a number such as `10.0`, which JSON Schema also counts as an integer.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole(number: f64) -> Option<u64> {
    let exact = (0.0..=9_007_199_254_740_991.0).contains(&number) && number.fract() == 0.0;
    exact.then_some(number as u64)
}
