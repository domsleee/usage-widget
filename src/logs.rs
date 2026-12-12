//! Recent transcript paths and sizes, shared by one provider's estimate and
//! weekly spend. Both caches have their own cursor and may be at different offsets.
use std::collections::HashMap;
use std::io::{BufRead, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const CLAUDE_DIR: [&str; 2] = [".claude", "projects"];
pub const CODEX_DIR: [&str; 2] = [".codex", "sessions"];

fn log_root(home: &Path, [provider, folder]: [&str; 2]) -> PathBuf {
    // Stored offsets use native separators, including between these components.
    home.join(provider).join(folder)
}

pub struct Logs {
    files: Vec<(PathBuf, u64)>,
    pub horizon: SystemTime,
}

impl Logs {
    pub fn recent(directory: [&str; 2], history: Duration) -> Self {
        let horizon = SystemTime::now() - history;
        let mut files = Vec::new();
        let mut dirs: Vec<_> = crate::paths::home_dir()
            .map(|h| log_root(&h, directory))
            .into_iter()
            .collect();
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                // Use directory-entry information for directories, and fetch
                // size and modification time together only for candidate logs.
                if entry.file_type().map_or_else(
                    |_| path.is_dir(),
                    |t| t.is_dir() || (t.is_symlink() && path.is_dir()),
                ) {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "jsonl")
                    && let Ok(meta) = path.metadata()
                    && meta.modified().is_ok_and(|m| m >= horizon)
                {
                    files.push((path, meta.len()));
                }
            }
        }
        Self { files, horizon }
    }

    /// Reuse the saved keys and the modification times checked during discovery.
    /// Only look up a file again if it was missing from the directory walk.
    pub fn scan<C: Default>(
        &self,
        cursors: &mut HashMap<String, C>,
        mut visit: impl FnMut(&Path, u64, &mut C),
    ) {
        let mut previous = std::mem::take(cursors);
        cursors.reserve(self.files.len());
        for (path, size) in &self.files {
            let key = path.to_string_lossy();
            let (key, cursor) = previous
                .remove_entry(key.as_ref())
                .unwrap_or_else(|| (key.into_owned(), C::default()));
            visit(path, *size, cursors.entry(key).or_insert(cursor));
        }
        // Preserve offsets if a directory was temporarily unreadable.
        for (key, cursor) in previous {
            if std::fs::metadata(&key)
                .and_then(|m| m.modified())
                .is_ok_and(|m| m >= self.horizon)
            {
                cursors.insert(key, cursor);
            }
        }
    }
}

/// Feeds matching complete lines after `offset` to `each`, one at a time so a large
/// log is never held in memory whole, leaving a half-written last line for the
/// next scan. Returns the offset after the last complete line fed.
pub(crate) fn read_lines(
    path: &Path,
    offset: u64,
    matches: impl Fn(&[u8]) -> bool,
    mut each: impl FnMut(&str),
) -> u64 {
    let Ok(mut file) = std::fs::File::open(path) else {
        return offset;
    };
    if offset != 0 && file.seek(SeekFrom::Start(offset)).is_err() {
        return offset;
    }
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut pos = offset;
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(_) if line.last() == Some(&b'\n') => {
                pos += line.len() as u64;
                // Most records are unrelated to usage. Only decode candidates.
                if matches(&line) {
                    each(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']));
                }
            }
            // End of file, a half-written line, or a read error: stop here.
            _ => return pos,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_reuses_inventory_and_rechecks_only_missing_paths() {
        // No real file backs this entry. A second metadata lookup would lose it.
        let found = "found.jsonl".to_owned();
        let missed = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let missing = format!("{missed}/removed.jsonl");
        let mut cursors = HashMap::from([(found.clone(), 3), (missed.clone(), 4), (missing, 5)]);
        let logs = Logs {
            files: vec![(PathBuf::from(&found), 6)],
            horizon: SystemTime::UNIX_EPOCH,
        };
        logs.scan(&mut cursors, |_, size, offset| {
            assert_eq!(*offset, 3);
            *offset = size;
        });
        assert_eq!(cursors, HashMap::from([(found, 6), (missed, 4)]));
    }

    #[cfg(windows)]
    #[test]
    fn transcript_keys_match_existing_cursors() {
        let home = Path::new(r"C:\Users\dom");
        for (dir, legacy) in [
            (CLAUDE_DIR, r"C:\Users\dom\.claude\projects\session.jsonl"),
            (CODEX_DIR, r"C:\Users\dom\.codex\sessions\session.jsonl"),
        ] {
            // Persisted keys are strings. Path equality ignores separator differences.
            let key = log_root(home, dir).join("session.jsonl");
            assert_eq!(key.to_str(), Some(legacy));
        }
    }
}
