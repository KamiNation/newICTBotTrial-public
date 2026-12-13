//! Model settings that the Episode 2 transcript does not pin down, plus the trading costs used
//! when scoring trades. Defaults are the values the model was built with; each can be changed
//! from the command line, and `sensitivity` re-runs the scan with each one moved.
//!
//! The settings are process-wide (set once at startup), with a per-thread override so a test
//! or a sensitivity run can change them without affecting anything else.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, RwLock};

use chrono::{Datelike, NaiveDate, TimeZone};
use chrono_tz::America::New_York;

use crate::types::DirectionalBias;

/// Where the protective stop goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopPlacement {
    /// Beyond the whole sweep leg (sweep candle through the displacement candle). Default.
    SweepLeg,
    /// The tighter stop ICT mentions: just beyond the candles that formed the fair value gap.
    FvgCandles,
}

#[derive(Debug, Clone)]
pub struct ModelParams {
    /// A pool must be traded through by this many basis points to count as raided/swept.
    pub min_sweep_depth_bps: f64,
    /// Smallest fair value gap, as a fraction of the 14-bar ATR.
    pub fvg_min_atr: f64,
    /// Stop buffer beyond the stop reference, as a fraction of ATR.
    pub sl_buffer_atr: f64,
    /// End of the New York morning window (minutes after midnight, exclusive).
    pub window_end_min: u32,
    pub stop: StopPlacement,
    /// Slippage per side, in points.
    pub slippage_points: f64,
    /// Commission per round trip, in points.
    pub commission_points: f64,
    /// Weekly bias you set yourself, keyed by the Monday of the session week. Replaces the
    /// bias read from completed weekly candles for that week.
    pub bias_overrides: Arc<BTreeMap<NaiveDate, DirectionalBias>>,
}

impl Default for ModelParams {
    fn default() -> Self {
        Self {
            min_sweep_depth_bps: 3.0,
            fvg_min_atr: 0.08,
            sl_buffer_atr: 0.20,
            window_end_min: 12 * 60,
            stop: StopPlacement::SweepLeg,
            slippage_points: 0.25,
            commission_points: 0.25,
            bias_overrides: Arc::new(BTreeMap::new()),
        }
    }
}

impl ModelParams {
    /// Round-trip trading cost in points: slippage on entry and exit plus commission.
    pub fn round_trip_cost(&self) -> f64 {
        2.0 * self.slippage_points + self.commission_points
    }

    /// The weekly bias you set for the session week containing `ts`, if any.
    pub fn bias_override_at(&self, ts: i64) -> Option<DirectionalBias> {
        if self.bias_overrides.is_empty() {
            return None;
        }
        let ny = New_York.timestamp_opt(ts, 0).single()?.naive_local();
        // CME session date (18:00 belongs to the next day), then the Monday of its week.
        let session = (ny + chrono::Duration::hours(6)).date();
        self.bias_overrides.get(&week_monday(session)).cloned()
    }
}

/// Monday of the week containing `date` (a Sunday belongs to the following week, as the
/// session that opens Sunday 18:00 trades as Monday).
pub fn week_monday(date: NaiveDate) -> NaiveDate {
    let back = date.weekday().num_days_from_monday() as i64;
    let monday = date - chrono::Duration::days(back);
    if date.weekday() == chrono::Weekday::Sun {
        monday + chrono::Duration::days(7)
    } else {
        monday
    }
}

/// Parses `DATE=bearish|bullish|neutral` (any date in the week).
pub fn parse_bias_override(s: &str) -> Result<(NaiveDate, DirectionalBias), String> {
    let (d, b) = s.split_once('=').ok_or_else(|| format!("--bias expects DATE=bearish|bullish, got '{s}'"))?;
    let date = NaiveDate::parse_from_str(d.trim(), "%Y-%m-%d").map_err(|_| format!("Invalid date in --bias '{s}'"))?;
    let bias = match b.trim().to_ascii_lowercase().as_str() {
        "bearish" | "short" => DirectionalBias::Bearish,
        "bullish" | "long" => DirectionalBias::Bullish,
        "neutral" | "none" => DirectionalBias::Neutral,
        _ => return Err(format!("Invalid bias in --bias '{s}' (use bearish, bullish or neutral)")),
    };
    Ok((week_monday(date), bias))
}

static GLOBAL: LazyLock<RwLock<ModelParams>> = LazyLock::new(|| RwLock::new(ModelParams::default()));

thread_local! {
    static LOCAL: RefCell<Option<ModelParams>> = const { RefCell::new(None) };
}

/// The settings in effect on this thread.
pub fn current() -> ModelParams {
    LOCAL
        .with(|l| l.borrow().clone())
        .unwrap_or_else(|| GLOBAL.read().map(|p| p.clone()).unwrap_or_default())
}

/// Sets the process-wide settings (at startup, from the command line).
pub fn set_global(p: ModelParams) {
    if let Ok(mut g) = GLOBAL.write() {
        *g = p;
    }
}

/// Runs `f` with `p` in effect on this thread only.
pub fn with<R>(p: ModelParams, f: impl FnOnce() -> R) -> R {
    let prev = LOCAL.with(|l| l.replace(Some(p)));
    let out = f();
    LOCAL.with(|l| *l.borrow_mut() = prev);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bias_overrides_key_on_the_session_week() {
        let (monday, bias) = parse_bias_override("2022-01-19=bearish").unwrap();
        assert_eq!(monday, NaiveDate::from_ymd_opt(2022, 1, 17).unwrap());
        assert_eq!(bias, DirectionalBias::Bearish);
        // A Sunday date means the week that opens that evening.
        assert_eq!(parse_bias_override("2022-01-16=bullish").unwrap().0, monday);
        assert!(parse_bias_override("2022-01-16").is_err());
        assert!(parse_bias_override("2022-01-16=up").is_err());

        let mut map = BTreeMap::new();
        map.insert(monday, DirectionalBias::Bullish);
        let p = ModelParams { bias_overrides: Arc::new(map), ..Default::default() };
        let ny = |d: u32, h: u32| New_York.with_ymd_and_hms(2022, 1, d, h, 0, 0).unwrap().timestamp();
        assert_eq!(p.bias_override_at(ny(16, 18)), Some(DirectionalBias::Bullish)); // Sunday open
        assert_eq!(p.bias_override_at(ny(21, 11)), Some(DirectionalBias::Bullish)); // Friday
        assert_eq!(p.bias_override_at(ny(14, 11)), None); // previous week
    }

    #[test]
    fn thread_override_is_scoped() {
        let p = ModelParams { min_sweep_depth_bps: 9.0, ..Default::default() };
        assert_eq!(with(p, || current().min_sweep_depth_bps), 9.0);
        assert_eq!(current().min_sweep_depth_bps, ModelParams::default().min_sweep_depth_bps);
    }
}
