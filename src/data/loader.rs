use chrono::{DateTime, Datelike, Timelike, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use chrono_tz::America::New_York;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use tracing::info;

use crate::types::Candle;

/// Ingests 1-minute OHLCV bars from a CSV file and aggregates them into higher timeframes.
///
/// The loader is not tied to any instrument, contract or date range. It accepts the common
/// export layouts (MetaTrader, TradingView, NinjaTrader, generic broker exports):
/// - separators: comma, tab or semicolon;
/// - an optional header row; when present, columns are found by name (`time`/`date`/`datetime`/
///   `timestamp`, `open`, `high`, `low`, `close`, `volume`), including split `date` + `time` columns;
///   without a header the layout is `datetime, open, high, low, close[, volume]`;
/// - timestamps as Unix seconds or milliseconds, RFC 3339 / ISO 8601 with an offset
///   (`2024-03-01T09:30:00-05:00`, `...Z`), or naive date-times in several formats.
///   Naive date-times are read in the `naive_tz` time zone (see [`MarketDataLoader::load`]).
pub struct MarketDataLoader {
    pub candles_1m: Vec<Candle>,
}

/// Column positions for one CSV layout.
#[derive(Debug, Clone, Copy)]
struct Columns {
    time: usize,
    /// Separate time-of-day column when date and time are split (e.g. `Date,Time,Open,...`).
    time_of_day: Option<usize>,
    open: usize,
    high: usize,
    low: usize,
    close: usize,
    volume: Option<usize>,
}

const NAIVE_FORMATS: &[&str] = &[
    "%Y.%m.%d %H:%M:%S",
    "%Y.%m.%d %H:%M",
    "%Y-%m-%d %H:%M:%S",
    "%Y-%m-%d %H:%M",
    "%Y-%m-%dT%H:%M:%S",
    "%Y-%m-%dT%H:%M",
    "%Y/%m/%d %H:%M:%S",
    "%Y/%m/%d %H:%M",
    "%m/%d/%Y %H:%M:%S",
    "%m/%d/%Y %H:%M",
    "%Y%m%d %H%M%S",
    "%Y%m%d %H:%M:%S",
];

fn split_line(line: &str) -> Vec<&str> {
    let sep = if line.contains('\t') {
        '\t'
    } else if line.contains(';') {
        ';'
    } else {
        ','
    };
    line.split(sep).map(|p| p.trim().trim_matches('"')).collect()
}

/// Parses one timestamp into Unix seconds. Naive values are interpreted in `naive_tz`.
pub fn parse_timestamp(raw: &str, naive_tz: Tz) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.bytes().all(|b| b.is_ascii_digit()) && s.len() >= 9 {
        let n: i64 = s.parse().ok()?;
        // 13-digit values are milliseconds.
        return Some(if n > 100_000_000_000 { n / 1000 } else { n });
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp());
    }
    for fmt in ["%Y-%m-%d %H:%M:%S%:z", "%Y-%m-%d %H:%M:%S%z", "%Y-%m-%dT%H:%M:%S%z"] {
        if let Ok(dt) = DateTime::parse_from_str(s, fmt) {
            return Some(dt.timestamp());
        }
    }
    let naive = s.strip_suffix(" UTC").unwrap_or(s);
    let ndt = NAIVE_FORMATS
        .iter()
        .find_map(|fmt| NaiveDateTime::parse_from_str(naive, fmt).ok())?;
    // An ambiguous local time (DST fall-back hour) resolves to the earlier instant.
    naive_tz.from_local_datetime(&ndt).earliest().map(|dt| dt.timestamp())
}

fn detect_columns(header: &[&str]) -> Option<Columns> {
    let find = |names: &[&str]| {
        header.iter().position(|h| {
            let h = h.to_ascii_lowercase();
            let h = h.trim_start_matches('<').trim_end_matches('>');
            // Also allow a time-zone or unit note after the name: "timestamp ET", "time (UTC)".
            let first = h.split(|c: char| c == ' ' || c == '(').next().unwrap_or("").trim();
            names.iter().any(|n| h == *n || first == *n)
        })
    };
    let open = find(&["open", "o"])?;
    let high = find(&["high", "h"])?;
    let low = find(&["low", "l"])?;
    let close = find(&["close", "c", "last"])?;
    let volume = find(&["volume", "vol", "v", "tickvolume", "tick_volume"]);
    let datetime = find(&["datetime", "date_time", "timestamp", "ts", "gmt time", "local time"]);
    let date = find(&["date", "day"]);
    let tod = find(&["time"]);
    let (time, time_of_day) = match (datetime, date, tod) {
        (Some(dt), _, _) => (dt, None),
        (None, Some(d), Some(t)) => (d, Some(t)),
        (None, Some(d), None) => (d, None),
        (None, None, Some(t)) => (t, None),
        (None, None, None) => return None,
    };
    Some(Columns { time, time_of_day, open, high, low, close, volume })
}

impl MarketDataLoader {
    /// Loads a CSV whose naive timestamps are UTC (the bundled `data/` file is UTC).
    pub fn load_from_csv<P: AsRef<Path>>(path: P) -> Result<Self, String> {
        Self::load(path, chrono_tz::UTC)
    }

    /// Loads 1-minute bars from `path`. Timestamps without an explicit offset are read in
    /// `naive_tz` (e.g. `America/New_York` for exchange-local exports, `UTC` otherwise).
    /// Bars are sorted and duplicate timestamps keep the last occurrence.
    pub fn load<P: AsRef<Path>>(path: P, naive_tz: Tz) -> Result<Self, String> {
        let file = File::open(&path).map_err(|e| format!("Failed to open CSV at {:?}: {}", path.as_ref(), e))?;
        let candles_1m = Self::parse_reader(BufReader::new(file), naive_tz)?;
        info!("Loaded {} 1-minute candles from {:?}", candles_1m.len(), path.as_ref());
        Ok(Self { candles_1m })
    }

    /// Parses CSV text (see the type docs for the accepted layouts).
    pub fn parse_reader<R: BufRead>(reader: R, naive_tz: Tz) -> Result<Vec<Candle>, String> {
        let positional = Columns { time: 0, time_of_day: None, open: 1, high: 2, low: 3, close: 4, volume: Some(5) };
        let mut cols: Option<Columns> = None;
        let mut candles_1m = Vec::new();

        for (idx, line_res) in reader.lines().enumerate() {
            let line_no = idx + 1;
            let line = line_res.map_err(|e| format!("Error at line {}: {}", line_no, e))?;
            let line = line.trim_start_matches('\u{feff}');
            if line.trim().is_empty() {
                continue;
            }
            let parts = split_line(line);

            let c = match cols {
                Some(c) => c,
                None => {
                    // First non-empty line: a header if its price columns are not numbers.
                    let is_data = parts.len() >= 5 && parts[1].parse::<f64>().is_ok();
                    if is_data {
                        cols = Some(positional);
                        positional
                    } else {
                        cols = Some(detect_columns(&parts).ok_or_else(|| {
                            format!("Unrecognised CSV header {:?}: need time/date, open, high, low, close columns", parts)
                        })?);
                        continue;
                    }
                }
            };

            let max_col = [c.time, c.open, c.high, c.low, c.close].into_iter().max().unwrap();
            if parts.len() <= max_col {
                continue;
            }
            let stamp = match c.time_of_day.and_then(|t| parts.get(t)) {
                Some(tod) => format!("{} {}", parts[c.time], tod),
                None => parts[c.time].to_string(),
            };
            let time = parse_timestamp(&stamp, naive_tz)
                .ok_or_else(|| format!("Failed to parse timestamp '{}' at line {}", stamp, line_no))?;
            let num = |i: usize, what: &str| -> Result<f64, String> {
                parts[i].parse::<f64>().map_err(|e| format!("Invalid {} '{}' at line {}: {}", what, parts[i], line_no, e))
            };
            let open = num(c.open, "open")?;
            let high = num(c.high, "high")?;
            let low = num(c.low, "low")?;
            let close = num(c.close, "close")?;
            let volume = c.volume.and_then(|v| parts.get(v)).and_then(|v| v.parse().ok()).unwrap_or(0.0);
            if !(open.is_finite() && high.is_finite() && low.is_finite() && close.is_finite()) || high < low {
                continue;
            }
            candles_1m.push(Candle { time, open, high, low, close, volume });
        }

        // Chronological order; on duplicate timestamps keep the last row.
        candles_1m.sort_by_key(|c| c.time);
        candles_1m.reverse();
        candles_1m.dedup_by_key(|c| c.time);
        candles_1m.reverse();
        Ok(candles_1m)
    }

    /// Aggregates 1m candles into higher timeframe bars based on fixed interval in seconds (e.g. 120s for 2m, 900s for 15m, 3600s for 1h).
    pub fn aggregate_interval(candles_1m: &[Candle], interval_seconds: i64) -> Vec<Candle> {
        let mut grouped: BTreeMap<i64, Vec<&Candle>> = BTreeMap::new();
        for c in candles_1m {
            let bucket = (c.time / interval_seconds) * interval_seconds;
            grouped.entry(bucket).or_default().push(c);
        }

        let mut res = Vec::with_capacity(grouped.len());
        for (bucket_time, group) in grouped {
            if group.is_empty() {
                continue;
            }
            let open = group.first().unwrap().open;
            let close = group.last().unwrap().close;
            let mut high = f64::NEG_INFINITY;
            let mut low = f64::INFINITY;
            let mut volume = 0.0;

            for bar in &group {
                if bar.high > high {
                    high = bar.high;
                }
                if bar.low < low {
                    low = bar.low;
                }
                volume += bar.volume;
            }

            res.push(Candle {
                time: bucket_time,
                open,
                high,
                low,
                close,
                volume,
            });
        }

        res
    }

    /// Bar length in seconds of an intraday chart resolution ("1", "2", "15", "60").
    /// `None` for the session-based "D"/"W" resolutions.
    fn intraday_seconds(resolution: &str) -> Option<i64> {
        match resolution {
            "D" | "1D" | "W" | "1W" => None,
            other => other.parse::<i64>().ok().filter(|m| *m > 0).map(|m| m * 60),
        }
    }

    /// Every chart bar of `resolution` the replay may show at `as_of`: completed bars plus the
    /// one still forming, built only from 1m bars up to `as_of`. Daily and weekly bars follow
    /// the CME session and are stamped at New York midnight of the session date.
    pub fn chart_bars(
        resolution: &str,
        candles_1m: &[Candle],
        weekly: &[Candle],
        daily: &[Candle],
        as_of: i64,
    ) -> Vec<Candle> {
        let session = match resolution {
            "D" | "1D" => Some(daily),
            "W" | "1W" => Some(weekly),
            _ => None,
        };
        if let Some(sessions) = session {
            return Self::session_candles_as_of(sessions, candles_1m, as_of)
                .into_iter()
                .map(|c| Candle { time: Self::session_chart_time(c.time), ..c })
                .collect();
        }
        let visible = &candles_1m[..candles_1m.partition_point(|c| c.time <= as_of)];
        Self::aggregate_interval(visible, Self::intraday_seconds(resolution).unwrap_or(120))
    }

    /// The bar of `resolution` that is forming at `as_of` (the last bar of [`Self::chart_bars`]),
    /// computed without rebuilding the whole series.
    pub fn chart_forming_bar(
        resolution: &str,
        candles_1m: &[Candle],
        weekly: &[Candle],
        daily: &[Candle],
        as_of: i64,
    ) -> Option<Candle> {
        let Some(secs) = Self::intraday_seconds(resolution) else {
            return Self::chart_bars(resolution, candles_1m, weekly, daily, as_of).pop();
        };
        let bucket = as_of.div_euclid(secs) * secs;
        let lo = candles_1m.partition_point(|c| c.time < bucket);
        let hi = candles_1m.partition_point(|c| c.time <= as_of);
        Self::aggregate_interval(&candles_1m[lo..hi.max(lo)], secs).pop()
    }

    /// Aggregates daily candles aligned to New York calendar days.
    // ---- CME Globex session helpers -------------------------------------------------------
    // A session "day" runs 18:00 New York on the PREVIOUS calendar day to 17:00 NY, and the
    // session week runs Sunday 18:00 to Friday 17:00 NY. Adding 6 hours of NY wall-clock time
    // maps every bar onto its session date (Sunday 18:00 -> Monday), and stays correct across
    // DST because 18:00 NY is always the boundary.

    fn session_date(ts: i64) -> chrono::NaiveDate {
        let ny = Utc.timestamp_opt(ts, 0).single().unwrap().with_timezone(&New_York);
        (ny.naive_local() + chrono::Duration::hours(6)).date()
    }

    fn ny_time(date: chrono::NaiveDate, hour: u32) -> Option<i64> {
        New_York
            .with_ymd_and_hms(date.year(), date.month(), date.day(), hour, 0, 0)
            .single()
            .map(|dt| dt.timestamp())
    }

    /// Close time (Friday 17:00 NY) of the session week that opened at `week_start`.
    pub fn week_close_time(week_start: i64) -> i64 {
        let sunday = Utc.timestamp_opt(week_start, 0).single().unwrap().with_timezone(&New_York).date_naive();
        Self::ny_time(sunday + chrono::Duration::days(5), 17).unwrap_or(i64::MAX)
    }

    /// The timestamp the chart expects for a session candle: NY midnight of its session date
    /// (Monday 00:00 for the week that opens Sunday 18:00). Engine-side candles are stamped at
    /// the real session open so as-of filtering sees them from the moment the session starts.
    pub fn session_chart_time(session_start: i64) -> i64 {
        Self::ny_time(Self::session_date(session_start), 0).unwrap_or(session_start)
    }

    fn fold_groups(grouped: BTreeMap<i64, Vec<&Candle>>) -> Vec<Candle> {
        let mut res = Vec::with_capacity(grouped.len());
        for (time, group) in grouped {
            if group.is_empty() {
                continue;
            }
            let open = group.first().unwrap().open;
            let close = group.last().unwrap().close;
            let mut high = f64::NEG_INFINITY;
            let mut low = f64::INFINITY;
            let mut volume = 0.0;
            for bar in &group {
                if bar.high > high {
                    high = bar.high;
                }
                if bar.low < low {
                    low = bar.low;
                }
                volume += bar.volume;
            }
            res.push(Candle { time, open, high, low, close, volume });
        }
        res
    }

    /// Daily candles on CME session boundaries (18:00 NY -> 17:00 NY), stamped at the session
    /// open. Sunday-evening bars belong to Monday's session, not to a separate Sunday candle.
    pub fn aggregate_daily(candles_1m: &[Candle]) -> Vec<Candle> {
        let mut grouped: BTreeMap<i64, Vec<&Candle>> = BTreeMap::new();
        for c in candles_1m {
            let date = Self::session_date(c.time);
            let start = Self::ny_time(date - chrono::Duration::days(1), 18).unwrap_or(c.time);
            grouped.entry(start).or_default().push(c);
        }
        Self::fold_groups(grouped)
    }

    /// Weekly candles on CME session boundaries (Sunday 18:00 NY -> Friday 17:00 NY), stamped at
    /// the Sunday open. A week's close is its own Friday close, never the next Sunday evening.
    pub fn aggregate_weekly(candles_1m: &[Candle]) -> Vec<Candle> {
        let mut grouped: BTreeMap<i64, Vec<&Candle>> = BTreeMap::new();
        for c in candles_1m {
            let date = Self::session_date(c.time);
            let monday = date - chrono::Duration::days(date.weekday().num_days_from_monday() as i64);
            let start = Self::ny_time(monday - chrono::Duration::days(1), 18).unwrap_or(c.time);
            grouped.entry(start).or_default().push(c);
        }
        Self::fold_groups(grouped)
    }

    /// Session candles (daily or weekly) as they looked at `as_of`. Candles that have not opened
    /// yet are dropped, and the candle in progress is rebuilt from ONLY the 1m bars that exist at
    /// `as_of`, so no future high, low or close leaks in. Completed candles are unchanged.
    /// Both slices must be sorted by time (they are, by construction).
    pub fn session_candles_as_of(session_candles: &[Candle], candles_1m: &[Candle], as_of: i64) -> Vec<Candle> {
        let visible = session_candles.partition_point(|c| c.time <= as_of);
        let mut out: Vec<Candle> = session_candles[..visible].to_vec();
        if let Some(cur) = out.last_mut() {
            let next_open = session_candles.get(visible).map(|c| c.time).unwrap_or(i64::MAX);
            let lo = candles_1m.partition_point(|b| b.time < cur.time);
            let hi = candles_1m
                .partition_point(|b| b.time <= as_of)
                .min(candles_1m.partition_point(|b| b.time < next_open))
                .max(lo);
            let bars = &candles_1m[lo..hi];
            if let (Some(first), Some(last)) = (bars.first(), bars.last()) {
                cur.open = first.open;
                cur.close = last.close;
                cur.high = bars.iter().map(|b| b.high).fold(f64::NEG_INFINITY, f64::max);
                cur.low = bars.iter().map(|b| b.low).fold(f64::INFINITY, f64::min);
                cur.volume = bars.iter().map(|b| b.volume).sum();
            }
        }
        out
    }

    /// Session dates (CME convention: the session that opens 18:00 NY the evening before) that
    /// have bars inside the New York morning window `[from_min, to_min)` minutes after midnight.
    /// Weekends and holidays without morning trade are skipped automatically.
    pub fn trading_days(candles_1m: &[Candle], from_min: u32, to_min: u32) -> Vec<NaiveDate> {
        let mut days: Vec<NaiveDate> = Vec::new();
        for c in candles_1m {
            let ny = match New_York.timestamp_opt(c.time, 0).single() {
                Some(d) => d,
                None => continue,
            };
            let m = ny.hour() * 60 + ny.minute();
            if m >= from_min && m < to_min {
                let d = ny.date_naive();
                if days.last() != Some(&d) {
                    days.push(d);
                }
            }
        }
        days.dedup();
        days
    }

    /// `[start, end]` Unix bounds of one CME session: 18:00 NY the previous evening to 17:00 NY.
    pub fn session_bounds(date: NaiveDate) -> Option<(i64, i64)> {
        let start = Self::ny_time(date - chrono::Duration::days(1), 18)?;
        let end = Self::ny_time(date, 17)?;
        Some((start, end))
    }

    /// Unix time of `hh:mm` New York time on `date`.
    pub fn ny_clock(date: NaiveDate, hour: u32, minute: u32) -> Option<i64> {
        New_York
            .with_ymd_and_hms(date.year(), date.month(), date.day(), hour, minute, 0)
            .single()
            .map(|dt| dt.timestamp())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono_tz::America::New_York as NY;

    fn parse(text: &str, tz: Tz) -> Vec<Candle> {
        MarketDataLoader::parse_reader(text.as_bytes(), tz).expect("parse")
    }

    // 2024-03-01 09:30 New York = 14:30 UTC.
    const T: i64 = 1709303400;

    #[test]
    fn metatrader_tab_layout_in_utc() {
        let c = parse("DateTime\tOpen\tHigh\tLow\tClose\tVolume\tTickVolume\n2024.03.01 14:30:00\t1\t2\t0.5\t1.5\t10\t10\n", chrono_tz::UTC);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].time, T);
        assert_eq!((c[0].open, c[0].high, c[0].low, c[0].close, c[0].volume), (1.0, 2.0, 0.5, 1.5, 10.0));
    }

    #[test]
    fn tradingview_unix_and_iso_offsets() {
        let unix = parse("time,open,high,low,close,Volume\n1709303400,1,2,0.5,1.5,7\n", chrono_tz::UTC);
        assert_eq!(unix[0].time, T);
        let ms = parse("time,open,high,low,close\n1709303400000,1,2,0.5,1.5\n", chrono_tz::UTC);
        assert_eq!(ms[0].time, T);
        let iso = parse("time,open,high,low,close\n2024-03-01T09:30:00-05:00,1,2,0.5,1.5\n", chrono_tz::UTC);
        assert_eq!(iso[0].time, T);
        let z = parse("time,open,high,low,close\n2024-03-01T14:30:00Z,1,2,0.5,1.5\n", NY);
        assert_eq!(z[0].time, T, "explicit offsets ignore the naive time zone");
    }

    #[test]
    fn exchange_local_split_date_time_columns() {
        let c = parse("Date,Time,Open,High,Low,Close,Volume\n03/01/2024,09:30,1,2,0.5,1.5,3\n", NY);
        assert_eq!(c[0].time, T);
    }

    #[test]
    fn header_with_time_zone_note_and_extra_columns() {
        let c = parse(
            "timestamp ET,open,high,low,close,volume,Vwap_RTH,Vwap_ETH\n03/01/2024 09:30,1,2,0.5,1.5,540,0,1.2\n",
            NY,
        );
        assert_eq!(c[0].time, T);
        assert_eq!(c[0].volume, 540.0);
        assert_eq!(c[0].close, 1.5);
    }

    #[test]
    fn ninjatrader_semicolon_without_header() {
        let c = parse("20240301 093000;1;2;0.5;1.5;4\n", NY);
        assert_eq!(c[0].time, T);
        assert_eq!(c[0].volume, 4.0);
    }

    #[test]
    fn sorts_dedups_and_skips_bad_rows() {
        let c = parse(
            "time,open,high,low,close\n1709303460,1,2,0.5,1.5\n1709303400,1,2,0.5,1.5\n1709303400,9,9,9,9\n1709303520,1,0.1,0.5,1.5\n",
            chrono_tz::UTC,
        );
        assert_eq!(c.iter().map(|c| c.time).collect::<Vec<_>>(), vec![T, T + 60]);
        assert_eq!(c[0].close, 9.0, "duplicate timestamp keeps the last row");
    }

    #[test]
    fn rejects_unknown_header() {
        assert!(MarketDataLoader::parse_reader("foo,bar,baz\n".as_bytes(), chrono_tz::UTC).is_err());
    }

    #[test]
    fn trading_days_and_session_bounds() {
        // Friday 2024-03-01 morning bar and a Sunday-evening bar (session date Monday 03-04,
        // but outside the morning window, so not a trading day yet).
        let fri = T;
        let sun_eve = NY.with_ymd_and_hms(2024, 3, 3, 18, 5, 0).unwrap().timestamp();
        let bars: Vec<Candle> = [fri, sun_eve]
            .iter()
            .map(|&t| Candle { time: t, open: 1.0, high: 1.0, low: 1.0, close: 1.0, volume: 0.0 })
            .collect();
        let days = MarketDataLoader::trading_days(&bars, 8 * 60 + 30, 12 * 60);
        assert_eq!(days, vec![NaiveDate::from_ymd_opt(2024, 3, 1).unwrap()]);
        let (s, e) = MarketDataLoader::session_bounds(NaiveDate::from_ymd_opt(2024, 3, 4).unwrap()).unwrap();
        assert!(s <= sun_eve && sun_eve <= e, "Sunday evening belongs to Monday's session");
    }
}
