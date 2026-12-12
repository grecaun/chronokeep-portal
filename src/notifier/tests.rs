/*
Chronokeep Portal - RFID Tag Reading Software
Copyright (C) 2026 James Sentinella

This program is free software: you can redistribute it and/or modify
it under the terms of the GNU Affero General Public License as published by
the Free Software Foundation, either version 3 of the License, or
(at your option) any later version.

This program is distributed in the hope that it will be useful,
but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU Affero General Public License for more details.

You should have received a copy of the GNU Affero General Public License
along with this program.  If not, see <https://www.gnu.org/licenses/>.
 */

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};

use super::*;
use crate::control::client::{Client, ControlSockets};
use crate::database::{sqlite::{self, tests::setup_tests}, Database};
use crate::network::api;

fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (portal, _) = listener.accept().unwrap();
    (portal, remote)
}

/// A portal database with two Chronokeep Remote APIs saved, one of each kind.
fn with_two_remote_apis(path: &str) -> Arc<Mutex<sqlite::SQLite>> {
    let mut sq = setup_tests(path);
    for (id, kind) in [(1, api::API_TYPE_CHRONOKEEP_REMOTE), (2, api::API_TYPE_CHRONOKEEP_REMOTE_SELF)] {
        sq.save_api(&Api::new(
            0,
            format!("remote-{id}"),
            String::from(kind),
            format!("key-{id}"),
            format!("http://remote-{id}.test/"),
            true,
            true,
            String::new(),
        )).unwrap();
    }
    Arc::new(Mutex::new(sq))
}

fn notifier_for(sqlite: &Arc<Mutex<sqlite::SQLite>>, auto_remote: bool) -> Notifier {
    let mut control = Control::new(&mut sqlite.lock().unwrap()).unwrap();
    control.auto_remote = auto_remote;
    Notifier::new(Arc::new(Mutex::new(true)), Arc::new(Mutex::new(control)))
}

/// The Remote APIs (by token) a notification has been queued for.
fn queued_for(notifier: &Notifier) -> Vec<String> {
    let mut tokens: Vec<String> = notifier.api_notifications.lock().unwrap().iter()
        .map(|ApiNote { api, note, .. }| {
            assert!(matches!(note, APINotification::HighTemp), "unexpected notification {note:?}");
            String::from(api.token())
        })
        .collect();
    tokens.sort();
    tokens
}

/// Connects two clients to the control socket, runs `send`, and returns what each received.
fn clients_receive(send: impl FnOnce(&ControlSockets)) -> Vec<Vec<String>> {
    let sockets: ControlSockets = Arc::new(Mutex::new(Default::default()));
    let (a, ra) = pair();
    let (b, rb) = pair();
    let (ca, cb) = (Client::new(&a).unwrap(), Client::new(&b).unwrap());
    {
        let mut s = sockets.lock().unwrap();
        s[0] = Some(ca.clone());
        s[1] = Some(cb.clone());
    }
    send(&sockets);
    ca.finish(Duration::from_secs(2));
    cb.finish(Duration::from_secs(2));
    [ra, rb].into_iter().map(|r| {
        r.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        BufReader::new(r).lines().map_while(|l| l.ok()).collect()
    }).collect()
}

#[test]
fn remote_apis_are_every_enabled_chronokeep_remote_api() {
    let path = "./test_notifier_remote_apis.sqlite";
    let sqlite = with_two_remote_apis(path);
    let mut tokens: Vec<String> = remote_apis(&sqlite).iter().map(|a| String::from(a.token())).collect();
    tokens.sort();
    assert_eq!(tokens, ["key-1", "key-2"]);
    drop(sqlite);
    _ = fs::remove_file(path);
}

#[test]
fn device_notifications_reach_every_client_and_every_remote_api() {
    let path = "./test_notifier_device_all.sqlite";
    let sqlite = with_two_remote_apis(path);
    let notifier = notifier_for(&sqlite, true);

    let received = clients_receive(|sockets| notifier.send_device_notification(APINotification::HighTemp, sockets, &sqlite));
    for (i, lines) in received.iter().enumerate() {
        assert!(lines.iter().any(|l| l.contains("HIGH_TEMP")), "client {i} got {lines:?}");
    }
    assert_eq!(queued_for(&notifier), ["key-1", "key-2"]);
    drop(sqlite);
    _ = fs::remove_file(path);
}

#[test]
fn a_turned_off_api_gets_no_notifications() {
    let path = "./test_notifier_turned_off.sqlite";
    let sqlite = with_two_remote_apis(path);
    {
        let mut sq = sqlite.lock().unwrap();
        let mut off = sq.get_apis().unwrap().into_iter().find(|a| a.token() == "key-2").unwrap();
        off.set_enabled(false);
        sq.save_api(&off).unwrap();
    }
    let names: Vec<String> = remote_apis(&sqlite).iter().map(|a| String::from(a.token())).collect();
    assert_eq!(names, ["key-1"]);
    let notifier = notifier_for(&sqlite, true);
    notifier.send_remote_notification(APINotification::HighTemp, &sqlite);
    assert_eq!(queued_for(&notifier), ["key-1"]);
    drop(sqlite);
    _ = fs::remove_file(path);
}

/// A pretend Remote API that answers 200 to everything. Returns its URL and the request
/// line of each request it got.
fn fake_api() -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let got = Arc::new(Mutex::new(Vec::new()));
    let t_got = got.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut out = stream;
            let mut first = String::new();
            if reader.read_line(&mut first).unwrap_or(0) == 0 {
                continue;
            }
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; length];
            _ = reader.read_exact(&mut body);
            t_got.lock().unwrap().push(String::from(first.trim()));
            _ = out.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        }
    });
    (url, got)
}

#[test]
fn notifications_queued_while_stopping_are_still_sent() {
    // Before, the notifier stopped as soon as portal began stopping, so the "shutting
    // down" notification queued after that was never sent.
    let path = "./test_notifier_stop_sends.sqlite";
    let sqlite = Arc::new(Mutex::new(setup_tests(path)));
    let (url, got) = fake_api();
    sqlite.lock().unwrap().save_api(&Api::new(0, String::from("a"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), String::from("k"), url, true, false, String::new())).unwrap();
    let api = remote_apis(&sqlite).remove(0);
    let control = Control::new(&mut sqlite.lock().unwrap()).unwrap();
    let keepalive = Arc::new(Mutex::new(false));
    let notifier = Notifier::new(keepalive, Arc::new(Mutex::new(control)));
    let mut runner = notifier.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        runner.run();
        _ = done_tx.send(());
    });
    // Portal is already stopping; the old notifier would have finished by now.
    std::thread::sleep(Duration::from_millis(200));
    notifier.send_api_notification(&api, APINotification::ShuttingDown, &sqlite);
    notifier.stop();
    done_rx.recv_timeout(Duration::from_secs(10)).expect("the notifier stopped");
    assert_eq!(*got.lock().unwrap(), ["POST /notifications/save HTTP/1.1"]);
    drop(sqlite);
    _ = fs::remove_file(path);
}

#[test]
fn an_api_key_that_cannot_be_sent_is_skipped_not_a_panic() {
    assert!(construct_api_headers("key\nwith newline").is_none());
    // Spaces or a newline around it are dropped, as for heartbeats and reads.
    let headers = construct_api_headers(" good-key\n").unwrap();
    assert_eq!(headers.get(AUTHORIZATION).unwrap(), "Bearer good-key");
}

#[test]
fn without_auto_upload_only_clients_are_told() {
    let path = "./test_notifier_device_local.sqlite";
    let sqlite = with_two_remote_apis(path);
    let notifier = notifier_for(&sqlite, false);

    let received = clients_receive(|sockets| notifier.send_device_notification(APINotification::HighTemp, sockets, &sqlite));
    for (i, lines) in received.iter().enumerate() {
        assert!(lines.iter().any(|l| l.contains("HIGH_TEMP")), "client {i} got {lines:?}");
    }
    assert!(queued_for(&notifier).is_empty());
    drop(sqlite);
    _ = fs::remove_file(path);
}

/// A pretend ntfy server. Returns its URL and, for each request, its request line and
/// whether it came with a login.
fn fake_ntfy() -> (String, Arc<Mutex<Vec<(String, bool)>>>) {
    use std::io::{Read, Write};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let got = Arc::new(Mutex::new(Vec::new()));
    let t_got = got.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut out = stream;
            let mut first = String::new();
            if reader.read_line(&mut first).unwrap_or(0) == 0 {
                continue;
            }
            let (mut length, mut auth) = (0usize, false);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
                auth |= lower.starts_with("authorization: basic ");
            }
            let mut body = vec![0u8; length];
            _ = reader.read_exact(&mut body);
            t_got.lock().unwrap().push((String::from(first.trim()), auth));
            _ = out.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        }
    });
    (url, got)
}

/// Sends one ntfy notification with the given login and returns what the server got.
fn ntfy_with_login(path: &str, user: &str, pass: &str) -> Vec<(String, bool)> {
    let sqlite = Arc::new(Mutex::new(setup_tests(path)));
    let (url, got) = fake_ntfy();
    let mut control = Control::new(&mut sqlite.lock().unwrap()).unwrap();
    control.enable_ntfy = true;
    control.ntfy_url = url;
    control.ntfy_topic = String::from("finish");
    control.ntfy_user = String::from(user);
    control.ntfy_pass = String::from(pass);
    let notifier = Notifier::new(Arc::new(Mutex::new(false)), Arc::new(Mutex::new(control)));
    let mut runner = notifier.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        runner.run();
        _ = done_tx.send(());
    });
    notifier.send_notification(Notification::Start, String::from("2026/12/09 10:00:00"));
    notifier.stop();
    done_rx.recv_timeout(Duration::from_secs(10)).expect("the notifier stopped");
    drop(sqlite);
    _ = fs::remove_file(path);
    let out = got.lock().unwrap().clone();
    out
}

#[test]
fn ntfy_without_a_login_is_still_sent() {
    // Before, nothing was sent unless both a username and password were set.
    assert_eq!(ntfy_with_login("./test_ntfy_no_login.sqlite", "", ""), [(String::from("POST /finish HTTP/1.1"), false)]);
}

#[test]
fn ntfy_with_a_login_logs_in() {
    assert_eq!(ntfy_with_login("./test_ntfy_login.sqlite", "portal", "secret"), [(String::from("POST /finish HTTP/1.1"), true)]);
}

#[test]
fn the_ntfy_address_and_topic_are_joined_with_one_slash() {
    assert_eq!(ntfy_address("https://ntfy.sh/", "finish"), "https://ntfy.sh/finish");
    assert_eq!(ntfy_address("https://ntfy.sh", "finish"), "https://ntfy.sh/finish");
    assert_eq!(ntfy_address(" https://ntfy.sh/ ", " /finish "), "https://ntfy.sh/finish");
}

#[test]
fn a_warning_an_api_could_not_be_sent_is_tried_again() {
    let path = "./test_notifier_api_retry.sqlite";
    let sqlite = Arc::new(Mutex::new(setup_tests(path)));
    // Nothing is listening here yet, as when the network is down.
    let address = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let api = Api::new(0, String::from("a"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), String::from("k"), format!("http://{address}/"), true, false, String::new());
    sqlite.lock().unwrap().save_api(&api).unwrap();
    let notifier = notifier_for(&sqlite, true);
    let http = remote_util::http_client(Duration::from_secs(5)).unwrap();
    notifier.send_remote_notification(APINotification::HighTemp, &sqlite);
    let happened = notifier.api_notifications.lock().unwrap()[0].when.clone();
    notifier.send_queued(&http, false);
    assert_eq!(queued_for(&notifier), ["k"], "kept for another try");
    assert_eq!(notifier.api_notifications.lock().unwrap()[0].when, happened);
    for _ in 0..MAX_RETRIES {
        notifier.send_queued(&http, false);
    }
    assert!(queued_for(&notifier).is_empty(), "given up on after {MAX_RETRIES} more");
    // Not kept when portal is stopping.
    notifier.send_remote_notification(APINotification::HighTemp, &sqlite);
    notifier.send_queued(&http, true);
    assert!(queued_for(&notifier).is_empty());
    drop(notifier);
    drop(sqlite);
    _ = fs::remove_file(path);
}

#[test]
fn a_notification_queued_for_an_api_then_turned_off_is_not_sent() {
    let path = "./test_notifier_turned_off_queued.sqlite";
    let sqlite = Arc::new(Mutex::new(setup_tests(path)));
    let (url, got) = fake_api();
    let with = |id: i64, enabled: bool| Api::new(id, String::from("a"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), String::from("k"), url.clone(), enabled, false, String::new());
    let id = sqlite.lock().unwrap().save_api(&with(0, true)).unwrap();
    let notifier = notifier_for(&sqlite, true);
    let http = remote_util::http_client(Duration::from_secs(5)).unwrap();
    notifier.send_remote_notification(APINotification::HighTemp, &sqlite);
    notifier.send_queued(&http, false);
    assert_eq!(got.lock().unwrap().len(), 1, "sent while it's on");
    notifier.send_remote_notification(APINotification::HighTemp, &sqlite);
    sqlite.lock().unwrap().save_api(&with(id, false)).unwrap();
    notifier.send_queued(&http, false);
    assert_eq!(got.lock().unwrap().len(), 1, "nothing once it's off");
    drop(notifier);
    drop(sqlite);
    _ = fs::remove_file(path);
}
