use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

/// One request the fake Remote API received.
struct Received {
    request_line: String,
    authorization: String,
    body: serde_json::Value,
}

/// A pretend Remote API that answers every request with `status` and `body`
/// and reports each request on the returned channel.
fn fake_remote(status: u16, body: &'static str) -> (String, mpsc::Receiver<Received>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let (mut length, mut authorization) = (0usize, String::new());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
                if lower.starts_with("authorization:") {
                    authorization = line["authorization:".len()..].trim().to_string();
                }
            }
            let mut raw = vec![0u8; length];
            reader.read_exact(&mut raw).unwrap();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = tx.send(Received {
                request_line: request_line.trim().to_string(),
                authorization,
                body: serde_json::from_slice(&raw).unwrap_or(serde_json::Value::Null),
            });
        }
    });
    (url, rx)
}

fn api(kind: &str, url: &str, heartbeat: bool, device_name: &str) -> Api {
    Api::new(1, String::from("remote"), String::from(kind), String::from(" key-1 "), String::from(url), true, heartbeat, String::from(device_name))
}

fn beat() -> HeartbeatState {
    HeartbeatState {
        dev: String::from("Portal 1"),
        location: String::from("Portal 1"),
        now: 1,
        uptime: 2,
        battery: String::from("4.10"),
        charging: true,
        hash: String::from("Chronokeep Portal v0"),
        upload_errors: 0,
        readers_connected: 1,
        readers_total: 2,
        reading: true,
        chip_type: String::from("DEC"),
        temperature: Some(54.5),
        stopping: None,
        current_ma: None,
        battery_percent: None,
    }
}

#[test]
fn battery_percent_only_when_monitored_and_not_charging() {
    assert_eq!(battery_percent(62, "12980"), Some(62));
    assert_eq!(battery_percent(100, "13700"), Some(100));
    assert_eq!(battery_percent(0, "0"), None);
    assert_eq!(battery_percent(0, ""), None);
    assert_eq!(battery_percent(150, "14200"), None);
}

#[test]
fn current_and_percent_are_sent_only_when_known() {
    let json = serde_json::to_value(beat()).unwrap();
    assert!(json.get("current_ma").is_none());
    assert!(json.get("battery_percent").is_none());
    let mut sensed = beat();
    sensed.current_ma = Some(3820);
    sensed.battery_percent = Some(62);
    let json = serde_json::to_value(sensed).unwrap();
    assert_eq!(json["current_ma"], 3820);
    assert_eq!(json["battery_percent"], 62);
}

fn client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder().timeout(HTTP_TIMEOUT).build().unwrap()
}

#[test]
fn send_posts_heartbeat() {
    let (url, rx) = fake_remote(200, "");
    // No trailing slash on the saved URL; one is added.
    send(&client(), &api(api::API_TYPE_CHRONOKEEP_REMOTE, &url, true, ""), &beat()).unwrap();
    let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(got.request_line, "POST /heartbeat HTTP/1.1");
    assert_eq!(got.authorization, "Bearer key-1", "token is trimmed");
    assert_eq!(got.body["dev"], "Portal 1");
    assert_eq!(got.body["battery"], "4.10");
    assert_eq!(got.body["charging"], true);
    assert_eq!(got.body["readers_total"], 2);
    assert_eq!(got.body["temperature"], 54.5);
}

#[test]
fn leaves_out_an_unknown_temperature() {
    let (url, rx) = fake_remote(200, "");
    let mut state = beat();
    state.temperature = None;
    send(&client(), &api(api::API_TYPE_CHRONOKEEP_REMOTE, &url, true, ""), &state).unwrap();
    let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(got.body.get("temperature").is_none(), "{}", got.body);
}

#[test]
fn send_reports_server_message() {
    let (url, _rx) = fake_remote(401, r#"{"message":"Delete Keys Cannot Write"}"#);
    let err = send(&client(), &api(api::API_TYPE_CHRONOKEEP_REMOTE, &url, true, ""), &beat()).unwrap_err();
    assert!(err.contains("401") && err.contains("Delete Keys Cannot Write"), "{err}");
    let (url, _rx) = fake_remote(500, "not json");
    let err = send(&client(), &api(api::API_TYPE_CHRONOKEEP_REMOTE, &url, true, ""), &beat()).unwrap_err();
    assert!(err.contains("500"), "{err}");
}

#[test]
fn send_to_unreachable_api_fails() {
    let url = format!("http://{}/", TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap());
    assert!(send(&client(), &api(api::API_TYPE_CHRONOKEEP_REMOTE, &url, true, ""), &beat()).is_err());
}

#[test]
fn charging_uses_raw_battery_value() {
    assert!(!is_charging(0));
    assert!(!is_charging(100));
    assert!(!is_charging(110));
    assert!(is_charging(111));
    assert!(is_charging(255));
}

#[test]
fn only_remote_apis_with_heartbeat() {
    assert!(is_heartbeat_api(&api(api::API_TYPE_CHRONOKEEP_REMOTE, "u", true, "")));
    assert!(is_heartbeat_api(&api(api::API_TYPE_CHRONOKEEP_REMOTE_SELF, "u", true, "")));
    assert!(!is_heartbeat_api(&api(api::API_TYPE_CHRONOKEEP_REMOTE, "u", false, "")));
    assert!(!is_heartbeat_api(&api("SOMETHING_ELSE", "u", true, "")));
}

#[test]
fn a_turned_off_api_gets_no_heartbeat() {
    let mut off = api(api::API_TYPE_CHRONOKEEP_REMOTE_SELF, "u", true, "");
    off.set_enabled(false);
    assert!(!is_heartbeat_api(&off));
}

#[test]
fn device_name_per_api() {
    let apis = vec![
        api(api::API_TYPE_CHRONOKEEP_REMOTE, "a", true, "  Finish Line "),
        api(api::API_TYPE_CHRONOKEEP_REMOTE, "b", true, ""),
        api(api::API_TYPE_CHRONOKEEP_REMOTE, "c", true, "   "),
    ];
    let beats = with_device_names(beat(), apis);
    let names: Vec<_> = beats.iter().map(|(_, hb)| (hb.dev.as_str(), hb.location.as_str())).collect();
    assert_eq!(names, [("Finish Line", "Finish Line"), ("Portal 1", "Portal 1"), ("Portal 1", "Portal 1")]);
}

#[test]
fn sends_right_away_then_stops_promptly() {
    let signal = Arc::new(StopSignal::default());
    let (built_tx, built_rx) = mpsc::channel();
    let t_signal = signal.clone();
    let t = thread::spawn(move || run_loop(&t_signal, INTERVAL, move || {
        let _ = built_tx.send(());
        Vec::new()
    }, |_| true));
    built_rx.recv_timeout(Duration::from_secs(1)).expect("first heartbeat built right away");
    let begin = Instant::now();
    signal.stop();
    t.join().unwrap();
    assert!(begin.elapsed() < Duration::from_secs(1), "stop took {:?}", begin.elapsed());
    assert!(built_rx.try_recv().is_err(), "only one heartbeat before the next interval");
}

#[test]
fn sends_every_interval_until_stopped() {
    let (url, rx) = fake_remote(200, "");
    let a = api(api::API_TYPE_CHRONOKEEP_REMOTE, &url, true, "");
    let signal = Arc::new(StopSignal::default());
    let t_signal = signal.clone();
    let t = thread::spawn(move || run_loop(&t_signal, Duration::from_millis(100), move || vec![(a.clone(), beat())], |_| true));
    for _ in 0..3 {
        let got = rx.recv_timeout(Duration::from_secs(5)).expect("heartbeat sent");
        assert_eq!(got.request_line, "POST /heartbeat HTTP/1.1");
    }
    signal.stop();
    t.join().unwrap();
    while rx.try_recv().is_ok() {}
    thread::sleep(Duration::from_millis(300));
    assert!(rx.try_recv().is_err(), "heartbeat sent after stop");
}

#[test]
fn an_api_turned_off_while_another_is_slow_gets_no_heartbeat() {
    let path = "./test_heartbeat_turned_off_meanwhile.sqlite";
    let mut sq = crate::database::sqlite::tests::setup_tests(path);
    let (url, rx) = fake_remote(200, "");
    // The first API turns the second off while it's being sent to.
    let slow = TcpListener::bind("127.0.0.1:0").unwrap();
    let slow_url = format!("http://{}/", slow.local_addr().unwrap());
    let save = |sq: &mut sqlite::SQLite, id: i64, name: &str, uri: &str, enabled: bool| sq.save_api(&Api::new(
        id, String::from(name), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), String::from("key"),
        String::from(uri), enabled, true, String::new())).unwrap();
    save(&mut sq, 0, "slow", &slow_url, true);
    let second = save(&mut sq, 0, "second", &url, true);
    let sqlite = Arc::new(Mutex::new(sq));
    let signal = Arc::new(StopSignal::default());
    let (t_signal, t_sqlite, t_wanted) = (signal.clone(), sqlite.clone(), sqlite.clone());
    let t = thread::spawn(move || run_loop(&t_signal, INTERVAL,
        move || t_sqlite.lock().unwrap().get_apis().unwrap().into_iter().map(|a| (a, beat())).collect(),
        |api| still_wanted(&t_wanted, api)));
    let (stream, _) = slow.accept().unwrap();
    save(&mut sqlite.lock().unwrap(), second, "second", &url, false);
    drop(stream);
    assert!(rx.recv_timeout(Duration::from_secs(1)).is_err(), "nothing is sent to a turned off API");
    signal.stop();
    t.join().unwrap();
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn stop_signal_wait() {
    let signal = StopSignal::default();
    let begin = Instant::now();
    assert!(!signal.wait_until(begin + Duration::from_millis(50)), "times out when not stopped");
    assert!(begin.elapsed() >= Duration::from_millis(50));
    assert!(!signal.wait_until(begin), "a past deadline returns at once");
    signal.stop();
    assert!(signal.is_stopped());
    assert!(signal.wait_until(Instant::now() + Duration::from_secs(60)), "returns at once once stopped");
}

#[test]
fn only_the_last_heartbeat_says_why() {
    let (url, rx) = fake_remote(200, "");
    let a = api(api::API_TYPE_CHRONOKEEP_REMOTE, &url, true, "");
    send(&client(), &a, &beat()).unwrap();
    assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().body.get("stopping").is_none());
    let (url2, rx2) = fake_remote(200, "");
    let b = api(api::API_TYPE_CHRONOKEEP_REMOTE, &url2, true, "");
    send_final(vec![(a, beat()), (b, beat())], "shutdown");
    for r in [rx, rx2] {
        assert_eq!(r.recv_timeout(Duration::from_secs(5)).unwrap().body["stopping"], "shutdown");
    }
}

#[test]
fn last_heartbeat_gives_up_quickly() {
    // Accepts connections but never answers.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", silent.local_addr().unwrap());
    let a = api(api::API_TYPE_CHRONOKEEP_REMOTE, &url, true, "");
    let begin = Instant::now();
    send_final(vec![(a.clone(), beat()), (a.clone(), beat()), (a, beat())], "quit");
    assert!(begin.elapsed() < FINAL_TIMEOUT + Duration::from_secs(2), "took {:?}", begin.elapsed());
}

#[test]
fn a_reader_that_is_not_connected_is_not_reading() {
    use crate::reader::{Reader, ReaderStatus, ANTENNA_STATUS_CONNECTED, READER_KIND_ZEBRA, MAX_ANTENNAS};
    let reader = |status: ReaderStatus| {
        let r = Reader::new_no_repeaters(1, String::from(READER_KIND_ZEBRA), String::from("Finish"), String::from("127.0.0.1"), 5084, 0).unwrap();
        *r.antennas.lock().unwrap() = [ANTENNA_STATUS_CONNECTED; MAX_ANTENNAS];
        *r.status.lock().unwrap() = status;
        r
    };
    // Antennas left over from before it disconnected don't count.
    assert_eq!(readers_summary(&[reader(ReaderStatus::Disconnected)]), (1, 0, false));
    assert_eq!(readers_summary(&[reader(ReaderStatus::Disconnected), reader(ReaderStatus::Connected)]), (2, 1, true));
    assert_eq!(readers_summary(&[]), (0, 0, false));
}

#[test]
fn uptime_counts_from_start_whatever_the_clock_says() {
    // Before, uptime came from the wall clock, so setting the time back made it negative.
    let path = "./test_heartbeat_uptime.sqlite";
    let mut sq = crate::database::sqlite::tests::setup_tests(path);
    let control = Arc::new(Mutex::new(crate::control::Control::new(&mut sq).unwrap()));
    let mut hb = Heartbeat::new(
        control,
        Arc::new(Mutex::new(sq)),
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new(crate::remote::uploader::info::UploadInfo::new(crate::remote::uploader::Status::Unknown, 0, 0))),
    );
    hb.started = Instant::now() - Duration::from_secs(90);
    assert_eq!(hb.state().uptime, 90);
    drop(hb);
    _ = std::fs::remove_file(path);
}
