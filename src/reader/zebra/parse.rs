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

//! Parsing of the LLRP message bodies portal reads from Zebra readers. Every
//! function takes the body of one complete message (everything after the 10 byte
//! header) and never reads past it, so a short or malformed message is an error
//! instead of a panic or a read of leftover bytes.

use crate::llrp::{bit_masks, parameter_types as pt};
use crate::reader::{ANTENNA_STATUS_CONNECTED, ANTENNA_STATUS_DISCONNECTED, MAX_ANTENNAS};

#[cfg(test)]
pub(crate) mod tests;

#[derive(Debug, Clone)]
pub struct TagData {
    pub(crate) tag: u128,              // up to 128 bits
    pub(crate) antenna: u16,           // short integer
    pub(crate) rssi: i8,               // possible values -128 to +127
    pub(crate) first_seen: u128,       // time since 00:00:00 UTC Jan 1 1970 in microseconds (1,000,000 per second, 1,000 per millisecond)
    pub(crate) last_seen: u128,        // time since 00:00:00 UTC Jan 1 1970 in microseconds
    pub(crate) reader_time: u128,      // the reader's first seen time, in microseconds
    pub(crate) portal_time: u128,      // time since 00:00:00 UTC Jan 1 1970 in microseconds (1,000,000 per second, 1,000 per millisecond)
}

impl TagData {
    pub fn tag(&self) -> u128 {
        return self.tag;
    }
}

/// One parameter: its type and all of its bytes, header included.
pub struct Param<'a> {
    pub kind: u16,
    pub data: &'a [u8],
}

/// Walks the parameters in `buf` one after another. Stops after the first error,
/// since after that there's no telling where the next parameter starts.
pub struct Params<'a> {
    buf: &'a [u8],
    ix: usize,
}

pub fn params(buf: &[u8]) -> Params<'_> {
    Params { buf, ix: 0 }
}

impl<'a> Params<'a> {
    fn fail(&mut self, e: &'static str) -> Option<Result<Param<'a>, &'static str>> {
        self.ix = self.buf.len();
        Some(Err(e))
    }
}

impl<'a> Iterator for Params<'a> {
    type Item = Result<Param<'a>, &'static str>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.ix >= self.buf.len() {
            return None
        }
        let rest = &self.buf[self.ix..];
        let (kind, length) = if rest[0] & 0x80 != 0 {
            // TV parameter: its type says how long it is.
            let kind = (rest[0] & 0x7F) as u16;
            let length = bit_masks::tv_length_dict(kind) as usize;
            if length == 0 {
                return self.fail("unknown TV parameter")
            }
            (kind, length)
        } else {
            if rest.len() < 4 {
                return self.fail("parameter header cut short")
            }
            let bits = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]);
            match bit_masks::get_param_type(&bits) {
                Ok(info) => {
                    if (info.length as usize) < 4 {
                        return self.fail("parameter length shorter than its header")
                    }
                    (info.kind, info.length as usize)
                },
                Err(e) => return self.fail(e),
            }
        };
        if length > rest.len() {
            return self.fail("parameter runs past the end of its message")
        }
        self.ix += length;
        Some(Ok(Param { kind, data: &rest[..length] }))
    }
}

fn u16_at(buf: &[u8], ix: usize) -> Option<u16> {
    Some(u16::from_be_bytes(buf.get(ix..ix + 2)?.try_into().ok()?))
}

fn u32_at(buf: &[u8], ix: usize) -> Option<u32> {
    Some(u32::from_be_bytes(buf.get(ix..ix + 4)?.try_into().ok()?))
}

fn u64_at(buf: &[u8], ix: usize) -> Option<u64> {
    Some(u64::from_be_bytes(buf.get(ix..ix + 8)?.try_into().ok()?))
}

/// The LLRPStatus that starts a response. None means success; otherwise the
/// status name and the reader's description of what went wrong.
pub fn llrp_status(body: &[u8]) -> Result<Option<String>, &'static str> {
    let param = match params(body).next() {
        Some(p) => p?,
        None => return Err("no llrp status parameter"),
    };
    if param.kind != pt::LLRP_STATUS {
        return Err("invalid llrp status parameter")
    }
    // type and length (4), status code (2), description byte count (2), description
    let data = param.data;
    let code = u16_at(data, 4).ok_or("llrp status cut short")?;
    if code == pt::M_SUCCESS {
        return Ok(None)
    }
    let status_name = pt::get_llrp_status_name(code).unwrap_or("UNKNOWN");
    let count = u16_at(data, 6).ok_or("llrp status cut short")? as usize;
    let description = data.get(8..8 + count).ok_or("error message length longer than parameter reported length")?;
    Ok(Some(format!("{status_name}: {}", String::from_utf8_lossy(description))))
}

/// The vendor, subtype and payload of a CUSTOM_MESSAGE.
pub fn custom_message(body: &[u8]) -> Result<(u32, u8, &[u8]), &'static str> {
    let vendor = u32_at(body, 0).ok_or("custom message cut short")?;
    let subtype = *body.get(4).ok_or("custom message cut short")?;
    Ok((vendor, subtype, &body[5..]))
}

/// Antenna states from a GET_READER_CONFIG_RESPONSE, or None if it had none.
pub fn reader_config(body: &[u8]) -> Result<Option<[u8; MAX_ANTENNAS]>, &'static str> {
    let mut output = [0; MAX_ANTENNAS];
    let mut found = false;
    for param in params(body) {
        let param = param?;
        if param.kind == pt::ANTENNA_PROPERTIES {
            // type and length (4), connected bit then reserved (1), antenna id (2), gain (2)
            let connected = *param.data.get(4).ok_or("antenna properties cut short")? & 0x80 != 0;
            let id = u16_at(param.data, 5).ok_or("antenna properties cut short")?;
            if let Some(ix) = antenna_index(id) {
                output[ix] = if connected { ANTENNA_STATUS_CONNECTED } else { ANTENNA_STATUS_DISCONNECTED };
                found = true;
            }
        }
    }
    Ok(if found { Some(output) } else { None })
}

/// Index into the antenna list for an LLRP antenna id, which counts from 1. Id 0
/// means "all antennas" and ids past the list portal tracks are left out.
fn antenna_index(id: u16) -> Option<usize> {
    let id = id as usize;
    if id == 0 || id > MAX_ANTENNAS {
        return None
    }
    Some(id - 1)
}

/// What a READER_EVENT_NOTIFICATION reported.
#[derive(Debug, Default)]
pub struct ReaderEvents {
    /// The reader's clock when it sent this, in microseconds since 1970.
    pub utc: Option<u64>,
    /// (antenna index, ANTENNA_STATUS_*) for each antenna that changed.
    pub antennas: Vec<(usize, u8)>,
    /// ConnectionAttemptEvent status: 0 is success.
    pub connection_attempt: Option<u16>,
    /// The reader is closing the connection.
    pub connection_closed: bool,
    /// The ROSpec with this id ended or was preempted.
    pub rospec_ended: Option<u32>,
    pub exception: Option<String>,
    /// Report buffer percentage full, when the reader warns it's filling.
    pub buffer_warning: Option<u8>,
    /// The report buffer overflowed and reports were lost.
    pub buffer_overflow: bool,
}

/// Describes a ConnectionAttemptEvent status.
/// Sent to a connected client when something else tries to connect to the reader.
pub const CONNECTION_ATTEMPT_BY_ANOTHER: u16 = 4;

pub fn connection_attempt_name(status: u16) -> &'static str {
    match status {
        0 => "success",
        1 => "a reader initiated connection already exists",
        2 => "a client initiated connection already exists",
        3 => "failed for another reason",
        CONNECTION_ATTEMPT_BY_ANOTHER => "another connection attempted",
        _ => "unknown status",
    }
}

pub fn reader_events(body: &[u8]) -> Result<ReaderEvents, &'static str> {
    let data = match params(body).next() {
        Some(p) => p?,
        None => return Err("no reader event notification data"),
    };
    if data.kind != pt::READER_EVENT_NOTIFICATION_DATA {
        return Err("invalid tlv parameter")
    }
    let mut events = ReaderEvents::default();
    for param in params(&data.data[4..]) {
        let param = param?;
        let d = param.data;
        match param.kind {
            pt::UTC_TIMESTAMP => {
                events.utc = Some(u64_at(d, 4).ok_or("utc timestamp cut short")?);
            },
            pt::ANTENNA_EVENT => {
                // type and length (4), event type (1): 0 disconnected 1 connected, antenna id (2)
                let state = *d.get(4).ok_or("antenna event cut short")?;
                let id = u16_at(d, 5).ok_or("antenna event cut short")?;
                if let Some(ix) = antenna_index(id) {
                    events.antennas.push((ix, if state == 0 { ANTENNA_STATUS_DISCONNECTED } else { ANTENNA_STATUS_CONNECTED }));
                }
            },
            pt::CONNECTION_ATTEMPT_EVENT => {
                events.connection_attempt = Some(u16_at(d, 4).ok_or("connection attempt event cut short")?);
            },
            pt::CONNECTION_CLOSE_EVENT => {
                events.connection_closed = true;
            },
            pt::RO_SPEC_EVENT => {
                // type and length (4), event type (1): 0 start 1 end 2 preempted, rospec id (4)
                let kind = *d.get(4).ok_or("rospec event cut short")?;
                let id = u32_at(d, 5).ok_or("rospec event cut short")?;
                if kind == 1 || kind == 2 {
                    events.rospec_ended = Some(id);
                }
            },
            pt::READER_EXCEPTION_EVENT => {
                // type and length (4), message byte count (2), message
                let count = u16_at(d, 4).ok_or("reader exception event cut short")? as usize;
                let message = d.get(6..6 + count).ok_or("reader exception event cut short")?;
                events.exception = Some(String::from_utf8_lossy(message).into_owned());
            },
            pt::REPORT_BUFFER_LEVEL_WARNING_EVENT => {
                events.buffer_warning = Some(*d.get(4).ok_or("report buffer warning cut short")?);
            },
            pt::REPORT_BUFFER_OVERFLOW_ERROR_EVENT => {
                events.buffer_overflow = true;
            },
            _ => {},
        }
    }
    Ok(events)
}

/// The tags in an RO_ACCESS_REPORT, stamped with `portal_time`. A report can hold
/// any number of TagReportData. If part of the report can't be read, the tags
/// before it are still returned along with the error.
pub fn tag_reports(body: &[u8], portal_time: u128) -> (Vec<TagData>, Option<&'static str>) {
    let mut tags = Vec::new();
    for param in params(body) {
        let param = match param {
            Ok(p) => p,
            Err(e) => return (tags, Some(e)),
        };
        if param.kind == pt::TAG_REPORT_DATA {
            match tag_report_data(&param.data[4..], portal_time) {
                Ok(Some(tag)) => tags.push(tag),
                Ok(None) => {},
                Err(e) => return (tags, Some(e)),
            }
        }
    }
    (tags, None)
}

/// One TagReportData. None if it has no EPC portal can use.
fn tag_report_data(buf: &[u8], portal_time: u128) -> Result<Option<TagData>, &'static str> {
    let mut data = TagData {
        tag: 0,
        antenna: 0,
        rssi: 0,
        first_seen: 0,
        last_seen: 0,
        reader_time: 0,
        portal_time,
    };
    let mut epc_found = false;
    for param in params(buf) {
        let param = param?;
        let d = param.data;
        match param.kind {
            pt::EPC_96 => {
                // type (1), EPC (12)
                // Checked, since a malformed TLV parameter with this number (TLV numbers
                // start at 128) could be shorter, and indexing it panicked the reader thread.
                let epc = d.get(1..13).ok_or("epc 96 cut short")?;
                data.tag = epc.iter().fold(0u128, |acc, b| (acc << 8) | *b as u128);
                epc_found = true;
            },
            pt::EPC_DATA => {
                // type and length (4), EPC length in bits (2), EPC
                let bits = u16_at(d, 4).ok_or("epc data cut short")? as usize;
                let bytes = (bits + 7) / 8;
                let epc = d.get(6..6 + bytes).ok_or("epc data cut short")?;
                if bits == 0 || bits > 128 {
                    println!("Ignoring a tag with a {bits} bit EPC; portal handles EPCs up to 128 bits.");
                    return Ok(None)
                }
                let value = epc.iter().fold(0u128, |acc, b| (acc << 8) | *b as u128);
                // Bits past the EPC's length are padding at the end of the last byte.
                data.tag = value >> (bytes * 8 - bits);
                epc_found = true;
            },
            pt::ANTENNA_ID => {
                data.antenna = u16_at(d, 1).ok_or("antenna id cut short")?;
            },
            pt::PEAK_RSSI => {
                data.rssi = d[1] as i8;
            },
            pt::FIRST_SEEN_TIMESTAMP_UTC => {
                data.reader_time = u64_at(d, 1).ok_or("first seen timestamp cut short")? as u128;
            },
            pt::LAST_SEEN_TIMESTAMP_UTC => {
                data.last_seen = u64_at(d, 1).ok_or("last seen timestamp cut short")? as u128;
            },
            _ => {},
        }
    }
    if !epc_found {
        return Ok(None)
    }
    Ok(Some(data))
}

/// Reports the reader held while portal was disconnected arrive during the
/// connect sequence, long after the tags were seen. Given the reader's clock
/// offset (portal time minus reader time, in microseconds), restamps any such
/// tag with when the reader saw it, in portal time. Tags read within
/// `threshold` microseconds of arriving keep their arrival time.
pub fn restamp_held_reads(tags: &mut [TagData], clock_offset: i128, threshold: u128) {
    for tag in tags.iter_mut() {
        if tag.reader_time == 0 {
            continue;
        }
        let seen = tag.reader_time as i128 + clock_offset;
        if seen > 0 && (tag.portal_time as i128) - seen > threshold as i128 {
            tag.portal_time = seen as u128;
        }
    }
}
