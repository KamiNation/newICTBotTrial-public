//! Command-line / environment configuration. Nothing about the instrument, data file or replay
//! date is compiled in: every value can be set per run.
//!
//! ```text
//! ict_bot [serve|scan|sensitivity] [--data PATH] [--data-tz ZONE] [--symbol SYM]
//!         [--description TEXT] [--tick SIZE] [--start WHEN] [--port N] [--out FILE]
//!         [model settings: --stop --bias --slippage --commission --sweep-depth-bps
//!          --fvg-min-atr --sl-buffer-atr --window-end]
//! ```
//!
//! Each flag also has an environment variable (`ICT_DATA`, `ICT_DATA_TZ`, `ICT_SYMBOL`,
//! `ICT_DESCRIPTION`, `ICT_TICK`, `ICT_START`, `ICT_PORT`); flags win over the environment.

use std::path::{Path, PathBuf};

use chrono_tz::Tz;

use crate::strategy::params::{parse_bias_override, ModelParams, StopPlacement};

pub const USAGE: &str = "\
Usage: ict_bot [serve|scan|sensitivity] [options]

Commands:
  serve (default)   Start the replay dashboard on http://localhost:<port>
  scan              Run the model over every session in the data and print each trade
  check             Check a data file: coverage, gaps, tick size, time zone and whether
                    bars are stamped at their open or close
  sensitivity       Re-run the scan with each model setting moved down and up, to see
                    whether the results depend on the exact values chosen

Options:
  --data PATH         1-minute OHLCV CSV (default: newest .csv in data/)
  --data-tz ZONE      Time zone of timestamps that carry no offset, e.g. UTC or
                      America/New_York (default: UTC)
  --symbol SYM        Chart symbol name (default: NQ)
  --description TEXT  Chart symbol description (default: E-mini Nasdaq-100 Futures)
  --tick SIZE         Minimum price increment (default: 0.25)
  --bar-time open|close  Whether each timestamp is the bar's open (default) or its close;
                      close-stamped files (first bar of a session at 18:01) are shifted
                      back one minute
  --start WHEN        Replay start: latest (default), first, YYYY-MM-DD (08:00 New York that
                      day) or \"YYYY-MM-DD HH:MM\" (New York time)
  --port N            Dashboard port (default: 3000)
  --out FILE          scan: also write the results as CSV to FILE
  -h, --help          Show this help

Model settings (the video does not give these; defaults in brackets):
  --stop leg|fvg          Stop beyond the whole sweep leg, or ICT's tighter stop beyond the
                          candles that formed the fair value gap [leg]
  --bias DATE=DIR         Set the weekly bias yourself for the week containing DATE, e.g.
                          --bias 2022-01-17=bearish (DIR: bearish, bullish or neutral).
                          Repeat for more weeks. The forming week must still confirm it.
  --slippage POINTS       Slippage per side [0.25]
  --commission POINTS     Commission per round trip, in points [0.25]
  --sweep-depth-bps N     How far price must trade through a stop pool to count as a
                          sweep, in basis points of price [3]
  --fvg-min-atr N         Smallest fair value gap, as a fraction of ATR [0.08]
  --sl-buffer-atr N       Stop buffer, as a fraction of ATR [0.20]
  --window-end HH:MM      End of the New York morning window [12:00]
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Serve,
    Scan,
    Sensitivity,
    Check,
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub command: Command,
    pub data: PathBuf,
    pub data_tz: Tz,
    pub symbol: String,
    pub description: String,
    pub tick: f64,
    pub start: String,
    pub port: u16,
    pub out: Option<PathBuf>,
    pub model: ModelParams,
    /// Timestamps mark the bar's close (shift back one bar on load).
    pub bar_close_stamped: bool,
}

impl AppConfig {
    /// Parses `args` (without the program name). Returns `Err` with a message on bad input,
    /// or `Err(USAGE)` when help was asked for.
    pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Self, String> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());

        let mut command = Command::Serve;
        let mut data = env("ICT_DATA").map(PathBuf::from);
        let mut data_tz = env("ICT_DATA_TZ").unwrap_or_else(|| "UTC".into());
        let mut symbol = env("ICT_SYMBOL").unwrap_or_else(|| "NQ".into());
        let mut description = env("ICT_DESCRIPTION").unwrap_or_else(|| "E-mini Nasdaq-100 Futures".into());
        let mut tick = env("ICT_TICK").unwrap_or_else(|| "0.25".into());
        let mut start = env("ICT_START").unwrap_or_else(|| "latest".into());
        let mut port = env("ICT_PORT").unwrap_or_else(|| "3000".into());
        let mut out = None;
        let mut model = ModelParams::default();
        let mut bar_close_stamped = env("ICT_BAR_TIME").map_or(false, |v| v.eq_ignore_ascii_case("close"));
        let mut overrides = std::collections::BTreeMap::new();
        let num = |flag: &str, v: String| -> Result<f64, String> {
            v.parse::<f64>().ok().filter(|x| x.is_finite() && *x >= 0.0).ok_or_else(|| format!("Invalid {flag} '{v}'"))
        };

        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            let (flag, inline) = match arg.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
                _ => (arg.clone(), None),
            };
            let mut value = || inline.clone().or_else(|| it.next()).ok_or_else(|| format!("{flag} needs a value"));
            match flag.as_str() {
                "serve" => command = Command::Serve,
                "scan" => command = Command::Scan,
                "sensitivity" => command = Command::Sensitivity,
                "check" => command = Command::Check,
                "--bar-time" => {
                    bar_close_stamped = match value()?.to_ascii_lowercase().as_str() {
                        "open" => false,
                        "close" => true,
                        v => return Err(format!("Invalid --bar-time '{v}' (use open or close)")),
                    }
                }
                "-h" | "--help" | "help" => return Err(USAGE.to_string()),
                "--data" => data = Some(PathBuf::from(value()?)),
                "--data-tz" => data_tz = value()?,
                "--symbol" => symbol = value()?,
                "--description" => description = value()?,
                "--tick" => tick = value()?,
                "--start" => start = value()?,
                "--port" => port = value()?,
                "--out" => out = Some(PathBuf::from(value()?)),
                "--stop" => {
                    model.stop = match value()?.to_ascii_lowercase().as_str() {
                        "leg" | "sweep" | "sweep-leg" => StopPlacement::SweepLeg,
                        "fvg" | "tight" => StopPlacement::FvgCandles,
                        v => return Err(format!("Invalid --stop '{v}' (use leg or fvg)")),
                    }
                }
                "--bias" => {
                    let (week, bias) = parse_bias_override(&value()?)?;
                    overrides.insert(week, bias);
                }
                "--slippage" => model.slippage_points = num(&flag, value()?)?,
                "--commission" => model.commission_points = num(&flag, value()?)?,
                "--sweep-depth-bps" => model.min_sweep_depth_bps = num(&flag, value()?)?,
                "--fvg-min-atr" => model.fvg_min_atr = num(&flag, value()?)?,
                "--sl-buffer-atr" => model.sl_buffer_atr = num(&flag, value()?)?,
                "--window-end" => model.window_end_min = parse_hhmm(&value()?)?,
                other => return Err(format!("Unknown argument '{other}'\n\n{USAGE}")),
            }
        }

        let data = match data {
            Some(p) => p,
            None => default_data_file(Path::new("data"))
                .ok_or_else(|| "No data file: pass --data PATH or put a 1-minute CSV in data/".to_string())?,
        };
        let data_tz: Tz = data_tz.parse().map_err(|_| format!("Unknown time zone '{data_tz}'"))?;
        let tick: f64 = tick.parse().ok().filter(|t: &f64| *t > 0.0).ok_or_else(|| format!("Invalid --tick '{tick}'"))?;
        let port: u16 = port.parse().map_err(|_| format!("Invalid --port '{port}'"))?;

        model.bias_overrides = std::sync::Arc::new(overrides);

        Ok(Self { command, data, data_tz, symbol, description, tick, start, port, out, model, bar_close_stamped })
    }

    /// TradingView `pricescale` / `minmov` for the tick size (0.25 -> 100 / 25).
    pub fn price_scale(&self) -> (i32, i32) {
        let mut scale = 1i64;
        while scale < 1_000_000 && ((self.tick * scale as f64).round() - self.tick * scale as f64).abs() > 1e-9 {
            scale *= 10;
        }
        (scale as i32, (self.tick * scale as f64).round() as i32)
    }
}

/// `HH:MM` as minutes after midnight; the window must end after it opens (08:30).
fn parse_hhmm(v: &str) -> Result<u32, String> {
    let bad = || format!("Invalid --window-end '{v}' (use HH:MM, after 08:30)");
    let (h, m) = v.split_once(':').ok_or_else(bad)?;
    let (h, m): (u32, u32) = (h.parse().map_err(|_| bad())?, m.parse().map_err(|_| bad())?);
    let min = h * 60 + m;
    if h > 23 || m > 59 || min <= 8 * 60 + 30 {
        return Err(bad());
    }
    Ok(min)
}

/// The most recently modified `.csv` in `dir`, so dropping in a fresh export is enough.
fn default_data_file(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().map_or(false, |x| x.eq_ignore_ascii_case("csv")))
        .max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<AppConfig, String> {
        AppConfig::parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn flags_and_defaults() {
        let c = parse(&["scan", "--data", "x.csv", "--data-tz=America/New_York", "--tick", "0.25", "--port", "8080"]).unwrap();
        assert_eq!(c.command, Command::Scan);
        assert_eq!(c.data, PathBuf::from("x.csv"));
        assert_eq!(c.data_tz, chrono_tz::America::New_York);
        assert_eq!(c.port, 8080);
        assert_eq!(c.price_scale(), (100, 25));
    }

    #[test]
    fn price_scale_for_other_ticks() {
        let mut c = parse(&["--data", "x.csv", "--tick", "1"]).unwrap();
        assert_eq!(c.price_scale(), (1, 1));
        c.tick = 0.1;
        assert_eq!(c.price_scale(), (10, 1));
        c.tick = 0.00005;
        assert_eq!(c.price_scale(), (100000, 5));
    }

    #[test]
    fn model_settings() {
        let c = parse(&[
            "sensitivity", "--data", "x.csv", "--stop", "fvg", "--bias", "2022-01-19=bearish",
            "--slippage", "0.5", "--commission=1", "--sweep-depth-bps", "5", "--window-end", "11:00",
        ])
        .unwrap();
        assert_eq!(c.command, Command::Sensitivity);
        assert_eq!(c.model.stop, StopPlacement::FvgCandles);
        assert_eq!(c.model.bias_overrides.len(), 1);
        assert_eq!(c.model.round_trip_cost(), 2.0);
        assert_eq!(c.model.min_sweep_depth_bps, 5.0);
        assert_eq!(c.model.window_end_min, 11 * 60);
        assert!(parse(&["--data", "x.csv", "--stop", "wide"]).is_err());
        assert!(parse(&["--data", "x.csv", "--window-end", "08:00"]).is_err());
        assert!(parse(&["--data", "x.csv", "--slippage", "-1"]).is_err());
    }

    #[test]
    fn check_command_and_bar_time() {
        let c = parse(&["check", "--data", "x.csv", "--bar-time", "close"]).unwrap();
        assert_eq!(c.command, Command::Check);
        assert!(c.bar_close_stamped);
        assert!(!parse(&["--data", "x.csv", "--bar-time", "open"]).unwrap().bar_close_stamped);
        assert!(parse(&["--data", "x.csv", "--bar-time", "middle"]).is_err());
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse(&["--data", "x.csv", "--data-tz", "Mars/Olympus"]).is_err());
        assert!(parse(&["--data", "x.csv", "--bogus"]).is_err());
        assert!(parse(&["--data"]).is_err());
    }
}
