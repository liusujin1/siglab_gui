use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use serde_json::Value;
use vna_core::{Dataset, Error, Result};

/// The acquisition clock corresponding to the elapsed time axis of a recording.
#[derive(Clone, Copy, PartialEq)]
pub struct RecordingClock {
    first: DateTime<Utc>,
    origin_seconds: f64,
    end_seconds: f64,
}

impl RecordingClock {
    pub fn for_dataset(dataset: &Dataset) -> Option<Self> {
        let metadata = &dataset.metadata;
        metadata.get("recording_source")?;
        if metadata.contains_key("dasp_conversion") || !dataset.sample_rate.is_finite() || dataset.sample_rate <= 0. {
            return None;
        }
        let total = metadata.get("total_samples")?.as_u64()?.checked_sub(1)?;
        let cached = metadata.get("recording_sample_start").and_then(Value::as_u64).unwrap_or(0);
        let absolute = metadata.get("recording_source_sample_start").and_then(Value::as_u64).unwrap_or(cached);
        let origin_seconds = absolute.checked_sub(cached)? as f64 / dataset.sample_rate;
        let ns = metadata.get("recording_start_unix_ns").and_then(Value::as_u64).filter(|ns| *ns > 0)
            .or_else(|| {
                let ns = metadata.get("sample_unix_ns")?.as_array()?.first()?.as_u64()?.checked_sub(
                    (cached as f64 * 1e9 / dataset.sample_rate).round() as u64)?;
                (ns > 0).then_some(ns)
            })?;
        let first = DateTime::from_timestamp((ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as u32)?;
        Some(Self { first, origin_seconds, end_seconds: origin_seconds + total as f64 / dataset.sample_rate })
    }

    pub fn covering(self, other: Self) -> Self {
        let mut clock = if self.origin_seconds <= other.origin_seconds { self } else { other };
        clock.end_seconds = self.end_seconds.max(other.end_seconds);
        clock
    }

    fn local_at(self, seconds: f64) -> Option<DateTime<Local>> {
        let offset = (seconds - self.origin_seconds) * 1e9;
        if !offset.is_finite() || offset.abs() >= i64::MAX as f64 {
            return None;
        }
        let time = self.first.checked_add_signed(chrono::Duration::nanoseconds(offset.round() as i64))?;
        Some(time.with_timezone(&Local))
    }

    pub fn format(self, seconds: f64) -> Option<String> {
        let time = self.local_at(seconds)?;
        let pattern = if time.date_naive() == self.first.with_timezone(&Local).date_naive() {
            "%H:%M:%S%.f"
        } else {
            "%Y-%m-%d %H:%M:%S%.f"
        };
        Some(time.format(pattern).to_string())
    }

    pub fn extent_label(self) -> Option<String> {
        let first = self.first.with_timezone(&Local);
        let last = self.local_at(self.end_seconds)?;
        Some(format!("采集时间 {} 至 {}", first.format("%Y-%m-%d %H:%M:%S%.3f"),
            last.format("%Y-%m-%d %H:%M:%S%.3f")))
    }

    pub fn elapsed_window(self, [start, end]: [&str; 2]) -> Result<[Option<f64>; 2]> {
        let first = self.first.with_timezone(&Local);
        let first_day = first.date_naive();
        let last_day = self.local_at(self.end_seconds).map_or(first_day, |time| time.date_naive());
        let parse = |text: &str, day: NaiveDate, earliest: Option<DateTime<Local>>| -> Result<Option<f64>> {
            let text = text.trim();
            if text.is_empty() { return Ok(None); }
            if !text.contains(':') {
                return text.parse::<f64>().ok().filter(|value| value.is_finite()).map(Some)
                    .ok_or_else(invalid_clock);
            }
            let local = if let Ok(time) = NaiveTime::parse_from_str(text, "%H:%M:%S%.f") {
                let mut local = day.and_time(time);
                if day < last_day && earliest.is_some_and(|earliest| local < earliest.naive_local()) {
                    local = day.succ_opt().ok_or_else(invalid_clock)?.and_time(time);
                }
                local
            } else {
                NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f").map_err(|_| invalid_clock())?
            };
            let time = Local.from_local_datetime(&local).single().ok_or_else(|| {
                Error::Invalid("该采集时间在本机时区不存在或对应两个时刻".into())
            })?;
            let offset = (time.with_timezone(&Utc) - self.first).num_nanoseconds()
                .ok_or_else(invalid_clock)? as f64 / 1e9;
            Ok(Some(self.origin_seconds + offset))
        };
        let start = parse(start, first_day, Some(first))?;
        let start_time = start.and_then(|seconds| self.local_at(seconds)).unwrap_or(first);
        let end = parse(end, start_time.date_naive(), Some(start_time))?;
        if matches!([start, end], [Some(start), Some(end)] if start > end) {
            return Err(Error::Invalid("结束时间必须晚于起始时间。跨日时可在时间前填写日期".into()));
        }
        Ok([start, end])
    }
}

fn invalid_clock() -> Error {
    Error::Invalid("请输入采集时间 HH:MM:SS（可带小数秒），跨日可输入 YYYY-MM-DD HH:MM:SS".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_clock_resolves_midnight_and_allows_an_explicit_date_on_a_later_day() {
        let first = Local.with_ymd_and_hms(2026, 12, 1, 23, 58, 0).single().unwrap();
        let clock = RecordingClock {
            first: first.with_timezone(&Utc), origin_seconds: 1024., end_seconds: 1024. + 48. * 3600.,
        };
        assert_eq!(clock.elapsed_window(["23:59:59.25", "00:00:01"]).unwrap(),
            [Some(1143.25), Some(1145.)]);
        assert_eq!(clock.elapsed_window(["00:00:01", ""]).unwrap(), [Some(1145.), None]);
        assert_eq!(clock.elapsed_window(["", "00:00:01"]).unwrap(), [None, Some(1145.)]);
        assert_eq!(clock.elapsed_window(["2026-12-03 00:00:01", ""]).unwrap(), [Some(87_545.), None]);
        assert_eq!(clock.format(1145.).as_deref(), Some("2026-12-02 00:00:01"));
        assert!(clock.elapsed_window(["25:15:00", ""]).is_err());
    }
}
