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
            {"id": 2, "nickname": "Main", "kind": "CHRONOKEEP_REMOTE", "token": "k1", "uri": "https://api.chronokeep.com/", "enabled": true, "heartbeat": true, "device_name": "fin"},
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
        ("Main", "k1", "https://api.chronokeep.com/", true, true, "fin"));
    assert_eq!((apis[1].nickname(), apis[1].token(), apis[1].uri(), apis[1].enabled(), apis[1].heartbeat(), apis[1].device_name()),
        ("Self", "k2", "http://10.0.0.2/", false, false, ""));
    drop(sq);
    _ = std::fs::remove_file(path);
}
