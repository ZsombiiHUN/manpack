// SPDX-License-Identifier: MPL-2.0
//! What the server says to whoever runs it

use manpack_proto::unix_time;
use std::sync::{Mutex, OnceLock, PoisonError};

type Writer = Box<dyn FnMut(&str) + Send>;

static WRITER: OnceLock<Mutex<Writer>> = OnceLock::new();

/// From now on, everything goes there with the time in front, instead of to the console. Only the first call counts.
pub fn log_to(writer: impl FnMut(&str) + Send + 'static) {
    let _ = WRITER.set(Mutex::new(Box::new(writer)));
}

pub fn log(text: impl AsRef<str>) {
    let text = text.as_ref();
    match WRITER.get() {
        Some(writer) => {
            let line = format!("{} {text}", date(unix_time()));
            writer.lock().unwrap_or_else(PoisonError::into_inner)(&line);
        }
        None => println!("{text}"),
    }
}

/// As in RFC 3339, in UTC
fn date(time: u64) -> String {
    let (days, seconds) = (time / 86_400, time % 86_400);
    // Counted from 1 March of the year 0, so that a leap day is the last day of a year
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        for (time, text) in [
            (0, "1970-01-01T00:00:00Z"),
            (951_782_400, "2000-02-29T00:00:00Z"),
            (1_709_251_199, "2024-02-29T23:59:59Z"),
            (1_798_113_600, "2026-12-24T12:00:00Z"),
            (4_107_542_400, "2100-03-01T00:00:00Z"),
        ] {
            assert_eq!(date(time), text);
        }
    }
}
