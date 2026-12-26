//! Open level meters, kept only while someone looks at them.

use std::time::{Duration, Instant};

use crate::backend::Meter;
use crate::devices::same_id;
use crate::error::Result;

/// How many meters stay open: every device an app plays on and those asked for one by one. The one unused for longest is
/// closed for a new one.
const MOST_METERS: usize = 80;
/// A device that refuses a meter is asked again after this long, not on every frame.
const RETRY: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct Meters {
    /// Least recently used first.
    open: Vec<Entry>,
}

struct Entry {
    id: String,
    /// The open meter, or when opening it failed.
    meter: std::result::Result<Box<dyn Meter>, Instant>,
}

impl Meters {
    /// The device's current peak, opening its meter first when needed. `None` when it can't be measured.
    pub fn peak(&mut self, id: &str, now: Instant, open: impl FnOnce(&str) -> Result<Box<dyn Meter>>) -> Option<f32> {
        let mut entry = match self.open.iter().position(|entry| same_id(&entry.id, id)) {
            Some(index) => self.open.remove(index),
            None => {
                if self.open.len() >= MOST_METERS {
                    self.open.remove(0);
                }
                Entry { id: id.to_owned(), meter: open(id).map_err(|_| now) }
            }
        };
        let peak = match &mut entry.meter {
            Ok(meter) => match meter.peak() {
                Ok(peak) if peak.is_finite() => Some(peak.clamp(0.0, 1.0)),
                Ok(_) => None,
                Err(_) => {
                    entry.meter = Err(now);
                    None
                }
            },
            // Forgetting the failure lets the next frame try again.
            Err(failed) if now.duration_since(*failed) >= RETRY => return None,
            Err(_) => None,
        };
        self.open.push(entry);
        peak
    }

    pub fn close(&mut self, id: &str) {
        self.open.retain(|entry| !same_id(&entry.id, id));
    }

    /// Closes meters nobody looked at this time round.
    pub fn keep(&mut self, wanted: impl Fn(&str) -> bool) {
        self.open.retain(|entry| wanted(&entry.id));
    }

    #[cfg(test)]
    pub fn ids(&self) -> Vec<&str> {
        self.open.iter().map(|entry| entry.id.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::error::Error;

    struct Fixed(Result<f32>);

    impl Meter for Fixed {
        fn peak(&mut self) -> Result<f32> {
            self.0.clone()
        }
    }

    #[test]
    fn meters_are_reused_and_the_least_used_one_goes_first() {
        let mut meters = Meters::default();
        let opened = Cell::new(0);
        let now = Instant::now();
        let open = |_: &str| -> Result<Box<dyn Meter>> {
            opened.set(opened.get() + 1);
            Ok(Box::new(Fixed(Ok(0.5))))
        };
        for id in 0..MOST_METERS {
            assert_eq!(meters.peak(&id.to_string(), now, open), Some(0.5));
        }
        meters.peak("0", now, open);
        assert_eq!(opened.get(), MOST_METERS, "a second look reuses the open meter");
        meters.peak("new", now, open);
        assert_eq!(meters.ids().len(), MOST_METERS);
        assert!(!meters.ids().contains(&"1") && meters.ids().contains(&"0"));
        meters.close("NEW");
        meters.keep(|id| id == "0");
        assert_eq!(meters.ids(), ["0"]);
    }

    #[test]
    fn a_device_that_refuses_is_asked_again_a_second_later() {
        let mut meters = Meters::default();
        let opened = Cell::new(0);
        let open = |_: &str| -> Result<Box<dyn Meter>> {
            opened.set(opened.get() + 1);
            Err(Error::new("no"))
        };
        let start = Instant::now();
        for frame in 0..10 {
            assert_eq!(meters.peak("a", start + Duration::from_millis(frame * 50), open), None);
        }
        assert_eq!(opened.get(), 1);
        meters.peak("a", start + Duration::from_millis(1100), open);
        meters.peak("a", start + Duration::from_millis(1200), open);
        assert_eq!(opened.get(), 2);
    }

    #[test]
    fn a_peak_is_always_between_zero_and_one() {
        let now = Instant::now();
        let mut meters = Meters::default();
        assert_eq!(meters.peak("loud", now, |_| Ok(Box::new(Fixed(Ok(1.7))))), Some(1.0));
        assert_eq!(meters.peak("odd", now, |_| Ok(Box::new(Fixed(Ok(f32::NAN))))), None);
        assert_eq!(meters.peak("gone", now, |_| Ok(Box::new(Fixed(Err(Error::new("gone")))))), None);
        assert_eq!(meters.peak("gone", now, |_| panic!("asked again at once")), None);
    }
}
