// Adapter for revisions before the two consumers shared a transcript scan.
// Used only inside a temporary benchmark build.
use super::Logs;
use crate::{claude_estimate, codex_estimate};

impl Logs {
    pub(super) fn check(&self, week: i64, estimate: bool, count: f64) {
        if estimate {
            claude_estimate::fractions(&[("week", 20.0, week)], self.now, "Pro", "statusline")
                .unwrap();
            codex_estimate::fraction(20.0, week, "pro", self.now).unwrap();
        }
        assert_eq!(claude_estimate::week_spend(week), Some(count * 5.0));
        assert_eq!(codex_estimate::week_spend(week), Some(count * 4.0));
    }
}
