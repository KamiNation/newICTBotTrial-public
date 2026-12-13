pub mod config;
pub mod data;
pub mod strategy;
pub mod types;

use chrono::TimeZone;
use config::{AppConfig, Command};
use strategy::scan::{collect_marks, scan_all, trade_exit_as_of, SessionResult, SessionTrade, TradeOutcome};
use types::DirectionalBias;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Query, State,
    },
    response::{Html, IntoResponse, Json},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::{broadcast, RwLock};
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;
use tracing::info;

use data::{MarketDataLoader, ReplayCommand, ReplayEngine, ReplayStatus};
use strategy::{compute_dynamic_ict_levels, DynamicIctLevels};
use types::{Candle, ChartIndicator, JournalEvent, TradeMark};

#[derive(Clone)]
pub struct AppState {
    pub all_1m_candles: Vec<Candle>,
    pub weekly_candles_all: Vec<Candle>,
    pub daily_candles_all: Vec<Candle>,
    pub marks: Vec<TradeMark>,
    pub sessions: Vec<SessionResult>,
    pub replay_engine: Arc<RwLock<ReplayEngine>>,
    pub config: AppConfig,
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    pub symbol: String,
    pub resolution: String,
    pub from: i64,
    pub to: i64,
    #[serde(rename = "countBack", alias = "countback", default)]
    pub countback: Option<i64>,
    #[serde(rename = "firstDataRequest", default)]
    pub first_data_request: Option<bool>,
}

#[derive(Serialize)]
pub struct UdfConfig {
    pub supports_search: bool,
    pub supports_group_request: bool,
    pub supported_resolutions: Vec<String>,
    pub supports_marks: bool,
    pub supports_timescale_marks: bool,
    pub supports_time: bool,
}

#[derive(Serialize)]
pub struct UdfSymbol {
    pub name: String,
    pub ticker: String,
    pub description: String,
    pub r#type: String,
    pub session: String,
    pub exchange: String,
    pub listed_exchange: String,
    pub timezone: String,
    pub minmov: i32,
    pub pricescale: i32,
    pub minmove2: i32,
    pub fractional: bool,
    pub format: String,
    pub has_intraday: bool,
    pub intraday_multipliers: Vec<String>,
    pub has_daily: bool,
    pub has_weekly_and_monthly: bool,
    pub supported_resolutions: Vec<String>,
    pub has_no_volume: bool,
}

#[derive(Serialize)]
pub struct UdfHistoryResponse {
    pub s: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub t: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub o: Option<Vec<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<Vec<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l: Option<Vec<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub c: Option<Vec<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub v: Option<Vec<f64>>,
    #[serde(rename = "nextTime", skip_serializing_if = "Option::is_none")]
    pub next_time: Option<i64>,
}

#[derive(Serialize)]
pub struct UdfMarksResponse {
    pub id: Vec<usize>,
    pub time: Vec<i64>,
    pub color: Vec<String>,
    pub text: Vec<String>,
    pub label: Vec<String>,
    #[serde(rename = "minSize")]
    pub min_size: Vec<u32>,
}

fn main() {
    tracing_subscriber::fmt().with_writer(std::io::stderr).init();

    let config = match AppConfig::parse(std::env::args().skip(1)) {
        Ok(c) => c,
        Err(msg) => {
            let is_help = msg == config::USAGE;
            eprintln!("{msg}");
            std::process::exit(if is_help { 0 } else { 2 });
        }
    };

    strategy::params::set_global(config.model.clone());

    let loader = match MarketDataLoader::load(&config.data, config.data_tz) {
        Ok(l) if !l.candles_1m.is_empty() => l,
        Ok(_) => {
            eprintln!("No bars found in {:?}", config.data);
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    match config.command {
        Command::Scan => run_scan(&config, loader.candles_1m),
        Command::Sensitivity => run_sensitivity(loader.candles_1m),
        Command::Serve => tokio::runtime::Runtime::new()
            .expect("tokio runtime")
            .block_on(serve(config, loader.candles_1m)),
    }
}

/// `ict_bot sensitivity`: the scan re-run with each model setting moved down and up (and the
/// tighter stop), side by side. If small changes flip the result, the model is fragile.
fn run_sensitivity(all_1m: Vec<Candle>) {
    use strategy::params::{current, with, ModelParams, StopPlacement};

    let weekly = MarketDataLoader::aggregate_weekly(&all_1m);
    let daily = MarketDataLoader::aggregate_daily(&all_1m);
    let base = current();
    let hhmm = |m: u32| format!("{:02}:{:02}", m / 60, m % 60);

    let mut runs: Vec<(String, ModelParams)> = vec![("baseline".into(), base.clone())];
    for k in [0.5, 1.75] {
        runs.push((format!("sweep depth {:.2} bps", base.min_sweep_depth_bps * k), ModelParams { min_sweep_depth_bps: base.min_sweep_depth_bps * k, ..base.clone() }));
    }
    for k in [0.5, 2.0] {
        runs.push((format!("min FVG {:.3} ATR", base.fvg_min_atr * k), ModelParams { fvg_min_atr: base.fvg_min_atr * k, ..base.clone() }));
    }
    for k in [0.5, 1.75] {
        runs.push((format!("stop buffer {:.3} ATR", base.sl_buffer_atr * k), ModelParams { sl_buffer_atr: base.sl_buffer_atr * k, ..base.clone() }));
    }
    for d in [-60i32, 60] {
        let end = (base.window_end_min as i32 + d).max(9 * 60) as u32;
        runs.push((format!("window ends {}", hhmm(end)), ModelParams { window_end_min: end, ..base.clone() }));
    }
    let other_stop = match base.stop {
        StopPlacement::SweepLeg => StopPlacement::FvgCandles,
        StopPlacement::FvgCandles => StopPlacement::SweepLeg,
    };
    runs.push((format!("stop {:?}", other_stop), ModelParams { stop: other_stop, ..base.clone() }));

    eprintln!("Running {} scans...", runs.len());
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = runs
            .iter()
            .map(|(_, p)| {
                let (all_1m, weekly, daily) = (&all_1m, &weekly, &daily);
                scope.spawn(move || with(p.clone(), || scan_all(all_1m, weekly, daily)))
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("scan thread")).collect()
    });

    println!(
        "Baseline: sweep depth {:.2} bps, min FVG {:.3} ATR, stop buffer {:.3} ATR, window 08:30-{}, stop {:?}, costs {:.2} pts/trade\n",
        base.min_sweep_depth_bps, base.fvg_min_atr, base.sl_buffer_atr, hhmm(base.window_end_min), base.stop, base.round_trip_cost()
    );
    println!("{:<24} {:>6} {:>4} {:>4} {:>4} {:>9} {:>9} {:>8} {:>9}", "setting", "trades", "tgt", "stop", "flat", "gross", "net", "avg net", "worst");
    for ((name, _), res) in runs.iter().zip(results) {
        let trades: Vec<_> = res.iter().filter_map(|r| r.trade.as_ref()).collect();
        let count = |o: TradeOutcome| trades.iter().filter(|t| t.outcome == o).count();
        let gross: f64 = trades.iter().map(|t| t.points).sum();
        let net: f64 = trades.iter().map(|t| t.net_points).sum();
        let worst = trades.iter().map(|t| t.net_points).fold(f64::INFINITY, f64::min);
        println!(
            "{:<24} {:>6} {:>4} {:>4} {:>4} {:>+9.2} {:>+9.2} {:>8} {:>9}",
            name,
            trades.len(),
            count(TradeOutcome::Target),
            count(TradeOutcome::Stop),
            count(TradeOutcome::Flat),
            gross,
            net,
            if trades.is_empty() { "-".into() } else { format!("{:+.2}", net / trades.len() as f64) },
            if trades.is_empty() { "-".into() } else { format!("{:+.2}", worst) },
        );
    }
}

/// `ict_bot scan`: the model over every session, one line per session plus a summary.
fn run_scan(config: &AppConfig, all_1m: Vec<Candle>) {
    let weekly = MarketDataLoader::aggregate_weekly(&all_1m);
    let daily = MarketDataLoader::aggregate_daily(&all_1m);
    let results = scan_all(&all_1m, &weekly, &daily);

    let ny = |t: i64| {
        chrono_tz::America::New_York
            .timestamp_opt(t, 0)
            .single()
            .map(|d| d.format("%H:%M").to_string())
            .unwrap_or_default()
    };
    let opt = |v: Option<f64>| v.map(|x| format!("{x:.2}")).unwrap_or_else(|| "-".into());

    println!(
        "{:<10} {:<4} {:<4} {:>10} {:>10} {:>10}  {:<16} {:<5} {:>5} {:>10} {:>10} {:>10} {:<6} {:>5} {:>8} {:>8}",
        "date", "bias", "week", "draw", "buy_pool", "sell_pool", "sweep", "side", "time", "entry", "stop", "target", "result", "exit", "points", "net"
    );
    let mut rows = vec![
        "date,weekly_bias,week_confirms,daily_draw,buyside_pool,sellside_pool,sweep_time,sweep_level,sweep_side,trade_time,direction,entry,stop,target,outcome,exit_time,exit_price,points,net_points".to_string(),
    ];
    let (mut wins, mut losses, mut flats, mut total, mut net) = (0, 0, 0, 0.0, 0.0);
    for r in &results {
        let bias = match r.weekly_bias {
            DirectionalBias::Bullish => "BULL",
            DirectionalBias::Bearish => "BEAR",
            DirectionalBias::Neutral => "NEUT",
        };
        let sweep = r
            .sweep
            .map(|(t, lvl, buy)| (format!("{} {}", ny(t), if buy { "BSL" } else { "SSL" }), lvl, t))
            .map(|(s, lvl, _)| format!("{s} {lvl:.0}"))
            .unwrap_or_else(|| "-".into());
        let (side, time, entry, stop, target, outcome, exit, pts, net_pts) = match &r.trade {
            Some(t) => {
                match t.outcome {
                    TradeOutcome::Target => wins += 1,
                    TradeOutcome::Stop => losses += 1,
                    TradeOutcome::Flat => flats += 1,
                }
                total += t.points;
                net += t.net_points;
                (
                    if t.is_short { "SHORT" } else { "LONG" },
                    ny(t.time),
                    format!("{:.2}", t.entry),
                    format!("{:.2}", t.stop),
                    format!("{:.2}", t.target),
                    format!("{:?}", t.outcome).to_uppercase(),
                    ny(t.exit_time),
                    format!("{:+.2}", t.points),
                    format!("{:+.2}", t.net_points),
                )
            }
            None => ("-", "-".into(), "-".into(), "-".into(), "-".into(), "-".into(), "-".into(), "-".into(), "-".into()),
        };
        println!(
            "{:<10} {:<4} {:<4} {:>10} {:>10} {:>10}  {:<16} {:<5} {:>5} {:>10} {:>10} {:>10} {:<6} {:>5} {:>8} {:>8}",
            r.date, bias, if r.trade_direction.is_some() { "ok" } else { "no" }, opt(r.daily_draw), opt(r.buyside_pool), opt(r.sellside_pool), sweep, side, time, entry, stop, target, outcome, exit, pts, net_pts
        );
        let t = r.trade.as_ref();
        rows.push(format!(
            "{},{:?},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            r.date,
            r.weekly_bias,
            r.trade_direction.is_some(),
            opt(r.daily_draw),
            opt(r.buyside_pool),
            opt(r.sellside_pool),
            r.sweep.map(|s| ny(s.0)).unwrap_or_default(),
            r.sweep.map(|s| format!("{:.2}", s.1)).unwrap_or_default(),
            r.sweep.map(|s| if s.2 { "buyside" } else { "sellside" }).unwrap_or_default(),
            t.map(|t| ny(t.time)).unwrap_or_default(),
            t.map(|t| if t.is_short { "short" } else { "long" }).unwrap_or_default(),
            t.map(|t| format!("{:.2}", t.entry)).unwrap_or_default(),
            t.map(|t| format!("{:.2}", t.stop)).unwrap_or_default(),
            t.map(|t| format!("{:.2}", t.target)).unwrap_or_default(),
            t.map(|t| format!("{:?}", t.outcome).to_lowercase()).unwrap_or_default(),
            t.map(|t| ny(t.exit_time)).unwrap_or_default(),
            t.map(|t| format!("{:.2}", t.exit_price)).unwrap_or_default(),
            t.map(|t| format!("{:.2}", t.points)).unwrap_or_default(),
            t.map(|t| format!("{:.2}", t.net_points)).unwrap_or_default(),
        ));
    }
    let trades = wins + losses + flats;
    let confirmed = results.iter().filter(|r| r.trade_direction.is_some()).count();
    let swept = results.iter().filter(|r| r.sweep.is_some()).count();
    println!(
        "\n{} sessions | weekly bias confirmed by the forming week on {} | stop hunt on {} | {} trades: {} target, {} stop, {} flat at 16:00 | gross {:+.2} points | after costs {:+.2}{}",
        results.len(),
        confirmed,
        swept,
        trades,
        wins,
        losses,
        flats,
        total,
        net,
        if trades > 0 { format!(" | avg {:+.2} after costs", net / trades as f64) } else { String::new() }
    );
    let m = strategy::params::current();
    println!(
        "Costs: {:.2} pts slippage per side + {:.2} pts commission = {:.2} pts per trade",
        m.slippage_points, m.commission_points, m.round_trip_cost()
    );
    if let Some(out) = &config.out {
        match std::fs::write(out, rows.join("\n") + "\n") {
            Ok(()) => println!("Wrote {}", out.display()),
            Err(e) => eprintln!("Could not write {}: {e}", out.display()),
        }
    }
}

async fn serve(config: AppConfig, all_1m_candles: Vec<Candle>) {
    info!("Initializing replay and ICT engine for {} ({:?})", config.symbol, config.data);

    let weekly_candles_all = MarketDataLoader::aggregate_weekly(&all_1m_candles);
    let daily_candles_all = MarketDataLoader::aggregate_daily(&all_1m_candles);
    info!(
        "Ingested {} 1m bars. Aggregated {} weekly, {} daily bars.",
        all_1m_candles.len(),
        weekly_candles_all.len(),
        daily_candles_all.len()
    );

    let (replay_engine, _) = ReplayEngine::new(
        all_1m_candles.clone(),
        weekly_candles_all.clone(),
        daily_candles_all.clone(),
        &config.start,
    );

    let port = config.port;
    let shared_state = Arc::new(RwLock::new(AppState {
        all_1m_candles,
        weekly_candles_all,
        daily_candles_all,
        marks: Vec::new(),
        sessions: Vec::new(),
        replay_engine: replay_engine.clone(),
        config,
    }));

    // Every session is replayed minute by minute in the background (the same as-of code the chart
    // uses), so the dashboard is usable immediately. Marks are revealed by the chart only as
    // replay time passes them, so this does not leak the future into the replay.
    let scan_state = shared_state.clone();
    tokio::spawn(async move {
        let (all, weekly, daily) = {
            let s = scan_state.read().await;
            (s.all_1m_candles.clone(), s.weekly_candles_all.clone(), s.daily_candles_all.clone())
        };
        let started = std::time::Instant::now();
        let sessions = tokio::task::spawn_blocking(move || scan_all(&all, &weekly, &daily))
            .await
            .unwrap_or_default();
        info!(
            "Replayed {} sessions in {:.1}s: {} with a trade.",
            sessions.len(),
            started.elapsed().as_secs_f64(),
            sessions.iter().filter(|s| s.trade.is_some()).count()
        );
        let mut s = scan_state.write().await;
        s.marks = collect_marks(&sessions);
        s.sessions = sessions;
    });

    // 4. Background Replay Loop
    let bg_state = shared_state.clone();
    tokio::spawn(async move {
        loop {
            let (is_playing, speed) = {
                let s = bg_state.read().await;
                let eng = s.replay_engine.read().await;
                (eng.is_playing, eng.speed)
            };

            if is_playing {
                {
                    let s = bg_state.read().await;
                    let mut eng = s.replay_engine.write().await;
                    eng.step_forward();
                }
                let sleep_ms = ((1000.0 / speed.max(0.1)) as u64).clamp(10, 2000);
                tokio::time::sleep(tokio::time::Duration::from_millis(sleep_ms)).await;
            } else {
                tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
            }
        }
    });

    // 5. Axum Server & Routes
    let app = Router::new()
        .route("/", get(index_handler))
        .route("/config", get(udf_config_handler))
        .route("/symbols", get(udf_symbols_handler))
        .route("/history", get(udf_history_handler))
        .route("/marks", get(udf_marks_handler))
        .route("/time", get(udf_time_handler))
        .route("/api/replay/status", get(replay_status_handler))
        .route("/api/replay/control", post(replay_control_handler))
        .route("/api/ict/levels", get(ict_levels_handler))
        .route("/api/ict/indicators", get(ict_indicators_handler))
        .route("/api/ict/journal", get(ict_journal_handler))
        .route("/api/sessions", get(sessions_handler))
        .route("/ws/replay", get(ws_replay_handler))
        .nest_service("/charting_library", ServeDir::new("charting_library"))
        .layer(CorsLayer::permissive())
        .with_state(shared_state);

    let addr = format!("0.0.0.0:{port}");
    info!("Replay Dashboard and UDF API ready at http://localhost:{port}");
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}

async fn index_handler() -> Html<String> {
    match tokio::fs::read_to_string("public/index.html").await {
        Ok(content) => Html(content),
        Err(_) => Html("<h1>Error: public/index.html not found</h1>".to_string()),
    }
}

async fn udf_config_handler() -> Json<UdfConfig> {
    Json(UdfConfig {
        supports_search: false,
        supports_group_request: false,
        supported_resolutions: vec![
            "1".to_string(),
            "2".to_string(),
            "15".to_string(),
            "60".to_string(),
            "1D".to_string(),
            "1W".to_string(),
        ],
        supports_marks: true,
        supports_timescale_marks: false,
        supports_time: true,
    })
}

async fn udf_symbols_handler(
    State(state): State<Arc<RwLock<AppState>>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Json<UdfSymbol> {
    let s = state.read().await;
    let cfg = &s.config;
    let symbol = params.get("symbol").cloned().unwrap_or_else(|| cfg.symbol.clone());
    let (pricescale, minmov) = cfg.price_scale();
    Json(UdfSymbol {
        name: symbol.clone(),
        ticker: symbol.clone(),
        description: cfg.description.clone(),
        r#type: "futures".to_string(),
        session: "24x7".to_string(),
        exchange: String::new(),
        listed_exchange: String::new(),
        timezone: "America/New_York".to_string(),
        minmov,
        pricescale,
        minmove2: 0,
        fractional: false,
        format: "price".to_string(),
        has_intraday: true,
        intraday_multipliers: vec!["1".to_string(), "2".to_string(), "15".to_string(), "60".to_string()],
        has_daily: true,
        has_weekly_and_monthly: true,
        supported_resolutions: vec![
            "1".to_string(),
            "2".to_string(),
            "15".to_string(),
            "60".to_string(),
            "1D".to_string(),
            "1W".to_string(),
        ],
        has_no_volume: false,
    })
}

#[derive(Serialize)]
pub struct SessionSummary {
    pub date: String,
    pub symbol: String,
    pub weekly_bias: String,
    pub direction: Option<String>,
    pub outcome: Option<String>,
    pub points: Option<f64>,
}

/// Sessions available for replay, newest first, with the trade the model found (if any). The
/// frontend uses this to build its start-point list.
async fn sessions_handler(State(state): State<Arc<RwLock<AppState>>>) -> Json<Vec<SessionSummary>> {
    let s = state.read().await;
    Json(
        s.sessions
            .iter()
            .rev()
            .map(|r| SessionSummary {
                date: r.date.to_string(),
                symbol: s.config.symbol.clone(),
                weekly_bias: format!("{:?}", r.weekly_bias),
                direction: r.trade.as_ref().map(|t| if t.is_short { "short".into() } else { "long".into() }),
                outcome: r.trade.as_ref().map(|t| format!("{:?}", t.outcome).to_lowercase()),
                points: r.trade.as_ref().map(|t| t.points),
            })
            .collect(),
    )
}

/// Bars answering one chart history request, oldest first. `to` is exclusive, as the charting
/// library pages backwards from the oldest bar it already has. The first request ignores `to`
/// and ends at the newest bar: `bars` never go past the replay time, and the chart may round
/// `to` down (e.g. to UTC midnight), which would hide the forming daily candle, stamped at
/// New York midnight (05:00 UTC). The chart asks for at least
/// `count_back` bars: when `[from, to)` holds fewer (a weekend or holiday), older bars are
/// added so it never steps over a stretch of data.
fn select_history_bars(bars: &[Candle], from: i64, to: i64, count_back: i64, first: bool) -> Vec<&Candle> {
    let end = if first {
        bars.len()
    } else {
        bars.partition_point(|c| c.time < to)
    };
    let in_range = bars[..end].partition_point(|c| c.time < from);
    let by_count = end.saturating_sub(count_back.max(0) as usize);
    bars[in_range.min(by_count)..end].iter().collect()
}

async fn udf_history_handler(
    State(state): State<Arc<RwLock<AppState>>>,
    Query(query): Query<HistoryQuery>,
) -> Json<UdfHistoryResponse> {
    let s = state.read().await;

    // Current simulation timestamp: strictly prevents look-ahead
    let current_replay_time = {
        let eng = s.replay_engine.read().await;
        eng.get_status().current_time
    };

    let base_candles = MarketDataLoader::chart_bars(
        &query.resolution,
        &s.all_1m_candles,
        &s.weekly_candles_all,
        &s.daily_candles_all,
        current_replay_time,
    );

    let filtered = select_history_bars(
        &base_candles,
        query.from,
        query.to,
        query.countback.unwrap_or(0),
        query.first_data_request.unwrap_or(false),
    );

    if filtered.is_empty() {
        let next_time = base_candles
            .iter()
            .filter(|c| c.time < query.from)
            .map(|c| c.time)
            .next_back();

        return Json(UdfHistoryResponse {
            s: "no_data".to_string(),
            t: None,
            o: None,
            h: None,
            l: None,
            c: None,
            v: None,
            next_time,
        });
    }

    let t: Vec<i64> = filtered.iter().map(|c| c.time).collect();
    let o: Vec<f64> = filtered.iter().map(|c| c.open).collect();
    let h: Vec<f64> = filtered.iter().map(|c| c.high).collect();
    let l: Vec<f64> = filtered.iter().map(|c| c.low).collect();
    let c: Vec<f64> = filtered.iter().map(|c| c.close).collect();
    let v: Vec<f64> = filtered.iter().map(|c| c.volume).collect();

    Json(UdfHistoryResponse {
        s: "ok".to_string(),
        t: Some(t),
        o: Some(o),
        h: Some(h),
        l: Some(l),
        c: Some(c),
        v: Some(v),
        next_time: None,
    })
}

async fn udf_marks_handler(
    State(state): State<Arc<RwLock<AppState>>>,
) -> Json<UdfMarksResponse> {
    let s = state.read().await;
    let current_replay_time = {
        let eng = s.replay_engine.read().await;
        eng.get_status().current_time
    };

    let mut ids = Vec::new();
    let mut times = Vec::new();
    let mut colors = Vec::new();
    let mut texts = Vec::new();
    let mut labels = Vec::new();
    let mut min_sizes = Vec::new();

    // Only return marks that have occurred up to current replay time
    for m in &s.marks {
        if m.time <= current_replay_time {
            ids.push(m.id);
            times.push(m.time);
            colors.push(m.color.clone());
            texts.push(m.text.clone());
            labels.push(m.label.clone());
            min_sizes.push(m.min_size);
        }
    }

    Json(UdfMarksResponse {
        id: ids,
        time: times,
        color: colors,
        text: texts,
        label: labels,
        min_size: min_sizes,
    })
}

async fn udf_time_handler(
    State(state): State<Arc<RwLock<AppState>>>,
) -> String {
    let state = state.read().await;
    let eng = state.replay_engine.read().await;
    let t = eng.get_status().current_time;
    t.to_string()
}

async fn replay_status_handler(
    State(state): State<Arc<RwLock<AppState>>>,
) -> Json<ReplayStatus> {
    let s = state.read().await;
    let eng = s.replay_engine.read().await;
    Json(eng.get_status())
}

async fn replay_control_handler(
    State(state): State<Arc<RwLock<AppState>>>,
    Json(cmd): Json<ReplayCommand>,
) -> Json<ReplayStatus> {
    let s = state.read().await;
    let mut eng = s.replay_engine.write().await;

    match cmd {
        ReplayCommand::Play => eng.is_playing = true,
        ReplayCommand::Pause => eng.is_playing = false,
        ReplayCommand::SetSpeed(speed) => eng.speed = speed,
        ReplayCommand::Step => {
            eng.is_playing = false;
            eng.step_forward();
        }
        ReplayCommand::Reset => eng.reset(),
        ReplayCommand::SetStartPoint(point) => {
            eng.set_start_point(&point);
        }
    }

    Json(eng.get_status())
}

/// The model's levels at the replay time, plus the trade's exit once it has happened.
#[derive(Serialize)]
struct LevelsResponse {
    #[serde(flatten)]
    levels: DynamicIctLevels,
    trade_exit: Option<SessionTrade>,
}

async fn ict_levels_handler(
    State(state): State<Arc<RwLock<AppState>>>,
) -> Json<LevelsResponse> {
    let s = state.read().await;
    let current_replay_time = {
        let eng = s.replay_engine.read().await;
        eng.get_status().current_time
    };

    let levels = compute_dynamic_ict_levels(
        &s.all_1m_candles,
        &s.weekly_candles_all,
        &s.daily_candles_all,
        current_replay_time,
    );

    let trade_exit = match (levels.signal_time, levels.signal_is_short, levels.signal_entry, levels.signal_sl, levels.signal_tp) {
        (Some(time), Some(is_short), Some(entry), Some(stop), Some(target)) => {
            trade_exit_as_of(&s.all_1m_candles, time, is_short, entry, stop, target, current_replay_time)
        }
        _ => None,
    };

    Json(LevelsResponse { levels, trade_exit })
}

async fn ict_indicators_handler(
    State(state): State<Arc<RwLock<AppState>>>,
) -> Json<Vec<ChartIndicator>> {
    let s = state.read().await;
    let current_replay_time = {
        let eng = s.replay_engine.read().await;
        eng.get_status().current_time
    };

    let levels = compute_dynamic_ict_levels(
        &s.all_1m_candles,
        &s.weekly_candles_all,
        &s.daily_candles_all,
        current_replay_time,
    );

    Json(levels.indicators)
}

async fn ict_journal_handler(
    State(state): State<Arc<RwLock<AppState>>>,
) -> Json<Vec<JournalEvent>> {
    let s = state.read().await;
    let current_replay_time = {
        let eng = s.replay_engine.read().await;
        eng.get_status().current_time
    };

    let levels = compute_dynamic_ict_levels(
        &s.all_1m_candles,
        &s.weekly_candles_all,
        &s.daily_candles_all,
        current_replay_time,
    );

    Json(levels.journal_logs)
}

async fn ws_replay_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<RwLock<AppState>>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws_socket(socket, state))
}

async fn handle_ws_socket(mut socket: WebSocket, state: Arc<RwLock<AppState>>) {
    let mut rx = {
        let s = state.read().await;
        let eng = s.replay_engine.read().await;
        eng.update_tx.subscribe()
    };

    // Send initial status
    let initial_status = {
        let s = state.read().await;
        s.replay_engine.read().await.get_status()
    };
    let initial_msg = json!({
        "type": "status",
        "status": initial_status
    });
    let _ = socket
        .send(Message::Text(serde_json::to_string(&initial_msg).unwrap().into()))
        .await;

    let mut status_ticker = tokio::time::interval(tokio::time::Duration::from_millis(400));

    loop {
        tokio::select! {
            update_res = rx.recv() => {
                match update_res {
                    Ok(bar_update) => {
                        let msg = json!({
                            "type": "bar_update",
                            "bar": bar_update
                        });
                        if socket
                            .send(Message::Text(serde_json::to_string(&msg).unwrap().into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = status_ticker.tick() => {
                let status = {
                    let s = state.read().await;
                    s.replay_engine.read().await.get_status()
                };
                let msg = json!({
                    "type": "status",
                    "status": status
                });
                if socket
                    .send(Message::Text(serde_json::to_string(&msg).unwrap().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            client_msg = socket.recv() => {
                match client_msg {
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bars(times: &[i64]) -> Vec<Candle> {
        times
            .iter()
            .map(|&t| Candle { time: t, open: 1.0, high: 1.0, low: 1.0, close: 1.0, volume: 0.0 })
            .collect()
    }

    fn times(v: Vec<&Candle>) -> Vec<i64> {
        v.into_iter().map(|c| c.time).collect()
    }

    #[test]
    fn history_pages_back_over_a_weekend_without_skipping_bars() {
        // Friday bars 10..=14, nothing over the weekend, Sunday bars 100..=102.
        let b = bars(&[10, 11, 12, 13, 14, 100, 101, 102]);
        // First request: ends at the newest bar (the one forming), even when the chart's `to`
        // is earlier, as it is for a daily candle stamped after the UTC midnight `to`.
        assert_eq!(times(select_history_bars(&b, 99, 102, 3, true)), vec![100, 101, 102]);
        assert_eq!(times(select_history_bars(&b, 99, 101, 3, true)), vec![100, 101, 102]);
        // Next page ends before the oldest bar the chart has; the window itself is the empty
        // weekend, so count_back fills it with Friday's last bars.
        assert_eq!(times(select_history_bars(&b, 50, 100, 3, false)), vec![12, 13, 14]);
        assert_eq!(times(select_history_bars(&b, 5, 12, 3, false)), vec![10, 11]);
        // A wide window returns everything in it, even past count_back.
        assert_eq!(times(select_history_bars(&b, 0, 100, 2, false)), vec![10, 11, 12, 13, 14]);
        // `to` is exclusive on later pages: no duplicate of the bar the chart already has.
        assert_eq!(times(select_history_bars(&b, 13, 14, 0, false)), vec![13]);
        assert!(select_history_bars(&b, 0, 10, 5, false).is_empty());
    }
}
