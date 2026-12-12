//! Exercise the real on-disk scanners without changing HOME for parallel tests.
use crate::{claude_estimate, codex_estimate, paths, timeutil::now_unix};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn isolated(run: impl FnOnce(&Path)) {
    let thread = std::thread::current();
    let name = thread.name().unwrap();
    let parent = std::env::var("WIDGET_TEST_PARENT")
        .ok()
        .map(|s| s.parse::<u32>().unwrap());
    let owner = parent.unwrap_or_else(std::process::id);
    let root = std::env::temp_dir().join(format!("widget-{name}-{owner}"));
    let marker = root.join("pending");
    if parent.is_some() {
        assert_eq!(std::env::home_dir().unwrap(), root);
        assert_eq!(fs::read_to_string(&marker).unwrap(), name);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        // The fresh home has no subdirectories or symlinks. Reject any cache
        // or history path that could escape it before creating the first file.
        for dir in [paths::cache_dir(), paths::data_local_dir()] {
            let dir = dir.unwrap();
            let relative = dir.strip_prefix(&root).unwrap();
            assert!(
                relative
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
            );
        }
        run(&root);
        fs::remove_file(marker).unwrap();
        return;
    }
    fs::create_dir(&root).unwrap();
    fs::write(&marker, name).unwrap();
    // The subprocess owns HOME and the cache. No login, network or widget window.
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--include-ignored", "--nocapture"])
        .env("HOME", &root)
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("WIDGET_TEST_PARENT", owner.to_string())
        .status();
    let ran = !marker.exists();
    fs::remove_dir_all(&root).unwrap();
    assert!(result.unwrap().success() && ran);
}

struct Logs {
    claude: PathBuf,
    codex: PathBuf,
    now: i64,
}

impl Logs {
    fn new(home: &Path) -> Self {
        let claude = home.join(".claude/projects/test/agent.jsonl");
        let codex = home.join(".codex/sessions/2026/01/session.jsonl");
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

    // Each response costs $5 for Claude and $4 for Codex.
    fn check(&self, week: i64, estimate: bool, count: f64) {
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

fn profile(home: &Path, recent: bool) {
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
    for growth in [0, 1000] {
        if recent && growth != 0 {
            break;
        }
        let mut times = Vec::new();
        for _ in 0..21 {
            for _ in 0..growth {
                count += 1;
                logs.append(count, logs.now, "\n");
            }
            let started = Instant::now();
            logs.check(logs.now + 3600, true, count as f64);
            times.push(started.elapsed());
        }
        times.sort();
        println!(
            "21 refreshes, {} recent files, {growth} new responses per provider, median {:?}, range {:?} to {:?}",
            if recent { 2002 } else { 2 },
            times[10],
            times[0],
            times[20]
        );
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
        assert_eq!(fs::read_dir(home).unwrap().count(), 2); // marker and original file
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
#[ignore = "run with cargo test --release profile_logs -- --ignored --nocapture"]
fn profile_logs() {
    isolated(|home| profile(home, false));
}

#[test]
#[ignore = "run with cargo test --release profile_logs -- --ignored --nocapture"]
fn profile_logs_recent() {
    isolated(|home| profile(home, true));
}

#[test]
#[ignore = "run with cargo test --release profile_logs -- --ignored --nocapture"]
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
        let started = Instant::now();
        check_refresh(home);
        println!(
            "128 MiB including first read, updates and rollover in {:?}",
            started.elapsed()
        );
    });
}

#[test]
#[ignore = "run with cargo test --release profile_logs -- --ignored --nocapture"]
fn profile_logs_populated() {
    isolated(|home| {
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
        logs.append(1, logs.now, "\n");
        let start = Instant::now();
        logs.check(week, true, 1.0);
        let first = start.elapsed();
        let start = Instant::now();
        logs.check(week, true, 1.0);
        let idle = start.elapsed();
        assert_eq!(history_events("claude"), 1);
        for kind in ["estimate", "spend"] {
            assert!(
                cache
                    .join(format!("claude-{kind}.json"))
                    .metadata()
                    .unwrap()
                    .len()
                    > 4_000_000
            );
        }
        println!("100,000 saved response IDs, one new response {first:?}, unchanged {idle:?}");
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
