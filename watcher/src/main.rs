//! hostpulse watcher: receives UDP reports from agents, keeps a short history
//! in memory, and streams it to a web dashboard over a WebSocket.

mod plugins;
mod state;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, State as AxumState};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use clap::Parser;
use serde::Serialize;
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::broadcast;

use plugins::PluginAssets;
use state::{HostMeta, HostSnapshot, Insert, Sample, State};

const INDEX_HTML: &str = include_str!("../static/index.html");

#[derive(Parser, Debug)]
#[command(version, about = "Receive hostpulse agent reports and serve a live dashboard")]
struct Args {
    /// The UDP address for agent reports.
    #[arg(long, env = "HOSTPULSE_UDP", default_value_t = SocketAddr::from(([0, 0, 0, 0], proto::DEFAULT_UDP_PORT)))]
    udp: SocketAddr,

    /// The HTTP address for the dashboard.
    #[arg(long, env = "HOSTPULSE_HTTP", default_value = "0.0.0.0:47530")]
    http: SocketAddr,

    /// How much history to keep in memory, for example 60s, 5m or 1h.
    #[arg(long, env = "HOSTPULSE_HISTORY", default_value = "1m", value_parser = parse_duration)]
    history: Duration,

    /// Remove a host from the dashboard when it sends nothing for this time.
    #[arg(long, env = "HOSTPULSE_FORGET_AFTER", default_value = "1h", value_parser = parse_duration)]
    forget_after: Duration,

    /// Directory of dashboard plugin `.js` and `.css` files.
    #[arg(long, env = "HOSTPULSE_PLUGIN_DIR")]
    plugin_dir: Option<PathBuf>,
}

fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: u64 = num.parse().map_err(|_| format!("bad duration \"{s}\""))?;
    let ms = match unit.trim() {
        "ms" => n,
        "" | "s" => n * 1000,
        "m" => n * 60_000,
        "h" => n * 3_600_000,
        _ => return Err(format!("bad duration unit in \"{s}\" (use ms, s, m or h)")),
    };
    if ms == 0 {
        return Err("duration must be more than zero".into());
    }
    Ok(Duration::from_millis(ms))
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[derive(Clone)]
struct App {
    state: Arc<Mutex<State>>,
    events: broadcast::Sender<Arc<str>>,
    plugins: PluginAssets,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Event<'a> {
    Hello { history_ms: u64, now: u64, hosts: Vec<HostSnapshot<'a>> },
    Sample {
        host: &'a HostMeta,
        sample: &'a Sample,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        plugins: &'a BTreeMap<String, serde_json::Value>,
    },
    Forget { host: &'a str },
}

impl App {
    fn new(history: Duration, forget_after: Duration, plugin_dir: Option<PathBuf>) -> Self {
        let (events, _) = broadcast::channel(1024);
        let state = State::new(history.as_millis() as u64, forget_after.as_millis() as u64);
        let plugins = PluginAssets::new(plugin_dir);
        Self { state: Arc::new(Mutex::new(state)), events, plugins }
    }

    fn hello_json(&self) -> String {
        let state = self.state.lock().unwrap();
        let event = Event::Hello { history_ms: state.history_ms(), now: now_ms(), hosts: state.snapshot() };
        serde_json::to_string(&event).expect("serialize hello")
    }

    fn publish(&self, event: &Event<'_>) {
        if self.events.receiver_count() > 0 {
            let json: Arc<str> = serde_json::to_string(event).expect("serialize event").into();
            let _ = self.events.send(json);
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let udp = UdpSocket::bind(args.udp).await?;
    let http = TcpListener::bind(args.http).await?;
    eprintln!(
        "hostpulse-watcher: UDP {} | dashboard http://{} | history {:?} | forget after {:?}",
        udp.local_addr()?,
        http.local_addr()?,
        args.history,
        args.forget_after
    );
    let app = App::new(args.history, args.forget_after, args.plugin_dir);
    tokio::select! {
        r = serve(app, udp, http) => r?,
        _ = tokio::signal::ctrl_c() => eprintln!("hostpulse-watcher: stop"),
    }
    Ok(())
}

async fn serve(app: App, udp: UdpSocket, http: TcpListener) -> std::io::Result<()> {
    tokio::spawn(receive(app.clone(), udp));
    tokio::spawn(prune(app.clone()));
    let router = Router::new()
        .route("/", get(index))
        .route("/ws", get(ws_upgrade))
        .route("/api/state", get(api_state))
        .route("/api/plugins", get(api_plugins))
        .route("/plugins/{name}", get(plugin_asset))
        .with_state(app);
    axum::serve(http, router).await
}

async fn receive(app: App, udp: UdpSocket) {
    let mut buf = vec![0u8; proto::MAX_DATAGRAM];
    let mut last_warn = 0u64;
    loop {
        let (len, from) = match udp.recv_from(&mut buf).await {
            Ok(v) => v,
            Err(e) => {
                // For example ICMP errors on some platforms. Continue.
                eprintln!("hostpulse-watcher: UDP receive: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let now = now_ms();
        let warn = |msg: String, last_warn: &mut u64| {
            // Write at most one warning each 10 seconds.
            if now >= *last_warn + 10_000 {
                eprintln!("hostpulse-watcher: {msg}");
                *last_warn = now;
            }
        };
        let report = match proto::decode(&buf[..len]) {
            Ok(r) => r,
            Err(e) => {
                warn(format!("drop datagram from {from}: {e}"), &mut last_warn);
                continue;
            }
        };
        let name = report.host.clone();
        let mut state = app.state.lock().unwrap();
        match state.insert(report, from, now) {
            Insert::Accepted => {
                if let Some((host, sample, plugins)) = state.latest(&name) {
                    app.publish(&Event::Sample { host, sample, plugins });
                }
            }
            Insert::OutOfOrder => {}
            Insert::Invalid => warn(format!("drop invalid report from {from}"), &mut last_warn),
            Insert::TooManyHosts => warn(format!("drop report from {from}: too many hosts"), &mut last_warn),
        }
    }
}

async fn prune(app: App) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tick.tick().await;
        let gone = app.state.lock().unwrap().prune(now_ms());
        for host in &gone {
            eprintln!("hostpulse-watcher: forget host \"{host}\"");
            app.publish(&Event::Forget { host });
        }
    }
}

async fn index() -> Response {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], INDEX_HTML)
        .into_response()
}

async fn api_state(AxumState(app): AxumState<App>) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], app.hello_json()).into_response()
}

async fn api_plugins(AxumState(app): AxumState<App>) -> Response {
    let body = serde_json::to_string(&app.plugins.list()).expect("serialize plugin list");
    ([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-cache")], body)
        .into_response()
}

async fn plugin_asset(AxumPath(name): AxumPath<String>, AxumState(app): AxumState<App>) -> Response {
    match app.plugins.load(&name) {
        Some((content_type, bytes)) => (
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, "no-cache"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn ws_upgrade(ws: WebSocketUpgrade, AxumState(app): AxumState<App>) -> Response {
    ws.on_upgrade(move |socket| stream(socket, app))
}

async fn stream(mut socket: WebSocket, app: App) {
    // Subscribe before the snapshot, so that no sample is lost between them.
    let mut events = app.events.subscribe();
    if socket.send(Message::Text(app.hello_json().into())).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            event = events.recv() => {
                let text = match event {
                    Ok(json) => json.to_string(),
                    // The browser is too slow. Send a full snapshot again.
                    Err(broadcast::error::RecvError::Lagged(_)) => app.hello_json(),
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                if socket.send(Message::Text(text.into())).await.is_err() {
                    return;
                }
            }
            msg = socket.recv() => match msg {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn durations() {
        assert_eq!(parse_duration("60"), Ok(Duration::from_secs(60)));
        assert_eq!(parse_duration("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("5m"), Ok(Duration::from_secs(300)));
        assert_eq!(parse_duration("2h"), Ok(Duration::from_secs(7200)));
        assert_eq!(parse_duration("500ms"), Ok(Duration::from_millis(500)));
        assert!(parse_duration("0s").is_err());
        assert!(parse_duration("5d").is_err());
        assert!(parse_duration("abc").is_err());
    }

    async fn get(addr: SocketAddr, path: &str) -> String {
        let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
        tcp.write_all(req.as_bytes()).await.unwrap();
        let mut body = String::new();
        tcp.read_to_string(&mut body).await.unwrap();
        body
    }

    #[tokio::test]
    async fn udp_report_shows_in_api_state() {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let plugin_dir = std::env::temp_dir().join(format!("hostpulse-http-plugins-{nonce}"));
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(plugin_dir.join("box-locks.js"), "export const tag = 'box-locks';").unwrap();

        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let udp_addr = udp.local_addr().unwrap();
        let http_addr = http.local_addr().unwrap();
        tokio::spawn(serve(
            App::new(Duration::from_secs(60), Duration::from_secs(3600), Some(plugin_dir.clone())),
            udp,
            http,
        ));

        let report = proto::Report {
            host: "test-box".into(),
            os: "Linux".into(),
            seq: 1,
            interval_ms: 1000,
            uptime_s: 5,
            cpu_total: 42.0,
            cpu_threads: vec![40.0, 44.0],
            cpu_cores: 1,
            load: [0.5, 0.4, 0.3],
            mem_total: 1000,
            mem_used: 400,
            swap_total: 0,
            swap_used: 0,
            cpu_temp: Some(50.0),
            temps: vec![],
            disks: vec![proto::Disk { mount: "/".into(), total: 1000, used: 600 }],
            plugins: vec![proto::PluginData {
                tag: "box-locks".into(),
                payload: r#"{"mode":"shared","slots":2}"#.into(),
            }],
        };
        let mut buf = Vec::new();
        let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(b"garbage", udp_addr).unwrap();
        sender.send_to(proto::encode(&report, &mut buf).unwrap(), udp_addr).unwrap();

        let mut body = String::new();
        for _ in 0..50 {
            body = get(http_addr, "/api/state").await;
            if body.contains("test-box") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(body.contains("\"type\":\"hello\""), "{body}");
        assert!(body.contains("\"name\":\"test-box\""), "{body}");
        assert!(body.contains("\"threads\":[40.0,44.0]"), "{body}");
        assert!(body.contains("\"mount\":\"/\""), "{body}");
        assert!(body.contains("\"box-locks\":{\"mode\":\"shared\",\"slots\":2}"), "{body}");

        let list = get(http_addr, "/api/plugins").await;
        assert!(list.contains("/plugins/box-locks.js"), "{list}");

        let asset = get(http_addr, "/plugins/box-locks.js").await;
        assert!(asset.contains("200 OK"), "{asset}");
        assert!(asset.contains("text/javascript"), "{asset}");
        assert!(asset.contains("export const tag = 'box-locks';"), "{asset}");

        let missing = get(http_addr, "/plugins/missing.js").await;
        assert!(missing.contains("404"), "{missing}");

        let page = get(http_addr, "/").await;
        assert!(page.contains("hostpulse"), "index page");

        let _ = std::fs::remove_dir_all(&plugin_dir);
    }
}
