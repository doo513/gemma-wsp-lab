use crate::{Error, Registry, Role, Turn};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

// Process-local tickets only. Nothing in this reference implementation is a durable approval.
pub(crate) fn ticket() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Debug)]
pub struct Event {
    pub seq: u64,
    pub captured_seq: u64,
    pub source: String,
    pub epoch: u64,
    pub evidence_id: String,
    pub summary: String,
    pub changes: BTreeMap<String, String>,
}

#[derive(Debug, PartialEq)]
pub struct Observation {
    pub summary: String,
    pub changes: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub role: Role,
    pub source: String,
    pub read_seq: u64,
    pub facts: BTreeMap<String, String>,
    pub pending: Vec<String>,
    pub gaps: Vec<String>,
    pub sample: Option<Value>,
    pub events: Vec<Event>,
    epoch: u64,
    bound: Option<(u64, String)>,
}

#[derive(Default)]
struct Source {
    epoch: u64,
    opening: Option<Event>,
    samples: BTreeMap<u64, (String, Value)>,
    gaps: Vec<String>,
    facts: BTreeMap<String, (u64, String)>,
    seen: std::collections::BTreeSet<String>,
}

#[derive(Default)]
pub struct Session {
    seq: u64,
    sources: BTreeMap<String, Source>,
    events: Vec<Event>,
    dialogue_revision: u64,
}

impl Session {
    /// A switch or confirmed seek opens a new evidence epoch for this source only.
    pub fn reset_source(&mut self, source: &str) {
        self.seq += 1;
        self.sources.insert(
            source.into(),
            Source {
                epoch: ticket(),
                ..Source::default()
            },
        );
    }

    pub fn capture(
        &mut self,
        source: &str,
        evidence_id: &str,
        sample: Value,
    ) -> Result<u64, Error> {
        let s = self.sources.get_mut(source).ok_or(Error::UnknownSource)?;
        if evidence_id.trim().is_empty() || !s.seen.insert(evidence_id.into()) {
            return Err(Error::InvalidArguments);
        }
        self.seq += 1;
        if s.samples.len() >= 12 {
            if let Some((_, (expired, _))) = s.samples.pop_first() {
                s.gaps.push(expired)
            }
        }
        if s.gaps.len() > 48 {
            s.gaps.drain(..s.gaps.len() - 48);
        }
        s.samples.insert(self.seq, (evidence_id.to_owned(), sample));
        Ok(self.seq)
    }

    pub fn expire(&mut self, source: &str, seq: u64) -> Result<(), Error> {
        let s = self.sources.get_mut(source).ok_or(Error::UnknownSource)?;
        let (id, _) = s.samples.remove(&seq).ok_or(Error::UnknownEvidence)?;
        s.gaps.push(id);
        self.seq += 1;
        Ok(())
    }

    fn snapshot(&self, source: &str, role: Role) -> Result<Snapshot, Error> {
        let s = self.sources.get(source).ok_or(Error::UnknownSource)?;
        let mut events: Vec<_> = self
            .events
            .iter()
            .filter(|e| e.epoch == s.epoch)
            .cloned()
            .collect();
        // Keep the actual first capture even after the rolling event window fills.
        if let Some(first) = &s.opening {
            if !events.iter().any(|event| event.seq == first.seq) {
                events.push(first.clone());
            }
        }
        events.sort_by_key(|e| e.captured_seq);
        Ok(Snapshot {
            source: source.to_owned(),
            epoch: s.epoch,
            role,
            read_seq: self.seq,
            facts: s
                .facts
                .iter()
                .map(|(k, (_, v))| (k.clone(), v.clone()))
                .collect(),
            events,
            sample: None,
            bound: None,
            gaps: s.gaps.clone(),
            pending: s.samples.values().map(|(id, _)| id.clone()).collect(),
        })
    }

    pub fn dialogue(&mut self, source: &str, registry: &Registry) -> Result<Turn, Error> {
        let view = self.snapshot(source, Role::Dialogue)?;
        self.cancel_dialogue();
        Ok(Turn::new(view, self.dialogue_revision, registry))
    }

    pub fn cancel_dialogue(&mut self) {
        self.dialogue_revision = ticket()
    }

    pub fn observe(&self, source: &str, seq: u64, registry: &Registry) -> Result<Turn, Error> {
        let mut view = self.snapshot(source, Role::Observer)?;
        let (id, sample) = self.sources[source]
            .samples
            .get(&seq)
            .ok_or(Error::UnknownEvidence)?;
        view.bound = Some((seq, id.clone()));
        view.sample = Some(json!({"id":id,"data":sample}));
        // A delayed observer must not see facts from later captures.
        view.events.retain(|e| e.captured_seq < seq);
        view.events.sort_by_key(|e| e.captured_seq);
        view.facts.clear();
        for e in &view.events {
            view.facts.extend(e.changes.clone())
        }
        view.pending = vec![id.clone()];
        view.gaps.clear();
        Ok(Turn::new(view, 0, registry))
    }

    pub(crate) fn is_current(&self, view: &Snapshot, revision: u64) -> bool {
        let Some(s) = self.sources.get(&view.source) else {
            return false;
        };
        if view.epoch != s.epoch {
            return false;
        }
        match &view.bound {
            Some((seq, id)) => s.samples.get(seq).is_some_and(|(found, _)| found == id),
            None => self.dialogue_revision == revision,
        }
    }

    pub(crate) fn commit(&mut self, view: &Snapshot, data: Observation) -> Result<u64, Error> {
        let (captured_seq, id) = view.bound.as_ref().ok_or(Error::UnknownEvidence)?;
        let s = self
            .sources
            .get_mut(&view.source)
            .ok_or(Error::UnknownSource)?;
        if data
            .changes
            .iter()
            .any(|(k, v)| k.is_empty() || k.len() > 80 || v.len() > 512)
            || data.changes.len() > 12
            || data.summary.len() > 2048
        {
            return Err(Error::InvalidArguments);
        }
        s.samples.remove(captured_seq).ok_or(Error::Stale)?;
        // An acknowledged unchanged sample consumes its ticket without
        // displacing the opening or the most recent meaningful observations.
        if data.summary.trim().is_empty() && data.changes.is_empty() {
            return Ok(*captured_seq);
        }
        for (key, value) in &data.changes {
            if s.facts.get(key).is_none_or(|(prev, _)| prev < captured_seq) {
                s.facts.insert(key.clone(), (*captured_seq, value.clone()));
            }
        }
        self.seq += 1;
        let event = Event {
            seq: self.seq,
            captured_seq: *captured_seq,
            source: view.source.clone(),
            epoch: s.epoch,
            evidence_id: id.clone(),
            summary: data.summary,
            changes: data.changes,
        };
        if s.opening
            .as_ref()
            .is_none_or(|first| first.captured_seq > event.captured_seq)
        {
            s.opening = Some(event.clone());
        }
        self.events.push(event);
        if self.events.len() > 256 {
            self.events.remove(0);
        }
        Ok(self.seq)
    }
}
