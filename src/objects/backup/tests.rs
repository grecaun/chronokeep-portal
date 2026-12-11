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
use crate::database::{sqlite::tests::setup_tests, Database};

/// A backup like one portal writes: every reader and API keeps the id it had in the
/// old database.
fn backup() -> Backup {
    serde_json::from_str(r#"{
        "name": "Portal", "readWindow": 25, "chipType": "DEC", "playSound": true,
        "volume": 1.0, "voice": "Emily", "autoRemote": true, "uploadInterval": 5,
        "ntfyUrl": "", "ntfyUser": "", "ntfyPass": "", "ntfyTopic": "", "enableNtfy": false,
        "readers": [
            {"id": 3, "nickname": "Finish", "kind": "ZEBRA", "ip_address": "192.168.1.250", "port": 5084, "auto_connect": 1},
            {"id": 7, "nickname": "Start", "kind": "ZEBRA", "ip_address": "192.168.1.251", "port": 5084, "auto_connect": 0}
        ],
        "api": [
            {"id": 2, "nickname": "Main", "kind": "CHRONOKEEP_REMOTE", "token": "k1", "uri": "https://remote.chronokeep.com/", "enabled": true, "heartbeat": true, "device_name": "fin"},
            {"id": 5, "nickname": "Self", "kind": "CHRONOKEEP_REMOTE_SELF", "token": "k2", "uri": "http://10.0.0.2/", "enabled": false, "heartbeat": false, "device_name": ""}
        ]
    }"#).unwrap()
}

#[test]
fn restoring_into_a_new_database_saves_every_reader_and_api() {
    // Before, the backup's ids made each save an update of a row that wasn't there,
    // so a restored portal came up with no readers and no Remote APIs.
    let path = "./test_backup_restore.sqlite";
    let mut sq = setup_tests(path);
    restore_readers_and_apis(&mut sq, &backup());

    let mut readers: Vec<(String, String, u16)> = sq.get_readers().unwrap().iter()
        .map(|r| (String::from(r.nickname()), String::from(r.ip_address()), r.port())).collect();
    readers.sort();
    assert_eq!(readers, [
        (String::from("Finish"), String::from("192.168.1.250"), 5084),
        (String::from("Start"), String::from("192.168.1.251"), 5084),
    ]);

    let mut apis = sq.get_apis().unwrap();
    apis.sort_by(|a, b| a.nickname().cmp(b.nickname()));
    assert_eq!(apis.len(), 2);
    assert_eq!((apis[0].nickname(), apis[0].token(), apis[0].uri(), apis[0].enabled(), apis[0].heartbeat(), apis[0].device_name()),
        ("Main", "k1", "https://remote.chronokeep.com/", true, true, "fin"));
    assert_eq!((apis[1].nickname(), apis[1].token(), apis[1].uri(), apis[1].enabled(), apis[1].heartbeat(), apis[1].device_name()),
        ("Self", "k2", "http://10.0.0.2/", false, false, ""));
    drop(sq);
    _ = std::fs::remove_file(path);
}

#[test]
fn restored_apis_get_the_same_address_rule_as_saving_one() {
    let path = "./test_backup_api_address.sqlite";
    let mut sq = setup_tests(path);
    let mut b = backup();
    b.api = serde_json::from_str(r#"[
        {"id": 2, "nickname": "Main", "kind": "CHRONOKEEP_REMOTE", "token": "k1", "uri": "", "enabled": true, "heartbeat": true, "device_name": ""},
        {"id": 5, "nickname": "Self", "kind": "CHRONOKEEP_REMOTE_SELF", "token": "k2", "uri": " http://10.0.0.2:8181 ", "enabled": true, "heartbeat": false, "device_name": ""}
    ]"#).unwrap();
    restore_readers_and_apis(&mut sq, &b);
    let mut apis = sq.get_apis().unwrap();
    apis.sort_by(|a, b| a.nickname().cmp(b.nickname()));
    assert_eq!(apis[0].uri(), crate::network::api::API_URI_CHRONOKEEP_REMOTE);
    assert_eq!(apis[1].uri(), "http://10.0.0.2:8181/");
    drop(sq);
    _ = std::fs::remove_file(path);
}

#[test]
fn every_setting_is_restored() {
    // Before, the screen type and beep interval weren't in the backup at all, so a
    // portal restored from it came up with the default screen driver.
    let path = "./test_backup_settings.sqlite";
    let mut sq = setup_tests(path);
    let mut b = backup();
    b.screen_type = Some(String::from(crate::types::TYPE_SCREEN_PCF8574T));
    b.beep_ignore = Some(15);
    b.ntfy_topic = String::from("finish-line");
    restore_settings(&mut sq, &b);
    let value = |name: &str| String::from(sq.get_setting(name).unwrap().value());
    assert_eq!(value(crate::control::SETTING_PORTAL_NAME), "Portal");
    assert_eq!(value(crate::control::SETTING_READ_WINDOW), "25");
    assert_eq!(value(crate::control::SETTING_UPLOAD_INTERVAL), "5");
    assert_eq!(value(crate::control::SETTING_NTFY_TOPIC), "finish-line");
    assert_eq!(value(crate::control::SETTING_SCREEN_TYPE), crate::types::TYPE_SCREEN_PCF8574T);
    assert_eq!(value(crate::control::SETTING_BEEP_IGNORE), "15");
    drop(sq);
    _ = std::fs::remove_file(path);
}

#[test]
fn an_older_backup_still_restores() {
    // backup() has no screen type or beep interval, like one written before they were added.
    let b = backup();
    assert_eq!((b.screen_type, b.beep_ignore), (None, None));
}

#[test]
fn a_saved_backup_reads_back_the_same() {
    let path = "./test_backup_round_trip.json";
    let mut b = backup();
    b.screen_type = Some(String::from(crate::types::TYPE_SCREEN_PCF8574T));
    b.beep_ignore = Some(15);
    // Over an older backup, and with nothing left behind.
    std::fs::write(path, "an older backup").unwrap();
    save_backup(&b, Path::new(path));
    assert!(!Path::new("./test_backup_round_trip.json.new").exists());
    let text = std::fs::read_to_string(path).unwrap();
    _ = std::fs::remove_file(path);
    let back: Backup = serde_json::from_str(&text).unwrap();
    assert_eq!(back.screen_type.as_deref(), Some(crate::types::TYPE_SCREEN_PCF8574T));
    assert_eq!(back.beep_ignore, Some(15));
    assert_eq!(back.readers.len(), 2);
    assert_eq!(back.api.len(), 2);
}

#[test]
fn a_backup_from_the_database_restores_the_same_portal() {
    let from = "./test_backup_from_db.sqlite";
    let to = "./test_backup_from_db_restored.sqlite";
    let mut sq = setup_tests(from);
    restore_readers_and_apis(&mut sq, &backup());
    let mut b = backup();
    b.ntfy_topic = String::from("finish-line");
    restore_settings(&mut sq, &b);
    let made = from_database(&mut sq).unwrap();
    assert_eq!((made.name.as_str(), made.read_window, made.ntfy_topic.as_str()), ("Portal", 25, "finish-line"));
    assert_eq!((made.readers.len(), made.api.len()), (2, 2));

    let mut restored = setup_tests(to);
    restore_readers_and_apis(&mut restored, &made);
    restore_settings(&mut restored, &made);
    let again = from_database(&mut restored).unwrap();
    let addresses = |b: &Backup| -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = b.api.iter().map(|a| (a.nickname().to_string(), a.uri().to_string())).collect();
        out.sort();
        out
    };
    assert_eq!(addresses(&again), addresses(&made));
    assert_eq!((again.name, again.ntfy_topic, again.readers.len()), (made.name, made.ntfy_topic, 2));
    drop(sq);
    drop(restored);
    _ = std::fs::remove_file(from);
    _ = std::fs::remove_file(to);
}

#[test]
fn the_backup_is_kept_next_to_the_database() {
    assert_eq!(backup_path(Path::new("/portal/chronokeep-portal.sqlite")), Path::new("/portal/portal_backup.json"));
    assert_eq!(backup_path(Path::new("./chronokeep-portal.sqlite")), Path::new("./portal_backup.json"));
}
