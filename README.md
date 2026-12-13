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
```

Nothing about the instrument, contract or date is built in. Point the bot at any 1-minute export:

```bash
# A TradingView export (Unix timestamps), replaying a specific day
cargo run --release -- --data data/NQ1!_1m.csv --start 2025-06-13

# An exchange-local export (no offset in the timestamps)
cargo run --release -- scan --data data/nq_ninja.csv --data-tz America/New_York
```

| Option | Default | Meaning |
| :--- | :--- | :--- |
| `--data PATH` | newest `.csv` in `data/` | 1-minute OHLCV file |
| `--data-tz ZONE` | `UTC` | Zone for timestamps without an offset (`America/New_York` for exchange-local exports) |
| `--start WHEN` | `latest` | Replay start: `latest`, `first`, `YYYY-MM-DD` (08:00 New York) or `"YYYY-MM-DD HH:MM"` |
| `--symbol`, `--description` | `NQ`, `E-mini Nasdaq-100 Futures` | Chart labels |
| `--tick SIZE` | `0.25` | Minimum price increment (sets chart price scale) |
| `--port N` | `3000` | Dashboard port |
| `--out FILE` | | `scan` only: also write results as CSV |

Each option can also be set with an environment variable: `ICT_DATA`, `ICT_DATA_TZ`, `ICT_START`, `ICT_SYMBOL`, `ICT_DESCRIPTION`, `ICT_TICK`, `ICT_PORT`.

**Accepted CSV layouts:** comma, tab or semicolon separated; header row optional (columns found by name: `time`/`date`/`datetime`/`timestamp`, `open`, `high`, `low`, `close`, `volume`, or split `Date` + `Time` columns). Timestamps may be Unix seconds or milliseconds, ISO 8601 with an offset, or plain date-times (`2024.03.01 14:30:00`, `2024-03-01 14:30`, `03/01/2024 09:30`, `20240301 093000`, ...). Continuous-contract exports (e.g. TradingView `NQ1!`) work as they are.

### How a session is evaluated

For every trading day the bot rebuilds ICT's Episode 2 top-down process using only data that existed at the time:

1. **Weekly bias** from the last completed weekly candle (CME session weeks, Sunday 18:00 to Friday 17:00 New York).
2. **Daily draw on liquidity**: the nearest unraided old daily low (bearish) or high (bullish), as of 08:29 New York.
3. **Overnight range** (18:00 the evening before to 08:30): its high is the buy-stop pool, its low the sell-stop pool.
4. **Stop hunt** in the 08:30-12:00 window: the opposite pool is raided first (the "sucker drop"), then the pool in the direction of the trade is swept.
5. **2-minute market structure shift + fair value gap** in premium (shorts) or discount (longs); entry on the return into the gap, stop beyond the sweep leg, target the top of the nearest untouched opposing imbalance beyond the 50% level.

`scan` then walks each trade forward on 1-minute bars: target first, stop first (a bar touching both counts as a stop), or flat at 16:00.

The Episode 2 trade itself (Friday 21 Jan 2022, short around 14,811, covered at 14,677) is kept as a regression test in `src/strategy/ep2_regression.rs`. The model has no knowledge of that date; the test checks that the generic scan finds the trade on its own.

---

## 🎮 Replay Toolbar Controls

| Control | Action |
| :--- | :--- |
| **Start Point** | Any session in the data (each labelled with the trade the model found), the latest session, or the first bar |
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
        ├── ep2_regression.rs             # Episode 2 ground-truth tests
        └── execution.rs                  # Layer 5: 2m BMS + FVG Trigger
```
