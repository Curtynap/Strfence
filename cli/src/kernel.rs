//! Registers commands and runs them.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::thread;

use serde_json::{Map, Value as Json};

use crate::{Args, Output, Spec};

/// One command: a built-in, or a plugin. Both use this interface and nothing else.
///
/// The kernel checks the text, the arguments, the result and the size of each before
/// anything reaches the caller. See [`Spec`] for the rules.
pub trait Command: Send + Sync {
    /// Describes the command. It must return the same description every time.
    fn spec(&self) -> &'static Spec;

    /// Runs one call.
    ///
    /// Never read standard input or write standard output, which the program uses itself.
    /// A message for a person goes to standard error, for example with `eprintln!`.
    ///
    /// # Errors
    ///
    /// Return [`Failure::usage`] when the caller can fix the problem. Say how to fix it,
    /// in one line of at most 1000 bytes, and do not repeat the input text. Pass on errors from `args` and `out` with `?`.
    fn run(&self, text: &str, args: &Args, out: &mut Output) -> Result<(), Failure>;

    /// Whether the command runs in another process, so its promises cannot be trusted.
    #[doc(hidden)]
    fn is_external(&self) -> bool {
        false
    }

    /// Ends the command's own process, if it has one. Returns whether it ended by itself
    /// when its input did.
    #[doc(hidden)]
    fn end(&self) -> bool {
        true
    }
}

/// Why a call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    kind: FailureKind,
    message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FailureKind {
    /// The caller can fix the command name, the arguments or the text.
    Usage,
    /// The text or the result is too large.
    Limit,
    /// The command broke the plugin interface.
    Contract,
    /// The command crashed or its process stopped.
    Internal,
}

impl FailureKind {
    /// The name used in JSON.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::Limit => "limit",
            Self::Contract => "contract",
            Self::Internal => "internal",
        }
    }
}

impl Failure {
    /// A problem that the caller can fix.
    #[must_use]
    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Usage, message)
    }

    pub(crate) fn limit(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Limit, message)
    }

    pub(crate) fn contract(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Contract, message)
    }

    pub(crate) fn internal() -> Self {
        Self::new(FailureKind::Internal, "the command stopped unexpectedly")
    }

    pub(crate) fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Refuses a message for the caller that is empty, long or not one line.
    pub(crate) fn checked(self) -> Self {
        let fits = self.message.len() <= 1000 && crate::spec::is_line(&self.message);
        if self.kind == FailureKind::Usage && !fits {
            return Self::contract("must give an error message of one line and at most 1000 bytes");
        }
        self
    }

    #[must_use]
    pub const fn kind(&self) -> FailureKind {
        self.kind
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.kind == FailureKind::Contract {
            f.write_str("the command broke the plugin interface: it ")?;
        }
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

/// Size limits for every call.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Most bytes of text in one call.
    pub max_input: usize,
    /// Most bytes of JSON in one result.
    pub max_output: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_input: 16 << 20,
            max_output: 64 << 20,
        }
    }
}

/// The registered commands.
pub struct Kernel {
    commands: Vec<Registered>,
    limits: Limits,
}

/// A command with the description that was checked, which is never asked for again.
struct Registered {
    spec: &'static Spec,
    command: Box<dyn Command>,
}

impl Command for Registered {
    fn spec(&self) -> &'static Spec {
        self.spec
    }

    fn run(&self, text: &str, args: &Args, out: &mut Output) -> Result<(), Failure> {
        self.command.run(text, args, out)
    }

    fn is_external(&self) -> bool {
        self.command.is_external()
    }

    fn end(&self) -> bool {
        self.command.end()
    }
}

impl Drop for Kernel {
    /// Ends all plugin programs at the same time, because each may take a second.
    fn drop(&mut self) {
        let programs = self.commands.iter().filter(|command| command.is_external());
        thread::scope(|scope| {
            for program in programs {
                scope.spawn(|| program.end());
            }
        });
    }
}

impl Kernel {
    /// Registers `commands`, which keep their order in every listing.
    ///
    /// # Errors
    ///
    /// Returns a sentence that names the first command that breaks a rule of [`Spec`] or
    /// has the same name as an earlier one.
    pub fn new(commands: Vec<Box<dyn Command>>, limits: Limits) -> Result<Self, String> {
        let mut registered: Vec<Registered> = Vec::with_capacity(commands.len());
        for command in commands {
            let spec = command.spec();
            spec.validate()?;
            if registered.iter().any(|other| other.spec.name == spec.name) {
                return Err(format!("command {:?} is registered twice", spec.name));
            }
            registered.push(Registered { spec, command });
        }
        Ok(Self {
            commands: registered,
            limits,
        })
    }

    /// Whether any command runs in another process, and so may be slow.
    pub(crate) fn has_programs(&self) -> bool {
        self.commands.iter().any(Command::is_external)
    }

    #[must_use]
    pub const fn limits(&self) -> Limits {
        self.limits
    }

    /// The commands in registration order.
    pub fn commands(&self) -> impl Iterator<Item = &dyn Command> {
        self.commands.iter().map(|command| command as &dyn Command)
    }

    /// Finds a command by its exact name.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<&dyn Command> {
        self.commands().find(|command| command.spec().name == name)
    }

    /// Runs a command with JSON arguments and returns its result as JSON.
    ///
    /// # Errors
    ///
    /// Returns what the caller, the command or the limits got wrong. No partial result
    /// is ever returned.
    pub fn call(
        &self,
        command: &dyn Command,
        text: &str,
        args: Map<String, Json>,
    ) -> Result<String, Failure> {
        self.run(command, text, &Args::from_json(command.spec(), args)?)
    }

    pub(crate) fn run(
        &self,
        command: &dyn Command,
        text: &str,
        args: &Args,
    ) -> Result<String, Failure> {
        if text.len() > self.limits.max_input {
            return Err(Failure::limit(format!(
                "the text is larger than {} bytes",
                self.limits.max_input
            )));
        }
        let mut out = Output::new(command.spec(), self.limits.max_output);
        // A panic ends this call only. The unfinished output is dropped.
        match catch_unwind(AssertUnwindSafe(|| command.run(text, args, &mut out))) {
            Ok(Ok(())) => out.into_json(),
            Ok(Err(failure)) => Err(failure.checked()),
            Err(panic) => {
                // Dropping it could panic again, outside `catch_unwind`.
                std::mem::forget(panic);
                Err(Failure::internal())
            }
        }
    }
}
