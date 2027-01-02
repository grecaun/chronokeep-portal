//! Changing settings from a client.

use std::{sync::{Arc, Mutex}, thread, time::{Duration, Instant}};

use crate::database::Database;
use crate::remote::uploader::Status;

#[test]
fn a_shorter_upload_interval_is_used_straight_away() {
    // Before, it was only used once the old interval (here ten minutes) had finished.
    use crate::{network::api, remote::remote_util::tests::{fake_remote, reads, Mode}};
    let path = "./test_settings_upload_interval.sqlite";
    let (url, received) = fake_remote(Mode::Ok);
    let mut kept = None;
    let input = "{\"command\":\"settings_set\",\"settings\":[{\"name\":\"SETTING_UPLOAD_INTERVAL\",\"value\":\"1\"}]}\n";
    super::serve_with(path, true, Arc::new(Mutex::new(Vec::new())), input, |control, sqlite, uploader| {
        control.lock().unwrap().upload_interval = 600;
        crate::database::sqlite::tests::set_auto_upload(&mut sqlite.lock().unwrap(), true);
        sqlite.lock().unwrap().save_api(&api::Api::new(0, String::from("Test"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF),
            String::from("key"), url, true, false, String::new())).unwrap();
        let running = uploader.clone();
        thread::spawn(move || running.run());
        let begin = Instant::now();
        while uploader.status() != Status::Running {
            assert!(begin.elapsed() < Duration::from_secs(5), "uploader started");
            thread::sleep(Duration::from_millis(10));
        }
        // Give it time to find nothing to upload and start waiting.
        thread::sleep(Duration::from_millis(500));
        sqlite.lock().unwrap().save_reads(&reads(3)).unwrap();
        kept = Some((sqlite.clone(), uploader.clone()));
    });
    let (sqlite, uploader) = kept.unwrap();
    let begin = Instant::now();
    while received.lock().unwrap().is_empty() {
        assert!(begin.elapsed() < Duration::from_secs(5), "uploaded without waiting out the old interval");
        thread::sleep(Duration::from_millis(20));
    }
    uploader.stop();
    let begin = Instant::now();
    while uploader.status() != Status::Stopped && begin.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(20));
    }
    drop(uploader);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}
