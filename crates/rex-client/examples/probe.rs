//! Exercise a Rex server from the command line.
//!
//! ```text
//! probe <endpoint> list
//! probe <endpoint> new [label]               # create a session, print its id
//! probe <endpoint> dump <session> <secs> <out>  # stream the active block to a file
//! probe <endpoint> type <session> <text>     # type into the focused block
//! probe <endpoint> destroy <session>
//! ```
use std::time::Duration;

use rex_client::*;
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber_init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ep: Endpoint = args.first().ok_or("usage: probe <endpoint> <cmd>")?.parse()?;
    let connector = Connector::new(ep);
    let info = ClientInfo { kind: "cli".into(), ..ClientInfo::app("openrex-probe", env!("CARGO_PKG_VERSION")) };
    let (client, mut events) = ControlClient::connect(&connector, &info, None).await?;
    eprintln!("connected as {:?}", client.client_id());
    match args.get(1).map(String::as_str) {
        Some("list") => {
            for s in client.list_sessions().await? {
                println!("{}\t{}", s.session_id, s.label);
            }
        }
        Some("new") => {
            let r = client.create_session(args.get(2).map(String::as_str)).await?;
            println!("{}", r.session_id);
        }
        Some("destroy") => {
            client.attach(&args[2]).await?;
            client.call("session.destroy", json!({"session_id": args[2]})).await?;
        }
        Some("paste") => {
            let sid = &args[2];
            let (_, view) = client.attach(sid).await?;
            let block = view.active_window().and_then(|w| w.focused_block_id.clone()).ok_or("no block")?;
            client.paste(sid, &block, &args[3]).await?;
        }
        Some("type") => {
            let sid = &args[2];
            let (_, view) = client.attach(sid).await?;
            let block = view.active_window().and_then(|w| w.focused_block_id.clone()).ok_or("no block")?;
            client.write(sid, &block, &args[3]).await?;
        }
        Some("dump") => {
            let sid = &args[2];
            let secs: u64 = args[3].parse()?;
            let (seq, view) = client.attach(sid).await?;
            eprintln!("attached at seq {seq}, revision {}", view.revision);
            let block = view.active_window().and_then(|w| w.focused_block_id.clone()).ok_or("no block")?;
            let ticket = client.data_connect_terminal(sid, &block).await?;
            let mut stream = DataStream::open(&connector, &ticket.ticket, TERMINAL_SUBPROTOCOL).await?;
            eprintln!("data welcome: {:?}", stream.welcome());
            std::fs::write(format!("{}.nonce", args[4]), stream.welcome().nonce.to_string())?;
            let mut out = Vec::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
            loop {
                tokio::select! {
                    c = stream.next_chunk() => match c {
                        Ok(b) => { eprintln!("chunk {} bytes", b.len()); out.extend_from_slice(&b); }
                        Err(e) => { eprintln!("stream ended: {e:?}"); break; }
                    },
                    Some(ev) = events.recv() => eprintln!("event: {ev:?}"),
                    _ = tokio::time::sleep_until(deadline) => break,
                }
            }
            std::fs::write(&args[4], &out)?;
            eprintln!("wrote {} bytes", out.len());
            stream.close().await;
        }
        _ => return Err("unknown command".into()),
    }
    client.close();
    Ok(())
}

fn tracing_subscriber_init() {}
