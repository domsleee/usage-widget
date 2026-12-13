//! Run the estimator and spend reader on the same fixture.
use super::*;
use crate::{claude_estimate, codex_estimate};

impl Logs {
    pub(super) fn check(&self, week: i64, estimate: bool, count: f64) {
        let claude = claude_estimate::logs();
        let codex = codex_estimate::logs();
        if estimate {
            claude_estimate::fractions(
                &claude,
                &[("week", 20.0, week)],
                self.now,
                "Pro",
                "statusline",
            )
            .unwrap();
            codex_estimate::fraction(&codex, 20.0, week, "pro", self.now).unwrap();
        }
        assert_eq!(
            claude_estimate::week_spend(&claude, week),
            Some(count * 5.0)
        );
        assert_eq!(codex_estimate::week_spend(&codex, week), Some(count * 4.0));
    }
}

#[test]
fn independent_caches() {
    isolated(check_refresh);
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
            let codex = codex_estimate::logs();
            codex_estimate::fraction(&codex, 20.0, week, "pro", logs.now).unwrap();
            assert_eq!(codex_estimate::week_spend(&codex, week), Some(10.0));
            let claude = claude_estimate::logs();
            claude_estimate::fractions(
                &claude,
                &[("week", 20.0, week)],
                logs.now,
                "Pro",
                "statusline",
            )
            .unwrap();
            assert_eq!(claude_estimate::week_spend(&claude, week), Some(5.0));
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
