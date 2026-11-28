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

use super::parameter_types;

// First 16 bits of our message are as follows.
// 3 bits reserved (should be 0)
// 3 bits llrp version (1 for 1.0, 2 for 1.1)
// 10 bits for Message Type
pub const RESERVED: u16 = 0xE000; // 1110 0000 0000 0000
pub const VERSION:  u16 = 0x1C00; // 0001 1100 0000 0000
pub const MSG_TYPE: u16 = 0x03FF; // 0000 0011 1111 1111

pub struct MsgTypeInfo {
    pub version: u16,
    pub kind: u16,
    pub length: u32,
    pub id: u32,
}

/// Length of the header every LLRP message starts with.
pub const MSG_HEADER_LENGTH: usize = 10;

/// Reads a message header. `buf` must hold at least the 10 byte header. A length
/// shorter than the header itself can't be a real message, so it's an error: it
/// means the stream is out of step.
pub fn get_msg_type(buf: &[u8]) -> Result<MsgTypeInfo, &'static str> {
    if buf.len() < MSG_HEADER_LENGTH {
        return Err("message header cut short")
    }
    let bits: u16 = (u16::from(buf[0]) << 8) + u16::from(buf[1]);
    let length: u32 = u32::from_be_bytes([buf[2], buf[3], buf[4], buf[5]]);
    let id: u32 = u32::from_be_bytes([buf[6], buf[7], buf[8], buf[9]]);
    let vers = ( bits & VERSION ) >> 10;
    if (length as usize) < MSG_HEADER_LENGTH {
        return Err("message length shorter than its header")
    }
    Ok(MsgTypeInfo {
        version: vers,
        kind: bits & MSG_TYPE,
        length,
        id,
    })
}

// TV parameter masks
pub const TV_RESERVED:      u16 = 0x8000; // 1000 0000 0000 0000
pub const TV_TYPE:          u16 = 0x7F00; // 0111 1111 0000 0000

// TLV parameter masks
pub const PARAM_RESERVED:   u16 = 0xFC00; // 1111 1100 0000 0000
pub const PARAM_TYPE:       u16 = 0x03FF; // 0000 0011 1111 1111
pub const PARAM_LENGTH:     u32 = 0xFFFF; // 1111 1111 1111 1111

pub struct ParamTypeInfo {
    pub tv: bool,
    pub kind: u16,
    pub length: u16,
}

pub fn get_param_type(bits: &u32) -> Result<ParamTypeInfo, &'static str> {
    let head: u16 = (bits >> 16) as u16;
    if (head & TV_RESERVED) != 0 {
        return Ok(ParamTypeInfo {
            tv: true,
            kind: ( head & TV_TYPE ) >> 8,
            length: tv_length_dict(( head & TV_TYPE ) >> 8),
        })
    }
    if ( head & PARAM_RESERVED ) != 0 {
        return Err("invalid reserved field")
    }
    Ok(ParamTypeInfo {
        tv: false,
        kind: head & PARAM_TYPE,
        length: (bits & PARAM_LENGTH) as u16,
    })
}

pub fn tv_length_dict(kind: u16) -> u16 {
    match kind {
        // 13 byte lengths
        parameter_types::EPC_96 => 13,
        //  9 byte lengths
        parameter_types::FIRST_SEEN_TIMESTAMP_UTC |
        parameter_types::FIRST_SEEN_TIMESTAMP_UPTIME |
        parameter_types::LAST_SEEN_TIMESTAMP_UTC |
        parameter_types::LAST_SEEN_TIMESTAMP_UPTIME => 9,
        //  5 byte lengths
        parameter_types::RO_SPEC_ID |
        parameter_types::ACCESS_SPEC_ID |
        parameter_types::C1G2_SINGULATION_DETAILS => 5,
        //  3 byte lengths
        parameter_types::SPEC_INDEX |
        parameter_types::INVENTORY_PARAMETER_SPEC_ID |
        parameter_types::ANTENNA_ID |
        parameter_types::CHANNEL_INDEX |
        parameter_types::TAG_SEEN_COUNT |
        parameter_types::CLIENT_REQUEST_OP_SPEC_RESULT |
        parameter_types::OP_SPEC_ID |
        parameter_types::C1G2_PC |
        parameter_types::C1G2_XPCW1 |
        parameter_types::C1G2_XPCW2 |
        parameter_types::C1G2_CRC => 3,
        //  2 byte lengths
        parameter_types::PEAK_RSSI => 2,
        _ => 0,
    }
}
