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

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct HeartbeatState {
    pub dev: String,
    pub location: String,
    pub now: i64,
    pub uptime: i64,
    pub battery: String,
    pub charging: bool,
    pub hash: String,
    pub upload_errors: usize,
    pub readers_connected: u32,
    pub readers_total: u32,
    pub reading: bool,
    pub chip_type: String,
    /// The CPU temperature in °C. Left out when it can't be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Why portal is stopping; only in its last heartbeat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopping: Option<&'static str>,
    /// The current drawn from the battery in mA, left out on portals without a current shunt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_ma: Option<i32>,
    /// The battery percentage portal works out, left out while charging or without a battery monitor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_percent: Option<u8>,
}