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

//! Saving the list of APIs a client sends.

use std::fs;

use crate::control::socket::{errors::Errors, save_api_list, save_one_api};
use crate::database::{sqlite::tests::setup_tests, Database};
use crate::network::api::{self, Api};

fn remote(id: i64, name: &str, kind: &str, uri: &str) -> Api {
    Api::new(id, String::from(name), String::from(kind), format!("key-{name}"), String::from(uri), true, true, String::new())
}

/// The saved APIs as (name, uri), sorted by name.
fn saved(sq: &crate::database::sqlite::SQLite) -> Vec<(String, String)> {
    let mut apis: Vec<(String, String)> = sq.get_apis().unwrap().iter()
        .map(|a| (String::from(a.nickname()), String::from(a.uri())))
        .collect();
    apis.sort();
    apis
}

#[test]
fn saves_several_remote_apis_at_once() {
    let path = "./test_api_save_several.sqlite";
    let mut sq = setup_tests(path);
    save_api_list(&mut sq, vec![
        remote(0, "a", api::API_TYPE_CHRONOKEEP_REMOTE, "https://remote.chronokeep.com/"),
        remote(0, "b", api::API_TYPE_CHRONOKEEP_REMOTE_SELF, "https://remote.example.com/"),
        remote(0, "c", api::API_TYPE_CHRONOKEEP_REMOTE_SELF, "http://192.168.1.10:8181/"),
    ]).unwrap();
    assert_eq!(saved(&sq).len(), 3);
    drop(sq);
    _ = fs::remove_file(path);
}

#[test]
fn adds_remote_apis_alongside_one_already_saved() {
    let path = "./test_api_save_alongside.sqlite";
    let mut sq = setup_tests(path);
    let first = sq.save_api(&remote(0, "a", api::API_TYPE_CHRONOKEEP_REMOTE, "https://remote.chronokeep.com/")).unwrap();
    // a client sends the whole list back: the saved one plus two new ones
    save_api_list(&mut sq, vec![
        remote(first, "a", api::API_TYPE_CHRONOKEEP_REMOTE, "https://remote.chronokeep.com/"),
        remote(0, "b", api::API_TYPE_CHRONOKEEP_REMOTE_SELF, "https://remote.example.com/"),
        remote(0, "c", api::API_TYPE_CHRONOKEEP_REMOTE_SELF, "http://192.168.1.10:8181/"),
    ]).unwrap();
    let names: Vec<String> = saved(&sq).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["a", "b", "c"]);
    drop(sq);
    _ = fs::remove_file(path);
}

#[test]
fn every_uri_is_saved_ending_in_a_slash() {
    let path = "./test_api_save_slash.sqlite";
    let mut sq = setup_tests(path);
    save_api_list(&mut sq, vec![
        remote(0, "a", api::API_TYPE_CHRONOKEEP_REMOTE, "https://remote.chronokeep.com"),
        remote(0, "b", api::API_TYPE_CHRONOKEEP_REMOTE_SELF, "https://remote.example.com/"),
    ]).unwrap();
    assert_eq!(saved(&sq), [
        (String::from("a"), String::from("https://remote.chronokeep.com/")),
        (String::from("b"), String::from("https://remote.example.com/")),
    ]);
    drop(sq);
    _ = fs::remove_file(path);
}

#[test]
fn saves_nothing_if_any_api_is_another_kind() {
    let path = "./test_api_save_invalid.sqlite";
    let mut sq = setup_tests(path);
    let result = save_api_list(&mut sq, vec![
        remote(0, "a", api::API_TYPE_CHRONOKEEP_REMOTE, "https://remote.chronokeep.com/"),
        remote(0, "b", "CHRONOKEEP_RESULTS", "https://api.chronokeep.com/"),
    ]);
    assert!(matches!(result, Err(Errors::InvalidApiType { .. })), "{result:?}");
    assert!(saved(&sq).is_empty());
    drop(sq);
    _ = fs::remove_file(path);
}

#[test]
fn what_a_save_leaves_out_stays_as_it_was() {
    let path = "./test_api_save_left_out.sqlite";
    let mut sq = setup_tests(path);
    let kind = String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF);
    let id = sq.save_api(&Api::new(0, String::from("a"), kind.clone(), String::from("key"),
        String::from("http://10.0.0.2:8181/"), false, true, String::from("Finish"))).unwrap();
    // A client that doesn't know about these fields renames the API, then saves the whole list.
    let left_out = |id: i64, name: &str| Api::from_save(id, String::from(name), kind.clone(), format!("key-{name}"),
        String::from("http://10.0.0.2:8181/"), None, None, None);
    save_one_api(&mut sq, left_out(id, "b")).unwrap();
    save_api_list(&mut sq, vec![left_out(id, "c")]).unwrap();
    let apis = sq.get_apis().unwrap();
    assert_eq!(apis.len(), 1);
    assert_eq!(apis[0].nickname(), "c");
    assert!(!apis[0].enabled(), "still turned off");
    assert!(apis[0].heartbeat());
    assert_eq!(apis[0].device_name(), "Finish");
    // A new one is turned on, without heartbeat.
    let new = save_one_api(&mut sq, left_out(0, "new")).unwrap();
    let apis = sq.get_apis().unwrap();
    let new = apis.iter().find(|a| a.id() == new).unwrap();
    assert!(new.enabled() && !new.heartbeat());
    drop(sq);
    _ = fs::remove_file(path);
}

#[test]
fn chronokeep_remote_always_gets_its_own_address() {
    // Before, saving the list kept whatever address came with it, even a blank one.
    let path = "./test_api_save_remote_address.sqlite";
    let mut sq = setup_tests(path);
    save_api_list(&mut sq, vec![
        remote(0, "a", api::API_TYPE_CHRONOKEEP_REMOTE, ""),
        remote(0, "b", api::API_TYPE_CHRONOKEEP_REMOTE_SELF, "  http://10.0.0.2:8181  "),
    ]).unwrap();
    assert_eq!(saved(&sq), [
        (String::from("a"), String::from(api::API_URI_CHRONOKEEP_REMOTE)),
        (String::from("b"), String::from("http://10.0.0.2:8181/")),
    ]);
    drop(sq);
    _ = fs::remove_file(path);
}

#[test]
fn adding_an_api_again_updates_the_one_already_saved() {
    // Before, it was replaced: one that was turned off came back on, and every read it
    // had already been sent was sent again.
    let path = "./test_api_save_again.sqlite";
    let mut sq = setup_tests(path);
    let kind = String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF);
    let id = sq.save_api(&Api::new(0, String::from("a"), kind.clone(), String::from("key"),
        String::from("http://10.0.0.2:8181/"), false, true, String::from("Finish"))).unwrap();
    sq.save_reads(&crate::remote::remote_util::tests::reads(3)).unwrap();
    let reads = sq.get_all_reads().unwrap();
    sq.mark_reads_uploaded_to(id, &reads).unwrap();
    // Added as new, without the "/" the address is saved with.
    let again = Api::from_save(-1, String::from("b"), kind.clone(), String::from("key"),
        String::from("http://10.0.0.2:8181"), None, None, None);
    assert_eq!(save_one_api(&mut sq, again).unwrap(), id);
    let apis = sq.get_apis().unwrap();
    assert_eq!(apis.len(), 1);
    assert_eq!(apis[0].nickname(), "b");
    assert!(!apis[0].enabled(), "still turned off");
    assert_eq!(apis[0].device_name(), "Finish");
    assert!(sq.get_reads_not_uploaded_to(id, 10).unwrap().is_empty(), "nothing to send again");
    // Another key is another API.
    let other = Api::from_save(-1, String::from("c"), kind, String::from("other-key"),
        String::from("http://10.0.0.2:8181/"), None, None, None);
    assert_ne!(save_one_api(&mut sq, other).unwrap(), id);
    assert_eq!(sq.get_apis().unwrap().len(), 2);
    drop(sq);
    _ = fs::remove_file(path);
}
