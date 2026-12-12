//! Recent transcript paths and sizes, shared by one provider's estimate and
//! weekly spend. Both caches have their own cursor and may be at different offsets.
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
    pub files: Vec<(PathBuf, u64)>,
    pub horizon: SystemTime,
}

impl Logs {
    pub fn recent(directory: [&str; 2], history: Duration) -> Self {
        let horizon = SystemTime::now() - history;
        let mut files = Vec::new();
        let mut dirs: Vec<_> = std::env::home_dir()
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
}

pub(crate) fn modified_since(path: &str, horizon: SystemTime) -> bool {
    Path::new(path)
        .metadata()
        .and_then(|m| m.modified())
        .is_ok_and(|m| m >= horizon)
}

/// Feeds the complete lines after `offset` to `each`, one at a time so a large
/// log is never held in memory whole, leaving a half-written last line for the
/// next scan. Returns the offset after the last complete line fed.
pub(crate) fn read_lines(path: &Path, offset: u64, mut each: impl FnMut(&str)) -> u64 {
    let Ok(mut file) = std::fs::File::open(path) else {
        return offset;
    };
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return offset;
    }
    let mut reader = std::io::BufReader::new(file);
    let mut pos = offset;
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(_) if line.last() == Some(&b'\n') => {
                pos += line.len() as u64;
                each(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']));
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
    fn transcript_keys_match_existing_cursors() {
        let home = Path::new(r"C:\Users\dom");
        for (dir, legacy) in [
            (CLAUDE_DIR, home.join(".claude").join("projects")),
            (CODEX_DIR, home.join(".codex").join("sessions")),
        ] {
            // The persisted keys are strings. Path equality ignores separator differences.
            let key = log_root(home, dir).join("session.jsonl");
            assert_eq!(key.as_os_str(), legacy.join("session.jsonl").as_os_str());
        }
    }
}
