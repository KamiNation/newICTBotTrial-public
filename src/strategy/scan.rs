//! Runs the Episode 2 model over every trading session in a dataset.
//!
//! Nothing here knows about a particular date, contract or price: each session is evaluated
//! with only the data that existed at the time (weekly bias from completed weeks, daily draw
//! as of the morning), then the resulting trade is walked forward on 1-minute bars to see
//! whether the stop or the target was hit first. This is ICT's Episode 2 homework: "look for
//! breaks in market structure, then an imbalance; determine where the opposite high or low
//! resides, then log and backtest the number of handles".

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use super::bias::completed_weeks;
use super::run_ict_pipeline;
use crate::data::MarketDataLoader;
use crate::types::{Candle, DirectionalBias, TradeMark};

/// Minutes after New York midnight: the window a session must trade in to be scanned
/// (08:30-12:00, the window the liquidity layer looks for sweeps in).
pub const SCAN_WINDOW_START_MIN: u32 = 8 * 60 + 30;
pub const SCAN_WINDOW_END_MIN: u32 = 12 * 60;

/// Higher-timeframe context (weekly bias, daily draw) is read as of this New York time,
/// one minute before the morning window opens.
const CONTEXT_HOUR: u32 = 8;
const CONTEXT_MINUTE: u32 = 29;

/// Open trades are closed at this New York time if neither stop nor target was hit.
const FLATTEN_HOUR: u32 = 16;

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
    /// Result in index points (handles), positive = profit.
    pub points: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionResult {
    pub date: NaiveDate,
    pub weekly_bias: DirectionalBias,
    pub daily_draw: Option<f64>,
    pub buyside_pool: Option<f64>,
    pub sellside_pool: Option<f64>,
    /// (time, swept level, true = buy stops swept)
    pub sweep: Option<(i64, f64, bool)>,
    pub trade: Option<SessionTrade>,
    pub marks: Vec<TradeMark>,
}

/// Evaluates one session. Returns `None` if the dataset has no bars for it.
pub fn scan_session(
    all_1m: &[Candle],
    weekly_all: &[Candle],
    daily_all: &[Candle],
    date: NaiveDate,
) -> Option<SessionResult> {
    let (start, end) = MarketDataLoader::session_bounds(date)?;
    let context_time = MarketDataLoader::ny_clock(date, CONTEXT_HOUR, CONTEXT_MINUTE)?;
    let flatten_time = MarketDataLoader::ny_clock(date, FLATTEN_HOUR, 0)?;

    let lo = all_1m.partition_point(|c| c.time < start);
    let hi = all_1m.partition_point(|c| c.time <= end);
    let session = &all_1m[lo..hi];
    if session.is_empty() {
        return None;
    }

    let weekly = completed_weeks(weekly_all, context_time);
    let daily = MarketDataLoader::session_candles_as_of(daily_all, all_1m, context_time);
    let result = run_ict_pipeline(
        &weekly,
        &daily,
        &MarketDataLoader::aggregate_interval(session, 3600),
        &MarketDataLoader::aggregate_interval(session, 900),
        &MarketDataLoader::aggregate_interval(session, 120),
        1.5,
    );

    let trade = result.execution_signal.as_ref().map(|sig| {
        resolve_trade(
            &session[session.partition_point(|c| c.time < sig.time)..],
            sig.time,
            sig.is_short,
            sig.entry_price,
            sig.stop_loss,
            sig.take_profit,
            flatten_time,
        )
    });

    Some(SessionResult {
        date,
        weekly_bias: result.weekly_bias,
        daily_draw: result.daily_dol.as_ref().map(|d| d.target_price),
        buyside_pool: result.buyside_pool,
        sellside_pool: result.sellside_pool,
        sweep: result.sweep_event.as_ref().map(|s| (s.sweep_time, s.swept_level, s.is_buy_side)),
        trade,
        marks: result.chart_marks,
    })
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
    let mut last = None;
    for c in bars.iter().take_while(|c| c.time < flatten_time) {
        let (stop_hit, target_hit) = if is_short {
            (c.high >= stop, c.low <= target)
        } else {
            (c.low <= stop, c.high >= target)
        };
        // Stop is checked first: inside one bar the order is unknown, so assume the worse case.
        if stop_hit {
            return SessionTrade { time, is_short, entry, stop, target, outcome: TradeOutcome::Stop, exit_time: c.time, exit_price: stop, points: pnl(stop) };
        }
        if target_hit {
            return SessionTrade { time, is_short, entry, stop, target, outcome: TradeOutcome::Target, exit_time: c.time, exit_price: target, points: pnl(target) };
        }
        last = Some(c);
    }
    let (exit_time, exit_price) = last.map(|c| (c.time, c.close)).unwrap_or((time, entry));
    SessionTrade { time, is_short, entry, stop, target, outcome: TradeOutcome::Flat, exit_time, exit_price, points: pnl(exit_price) }
}

/// Scans every session in the dataset that trades during the morning window.
pub fn scan_all(all_1m: &[Candle], weekly_all: &[Candle], daily_all: &[Candle]) -> Vec<SessionResult> {
    MarketDataLoader::trading_days(all_1m, SCAN_WINDOW_START_MIN, SCAN_WINDOW_END_MIN)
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
