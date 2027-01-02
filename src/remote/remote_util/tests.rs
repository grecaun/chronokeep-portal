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

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::Value;

use super::{post_reads, upload_all_reads, upload_reads_to, upload_saved_reads, UploadFailure, NUMBER_READS_PER_UPLOAD};
use crate::database::{sqlite::tests::setup_uploading, Database};
use crate::network::api::{self, Api};
use crate::objects::read::{self, Read as ChipRead};

#[derive(Clone, Copy)]
pub(crate) enum Mode {
    /// Accept every read.
    Ok,
    /// Say one fewer read was saved than was sent.
    ShortCount,
    /// Answer with a server error.
    Status500,
    /// Answer every request with this status.
    Status(u16),
    /// Fail only the Nth request (1-based); accept the rest.
    FailRequest(usize),
    /// Answer 400 to any request holding a read of this chip; accept the rest.
    RejectChip(&'static str),
}

/// A pretend Remote API. Returns its URL and the number of reads in each
/// request it got.
pub(crate) fn fake_remote(mode: Mode) -> (String, Arc<Mutex<Vec<usize>>>) {
    fake_remote_with(mode, Arc::new(|| {}))
}

/// Like fake_remote, but runs `on_request` while handling each request.
fn fake_remote_with(mode: Mode, on_request: Arc<dyn Fn() + Send + Sync>) -> (String, Arc<Mutex<Vec<usize>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let batches = Arc::new(Mutex::new(Vec::new()));
    let t_batches = batches.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let batches = t_batches.clone();
            let on_request = on_request.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut out = stream;
                loop {
                    let mut length = 0usize;
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let l = line.trim();
                        if l.is_empty() {
                            break;
                        }
                        if let Some(v) = l.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = v.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut body = vec![0u8; length];
                    reader.read_exact(&mut body).unwrap();
                    on_request();
                    let v: Value = serde_json::from_slice(&body).unwrap();
                    let n = v["reads"].as_array().map(|a| a.len()).unwrap_or(0);
                    let request_no = {
                        let mut b = batches.lock().unwrap();
                        b.push(n);
                        b.len()
                    };
                    let (status, count) = match mode {
                        Mode::Ok => (200, n),
                        Mode::ShortCount => (200, n.saturating_sub(1)),
                        Mode::Status500 => (500, 0),
                        Mode::Status(s) => (s, 0),
                        Mode::FailRequest(k) if k == request_no => (500, 0),
                        Mode::FailRequest(_) => (200, n),
                        Mode::RejectChip(chip) if v["reads"].as_array().map(|a| a.iter().any(|r| r["identifier"] == chip)).unwrap_or(false) => (400, 0),
                        Mode::RejectChip(_) => (200, n),
                    };
                    let body = format!("{{\"count\":{count}}}");
                    let reason = if status == 200 { "OK" } else { "Internal Server Error" };
                    let resp = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                    if out.write_all(resp.as_bytes()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (url, batches)
}

fn api_for(url: &str) -> Api {
    Api::new(1, String::from("Test"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), String::from("key"), String::from(url), true, false, String::from("pc"))
}

pub(crate) fn reads(n: usize) -> Vec<ChipRead> {
    (0..n).map(|i| ChipRead::new(
        i as i64 + 1, format!("{}", 1000 + i), 1_700_000_000 + i as i64, 0, 1_700_000_000 + i as i64, 0, 1,
        String::from("Finish"), String::from("-50"), read::READ_UPLOADED_FALSE,
    )).collect()
}

pub(crate) fn client() -> reqwest::blocking::Client {
    reqwest::blocking::ClientBuilder::new().timeout(Duration::from_secs(5)).build().unwrap()
}

fn run(n: usize, mode: Mode) -> (Vec<ChipRead>, usize, Vec<usize>) {
    let (url, batches) = fake_remote(mode);
    let (done, errors) = upload_all_reads(&client(), &api_for(&url), reads(n));
    let b = batches.lock().unwrap().clone();
    (done, errors, b)
}

#[test]
fn nothing_to_upload_sends_nothing() {
    let (done, errors, batches) = run(0, Mode::Ok);
    assert!(done.is_empty());
    assert_eq!(errors, 0);
    assert!(batches.is_empty());
}

#[test]
fn batch_sizes() {
    let n = NUMBER_READS_PER_UPLOAD;
    for (count, expected) in [
        (1, vec![1]),
        (n - 1, vec![n - 1]),
        (n, vec![n]),
        (n + 1, vec![n, 1]),
        (2 * n, vec![n, n]),
        (2 * n + 50, vec![n, n, 50]),
    ] {
        let (done, errors, batches) = run(count, Mode::Ok);
        assert_eq!(batches, expected, "{count} reads");
        assert_eq!(errors, 0, "{count} reads");
        assert_eq!(done.len(), count, "{count} reads");
        assert!(done.iter().all(|r| r.uploaded() == read::READ_UPLOADED_TRUE), "{count} reads");
    }
}

#[test]
fn uploaded_reads_keep_their_ids() {
    let (done, _, _) = run(3, Mode::Ok);
    let mut ids: Vec<i64> = done.iter().map(|r| r.id()).collect();
    ids.sort();
    assert_eq!(ids, vec![1, 2, 3]);
}

#[test]
fn short_count_marks_nothing_in_that_batch() {
    let (done, errors, _) = run(5, Mode::ShortCount);
    assert!(done.is_empty());
    assert_eq!(errors, 1);
    let n = NUMBER_READS_PER_UPLOAD;
    let (done, errors, _) = run(n + 5, Mode::ShortCount);
    assert!(done.is_empty());
    assert_eq!(errors, 2);
}

#[test]
fn server_errors_are_counted() {
    let (done, errors, _) = run(5, Mode::Status500);
    assert!(done.is_empty());
    assert_eq!(errors, 1);
}

#[test]
fn a_server_error_stops_the_rest() {
    // Before, every remaining batch was still tried against an API that was down.
    let n = NUMBER_READS_PER_UPLOAD;
    let (done, errors, batches) = run(2 * n + 10, Mode::FailRequest(2));
    assert_eq!(batches, vec![n, n], "nothing sent after the failed batch");
    assert_eq!(errors, 1);
    assert_eq!(done.len(), n);
}

#[test]
fn unreachable_server() {
    let url = format!("http://{}/", TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap());
    let (done, errors) = upload_all_reads(&client(), &api_for(&url), reads(3));
    assert!(done.is_empty());
    assert_eq!(errors, 1);
}

#[test]
fn saved_reads_upload_without_holding_the_database() {
    let path = "./test_upload_saved_reads.sqlite";
    let sqlite = Arc::new(Mutex::new(setup_uploading(path)));
    // While each upload request is being handled, check whether the database is locked.
    let locked = Arc::new(Mutex::new(Vec::new()));
    // Weak, so the fake server doesn't keep the database open after the test.
    let (t_sqlite, t_locked) = (Arc::downgrade(&sqlite), locked.clone());
    let (url, batches) = fake_remote_with(Mode::Ok, Arc::new(move || {
        if let Some(sq) = t_sqlite.upgrade() {
            t_locked.lock().unwrap().push(sq.try_lock().is_err());
        }
    }));
    {
        let mut sq = sqlite.lock().unwrap();
        // Id 0 adds a new API (any other id updates an existing one).
        sq.save_api(&Api::new(0, String::from("Test"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), String::from("key"), String::from(&url), true, false, String::from("pc"))).unwrap();
        // A disabled API gets nothing.
        sq.save_api(&Api::new(0, String::from("Off"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE), String::from("k2"), String::from(&url), false, false, String::new())).unwrap();
        sq.save_reads(&reads(150)).unwrap();
    }
    let errors = upload_saved_reads(&client(), &sqlite, &|| true);
    assert_eq!(errors, 0);
    assert_eq!(*batches.lock().unwrap(), vec![100, 50], "one enabled Remote API, in batches of 100");
    let locked = locked.lock().unwrap().clone();
    assert_eq!(locked.len(), 2);
    assert!(locked.iter().all(|l| !l), "database was locked during an upload");
    let saved = sqlite.lock().unwrap().get_all_reads().unwrap();
    assert_eq!(saved.len(), 150);
    assert!(saved.iter().all(|r| r.uploaded() == read::READ_UPLOADED_TRUE), "all reads marked uploaded");
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn saved_reads_go_to_every_enabled_api() {
    // The screen's Manual Upload with more than one Remote API turned on.
    let path = "./test_upload_saved_reads_many.sqlite";
    let sqlite = Arc::new(Mutex::new(setup_uploading(path)));
    let (url_a, batches_a) = fake_remote(Mode::Ok);
    let (url_b, batches_b) = fake_remote(Mode::Ok);
    let (url_off, batches_off) = fake_remote(Mode::Ok);
    let ids: Vec<i64> = {
        let mut sq = sqlite.lock().unwrap();
        let a = sq.save_api(&Api::new(0, String::from("A"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), String::from("ka"), url_a, true, false, String::new())).unwrap();
        let b = sq.save_api(&Api::new(0, String::from("B"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), String::from("kb"), url_b, true, false, String::new())).unwrap();
        sq.save_api(&Api::new(0, String::from("Off"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), String::from("ko"), url_off, false, false, String::new())).unwrap();
        sq.save_reads(&reads(130)).unwrap();
        vec![a, b]
    };
    assert_eq!(upload_saved_reads(&client(), &sqlite, &|| true), 0);
    assert_eq!(*batches_a.lock().unwrap(), vec![100, 30]);
    assert_eq!(*batches_b.lock().unwrap(), vec![100, 30]);
    assert!(batches_off.lock().unwrap().is_empty(), "a turned off API gets nothing");
    let sq = sqlite.lock().unwrap();
    for id in ids {
        assert!(sq.get_reads_not_uploaded_to(id, 1000).unwrap().is_empty(), "api {id} recorded every read");
    }
    assert!(sq.get_all_reads().unwrap().iter().all(|r| r.uploaded() == read::READ_UPLOADED_TRUE));
    drop(sq);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn saved_reads_with_no_remote_api_sends_nothing() {
    let path = "./test_upload_saved_reads_none.sqlite";
    let sqlite = Arc::new(Mutex::new(setup_uploading(path)));
    sqlite.lock().unwrap().save_reads(&reads(5)).unwrap();
    assert_eq!(upload_saved_reads(&client(), &sqlite, &|| true), 0);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn a_read_the_api_turns_down_does_not_hold_back_the_rest() {
    let n = NUMBER_READS_PER_UPLOAD;
    let (url, batches) = fake_remote(Mode::RejectChip("1005"));
    let all = reads(n + 20);
    let out = upload_reads_to(&client(), &api_for(&url), &all, &|| true);
    assert!(!out.stopped);
    assert_eq!(out.errors, 1, "only the batch holding the bad read failed");
    assert_eq!(out.rejected.len(), 1);
    assert_eq!(out.rejected[0].chip(), "1005");
    assert_eq!(out.uploaded.len(), n + 19);
    // The batch, then that batch's reads one at a time, then the last batch.
    let b = batches.lock().unwrap().clone();
    assert_eq!(b.len(), 1 + n + 1);
    assert_eq!(b[0], n);
    assert!(b[1..=n].iter().all(|&x| x == 1));
    assert_eq!(b[n + 1], 20);
}

#[test]
fn an_api_that_refuses_the_key_or_address_has_not_turned_down_the_reads() {
    for status in [401, 403, 404] {
        let (url, batches) = fake_remote(Mode::Status(status));
        let out = upload_reads_to(&client(), &api_for(&url), &reads(5), &|| true);
        assert!(out.stopped, "{status}: tried again later");
        assert!(out.rejected.is_empty(), "{status}: the reads are still to be sent");
        assert_eq!(*batches.lock().unwrap(), [5], "{status}: not sent again one at a time");
    }
    let (url, _) = fake_remote(Mode::Status(400));
    assert_eq!(upload_reads_to(&client(), &api_for(&url), &reads(5), &|| true).rejected.len(), 5);
}

#[test]
fn a_server_that_never_counts_right_turns_everything_down() {
    let (url, _) = fake_remote(Mode::ShortCount);
    let out = upload_reads_to(&client(), &api_for(&url), &reads(3), &|| true);
    assert!(out.uploaded.is_empty());
    assert_eq!(out.rejected.len(), 3);
    assert!(!out.stopped);
}

#[test]
fn keep_going_stops_between_requests() {
    let (url, batches) = fake_remote(Mode::Ok);
    let sent = std::sync::atomic::AtomicUsize::new(0);
    let keep_going = || sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 1;
    let out = upload_reads_to(&client(), &api_for(&url), &reads(3 * NUMBER_READS_PER_UPLOAD), &keep_going);
    assert!(out.stopped);
    assert_eq!(out.uploaded.len(), NUMBER_READS_PER_UPLOAD);
    assert_eq!(batches.lock().unwrap().len(), 1);
}

#[test]
fn an_api_key_that_cannot_be_sent_is_an_error_not_a_panic() {
    let (url, batches) = fake_remote(Mode::Ok);
    let mut api = api_for(&url);
    api = Api::new(api.id(), String::from("Test"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), String::from("key\nwith newline"), String::from(&url), true, false, String::from("pc"));
    let result = post_reads(&client(), &api, &reads(1));
    assert!(matches!(result, Err(UploadFailure::Unavailable(_))), "{result:?}");
    // Not worth trying read by read, and nothing reached the server.
    let out = upload_reads_to(&client(), &api, &reads(3), &|| true);
    assert!(out.stopped);
    assert!(out.rejected.is_empty());
    assert!(batches.lock().unwrap().is_empty());
}

/// Uploads every saved read while `change` is made to the API during the first request.
/// Returns the size of each request, and how many reads are still to be sent to that API.
fn upload_with_change(path: &str, change: fn(&Api) -> Api) -> (Vec<usize>, usize) {
    let sqlite = Arc::new(Mutex::new(setup_uploading(path)));
    let (t_sqlite, changed) = (sqlite.clone(), Arc::new(Mutex::new(false)));
    let (url, batches) = fake_remote_with(Mode::Ok, Arc::new(move || {
        let mut changed = changed.lock().unwrap();
        if !*changed {
            *changed = true;
            let mut sq = t_sqlite.lock().unwrap();
            let api = sq.get_apis().unwrap().remove(0);
            sq.save_api(&change(&api)).unwrap();
        }
    }));
    let id = {
        let mut sq = sqlite.lock().unwrap();
        let a = api_for(&url);
        let id = sq.save_api(&Api::new(0, String::from(a.nickname()), String::from(a.kind()), String::from(a.token()), url, true, false, String::new())).unwrap();
        sq.save_reads(&reads(3 * NUMBER_READS_PER_UPLOAD)).unwrap();
        id
    };
    assert_eq!(upload_saved_reads(&client(), &sqlite, &|| true), 0);
    let left = sqlite.lock().unwrap().get_reads_not_uploaded_to(id, 10_000).unwrap().len();
    let sent = batches.lock().unwrap().clone();
    _ = std::fs::remove_file(path);
    (sent, left)
}

#[test]
fn turning_an_api_off_stops_an_upload_under_way() {
    let (sent, left) = upload_with_change("./test_turned_off_mid_upload.sqlite", |a| {
        Api::new(a.id(), String::from(a.nickname()), String::from(a.kind()), String::from(a.token()), String::from(a.uri()), false, false, String::new())
    });
    assert_eq!(sent, [NUMBER_READS_PER_UPLOAD], "nothing more was sent");
    assert_eq!(left, 2 * NUMBER_READS_PER_UPLOAD, "what it got before that is recorded");
}

#[test]
fn reads_sent_to_an_old_address_are_not_recorded_for_the_new_one() {
    let (sent, left) = upload_with_change("./test_moved_mid_upload.sqlite", |a| {
        Api::new(a.id(), String::from(a.nickname()), String::from(a.kind()), String::from("another-key"), String::from(a.uri()), true, false, String::new())
    });
    assert_eq!(sent, [NUMBER_READS_PER_UPLOAD], "nothing more was sent with the old key");
    assert_eq!(left, 3 * NUMBER_READS_PER_UPLOAD, "the new account gets every read");
}

#[test]
fn an_upload_that_stops_says_why() {
    let (url, _) = fake_remote(Mode::Status(401));
    let out = upload_reads_to(&client(), &api_for(&url), &reads(2), &|| true);
    assert!(out.unavailable.unwrap().contains("401"));
}

#[test]
fn a_saved_reads_upload_stops_with_portal_and_records_what_was_sent() {
    let path = "./test_upload_saved_reads_stopping.sqlite";
    let sqlite = Arc::new(Mutex::new(setup_uploading(path)));
    let (url, batches) = fake_remote(Mode::Ok);
    {
        let mut sq = sqlite.lock().unwrap();
        sq.save_api(&Api::new(0, String::from("A"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), String::from("ka"), url, true, false, String::new())).unwrap();
        sq.save_reads(&reads(250)).unwrap();
    }
    // Portal is told to stop during the first batch.
    let sent = batches.clone();
    upload_saved_reads(&client(), &sqlite, &move || sent.lock().unwrap().is_empty());
    assert_eq!(*batches.lock().unwrap(), vec![100]);
    let done = sqlite.lock().unwrap().get_all_reads().unwrap().iter().filter(|r| r.uploaded() == read::READ_UPLOADED_TRUE).count();
    assert_eq!(done, 100);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}
