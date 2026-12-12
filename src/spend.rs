//! What this computer's CLI use in the current weekly window would have cost at
//! API prices. Kept apart from the percent estimators, with its own place in the
//! logs, so it works whether or not they are switched on.

use serde::{Deserialize, Serialize, de::DeserializeOwned};

const WEEK_SECS: i64 = 7 * 86_400;
/// Reset times wobble by a second between readings; windows are days apart.
const SAME_WINDOW_SECS: i64 = 3600;

/// Local estimates and the independent cost shown in the weekly tooltip.
pub struct LocalUsage<T> {
    pub estimate: T,
    pub api_spend: Option<f64>,
}

/// The running total for one weekly window, with `scan`: where the provider's
/// log reader stopped.
#[derive(Default, Serialize, Deserialize)]
#[serde(default, bound(deserialize = "S: Default + DeserializeOwned"))]
pub struct WeekSpend<S> {
    /// The window being totalled, by its reset time.
    window: i64,
    dollars: f64,
    scan: S,
}

impl<S: Default + Serialize + DeserializeOwned + PartialEq> WeekSpend<S> {
    /// Read the logs once when both consumers start at the same position.
    /// Compare *after* handling rollover. A CLI refresh, toggling estimates,
    /// or a failed cache write can leave either consumer ahead of the other.
    pub fn read<E>(
        file: &str,
        window: Option<i64>,
        mut estimate: Option<&mut S>,
        scan: impl Fn(&mut S) -> Vec<E>,
        price: impl Fn(&E) -> Option<(i64, f64)>,
    ) -> (Vec<E>, Option<f64>) {
        let Some((window, cache)) = window.zip(crate::paths::cache_dir()) else {
            return (estimate.map(scan).unwrap_or_default(), None);
        };
        let path = cache.join("usage-widget").join(file);
        let mut state: Self = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let shared = state.advance(window, estimate.as_deref_mut(), &scan, price);
        if let Ok(bytes) = serde_json::to_vec(&state) {
            let _ = crate::paths::write_atomic(&path, &bytes);
        }
        let events = match (estimate, shared) {
            (Some(cursor), Some(events)) => {
                *cursor = state.scan;
                events
            }
            (Some(cursor), None) => {
                drop(state.scan);
                scan(cursor)
            }
            (None, _) => Vec::new(),
        };
        (events, Some(state.dollars))
    }

    /// Price events in log order. Only return them to the estimator if its
    /// cursor and deduplication state describe exactly the same starting point.
    fn advance<E>(
        &mut self,
        window: i64,
        estimate: Option<&mut S>,
        scan: impl FnOnce(&mut S) -> Vec<E>,
        price: impl Fn(&E) -> Option<(i64, f64)>,
    ) -> Option<Vec<E>> {
        if window < self.window - SAME_WINDOW_SECS {
            return None; // a late reading from an earlier window
        }
        if window - self.window >= SAME_WINDOW_SECS {
            // A new week: forget where the reader stopped, so the logs are read
            // again from the start and use already in this window is counted.
            *self = Self {
                window,
                ..Self::default()
            };
        }
        let aligned = estimate.is_some_and(|cursor| {
            if *cursor != self.scan {
                return false;
            }
            // Free the duplicate maps before reading events and writing the cache.
            // The caller moves the updated scanner back to the estimator.
            *cursor = S::default();
            true
        });
        let events = scan(&mut self.scan);
        self.dollars += events
            .iter()
            .filter_map(price)
            .filter(|(ts, _)| (window - WEEK_SECS..window).contains(ts))
            .map(|(_, dollars)| dollars)
            .sum::<f64>();
        aligned.then_some(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEEK: i64 = 1_789_462_965;

    #[test]
    fn releases_duplicate_checkpoint_before_scanning() {
        #[derive(Default, PartialEq, Serialize, Deserialize)]
        struct Checkpoint {
            #[serde(skip)]
            allocation: std::rc::Rc<()>,
        }
        let mut estimate = Checkpoint::default();
        let allocation = std::rc::Rc::downgrade(&estimate.allocation);
        WeekSpend::<Checkpoint>::default().advance(
            WEEK,
            Some(&mut estimate),
            |_| {
                assert!(allocation.upgrade().is_none());
                Vec::<()>::new()
            },
            |_| None,
        );
    }

    #[test]
    fn totals_one_window_and_starts_over_in_the_next() {
        let mut spend = WeekSpend::<u32>::default();
        let price = |entry: &(i64, f64)| Some(*entry);
        let batch = spend.advance(
            WEEK,
            Some(&mut 0),
            |cursor| {
                *cursor += 1;
                vec![(WEEK - WEEK_SECS - 1, 50.0), (WEEK - 3600, 1.25)]
            },
            price,
        );
        assert_eq!(spend.dollars, 1.25);
        assert_eq!(batch.unwrap().len(), 2); // estimator still sees older events

        // The reset time wobbles. Keep the week but do not share mismatched cursors.
        assert!(
            spend
                .advance(WEEK + 1, Some(&mut 0), |_| vec![(WEEK - 60, 0.5)], price)
                .is_none()
        );
        assert_eq!(spend.dollars, 1.75);
        // A stale reading from last week changes nothing and reads nothing.
        assert!(
            spend
                .advance(WEEK - WEEK_SECS, Some(&mut 1), |_| unreachable!(), price)
                .is_none()
        );
        assert_eq!(spend.dollars, 1.75);
        assert_eq!(spend.scan, 1);

        let next = WEEK + WEEK_SECS;
        let batch = spend.advance(
            next,
            Some(&mut 1),
            |cursor| {
                assert_eq!(*cursor, 0, "the reader starts over");
                vec![(WEEK - 60, 0.5), (WEEK + 60, 2.0)]
            },
            price,
        );
        assert!(batch.is_none(), "rollover moved spend behind the estimate");
        assert_eq!(spend.dollars, 2.0);
    }
}
