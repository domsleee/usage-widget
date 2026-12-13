//! Exercise the real on-disk scanners without changing HOME for parallel tests.
use crate::{paths, timeutil::now_unix};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

mod checks;

thread_local! {
    static HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

pub fn home() -> Option<PathBuf> {
    HOME.with_borrow(Clone::clone)
}

fn isolated(run: impl FnOnce(&Path)) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            HOME.take();
        }
    }
    let dir = tempfile::Builder::new()
        .prefix("widget-")
        .tempdir()
        .unwrap();
    let root = dir.path();
    let _reset = Reset;
    assert!(HOME.replace(Some(root.to_owned())).is_none());
    assert_eq!(paths::home_dir().as_deref(), Some(root));
    assert_eq!(paths::cache_dir().unwrap(), root.join("cache"));
    assert_eq!(paths::data_local_dir().unwrap(), root.join("data"));
    run(root);
}

struct Logs {
    claude: PathBuf,
    codex: PathBuf,
    now: i64,
}

impl Logs {
    fn new(home: &Path) -> Self {
        let claude = home
            .join(".claude")
            .join("projects")
            .join("test")
            .join("agent.jsonl");
        let codex = home
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("01")
            .join("session.jsonl");
        for file in [&claude, &codex] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
        }
        Self {
            claude,
            codex,
            now: now_unix(),
        }
    }

    fn append(&self, n: u64, when: i64, ending: &str) {
        let ts = chrono::DateTime::from_timestamp(when, 0)
            .unwrap()
            .to_rfc3339();
        let lines = [
            (
                &self.claude,
                serde_json::json!({
                    "timestamp": ts, "type": "assistant",
                    "message": {"id": n.to_string(), "model": "opus", "usage": {"input_tokens": 1000000}}
                }),
            ),
            (
                &self.codex,
                serde_json::json!({
                    "timestamp": ts, "type": "event_msg",
                    "payload": {"type": "token_count", "info": {"total_token_usage": {"input_tokens": n * 1000000}}}
                }),
            ),
        ];
        for (path, line) in lines {
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .unwrap();
            write!(file, "{line}{ending}").unwrap();
        }
    }
}

fn history_events(provider: &str) -> usize {
    let dir = paths::data_local_dir()
        .unwrap()
        .join("usage-widget/history");
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(provider))
        .map(|e| {
            fs::read_to_string(e.path())
                .unwrap()
                .lines()
                .map(|line| {
                    let record: serde_json::Value = serde_json::from_str(line).unwrap();
                    record["batch"]["events"].as_array().unwrap().len()
                })
                .sum::<usize>()
        })
        .sum()
}

fn check_refresh(home: &Path) {
    let logs = Logs::new(home);
    let week = logs.now + 3600;
    logs.append(1, logs.now, "\n");
    logs.append(1, logs.now, "\n"); // duplicate or unchanged cumulative total
    logs.append(2, logs.now, ""); // still being written
    logs.check(week, true, 1.0);
    for file in [&logs.claude, &logs.codex] {
        writeln!(fs::OpenOptions::new().append(true).open(file).unwrap()).unwrap();
    }
    logs.check(week, false, 2.0); // 'usage' can advance spend alone
    assert_eq!(history_events("claude"), 1);
    assert_eq!(history_events("codex"), 2);
    logs.check(week, true, 2.0);
    logs.append(3, week + 1, "\n");
    logs.check(week, true, 2.0);
    logs.check(week + 7 * 86400, true, 1.0); // next week's event was already read
    assert_eq!(history_events("claude"), 3);
    assert_eq!(history_events("codex"), 4);
}

#[test]
fn shorter_transcripts_resume_without_double_charging() {
    isolated(|home| {
        let logs = Logs::new(home);
        let week = logs.now + 3600;
        let session = b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"s1\"}}\n";
        fs::write(&logs.codex, session).unwrap();
        logs.append(1, logs.now, "\n");
        logs.append(2, logs.now, "\n");
        logs.check(week, true, 2.0);

        // Each file now contains just the last reading from the same session.
        fs::write(&logs.claude, b"").unwrap();
        fs::write(&logs.codex, session).unwrap();
        logs.append(2, logs.now, "\n");
        logs.check(week, true, 2.0);

        // The new reading ends at the original file size. A stale cursor misses it.
        logs.append(3, logs.now, "\n");
        logs.check(week, true, 3.0);
        assert_eq!(history_events("claude"), 3);
    });
}
