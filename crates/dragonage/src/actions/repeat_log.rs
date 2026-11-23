//! A limiter for log lines that repeat (pass 299): the same failed walk, issued again and again, wrote 138 MB of
//! `[walk-fail]` blocks in one run and filled the disk. The first occurrence of a line is written, then the 2nd, 4th,
//! 8th and so on, with the count, so a run that fails a million times writes about twenty lines.

use crate::det::HashMap;

/// Counts the occurrences of each line key.
#[derive(Debug, Default)]
pub struct RepeatLimiter {
    counts: HashMap<String, u64>,
}

/// How many distinct keys are remembered before the table starts over (a run that never repeats cannot grow it
/// without bound).
const MAX_KEYS: usize = 4096;

impl RepeatLimiter {
    /// Count one occurrence of `key`. `Some(n)` when it is to be written, `n` being the occurrence number (1, 2, 4, 8,
    /// ...); `None` for the ones in between.
    pub fn should_log(&mut self, key: &str) -> Option<u64> {
        if self.counts.len() >= MAX_KEYS && !self.counts.contains_key(key) {
            self.counts.clear();
        }
        let n = self.counts.entry(key.to_owned()).or_insert(0);
        *n += 1;
        n.is_power_of_two().then_some(*n)
    }

    /// The text that goes at the end of a line written at occurrence `times`: empty for the first.
    pub fn suffix(times: u64) -> String {
        if times > 1 {
            format!(" [same failure, time {times}]")
        } else {
            String::new()
        }
    }
}

thread_local! {
    static ROUTE_LOG: std::cell::RefCell<RepeatLimiter> = std::cell::RefCell::new(RepeatLimiter::default());
}

/// [`RepeatLimiter::should_log`] on a table of the thread, for the log lines of code that has no world (the
/// planner's `[route]` dumps).
pub fn should_log_route(key: &str) -> Option<u64> {
    ROUTE_LOG.with(|table| table.borrow_mut().should_log(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failure repeated a million times is written at the powers of two only; another key counts on its own.
    #[test]
    fn a_repeated_line_is_written_at_the_powers_of_two() {
        let mut limiter = RepeatLimiter::default();
        let written: Vec<u64> = (0..1_000_000)
            .filter_map(|_| limiter.should_log("dog at 1,2"))
            .collect();
        assert_eq!(written.len(), 20, "{written:?}");
        assert_eq!(&written[..4], &[1, 2, 4, 8]);
        assert_eq!(limiter.should_log("hero at 3,4"), Some(1));
        assert_eq!(RepeatLimiter::suffix(1), "");
        assert!(RepeatLimiter::suffix(8).contains("time 8"));
    }

    /// The table does not grow without bound on a run whose lines never repeat.
    #[test]
    fn the_table_starts_over_at_its_limit() {
        let mut limiter = RepeatLimiter::default();
        for i in 0..3 * MAX_KEYS {
            assert_eq!(limiter.should_log(&format!("line {i}")), Some(1));
        }
        assert!(limiter.counts.len() <= MAX_KEYS);
    }
}
