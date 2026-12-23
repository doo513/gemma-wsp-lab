use crate::{session::ticket, Error, Role, Snapshot};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const DESCRIBE: &str = "tool_describe";
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Exposure {
    Direct,
    Deferred,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Access {
    /// Read from the bound evidence snapshot. Available in both roles.
    Local,
    /// Available to dialogue only. External I/O is mocked in the demo.
    DialogueOnly,
    /// There is no effectful executor in this crate.
    Proposal,
}
type Reader = dyn Fn(&Snapshot, &Value) -> Value + Send + Sync;
pub enum Invocation {
    Read(Value),
    Proposal,
}

/// Local readers take strings. The asynchronous host ABI also supports integers and enums.
/// The same descriptor produces the schema and validates the invocation.
pub struct Tool {
    name: String,
    description: String,
    fields: BTreeMap<String, String>,
    access: Access,
    exposure: Exposure,
    reader: Option<Box<Reader>>,
    host_schema: Option<Value>,
}

impl Tool {
    pub fn new(
        name: &str,
        description: &str,
        fields: &[(&str, &str)],
        access: Access,
        exposure: Exposure,
        reader: impl Fn(&Snapshot, &Value) -> Value + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            fields: fields
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            access,
            exposure,
            reader: Some(Box::new(reader)),
            host_schema: None,
        }
    }
    /// Register a host-owned async function. Only the dialogue lane can dispatch it.
    /// The schema doubles as the validator for the flat native function ABI.
    pub fn host(schema: Value) -> Result<Self, Error> {
        let f = &schema["function"];
        let name = f["name"]
            .as_str()
            .ok_or(Error::InvalidArguments)?
            .to_string();
        if schema["type"] != "function" || !f["parameters"]["properties"].is_object() {
            return Err(Error::InvalidArguments);
        }
        Ok(Self {
            name,
            description: String::new(),
            fields: BTreeMap::new(),
            access: Access::DialogueOnly,
            exposure: Exposure::Direct,
            reader: None,
            host_schema: Some(schema),
        })
    }
    fn permitted(&self, role: Role) -> bool {
        role == Role::Dialogue || self.access == Access::Local
    }
    fn schema(&self) -> Value {
        if let Some(schema) = &self.host_schema {
            return schema.clone();
        }
        let properties: BTreeMap<_, _> = self
            .fields
            .iter()
            .map(|(n, d)| {
                (
                    n,
                    json!({
                        "type":"string","description":d,"minLength":1,"maxLength":512
                    }),
                )
            })
            .collect();
        json!({"type":"function","function":{"name":self.name,"description":self.description,
            "parameters":{"type":"object","properties":properties,
                "required":self.fields.keys().collect::<Vec<_>>(),"additionalProperties":false}}})
    }
    fn validate(&self, args: &Value) -> Result<(), Error> {
        let obj = args.as_object().ok_or(Error::InvalidArguments)?;
        if let Some(spec) = &self.host_schema {
            let p = &spec["function"]["parameters"];
            if p["required"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|k| !obj.contains_key(k.as_str().unwrap_or_default()))
            {
                return Err(Error::InvalidArguments);
            }
            for (key, value) in obj {
                let field = &p["properties"][key];
                let valid = match field["type"].as_str() {
                    Some("integer") => value.as_u64().is_some_and(|n| n <= u32::MAX.into()),
                    Some("string") => value
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 512),
                    _ => false,
                };
                if !valid
                    || field["enum"]
                        .as_array()
                        .is_some_and(|list| !list.contains(value))
                {
                    return Err(Error::InvalidArguments);
                }
            }
            return Ok(());
        }
        if obj.len() != self.fields.len()
            || !self.fields.keys().all(|k| {
                obj.get(k)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 512)
            })
        {
            return Err(Error::InvalidArguments);
        }
        Ok(())
    }
}

pub struct Registry {
    entries: BTreeMap<String, Tool>,
    revision: u64,
}
impl Default for Registry {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            revision: ticket(),
        }
    }
}
impl Registry {
    pub fn register(&mut self, tool: Tool) -> Result<(), Error> {
        if tool.name == DESCRIBE || self.entries.contains_key(&tool.name) {
            return Err(Error::DuplicateTool);
        }
        if tool.name.is_empty()
            || tool.name.len() > 64
            || !tool
                .name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Err(Error::InvalidArguments);
        }
        self.entries.insert(tool.name.clone(), tool);
        self.revision = ticket();
        Ok(())
    }
    pub fn remove(&mut self, name: &str) {
        if self.entries.remove(name).is_some() {
            self.revision = ticket()
        }
    }
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }
    fn discovery(&self, role: Role, opened: &BTreeSet<String>) -> Option<Tool> {
        let names: Vec<_> = self
            .entries
            .values()
            .filter(|t| {
                t.permitted(role) && t.exposure == Exposure::Deferred && !opened.contains(&t.name)
            })
            .map(|t| t.name.as_str())
            .collect();
        if names.is_empty() {
            return None;
        }
        Some(Tool::new(
            DESCRIBE,
            &format!(
                "Load one available tool by name for the next step. Choices: {}",
                names.join(", ")
            ),
            &[("name", "Exact tool name")],
            Access::Local,
            Exposure::Direct,
            |_, _| Value::Null,
        ))
    }
    pub(crate) fn schemas(&self, role: Role, opened: &BTreeSet<String>) -> Vec<Value> {
        let mut visible: Vec<_> = self
            .entries
            .values()
            .filter(|t| {
                t.permitted(role) && (t.exposure == Exposure::Direct || opened.contains(&t.name))
            })
            .map(Tool::schema)
            .collect();
        if let Some(discovery) = self.discovery(role, opened) {
            visible.push(discovery.schema())
        }
        visible
    }
    pub(crate) fn authorize_host(&self, role: Role, name: &str, args: &Value) -> Result<(), Error> {
        self.entries
            .get(name)
            .filter(|e| e.host_schema.is_some() && e.permitted(role))
            .ok_or(Error::Unavailable)?
            .validate(args)
    }
    pub(crate) fn invoke(
        &self,
        view: &Snapshot,
        opened: &mut BTreeSet<String>,
        name: &str,
        args: &Value,
    ) -> Result<Invocation, Error> {
        if name == DESCRIBE {
            self.discovery(view.role, opened)
                .ok_or(Error::Unavailable)?
                .validate(args)?;
            let key = args["name"].as_str().ok_or(Error::InvalidArguments)?;
            let tool = self
                .entries
                .get(key)
                .filter(|t| t.permitted(view.role) && t.exposure == Exposure::Deferred)
                .ok_or(Error::Unavailable)?;
            opened.insert(key.to_owned());
            return Ok(Invocation::Read(tool.schema()));
        }
        let tool = self
            .entries
            .get(name)
            .filter(|t| {
                t.permitted(view.role) && (t.exposure == Exposure::Direct || opened.contains(name))
            })
            .ok_or(Error::Unavailable)?;
        tool.validate(args)?;
        if tool.access == Access::Proposal {
            return Ok(Invocation::Proposal);
        }
        let read = tool.reader.as_ref().ok_or(Error::Unavailable)?;
        Ok(Invocation::Read(read(view, args)))
    }
}
