//! Exercise the real on-disk scanners without changing HOME for parallel tests.
use crate::{paths, timeutil::now_unix};
use resources::Samples;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod checks;
mod resources;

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
        self.append_range(n..=n, when, ending);
    }

    fn append_range(&self, range: std::ops::RangeInclusive<u64>, when: i64, ending: &str) {
        let ts = chrono::DateTime::from_timestamp(when, 0)
            .unwrap()
            .to_rfc3339();
        let mut files = [&self.claude, &self.codex].map(|path| {
            std::io::BufWriter::new(
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .unwrap(),
            )
        });
        for n in range {
            let claude = serde_json::json!({
                "timestamp": ts, "type": "assistant",
                "message": {"id": n.to_string(), "model": "opus", "usage": {"input_tokens": 1000000}}
            });
            let codex = serde_json::json!({
                "timestamp": ts, "type": "event_msg",
                "payload": {"type":"token_count","info":{"total_token_usage":{"input_tokens":n * 1000000}}}
            });
            write!(files[0], "{claude}{ending}").unwrap();
            write!(files[1], "{codex}{ending}").unwrap();
        }
        for mut file in files {
            file.flush().unwrap();
        }
    }

    // Check both consumers after sampling. A faster run must still discover
    // each recent file and reach the last complete line of the measured logs.
    fn check_cursors(&self, expected_files: usize) {
        let cache = paths::cache_dir().unwrap().join("usage-widget");
        for (provider, path) in [("claude", &self.claude), ("codex", &self.codex)] {
            for kind in ["estimate", "spend"] {
                let bytes = fs::read(cache.join(format!("{provider}-{kind}.json"))).unwrap();
                let state: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let scan = if kind == "spend" {
                    &state["scan"]
                } else {
                    &state
                };
                let files = scan["files"].as_object().unwrap();
                assert_eq!(files.len(), expected_files, "{provider} {kind}");
                assert!(files.contains_key(path.to_str().unwrap()));
                for (file, cursor) in files {
                    let offset = cursor.get("offset").unwrap_or(cursor);
                    assert_eq!(offset, fs::metadata(file).unwrap().len(), "{file:?}");
                }
            }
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

fn profile(home: &Path, recent: bool, growth: u64, name: &str) {
    let logs = Logs::new(home);
    let old = std::time::SystemTime::now() - Duration::from_secs(20 * 86400);
    for file in [&logs.claude, &logs.codex] {
        for d in 0..200 {
            let dir = file.parent().unwrap().join(d.to_string());
            fs::create_dir(&dir).unwrap();
            for i in 0..5 {
                let file = fs::File::create(dir.join(format!("{i}.jsonl"))).unwrap();
                if !recent {
                    file.set_modified(old).unwrap();
                }
            }
        }
    }
    logs.append(1, logs.now, "\n");
    let check = || logs.check(logs.now + 3600, true, 1.0);
    check();
    let mut count = 1;
    let mut samples = Samples::default();
    for _ in 0..21 {
        if growth > 0 {
            logs.append_range(count + 1..=count + growth, logs.now, "\n");
            count += growth;
        }
        samples.measure(|| logs.check(logs.now + 3600, true, count as f64));
    }
    samples.report(name);
    logs.check_cursors(if recent { 1001 } else { 1 });
}

#[test]
#[ignore = "run with the background resource checks"]
fn profile_logs() {
    isolated(|home| profile(home, false, 0, "warm"));
}

#[test]
#[ignore = "run with the background resource checks"]
fn profile_logs_growing() {
    isolated(|home| profile(home, false, 1000, "growing"));
}

#[test]
#[ignore = "run with the background resource checks"]
fn profile_logs_recent() {
    isolated(|home| profile(home, true, 0, "recent"));
}

#[test]
#[ignore = "run with the background resource checks"]
fn profile_logs_large() {
    isolated(|home| {
        let logs = Logs::new(home);
        // Each provider has 64 MiB of ordinary non-meter records.
        let line = format!(
            "{{\"type\":\"other\",\"content\":\"{}\"}}\n",
            "x".repeat(16_384 - 30)
        );
        assert_eq!(line.len(), 16_384);
        for path in [&logs.claude, &logs.codex] {
            let mut file = std::io::BufWriter::new(
                fs::File::create(path.with_file_name("extra.jsonl")).unwrap(),
            );
            for _ in 0..4096 {
                file.write_all(line.as_bytes()).unwrap();
            }
            file.flush().unwrap();
        }
        let mut samples = Samples::default();
        samples.measure(|| check_refresh(home));
        samples.report("large");
        logs.check_cursors(2);
    });
}

#[test]
#[ignore = "run with the background resource checks"]
fn profile_logs_populated() {
    isolated(|home| populated(home, false));
}

#[test]
#[ignore = "run with the background resource checks"]
fn profile_logs_duplicates() {
    isolated(|home| populated(home, true));
}

fn populated(home: &Path, duplicate: bool) {
    let logs = Logs::new(home);
    let week = logs.now + 3600;
    let cache = paths::cache_dir().unwrap().join("usage-widget");
    fs::create_dir_all(&cache).unwrap();
    // Stream the fixture so constructing it doesn't dominate peak memory.
    for kind in ["estimate", "spend"] {
        let path = cache.join(format!("claude-{kind}.json"));
        let mut file = std::io::BufWriter::new(fs::File::create(path).unwrap());
        if kind == "spend" {
            write!(file, r#"{{"window":{week},"dollars":0,"scan":"#).unwrap();
        }
        file.write_all(b"{\"seen\":{").unwrap();
        for i in 0..100_000 {
            if i > 0 {
                file.write_all(b",").unwrap();
            }
            write!(file, r#""msg_{i:024x}":{}"#, logs.now).unwrap();
        }
        file.write_all(if kind == "spend" { b"}}}" } else { b"}}" })
            .unwrap();
        file.flush().unwrap();
    }
    let replay = logs.claude.with_file_name("copied.jsonl");
    if duplicate {
        let ts = chrono::DateTime::from_timestamp(logs.now, 0)
            .unwrap()
            .to_rfc3339();
        let mut file = std::io::BufWriter::new(fs::File::create(&replay).unwrap());
        for i in 0..100_000 {
            writeln!(file, r#"{{"type":"assistant","timestamp":"{ts}","message":{{"id":"msg_{i:024x}","model":"opus","usage":{{"input_tokens":1000000}}}}}}"#).unwrap();
        }
        file.flush().unwrap();
    }
    logs.append(1, logs.now, "\n");
    let mut samples = Samples::default();
    for _ in 0..3 {
        samples.measure(|| logs.check(week, true, 1.0));
    }
    samples.report(if duplicate { "duplicates" } else { "populated" });
    assert_eq!(history_events("claude"), 1);
    // Read after reporting so validating a big cache cannot raise its measured peak.
    for kind in ["estimate", "spend"] {
        let bytes = fs::read(cache.join(format!("claude-{kind}.json"))).unwrap();
        let state: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let scan = if kind == "spend" {
            &state["scan"]
        } else {
            &state
        };
        assert_eq!(scan["seen"].as_object().unwrap().len(), 100_001);
        assert!(scan["seen"]["1"].is_number());
        if duplicate {
            assert_eq!(
                scan["files"][replay.to_str().unwrap()],
                replay.metadata().unwrap().len()
            );
        }
    }
}
