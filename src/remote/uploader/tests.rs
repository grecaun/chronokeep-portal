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

use super::*;
use std::thread;

fn waiter() -> Arc<Waiter> {
    Arc::new((Mutex::new(WaitState::default()), std::sync::Condvar::new()))
}

#[test]
fn waits_for_the_interval_without_reads() {
    let w = waiter();
    let start = Instant::now();
    wait_for_next_upload(&w, Duration::from_millis(300));
    assert!(start.elapsed() >= Duration::from_millis(300));
}

#[test]
fn uploads_early_after_threshold_reads() {
    let w = waiter();
    let t = w.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        add_new_reads(&t, 10);
        add_new_reads(&t, UPLOAD_READ_THRESHOLD - 10);
    });
    let start = Instant::now();
    wait_for_next_upload(&w, Duration::from_secs(10));
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn fewer_reads_wait_for_the_interval() {
    let w = waiter();
    let t = w.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        add_new_reads(&t, UPLOAD_READ_THRESHOLD - 1);
    });
    let start = Instant::now();
    wait_for_next_upload(&w, Duration::from_millis(400));
    assert!(start.elapsed() >= Duration::from_millis(400));
}

#[test]
fn wake_stops_waiting() {
    let w = waiter();
    let t = w.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        let (lock, cvar) = &*t;
        lock.lock().unwrap().wake = true;
        cvar.notify_one();
    });
    let start = Instant::now();
    wait_for_next_upload(&w, Duration::from_secs(10));
    assert!(start.elapsed() < Duration::from_secs(2));
}

/// An uploader with one Remote API and no reads, so a run just waits out its upload interval.
fn uploader(path: &str) -> (Arc<Uploader>, Arc<Mutex<sqlite::SQLite>>) {
    let mut sq = crate::database::sqlite::tests::setup_tests(path);
    // With no reads the Remote API is never contacted.
    sq.save_api(&api::Api::new(0, String::from("Test"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), String::from("key"), String::from("http://127.0.0.1:9/"), true, false, String::from("pc"))).unwrap();
    let control = Arc::new(Mutex::new(Control::new(&mut sq).unwrap()));
    let sqlite = Arc::new(Mutex::new(sq));
    let up = Arc::new(Uploader::new(
        Arc::new(Mutex::new(true)),
        sqlite.clone(),
        Arc::new(Mutex::new(Default::default())),
        control,
        Arc::new(Mutex::new(UploadInfo::new(Status::Unknown, 0, 0))),
    ));
    (up, sqlite)
}

/// Runs the uploader on its own thread; the receiver gets a message when that run returns.
fn start(up: &Arc<Uploader>) -> std::sync::mpsc::Receiver<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let u = up.clone();
    thread::spawn(move || {
        u.run();
        _ = tx.send(());
    });
    rx
}

fn wait_for(up: &Uploader, status: Status) {
    let begin = Instant::now();
    while up.status() != status {
        assert!(begin.elapsed() < Duration::from_secs(5), "status stuck at {:?}", up.status());
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn stop_then_quick_start_leaves_one_uploader() {
    // Before, a start right after a stop could revive the old run, leaving two.
    let path = "./test_uploader_restart.sqlite";
    let (up, sqlite) = uploader(path);
    let first = start(&up);
    wait_for(&up, Status::Running);
    up.stop();
    let second = start(&up);
    first.recv_timeout(Duration::from_secs(5)).expect("the stopped run finished");
    wait_for(&up, Status::Running);
    assert!(second.recv_timeout(Duration::from_millis(200)).is_err(), "the new run keeps going");
    up.stop();
    second.recv_timeout(Duration::from_secs(5)).expect("the new run stops");
    wait_for(&up, Status::Stopped);
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn a_second_start_replaces_the_first() {
    let path = "./test_uploader_double_start.sqlite";
    let (up, sqlite) = uploader(path);
    let first = start(&up);
    wait_for(&up, Status::Running);
    let second = start(&up);
    first.recv_timeout(Duration::from_secs(5)).expect("the earlier run handed over");
    wait_for(&up, Status::Running);
    up.stop();
    second.recv_timeout(Duration::from_secs(5)).expect("stopped");
    wait_for(&up, Status::Stopped);
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn stop_right_after_a_start_stops_everything() {
    // The new run may be cancelled while it waits for the old one, or start and then
    // stop; either way nothing is left running.
    let path = "./test_uploader_cancel.sqlite";
    let (up, sqlite) = uploader(path);
    let first = start(&up);
    wait_for(&up, Status::Running);
    let before = up.generation.load(Ordering::SeqCst);
    let second = start(&up);
    // Stop only once the new run has registered, so the stop comes after the start.
    let begin = Instant::now();
    while up.generation.load(Ordering::SeqCst) == before {
        assert!(begin.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(1));
    }
    up.stop();
    first.recv_timeout(Duration::from_secs(5)).expect("first finished");
    second.recv_timeout(Duration::from_secs(5)).expect("second finished");
    wait_for(&up, Status::Stopped);
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn stop_while_a_start_is_waiting_ends_stopped() {
    // The test holds the run lock in place of an earlier run that has already
    // given up; the waiting run is then stopped and must leave the status Stopped.
    let path = "./test_uploader_waiting_stop.sqlite";
    let (up, sqlite) = uploader(path);
    let held = up.run_lock.lock().unwrap();
    let before = up.generation.load(Ordering::SeqCst);
    let waiting = start(&up);
    let begin = Instant::now();
    while up.generation.load(Ordering::SeqCst) == before {
        assert!(begin.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(1));
    }
    up.stop();
    // Nothing had got going, so there's nothing left to finish stopping.
    assert_eq!(up.status(), Status::Stopped);
    drop(held);
    waiting.recv_timeout(Duration::from_secs(5)).expect("cancelled run returned");
    assert_eq!(up.status(), Status::Stopped);
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

use crate::remote::remote_util::tests::{fake_remote, reads as test_reads, Mode};

fn remote(id: i64, name: &str, url: &str, enabled: bool) -> api::Api {
    api::Api::new(id, String::from(name), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF), format!("{name}-key"), String::from(url), enabled, false, String::from("pc"))
}

/// An uploader whose database `setup` fills in.
fn uploader_with(path: &str, setup: impl FnOnce(&mut sqlite::SQLite)) -> (Arc<Uploader>, Arc<Mutex<sqlite::SQLite>>) {
    let mut sq = crate::database::sqlite::tests::setup_uploading(path);
    setup(&mut sq);
    let control = Arc::new(Mutex::new(Control::new(&mut sq).unwrap()));
    let sqlite = Arc::new(Mutex::new(sq));
    let up = Arc::new(Uploader::new(
        Arc::new(Mutex::new(true)),
        sqlite.clone(),
        Arc::new(Mutex::new(Default::default())),
        control,
        Arc::new(Mutex::new(UploadInfo::new(Status::Unknown, 0, 0))),
    ));
    (up, sqlite)
}

/// Waits until the API with id `api_id` has no reads left to be sent.
fn wait_until_sent(sqlite: &Arc<Mutex<sqlite::SQLite>>, api_id: i64) {
    let begin = Instant::now();
    loop {
        if sqlite.lock().unwrap().get_reads_not_uploaded_to(api_id, 1).unwrap().is_empty() {
            return;
        }
        assert!(begin.elapsed() < Duration::from_secs(10), "reads never all reached api {api_id}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn total(batches: &Arc<Mutex<Vec<usize>>>) -> usize {
    batches.lock().unwrap().iter().sum()
}

#[test]
fn an_api_turned_on_later_gets_reads_from_then_on() {
    let path = "./test_uploader_backfill.sqlite";
    let (url_a, batches_a) = fake_remote(Mode::Ok);
    let (url_b, batches_b) = fake_remote(Mode::Ok);
    let (mut a, mut b) = (0, 0);
    let (up, sqlite) = uploader_with(path, |sq| {
        a = sq.save_api(&remote(0, "a", &url_a, true)).unwrap();
        b = sq.save_api(&remote(0, "b", &url_b, false)).unwrap();
        sq.save_reads(&test_reads(150)).unwrap();
    });
    let run = start(&up);
    wait_until_sent(&sqlite, a);
    assert_eq!(total(&batches_a), 150);
    assert_eq!(total(&batches_b), 0, "a turned off API gets nothing");
    // Before, reads sent while b was off were never marked uploaded, so a got them again every pass.
    assert!(sqlite.lock().unwrap().get_all_reads().unwrap().iter().all(|r| r.uploaded() == read::READ_UPLOADED_TRUE));

    sqlite.lock().unwrap().save_api(&remote(b, "b", &url_b, true)).unwrap();
    sqlite.lock().unwrap().save_reads(&test_reads(160)).unwrap();
    up.wake();
    wait_until_sent(&sqlite, a);
    wait_until_sent(&sqlite, b);
    assert_eq!(total(&batches_b), 10, "b gets what's read once it's on");
    assert_eq!(total(&batches_a), 160, "a wasn't sent anything twice");

    up.stop();
    run.recv_timeout(Duration::from_secs(10)).expect("stopped");
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn every_enabled_api_gets_every_read() {
    // The original bug: with more than one Remote API turned on, auto upload sent
    // nothing that stuck to any of them.
    let path = "./test_uploader_many_apis.sqlite";
    let remotes: Vec<_> = (0..3).map(|_| fake_remote(Mode::Ok)).collect();
    let mut ids = Vec::new();
    let (up, sqlite) = uploader_with(path, |sq| {
        for (i, (url, _)) in remotes.iter().enumerate() {
            ids.push(sq.save_api(&remote(0, &format!("api{i}"), url, true)).unwrap());
        }
        sq.save_reads(&test_reads(230)).unwrap();
    });
    let run = start(&up);
    for id in &ids {
        wait_until_sent(&sqlite, *id);
    }
    for (i, (_, batches)) in remotes.iter().enumerate() {
        assert_eq!(total(batches), 230, "api{i} got every read once");
    }
    let saved = sqlite.lock().unwrap().get_all_reads().unwrap();
    assert!(saved.iter().all(|r| r.uploaded() == read::READ_UPLOADED_TRUE), "every read counts as uploaded once all APIs have it");

    // Reads that come in later go to all of them too.
    sqlite.lock().unwrap().save_reads(&test_reads(260).split_off(230)).unwrap();
    up.wake();
    for id in &ids {
        wait_until_sent(&sqlite, *id);
    }
    for (i, (_, batches)) in remotes.iter().enumerate() {
        assert_eq!(total(batches), 260, "api{i} got the new reads, and nothing twice");
    }
    up.stop();
    run.recv_timeout(Duration::from_secs(10)).expect("stopped");
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn a_read_is_not_marked_uploaded_until_every_enabled_api_has_it() {
    let path = "./test_uploader_partial.sqlite";
    let down = format!("http://{}/", std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap());
    let (url_b, _) = fake_remote(Mode::Ok);
    let mut b = 0;
    let (up, sqlite) = uploader_with(path, |sq| {
        sq.save_api(&remote(0, "a", &down, true)).unwrap();
        b = sq.save_api(&remote(0, "b", &url_b, true)).unwrap();
        sq.save_reads(&test_reads(40)).unwrap();
    });
    let run = start(&up);
    wait_until_sent(&sqlite, b);
    let saved = sqlite.lock().unwrap().get_all_reads().unwrap();
    assert!(saved.iter().all(|r| r.uploaded() == read::READ_UPLOADED_FALSE), "a still needs them");
    up.stop();
    run.recv_timeout(Duration::from_secs(10)).expect("stopped");
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn an_api_that_is_down_does_not_stop_the_others() {
    let path = "./test_uploader_one_down.sqlite";
    // Nothing listens here once the listener is dropped.
    let down = format!("http://{}/", std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap());
    let (url_b, batches_b) = fake_remote(Mode::Ok);
    let (mut a, mut b) = (0, 0);
    let (up, sqlite) = uploader_with(path, |sq| {
        a = sq.save_api(&remote(0, "a", &down, true)).unwrap();
        b = sq.save_api(&remote(0, "b", &url_b, true)).unwrap();
        sq.save_reads(&test_reads(120)).unwrap();
    });
    let run = start(&up);
    wait_until_sent(&sqlite, b);
    assert_eq!(total(&batches_b), 120);
    assert_eq!(sqlite.lock().unwrap().get_reads_not_uploaded_to(a, 1000).unwrap().len(), 120, "a still has them all waiting");
    up.stop();
    run.recv_timeout(Duration::from_secs(10)).expect("stopped");
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn reads_past_one_pass_are_sent_without_waiting() {
    let path = "./test_uploader_many_passes.sqlite";
    let (url, batches) = fake_remote(Mode::Ok);
    let n = MAX_READS_PER_PASS + 50;
    let mut a = 0;
    let (up, sqlite) = uploader_with(path, |sq| {
        a = sq.save_api(&remote(0, "a", &url, true)).unwrap();
        sq.save_reads(&test_reads(n)).unwrap();
    });
    let begin = Instant::now();
    let run = start(&up);
    wait_until_sent(&sqlite, a);
    // The upload interval is several seconds; the second pass didn't wait for it.
    assert!(begin.elapsed() < Duration::from_secs(4), "took {:?}", begin.elapsed());
    assert_eq!(total(&batches), n);
    up.stop();
    run.recv_timeout(Duration::from_secs(10)).expect("stopped");
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn a_read_the_api_turns_down_is_not_sent_every_pass() {
    let path = "./test_uploader_rejected.sqlite";
    let (url, batches) = fake_remote(Mode::RejectChip("1005"));
    let mut a = 0;
    let (up, sqlite) = uploader_with(path, |sq| {
        a = sq.save_api(&remote(0, "a", &url, true)).unwrap();
        sq.save_reads(&test_reads(150)).unwrap();
    });
    let run = start(&up);
    // Everything but the one read it won't take.
    let begin = Instant::now();
    while sqlite.lock().unwrap().get_reads_not_uploaded_to(a, 1000).unwrap().len() != 1 {
        assert!(begin.elapsed() < Duration::from_secs(10), "reads never reached the api");
        thread::sleep(Duration::from_millis(20));
    }
    let requests = batches.lock().unwrap().len();
    // More passes don't send it again.
    for _ in 0..3 {
        up.wake();
        thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(batches.lock().unwrap().len(), requests, "the turned down read was sent again");
    let left = sqlite.lock().unwrap().get_reads_not_uploaded_to(a, 1000).unwrap();
    assert_eq!(left[0].chip(), "1005");
    up.stop();
    run.recv_timeout(Duration::from_secs(10)).expect("stopped");
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn auto_upload_starts_again_after_a_run_panicked() {
    // Before, a panic poisoned the run lock and every later start returned at once.
    let path = "./test_uploader_after_panic.sqlite";
    let (up, sqlite) = uploader(path);
    let t = up.clone();
    _ = thread::spawn(move || {
        let _held = t.run_lock.lock().unwrap();
        panic!("a run that panicked");
    }).join();
    assert!(up.run_lock.is_poisoned());
    let run = start(&up);
    wait_for(&up, Status::Running);
    up.stop();
    run.recv_timeout(Duration::from_secs(5)).expect("stopped");
    wait_for(&up, Status::Stopped);
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn the_error_total_counts_each_failed_request_once() {
    let path = "./test_uploader_error_total.sqlite";
    let (url_a, batches_a) = fake_remote(Mode::Status500);
    let (url_b, _) = fake_remote(Mode::Ok);
    let (up, sqlite) = uploader_with(path, |sq| {
        sq.save_api(&remote(0, "a", &url_a, true)).unwrap();
        sq.save_api(&remote(0, "b", &url_b, true)).unwrap();
        sq.save_reads(&test_reads(5)).unwrap();
    });
    let run = start(&up);
    let begin = Instant::now();
    while batches_a.lock().unwrap().len() < 4 {
        assert!(begin.elapsed() < Duration::from_secs(10), "never retried");
        up.wake();
        thread::sleep(Duration::from_millis(50));
    }
    up.stop();
    run.recv_timeout(Duration::from_secs(10)).expect("stopped");
    let failed = batches_a.lock().unwrap().len();
    assert_eq!(up.info.lock().unwrap().total_errors, failed);
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn stopping_when_nothing_is_running_is_already_stopped() {
    let path = "./test_uploader_stop_idle.sqlite";
    let (up, sqlite) = uploader(path);
    up.stop();
    assert_eq!(up.status(), Status::Stopped);
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn a_stop_cancels_a_start_waiting_for_the_last_run() {
    let path = "./test_uploader_cancel_waiting.sqlite";
    let (up, sqlite) = uploader(path);
    assert!(!up.cancel(), "nothing to stop");
    // The last run is still finishing a request.
    let held = up.run_lock.lock().unwrap();
    *up.status.lock().unwrap() = Status::Stopping;
    let before = up.generation.load(Ordering::SeqCst);
    let waiting = start(&up);
    let begin = Instant::now();
    while up.generation.load(Ordering::SeqCst) == before {
        assert!(begin.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(1));
    }
    assert!(up.cancel(), "the start was stopped");
    drop(held);
    waiting.recv_timeout(Duration::from_secs(5)).expect("the start never ran");
    assert_eq!(up.status(), Status::Stopped);
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn errors_are_cleared_once_the_failing_api_is_turned_off() {
    // Before, they stayed until another API uploaded something, so the screen went on
    // showing an upload error with nothing failing.
    let path = "./test_uploader_errors_cleared.sqlite";
    let (url, _) = fake_remote(Mode::Status500);
    let (up, sqlite) = uploader_with(path, |sq| {
        sq.save_api(&remote(0, "a", &url, true)).unwrap();
        sq.save_reads(&test_reads(5)).unwrap();
    });
    let run = start(&up);
    let wait_for_errors = |wanted: bool| {
        let begin = Instant::now();
        while (up.info.lock().unwrap().errors > 0) != wanted {
            assert!(begin.elapsed() < Duration::from_secs(5), "errors stuck at {}", up.info.lock().unwrap().errors);
            up.wake();
            thread::sleep(Duration::from_millis(20));
        }
    };
    wait_for_errors(true);
    {
        let mut sq = sqlite.lock().unwrap();
        let mut api = sq.get_apis().unwrap().remove(0);
        api.set_enabled(false);
        sq.save_api(&api).unwrap();
    }
    wait_for_errors(false);
    assert_eq!(up.status(), Status::Running);
    assert!(up.info.lock().unwrap().total_errors > 0, "the total is kept");
    up.stop();
    run.recv_timeout(Duration::from_secs(10)).expect("stopped");
    drop(up);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}
