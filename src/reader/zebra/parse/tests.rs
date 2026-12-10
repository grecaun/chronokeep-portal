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

/// A TLV parameter: type, length, then `body`.
pub(crate) fn tlv(kind: u16, body: &[u8]) -> Vec<u8> {
    let len = (4 + body.len()) as u16;
    let mut out = vec![(kind >> 8) as u8, kind as u8, (len >> 8) as u8, len as u8];
    out.extend_from_slice(body);
    out
}

/// A TV parameter: type with the top bit set, then `body`.
pub(crate) fn tv(kind: u16, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0x80 | kind as u8];
    out.extend_from_slice(body);
    out
}

fn epc96(last: u8) -> Vec<u8> {
    let mut epc = vec![0u8; 12];
    epc[0] = 0xE2;
    epc[11] = last;
    tv(pt::EPC_96, &epc)
}

/// A TagReportData with an EPC-96 ending in `last`, antenna 2, RSSI -56 and a
/// first seen time of `seen` microseconds.
pub(crate) fn tag_report(last: u8, seen: u64) -> Vec<u8> {
    let mut body = epc96(last);
    body.extend(tv(pt::ANTENNA_ID, &[0, 2]));
    body.extend(tv(pt::PEAK_RSSI, &[0xC8]));
    body.extend(tv(pt::FIRST_SEEN_TIMESTAMP_UTC, &seen.to_be_bytes()));
    tlv(pt::TAG_REPORT_DATA, &body)
}

fn status(code: u16, description: &str) -> Vec<u8> {
    let mut body = code.to_be_bytes().to_vec();
    body.extend((description.len() as u16).to_be_bytes());
    body.extend(description.as_bytes());
    tlv(pt::LLRP_STATUS, &body)
}

#[test]
fn custom_parameters_are_read() {
    // Type 1023 has bit 9 set, which the old reserved mask treated as reserved.
    let custom = tlv(pt::CUSTOM_PARAMETER, &[0, 0, 0, 161, 0, 0, 2, 196, 0, 0, 0, 0]);
    let parsed: Vec<_> = params(&custom).collect();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].as_ref().unwrap().kind, pt::CUSTOM_PARAMETER);
}

#[test]
fn reserved_bits_are_an_error() {
    let mut bad = tlv(pt::LLRP_STATUS, &[0, 0, 0, 0]);
    bad[0] |= 0x04; // the lowest reserved bit, which the old mask didn't check
    let mut parsed = params(&bad);
    assert!(parsed.next().unwrap().is_err());
    assert!(parsed.next().is_none());
}

#[test]
fn malformed_parameters_end_parsing_instead_of_looping() {
    // An unknown TV type has no known length; a TLV length under 4 can't move on;
    // a length past the end would read bytes that aren't there.
    for bad in [
        vec![0x80 | 0x7E, 1, 2, 3],
        vec![0x00, 0xF0, 0x00, 0x00, 1, 2],
        vec![0x00, 0xF0, 0x00, 0x20, 1, 2],
        vec![0x00, 0xF0],
    ] {
        let mut parsed = params(&bad);
        assert!(parsed.next().unwrap().is_err(), "{bad:?}");
        assert!(parsed.next().is_none(), "{bad:?}");
    }
}

#[test]
fn op_spec_id_has_a_length() {
    let body = [tv(pt::OP_SPEC_ID, &[0, 7]), tv(pt::ANTENNA_ID, &[0, 1])].concat();
    let kinds: Vec<u16> = params(&body).map(|p| p.unwrap().kind).collect();
    assert_eq!(kinds, vec![pt::OP_SPEC_ID, pt::ANTENNA_ID]);
}

#[test]
fn every_tag_in_a_report_is_read() {
    let body = [tag_report(1, 1_000), tag_report(2, 2_000), tag_report(3, 3_000)].concat();
    let (tags, error) = tag_reports(&body, 99);
    assert!(error.is_none());
    assert_eq!(tags.len(), 3);
    assert_eq!(tags[1].tag, 0xE2 << 88 | 2);
    assert_eq!(tags[1].antenna, 2);
    assert_eq!(tags[1].rssi, -56);
    assert_eq!(tags[1].reader_time, 2_000);
    assert_eq!(tags[1].portal_time, 99);
}

#[test]
fn custom_parameters_in_a_tag_report_are_skipped() {
    let mut body = epc96(7);
    body.extend(tlv(pt::CUSTOM_PARAMETER, &[0, 0, 0, 161, 0, 0, 0, 1]));
    body.extend(tv(pt::ANTENNA_ID, &[0, 4]));
    let report = tlv(pt::TAG_REPORT_DATA, &body);
    let (tags, error) = tag_reports(&report, 0);
    assert!(error.is_none());
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].antenna, 4);
}

#[test]
fn epc_data_of_other_lengths() {
    let epc = |bits: u16, bytes: &[u8]| {
        let mut body = bits.to_be_bytes().to_vec();
        body.extend_from_slice(bytes);
        tlv(pt::TAG_REPORT_DATA, &tlv(pt::EPC_DATA, &body))
    };
    // 128 bits
    let full: Vec<u8> = (1..=16).collect();
    let (tags, _) = tag_reports(&epc(128, &full), 0);
    assert_eq!(tags[0].tag, u128::from_be_bytes(full.clone().try_into().unwrap()));
    // 64 bits
    let (tags, _) = tag_reports(&epc(64, &[0, 0, 0, 0, 0, 0, 0x12, 0x34]), 0);
    assert_eq!(tags[0].tag, 0x1234);
    // 12 bits, padded out to two bytes
    let (tags, _) = tag_reports(&epc(12, &[0xAB, 0xC0]), 0);
    assert_eq!(tags[0].tag, 0xABC);
    // Longer than portal can hold: skipped rather than read as tag 0.
    let (tags, error) = tag_reports(&epc(160, &[0xFF; 20]), 0);
    assert!(tags.is_empty());
    assert!(error.is_none());
}

#[test]
fn a_tag_report_without_an_epc_is_skipped() {
    // Before, it became a read of chip 0.
    let report = tlv(pt::TAG_REPORT_DATA, &tv(pt::ANTENNA_ID, &[0, 1]));
    let (tags, error) = tag_reports(&report, 0);
    assert!(tags.is_empty());
    assert!(error.is_none());
}

#[test]
fn a_cut_short_report_keeps_the_tags_before_it() {
    let mut body = [tag_report(1, 1), tag_report(2, 2)].concat();
    body.truncate(body.len() - 3);
    let (tags, error) = tag_reports(&body, 0);
    assert_eq!(tags.len(), 1);
    assert!(error.is_some());
}

#[test]
fn llrp_status() {
    assert_eq!(super::llrp_status(&status(pt::M_SUCCESS, "")).unwrap(), None);
    // The description is exactly its byte count long, with nothing after it.
    let mut body = status(pt::M_FIELD_ERROR, "bad field");
    body.extend(tlv(pt::FIELD_ERROR, &[0, 1, 0, 101]));
    assert_eq!(super::llrp_status(&body).unwrap(), Some(String::from("M_FIELD_ERROR: bad field")));
    // A description longer than the parameter is an error.
    let mut short = status(pt::M_FIELD_ERROR, "x");
    short[7] = 50;
    assert!(super::llrp_status(&short).is_err());
    assert!(super::llrp_status(&[]).is_err());
}

#[test]
fn custom_message_needs_vendor_and_subtype() {
    assert!(custom_message(&[0, 0, 0, 161]).is_err());
    let (vendor, subtype, rest) = custom_message(&[0, 0, 0, 161, 4, 9]).unwrap();
    assert_eq!((vendor, subtype, rest), (161, 4, &[9u8][..]));
}

#[test]
fn reader_config_antennas() {
    let body = [
        status(pt::M_SUCCESS, ""),
        tlv(pt::ANTENNA_PROPERTIES, &[0x80, 0, 1, 0, 0]),
        tlv(pt::ANTENNA_PROPERTIES, &[0x00, 0, 2, 0, 0]),
        // id 0 means all antennas, and 17 is past the list; neither moves antenna 1
        tlv(pt::ANTENNA_PROPERTIES, &[0x00, 0, 0, 0, 0]),
        tlv(pt::ANTENNA_PROPERTIES, &[0x00, 0, 17, 0, 0]),
        tlv(pt::CUSTOM_PARAMETER, &[0, 0, 0, 161, 0, 0, 0, 1]),
    ].concat();
    let ant = reader_config(&body).unwrap().unwrap();
    assert_eq!(ant[0], ANTENNA_STATUS_CONNECTED);
    assert_eq!(ant[1], ANTENNA_STATUS_DISCONNECTED);
    assert!(ant[2..].iter().all(|a| *a == 0));
    assert_eq!(reader_config(&status(pt::M_SUCCESS, "")).unwrap(), None);
}

#[test]
fn reader_events() {
    let events = [
        tlv(pt::UTC_TIMESTAMP, &1_700_000_000_000_000u64.to_be_bytes()),
        tlv(pt::CONNECTION_ATTEMPT_EVENT, &[0, 2]),
        tlv(pt::ANTENNA_EVENT, &[1, 0, 3]),
        tlv(pt::RO_SPEC_EVENT, &[1, 0, 0, 0, 100, 0, 0, 0, 0]),
        tlv(pt::READER_EXCEPTION_EVENT, &[0, 4, b'o', b'o', b'p', b's']),
        tlv(pt::REPORT_BUFFER_LEVEL_WARNING_EVENT, &[90]),
        tlv(pt::REPORT_BUFFER_OVERFLOW_ERROR_EVENT, &[]),
        tlv(pt::CONNECTION_CLOSE_EVENT, &[]),
    ].concat();
    let body = tlv(pt::READER_EVENT_NOTIFICATION_DATA, &events);
    let e = super::reader_events(&body).unwrap();
    assert_eq!(e.utc, Some(1_700_000_000_000_000));
    assert_eq!(e.connection_attempt, Some(2));
    assert_eq!(e.antennas, vec![(2, ANTENNA_STATUS_CONNECTED)]);
    assert_eq!(e.rospec_ended, Some(100));
    assert_eq!(e.exception.as_deref(), Some("oops"));
    assert_eq!(e.buffer_warning, Some(90));
    assert!(e.buffer_overflow);
    assert!(e.connection_closed);
    // A ROSpec starting isn't an end.
    let start = tlv(pt::READER_EVENT_NOTIFICATION_DATA, &tlv(pt::RO_SPEC_EVENT, &[0, 0, 0, 0, 100, 0, 0, 0, 0]));
    assert_eq!(super::reader_events(&start).unwrap().rospec_ended, None);
}

#[test]
fn held_reads_are_restamped_with_when_they_were_seen() {
    let offset = 5_000_000i128; // portal's clock is 5 seconds ahead of the reader's
    let arrived = 100_000_000u128;
    let mut tags = vec![
        // seen 60 seconds before it arrived
        TagData { tag: 1, antenna: 1, rssi: 0, first_seen: 0, last_seen: 0, reader_time: 35_000_000, portal_time: arrived },
        // seen just now
        TagData { tag: 2, antenna: 1, rssi: 0, first_seen: 0, last_seen: 0, reader_time: 94_900_000, portal_time: arrived },
        // no reader time to go on
        TagData { tag: 3, antenna: 1, rssi: 0, first_seen: 0, last_seen: 0, reader_time: 0, portal_time: arrived },
    ];
    restamp_held_reads(&mut tags, offset, 2_000_000);
    assert_eq!(tags[0].portal_time, 40_000_000);
    assert_eq!(tags[1].portal_time, arrived);
    assert_eq!(tags[2].portal_time, arrived);
}

#[test]
fn a_short_tlv_numbered_like_epc_96_is_an_error_not_a_panic() {
    // TagReportData (240, length 8) holding a 4 byte TLV parameter numbered 13, the
    // number EPC-96 has as a TV parameter.
    let body = [0x00, 0xF0, 0x00, 0x08, 0x00, 0x0D, 0x00, 0x04];
    let (tags, error) = tag_reports(&body, 0);
    assert!(tags.is_empty());
    assert!(error.is_some());
}
