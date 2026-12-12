//! Exercise the real on-disk scanners without changing HOME for parallel tests.
use crate::{claude_estimate, codex_estimate, paths, timeutil::now_unix};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn isolated(run: impl FnOnce(&Path)) {
    if let Some(dir) = std::env::var_os("WIDGET_TEST_HOME") {
        let dir = PathBuf::from(dir);
        assert_eq!(std::env::home_dir().unwrap(), dir);
        return run(&dir);
    }
    let thread = std::thread::current();
    let name = thread.name().unwrap();
    let root = std::env::temp_dir().join(format!("widget-{name}-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    // The subprocess owns HOME and the cache. No login, network or widget window.
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--include-ignored", "--nocapture"])
        .env("HOME", &root)
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("WIDGET_TEST_HOME", &root)
        .status();
    let ran = root.join(".claude/projects").exists();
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

fn profile(home: &Path) {
    let logs = Logs::new(home);
    let old = std::time::SystemTime::now() - Duration::from_secs(20 * 86400);
    for file in [&logs.claude, &logs.codex] {
        for d in 0..200 {
            let dir = file.parent().unwrap().join(d.to_string());
            fs::create_dir(&dir).unwrap();
            for i in 0..5 {
                fs::File::create(dir.join(format!("{i}.jsonl")))
                    .unwrap()
                    .set_modified(old)
                    .unwrap();
            }
        }
    }
    logs.append(1, logs.now, "\n");
    let check = || logs.check(logs.now + 3600, true, 1.0);
    check();
    let mut times: Vec<_> = (0..21)
        .map(|_| {
            let started = Instant::now();
            check();
            started.elapsed()
        })
        .collect();
    times.sort();
    println!(
        "21 warm refreshes, median {:?}, range {:?} to {:?}",
        times[10], times[0], times[20]
    );
}

#[test]
fn independent_caches() {
    isolated(check_refresh);
}

#[test]
#[ignore = "run with cargo test --release profile_logs -- --ignored --nocapture"]
fn profile_logs() {
    isolated(profile);
}
