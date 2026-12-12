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

//! Works out the battery percentage from the battery's voltage.

use std::{collections::VecDeque, sync::{Arc, Mutex}, thread, time::{Duration, Instant}};

/// How many readings (about 5 seconds' worth) are averaged for the reported voltage and to
/// tell whether the battery is charging.
pub const SHORT_COUNT: usize = 15;
/// How much history is averaged for the percentage. The curve is so flat that a few mV of
/// noise is several percent.
pub const LONG_WINDOW: Duration = Duration::from_secs(300);
/// An average above this (mV) means the battery is charging.
pub const CHARGING_MV: usize = 13800;
/// The percentage used for charging. Anything above 110 is considered charging.
pub const CHARGING_PERCENT: u8 = 150;

/// Voltage (mV) and the share of the runtime left (%), lowest first, from full discharges of
/// five portals with idle readers (November 2026). Readers that are reading draw more, which
/// lowers the voltage, and haven't been measured. Above 90% the voltage barely changes, so
/// treat that range as "nearly full".
const CURVE: [(usize, usize); 20] = [
    (9500, 0), (11300, 1), (11800, 2), (12100, 3), (12470, 5),
    (12635, 10), (12715, 15), (12825, 20), (12890, 25), (12945, 30),
    (12975, 35), (12995, 40), (13015, 50), (13050, 60), (13105, 65),
    (13145, 70), (13175, 80), (13190, 90), (13230, 98), (13700, 100),
];

/// The battery percentage at a voltage, for a battery that isn't charging.
pub fn percent(mv: usize) -> u8 {
    if mv <= CURVE[0].0 {
        return CURVE[0].1 as u8;
    }
    for pair in CURVE.windows(2) {
        let ((low_mv, low), (high_mv, high)) = (pair[0], pair[1]);
        if mv < high_mv {
            return (low + (mv - low_mv) * (high - low) / (high_mv - low_mv)) as u8;
        }
    }
    CURVE[CURVE.len() - 1].1 as u8
}

/// What the latest readings say about the battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    /// 0 to 100, or CHARGING_PERCENT.
    pub percent: u8,
    /// The short average, in mV.
    pub voltage: usize,
}

/// Averages voltage readings. Charging is decided on the short average so it shows up right
/// away; the percentage uses the long one so it doesn't jump around.
#[derive(Default)]
pub struct Estimator {
    short: VecDeque<usize>,
    long: VecDeque<(Instant, usize)>,
    charging: bool,
}

impl Estimator {
    /// Takes the latest reading (mV) and returns the battery's level.
    pub fn update(&mut self, mv: u16, now: Instant) -> Level {
        let mv = mv as usize;
        while self.short.len() >= SHORT_COUNT {
            self.short.pop_front();
        }
        self.short.push_back(mv);
        let voltage = self.short.iter().sum::<usize>() / self.short.len();

        let charging = voltage > CHARGING_MV;
        if charging != self.charging {
            // Readings from before the charger was plugged in or unplugged say nothing about now.
            self.charging = charging;
            self.long.clear();
        }
        if charging {
            return Level { percent: CHARGING_PERCENT, voltage };
        }
        // The short average is what goes in, so the first entry after unplugging isn't one stray reading.
        self.long.push_back((now, voltage));
        while let Some((time, _)) = self.long.front() {
            if now.saturating_duration_since(*time) < LONG_WINDOW {
                break;
            }
            self.long.pop_front();
        }
        let average = self.long.iter().map(|(_, v)| v).sum::<usize>() / self.long.len();
        Level { percent: percent(average), voltage }
    }
}

/// Calls `connect` (with the attempt number, from 1) until it returns something, up to
/// `attempts` times and `wait` apart. None if it never did, or portal is stopping.
pub fn keep_trying<T>(attempts: u32, wait: Duration, keepalive: &Arc<Mutex<bool>>, mut connect: impl FnMut(u32) -> Option<T>) -> Option<T> {
    for attempt in 1..=attempts {
        if keepalive.lock().map(|ka| !*ka).unwrap_or(true) {
            return None;
        }
        if let Some(connected) = connect(attempt) {
            return Some(connected);
        }
        if attempt < attempts {
            thread::sleep(wait);
        }
    }
    None
}

/// A warning is sent again only once the battery has come back this many percent above
/// where it was sent, or the portal is charging, so hovering around a threshold doesn't
/// send a stream of them.
pub const REARM_PERCENT: u8 = 5;

/// What the battery warning says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alert {
    Low,
    Critical,
}

/// Decides when to warn about the battery: once each time it's at or below
/// BATTERY_LOW_PERCENT or BATTERY_CRITICAL_PERCENT, however it got there. Before, a
/// warning was sent only when the level crossed a threshold from above, so a portal
/// started on a low battery never warned, and a drop straight past both thresholds only
/// said Low.
#[derive(Default, Debug)]
pub struct Alerts {
    low_sent: bool,
    critical_sent: bool,
}

impl Alerts {
    /// Takes the latest percentage and returns the warning to send, if any.
    pub fn update(&mut self, percent: u8) -> Option<Alert> {
        use crate::control::{BATTERY_CHARGING_PERCENT, BATTERY_CRITICAL_PERCENT, BATTERY_LOW_PERCENT};
        if percent > BATTERY_CHARGING_PERCENT || percent > BATTERY_LOW_PERCENT.saturating_add(REARM_PERCENT) {
            self.low_sent = false;
            self.critical_sent = false;
            return None;
        }
        if percent > BATTERY_CRITICAL_PERCENT.saturating_add(REARM_PERCENT) {
            self.critical_sent = false;
        }
        if percent <= BATTERY_CRITICAL_PERCENT && !self.critical_sent {
            // Critical covers low too, so don't send that on the way back up.
            self.critical_sent = true;
            self.low_sent = true;
            return Some(Alert::Critical);
        }
        if percent <= BATTERY_LOW_PERCENT && !self.low_sent {
            self.low_sent = true;
            return Some(Alert::Low);
        }
        None
    }
}

#[cfg(test)]
mod tests;
