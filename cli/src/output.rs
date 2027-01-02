//! Checked results.

use crate::{Failure, Field, FieldKind, MAX_COUNT, Spec};

/// A value for one declared [`Field`]. `()`-like absence is [`Value::Missing`].
#[derive(Clone, Copy)]
#[non_exhaustive]
pub enum Value<'a> {
    Missing,
    Text(&'a str),
    Count(u64),
    Flag(bool),
}

impl<'a> From<&'a str> for Value<'a> {
    fn from(text: &'a str) -> Self {
        Self::Text(text)
    }
}

impl<'a> From<&'a String> for Value<'a> {
    fn from(text: &'a String) -> Self {
        Self::Text(text)
    }
}

impl From<u64> for Value<'_> {
    fn from(count: u64) -> Self {
        Self::Count(count)
    }
}

impl From<usize> for Value<'_> {
    fn from(count: usize) -> Self {
        Self::Count(count as u64)
    }
}

impl From<bool> for Value<'_> {
    fn from(flag: bool) -> Self {
        Self::Flag(flag)
    }
}

impl<'a, T: Into<Value<'a>>> From<Option<T>> for Value<'a> {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Missing, Into::into)
    }
}

/// Collects a command's result and checks every record against its [`Spec`].
///
/// A command calls [`Output::item`] once for each list record, if it has a list, and then
/// [`Output::finish`] exactly once. Each call names all declared fields in their declared
/// order. The result is written straight to JSON, without building a tree first.
pub struct Output {
    spec: &'static Spec,
    json: Vec<u8>,
    items: usize,
    finished: bool,
    /// The first error. It stays, even if the command ignores it.
    failed: Option<Failure>,
    max_bytes: usize,
}

impl Output {
    pub(crate) fn new(spec: &'static Spec, max_bytes: usize) -> Self {
        let mut json = Vec::with_capacity(512);
        json.push(b'{');
        if let Some(list) = spec.list {
            json.extend_from_slice(format!("\"{}\":[", list.name).as_bytes());
        }
        Self {
            spec,
            json,
            items: 0,
            finished: false,
            failed: None,
            max_bytes,
        }
    }

    /// Adds one record to the list.
    ///
    /// # Errors
    ///
    /// Fails if the record does not match the declared fields, if there is no list, if
    /// the result is already finished, or if it grows past the output limit.
    pub fn item(&mut self, record: &[(&str, Value<'_>)]) -> Result<(), Failure> {
        self.keep_error(|out| out.add_item(record))
    }

    fn keep_error(
        &mut self,
        write: impl FnOnce(&mut Self) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        if let Some(failure) = &self.failed {
            return Err(failure.clone());
        }
        let result = write(self);
        if let Err(failure) = &result {
            self.failed = Some(failure.clone());
        }
        result
    }

    fn add_item(&mut self, record: &[(&str, Value<'_>)]) -> Result<(), Failure> {
        let Some(list) = self.spec.list else {
            return Err(Failure::contract("added an item without declaring a list"));
        };
        if self.finished {
            return Err(Failure::contract(
                "added an item after its result was finished",
            ));
        }
        if self.items > 0 {
            self.json.push(b',');
        }
        self.json.push(b'{');
        self.record(list.fields, record)?;
        self.json.push(b'}');
        self.items += 1;
        Ok(())
    }

    /// Ends the result with the fields outside the list.
    ///
    /// # Errors
    ///
    /// Fails if the record does not match the declared fields, if the result is already
    /// finished, or if it grows past the output limit.
    pub fn finish(&mut self, record: &[(&str, Value<'_>)]) -> Result<(), Failure> {
        self.keep_error(|out| out.end(record))
    }

    fn end(&mut self, record: &[(&str, Value<'_>)]) -> Result<(), Failure> {
        if self.finished {
            return Err(Failure::contract("finished its result twice"));
        }
        self.finished = true;
        if self.spec.list.is_some() {
            self.json.push(b']');
            if !self.spec.fields.is_empty() {
                self.json.push(b',');
            }
        }
        self.record(self.spec.fields, record)?;
        self.json.push(b'}');
        Ok(())
    }

    fn record(&mut self, fields: &[Field], record: &[(&str, Value<'_>)]) -> Result<(), Failure> {
        if fields.len() != record.len() {
            return Err(Failure::contract(format!(
                "returned {} fields instead of {}",
                record.len(),
                fields.len()
            )));
        }
        for (index, (field, (name, value))) in fields.iter().zip(record).enumerate() {
            let fits = match value {
                Value::Missing => field.optional,
                Value::Text(_) => field.kind == FieldKind::Text,
                Value::Count(count) => field.kind == FieldKind::Count && *count <= MAX_COUNT,
                Value::Flag(_) => field.kind == FieldKind::Flag,
            };
            if field.name != *name || !fits {
                return Err(Failure::contract(format!(
                    "must give field {:?} in order and of its type; a count is at most {MAX_COUNT}",
                    field.name
                )));
            }
            if index > 0 {
                self.json.push(b',');
            }
            self.json.push(b'"');
            self.json.extend_from_slice(name.as_bytes());
            self.json.extend_from_slice(b"\":");
            match value {
                Value::Missing => self.json.extend_from_slice(b"null"),
                Value::Flag(flag) => self.json.extend_from_slice(flag.to_string().as_bytes()),
                Value::Count(count) => self.json.extend_from_slice(count.to_string().as_bytes()),
                Value::Text(text) => {
                    if self.json.len().saturating_add(text.len()) > self.max_bytes {
                        return Err(self.too_large());
                    }
                    write_string(&mut self.json, text);
                }
            }
        }
        if self.json.len() > self.max_bytes {
            return Err(self.too_large());
        }
        Ok(())
    }

    fn too_large(&self) -> Failure {
        Failure::limit(format!(
            "the result is larger than {} bytes as JSON; send less text at a time",
            self.max_bytes
        ))
    }

    pub(crate) fn into_json(self) -> Result<String, Failure> {
        if let Some(failure) = self.failed {
            return Err(failure);
        }
        if !self.finished {
            return Err(Failure::contract("did not finish its result"));
        }
        String::from_utf8(self.json).map_err(|_| Failure::internal())
    }
}

/// Writes `text` as a JSON string.
pub(crate) fn write_string(json: &mut Vec<u8>, text: &str) {
    // Writing to a `Vec` does not fail.
    let _ = serde_json::to_writer(json, text);
}
