//! OpenRex: an open source Rex client.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::time::Duration;

use clap::Parser;
use openrex::{headless, init_logging, window};

/// An open source client for the Rex terminal multiplexer.
#[derive(Parser, Debug)]
#[command(version, about)]
struct Args {
    /// The server to connect to: `ssh://[user@]host[:port]`, a host or
    /// ssh_config alias, or `unix:///path/to/server.sock`. Without one, a
    /// launcher asks.
    server: Option<String>,

    /// Open this session (an ID or a label) right away.
    #[arg(short, long)]
    session: Option<String>,

    /// Create a new session right away.
    #[arg(short, long, conflicts_with = "session")]
    new: bool,

    /// Don't open a window: connect, wait, save a screenshot to this file,
    /// print each terminal's text, and exit.
    #[arg(long, value_name = "PNG", requires = "server")]
    screenshot: Option<std::path::PathBuf>,

    /// Like --screenshot, but only print each terminal's text.
    #[arg(long, requires = "server")]
    dump_text: bool,

    /// Headless window size, as WIDTHxHEIGHT.
    #[arg(long, default_value = "1000x640")]
    size: String,

    /// Headless: milliseconds to wait after the terminals appear.
    #[arg(long, default_value_t = 1500)]
    wait_ms: u64,

    /// Headless: text to type once the terminals appear (`\n` presses Enter).
    #[arg(long = "type")]
    type_text: Option<String>,
}

fn main() -> anyhow::Result<()> {
    init_logging();
    let args = Args::parse();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("openrex-net")
        .build()?;

    let result = if args.screenshot.is_some() || args.dump_text {
        let (w, h) = args
            .size
            .split_once('x')
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .ok_or_else(|| anyhow::anyhow!("--size must look like 1000x640"))?;
        headless::run(
            rt.handle().clone(),
            headless::Shot {
                server: args.server.clone().unwrap(),
                session: args.session.clone(),
                new_session: args.new,
                size: (w, h),
                out: args.screenshot.clone(),
                wait: Duration::from_millis(args.wait_ms),
                type_text: args.type_text.map(|t| t.replace("\\n", "\n")),
                scale: 1.0,
            },
        )
    } else {
        window::run(
            rt.handle().clone(),
            window::Startup {
                server: args.server,
                session: args.session,
                new_session: args.new,
            },
        )
    };
    rt.shutdown_timeout(Duration::from_millis(500));
    result
}
