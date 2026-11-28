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

use serde::{Serialize, Deserialize};

pub const READ_UPLOADED_FALSE: u8 = 0;
pub const READ_UPLOADED_TRUE: u8 = 1;

pub const READ_KIND_CHIP: &str = "reader";
pub const READ_KIND_MANUAL: &str = "manual";
pub const READ_IDENT_TYPE_CHIP: &str = "chip";
pub const READ_IDENT_TYPE_BIB: &str = "bib";

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all="snake_case")]
pub struct Read {
    // ID should be implemented database side.
    #[serde(skip)]
    id: i64,
    // These fields should be received from the reader.
    identifier: String,
    seconds: i64,
    milliseconds: u32,
    reader_seconds: i64,
    reader_milliseconds: u32,
    antenna: u32,
    reader: String,
    rssi: String,
    // These fields are used for the remote API.
    // Should always be set to the same values.
    ident_type: String,
    #[serde(rename="type")]
    kind: String,
    #[serde(skip)]
    uploaded: u8,
}

impl Read {
    pub fn new(
        id: i64,
        chip: String,
        seconds: i64,
        milliseconds: u32,
        reader_seconds: i64,
        reader_milliseconds: u32,
        antenna: u32,
        reader: String,
        rssi: String,
        uploaded: u8,
    ) -> Read{
            Read {
                id,
                identifier: chip,
                seconds,
                milliseconds,
                reader_seconds,
                reader_milliseconds,
                antenna,
                reader,
                rssi,
                uploaded,
                ident_type: String::from(READ_IDENT_TYPE_CHIP),
                kind: String::from(READ_KIND_CHIP)
            }
    }

    pub fn equals(&self, other: &Read) -> bool {
        self.identifier == other.identifier &&
        self.seconds == other.seconds &&
        self.milliseconds == other.milliseconds &&
        self.reader_seconds == other.reader_seconds &&
        self.reader_milliseconds == other.reader_milliseconds &&
        self.antenna == other.antenna &&
        self.reader == other.reader &&
        self.uploaded == other.uploaded
    }

    pub fn id(&self) -> i64 {
        self.id
    }

    pub fn chip(&self) -> &str {
        &self.identifier
    }

    pub fn seconds(&self) -> i64 {
        self.seconds
    }

    pub fn milliseconds(&self) -> u32 {
        self.milliseconds
    }

    pub fn reader_seconds(&self) -> i64 {
        self.reader_seconds
    }

    pub fn reader_milliseconds(&self) -> u32 {
        self.reader_milliseconds
    }

    pub fn antenna(&self) -> u32 {
        self.antenna
    }

    pub fn reader(&self) -> &str {
        &self.reader
    }

    pub fn rssi(&self) -> &str {
        &self.rssi
    }

    pub fn uploaded(&self) -> u8 {
        self.uploaded
    }

    pub fn set_uploaded(&mut self, uploaded: u8) {
        self.uploaded = uploaded;
    }

    pub fn ident_type(&self) -> &str {
        &self.ident_type
    }

    /// reader or manual.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// Sets the identifier type (chip or bib) and kind (reader or manual), which
    /// `new` always sets to chip and reader.
    pub fn with_type(mut self, ident_type: String, kind: String) -> Read {
        self.ident_type = ident_type;
        self.kind = kind;
        self
    }
}
