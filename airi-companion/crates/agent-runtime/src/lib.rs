//! Testable core for an AIRI session. The host owns devices, model I/O and approvals.
//! No user text is interpreted here. Both roles use the same registry and turn loop.
mod session;
mod tools;

use serde_json::{json, Value};
pub use session::{Event, Observation, Session, Snapshot};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};
pub use tools::{Access, Exposure, Registry, Tool};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Dialogue,
    Observer,
}

impl Role {
    pub fn slot(self) -> u8 {
        match self {
            Self::Dialogue => 0,
            Self::Observer => 1,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Stale,
    UnknownSource,
    UnknownEvidence,
    Unavailable,
    DuplicateTool,
    InvalidArguments,
    DuplicateCall,
    Budget,
    Finished,
    WrongRole,
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    Call { name: String, args: Value },
    Answer(String),
    Record(Observation),
}

#[derive(Debug, PartialEq)]
pub enum Step {
    Result(Value),
    Answer(String),
    Recorded(u64),
    /// A proposal is terminal and carries no executable capability.
    ApprovalRequired {
        name: String,
        args: Value,
    },
}

#[derive(Clone, Debug)]
pub struct Receipt {
    pub name: String,
    pub args: Value,
    pub result: Value,
}

/// One independent model loop. The host sends the visible schemas and receipts to
/// the model, waits outside the session, then returns its next decision here.
pub struct Turn {
    view: Snapshot,
    revision: u64,
    registry_revision: u64,
    opened: BTreeSet<String>,
    receipts: Vec<Receipt>,
    until: Instant,
    inflight: Option<(String, Value)>,
    remaining: usize,
    done: bool,
}

impl Turn {
    fn new(view: Snapshot, revision: u64, registry: &Registry) -> Self {
        Self {
            view,
            revision,
            registry_revision: registry.revision(),
            opened: BTreeSet::new(),
            receipts: Vec::new(),
            until: Instant::now() + Duration::from_secs(45),
            inflight: None,
            remaining: 4,
            done: false,
        }
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.view
    }
    pub fn role(&self) -> Role {
        self.view.role
    }
    pub fn receipts(&self) -> &[Receipt] {
        &self.receipts
    }

    fn check(&self, session: &Session, registry: &Registry) -> Result<(), Error> {
        if self.done {
            return Err(Error::Finished);
        }
        if self.registry_revision != registry.revision()
            || !session.is_current(&self.view, self.revision)
        {
            return Err(Error::Stale);
        }
        if Instant::now() >= self.until {
            return Err(Error::Budget);
        }
        Ok(())
    }

    pub fn schemas(&self, session: &Session, registry: &Registry) -> Result<Vec<Value>, Error> {
        self.check(session, registry)?;
        if self.remaining == 0 {
            return Ok(Vec::new());
        }
        Ok(registry.schemas(self.role(), &self.opened))
    }

    /// Validate under the short session lock. Host I/O runs outside it.
    pub fn begin_host(
        &mut self,
        session: &Session,
        registry: &Registry,
        name: &str,
        args: Value,
    ) -> Result<(), Error> {
        self.check(session, registry)?;
        if self.inflight.is_some() || self.remaining == 0 {
            return Err(Error::Budget);
        }
        self.remaining -= 1;
        registry.authorize_host(self.role(), name, &args)?;
        if self
            .receipts
            .iter()
            .any(|r| r.name == name && r.args == args)
        {
            return Err(Error::DuplicateCall);
        }
        self.inflight = Some((name.into(), args));
        Ok(())
    }

    pub fn finish_host(
        &mut self,
        session: &Session,
        registry: &Registry,
        result: Value,
    ) -> Result<(), Error> {
        self.check(session, registry)?;
        let (name, args) = self.inflight.take().ok_or(Error::Unavailable)?;
        self.receipts.push(Receipt { name, args, result });
        Ok(())
    }

    pub fn advance(
        &mut self,
        session: &mut Session,
        registry: &Registry,
        decision: Decision,
    ) -> Result<Step, Error> {
        self.check(session, registry)?;
        if self.inflight.is_some() {
            return Err(Error::Unavailable);
        }
        match decision {
            Decision::Answer(text) if self.role() == Role::Dialogue => {
                if text.trim().is_empty() {
                    return Err(Error::InvalidArguments);
                }
                self.done = true;
                Ok(Step::Answer(text))
            }
            Decision::Record(update) if self.role() == Role::Observer => {
                let seq = session.commit(&self.view, update)?;
                self.done = true;
                Ok(Step::Recorded(seq))
            }
            Decision::Call { name, args } => {
                if self.remaining == 0 {
                    return Err(Error::Budget);
                }
                self.remaining -= 1;
                if self
                    .receipts
                    .iter()
                    .any(|r| r.name == name && r.args == args)
                {
                    return Err(Error::DuplicateCall);
                }
                let result = match registry.invoke(&self.view, &mut self.opened, &name, &args)? {
                    tools::Invocation::Read(value) => value,
                    tools::Invocation::Proposal => {
                        self.done = true;
                        return Ok(Step::ApprovalRequired { name, args });
                    }
                };
                self.receipts.push(Receipt {
                    name,
                    args,
                    result: result.clone(),
                });
                Ok(Step::Result(result))
            }
            _ => Err(Error::WrongRole),
        }
    }

    /// Construct the adapter input without folding observed material into user instructions.
    pub fn evidence(&self) -> Value {
        json!({
            "source": self.view.source, "read_seq": self.view.read_seq,
            "facts": self.view.facts,
            "pending": self.view.pending,
            "gaps": self.view.gaps,
            "captured": self.view.sample,
        })
    }
}
