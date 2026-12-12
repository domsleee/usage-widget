//! Assertions specific to the current scanner API.
use super::*;
use crate::{claude_estimate, codex_estimate};

impl Logs {
    // Each response costs $5 for Claude and $4 for Codex.
    pub(super) fn check(&self, week: i64, estimate: bool, count: f64) {
        let claude = claude_estimate::usage(
            &[("week".into(), 20.0, week)],
            estimate,
            self.now,
            "Pro",
            "statusline",
        );
        let codex = codex_estimate::usage(20.0, week, estimate, "pro", self.now);
        assert_eq!(claude.api_spend, Some(count * 5.0));
        assert_eq!(codex.api_spend, Some(count * 4.0));
    }
}

#[test]
fn independent_caches() {
    isolated(check_refresh);
}

#[test]
fn invalid_cache_write_preserves_the_last_checkpoint() {
    isolated(|home| {
        let cache = home.join("checkpoint.json");
        fs::write(&cache, b"{}").unwrap();
        // JSON object keys cannot be tuples.
        let invalid = std::collections::HashMap::from([((1, 2), 3)]);
        assert!(paths::write_json_atomic(&cache, &invalid).is_err());
        assert_eq!(fs::read(&cache).unwrap(), b"{}");
        assert_eq!(fs::read_dir(home).unwrap().count(), 1); // only the original file
    });
}

#[test]
fn streamed_responses_in_later_refreshes_are_not_charged_again() {
    isolated(|home| {
        let logs = Logs::new(home);
        let week = logs.now + 3600;
        logs.append(1, logs.now, "\n");
        logs.check(week, true, 1.0);
        logs.append(1, logs.now + 1, "\n");
        logs.append(2, logs.now + 2, "\n");
        logs.check(week, true, 2.0);
        logs.check(week, true, 2.0);
        assert_eq!(history_events("claude"), 2);
        let path = paths::cache_dir()
            .unwrap()
            .join("usage-widget/claude-estimate.json");
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(
            saved["seen"],
            serde_json::json!({"1": logs.now + 1, "2": logs.now + 2})
        );
    });
}

#[test]
fn filtered_transcripts_keep_context_and_advance_by_bytes() {
    isolated(|home| {
        let logs = Logs::new(home);
        for path in [&logs.claude, &logs.codex] {
            // A long, unrelated record and a malformed byte must not alter offsets.
            let mut file = fs::File::create(path).unwrap();
            writeln!(file, "{}", "x".repeat(70_000)).unwrap();
            file.write_all(b"\xff\r\n").unwrap();
        }
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&logs.codex)
            .unwrap();
        writeln!(file, r#"{{"type":"session_meta","payload":{{"id":"s1"}}}}"#).unwrap();
        writeln!(
            file,
            r#"{{"type":"turn_context","payload":{{"model":"gpt-6-astra"}}}}"#
        )
        .unwrap();
        logs.append(1, logs.now, "\r\n");
        let week = logs.now + 3600;
        for _ in 0..2 {
            let codex = codex_estimate::usage(20.0, week, true, "pro", logs.now);
            assert_eq!(codex.api_spend, Some(10.0));
            let claude = claude_estimate::usage(
                &[("week".into(), 20.0, week)],
                true,
                logs.now,
                "Pro",
                "statusline",
            );
            assert_eq!(claude.api_spend, Some(5.0));
            let cache = paths::cache_dir().unwrap().join("usage-widget");
            for (name, path) in [("codex", &logs.codex), ("claude", &logs.claude)] {
                let bytes = fs::read(cache.join(format!("{name}-estimate.json"))).unwrap();
                let state: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let key = path.to_str().unwrap();
                let cursor = &state["files"][key];
                let offset = if name == "codex" {
                    assert_eq!(cursor["session"], "s1");
                    &cursor["offset"]
                } else {
                    cursor
                };
                assert_eq!(offset, path.metadata().unwrap().len());
            }
        }
    });
}

#[test]
fn idle_refresh_expires_old_ids_without_replaying_responses() {
    isolated(|home| {
        let logs = Logs::new(home);
        let week = logs.now + 3600;
        logs.append(1, logs.now, "\n");
        logs.check(week, true, 1.0);
        let cache = paths::cache_dir().unwrap().join("usage-widget");
        let estimate = cache.join("claude-estimate.json");
        let spend = cache.join("claude-spend.json");
        let read = |path: &Path| {
            serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap()
        };
        let mut state = read(&estimate);
        let mut total = read(&spend);
        state["seen"]["old"] = 1.into();
        total["scan"]["seen"] = state["seen"].clone();
        fs::write(&estimate, state.to_string()).unwrap();
        fs::write(&spend, total.to_string()).unwrap();
        logs.check(week, true, 1.0);
        let expected = serde_json::json!({"1": logs.now});
        assert_eq!(read(&estimate)["seen"], expected);
        assert_eq!(read(&spend)["scan"]["seen"], expected);
        assert_eq!(history_events("claude"), 1);
    });
}

#[test]
fn sharing_events_preserves_estimate_calibration() {
    isolated(|home| {
        let logs = Logs::new(home);
        let week = logs.now + 3600;
        let read = |pct| {
            let claude = claude_estimate::usage(
                &[("week".into(), pct, week)],
                true,
                logs.now,
                "Pro",
                "statusline",
            );
            let codex = codex_estimate::usage(pct, week, true, "pro", logs.now);
            (claude.estimate[0], codex.estimate)
        };
        // Two responses per point, then one more without a percentage tick.
        read(10.0);
        for point in 1..=3 {
            logs.append(point * 2 - 1, logs.now, "\n");
            logs.append(point * 2, logs.now, "\n");
            read(10.0 + point as f64);
        }
        logs.append(7, logs.now, "\n");
        assert_eq!(read(13.0), (Some(0.5), Some(0.5)));
        assert_eq!(read(13.0), (Some(0.5), Some(0.5)));
    });
}

#[test]
fn reads_aligned_logs_once() {
    isolated(|_| {
        let reads = std::cell::Cell::new(0);
        let week = now_unix() + 3600;
        let refresh = |cursor: Option<&mut u64>| {
            crate::spend::WeekSpend::read(
                "test-spend.json",
                Some(week),
                cursor,
                |offset| {
                    reads.set(reads.get() + 1);
                    *offset += 1;
                    vec![*offset]
                },
                |_| Some((week - 60, 1.0)),
            )
        };
        let mut estimate = 0;
        assert_eq!(refresh(Some(&mut estimate)), (vec![1], Some(1.0)));
        assert_eq!(reads.get(), 1);
        assert_eq!(estimate, 1);
        assert_eq!(refresh(None), (vec![], Some(2.0)));
        assert_eq!(reads.get(), 2);
        assert_eq!(refresh(Some(&mut estimate)), (vec![2], Some(3.0)));
        assert_eq!(reads.get(), 4);
    });
}
