//! Sub-percent estimate for Claude's 5-hour and weekly windows.
//!
//! Claude reports whole percents, and Claude Code's transcripts
//! (~/.claude/projects, subagents included) record each response's tokens but not
//! the percent. So each refresh this prices what the transcripts gained by
//! Anthropic's relative model prices, and `Tracker` learns what a point costs from
//! the widget's own whole-percent readings. Claude used outside Claude Code on
//! this machine (claude.ai, the desktop app, other devices) isn't seen.

use crate::estimate::Tracker;
use crate::logs::{CLAUDE_DIR, Logs, read_lines};
use crate::spend::{LocalUsage, WeekSpend};
use crate::timeutil::parse_rfc3339;
use memchr::memmem::Finder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

/// How far back transcripts are read, and response ids remembered.
const HISTORY: Duration = Duration::from_secs(8 * 86_400);

/// API price in dollars per million tokens: input, cache write (5 minutes),
/// cache read, output. A 1-hour cache write costs twice the input price. The
/// estimate only needs the ratios, since each window learns its own cost per
/// point; `week_spend` reports the dollars.
fn prices(model: &str) -> [f64; 4] {
    if model.contains("haiku") {
        [1.0, 1.25, 0.1, 5.0]
    } else if model.contains("sonnet") {
        [3.0, 3.75, 0.3, 15.0]
    } else if ["3-opus", "opus-4-0", "opus-4-1", "opus-4-2025"]
        .iter()
        .any(|old| model.contains(old))
    {
        [15.0, 18.75, 1.5, 75.0] // Claude 3 Opus, Opus 4 and 4.1
    } else {
        [5.0, 6.25, 0.5, 25.0] // Opus 4.5, Fable and newer
    }
}

/// Relative token prices used for calibration, rather than a subscription bill.
pub fn pricing() -> Value {
    let families: serde_json::Map<String, Value> = ["haiku", "sonnet", "default"]
        .into_iter()
        .map(|family| {
            let [input, cache_write, cache_read, output] = prices(family);
            (
                family.to_string(),
                serde_json::json!({
                    "input": input, "cache_write": cache_write,
                    "cache_read": cache_read, "output": output,
                }),
            )
        })
        .collect();
    serde_json::json!({
        "unit": "relative_cost",
        "default_family": "default",
        "families": families,
    })
}

/// Estimate each whole percentage and price the same local usage for the week.
pub fn usage(
    readings: &[(String, f64, i64)],
    estimate: bool,
    observed_at: i64,
    plan: &str,
    source: &str,
) -> LocalUsage<Vec<Option<f64>>> {
    let window = readings
        .iter()
        .find(|(label, _, _)| label == "week")
        .map(|r| r.2);
    let logs = std::cell::LazyCell::new(|| Logs::recent(CLAUDE_DIR, HISTORY));
    let mut state = estimate.then(State::load).unwrap_or_default();
    // Calibration belongs to the estimator alone. Leave only the scanner
    // position (including deduplication) for comparison with the spend cache.
    let before = std::mem::take(&mut state.windows);
    let (mut events, api_spend) = WeekSpend::read(
        "claude-spend.json",
        window,
        estimate.then_some(&mut state),
        |s| s.scan(&logs),
        |e| Some((e.ts, e.cost)),
    );
    if !estimate {
        return LocalUsage {
            estimate: Vec::new(),
            api_spend,
        };
    }
    let received_at = chrono::Utc::now().to_rfc3339();
    events.sort_by_key(|e| e.ts);
    let mut batch = Batch {
        before,
        events,
        readings: readings.to_vec(),
        source_at: observed_at,
        source: source.to_string(),
        plan: plan.to_string(),
        estimates: Vec::new(),
    };
    let (windows, result) = batch.replay();
    // A refresh with no new use and no change in calibration adds nothing to
    // replay, so it is not recorded.
    let changed = !batch.events.is_empty() || windows != batch.before;
    state.windows = windows;
    batch.estimates = readings
        .iter()
        .zip(&result)
        .map(|((_, pct, _), fraction)| fraction.map(|f| pct.round() + f))
        .collect();
    if changed {
        let _ = crate::estimate_history::append("claude", &received_at, &batch);
    }
    state.save();
    LocalUsage {
        estimate: result,
        api_spend,
    }
}

#[derive(Serialize, Deserialize)]
struct Batch {
    before: HashMap<String, Tracker>,
    events: Vec<Event>,
    readings: Vec<(String, f64, i64)>,
    source_at: i64,
    source: String,
    plan: String,
    /// The estimate shown for each reading, in order; `None` where there was none.
    estimates: Vec<Option<f64>>,
}

impl Batch {
    fn replay(&self) -> (HashMap<String, Tracker>, Vec<Option<f64>>) {
        let mut windows = self.before.clone();
        // Split the events at the reading's time, to the second, as the live
        // estimator did, so a replay gives the same answer.
        let split = self.events.partition_point(|e| e.ts <= self.source_at);
        let result = self
            .readings
            .iter()
            .map(|(label, pct, window)| {
                crate::providers::whole_percent(*pct).and_then(|pct| {
                    let tracker = windows.entry(label.clone()).or_default();
                    self.events[..split]
                        .iter()
                        .for_each(|e| tracker.spend(e.cost));
                    tracker.observe(pct, *window, &self.plan);
                    self.events[split..]
                        .iter()
                        .for_each(|e| tracker.spend(e.cost));
                    tracker.fraction(pct, *window)
                })
            })
            .collect();
        (windows, result)
    }
}

#[derive(Serialize, Deserialize)]
struct Event {
    ts: i64,
    source_at: String,
    response_id: String,
    model: String,
    /// Input (excluding cache), cache creation, cache read, output.
    tokens: [u64; 4],
    cost: f64,
}

/// The saved IDs stay sorted for lookup without a second hash table. New
/// responses accumulate separately so inserting a batch doesn't shift the list
/// once per ID. The on-disk representation is still a single JSON object.
#[derive(Default, PartialEq)]
struct Responses {
    saved: Vec<(String, i64)>,
    added: HashMap<String, i64>,
}

impl Responses {
    fn record(&mut self, id: &str, ts: i64) -> bool {
        if let Ok(index) = self.saved.binary_search_by(|(key, _)| key.as_str().cmp(id)) {
            // Rollover can replay the same files in a different order.
            self.saved[index].1 = self.saved[index].1.max(ts);
            return false;
        }
        if let Some(previous) = self.added.get_mut(id) {
            *previous = (*previous).max(ts);
            return false;
        }
        self.added.insert(id.to_owned(), ts);
        true
    }

    fn finish(&mut self, cutoff: i64) {
        self.saved.retain(|(_, ts)| *ts >= cutoff);
        if !self.added.is_empty() {
            self.saved.extend(
                std::mem::take(&mut self.added)
                    .into_iter()
                    .filter(|(_, ts)| *ts >= cutoff),
            );
            self.saved.sort_by(|a, b| a.0.cmp(&b.0));
        }
    }
}

impl Serialize for Responses {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(
            self.saved
                .iter()
                .map(|(id, ts)| (id, ts))
                .chain(&self.added),
        )
    }
}

impl<'de> Deserialize<'de> for Responses {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Ids;
        impl<'de> serde::de::Visitor<'de> for Ids {
            type Value = Responses;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a map from response IDs to timestamps")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Responses, M::Error> {
                let mut entries: Vec<(String, i64)> = Vec::new();
                while let Some(pair) = map.next_entry()? {
                    entries.push(pair);
                }
                // Older releases wrote IDs in arbitrary order.
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                Ok(Responses {
                    saved: entries,
                    ..Responses::default()
                })
            }
        }
        d.deserialize_map(Ids)
    }
}

#[derive(Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// Where the last scan stopped in each transcript.
    files: HashMap<String, u64>,
    /// Response ids already counted, with their time, since each streamed content
    /// block is logged with the same usage.
    seen: Responses,
    /// One tracker per window label ("5h", "week").
    windows: HashMap<String, Tracker>,
}

impl State {
    fn path() -> Option<PathBuf> {
        crate::paths::cache_dir().map(|d| d.join("usage-widget").join("claude-estimate.json"))
    }

    fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        let Some(path) = Self::path() else { return };
        let _ = crate::paths::write_json_atomic(&path, self);
    }

    /// New responses from transcripts that grew.
    fn scan(&mut self, logs: &Logs) -> Vec<Event> {
        let mut events = Vec::new();
        let usage = Finder::new(br#""usage""#);
        let assistant = Finder::new(br#""assistant""#);
        let matches = |line: &[u8]| usage.find(line).is_some() && assistant.find(line).is_some();
        logs.scan(&mut self.files, |path, size, offset| {
            if size < *offset {
                *offset = 0; // rewritten; `seen` stops it being counted twice
            }
            if size > *offset {
                *offset = read_lines(path, *offset, matches, |line| {
                    parse_line(line, &mut self.seen, &mut events)
                });
            }
        });
        let cutoff = logs
            .horizon
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        self.seen.finish(cutoff);
        events
    }
}

fn parse_line(line: &str, seen: &mut Responses, events: &mut Vec<Event>) {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let message = &v["message"];
    let usage = &message["usage"];
    if v["type"] != "assistant" || !usage.is_object() {
        return;
    }
    let (Some(id), Some(ts)) = (
        message["id"].as_str(),
        v["timestamp"].as_str().and_then(parse_rfc3339),
    ) else {
        return;
    };
    if !seen.record(id, ts) {
        return;
    }
    // Anthropic's `input_tokens` excludes the cached ones.
    let tokens = [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "output_tokens",
    ]
    .map(|k| usage[k].as_u64().unwrap_or(0));
    let p = prices(message["model"].as_str().unwrap_or_default());
    // Part of the cache write may be 1-hour cache, which costs twice the input.
    let hour_writes = usage["cache_creation"]["ephemeral_1h_input_tokens"]
        .as_u64()
        .unwrap_or(0)
        .min(tokens[1]);
    let cost = (tokens[0] as f64 * p[0]
        + (tokens[1] - hour_writes) as f64 * p[1]
        + hour_writes as f64 * p[0] * 2.0
        + tokens[2] as f64 * p[2]
        + tokens[3] as f64 * p[3])
        / 1e6;
    events.push(Event {
        ts,
        source_at: v["timestamp"].as_str().unwrap_or_default().to_string(),
        response_id: id.to_string(),
        model: message["model"].as_str().unwrap_or_default().to_string(),
        tokens,
        cost,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_order_does_not_shorten_duplicate_retention() {
        let mut seen: Responses = serde_json::from_str(r#"{"saved":30}"#).unwrap();
        assert!(!seen.record("saved", 10));
        assert!(seen.record("new", 30));
        assert!(!seen.record("new", 10));
        seen.finish(20);
        assert_eq!(
            serde_json::to_value(seen).unwrap(),
            serde_json::json!({"saved":30, "new":30})
        );
    }

    #[test]
    fn cached_response_ids_compare_by_content_and_reject_bad_timestamps() {
        let state = |json| serde_json::from_str::<State>(json);
        let a = state(r#"{"seen":{"a":5,"b":7}}"#).unwrap();
        let b = state(r#"{"seen":{"b":7, "a":5}}"#).unwrap();
        assert!(a == b);
        assert!(a != state(r#"{"seen":{"a":5,"b":8}}"#).unwrap());
        assert!(state(r#"{"seen":{"a":"broken"}}"#).is_err());
        assert!(state(r#"{"seen":[]}"#).is_err());
    }

    #[test]
    fn replay_of_saved_responses_never_builds_duplicate_events() {
        let mut seen: Responses = serde_json::from_str(r#"{"known":1}"#).unwrap();
        let mut events = Vec::new();
        let line = r#"{"type":"assistant","timestamp":"2026-09-11T08:50:19Z","message":{"id":"known","usage":{"input_tokens":1000000}}}"#;
        parse_line(line, &mut seen, &mut events);
        assert_eq!(events.capacity(), 0);
        assert!(seen.added.is_empty());
        assert_eq!(seen.saved[0].1, 1_789_116_619);
    }

    #[test]
    fn prices_each_response_once() {
        let line = |id: &str, model: &str| {
            format!(
                r#"{{"type":"assistant","timestamp":"2026-09-11T08:50:19Z","message":{{"id":"{id}","model":"{model}","usage":{{"input_tokens":1000000,"cache_creation_input_tokens":1000000,"cache_read_input_tokens":1000000,"output_tokens":1000000}}}}}}"#
            )
        };
        let (mut seen, mut events) = (Responses::default(), Vec::new());
        parse_line(&line("a", "claude-opus-5"), &mut seen, &mut events);
        parse_line(&line("a", "claude-opus-5"), &mut seen, &mut events); // same response, next block
        parse_line(&line("b", "claude-haiku-4-5"), &mut seen, &mut events);
        let costs: Vec<f64> = events.iter().map(|e| e.cost).collect();
        assert_eq!(costs, [5.0 + 6.25 + 0.5 + 25.0, 1.0 + 1.25 + 0.1 + 5.0]);
        assert_eq!(prices("claude-opus-4-1-20250805")[3], 75.0);
        assert_eq!(prices("claude-opus-4-20250514")[3], 75.0);
        assert_eq!(prices("claude-opus-4-6")[3], 25.0);

        // Half of the cache write is 1-hour cache, at twice the input price.
        let hour = r#"{"type":"assistant","timestamp":"2026-09-11T08:50:19Z","message":{"id":"c","model":"claude-sonnet-4-5","usage":{"cache_creation_input_tokens":2000000,"cache_creation":{"ephemeral_1h_input_tokens":1000000}}}}"#;
        parse_line(hour, &mut seen, &mut events);
        assert_eq!(events[2].cost, 3.75 + 6.0);
        // 2026-09-11T13:40:00Z is 1_789_134_000; 08:50:19 is 4h 49m 41s earlier.
        assert_eq!(events[0].ts, 1_789_116_619);
        assert_eq!(events[0].source_at, "2026-09-11T08:50:19Z");
        assert_eq!(events[0].response_id, "a");
        assert_eq!(events[0].model, "claude-opus-5");
        assert_eq!(events[0].tokens, [1_000_000; 4]);
    }

    #[test]
    fn saved_batch_preserves_reading_boundary_and_replays_both_windows() {
        let window = 1_789_462_965;
        let mut tracker = Tracker::default();
        tracker.observe(10.0, window, "Max 5x");
        for pct in [11.0, 12.0, 13.0] {
            tracker.spend(8.0);
            tracker.observe(pct, window, "Max 5x");
        }
        let event = |ts, cost| Event {
            ts,
            source_at: format!("2026-09-12T08:50:{ts:02}.500Z"),
            response_id: format!("response-{ts}"),
            model: "claude-sonnet".into(),
            tokens: [100, 0, 0, 10],
            cost,
        };
        let mut batch = Batch {
            before: HashMap::from([("5h".into(), tracker.clone()), ("week".into(), tracker)]),
            events: vec![event(19, 8.0), event(21, 2.0)],
            readings: vec![("5h".into(), 14.0, window), ("week".into(), 13.0, window)],
            source_at: 20,
            source: "statusline".into(),
            plan: "Max 5x".into(),
            estimates: vec![],
        };
        let (_, original) = batch.replay();
        assert_eq!(original, [Some(0.25), Some(0.99)]);
        batch.estimates = batch
            .readings
            .iter()
            .zip(original)
            .map(|((_, pct, _), f)| f.map(|f| pct + f))
            .collect();
        let restored: Batch =
            serde_json::from_str(&serde_json::to_string(&batch).unwrap()).unwrap();
        let replayed: Vec<_> = restored
            .readings
            .iter()
            .zip(restored.replay().1)
            .map(|((_, pct, _), f)| f.map(|f| pct + f))
            .collect();
        assert_eq!(replayed, restored.estimates);
        batch.readings[0].1 = 14.25;
        assert_eq!(batch.replay().1[0], None);
    }
}
