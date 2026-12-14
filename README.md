# ICT 2022 Mentorship - Episode 2 Bot & Real-Time Replay Engine

A decoupled, high-performance trading engine and market replay architecture built in **Rust** with an interactive **TradingView Charting Library** frontend dashboard.

Designed following the exact multi-timeframe ICT methodology taught in **Episode 2 of the 2022 ICT Mentorship**, engineered to serve as a modular, reusable template across all 42 mentorship episodes.

---

## 🏛 Architecture: Decoupled Systems

The application strictly separates **Market Data Ingestion & Live Replay** from the **Strategy Engine**:

```
┌─────────────────────────────────────────────────────────────┐
│                       SYSTEM 1                              │
│       Data Replay & Real-Time Candle Formation Engine       │
│                                                             │
│  - Ingests any 1m OHLCV CSV (MT, TradingView, NinjaTrader)  │
│  - Converts UTC to America/New_York (EST)                   │
│  - Aggregates multi-timeframe candles (1W, 1D, 1h, 15m, 2m) │
│  - Streams bars via WebSocket (/ws/replay) into TradingView │
│  - Live Replay Controls: Play, Pause, Step, Speed (1x-50x)  │
└──────────────────────────────┬──────────────────────────────┘
                               │ (Streams live bar updates)
                               ▼
┌─────────────────────────────────────────────────────────────┐
│                       SYSTEM 2                              │
│               ICT Top-Down Strategy Engine                  │
│                                                             │
│  - Layer 1: Weekly Directional Bias (Seasonality & Tone)    │
│  - Layer 2: Daily Draw on Liquidity (Old Swing Lows/Stops)  │
│  - Layer 3: Hourly Range Framing & Sucker Drop Inducement   │
│  - Layer 4: 15-Minute Stop Hunt & Liquidity Sweep           │
│  - Layer 5: 2-Minute BMS/MSS + FVG Entry (long or short)    │
│  - Real-Time Trade Marking & Execution Plotting             │
└─────────────────────────────────────────────────────────────┘
```

---

## 🚀 Getting Started

### Prerequisites
* [Rust](https://www.rust-lang.org/) (Cargo 1.80+)
* 1-minute OHLCV CSV data in `data/` (any instrument; the bundled file is NQ, Oct 2021 - Mar 2022)
* **TradingView Charting Library:**
  Due to TradingView's proprietary licensing terms, the Charting Library assets are not distributed in this repository. To enable the interactive frontend chart:
  1. Obtain access to the official [TradingView Charting Library](https://www.tradingview.com/HTML5-stock-forex-bitcoin-charting-library/).
  2. Copy your licensed `charting_library/` folder directly into the root directory of this project.

### Running the Application

```bash
git clone git@github.com:KamiNation/newICTBotTrial-public.git
cd newICTBotTrial-public

# Dashboard on http://localhost:3000, replaying the latest session in the newest CSV in data/
cargo run --release

# Run the model over every session in the data and print each trade (ICT's Episode 2 homework)
cargo run --release -- scan --out scan.csv

# Re-run the scan with each model setting moved down and up, side by side
cargo run --release -- sensitivity
```

Nothing about the instrument, contract or date is built in. Point the bot at any 1-minute export:

```bash
# A TradingView export (Unix timestamps), replaying a specific day
cargo run --release -- --data data/NQ1!_1m.csv --start 2025-06-13

# An exchange-local export (no offset in the timestamps)
cargo run --release -- scan --data data/nq_ninja.csv --data-tz America/New_York

# Check a new file before trusting a scan: time zone, bar stamping, tick size, gaps
cargo run --release -- check --data data/nq_ninja.csv --data-tz America/New_York
```

`check` reports how many prices sit on the tick (CFD or broker data usually doesn't, and should not be used), whether bars appear during the 17:00–18:00 CME halt (a wrong `--data-tz`), whether the file stamps bars at their open or close, missing morning minutes and price jumps over 1%. It tells you which flag to add if something looks off.

| Option | Default | Meaning |
| :--- | :--- | :--- |
| `--data PATH` | newest `.csv` in `data/` | 1-minute OHLCV file |
| `--data-tz ZONE` | `UTC` | Zone for timestamps without an offset (`America/New_York` for exchange-local exports) |
| `--start WHEN` | `latest` | Replay start: `latest`, `first`, `YYYY-MM-DD` (08:00 New York) or `"YYYY-MM-DD HH:MM"` |
| `--symbol`, `--description` | `NQ`, `E-mini Nasdaq-100 Futures` | Chart labels |
| `--tick SIZE` | `0.25` | Minimum price increment (sets chart price scale) |
| `--port N` | `3000` | Dashboard port |
| `--bar-time open\|close` | `open` | Whether each timestamp is the bar's open or its close (`check` tells you) |
| `--out FILE` | | `scan` only: also write results as CSV |

**Model settings.** The video does not give these numbers, so they are options. They apply to `serve`, `scan` and `sensitivity` alike.

| Option | Default | Meaning |
| :--- | :--- | :--- |
| `--stop leg\|fvg` | `leg` | Stop beyond the whole sweep leg, or ICT's tighter stop just beyond the candles that formed the fair value gap |
| `--bias DATE=DIR` | from the chart | Set the weekly bias yourself for the week containing `DATE` (`bearish`, `bullish` or `neutral`), e.g. `--bias 2022-01-17=bearish`. Repeat for more weeks. Use it for reasons the chart cannot show (Fed, earnings, seasonality). The forming week must still agree before a trade is taken |
| `--slippage POINTS` | `0.25` | Slippage per side |
| `--commission POINTS` | `0.25` | Commission per round trip, in points |
| `--sweep-depth-bps N` | `3` | How far price must trade through a stop pool to count as a raid or sweep (basis points of price) |
| `--fvg-min-atr N` | `0.08` | Smallest fair value gap, as a fraction of ATR |
| `--sl-buffer-atr N` | `0.20` | Stop buffer, as a fraction of ATR |
| `--window-end HH:MM` | `12:00` | End of the New York morning window |

`scan` reports every trade before and after costs (slippage on both sides plus commission).

Each option can also be set with an environment variable: `ICT_DATA`, `ICT_DATA_TZ`, `ICT_START`, `ICT_SYMBOL`, `ICT_DESCRIPTION`, `ICT_TICK`, `ICT_PORT`.

**Accepted CSV layouts:** comma, tab or semicolon separated; header row optional (columns found by name: `time`/`date`/`datetime`/`timestamp`, `open`, `high`, `low`, `close`, `volume`, or split `Date` + `Time` columns). Timestamps may be Unix seconds or milliseconds, ISO 8601 with an offset, or plain date-times (`2024.03.01 14:30:00`, `2024-03-01 14:30`, `03/01/2024 09:30`, `20240301 093000`, ...). Continuous-contract exports (e.g. TradingView `NQ1!`) work as they are.

### How a session is evaluated

The bot never looks at a finished candle before it has finished. At any replay minute it sees exactly what a TradingView chart would show at that minute: completed candles, plus the weekly and daily candles **still forming**, rebuilt from the 1-minute bars printed so far. 2-minute structure only uses completed 2-minute candles. `scan` uses the same code: it replays every session minute by minute and takes the first minute a signal exists.

Top-down, each layer gates the next:

1. **Weekly:** bias from the completed weeks. Setups are allowed only while the **forming week agrees** with it (bearish bias: the week is trading below its open, so shorts only; bullish: above its open, so longs only). Otherwise the bot stands aside.
2. **Daily:** there must be a draw on liquidity in that direction (nearest unraided old daily low for shorts, high for longs).
3. **1 hour:** the overnight range, 18:00 the evening before to 08:30 New York.
4. **15 minute:** its high is the buy-stop pool, its low the sell-stop pool. The opposite pool must be raided first (the "sucker drop"), then the pool in the trade's direction swept, inside 08:30 to the window end (12:00 by default).
5. **2 minute:** a market structure shift and a fair value gap in premium (shorts) or discount (longs). Entry on the return into the gap, filled before the window ends. Stop beyond the sweep leg (or, with `--stop fvg`, beyond the candles that formed the gap). Target: the nearest untouched opposing imbalance beyond the 50% level, else the nearest untaken intraday swing low/high there (the "opposite low/high"), else the day's range low/high. Targets stay inside the day's range.

`scan` walks each trade forward on 1-minute bars: target first, stop first (a bar touching both counts as a stop), or flat at 16:00.

**Startup walkthrough:** the dashboard opens on the weekly chart and steps down 1W → 1D → 1h → 15m → 2m, explaining the decision at each level as of the replay time, then starts the 2-minute replay. Use **⤵ Top-down** to run it again at any time.

The Episode 2 trade itself (Friday 21 Jan 2022, short around 14,811, covered at 14,677) is kept as a regression test in `src/strategy/ep2_regression.rs`. The model has no knowledge of that date; the tests check that the minute-by-minute scan finds the trade on its own.

---

## 🎮 Replay Toolbar Controls

| Control | Action |
| :--- | :--- |
| **Start Point** | Any session in the data (each labelled with the trade the model found), the latest session, or the first bar |
| **⤵ Top-down** | Walk Weekly → Daily → 1h → 15m → 2m at the current replay time, then play |
| **Play / Pause** | Toggle continuous real-time bar-by-bar candlestick formation |
| **Step** | Advance by 1 minute to observe bar dynamics tick-by-tick |
| **Reset** | Return to the selected start point |
| **Speed (1x – 50x)** | Accelerate or slow down the playback feed |
| **Status Bar** | Displays current New York clock and active price |

---

## 📂 Project Structure

```text
├── data/                                 # 1-minute market data (CSV)
│   └── NQ_1m_Oct21_Mar22.csv             # Sample data: CME E-mini Nasdaq-100 1m, Oct 2021 - Mar 2022
├── episodes/                             # Mentorship Episode Transcripts
│   └── episode_02/
│       ├── 2022_ICT_Mentorship_Episode_2__@studyICT.json
│       └── 2022_ICT_Mentorship_Episode_2__@studyICT.txt
├── public/                               # Frontend Dashboard
│   └── index.html                        # TradingView Chart + Replay Controls
├── charting_library/                     # TradingView Charting Library static assets (User provided, .gitignored)
└── src/                                  # Rust Bot & Engine
    ├── main.rs                           # Axum server, WebSocket broker, UDF endpoints & `scan` command
    ├── config.rs                         # Command-line / environment options
    ├── types.rs                          # Data models (Candle, Bias, FVG, MSS, ReplayStatus)
    ├── data/                             # System 1: Ingestion & Bar Replay
    │   ├── mod.rs
    │   ├── loader.rs                     # CSV parser, timezone converter, MTF aggregator
    │   └── replay.rs                     # Bar-by-bar real-time replay controller
    └── strategy/                         # System 2: 5-Layer Strategy Pipeline
        ├── mod.rs
        ├── bias.rs                       # Layer 1 & 2: Weekly Bias & Daily DOL
        ├── sessions.rs                   # Layer 3: Hourly Range & Sucker Drop
        ├── liquidity.rs                  # Layer 4: 15m Stop Hunt
        ├── scan.rs                       # Runs the model over every session & resolves trades
        ├── params.rs                     # Model settings not given in the video, trading costs, manual weekly bias
        ├── ep2_regression.rs             # Episode 2 ground-truth tests
        └── execution.rs                  # Layer 5: 2m BMS + FVG Trigger
```
