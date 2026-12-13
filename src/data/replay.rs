use chrono::{NaiveDate, NaiveDateTime, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::{broadcast, RwLock};
use tracing::info;

use crate::strategy::bias::{identify_daily_draw_on_liquidity, weekly_bias_as_of};
use crate::types::{Candle, DirectionalBias};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BarUpdate {
    pub resolution: String,
    pub time: i64, // Unix timestamp in seconds
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
    pub is_closed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayStatus {
    pub is_playing: bool,
    pub speed: f64,
    pub start_point: String,
    pub current_time: i64,
    pub current_time_str: String,
    pub current_price: f64,
    pub progress_pct: f64,
    pub total_live_bars: usize,
    pub current_bar_index: usize,
    pub weekly_bias: String,
    pub weekly_bias_reason: String,
    pub daily_dol: String,
    pub daily_dol_price: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", content = "payload")]
pub enum ReplayCommand {
    Play,
    Pause,
    SetSpeed(f64),
    Step,
    Reset,
    SetStartPoint(String), // "latest", "first", "YYYY-MM-DD" or "YYYY-MM-DD HH:MM" (New York)
}

pub struct ReplayEngine {
    pub all_1m_candles: Vec<Candle>,
    pub weekly_candles_all: Vec<Candle>,
    pub daily_candles_all: Vec<Candle>,
    pub live_start_index: usize,
    pub current_index: usize,
    pub is_playing: bool,
    pub speed: f64,
    pub start_point: String,
    pub update_tx: broadcast::Sender<BarUpdate>,
    pub current_2m_bar: Option<Candle>,
}

impl ReplayEngine {
    /// Creates the engine positioned at `start_point` (see [`resolve_start_point`]). An
    /// unrecognised start point falls back to the latest session.
    pub fn new(
        all_1m_candles: Vec<Candle>,
        weekly_candles_all: Vec<Candle>,
        daily_candles_all: Vec<Candle>,
        start_point: &str,
    ) -> (Arc<RwLock<Self>>, broadcast::Receiver<BarUpdate>) {
        let (update_tx, update_rx) = broadcast::channel(10000);

        let mut engine = Self {
            all_1m_candles,
            weekly_candles_all,
            daily_candles_all,
            live_start_index: 0,
            current_index: 0,
            is_playing: false,
            speed: 5.0,
            start_point: String::new(),
            update_tx,
            current_2m_bar: None,
        };
        if !engine.set_start_point(start_point) {
            engine.set_start_point("latest");
        }

        (Arc::new(RwLock::new(engine)), update_rx)
    }

    /// Moves the replay to `point`. Returns false (and leaves the position unchanged) if the
    /// point cannot be resolved against the loaded data.
    pub fn set_start_point(&mut self, point: &str) -> bool {
        let Some(target_time) = resolve_start_point(point, &self.all_1m_candles) else {
            info!("Ignoring unknown replay start point '{}'", point);
            return false;
        };
        self.start_point = point.to_string();
        self.is_playing = false;
        self.current_2m_bar = None;
        self.live_start_index = self.all_1m_candles.partition_point(|c| c.time < target_time);
        self.current_index = self.live_start_index;
        info!("Replay start point '{}' -> timestamp {}", point, target_time);
        true
    }

    /// Advances replay by one step. Updates forming 2m and 15m bars and broadcasts updates.
    pub fn step_forward(&mut self) -> Option<(Candle, Option<BarUpdate>)> {
        if self.current_index >= self.all_1m_candles.len() {
            self.is_playing = false;
            return None;
        }

        let c1m = self.all_1m_candles[self.current_index].clone();
        self.current_index += 1;

        // Form 2-minute bar (align to 120-second boundary)
        let bar_2m_time = (c1m.time / 120) * 120;
        let is_second_minute = (c1m.time % 120) >= 60;

        let (bar_2m, is_closed) = match self.current_2m_bar.take() {
            Some(mut active) if active.time == bar_2m_time => {
                active.high = active.high.max(c1m.high);
                active.low = active.low.min(c1m.low);
                active.close = c1m.close;
                active.volume += c1m.volume;
                let closed = is_second_minute;
                let clone = active.clone();
                if !closed {
                    self.current_2m_bar = Some(active);
                }
                (clone, closed)
            }
            _ => {
                let new_bar = Candle {
                    time: bar_2m_time,
                    open: c1m.open,
                    high: c1m.high,
                    low: c1m.low,
                    close: c1m.close,
                    volume: c1m.volume,
                };
                let closed = false;
                self.current_2m_bar = Some(new_bar.clone());
                (new_bar, closed)
            }
        };

        let update_2m = BarUpdate {
            resolution: "2".to_string(),
            time: bar_2m.time,
            open: bar_2m.open,
            high: bar_2m.high,
            low: bar_2m.low,
            close: bar_2m.close,
            volume: bar_2m.volume,
            is_closed,
        };

        let _ = self.update_tx.send(update_2m.clone());

        Some((c1m, Some(update_2m)))
    }

    pub fn get_status(&self) -> ReplayStatus {
        let current_bar = if self.current_index > 0 && self.current_index <= self.all_1m_candles.len() {
            &self.all_1m_candles[self.current_index - 1]
        } else if !self.all_1m_candles.is_empty() {
            &self.all_1m_candles[0]
        } else {
            return ReplayStatus {
                is_playing: false,
                speed: 1.0,
                start_point: self.start_point.clone(),
                current_time: 0,
                current_time_str: "N/A".to_string(),
                current_price: 0.0,
                progress_pct: 0.0,
                total_live_bars: 0,
                current_bar_index: 0,
                weekly_bias: "Neutral".to_string(),
                weekly_bias_reason: "No data".to_string(),
                daily_dol: "None".to_string(),
                daily_dol_price: 0.0,
            };
        };

        let current_time = current_bar.time;
        let total_live = self.all_1m_candles.len().saturating_sub(self.live_start_index);
        let current_offset = self.current_index.saturating_sub(self.live_start_index);
        let progress_pct = if total_live > 0 {
            (current_offset as f64 / total_live as f64) * 100.0
        } else {
            0.0
        };

        // Format in New York time
        let ny_time_str = chrono_tz::America::New_York
            .timestamp_opt(current_bar.time, 0)
            .single()
            .map(|dt| dt.format("%Y-%m-%d %H:%M:%S %Z").to_string())
            .unwrap_or_else(|| "Unknown".to_string());

        // Dynamically evaluate Weekly Bias and Daily DOL up to current_time (Zero hardcoding)
        let (bias, reason) = weekly_bias_as_of(&self.weekly_candles_all, current_time);

        let daily_up_to_now: Vec<Candle> = crate::data::MarketDataLoader::session_candles_as_of(
            &self.daily_candles_all,
            &self.all_1m_candles,
            current_time,
        );

        let dol_opt = identify_daily_draw_on_liquidity(&daily_up_to_now, bias);
        let (daily_dol_desc, daily_dol_price) = match dol_opt {
            Some(dol) => (dol.description, dol.target_price),
            None => ("No Active DOL Target".to_string(), 0.0),
        };

        let bias_str = match bias {
            DirectionalBias::Bullish => "BULLISH",
            DirectionalBias::Bearish => "BEARISH",
            DirectionalBias::Neutral => "NEUTRAL",
        };

        ReplayStatus {
            is_playing: self.is_playing,
            speed: self.speed,
            start_point: self.start_point.clone(),
            current_time: current_bar.time,
            current_time_str: ny_time_str,
            current_price: current_bar.close,
            progress_pct,
            total_live_bars: total_live,
            current_bar_index: current_offset,
            weekly_bias: bias_str.to_string(),
            weekly_bias_reason: reason,
            daily_dol: daily_dol_desc,
            daily_dol_price,
        }
    }

    pub fn reset(&mut self) {
        self.current_index = self.live_start_index;
        self.is_playing = false;
        self.current_2m_bar = None;
        info!("Replay reset to start index {}", self.live_start_index);
    }
}

/// New York clock time a date-only start point opens at: before the 08:30 morning window, so
/// the overnight range and the opening sweep play out in replay.
const DATE_START_HOUR: u32 = 8;

/// Resolves a replay start point against the loaded bars:
/// - `latest`: 08:00 New York on the last session in the data (the most recent market day);
/// - `first`: the first bar;
/// - `YYYY-MM-DD`: 08:00 New York that day;
/// - `YYYY-MM-DD HH:MM` (or `T` separator): that New York time.
pub fn resolve_start_point(point: &str, candles: &[Candle]) -> Option<i64> {
    let (first, last) = (candles.first()?, candles.last()?);
    let p = point.trim();
    match p {
        "first" => return Some(first.time),
        "latest" | "" => {
            let ny = chrono_tz::America::New_York.timestamp_opt(last.time, 0).single()?;
            let mut date = ny.date_naive();
            // A last bar before 08:00 belongs to a session whose morning is not in the data yet.
            if ny.hour() < DATE_START_HOUR {
                date = date.pred_opt()?;
            }
            return crate::data::MarketDataLoader::ny_clock(date, DATE_START_HOUR, 0);
        }
        _ => {}
    }
    if let Ok(d) = NaiveDate::parse_from_str(p, "%Y-%m-%d") {
        return crate::data::MarketDataLoader::ny_clock(d, DATE_START_HOUR, 0);
    }
    for fmt in ["%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(p, fmt) {
            return chrono_tz::America::New_York
                .from_local_datetime(&ndt)
                .earliest()
                .map(|d| d.timestamp());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono_tz::America::New_York as NY;

    fn bars(times: &[i64]) -> Vec<Candle> {
        times.iter().map(|&t| Candle { time: t, open: 1.0, high: 1.0, low: 1.0, close: 1.0, volume: 0.0 }).collect()
    }

    #[test]
    fn start_points_resolve_against_the_data() {
        let first = NY.with_ymd_and_hms(2024, 2, 28, 18, 0, 0).unwrap().timestamp();
        let last = NY.with_ymd_and_hms(2024, 3, 1, 15, 59, 0).unwrap().timestamp();
        let c = bars(&[first, last]);
        assert_eq!(resolve_start_point("first", &c), Some(first));
        assert_eq!(
            resolve_start_point("latest", &c),
            Some(NY.with_ymd_and_hms(2024, 3, 1, 8, 0, 0).unwrap().timestamp())
        );
        assert_eq!(
            resolve_start_point("2024-02-29", &c),
            Some(NY.with_ymd_and_hms(2024, 2, 29, 8, 0, 0).unwrap().timestamp())
        );
        assert_eq!(
            resolve_start_point("2024-02-29 10:15", &c),
            Some(NY.with_ymd_and_hms(2024, 2, 29, 10, 15, 0).unwrap().timestamp())
        );
        assert_eq!(resolve_start_point("episode2", &c), None);
        assert_eq!(resolve_start_point("latest", &[]), None);
    }

    #[test]
    fn latest_skips_a_session_whose_morning_has_not_happened() {
        // Last bar is 07:00 on Monday, before that morning's 08:00 start, so `latest` steps back
        // one calendar day instead of pointing past the end of the data.
        let last = NY.with_ymd_and_hms(2024, 3, 4, 7, 0, 0).unwrap().timestamp();
        let c = bars(&[last]);
        assert_eq!(
            resolve_start_point("latest", &c),
            Some(NY.with_ymd_and_hms(2024, 3, 3, 8, 0, 0).unwrap().timestamp())
        );
    }
}
