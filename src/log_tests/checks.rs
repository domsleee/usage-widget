//! Run the estimator and spend reader on the same fixture.
use super::Logs;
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
    super::isolated(super::check_refresh);
}
