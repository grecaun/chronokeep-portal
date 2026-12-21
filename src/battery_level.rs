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

/// The resistance (µΩ) of the current shunt, used when PORTAL_SHUNT_MICROOHMS isn't set. A
/// 20 A / 75 mV FL-2 shunt is 3.75 mΩ.
pub const DEFAULT_SHUNT_MICROOHMS: u32 = 3750;
/// A shunt is in place when its average reading is at least this far from zero (µV). With
/// VIN+ and VIN- tied together, as on portals without one, the sensor reads at most 100 µV
/// either way, and a running portal draws enough to read several mV through a shunt.
pub const SHUNT_DETECT_UV: i32 = 1000;
/// How far the battery's voltage drops for each amp drawn (mΩ). Used to work out the voltage
/// the battery would show with the readers idle, which is what the curve was measured with.
/// Estimated from portals reading with antennas attached (December 2026); measure it again
/// once portals have shunts.
pub const BATTERY_MILLIOHMS: i32 = 100;
/// About what portals drew while the curve was measured (mA): 20 Ah over about 9.8 hours with
/// idle readers. Only the current above (or below) this moves the voltage off the curve.
pub const CURVE_MILLIAMPS: i32 = 2000;

/// The shunt resistance (µΩ) from PORTAL_SHUNT_MICROOHMS, or DEFAULT_SHUNT_MICROOHMS when
/// it isn't set or isn't a number above zero.
pub fn shunt_microohms(value: Option<String>) -> u32 {
    let mut output = DEFAULT_SHUNT_MICROOHMS;
    if let Some(value) = value {
        match value.trim().parse::<u32>() {
            Ok(v) if v > 0 => output = v,
            _ => {
                println!("PORTAL_SHUNT_MICROOHMS isn't a number above 0 ({value}), using {DEFAULT_SHUNT_MICROOHMS}.");
            },
        }
    }
    output
}

/// Voltage (mV) and the share of the runtime left (%), lowest first, from full discharges of
/// five portals with idle readers (November 2026). Readers that are reading draw more, which
/// lowers the voltage; on portals with a current shunt that drop is added back first (see
/// BATTERY_MILLIOHMS), and on others the percentage reads low. Above 90% the voltage barely changes, so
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
    /// The battery's voltage (short average, mV). With a shunt, the shunt's own drop is added
    /// back, since the sensor measures on the far side of it.
    pub voltage: usize,
    /// The current drawn (short average, mA), or None when there's no shunt.
    pub current: Option<i32>,
}

/// Averages voltage readings. Charging is decided on the short average so it shows up right
/// away; the percentage uses the long one so it doesn't jump around.
pub struct Estimator {
    /// Bus voltage (mV) and shunt voltage (µV) readings.
    short: VecDeque<(usize, i32)>,
    long: VecDeque<(Instant, usize)>,
    charging: bool,
    shunt_microohms: u32,
}

impl Default for Estimator {
    fn default() -> Self {
        Self::new(DEFAULT_SHUNT_MICROOHMS)
    }
}

impl Estimator {
    /// An estimator for a portal whose current shunt (if it has one) is `shunt_microohms`.
    pub fn new(shunt_microohms: u32) -> Self {
        Self {
            short: VecDeque::new(),
            long: VecDeque::new(),
            charging: false,
            shunt_microohms: shunt_microohms.max(1),
        }
    }

    /// Takes the latest readings, the bus voltage (mV) and the shunt voltage (µV, 0 when it
    /// couldn't be read), and returns the battery's level.
    pub fn update(&mut self, mv: u16, shunt_uv: i32, now: Instant) -> Level {
        while self.short.len() >= SHORT_COUNT {
            self.short.pop_front();
        }
        self.short.push_back((mv as usize, shunt_uv));
        let count = self.short.len();
        let bus = self.short.iter().map(|(v, _)| v).sum::<usize>() / count;
        let shunt = self.short.iter().map(|(_, uv)| *uv as i64).sum::<i64>() / count as i64;

        let mut voltage = bus;
        let mut current: Option<i32> = None;
        // what the battery would read with the readers idle, which is what the curve is for
        let mut rested = bus;
        if shunt.abs() >= SHUNT_DETECT_UV as i64 {
            // µV / µΩ is amps, so * 1000 is mA
            let ma = (shunt * 1000 / self.shunt_microohms as i64) as i32;
            voltage = (bus as i64 + shunt / 1000).max(0) as usize;
            current = Some(ma);
            // mA * mΩ is µV, so / 1000 is mV. A negative current means the shunt is wired
            // backwards, so it isn't trusted for this.
            if ma >= 0 {
                let sag = (ma - CURVE_MILLIAMPS) as i64 * BATTERY_MILLIOHMS as i64 / 1000;
                rested = (voltage as i64 + sag).max(0) as usize;
            } else {
                rested = voltage;
            }
        }

        let charging = voltage > CHARGING_MV;
        if charging != self.charging {
            // Readings from before the charger was plugged in or unplugged say nothing about now.
            self.charging = charging;
            self.long.clear();
        }
        if charging {
            return Level { percent: CHARGING_PERCENT, voltage, current };
        }
        // The short average is what goes in, so the first entry after unplugging isn't one stray reading.
        self.long.push_back((now, rested));
        while let Some((time, _)) = self.long.front() {
            if now.saturating_duration_since(*time) < LONG_WINDOW {
                break;
            }
            self.long.pop_front();
        }
        let average = self.long.iter().map(|(_, v)| v).sum::<usize>() / self.long.len();
        Level { percent: percent(average), voltage, current }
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
