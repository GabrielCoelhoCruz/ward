//! How long the asks you cleared today waited for you. The app stamps each wait with the local
//! calendar day and keeps the log in a file; this module has no clock and no I/O.

use serde_json::{Value, json};

use crate::Millis;

/// A local calendar day as `YYYYMMDD`, for example `20261205`.
pub type Day = u32;

/// Today's waits. A wait from a new day starts the log over.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaitLog {
    pub day: Day,
    pub waits: Vec<Millis>,
}

impl WaitLog {
    pub fn record(&mut self, day: Day, wait: Millis) {
        if self.day != day {
            self.day = day;
            self.waits.clear();
        }
        self.waits.push(wait);
    }

    /// The asks cleared on `day`. A log from another day counts none.
    pub fn count(&self, day: Day) -> usize {
        if self.day == day { self.waits.len() } else { 0 }
    }

    /// The median wait on `day`; with an even count, the mean of the two middle waits.
    pub fn median(&self, day: Day) -> Option<Millis> {
        if self.count(day) == 0 {
            return None;
        }
        let mut sorted = self.waits.clone();
        sorted.sort_unstable();
        let mid = sorted.len() / 2;
        Some(if sorted.len() % 2 == 1 { sorted[mid] } else { sorted[mid - 1].midpoint(sorted[mid]) })
    }

    pub fn to_json(&self) -> String {
        json!({ "day": self.day, "waits": self.waits }).to_string()
    }

    /// The log in `text`, or an empty one when the text is not a log.
    pub fn from_json(text: &str) -> WaitLog {
        let parse = || -> Option<WaitLog> {
            let v: Value = serde_json::from_str(text).ok()?;
            let day = Day::try_from(v.get("day")?.as_u64()?).ok()?;
            let waits = v.get("waits")?.as_array()?.iter().map(Value::as_u64).collect::<Option<Vec<_>>>()?;
            Some(WaitLog { day, waits })
        };
        parse().unwrap_or_default()
    }
}
