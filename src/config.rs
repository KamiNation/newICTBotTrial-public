//! Command-line / environment configuration. Nothing about the instrument, data file or replay
//! date is compiled in: every value can be set per run.
//!
//! ```text
//! ict_bot [serve|scan] [--data PATH] [--data-tz ZONE] [--symbol SYM] [--description TEXT]
//!                      [--tick SIZE] [--start WHEN] [--port N] [--out FILE]
//! ```
//!
//! Each flag also has an environment variable (`ICT_DATA`, `ICT_DATA_TZ`, `ICT_SYMBOL`,
//! `ICT_DESCRIPTION`, `ICT_TICK`, `ICT_START`, `ICT_PORT`); flags win over the environment.

use std::path::{Path, PathBuf};

use chrono_tz::Tz;

pub const USAGE: &str = "\
Usage: ict_bot [serve|scan] [options]

Commands:
  serve (default)   Start the replay dashboard on http://localhost:<port>
  scan              Run the model over every session in the data and print each trade

Options:
  --data PATH         1-minute OHLCV CSV (default: newest .csv in data/)
  --data-tz ZONE      Time zone of timestamps that carry no offset, e.g. UTC or
                      America/New_York (default: UTC)
  --symbol SYM        Chart symbol name (default: NQ)
  --description TEXT  Chart symbol description (default: E-mini Nasdaq-100 Futures)
  --tick SIZE         Minimum price increment (default: 0.25)
  --start WHEN        Replay start: latest (default), first, YYYY-MM-DD (08:00 New York that
                      day) or \"YYYY-MM-DD HH:MM\" (New York time)
  --port N            Dashboard port (default: 3000)
  --out FILE          scan: also write the results as CSV to FILE
  -h, --help          Show this help
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Serve,
    Scan,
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
                "-h" | "--help" | "help" => return Err(USAGE.to_string()),
                "--data" => data = Some(PathBuf::from(value()?)),
                "--data-tz" => data_tz = value()?,
                "--symbol" => symbol = value()?,
                "--description" => description = value()?,
                "--tick" => tick = value()?,
                "--start" => start = value()?,
                "--port" => port = value()?,
                "--out" => out = Some(PathBuf::from(value()?)),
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

        Ok(Self { command, data, data_tz, symbol, description, tick, start, port, out })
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
    fn rejects_bad_input() {
        assert!(parse(&["--data", "x.csv", "--data-tz", "Mars/Olympus"]).is_err());
        assert!(parse(&["--data", "x.csv", "--bogus"]).is_err());
        assert!(parse(&["--data"]).is_err());
    }
}
