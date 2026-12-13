//! Runs the Episode 2 model over every trading session in a dataset, as a replay.
//!
//! Each session is stepped through minute by minute with exactly the function the live chart
//! uses ([`compute_dynamic_ict_levels`]), so at every step the model only sees bars that had
//! already printed: the weekly and daily candles still forming are rebuilt from the 1-minute bars
//! up to that minute, and 2-minute structure only uses completed 2-minute candles. The first
//! minute a signal exists is the trade; it is then walked forward on 1-minute bars to see whether
//! the stop or the target was hit first. Nothing here knows about a particular date or price.
//!
//! This is ICT's Episode 2 homework: "look for breaks in market structure, then an imbalance;
//! determine where the opposite high or low resides, then log and backtest the handles".

use chrono::{NaiveDate, TimeZone};
use chrono_tz::America::New_York;
use serde::{Deserialize, Serialize};

use super::compute_dynamic_ict_levels;
use crate::data::MarketDataLoader;
use crate::types::{Candle, DirectionalBias, TradeMark};

/// New York minutes after midnight: the morning window a whole setup (stop hunt, structure
/// shift, fill) must complete inside. ICT watches 08:30-11:00 but his own Episode 2 trade fills
/// at 11:34, so the window ends at 12:00; nothing that fills at or after noon is taken.
pub const SCAN_WINDOW_START_MIN: u32 = 8 * 60 + 30;

/// Open trades are closed at this New York time if neither stop nor target was hit.
const FLATTEN_HOUR: u32 = 16;

/// Days of 1m history handed to each replay step: enough to rebuild the forming week (at most
/// 6 days old at the session) and the overnight range.
const HISTORY_DAYS: i64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TradeOutcome {
    /// Target reached before the stop.
    Target,
    /// Stop reached first (or both inside the same 1m bar: assumed stop, the conservative case).
    Stop,
    /// Neither reached by the flatten time; closed at that bar's close.
    Flat,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTrade {
    pub time: i64,
    pub is_short: bool,
    pub entry: f64,
    pub stop: f64,
    pub target: f64,
    pub outcome: TradeOutcome,
    pub exit_time: i64,
    pub exit_price: f64,
    /// Result in index points (handles), positive = profit, before costs.
    pub points: f64,
    /// `points` after slippage on both sides and commission (the cost settings).
    pub net_points: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionResult {
    pub date: NaiveDate,
    pub weekly_bias: DirectionalBias,
    /// Weekly layer verdict at the last evaluated minute (confirmed direction or why not).
    pub weekly_context: String,
    pub trade_direction: Option<DirectionalBias>,
    pub daily_draw: Option<f64>,
    pub buyside_pool: Option<f64>,
    pub sellside_pool: Option<f64>,
    /// (time, swept level, true = buy stops swept)
    pub sweep: Option<(i64, f64, bool)>,
    pub trade: Option<SessionTrade>,
    pub marks: Vec<TradeMark>,
}

fn parse_bias(s: &str) -> DirectionalBias {
    match s {
        "BEARISH" => DirectionalBias::Bearish,
        "BULLISH" => DirectionalBias::Bullish,
        _ => DirectionalBias::Neutral,
    }
}

/// Replays one session from 08:30 to 12:00 New York, minute by minute. Returns `None` if the
/// dataset has no bars for it.
pub fn scan_session(
    all_1m: &[Candle],
    weekly_all: &[Candle],
    daily_all: &[Candle],
    date: NaiveDate,
) -> Option<SessionResult> {
    let (start, end) = MarketDataLoader::session_bounds(date)?;
    let window_start = MarketDataLoader::ny_clock(date, SCAN_WINDOW_START_MIN / 60, SCAN_WINDOW_START_MIN % 60)?;
    let end_min = super::params::current().window_end_min;
    let window_end = MarketDataLoader::ny_clock(date, end_min / 60, end_min % 60)?;
    let flatten_time = MarketDataLoader::ny_clock(date, FLATTEN_HOUR, 0)?;

    let lo = all_1m.partition_point(|c| c.time < start - HISTORY_DAYS * 86_400);
    let hi = all_1m.partition_point(|c| c.time <= end);
    let history = &all_1m[lo..hi];
    if all_1m[all_1m.partition_point(|c| c.time < start)..hi].is_empty() {
        return None;
    }

    // Step the replay clock across every 1m bar of the window, exactly as the chart would.
    let steps: Vec<i64> = history
        .iter()
        .map(|c| c.time)
        .filter(|&t| t >= window_start && t < window_end)
        .collect();
    let mut last = None;
    for &t in &steps {
        let levels = compute_dynamic_ict_levels(history, weekly_all, daily_all, t);
        let fired = levels.has_signal;
        last = Some(levels);
        if fired {
            break;
        }
    }
    let levels = last?;

    let trade = if levels.has_signal {
        match (levels.signal_time, levels.signal_is_short, levels.signal_entry, levels.signal_sl, levels.signal_tp) {
            (Some(time), Some(is_short), Some(entry), Some(stop), Some(target)) => {
                let from = history.partition_point(|c| c.time < time);
                Some(resolve_trade(&history[from..], time, is_short, entry, stop, target, flatten_time))
            }
            _ => None,
        }
    } else {
        None
    };

    Some(SessionResult {
        date,
        weekly_bias: parse_bias(&levels.weekly_bias),
        weekly_context: levels.weekly_context.clone(),
        trade_direction: levels.trade_direction.as_deref().map(parse_bias),
        daily_draw: levels.daily_dol_price,
        buyside_pool: levels.buyside_liquidity,
        sellside_pool: levels.sellside_liquidity,
        sweep: match (levels.sweep_time, levels.sweep_level, levels.is_buy_sweep) {
            (Some(t), Some(l), Some(b)) => Some((t, l, b)),
            _ => None,
        },
        marks: if trade.is_some() { levels.trade_marks.clone() } else { Vec::new() },
        trade,
    })
}

/// How a trade filled at `time` stands at `as_of`: `Some` once it has exited (stop, target, or
/// flattened at 16:00 New York), `None` while it is still open. Uses only bars up to `as_of`.
pub fn trade_exit_as_of(
    all_1m: &[Candle],
    time: i64,
    is_short: bool,
    entry: f64,
    stop: f64,
    target: f64,
    as_of: i64,
) -> Option<SessionTrade> {
    let date = chrono::Utc.timestamp_opt(time, 0).single()?.with_timezone(&New_York).date_naive();
    let flatten_time = MarketDataLoader::ny_clock(date, FLATTEN_HOUR, 0)?;
    let from = all_1m.partition_point(|c| c.time < time);
    let to = all_1m.partition_point(|c| c.time <= as_of).max(from);
    let trade = resolve_trade(&all_1m[from..to], time, is_short, entry, stop, target, flatten_time);
    let closed = trade.outcome != TradeOutcome::Flat || as_of >= flatten_time;
    closed.then_some(trade)
}

/// Walks 1m bars from the fill onward until the stop or target is hit, or `flatten_time`.
fn resolve_trade(
    bars: &[Candle],
    time: i64,
    is_short: bool,
    entry: f64,
    stop: f64,
    target: f64,
    flatten_time: i64,
) -> SessionTrade {
    let pnl = |exit: f64| if is_short { entry - exit } else { exit - entry };
    let cost = super::params::current().round_trip_cost();
    let mut last = None;
    for c in bars.iter().take_while(|c| c.time < flatten_time) {
        let (stop_hit, target_hit) = if is_short {
            (c.high >= stop, c.low <= target)
        } else {
            (c.low <= stop, c.high >= target)
        };
        // Stop is checked first: inside one bar the order is unknown, so assume the worse case.
        if stop_hit {
            return SessionTrade { time, is_short, entry, stop, target, outcome: TradeOutcome::Stop, exit_time: c.time, exit_price: stop, points: pnl(stop), net_points: pnl(stop) - cost };
        }
        if target_hit {
            return SessionTrade { time, is_short, entry, stop, target, outcome: TradeOutcome::Target, exit_time: c.time, exit_price: target, points: pnl(target), net_points: pnl(target) - cost };
        }
        last = Some(c);
    }
    let (exit_time, exit_price) = last.map(|c| (c.time, c.close)).unwrap_or((time, entry));
    SessionTrade { time, is_short, entry, stop, target, outcome: TradeOutcome::Flat, exit_time, exit_price, points: pnl(exit_price), net_points: pnl(exit_price) - cost }
}

/// Scans every session in the dataset that trades during the morning window.
pub fn scan_all(all_1m: &[Candle], weekly_all: &[Candle], daily_all: &[Candle]) -> Vec<SessionResult> {
    MarketDataLoader::trading_days(all_1m, SCAN_WINDOW_START_MIN, super::params::current().window_end_min)
        .into_iter()
        .filter_map(|d| scan_session(all_1m, weekly_all, daily_all, d))
        .collect()
}

/// Chart marks for all scanned sessions, with ids made unique across sessions.
pub fn collect_marks(results: &[SessionResult]) -> Vec<TradeMark> {
    results
        .iter()
        .flat_map(|r| r.marks.iter().cloned())
        .enumerate()
        .map(|(i, mut m)| {
            m.id = i + 1;
            m
        })
        .collect()
}
