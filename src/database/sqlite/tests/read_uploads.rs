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

fn remote(id: i64, name: &str, enabled: bool) -> api::Api {
    api::Api::new(
        id,
        String::from(name),
        String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF),
        format!("{name}-key"),
        format!("http://{name}.example/"),
        enabled,
        false,
        String::from("pc"),
    )
}

fn new_reads(n: usize) -> Vec<read::Read> {
    (0..n).map(|i| read::Read::new(
        0, format!("{}", 1000 + i), 1_700_000_000 + i as i64, 0, 1_700_000_000 + i as i64, 0, 1,
        String::from("Finish"), String::from("-50"), read::READ_UPLOADED_FALSE,
    )).collect()
}

fn ids(reads: &[read::Read]) -> Vec<i64> {
    reads.iter().map(|r| r.id()).collect()
}

fn uploaded_ids(sq: &SQLite) -> Vec<i64> {
    let mut out: Vec<i64> = sq.get_all_reads().unwrap().iter()
        .filter(|r| r.uploaded() == read::READ_UPLOADED_TRUE)
        .map(|r| r.id())
        .collect();
    out.sort();
    out
}

#[test]
fn reads_are_tracked_for_each_api() {
    let path = "./test_read_uploads_per_api.sqlite";
    {
        let mut sq = setup_uploading(path);
        let a = sq.save_api(&remote(0, "a", true)).unwrap();
        let b = sq.save_api(&remote(0, "b", false)).unwrap();
        sq.save_reads(&new_reads(10)).unwrap();
        let all = sq.get_reads_not_uploaded_to(a, 100).unwrap();
        assert_eq!(all.len(), 10);

        // Send the first four to a.
        let sent = all[..4].to_vec();
        assert_eq!(sq.mark_reads_uploaded_to(a, &sent).unwrap(), 4);
        // Marking again changes nothing.
        assert_eq!(sq.mark_reads_uploaded_to(a, &sent).unwrap(), 0);
        assert_eq!(ids(&sq.get_reads_not_uploaded_to(a, 100).unwrap()), ids(&all[4..]));
        // b was off when they were read, so none are waiting for it.
        assert!(sq.get_reads_not_uploaded_to(b, 100).unwrap().is_empty());
        // With b off, reads sent to a count as uploaded.
        assert_eq!(uploaded_ids(&sq), ids(&sent));

        // Turning b on doesn't change those, but new reads have to go to both.
        sq.save_api(&remote(b, "b", true)).unwrap();
        assert_eq!(uploaded_ids(&sq), ids(&sent));
        sq.save_reads(&new_reads(12)).unwrap();
        let both = sq.get_reads_not_uploaded_to(b, 100).unwrap();
        assert_eq!(both.len(), 2);
        sq.mark_reads_uploaded_to(a, &both).unwrap();
        assert_eq!(uploaded_ids(&sq), ids(&sent));
        sq.mark_reads_uploaded_to(b, &both[..1].to_vec()).unwrap();
        assert_eq!(uploaded_ids(&sq), [ids(&sent), ids(&both[..1])].concat());

        // Turning b off again counts everything sent to a.
        sq.save_api(&remote(b, "b", false)).unwrap();
        assert_eq!(uploaded_ids(&sq), [ids(&sent), ids(&both)].concat());
    }
    finalize_tests(path);
}

#[test]
fn not_uploaded_reads_are_limited_oldest_first() {
    let path = "./test_read_uploads_limit.sqlite";
    {
        let mut sq = setup_uploading(path);
        let a = sq.save_api(&remote(0, "a", true)).unwrap();
        sq.save_reads(&new_reads(10)).unwrap();
        let all = sq.get_all_reads().unwrap();
        let first = sq.get_reads_not_uploaded_to(a, 3).unwrap();
        assert_eq!(ids(&first), ids(&all[..3]));
        sq.mark_reads_uploaded_to(a, &first).unwrap();
        assert_eq!(ids(&sq.get_reads_not_uploaded_to(a, 3).unwrap()), ids(&all[3..6]));
    }
    finalize_tests(path);
}

#[test]
fn removing_an_api_forgets_what_it_was_sent() {
    let path = "./test_read_uploads_remove_api.sqlite";
    {
        let mut sq = setup_uploading(path);
        let a = sq.save_api(&remote(0, "a", true)).unwrap();
        sq.save_reads(&new_reads(5)).unwrap();
        let all = sq.get_all_reads().unwrap();
        sq.mark_reads_uploaded_to(a, &all).unwrap();
        assert_eq!(uploaded_ids(&sq).len(), 5);
        sq.delete_api(&a).unwrap();
        assert!(uploaded_ids(&sq).is_empty(), "nothing is uploaded with no APIs");
        // Added again, it's a new API and gets what's read from then on.
        let a2 = sq.save_api(&remote(0, "a", true)).unwrap();
        assert_ne!(a, a2);
        assert!(sq.get_reads_not_uploaded_to(a2, 100).unwrap().is_empty());
        sq.save_reads(&new_reads(6)).unwrap();
        assert_eq!(sq.get_reads_not_uploaded_to(a2, 100).unwrap().len(), 1);
    }
    finalize_tests(path);
}

#[test]
fn replacing_an_api_by_name_forgets_what_it_was_sent() {
    let path = "./test_read_uploads_replace_api.sqlite";
    {
        let mut sq = setup_uploading(path);
        let a = sq.save_api(&remote(0, "a", true)).unwrap();
        sq.save_reads(&new_reads(3)).unwrap();
        let all = sq.get_all_reads().unwrap();
        sq.mark_reads_uploaded_to(a, &all).unwrap();
        // Same nickname, so the old row is replaced.
        let a2 = sq.save_api(&remote(0, "a", true)).unwrap();
        assert_ne!(a, a2);
        let count: i64 = sq.conn.query_row("SELECT COUNT(*) FROM read_uploads WHERE api_id = ?1", [a], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
        assert_eq!(sq.get_reads_not_uploaded_to(a2, 100).unwrap().len(), 3);
    }
    finalize_tests(path);
}

#[test]
fn deleting_reads_removes_their_upload_records() {
    let path = "./test_read_uploads_delete_reads.sqlite";
    {
        let mut sq = setup_uploading(path);
        let a = sq.save_api(&remote(0, "a", true)).unwrap();
        sq.save_reads(&new_reads(4)).unwrap();
        let all = sq.get_all_reads().unwrap();
        sq.mark_reads_uploaded_to(a, &all).unwrap();
        // The first two reads are at 1_700_000_000 and 1_700_000_001.
        sq.delete_reads(1_700_000_000, 1_700_000_001).unwrap();
        let count: i64 = sq.conn.query_row("SELECT COUNT(*) FROM read_uploads", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 2);
        sq.reset_reads_upload().unwrap();
        assert_eq!(sq.get_reads_not_uploaded_to(a, 100).unwrap().len(), 2);
        sq.delete_all_reads().unwrap();
        let count: i64 = sq.conn.query_row("SELECT COUNT(*) FROM read_uploads", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
    }
    finalize_tests(path);
}

#[test]
fn update_to_v7_counts_uploaded_reads_as_sent_to_enabled_apis() {
    let path = "./test_read_uploads_v7.sqlite";
    {
        let mut sq = setup_uploading(path);
        let on = sq.save_api(&remote(0, "on", true)).unwrap();
        let off = sq.save_api(&remote(0, "off", false)).unwrap();
        sq.save_reads(&new_reads(4)).unwrap();
        // Put the database back to how version 6 left it: no read_uploads, and
        // the first two reads marked uploaded.
        sq.conn.execute("DROP TABLE read_uploads;", []).unwrap();
        sq.conn.execute("UPDATE chip_reads SET uploaded = 1 WHERE seconds < 1700000002;", []).unwrap();
        sq.update(6, 7).unwrap();

        let all = sq.get_all_reads().unwrap();
        assert_eq!(ids(&sq.get_reads_not_uploaded_to(on, 100).unwrap()), ids(&all[2..]));
        let sent_off: i64 = sq.conn.query_row("SELECT COUNT(*) FROM read_uploads WHERE api_id = ?1", [off], |r| r.get(0)).unwrap();
        assert_eq!(sent_off, 0, "nothing was sent to a turned off API");
        let version = sq.get_setting(super::super::DATABASE_VERSION_SETTING).unwrap();
        assert_eq!(version.value(), "7");
    }
    finalize_tests(path);
}

fn auto_vacuum(sq: &SQLite) -> i64 {
    sq.conn.pragma_query_value(None, "auto_vacuum", |r| r.get(0)).unwrap()
}

fn upload_records(sq: &SQLite) -> i64 {
    sq.conn.query_row("SELECT COUNT(*) FROM read_uploads", [], |r| r.get(0)).unwrap()
}

/// A database made from scratch.
fn fresh(path: &str) -> SQLite {
    finalize_tests(path);
    setup_uploading(path)
}

#[test]
fn deleting_reads_leaves_no_upload_records_behind() {
    let path = "./test_read_uploads_delete_cleanup.sqlite";
    {
        let mut sq = fresh(path);
        let a = sq.save_api(&remote(0, "a", true)).unwrap();
        let b = sq.save_api(&remote(0, "b", true)).unwrap();
        sq.save_reads(&new_reads(6)).unwrap();
        let all = sq.get_all_reads().unwrap();
        sq.mark_reads_uploaded_to(a, &all).unwrap();
        sq.mark_reads_uploaded_to(b, &all[..3].to_vec()).unwrap();
        assert_eq!(upload_records(&sq), 9);
        // Reads 0..=2 are at 1_700_000_000 to 1_700_000_002.
        assert_eq!(sq.delete_reads(1_700_000_000, 1_700_000_002).unwrap(), 3);
        let orphans: i64 = sq.conn.query_row(
            "SELECT COUNT(*) FROM read_uploads WHERE chip_id NOT IN (SELECT chip_id FROM chip_reads)", [], |r| r.get(0)).unwrap();
        assert_eq!(orphans, 0);
        assert_eq!(upload_records(&sq), 3, "only a's records for the reads left");
        sq.delete_all_reads().unwrap();
        assert_eq!(upload_records(&sq), 0);
    }
    finalize_tests(path);
}

#[test]
fn compact_removes_upload_records_for_missing_reads_and_apis() {
    let path = "./test_compact_orphans.sqlite";
    {
        let mut sq = fresh(path);
        let a = sq.save_api(&remote(0, "a", true)).unwrap();
        sq.save_reads(&new_reads(2)).unwrap();
        let all = sq.get_all_reads().unwrap();
        sq.mark_reads_uploaded_to(a, &all).unwrap();
        // Left behind by something outside portal's own deletes.
        sq.conn.execute("INSERT INTO read_uploads (chip_id, api_id) VALUES (9999, ?1), (?2, 9999);", [a, all[0].id()]).unwrap();
        let result = sq.compact().unwrap();
        assert_eq!(result.removed_upload_records, 2);
        assert_eq!(upload_records(&sq), 2);
    }
    finalize_tests(path);
}

#[test]
fn new_databases_use_auto_vacuum() {
    let path = "./test_compact_new.sqlite";
    {
        let mut sq = fresh(path);
        assert_eq!(auto_vacuum(&sq), 1, "FULL");
        assert!(!sq.compact().unwrap().vacuumed, "nothing to do on a new database");
    }
    finalize_tests(path);
}

#[test]
fn deleting_reads_shrinks_the_file_with_auto_vacuum() {
    let path = "./test_compact_shrinks.sqlite";
    {
        let mut sq = fresh(path);
        sq.save_reads(&new_reads(5000)).unwrap();
        let full = sq.file_size().unwrap();
        sq.delete_all_reads().unwrap();
        assert!(sq.file_size().unwrap() < full / 4, "space was given back without a VACUUM");
    }
    finalize_tests(path);
}

#[test]
fn compact_switches_an_old_database_to_auto_vacuum() {
    let path = "./test_compact_switch.sqlite";
    {
        let mut sq = fresh(path);
        // How databases made before auto vacuum are set up.
        sq.conn.pragma_update(None, "auto_vacuum", "NONE").unwrap();
        sq.conn.execute_batch("VACUUM;").unwrap();
        assert_eq!(auto_vacuum(&sq), 0);
        sq.save_reads(&new_reads(5000)).unwrap();
        sq.delete_reads(0, 1_700_004_000).unwrap();
        let result = sq.compact().unwrap();
        assert!(result.vacuumed);
        assert!(result.size_after < result.size_before, "{result:?}");
        assert_eq!(auto_vacuum(&sq), 1);
        assert_eq!(sq.get_all_reads().unwrap().len(), 999, "reads kept");
        // Once switched there's nothing left to reclaim.
        assert!(!sq.compact().unwrap().vacuumed);
    }
    finalize_tests(path);
}

#[test]
fn manual_bib_reads_keep_their_type() {
    // Before, every read came back from the database as a chip read from a reader.
    let path = "./test_reads_keep_type.sqlite";
    {
        let mut sq = fresh(path);
        let bib = read::Read::new(0, String::from("123"), 1_700_000_000, 0, 1_700_000_000, 0, 0,
            String::from("Finish"), String::from(""), read::READ_UPLOADED_FALSE)
            .with_type(String::from(read::READ_IDENT_TYPE_BIB), String::from(read::READ_KIND_MANUAL));
        let a = sq.save_api(&remote(0, "a", true)).unwrap();
        sq.save_reads(&vec![bib]).unwrap();
        sq.save_reads(&new_reads(1)).unwrap();
        let all = sq.get_all_reads().unwrap();
        assert_eq!(all[0].ident_type(), read::READ_IDENT_TYPE_BIB);
        assert_eq!(all[0].kind(), read::READ_KIND_MANUAL);
        assert_eq!(all[1].ident_type(), read::READ_IDENT_TYPE_CHIP);
        assert_eq!(all[1].kind(), read::READ_KIND_CHIP);
        let pending = sq.get_reads_not_uploaded_to(a, 10).unwrap();
        assert_eq!(pending[0].ident_type(), read::READ_IDENT_TYPE_BIB);
    }
    finalize_tests(path);
}

#[test]
fn update_to_v8_keeps_existing_reads_as_chip_reads() {
    let path = "./test_reads_v8.sqlite";
    {
        let mut sq = fresh(path);
        sq.save_reads(&new_reads(2)).unwrap();
        // Put chip_reads back to how version 7 left it.
        sq.conn.execute_batch("ALTER TABLE chip_reads DROP COLUMN ident_type; ALTER TABLE chip_reads DROP COLUMN kind;").unwrap();
        sq.update(7, 8).unwrap();
        let all = sq.get_all_reads().unwrap();
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|r| r.ident_type() == read::READ_IDENT_TYPE_CHIP && r.kind() == read::READ_KIND_CHIP));
        assert_eq!(sq.get_setting(super::super::DATABASE_VERSION_SETTING).unwrap().value(), "8");
    }
    finalize_tests(path);
}

#[test]
fn pointing_an_api_somewhere_else_starts_it_over() {
    let path = "./test_read_uploads_new_uri.sqlite";
    {
        let mut sq = fresh(path);
        let a = sq.save_api(&remote(0, "a", true)).unwrap();
        sq.save_reads(&new_reads(3)).unwrap();
        let all = sq.get_all_reads().unwrap();
        sq.mark_reads_uploaded_to(a, &all).unwrap();
        // Turning it off and on keeps what it was sent.
        sq.save_api(&remote(a, "a", false)).unwrap();
        sq.save_api(&remote(a, "a", true)).unwrap();
        assert!(sq.get_reads_not_uploaded_to(a, 10).unwrap().is_empty());
        // A new URI is a different server.
        let moved = api::Api::new(a, String::from("a"), String::from(api::API_TYPE_CHRONOKEEP_REMOTE_SELF),
            String::from("a-key"), String::from("http://elsewhere.example/"), true, false, String::from("pc"));
        sq.save_api(&moved).unwrap();
        assert_eq!(sq.get_reads_not_uploaded_to(a, 10).unwrap().len(), 3);
    }
    finalize_tests(path);
}

#[test]
fn not_uploaded_reads_after_an_id() {
    let path = "./test_read_uploads_after.sqlite";
    {
        let mut sq = fresh(path);
        let a = sq.save_api(&remote(0, "a", true)).unwrap();
        sq.save_reads(&new_reads(5)).unwrap();
        let all = sq.get_all_reads().unwrap();
        let after = sq.get_reads_not_uploaded_to_after(a, all[1].id(), 10).unwrap();
        assert_eq!(ids(&after), ids(&all[2..]));
    }
    finalize_tests(path);
}

/// Saves `count` new reads and returns their ids.
fn read_more(sq: &mut SQLite, count: usize) -> Vec<i64> {
    let before = sq.get_all_reads().unwrap().len();
    sq.save_reads(&new_reads(before + count)).unwrap();
    ids(&sq.get_all_reads().unwrap()[before..])
}

#[test]
fn only_reads_from_while_uploading_was_on_are_waiting() {
    let path = "./test_upload_periods.sqlite";
    {
        finalize_tests(path);
        let mut sq = setup_tests(path);
        let a = sq.save_api(&remote(0, "a", true)).unwrap();
        let b = sq.save_api(&remote(0, "b", false)).unwrap();
        read_more(&mut sq, 2);
        set_auto_upload(&mut sq, true);
        let only_a = read_more(&mut sq, 2);
        sq.save_api(&remote(b, "b", true)).unwrap();
        let both = read_more(&mut sq, 2);
        set_auto_upload(&mut sq, false);
        read_more(&mut sq, 2);
        sq.save_api(&remote(a, "a", false)).unwrap();
        set_auto_upload(&mut sq, true);
        let only_b = read_more(&mut sq, 2);
        // Saving a setting or an API as it was, or opening the database again, doesn't change anything.
        set_auto_upload(&mut sq, true);
        sq.save_api(&remote(b, "b", true)).unwrap();
        drop(sq);
        let mut sq = SQLite { conn: rusqlite::Connection::open(path).unwrap() };
        sq.setup().unwrap();
        let after_restart = read_more(&mut sq, 1);

        let waiting = |id: i64| ids(&sq.get_reads_not_uploaded_to(id, 100).unwrap());
        assert_eq!(waiting(a), [only_a, both.clone()].concat());
        assert_eq!(waiting(b), [both, only_b, after_restart].concat());
        let periods = |id: i64| -> i64 { sq.conn.query_row("SELECT COUNT(*) FROM upload_periods WHERE api_id = ?1", [id], |r| r.get(0)).unwrap() };
        assert_eq!((periods(a), periods(b)), (1, 2));
        // Sent ones aren't waiting, but are still from while it was on.
        sq.mark_reads_uploaded_to(a, &sq.get_all_reads().unwrap()).unwrap();
        assert!(sq.get_reads_not_uploaded_to(a, 100).unwrap().is_empty());
        assert_eq!(sq.get_reads_while_uploading(a).unwrap().len(), 4);
    }
    finalize_tests(path);
}

#[test]
fn deleting_every_read_keeps_uploading_new_ones() {
    let path = "./test_upload_periods_delete.sqlite";
    {
        let mut sq = fresh(path);
        let a = sq.save_api(&remote(0, "a", true)).unwrap();
        read_more(&mut sq, 3);
        sq.delete_all_reads().unwrap();
        // Turned off and on with no reads, so the ids have to come from the ones deleted.
        set_auto_upload(&mut sq, false);
        set_auto_upload(&mut sq, true);
        assert_eq!(read_more(&mut sq, 2), ids(&sq.get_reads_not_uploaded_to(a, 100).unwrap()));
    }
    finalize_tests(path);
}

#[test]
fn update_to_v9_only_uploads_reads_from_then_on() {
    for on in [true, false] {
        let path = &format!("./test_upload_periods_v9_{on}.sqlite");
        {
            let mut sq = fresh(path);
            let a = sq.save_api(&remote(0, "a", true)).unwrap();
            read_more(&mut sq, 3);
            set_auto_upload(&mut sq, on);
            // Put the database back to how version 8 left it.
            sq.conn.execute_batch("DROP TABLE upload_periods;").unwrap();
            sq.update(8, super::super::DATABASE_VERSION).unwrap();
            assert_eq!(sq.get_setting(super::super::DATABASE_VERSION_SETTING).unwrap().value(), "9");
            assert!(sq.get_reads_not_uploaded_to(a, 100).unwrap().is_empty());
            assert_eq!(sq.get_all_reads().unwrap().len(), 3, "the reads are kept");
            let new = read_more(&mut sq, 2);
            assert_eq!(ids(&sq.get_reads_not_uploaded_to(a, 100).unwrap()), if on { new } else { vec![] });
        }
        finalize_tests(path);
    }
}
