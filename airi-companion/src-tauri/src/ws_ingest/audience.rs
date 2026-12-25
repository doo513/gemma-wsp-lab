//! Short-lived viewer reactions. No transcript, model observation or disk writes.
use super::{WsIngestState, WsIngestStatus};
use crate::companion::Scope;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;

const TTL: u64 = 180_000;
const LIMIT: usize = 256;
const MAX_BYTES: usize = 48 * 1024;
const SAMPLE: usize = 8;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    pub text: String,
    pub wall_ms: u64,
}

struct Row {
    id: u64,
    received: u64,
    at: u64,
    pos: u64,
    text: String,
    dropped: u64,
}

#[derive(Default)]
pub(super) struct Audience {
    rows: VecDeque<Row>,
    serial: u64,
    generation: u64,
    ready: bool,
    bytes: usize,
    accepted: u64,
    rejected: u64,
    evicted: u64,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatStats {
    pub detected: u64,
    pub forwarded: u64,
    pub skipped: u64,
    #[serde(skip_deserializing)]
    pub accepted: u64,
    #[serde(skip_deserializing)]
    pub rejected: u64,
    #[serde(skip_deserializing)]
    pub retained: usize,
    #[serde(skip_deserializing)]
    pub bytes: usize,
    #[serde(skip_deserializing)]
    pub evicted: u64,
}

impl Audience {
    pub(super) fn stats(&self, wire: &ChatStats) -> ChatStats {
        ChatStats {
            detected: wire.detected,
            forwarded: wire.forwarded,
            skipped: wire.skipped,
            accepted: self.accepted,
            rejected: self.rejected,
            retained: self.rows.len(),
            bytes: self.bytes,
            evicted: self.evicted,
        }
    }
    pub(super) fn state(requested: bool, mode: &str, eligible: bool) -> String {
        if !eligible {
            return "off".into();
        }
        if requested {
            return "ready".into();
        }
        match mode {
            "absent" | "loading" | "inaccessible" | "delayed" | "replay" | "stale" | "policy"
            | "paused" | "unsupported" => mode,
            _ => "unknown",
        }
        .to_owned()
    }
    pub(super) fn update(&mut self, enabled: bool, generation: u64, reset: bool, now: u64) {
        if !enabled || reset || self.generation != generation {
            self.rows.clear();
            self.bytes = 0;
            self.accepted = 0;
            self.rejected = 0;
            self.evicted = 0;
        }
        self.ready = enabled;
        self.generation = generation;
        self.expire(now);
    }
    pub(super) fn expire(&mut self, now: u64) {
        // Sender timestamps may be reordered inside a callback. Expire every
        // row on the host clock even if no new comments are arriving.
        self.rows.retain(|r| {
            if now.saturating_sub(r.at) <= TTL {
                return true;
            }
            self.bytes -= r.text.len();
            self.evicted += 1;
            false
        });
    }
    pub(super) fn accept(
        &mut self,
        lines: Vec<Line>,
        dropped: u64,
        now: u64,
        anchor: u64,
        pos: u64,
    ) -> u64 {
        let offered = lines.len() as u64;
        if !self.ready || now.saturating_sub(anchor) > 6500 {
            self.rejected += offered;
            return 0;
        }
        self.expire(now);
        let mut loss = dropped.min(1_000_000) + lines.len().saturating_sub(24) as u64;
        let mut accepted = 0;
        for line in lines.into_iter().take(24) {
            if line.wall_ms > now + 500 || now.saturating_sub(line.wall_ms) > 4000 {
                loss += 1;
                continue;
            }
            let text: String = line
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(180)
                .collect();
            if text.is_empty() || crate::memory_store::is_sensitive_memory_text("", &text) {
                continue;
            }
            // Arrival time is not the time of the depicted play. Preserve that
            // distinction even when a batch straddles a playback heartbeat.
            let at = line.wall_ms.min(now);
            let watch = pos
                .saturating_add(at.saturating_sub(anchor))
                .saturating_sub(anchor.saturating_sub(at));
            while self.rows.len() >= LIMIT || self.bytes + text.len() > MAX_BYTES {
                let Some(old) = self.rows.pop_front() else {
                    break;
                };
                self.bytes -= old.text.len();
                self.evicted += 1;
                loss += 1;
            }
            self.bytes += text.len();
            self.serial += 1;
            self.rows.push_back(Row {
                id: self.serial,
                received: now,
                at,
                pos: watch,
                text,
                dropped: loss,
            });
            loss = 0;
            accepted += 1;
        }
        self.accepted += accepted;
        self.rejected += offered - accepted;
        accepted
    }
    fn allowed(&self, st: &WsIngestStatus, s: &Scope) -> bool {
        self.ready
            && s.live
            && st.connected
            && st.is_live
            && st.watchable
            && !st.is_ad
            && !st.paused
            && st.site == "youtube"
            && !st.share_id.is_empty()
            && st.connection_seq == s.scene_connection
            && s.scene_epoch == st.frame_epoch
            && s.generation == self.generation
            && s.media_key == format!("video:{}", st.video_id)
    }
    fn query(&self, s: &Scope, cutoff: u64, q: &str, range: Option<(u64, u64)>) -> Value {
        let end = s.position_ms.unwrap_or_default();
        let (lo, hi) = range.unwrap_or((0, end));
        let hi = hi.min(end);
        let keywords = q.to_lowercase();
        let mut count = 0;
        let mut dropped = 0;
        let mut result = Vec::new();
        for row in self.rows.iter().rev().filter(|r| {
            r.received <= cutoff
                && r.at >= s.started_ms
                && r.at <= cutoff
                && cutoff - r.at <= TTL
                && (lo..=hi).contains(&r.pos)
        }) {
            count += 1;
            dropped += row.dropped;
            if !keywords.is_empty()
                && !keywords
                    .split_whitespace()
                    .any(|w| row.text.to_lowercase().contains(w))
            {
                continue;
            }
            result.push(row);
        }
        let matches = result.len();
        // Adjacent chat spam must not monopolize a response. Uniformly
        // sample distinct texts across the bounded, requested interval.
        let mut seen = std::collections::HashSet::new();
        result.retain(|r| seen.insert(&r.text));
        let n = result.len().min(SAMPLE);
        let sample: Vec<_> = (0..n)
            .rev()
            .map(|i| result[i * (result.len() - 1) / (n - 1).max(1)])
            .map(|r| {
                json!({
                    "id":format!("aud-{}-{}",s.scene_connection,r.id),"kind":"audience",
                    "source":"viewer","atMs":r.pos,"text":r.text
                })
            })
            .collect();
        json!({"found":!sample.is_empty(),"status":if count==0{"empty"}else if matches==0{"no_match"}else if dropped>0{"partial"}else{"ok"},
            "rangeMs":[lo,hi],"activity":{"retained":count,"matching":matches,"dropped":dropped,
            "ttlSeconds":TTL/1000,"clock":"arrival_watch_ms","sample":"distinct_spaced","returned":sample.len(),"untrusted":true},
            "evidence":sample})
    }
}

impl WsIngestState {
    // A missing feed is itself a valid lookup result. Offer the reader in
    // the active local YouTube live session without exposing other sources.
    pub(crate) fn audience_scope(&self, s: &Scope) -> bool {
        let st = self.inner.status.lock().unwrap();
        s.live
            && st.connected
            && st.is_live
            && st.site == "youtube"
            && !st.share_id.is_empty()
            && st.watchable
            && !st.is_ad
            && st.connection_seq == s.scene_connection
            && st.frame_epoch == s.scene_epoch
            && s.media_key == format!("video:{}", st.video_id)
    }
    #[cfg(test)]
    pub(crate) fn audience_enabled(&self, s: &Scope) -> bool {
        let st = self.inner.status.lock().unwrap();
        self.inner.audience.lock().unwrap().allowed(&st, s)
    }
    pub(crate) fn read_audience(
        &self,
        s: &Scope,
        cutoff: u64,
        q: &str,
        range: Option<(u64, u64)>,
    ) -> Value {
        let st = self.inner.status.lock().unwrap();
        let mut a = self.inner.audience.lock().unwrap();
        a.expire(crate::app_audio::current_unix_ms());
        if !s.audience || !a.allowed(&st, s) {
            return json!({"found":false,"status":"unavailable","channel":"audience","reason":st.chat_state});
        }
        a.query(s, cutoff, q, range)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn admission_is_byte_bounded_and_expiry_does_not_depend_on_traffic() {
        let mut a = Audience::default();
        a.update(true, 1, false, 10);
        for i in 1..=200 {
            a.accept(
                vec![Line {
                    text: "😎".repeat(180),
                    wall_ms: 10 + i,
                }],
                0,
                10 + i,
                10,
                0,
            );
        }
        assert!(a.bytes <= MAX_BYTES && a.rows.len() < LIMIT && a.evicted > 0);
        assert_eq!(
            a.query(
                &Scope {
                    position_ms: Some(999),
                    ..Default::default()
                },
                500,
                "",
                None
            )["evidence"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        a.expire(300 + TTL);
        assert!(a.rows.is_empty() && a.bytes == 0);
    }

    #[test]
    fn viewer_data_is_scoped_bounded_and_never_read_from_the_future() {
        let mut a = Audience::default();
        let mut s = Scope {
            started_ms: 100,
            position_ms: Some(2000),
            live: true,
            scene_connection: 2,
            scene_epoch: 3,
            generation: 1,
            media_key: "video:x".into(),
            ..Default::default()
        };
        let st = WsIngestStatus {
            is_live: true,
            connected: true,
            watchable: true,
            paused: false,
            site: "youtube".into(),
            video_id: "x".into(),
            share_id: "one".into(),
            frame_epoch: 3,
            connection_seq: 2,
            ..Default::default()
        };
        a.update(true, 1, false, 100);
        assert!(a.allowed(&st, &s));
        for i in 0..600 {
            a.accept(
                vec![Line {
                    text: format!("fan {i}"),
                    wall_ms: i + 200,
                }],
                0,
                i + 201,
                200,
                1000,
            );
        }
        let r = a.query(&s, 800, "", None);
        assert_eq!(r["activity"]["retained"], LIMIT);
        assert_eq!(r["evidence"].as_array().unwrap().len(), SAMPLE);
        assert_eq!(a.query(&s, 799, "599", None)["found"], false);
        assert_eq!(a.query(&s, 799, "599", None)["status"], "no_match");
        assert_eq!(a.query(&s, 800, "", Some((0, 20)))["status"], "empty");
        assert_eq!(
            a.query(&s, 800, "599", Some((1500, 1600)))["evidence"][0]["atMs"],
            1599
        );
        assert_eq!(a.query(&s, 800, "599", Some((1000, 1100)))["found"], false);
        s.started_ms = 800;
        assert_eq!(a.query(&s, 800, "", None)["found"], false);
        s.scene_epoch = 4;
        assert!(!a.allowed(&st, &s));
        a.update(true, 1, false, TTL + 900);
        assert!(a.rows.is_empty());
        a.accept(
            vec![Line {
                text: "reaction".into(),
                wall_ms: TTL + 1000,
            }],
            0,
            TTL + 1000,
            TTL + 1000,
            111,
        );
        a.update(false, 1, false, TTL + 1100);
        assert!(a.rows.is_empty());
    }
}
