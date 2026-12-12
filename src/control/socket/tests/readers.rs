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

//! Keeping the reader list in step with the database when a reader is saved.

use crate::control::socket::{apply_saved_reader, command_succeeded, reader_id_for_save, set_clock};
use crate::database::{sqlite::tests::setup_tests, Database};
use crate::reader::{self, Reader};

fn zebra(id: i64, name: &str, ip: &str) -> Reader {
    Reader::new_no_repeaters(id, String::from(reader::READER_KIND_ZEBRA), String::from(name), String::from(ip), 5084, 0).unwrap()
}

/// (id, name, ip) of each reader in the list, sorted by name.
fn list(readers: &Vec<Reader>) -> Vec<(i64, String, String)> {
    let mut out: Vec<_> = readers.iter().map(|r| (r.id(), String::from(r.nickname()), String::from(r.ip_address()))).collect();
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

#[test]
fn a_new_reader_gets_its_saved_id() {
    let mut readers = vec![zebra(1, "Finish", "10.0.0.1")];
    apply_saved_reader(&mut readers, zebra(0, "Start", "10.0.0.2"), 2);
    assert_eq!(list(&readers), [(1, "Finish".into(), "10.0.0.1".into()), (2, "Start".into(), "10.0.0.2".into())]);
}

#[test]
fn re_adding_a_reader_by_name_updates_it() {
    // Before, adding "finish" when "Finish" was listed added a second row to the
    // database (its names are case-sensitive) while the list showed one reader.
    let path = "./test_socket_readd_reader.sqlite";
    let mut sq = setup_tests(path);
    let first = sq.save_reader(&zebra(0, "Finish", "10.0.0.1")).unwrap();
    let mut readers = vec![zebra(first, "Finish", "10.0.0.1")];
    let id = reader_id_for_save(&readers, 0, " finish ");
    assert_eq!(id, first);
    let again = zebra(id, "finish", "10.0.0.9");
    let saved = sq.save_reader(&again).unwrap();
    apply_saved_reader(&mut readers, again, saved);
    assert_eq!(list(&readers), [(first, "finish".into(), "10.0.0.9".into())]);
    let in_db: Vec<(i64, String)> = sq.get_readers().unwrap().iter().map(|r| (r.id(), String::from(r.nickname()))).collect();
    assert_eq!(in_db, [(first, String::from("finish"))]);
    drop(sq);
    _ = std::fs::remove_file(path);
}

#[test]
fn a_new_name_gets_a_new_reader() {
    let readers = vec![zebra(1, "Finish", "10.0.0.1")];
    assert_eq!(reader_id_for_save(&readers, 0, "Start"), 0);
    assert_eq!(reader_id_for_save(&readers, 7, "Finish"), 7, "an id given is kept");
}

#[test]
fn editing_a_reader_updates_that_one_by_id() {
    let mut readers = vec![zebra(1, "Finish", "10.0.0.1"), zebra(2, "Start", "10.0.0.2")];
    apply_saved_reader(&mut readers, zebra(2, "Start Line", "10.0.0.3"), 2);
    assert_eq!(list(&readers), [(1, "Finish".into(), "10.0.0.1".into()), (2, "Start Line".into(), "10.0.0.3".into())]);
}

#[test]
fn renaming_a_reader_to_another_ones_name_drops_the_other() {
    // The database replaces the other row (names are unique), so the list must too.
    let mut readers = vec![zebra(1, "Finish", "10.0.0.1"), zebra(2, "Start", "10.0.0.2")];
    apply_saved_reader(&mut readers, zebra(2, "Finish", "10.0.0.2"), 2);
    assert_eq!(list(&readers), [(2, "Finish".into(), "10.0.0.2".into())]);
}

#[test]
fn a_command_that_runs_but_fails_is_an_error() {
    assert!(command_succeeded(Err(std::io::Error::other("no such program"))).is_err());
    #[cfg(windows)]
    {
        let ok = std::process::Command::new("cmd").args(["/C", "exit 0"]).status();
        let bad = std::process::Command::new("cmd").args(["/C", "exit 3"]).status();
        assert!(command_succeeded(ok).is_ok());
        assert!(command_succeeded(bad).is_err());
    }
    #[cfg(unix)]
    {
        assert!(command_succeeded(std::process::Command::new("true").status()).is_ok());
        assert!(command_succeeded(std::process::Command::new("false").status()).is_err());
    }
}

#[test]
fn the_time_is_set_even_without_a_hardware_clock() {
    // Runs the commands, with those starting with `failing` not working.
    let set = |failing: &str| {
        let mut ran = Vec::new();
        let result = set_clock(|args| {
            ran.push(args.join(" "));
            if args[0] == failing { Err(String::from("failed")) } else { Ok(()) }
        }, &["date", "--set=now"]);
        (result.is_ok(), ran)
    };
    let both = vec![String::from("date --set=now"), String::from("hwclock -w")];
    assert_eq!(set(""), (true, both.clone()));
    assert_eq!(set("hwclock"), (true, both));
    // A time that couldn't be set isn't saved to the hardware clock.
    assert_eq!(set("date"), (false, vec![String::from("date --set=now")]));
}

#[test]
fn starting_a_busy_reader_keeps_it_in_the_list() {
    use crate::reader::{Reader, ReaderStatus, READER_KIND_ZEBRA};
    use std::sync::{Arc, Mutex};
    for status in [ReaderStatus::ConnectingKeepalive, ReaderStatus::Connected] {
        let reader = Reader::new_no_repeaters(7, String::from(READER_KIND_ZEBRA), String::from("Finish"), String::from("127.0.0.1"), 5084, 0).unwrap();
        *reader.status.lock().unwrap() = status.clone();
        let running = reader.keepalive.clone();
        let readers = Arc::new(Mutex::new(vec![reader]));
        let got = super::serve("./test_start_busy_reader.sqlite", true, readers.clone(), "{\"command\":\"reader_start\",\"id\":7}\n");
        assert!(got.iter().any(|l| l.contains("ALREADY_RUNNING")), "{got:?}");
        let left = readers.lock().unwrap();
        assert_eq!(left.len(), 1, "{status:?}: still listed, so it can be stopped");
        assert_eq!(left[0].id(), 7);
        assert!(Arc::ptr_eq(&left[0].keepalive, &running), "the same connection");
        assert!(*running.lock().unwrap(), "left running");
    }
}

/// The ids in the list, in order.
fn order(readers: &Vec<Reader>) -> Vec<i64> {
    readers.iter().map(|r| r.id()).collect()
}

#[test]
fn saving_a_reader_keeps_its_place_in_the_list() {
    let mut readers = vec![zebra(1, "A", "10.0.0.1"), zebra(2, "B", "10.0.0.2"), zebra(3, "C", "10.0.0.3")];
    apply_saved_reader(&mut readers, zebra(1, "A", "10.0.0.9"), 1);
    assert_eq!(order(&readers), [1, 2, 3]);
    // B's name goes to C, which drops B.
    apply_saved_reader(&mut readers, zebra(3, "B", "10.0.0.3"), 3);
    assert_eq!(order(&readers), [1, 3]);
}

#[test]
fn starting_and_stopping_keep_the_order_of_the_list() {
    use std::sync::{Arc, Mutex};
    // Nothing listens on these ports, so connecting fails straight away.
    let list: Vec<Reader> = (1..=3).map(|id| Reader::new_no_repeaters(id, String::from(reader::READER_KIND_ZEBRA), format!("R{id}"), String::from("127.0.0.1"), 1, 0).unwrap()).collect();
    let readers = Arc::new(Mutex::new(list));
    for command in ["reader_start_all", "reader_stop_all"] {
        super::serve("./test_reader_order.sqlite", true, readers.clone(), &format!("{{\"command\":\"{command}\"}}\n"));
        assert_eq!(order(&readers.lock().unwrap()), [1, 2, 3], "{command}");
    }
    for command in ["reader_start", "reader_stop"] {
        super::serve("./test_reader_order.sqlite", true, readers.clone(), &format!("{{\"command\":\"{command}\",\"id\":1}}\n"));
        assert_eq!(order(&readers.lock().unwrap()), [1, 2, 3], "{command}");
    }
}
