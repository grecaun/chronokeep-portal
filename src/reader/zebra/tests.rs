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

use std::net::TcpListener;

use super::*;
use super::parse::tests::{tag_report, tlv};
use crate::llrp::parameter_types as pt;

/// A connected pair: portal's end (with the usual short read timeout) and the
/// pretend reader's end.
fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let portal = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    portal.set_read_timeout(Some(Duration::from_millis(STREAM_TIMOUT_MILLISECONDS))).unwrap();
    let (reader, _) = listener.accept().unwrap();
    reader.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    (portal, reader)
}

fn message(kind: u16, id: u32, body: &[u8]) -> Vec<u8> {
    let header: u16 = (1 << 10) + kind;
    let mut out = header.to_be_bytes().to_vec();
    out.extend(((10 + body.len()) as u32).to_be_bytes());
    out.extend(id.to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn success() -> Vec<u8> {
    tlv(pt::LLRP_STATUS, &[0, 0, 0, 0])
}

fn failure() -> Vec<u8> {
    tlv(pt::LLRP_STATUS, &[0, 101, 0, 0])
}

/// Sends `bytes` from the reader and gives them a moment to arrive.
fn send(reader: &mut TcpStream, bytes: &[u8]) {
    reader.write_all(bytes).unwrap();
    reader.flush().unwrap();
    thread::sleep(Duration::from_millis(20));
}

fn read_once(portal: &mut TcpStream, pending: &mut Vec<u8>) -> Result<ReadData, std::io::Error> {
    let buf: &mut [u8; BUFFER_SIZE] = &mut [0; BUFFER_SIZE];
    read(portal, buf, pending)
}

/// The type and id of the next message the reader gets from portal.
fn received(reader: &mut TcpStream) -> (u16, u32) {
    let mut header = [0u8; 10];
    reader.read_exact(&mut header).unwrap();
    let info = llrp::bit_masks::get_msg_type(&header).unwrap();
    let mut body = vec![0u8; info.length as usize - 10];
    reader.read_exact(&mut body).unwrap();
    (info.kind, info.id)
}

fn nothing_received(reader: &mut TcpStream) -> bool {
    reader.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let mut byte = [0u8; 1];
    let none = matches!(reader.read(&mut byte), Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut);
    reader.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    none
}

#[test]
fn a_header_split_across_reads() {
    // Before, a leftover of 1, 4 or 5 bytes read its length partly from old bytes.
    for split in 1..10 {
        let (mut portal, mut reader) = pair();
        let mut pending = Vec::new();
        let msg = message(message_types::ADD_ROSPEC_RESPONSE, 7, &success());
        send(&mut reader, &msg[..split]);
        let first = read_once(&mut portal, &mut pending).unwrap();
        assert!(first.status_messages.is_empty(), "split {split}");
        send(&mut reader, &msg[split..]);
        let second = read_once(&mut portal, &mut pending).unwrap();
        assert_eq!(second.status_messages, vec![(message_types::ADD_ROSPEC_RESPONSE, 7, true)], "split {split}");
        assert!(pending.is_empty());
    }
}

#[test]
fn a_message_spread_over_many_reads() {
    // Before, a message that needed more than two reads was thrown away.
    let (mut portal, mut reader) = pair();
    let mut pending = Vec::new();
    let msg = message(message_types::RO_ACCESS_REPORT, 1, &[tag_report(1, 5), tag_report(2, 6)].concat());
    let mut tags = Vec::new();
    for chunk in msg.chunks(3) {
        send(&mut reader, chunk);
        tags.extend(read_once(&mut portal, &mut pending).unwrap().tags);
    }
    assert_eq!(tags.len(), 2);
}

#[test]
fn several_messages_and_part_of_one_in_a_read() {
    let (mut portal, mut reader) = pair();
    let mut pending = Vec::new();
    let a = message(message_types::ADD_ROSPEC_RESPONSE, 1, &success());
    let b = message(message_types::ENABLE_ROSPEC_RESPONSE, 2, &failure());
    let c = message(message_types::START_ROSPEC_RESPONSE, 3, &success());
    send(&mut reader, &[a, b, c[..5].to_vec()].concat());
    let data = read_once(&mut portal, &mut pending).unwrap();
    assert_eq!(data.status_messages, vec![
        (message_types::ADD_ROSPEC_RESPONSE, 1, true),
        (message_types::ENABLE_ROSPEC_RESPONSE, 2, false),
    ]);
    send(&mut reader, &c[5..]);
    let data = read_once(&mut portal, &mut pending).unwrap();
    assert_eq!(data.status_messages, vec![(message_types::START_ROSPEC_RESPONSE, 3, true)]);
}

#[test]
fn part_of_a_message_survives_a_read_timeout() {
    // Before, a timeout between the two halves of a message dropped the first half.
    let (mut portal, mut reader) = pair();
    let mut pending = Vec::new();
    let msg = message(message_types::DELETE_ROSPEC_RESPONSE, 4, &success());
    send(&mut reader, &msg[..12]);
    read_once(&mut portal, &mut pending).unwrap();
    let timed_out = read_once(&mut portal, &mut pending).unwrap_err();
    assert!(matches!(timed_out.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut));
    send(&mut reader, &msg[12..]);
    let data = read_once(&mut portal, &mut pending).unwrap();
    assert_eq!(data.status_messages, vec![(message_types::DELETE_ROSPEC_RESPONSE, 4, true)]);
}

#[test]
fn a_message_too_short_to_be_real_is_an_error() {
    // Before, a length of 0 looped forever.
    let (mut portal, mut reader) = pair();
    let mut pending = Vec::new();
    let mut msg = message(message_types::KEEPALIVE, 1, &[]);
    msg[2..6].copy_from_slice(&0u32.to_be_bytes());
    send(&mut reader, &msg);
    let e = read_once(&mut portal, &mut pending).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::InvalidData);
    assert!(pending.is_empty());
}

#[test]
fn a_message_longer_than_any_reader_sends_is_an_error() {
    let (mut portal, mut reader) = pair();
    let mut pending = Vec::new();
    let mut msg = message(message_types::KEEPALIVE, 1, &[]);
    msg[2..6].copy_from_slice(&((MAX_MESSAGE_LENGTH + 1) as u32).to_be_bytes());
    send(&mut reader, &msg);
    assert_eq!(read_once(&mut portal, &mut pending).unwrap_err().kind(), ErrorKind::InvalidData);
}

#[test]
fn the_reader_closing_the_connection_is_an_error() {
    // Before, a closed connection read as no data, spinning until the keepalive check.
    let (mut portal, reader) = pair();
    let mut pending = Vec::new();
    drop(reader);
    thread::sleep(Duration::from_millis(20));
    assert_eq!(read_once(&mut portal, &mut pending).unwrap_err().kind(), ErrorKind::UnexpectedEof);
}

#[test]
fn keepalives_are_answered_with_their_id() {
    let (mut portal, mut reader) = pair();
    let mut pending = Vec::new();
    send(&mut reader, &message(message_types::KEEPALIVE, 4321, &[]));
    let data = read_once(&mut portal, &mut pending).unwrap();
    assert!(data.keepalive_received);
    assert_eq!(received(&mut reader), (message_types::KEEPALIVE_ACK, 4321));
}

#[test]
fn unknown_custom_messages_are_not_responses() {
    let (mut portal, mut reader) = pair();
    let mut pending = Vec::new();
    // vendor 161, subtype 5 (a tag event notification)
    send(&mut reader, &message(message_types::CUSTOM_MESSAGE, 9, &[0, 0, 0, 161, 5, 0]));
    assert!(read_once(&mut portal, &mut pending).unwrap().status_messages.is_empty());
    // a purge tags response is one
    let mut purged = vec![0, 0, 0, 161, 4];
    purged.extend(success());
    send(&mut reader, &message(message_types::CUSTOM_MESSAGE, 10, &purged));
    assert_eq!(read_once(&mut portal, &mut pending).unwrap().status_messages, vec![(message_types::CUSTOM_MESSAGE, 10, true)]);
}

struct Steps {
    portal: TcpStream,
    reader: TcpStream,
    msg_id: Arc<sync::Mutex<u32>>,
    status: ReaderStatus,
    attempt: u16,
    expected: Option<u32>,
    keep_held: bool,
}

impl Steps {
    fn new(status: ReaderStatus) -> Steps {
        let (portal, reader) = pair();
        Steps { portal, reader, msg_id: Arc::new(sync::Mutex::new(1)), status, attempt: 0, expected: None, keep_held: false }
    }

    fn respond(&mut self, kind: u16, id: u32, ok: bool) {
        on_response(&mut self.status, kind, id, ok, &mut self.attempt, &mut self.expected, &mut self.portal, &self.msg_id, self.keep_held);
    }
}

#[test]
fn the_connect_steps_in_order() {
    let mut s = Steps::new(ReaderStatus::ConnectingKeepalive);
    let status = Arc::new(Mutex::new(ReaderStatus::ConnectingKeepalive));
    start_sequence(&status, &mut s.portal, &s.msg_id, &mut s.expected);
    let (kind, mut id) = received(&mut s.reader);
    assert_eq!(kind, message_types::SET_READER_CONFIG);
    let steps = [
        (message_types::SET_READER_CONFIG_RESPONSE, ReaderStatus::ConnectingPurgeTags, vec![message_types::CUSTOM_MESSAGE]),
        (message_types::CUSTOM_MESSAGE, ReaderStatus::ConnectingSetNoFilter, vec![message_types::SET_READER_CONFIG]),
        (message_types::SET_READER_CONFIG_RESPONSE, ReaderStatus::ConnectingSetReaderConfig, vec![message_types::SET_READER_CONFIG]),
        (message_types::SET_READER_CONFIG_RESPONSE, ReaderStatus::ConnectingDeleteAccessSpec,
            vec![message_types::ENABLE_EVENTS_AND_REPORTS, message_types::GET_READER_CONFIG, message_types::DELETE_ACCESS_SPEC]),
        (message_types::DELETE_ACCESS_SPEC_RESPONSE, ReaderStatus::ConnectingDeleteRospec, vec![message_types::DELETE_ROSPEC]),
        (message_types::DELETE_ROSPEC_RESPONSE, ReaderStatus::ConnectingAddRospec, vec![message_types::ADD_ROSPEC]),
        (message_types::ADD_ROSPEC_RESPONSE, ReaderStatus::ConnectingEnableRospec, vec![message_types::ENABLE_ROSPEC]),
        (message_types::ENABLE_ROSPEC_RESPONSE, ReaderStatus::ConnectingStartRospec, vec![message_types::START_ROSPEC]),
    ];
    for (response, next, sent) in steps {
        s.respond(response, id, true);
        assert_eq!(s.status, next);
        for kind in sent {
            let got = received(&mut s.reader);
            assert_eq!(got.0, kind, "after {next:?}");
            id = got.1;
        }
    }
    s.respond(message_types::START_ROSPEC_RESPONSE, id, true);
    assert_eq!(s.status, ReaderStatus::Connected);
    assert!(nothing_received(&mut s.reader));
}

#[test]
fn reconnecting_keeps_the_reads_the_reader_held() {
    // Before, they were purged, so chips seen only while the connection was lost were never saved.
    let mut s = Steps::new(ReaderStatus::ConnectingKeepalive);
    s.keep_held = true;
    s.respond(message_types::SET_READER_CONFIG_RESPONSE, 0, true);
    assert_eq!(s.status, ReaderStatus::ConnectingSetNoFilter);
    assert_eq!(received(&mut s.reader).0, message_types::SET_READER_CONFIG);
    assert!(nothing_received(&mut s.reader), "no purge");
}

#[test]
fn a_reconnection_does_not_ask_the_reader_to_purge() {
    // The whole way through: the second connection is the reconnector's.
    let bench = Bench::new("./test_zebra_reconnect_held.sqlite");
    let mut reader = bench.reader();
    let readers = Arc::new(Mutex::new(Vec::new()));
    let rec = bench.reconnector(&readers);
    connect(&mut reader, &bench.sqlite, &bench.control, &bench.saver, bench.sound.clone(), Some(rec), bench.notifier.clone()).unwrap();
    readers.lock().unwrap().push(reader);
    let mut asked_to_purge = Vec::new();
    for connection in 1..=2 {
        wait_until("portal connected", || bench.streams.lock().unwrap().len() == connection);
        let mut end = bench.reader_end();
        end.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        send(&mut end, &connection_event(0));
        let (_, id) = received(&mut end);
        send(&mut end, &message(message_types::SET_READER_CONFIG_RESPONSE, id, &success()));
        asked_to_purge.push(received(&mut end).0 == message_types::CUSTOM_MESSAGE);
        if connection == 2 {
            readers.lock().unwrap()[0].disconnect().unwrap();
        }
        _ = end.shutdown(Shutdown::Both);
    }
    assert_eq!(asked_to_purge, [true, false]);
}

#[test]
fn a_response_to_an_earlier_request_is_ignored() {
    let mut s = Steps::new(ReaderStatus::ConnectingAddRospec);
    s.expected = Some(50);
    s.respond(message_types::ADD_ROSPEC_RESPONSE, 49, true);
    assert_eq!(s.status, ReaderStatus::ConnectingAddRospec);
    s.respond(message_types::ADD_ROSPEC_RESPONSE, 50, true);
    assert_eq!(s.status, ReaderStatus::ConnectingEnableRospec);
}

#[test]
fn a_response_for_another_step_is_ignored() {
    // Before, it marked the reader Errored and reconnected.
    let mut s = Steps::new(ReaderStatus::ConnectingAddRospec);
    s.respond(message_types::SET_READER_CONFIG_RESPONSE, 3, true);
    assert_eq!(s.status, ReaderStatus::ConnectingAddRospec);
    let mut s = Steps::new(ReaderStatus::Connected);
    s.respond(message_types::SET_READER_CONFIG_RESPONSE, 3, true);
    assert_eq!(s.status, ReaderStatus::Connected);
}

#[test]
fn a_failing_step_is_retried_then_gives_up() {
    // Before, the attempt count was never kept, so a failing step was retried forever.
    let mut s = Steps::new(ReaderStatus::ConnectingAddRospec);
    for attempt in 1..=MAX_STEP_ATTEMPTS {
        let id = s.expected.unwrap_or(0);
        s.respond(message_types::ADD_ROSPEC_RESPONSE, id, false);
        assert_eq!(s.status, ReaderStatus::ConnectingAddRospec, "attempt {attempt}");
        assert_eq!(received(&mut s.reader).0, message_types::ADD_ROSPEC);
    }
    let id = s.expected.unwrap();
    s.respond(message_types::ADD_ROSPEC_RESPONSE, id, false);
    assert_eq!(s.status, ReaderStatus::Errored);
}

#[test]
fn a_step_the_reader_does_not_understand_is_retried_then_gives_up() {
    // Before, an ERROR_MESSAGE was only logged, so the reader stayed connecting until stopped.
    let mut s = Steps::new(ReaderStatus::ConnectingAddRospec);
    s.expected = Some(50);
    send(&mut s.reader, &message(message_types::ERROR_MESSAGE, 50, &failure()));
    let mut pending = Vec::new();
    let data = read_once(&mut s.portal, &mut pending).unwrap();
    assert_eq!(data.status_messages, vec![(message_types::ERROR_MESSAGE, 50, false)]);
    // One about another message says nothing about this step.
    s.respond(message_types::ERROR_MESSAGE, 49, false);
    assert_eq!((s.attempt, s.expected), (0, Some(50)));
    for _ in 0..MAX_STEP_ATTEMPTS {
        let id = s.expected.unwrap();
        s.respond(message_types::ERROR_MESSAGE, id, false);
        assert_eq!(s.status, ReaderStatus::ConnectingAddRospec);
        assert_eq!(received(&mut s.reader).0, message_types::ADD_ROSPEC);
    }
    let id = s.expected.unwrap();
    s.respond(message_types::ERROR_MESSAGE, id, false);
    assert_eq!(s.status, ReaderStatus::Errored);
    // While reading, it changes nothing.
    let mut s = Steps::new(ReaderStatus::Connected);
    s.respond(message_types::ERROR_MESSAGE, 50, false);
    assert_eq!(s.status, ReaderStatus::Connected);
}

#[test]
fn a_success_starts_the_attempt_count_over() {
    let mut s = Steps::new(ReaderStatus::ConnectingAddRospec);
    s.respond(message_types::ADD_ROSPEC_RESPONSE, 0, false);
    let id = s.expected.unwrap();
    s.respond(message_types::ADD_ROSPEC_RESPONSE, id, true);
    assert_eq!(s.attempt, 0);
}

#[test]
fn nothing_to_delete_carries_on() {
    // Before, a failed delete marked the reader Errored, since the retry checked the wrong step.
    let mut s = Steps::new(ReaderStatus::ConnectingDeleteAccessSpec);
    s.respond(message_types::DELETE_ACCESS_SPEC_RESPONSE, 0, false);
    assert_eq!(s.status, ReaderStatus::ConnectingDeleteRospec);
    assert_eq!(received(&mut s.reader).0, message_types::DELETE_ROSPEC);
    let id = s.expected.unwrap();
    s.respond(message_types::DELETE_ROSPEC_RESPONSE, id, false);
    assert_eq!(s.status, ReaderStatus::ConnectingAddRospec);
    assert_eq!(received(&mut s.reader).0, message_types::ADD_ROSPEC);
}

#[test]
fn the_stop_steps() {
    let mut s = Steps::new(ReaderStatus::StoppingDisableRospec);
    // Stopping doesn't check ids: the disable was sent from another thread.
    s.expected = Some(1);
    s.respond(message_types::DISABLE_ROSPEC_RESPONSE, 999, true);
    assert_eq!(s.status, ReaderStatus::StoppingDeleteRospec);
    assert_eq!(received(&mut s.reader).0, message_types::DELETE_ROSPEC);
    s.respond(message_types::DELETE_ROSPEC_RESPONSE, 0, false);
    assert_eq!(s.status, ReaderStatus::Disconnected);
}

#[test]
fn message_ids_count_up_and_wrap() {
    let msg_id = Arc::new(sync::Mutex::new(u32::MAX));
    assert_eq!(next_id(&msg_id), u32::MAX);
    assert_eq!(next_id(&msg_id), 0);
}

#[test]
fn reconnecting_stops_once_stopping() {
    let status = Arc::new(Mutex::new(ReaderStatus::Connected));
    assert!(may_reconnect(&status));
    for stopping in [ReaderStatus::StoppingDisableRospec, ReaderStatus::StoppingDeleteRospec, ReaderStatus::Disconnected] {
        set_status(&status, stopping);
        assert!(!may_reconnect(&status));
    }
}

#[test]
fn a_reader_can_connect_again_after_a_disconnect() {
    // Before, a new connection reused the stop flag the disconnect had cleared, so its
    // thread stopped straight away: the reconnector gave up after one timed out attempt,
    // and Start All couldn't restart a reader that had been stopped on its own.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // A pretend reader that takes every connection and says nothing.
    thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            match stream {
                Ok(s) => held.push(s),
                Err(_) => break,
            }
        }
    });
    let path = "./test_zebra_connect_again.sqlite";
    let mut sq = crate::database::sqlite::tests::setup_tests(path);
    let control = Arc::new(Mutex::new(control::Control::new(&mut sq).unwrap()));
    let sqlite = Arc::new(Mutex::new(sq));
    let saver = Arc::new(processor::ReadSaver::new(sqlite.clone()));
    let sound = Arc::new(SoundNotifier::new());
    let notifier = notifier::Notifier::new(Arc::new(Mutex::new(true)), control.clone());
    let mut reader = super::super::Reader::new_no_repeaters(1, String::from(super::super::READER_KIND_ZEBRA), String::from("Finish"), String::from("127.0.0.1"), port, 0).unwrap();

    let first = connect(&mut reader, &sqlite, &control, &saver, sound.clone(), None, notifier.clone()).unwrap();
    thread::sleep(Duration::from_millis(200));
    _ = reader.disconnect();
    // Straight away, as the reconnector and Start All do.
    let second = connect(&mut reader, &sqlite, &control, &saver, sound.clone(), None, notifier.clone()).unwrap();

    let begin = Instant::now();
    while !first.is_finished() {
        assert!(begin.elapsed() < Duration::from_secs(5), "the first connection's thread stopped");
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(300));
    assert!(!second.is_finished(), "the new connection keeps going");
    assert_ne!(*reader.status.lock().unwrap(), ReaderStatus::Disconnected, "the first thread finishing didn't mark the new one disconnected");

    _ = reader.disconnect();
    let begin = Instant::now();
    while !second.is_finished() {
        assert!(begin.elapsed() < Duration::from_secs(5), "the second connection's thread stopped");
        thread::sleep(Duration::from_millis(20));
    }
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn box_antenna_numbers() {
    // Zebra antenna id => the box's number for it.
    let expected = [(1, 5), (2, 1), (3, 6), (4, 2), (5, 7), (6, 3), (7, 8), (8, 4), (9, 9), (16, 16), (0, 0)];
    for (zebra, boxed) in expected {
        assert_eq!(box_antenna_id(zebra), boxed, "zebra antenna {zebra}");
    }
}

#[test]
fn box_numbering_is_the_same_for_reads_and_the_antenna_list() {
    // The antenna list goes by index, reads by id; both must name the same antenna.
    for id in 1..=MAX_ANTENNAS as u16 {
        assert_eq!(box_antenna_index(id as usize - 1) + 1, box_antenna_id(id) as usize);
    }
    // And no two antennas share a number.
    let mut seen: Vec<usize> = (0..MAX_ANTENNAS).map(box_antenna_index).collect();
    seen.sort();
    assert_eq!(seen, (0..MAX_ANTENNAS).collect::<Vec<_>>());
}

/// Every request portal sends says its own length and id correctly, and is LLRP version 1.
#[test]
fn every_request_is_well_formed() {
    let id: u32 = 0x01020304;
    let r: u32 = 7;
    let all: Vec<(&str, Vec<u8>)> = vec![
        ("get_reader_capabilities", requests::get_reader_capabilities(&id).to_vec()),
        ("add_rospec", requests::add_rospec(&id, &r).to_vec()),
        ("delete_rospec", requests::delete_rospec(&id, &r).to_vec()),
        ("start_rospec", requests::start_rospec(&id, &r).to_vec()),
        ("stop_rospec", requests::stop_rospec(&id, &r).to_vec()),
        ("enable_rospec", requests::enable_rospec(&id, &r).to_vec()),
        ("disable_rospec", requests::disable_rospec(&id, &r).to_vec()),
        ("get_rospecs", requests::get_rospecs(&id).to_vec()),
        ("delete_access_spec", requests::delete_access_spec(&id, &r).to_vec()),
        ("purge_tags", requests::purge_tags(&id).to_vec()),
        ("get_access_specs", requests::get_access_specs(&id).to_vec()),
        ("get_reader_config", requests::get_reader_config(&id, &0, &0, &0, &0).to_vec()),
        ("set_keepalive", requests::set_keepalive(&id).to_vec()),
        ("set_no_filter", requests::set_no_filter(&id).to_vec()),
        ("set_reader_config", requests::set_reader_config(&id).to_vec()),
        ("close_connection", requests::close_connection(&id).to_vec()),
        ("keepalive_ack", requests::keepalive_ack(&id).to_vec()),
        ("enable_events_and_reports", requests::enable_events_and_reports(&id).to_vec()),
    ];
    for (name, msg) in all {
        let version = msg[0] >> 2 & 0x07;
        let length = u32::from_be_bytes([msg[2], msg[3], msg[4], msg[5]]) as usize;
        let msg_id = u32::from_be_bytes([msg[6], msg[7], msg[8], msg[9]]);
        assert_eq!(version, 1, "{name} version");
        assert_eq!(length, msg.len(), "{name} length");
        assert_eq!(msg_id, id, "{name} id");
    }
}

/// The parameters inside add_rospec add up: each one's length fits inside its parent.
#[test]
fn add_rospec_parameters_nest_correctly() {
    let msg = requests::add_rospec(&1, &7);
    // ROSpec starts after the 10 byte header.
    fn check(bytes: &[u8], name: &str) {
        let mut at = 0;
        while at < bytes.len() {
            if bytes[at] & 0x80 != 0 {
                panic!("{name}: TV parameter at {at} isn't expected in add_rospec");
            }
            assert!(at + 4 <= bytes.len(), "{name}: parameter header at {at} cut short");
            let len = u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]) as usize;
            assert!(len >= 4 && at + len <= bytes.len(), "{name}: parameter at {at} says {len} bytes, {} left", bytes.len() - at);
            at += len;
        }
        assert_eq!(at, bytes.len(), "{name}: parameters don't fill their parent");
    }
    check(&msg[10..], "add_rospec");
}

#[test]
fn a_reader_is_busy_while_connecting_or_reading() {
    use ReaderStatus::*;
    for s in [ConnectingKeepalive, ConnectingPurgeTags, ConnectingSetNoFilter, ConnectingSetReaderConfig,
        ConnectingEnableEventsAndReports, ConnectingGetReaderConfig, ConnectingDeleteAccessSpec,
        ConnectingDeleteRospec, ConnectingAddRospec, ConnectingEnableRospec, ConnectingStartRospec, Connected] {
        assert!(s.is_busy(), "{s:?} is busy");
    }
    for s in [Disconnected, Errored, Unknown, StoppingDisableRospec, StoppingDeleteRospec] {
        assert!(!s.is_busy(), "{s:?} can be started");
    }
}

/// A silent pretend reader on a free port, and what connect needs.
struct Bench {
    port: u16,
    path: &'static str,
    /// The pretend reader's end of each connection.
    streams: Arc<Mutex<Vec<TcpStream>>>,
    sqlite: Arc<Mutex<crate::database::sqlite::SQLite>>,
    control: Arc<Mutex<control::Control>>,
    saver: Arc<processor::ReadSaver>,
    sound: Arc<SoundNotifier>,
    notifier: notifier::Notifier,
}

impl Bench {
    fn new(path: &'static str) -> Bench {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let streams = Arc::new(Mutex::new(Vec::new()));
        let held = streams.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(s) => held.lock().unwrap().push(s),
                    Err(_) => break,
                }
            }
        });
        let mut sq = crate::database::sqlite::tests::setup_tests(path);
        let control = Arc::new(Mutex::new(control::Control::new(&mut sq).unwrap()));
        let sqlite = Arc::new(Mutex::new(sq));
        let saver = Arc::new(processor::ReadSaver::new(sqlite.clone()));
        let notifier = notifier::Notifier::new(Arc::new(Mutex::new(true)), control.clone());
        Bench { port, path, streams, sqlite, control, saver, sound: Arc::new(SoundNotifier::new()), notifier }
    }

    fn reader(&self) -> super::super::Reader {
        super::super::Reader::new_no_repeaters(1, String::from(super::super::READER_KIND_ZEBRA), String::from("Finish"), String::from("127.0.0.1"), self.port, 0).unwrap()
    }

    /// The pretend reader's end of the connection just made.
    fn reader_end(&self) -> TcpStream {
        let begin = Instant::now();
        loop {
            if let Some(s) = self.streams.lock().unwrap().last() {
                return s.try_clone().unwrap();
            }
            assert!(begin.elapsed() < Duration::from_secs(5), "portal connected");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn connect(&self, reader: &mut super::super::Reader) -> thread::JoinHandle<()> {
        connect(reader, &self.sqlite, &self.control, &self.saver, self.sound.clone(), None, self.notifier.clone()).unwrap()
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        _ = std::fs::remove_file(self.path);
    }
}

fn finishes(handle: &thread::JoinHandle<()>) -> bool {
    let begin = Instant::now();
    while !handle.is_finished() {
        if begin.elapsed() > Duration::from_secs(5) {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
    true
}

#[test]
fn connecting_again_stops_the_last_connection() {
    // With its own stop flag, a second connection would otherwise leave the first
    // running with nothing able to stop it.
    let bench = Bench::new("./test_zebra_connect_twice.sqlite");
    let mut reader = bench.reader();
    let first = bench.connect(&mut reader);
    thread::sleep(Duration::from_millis(200));
    let second = bench.connect(&mut reader);
    assert!(finishes(&first), "the first connection's thread stopped");
    assert!(!second.is_finished());
    _ = reader.disconnect();
    assert!(finishes(&second));
}

#[test]
fn the_reconnector_leaves_a_reader_someone_started() {
    use crate::reader::reconnector::started_elsewhere;
    let bench = Bench::new("./test_zebra_started_elsewhere.sqlite");
    let mut reader = bench.reader();
    // Stopped: the reconnector carries on.
    assert!(!started_elsewhere(&reader, None));
    // Someone started it while the reconnector waited.
    let handle = bench.connect(&mut reader);
    assert!(started_elsewhere(&reader, None));
    // The reconnector's own attempt, still connecting, isn't someone else's.
    let own = reader.status.clone();
    assert!(!started_elsewhere(&reader, Some(&own)));
    _ = reader.disconnect();
    assert!(finishes(&handle));
}

// ---------------------------------------------------------------- process_tags

fn sighting(chip: u128, rssi: i8, antenna: u16, at: u128) -> TagData {
    TagData { tag: chip, antenna, rssi, first_seen: at, last_seen: at, reader_time: at, portal_time: at }
}

fn now_us() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros()
}

/// Control (read window 2 seconds, decimal chips) and a saver that only queues.
fn tag_setup(path: &str) -> (Arc<Mutex<control::Control>>, Arc<processor::ReadSaver>, Arc<Mutex<crate::database::sqlite::SQLite>>) {
    let mut sq = crate::database::sqlite::tests::setup_tests(path);
    let control = Arc::new(Mutex::new(control::Control::new(&mut sq).unwrap()));
    {
        let mut c = control.lock().unwrap();
        c.read_window = 20;
        c.chip_type = String::from(types::TYPE_CHIP_DEC);
    }
    let sqlite = Arc::new(Mutex::new(sq));
    let saver = Arc::new(processor::ReadSaver::new(sqlite.clone()));
    (control, saver, sqlite)
}

#[test]
fn sightings_in_one_window_make_one_read_with_the_strongest() {
    let path = "./test_process_tags_window.sqlite";
    let (control, saver, sqlite) = tag_setup(path);
    let mut map = HashMap::new();
    let mut unsaved = Vec::new();
    // Seen 10 seconds ago, three times within the 2 second window; the middle one is strongest.
    let start = now_us() - 10_000_000;
    let mut tags = vec![sighting(1234, -60, 1, start), sighting(1234, -40, 2, start + 500_000), sighting(1234, -55, 3, start + 1_000_000)];
    let reads = process_tags(&mut map, &mut tags, &mut unsaved, &control, &saver, "Finish").unwrap();
    // The window ended long ago, so the read comes out straight away.
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].chip(), "1234");
    assert_eq!(reads[0].antenna(), 2);
    assert_eq!(reads[0].rssi(), "-40");
    assert_eq!(reads[0].reader(), "Finish");
    let at = start + 500_000;
    assert_eq!((reads[0].seconds(), reads[0].milliseconds()), ((at / 1_000_000) as i64, ((at / 1000) % 1000) as u32));
    assert!(map.is_empty());
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn a_chip_still_in_its_window_waits() {
    let path = "./test_process_tags_wait.sqlite";
    let (control, saver, sqlite) = tag_setup(path);
    let mut map = HashMap::new();
    let mut unsaved = Vec::new();
    let reads = process_tags(&mut map, &mut vec![sighting(1, -50, 1, now_us())], &mut unsaved, &control, &saver, "Finish").unwrap();
    assert!(reads.is_empty());
    assert_eq!(map.len(), 1);
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn a_sighting_after_the_window_starts_a_new_read() {
    let path = "./test_process_tags_new.sqlite";
    let (control, saver, sqlite) = tag_setup(path);
    let mut map = HashMap::new();
    let mut unsaved = Vec::new();
    let now = now_us();
    // First seen 5 seconds ago, then again just now: two separate passes.
    let mut tags = vec![sighting(7, -50, 1, now - 5_000_000), sighting(7, -45, 1, now)];
    let reads = process_tags(&mut map, &mut tags, &mut unsaved, &control, &saver, "Finish").unwrap();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].rssi(), "-50");
    assert_eq!(map.len(), 1, "the second pass waits for its window");
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn hex_chips_are_written_in_hex() {
    let path = "./test_process_tags_hex.sqlite";
    let (control, saver, sqlite) = tag_setup(path);
    control.lock().unwrap().chip_type = String::from(types::TYPE_CHIP_HEX);
    let mut map = HashMap::new();
    let mut unsaved = Vec::new();
    let reads = process_tags(&mut map, &mut vec![sighting(255, -50, 1, now_us() - 10_000_000)], &mut unsaved, &control, &saver, "Finish").unwrap();
    assert_eq!(reads[0].chip(), "ff");
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn a_read_is_not_held_when_the_clock_is_set_back() {
    // A chip first seen an hour "from now": the clock was set back an hour after it
    // was seen. Before, its read waited until the clock caught up.
    let path = "./test_process_tags_clock.sqlite";
    let (control, saver, sqlite) = tag_setup(path);
    let mut map = HashMap::new();
    let mut unsaved = Vec::new();
    let later = now_us() + 3_600_000_000;
    let reads = process_tags(&mut map, &mut vec![sighting(9, -50, 1, later)], &mut unsaved, &control, &saver, "Finish").unwrap();
    assert_eq!(reads.len(), 1);
    assert!(map.is_empty());
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn antenna_states_are_cleared_when_a_reader_disconnects() {
    // Before, a stopped reader kept showing its antennas as connected.
    let bench = Bench::new("./test_zebra_antennas_cleared.sqlite");
    let mut reader = bench.reader();
    let handle = bench.connect(&mut reader);
    *reader.antennas.lock().unwrap() = [crate::reader::ANTENNA_STATUS_CONNECTED; MAX_ANTENNAS];
    _ = reader.disconnect();
    assert!(finishes(&handle));
    assert_eq!(*reader.antennas.lock().unwrap(), [crate::reader::ANTENNA_STATUS_NONE; MAX_ANTENNAS]);
}

#[test]
fn a_new_connection_starts_with_no_antenna_states() {
    let bench = Bench::new("./test_zebra_antennas_fresh.sqlite");
    let mut reader = bench.reader();
    *reader.antennas.lock().unwrap() = [crate::reader::ANTENNA_STATUS_CONNECTED; MAX_ANTENNAS];
    let handle = bench.connect(&mut reader);
    assert_eq!(*reader.antennas.lock().unwrap(), [crate::reader::ANTENNA_STATUS_NONE; MAX_ANTENNAS]);
    _ = reader.disconnect();
    assert!(finishes(&handle));
}

// ---------------------------------------------------------------- staying stopped

impl Bench {
    /// A reconnector for reader 1 in `readers`.
    fn reconnector(&self, readers: &Arc<Mutex<Vec<super::super::Reader>>>) -> crate::reader::reconnector::Reconnector {
        self.reconnector_at(readers, 1)
    }

    /// The same, already on its `count`th attempt.
    fn reconnector_at(&self, readers: &Arc<Mutex<Vec<super::super::Reader>>>, count: i32) -> crate::reader::reconnector::Reconnector {
        use crate::remote::uploader::{Uploader, Status, info::UploadInfo};
        let uploader = Arc::new(Uploader::new(
            Arc::new(Mutex::new(true)),
            self.sqlite.clone(),
            Arc::new(Mutex::new(Default::default())),
            self.control.clone(),
            Arc::new(Mutex::new(UploadInfo::new(Status::Unknown, 0, 0))),
        ));
        crate::reader::reconnector::Reconnector::new(
            readers.clone(),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Default::default())),
            Arc::new(Mutex::new([false; MAX_CONNECTED])),
            self.control.clone(),
            self.sqlite.clone(),
            self.saver.clone(),
            self.sound.clone(),
            1,
            count,
            self.notifier.clone(),
            uploader,
        )
    }
}

#[test]
fn stopping_a_reader_keeps_it_stopped_until_started() {
    let bench = Bench::new("./test_zebra_stop_requested.sqlite");
    let mut reader = bench.reader();
    assert!(!reader.stop_requested());
    let handle = bench.connect(&mut reader);
    assert!(!reader.stop_requested());
    _ = reader.disconnect();
    assert!(reader.stop_requested());
    assert!(finishes(&handle));
    // The reconnector giving up on its own attempt isn't a request to stop.
    let mut other = bench.reader();
    other.drop_connection();
    assert!(!other.stop_requested());
    // Starting it again clears it.
    let handle = bench.connect(&mut reader);
    assert!(!reader.stop_requested());
    _ = reader.disconnect();
    assert!(finishes(&handle));
}

#[test]
fn the_reconnector_leaves_a_stopped_reader_stopped() {
    // Before, a reconnector waiting between attempts reconnected a reader after
    // Stop or Stop All, or while portal was shutting down.
    let bench = Bench::new("./test_zebra_reconnect_stopped.sqlite");
    let readers = Arc::new(Mutex::new(vec![bench.reader()]));
    readers.lock().unwrap()[0].disconnect().unwrap();
    let rec = bench.reconnector(&readers);
    let begin = Instant::now();
    let done = thread::spawn(move || rec.run());
    while !done.is_finished() {
        assert!(begin.elapsed() < Duration::from_secs(5), "the reconnector gave up straight away");
        thread::sleep(Duration::from_millis(20));
    }
    let r = &readers.lock().unwrap()[0];
    assert_eq!(*r.status.lock().unwrap(), ReaderStatus::Disconnected, "no connection was started");
    assert!(r.stop_requested());
}

#[test]
fn the_reconnector_slows_down_instead_of_giving_up() {
    // Before, a reader that was off for longer than 30 attempts stayed disconnected.
    use crate::reader::reconnector::{RECONNECT_ATTEMPTS, WAITING_PERIOD_SECONDS, LONG_WAITING_PERIOD_SECONDS};
    let bench = Bench::new("./test_zebra_reconnect_slow.sqlite");
    let readers = Arc::new(Mutex::new(vec![bench.reader()]));
    assert_eq!(bench.reconnector_at(&readers, RECONNECT_ATTEMPTS).wait(), Duration::from_secs(WAITING_PERIOD_SECONDS));
    let rec = bench.reconnector_at(&readers, RECONNECT_ATTEMPTS + 1);
    assert_eq!(rec.wait(), Duration::from_secs(LONG_WAITING_PERIOD_SECONDS));
    // It's still waiting to try again; the thread ends with the tests.
    let running = thread::spawn(move || rec.run());
    thread::sleep(Duration::from_millis(1500));
    assert!(!running.is_finished(), "it gave up");
}

#[test]
fn a_long_wait_ends_when_the_reader_is_stopped_or_removed() {
    // Before, portal shutting down had to wait for it, up to 15 seconds.
    use crate::reader::reconnector::RECONNECT_ATTEMPTS;
    let bench = Bench::new("./test_zebra_reconnect_wait.sqlite");
    for remove in [false, true] {
        let readers = Arc::new(Mutex::new(vec![bench.reader()]));
        let rec = bench.reconnector_at(&readers, RECONNECT_ATTEMPTS + 1);
        let running = thread::spawn(move || rec.run());
        thread::sleep(Duration::from_millis(200));
        assert!(!running.is_finished(), "it's waiting");
        if remove {
            readers.lock().unwrap().clear();
        } else {
            readers.lock().unwrap()[0].disconnect().unwrap();
        }
        let begin = Instant::now();
        while !running.is_finished() {
            assert!(begin.elapsed() < Duration::from_secs(5), "it kept waiting");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn the_reconnector_reconnects_a_reader_that_dropped() {
    // The same, but the connection was lost rather than stopped: it does reconnect.
    let bench = Bench::new("./test_zebra_reconnect_dropped.sqlite");
    let readers = Arc::new(Mutex::new(vec![bench.reader()]));
    let rec = bench.reconnector(&readers);
    thread::spawn(move || rec.run());
    let begin = Instant::now();
    loop {
        let busy = readers.lock().unwrap()[0].is_busy() == Some(true);
        if busy {
            break;
        }
        assert!(begin.elapsed() < Duration::from_secs(5), "the reconnector started a connection");
        thread::sleep(Duration::from_millis(20));
    }
    // Stop it, as Stop All does; the reconnector's attempt ends with it.
    readers.lock().unwrap()[0].disconnect().unwrap();
}

#[test]
fn a_keepalive_is_lost_only_after_the_timeout() {
    let start = Instant::now();
    let after = |secs: u64| start + Duration::from_secs(secs);
    assert!(!keepalive_lost(start, start));
    assert!(!keepalive_lost(start, after(KEEPALIVE_TIMEOUT_SECONDS)));
    assert!(keepalive_lost(start, after(KEEPALIVE_TIMEOUT_SECONDS + 1)));
    // A keepalive "after" now, as can't happen on this clock, isn't counted as lost.
    assert!(!keepalive_lost(after(10), start));
}

#[test]
fn other_messages_are_not_keepalives() {
    let (mut portal, mut reader) = pair();
    let mut pending = Vec::new();
    send(&mut reader, &message(message_types::RO_ACCESS_REPORT, 1, &[]));
    let data = read_once(&mut portal, &mut pending).unwrap();
    assert!(!data.keepalive_received);
}

// ------------------------------------------------------- a reader that talks

/// Waits up to 5 seconds for `done`.
fn wait_until(what: &str, done: impl Fn() -> bool) {
    let begin = Instant::now();
    while !done() {
        assert!(begin.elapsed() < Duration::from_secs(5), "{what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn connection_event(code: u16) -> Vec<u8> {
    let attempt = tlv(pt::CONNECTION_ATTEMPT_EVENT, &code.to_be_bytes());
    message(message_types::READER_EVENT_NOTIFICATION, 0, &tlv(pt::READER_EVENT_NOTIFICATION_DATA, &attempt))
}

#[test]
fn the_last_chips_are_sent_to_clients_when_a_reader_stops() {
    use std::io::{BufRead, BufReader};
    // Before, chips still in their read window were saved but never sent to clients.
    let bench = Bench::new("./test_zebra_last_reads.sqlite");
    bench.control.lock().unwrap().read_window = 255;
    let (app, portal_end) = pair();
    let client = crate::control::client::Client::new(&portal_end).unwrap();
    let mut reader = bench.reader();
    let sockets: crate::control::client::ControlSockets = Arc::new(Mutex::new(Default::default()));
    sockets.lock().unwrap()[0] = Some(client);
    let mut repeaters = [false; MAX_CONNECTED];
    repeaters[0] = true;
    reader.set_control_sockets(sockets);
    reader.set_read_repeaters(Arc::new(Mutex::new(repeaters)));
    let handle = bench.connect(&mut reader);
    send(&mut bench.reader_end(), &message(message_types::RO_ACCESS_REPORT, 1, &tag_report(7, now_us() as u64)));
    thread::sleep(Duration::from_millis(500));
    assert!(bench.sqlite.lock().unwrap().get_all_reads().unwrap().is_empty(), "still in its window");
    // Renamed while connected: its reads use the new name.
    reader.set_nickname(String::from("Finish Line"));
    thread::sleep(Duration::from_millis(500));
    _ = reader.disconnect();
    assert!(finishes(&handle));
    let saved = bench.sqlite.lock().unwrap().get_all_reads().unwrap();
    assert_eq!(saved.len(), 1, "saved once");
    assert_eq!(saved[0].reader(), "Finish Line");
    app.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let line = BufReader::new(app).lines().map_while(|l| l.ok()).find(|l| l.contains("\"reads\"")).expect("the client got the read");
    assert!(line.contains("Finish Line"), "{line}");
}

#[test]
fn another_client_trying_to_connect_does_not_end_the_connection() {
    let bench = Bench::new("./test_zebra_second_client.sqlite");
    let mut reader = bench.reader();
    let handle = bench.connect(&mut reader);
    let mut end = bench.reader_end();
    send(&mut end, &connection_event(0));
    wait_until("the connect steps started", || *reader.status.lock().unwrap() != ReaderStatus::Disconnected);
    send(&mut end, &connection_event(4));
    thread::sleep(Duration::from_millis(500));
    assert!(!handle.is_finished(), "still connected");
    assert_eq!(reader.is_busy(), Some(true));
    // A refusal does end it.
    send(&mut end, &connection_event(3));
    assert!(finishes(&handle));
}

#[test]
fn last_reads_the_database_will_not_take_go_to_the_read_saver() {
    let path = "./test_zebra_last_reads_failed.sqlite";
    let (_control, saver, sqlite) = tag_setup(path);
    let read = read::Read::new(0, String::from("7"), 1_700_000_000, 0, 1_700_000_000, 0, 1, String::from("Finish"), String::from("-50"), read::READ_UPLOADED_FALSE);
    // A thread that panics holding the database leaves it unusable until it's cleared.
    let t_sqlite = sqlite.clone();
    _ = thread::spawn(move || { let _held = t_sqlite.lock().unwrap(); panic!("expected in this test"); }).join();
    save_last_reads(&vec![read], &sqlite, &saver);
    sqlite.clear_poison();
    assert!(sqlite.lock().unwrap().get_all_reads().unwrap().is_empty());
    saver.stop();
    saver.start();
    assert_eq!(sqlite.lock().unwrap().get_all_reads().unwrap().len(), 1, "kept and saved later");
    drop(sqlite);
    _ = std::fs::remove_file(path);
}

#[test]
fn a_reader_that_refuses_is_not_tried_again_straight_away() {
    let bench = Bench::new("./test_zebra_refused.sqlite");
    let streams = bench.streams.clone();
    // Refuses every connection: it still has another client.
    thread::spawn(move || {
        let mut refused = 0;
        for _ in 0..400 {
            let next = streams.lock().unwrap().get(refused).map(|s| s.try_clone().unwrap());
            if let Some(mut s) = next {
                _ = s.write_all(&connection_event(2));
                refused += 1;
            }
            thread::sleep(Duration::from_millis(10));
        }
    });
    let readers = Arc::new(Mutex::new(vec![bench.reader()]));
    let rec = bench.reconnector(&readers);
    thread::spawn(move || rec.run());
    thread::sleep(Duration::from_millis(3500));
    readers.lock().unwrap()[0].disconnect().unwrap();
    let tries = bench.streams.lock().unwrap().len();
    assert!((2..=4).contains(&tries), "{tries} connections in 3.5 seconds");
}

#[test]
fn a_reader_is_listened_to_while_portal_connects_to_others() {
    let bench = Bench::new("./test_zebra_readers_locked.sqlite");
    let readers = Arc::new(Mutex::new(Vec::new()));
    let mut reader = bench.reader();
    reader.set_readers(readers.clone());
    let handle = bench.connect(&mut reader);
    let mut end = bench.reader_end();
    end.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    // The list is locked while portal connects to another reader.
    let others = readers.lock().unwrap();
    send(&mut end, &connection_event(0));
    while reader.is_connected() != Some(true) {
        let (kind, id) = received(&mut end);
        let status = reader.status.lock().unwrap().clone();
        let Some(answer) = expected_response(&status) else { continue };
        let body = if kind == message_types::CUSTOM_MESSAGE {
            [&[0, 0, 0, 161, parameter_types::MOTO_PURGE_TAGS_RESPONSE as u8][..], &success()].concat()
        } else {
            success()
        };
        send(&mut end, &message(answer, id, &body));
    }
    thread::sleep(Duration::from_millis(200));
    send(&mut end, &message(message_types::KEEPALIVE, 77, &[]));
    assert_eq!(received(&mut end), (message_types::KEEPALIVE_ACK, 77), "answered while the list is locked");
    drop(others);
    _ = reader.disconnect();
    assert!(finishes(&handle));
}

#[test]
fn addresses_with_leading_zeros_can_be_connected_to() {
    let ip = |a: &str| super::parse_ip_address(a).map(|ip| ip.to_string());
    assert_eq!(ip("192.168.1.50").as_deref(), Some("192.168.1.50"));
    assert_eq!(ip("192.168.001.050").as_deref(), Some("192.168.1.50"));
    assert_eq!(ip(" 010.0.0.08 ").as_deref(), Some("10.0.0.8"));
    assert_eq!(ip("fe80::1").as_deref(), Some("fe80::1"));
    for bad in ["", "reader", "10.0.0", "10.0.0.1.2", "10.0.0.256", "10.0.0.+1", "10..0.1"] {
        assert_eq!(ip(bad), None, "{bad:?}");
    }
}

#[test]
fn a_lost_connection_is_announced_once_not_with_every_attempt() {
    let bench = Bench::new("./test_zebra_announced_once.sqlite");
    let streams = bench.streams.clone();
    // Closes every connection as soon as it's made.
    let closed = Arc::new(Mutex::new(0));
    let count = closed.clone();
    thread::spawn(move || {
        for _ in 0..500 {
            for s in streams.lock().unwrap().drain(..) {
                _ = s.shutdown(Shutdown::Both);
                *count.lock().unwrap() += 1;
            }
            thread::sleep(Duration::from_millis(10));
        }
    });
    let mut reader = bench.reader();
    let readers = Arc::new(Mutex::new(Vec::new()));
    let rec = bench.reconnector(&readers);
    connect(&mut reader, &bench.sqlite, &bench.control, &bench.saver, bench.sound.clone(), Some(rec), bench.notifier.clone()).unwrap();
    readers.lock().unwrap().push(reader);
    wait_until("it was tried again", || *closed.lock().unwrap() >= 4);
    assert_eq!((bench.sound.disconnected_sounds(), bench.notifier.queued()), (1, 1));
    readers.lock().unwrap()[0].disconnect().unwrap();
}
