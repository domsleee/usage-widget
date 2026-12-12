//! Sub-percent estimate for Codex's weekly window.
//!
//! Codex reports `used_percent` in whole points. Each refresh this reads what the
//! Codex CLI's session logs (~/.codex/sessions) gained since the last one and
//! prices that token use with the published credit rate card. Every log reading
//! also carries the account's weekly percent, so `Tracker` learns what a point
//! costs and estimates the part of the next one. Usage the logs can't see (Codex
//! cloud, other devices) makes it lag, so it's a guess and the widget marks it.

use crate::estimate::Tracker;
use crate::logs::{CODEX_DIR, Logs, modified_since, read_lines};
use crate::spend::{LocalUsage, WeekSpend};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

/// The first scan looks this far back: the current week and the one before.
const HISTORY: Duration = Duration::from_secs(15 * 86_400);
const WEEK_MINUTES: i64 = 7 * 24 * 60;

/// Credits per million tokens (input, cached input, output) from the Codex rate
/// card. A dated or suffixed name ("gpt-5.6-luna-2026-08") uses its model's
/// rates; models not on the card use GPT-5.6 Sol's.
fn rate_card(model: &str) -> (f64, f64, f64) {
    match model {
        m if m.starts_with("gpt-6-astra") => (250.0, 25.0, 1250.0),
        m if m.starts_with("gpt-5.6-terra") => (50.0, 5.0, 300.0),
        m if m.starts_with("gpt-5.6-luna") => (5.0, 0.5, 30.0),
        _ => (100.0, 10.0, 500.0),
    }
}

/// Token rates used by the estimator, including the fallback for other models.
pub fn pricing() -> Value {
    let models: serde_json::Map<String, Value> = [
        "gpt-6-astra",
        "gpt-5.6-terra",
        "gpt-5.6-luna",
        "gpt-5.6-sol",
    ]
    .into_iter()
    .map(|model| {
        let (input, cache_read, output) = rate_card(model);
        (
            model.to_string(),
            serde_json::json!({ "input": input, "cache_read": cache_read, "output": output }),
        )
    })
    .collect();
    serde_json::json!({
        "unit": "credits",
        "default_model": "gpt-5.6-sol",
        "models": models,
    })
}

/// Price weekly usage and optionally estimate the fraction above the server's
/// whole percentage (0.0 to 0.99).
pub fn usage(
    pct: f64,
    window: i64,
    estimate: bool,
    plan: &str,
    observed_at: i64,
) -> LocalUsage<Option<f64>> {
    let logs = std::cell::LazyCell::new(|| Logs::recent(CODEX_DIR, HISTORY));
    let mut state = estimate.then(State::load).unwrap_or_default();
    // Keep calibration separate from the scan position compared by WeekSpend.
    let before = std::mem::take(&mut state.week);
    let (mut events, api_spend) = WeekSpend::read(
        "codex-spend.json",
        Some(window),
        estimate.then_some(&mut state),
        |s| s.scan(&logs),
        |e| {
            let ts = crate::timeutil::parse_rfc3339(&e.ts)?;
            Some((ts, e.credits * crate::providers::CODEX_USD_PER_CREDIT))
        },
    );
    if !estimate {
        return LocalUsage {
            estimate: None,
            api_spend,
        };
    }
    let received_at = chrono::Utc::now().to_rfc3339();
    events.sort_by(|a, b| a.ts.cmp(&b.ts));
    let mut batch = Batch {
        before,
        events,
        pct,
        window,
        plan: plan.to_string(),
        source: "usage_api".into(),
        source_at: None,
        observed_at,
        estimate: None,
    };
    let (week, result) = batch.replay();
    // A refresh with no new use and no change in calibration adds nothing to
    // replay, so it is not recorded.
    let changed = !batch.events.is_empty() || week != batch.before;
    state.week = week;
    batch.estimate = result.map(|fraction| pct.round() + fraction);
    if changed {
        let _ = crate::estimate_history::append("codex", &received_at, &batch);
    }
    state.save();
    LocalUsage {
        estimate: result,
        api_spend,
    }
}

/// One refresh: the tracker as it was before (`before`), the new log events and
/// the reading. Enough to replay the estimate, e.g. after upgrading from an older
/// cache or when saving was interrupted.
#[derive(Serialize, Deserialize)]
struct Batch {
    before: Tracker,
    events: Vec<Event>,
    pct: f64,
    window: i64,
    plan: String,
    source: String,
    /// When the reading was taken. The API doesn't say, so this stays empty
    /// rather than guessing from when it arrived.
    source_at: Option<i64>,
    observed_at: i64,
    /// The estimate shown, or `None` if the widget showed the service's own figure.
    estimate: Option<f64>,
}

impl Batch {
    fn replay(&self) -> (Tracker, Option<f64>) {
        let mut tracker = self.before.clone();
        for e in &self.events {
            match (e.pct, e.window) {
                (Some(pct), Some(window)) => tracker.apply(pct, window, &e.plan, e.credits),
                // Use logged without a weekly reading still counts.
                _ => tracker.spend(e.credits),
            }
        }
        let result = crate::providers::whole_percent(self.pct).and_then(|pct| {
            tracker.observe(pct, self.window, &self.plan);
            tracker.fraction(pct, self.window)
        });
        (tracker, result)
    }
}

/// Where the scan stopped in one session log, plus what it needs to turn the
/// log's running totals into per-response usage.
#[derive(Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Cursor {
    offset: u64,
    session: String,
    model: String,
    /// Running totals: input, cached input, output.
    totals: [u64; 3],
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Event {
    ts: String,
    session: String,
    model: String,
    /// Tokens this response used, then the log's running totals after it: input
    /// (which includes cached input), cached input, output.
    tokens: [u64; 3],
    totals: [u64; 3],
    credits: f64,
    pct: Option<f64>,
    window: Option<i64>,
    plan: String,
}

#[derive(Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct State {
    files: HashMap<String, Cursor>,
    /// Highest running totals seen per session, so a session resumed into a new
    /// log file isn't counted twice.
    sessions: HashMap<String, [u64; 3]>,
    week: Tracker,
}

impl State {
    fn path() -> Option<PathBuf> {
        crate::paths::cache_dir().map(|d| d.join("usage-widget").join("codex-estimate.json"))
    }

    fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        let Some(path) = Self::path() else { return };
        if let Ok(bytes) = serde_json::to_vec(self) {
            let _ = crate::paths::write_atomic(&path, &bytes);
        }
    }

    /// New `token_count` events from recent session logs. Files are compared by
    /// size against where the last scan stopped, so a failed read is retried and a
    /// file that shrank (rewritten) is read again from the start.
    fn scan(&mut self, logs: &Logs) -> Vec<Event> {
        let mut events = Vec::new();
        for (path, size) in &logs.files {
            let cursor = self
                .files
                .entry(path.to_string_lossy().into_owned())
                .or_default();
            if *size < cursor.offset {
                *cursor = Cursor::default();
            }
            if *size > cursor.offset {
                let sessions = &mut self.sessions;
                cursor.offset = read_lines(path, cursor.offset, |line| {
                    parse_line(line, cursor, sessions, &mut events)
                });
            }
        }
        // Forget logs too old to matter so the state stays small.
        self.files.retain(|p, _| modified_since(p, logs.horizon));
        let live: HashSet<&str> = self.files.values().map(|c| c.session.as_str()).collect();
        self.sessions.retain(|id, _| live.contains(id.as_str()));
        events
    }
}

/// Raises each running total in `to` to at least the one in `from`.
fn raise(to: &mut [u64; 3], from: &[u64; 3]) {
    for (t, f) in to.iter_mut().zip(from) {
        *t = (*t).max(*f);
    }
}

fn parse_line(
    line: &str,
    cursor: &mut Cursor,
    sessions: &mut HashMap<String, [u64; 3]>,
    events: &mut Vec<Event>,
) {
    let kinds = ["\"session_meta\"", "\"turn_context\"", "\"token_count\""];
    if !kinds.iter().any(|k| line.contains(k)) {
        return;
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let payload = &v["payload"];
    match v["type"].as_str() {
        Some("session_meta") => {
            if let Some(id) = payload["id"].as_str() {
                cursor.session = id.to_string();
                // A resumed session carries its running totals on, maybe in a new
                // file: start from what was already counted.
                if let Some(seen) = sessions.get(id) {
                    raise(&mut cursor.totals, seen);
                }
            }
            return;
        }
        Some("turn_context") => {
            if let Some(model) = payload["model"].as_str() {
                cursor.model = model.to_string();
            }
            return;
        }
        _ => {}
    }
    if payload["type"] != "token_count" {
        return;
    }
    // A rate-limit-only update has no token totals but still carries a reading.
    let totals = &payload["info"]["total_token_usage"];
    if !totals.is_object() && !payload["rate_limits"].is_object() {
        return;
    }
    let now = if totals.is_object() {
        ["input_tokens", "cached_input_tokens", "output_tokens"]
            .map(|k| totals[k].as_u64().unwrap_or(0))
    } else {
        cursor.totals
    };
    let [input, cached, output] = [0, 1, 2].map(|i| now[i].saturating_sub(cursor.totals[i]));
    raise(&mut cursor.totals, &now);
    if !cursor.session.is_empty() {
        raise(
            sessions.entry(cursor.session.clone()).or_default(),
            &cursor.totals,
        );
    }

    let limits = &payload["rate_limits"];
    let week = [&limits["primary"], &limits["secondary"]]
        .into_iter()
        .find(|w| w["window_minutes"].as_i64() == Some(WEEK_MINUTES));
    // `input_tokens` includes the cached ones.
    let (rate_in, rate_cached, rate_out) = rate_card(&cursor.model);
    let credits = (input.saturating_sub(cached) as f64 * rate_in
        + cached as f64 * rate_cached
        + output as f64 * rate_out)
        / 1e6;
    events.push(Event {
        ts: v["timestamp"].as_str().unwrap_or_default().to_string(),
        session: cursor.session.clone(),
        model: cursor.model.clone(),
        tokens: [input, cached, output],
        totals: now,
        credits,
        pct: week.and_then(|w| w["used_percent"].as_f64()),
        window: week.and_then(|w| w["resets_at"].as_i64()),
        plan: limits["plan_type"].as_str().unwrap_or_default().to_string(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count_line(input: u64, cached: u64, output: u64) -> String {
        format!(
            r#"{{"timestamp":"t","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{input},"cached_input_tokens":{cached},"output_tokens":{output}}}}},"rate_limits":{{"plan_type":"prolite","primary":{{"used_percent":72.0,"window_minutes":10080,"resets_at":99}}}}}}}}"#
        )
    }

    #[test]
    fn prices_log_lines() {
        let (mut cursor, mut sessions, mut events) =
            (Cursor::default(), HashMap::new(), Vec::new());
        let turn = r#"{"type":"turn_context","payload":{"model":"gpt-6-astra"}}"#;
        parse_line(turn, &mut cursor, &mut sessions, &mut events);
        parse_line(
            &count_line(1_000_000, 0, 0),
            &mut cursor,
            &mut sessions,
            &mut events,
        );
        // Running totals: the second response adds 1M cached input and 1M output.
        let second = count_line(2_000_000, 1_000_000, 1_000_000);
        parse_line(&second, &mut cursor, &mut sessions, &mut events);
        let credits: Vec<f64> = events.iter().map(|e| e.credits).collect();
        assert_eq!(credits, [250.0, 25.0 + 1250.0]);
        assert_eq!(events[1].plan, "prolite");
        assert_eq!((events[1].pct, events[1].window), (Some(72.0), Some(99)));
        assert_eq!(events[1].tokens, [1_000_000, 1_000_000, 1_000_000]);
        assert_eq!(events[1].totals, [2_000_000, 1_000_000, 1_000_000]);
        assert_eq!(events[1].model, "gpt-6-astra");
    }

    #[test]
    fn resumed_session_is_not_counted_twice() {
        let (mut sessions, mut events) = (HashMap::new(), Vec::new());
        let meta = r#"{"type":"session_meta","payload":{"id":"s1"}}"#;
        let mut first = Cursor::default();
        parse_line(meta, &mut first, &mut sessions, &mut events);
        parse_line(
            &count_line(1_000_000, 0, 0),
            &mut first,
            &mut sessions,
            &mut events,
        );
        // The resumed file repeats the old running total, then adds 1M more input.
        let mut resumed = Cursor::default();
        parse_line(meta, &mut resumed, &mut sessions, &mut events);
        parse_line(
            &count_line(1_000_000, 0, 0),
            &mut resumed,
            &mut sessions,
            &mut events,
        );
        parse_line(
            &count_line(2_000_000, 0, 0),
            &mut resumed,
            &mut sessions,
            &mut events,
        );
        let credits: Vec<f64> = events.iter().map(|e| e.credits).collect();
        assert_eq!(credits, [100.0, 0.0, 100.0]);
    }

    #[test]
    fn preserves_tokens_without_a_limit_reading() {
        let mut line: Value = serde_json::from_str(&count_line(100, 20, 10)).unwrap();
        line["payload"]["rate_limits"] = Value::Null;
        line["payload"]["conversation"] = Value::String("must not be recorded".into());
        let (mut cursor, mut sessions, mut events) =
            (Cursor::default(), HashMap::new(), Vec::new());
        parse_line(&line.to_string(), &mut cursor, &mut sessions, &mut events);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].tokens, [100, 20, 10]);
        assert_eq!(events[0].pct, None);
        assert!(
            !serde_json::to_string(&events)
                .unwrap()
                .contains("must not be recorded")
        );
    }

    #[test]
    fn saved_batch_replays_from_existing_calibration_with_late_events() {
        let window = 1_789_462_965;
        let mut before = Tracker::default();
        for pct in [10.0, 11.0, 12.0, 13.0] {
            before.apply(pct, window, "plus", 20.0);
        }
        let event = |pct, credits| Event {
            ts: "2026-09-12T08:50:19Z".into(),
            session: "session-1".into(),
            model: "gpt-5.6-sol".into(),
            tokens: [100, 0, 0],
            totals: [200, 0, 0],
            credits,
            pct: Some(pct),
            window: Some(window),
            plan: "plus".into(),
        };
        let mut batch = Batch {
            before,
            events: vec![event(12.0, 10.0), event(13.0, 5.0)],
            pct: 13.0,
            window,
            plan: "plus".into(),
            source: "usage_api".into(),
            source_at: None,
            observed_at: 1_789_203_100,
            estimate: None,
        };
        let (_, original) = batch.replay();
        assert!((original.unwrap() - 5.0 / (70.0 / 3.0)).abs() < 1e-9);
        batch.estimate = original.map(|f| batch.pct + f);
        let saved = serde_json::to_string(&batch).unwrap();
        let restored: Batch = serde_json::from_str(&saved).unwrap();
        let (_, replayed) = restored.replay();
        assert_eq!(replayed.map(|f| restored.pct + f), restored.estimate);
        // A reading that already has decimals is kept as sent and gets no estimate.
        batch.pct = 13.25;
        assert_eq!(batch.replay().1, None);
        assert!(serde_json::to_string(&batch).unwrap().contains("13.25"));
    }
}
