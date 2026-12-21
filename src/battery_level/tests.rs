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

/// Feeds `count` readings, one every 300 ms, and returns the last level.
fn feed(e: &mut Estimator, now: &mut Instant, mv: u16, count: usize) -> Level {
    feed_shunt(e, now, mv, 0, count)
}

/// The same, with the shunt reading `shunt_uv`.
fn feed_shunt(e: &mut Estimator, now: &mut Instant, mv: u16, shunt_uv: i32, count: usize) -> Level {
    let mut level = Level { percent: 0, voltage: 0, current: None };
    for _ in 0..count {
        *now += Duration::from_millis(300);
        level = e.update(mv, shunt_uv, *now);
    }
    level
}

#[test]
fn curve_points_are_exact_and_the_ends_clamp() {
    for (mv, pct) in CURVE {
        assert_eq!(percent(mv) as usize, pct, "{mv} mV");
    }
    assert_eq!(percent(0), 0);
    assert_eq!(percent(9499), 0);
    assert_eq!(percent(13800), 100);
    assert_eq!(percent(usize::MAX), 100);
    assert_eq!(percent(13005), 45); // halfway between 40% and 50%
}

#[test]
fn never_falls_as_voltage_rises() {
    for mv in 8000..14500 {
        assert!(percent(mv) <= percent(mv + 1), "{mv} mV");
    }
}

#[test]
fn first_reading_gives_a_level() {
    let mut e = Estimator::default();
    assert_eq!(e.update(13015, 0, Instant::now()), Level { percent: 50, voltage: 13015, current: None });
}

#[test]
fn a_dip_moves_the_voltage_but_hardly_the_percentage() {
    let (mut e, mut now) = (Estimator::default(), Instant::now());
    assert_eq!(feed(&mut e, &mut now, 13050, 1000).percent, 60);
    let level = feed(&mut e, &mut now, 13000, SHORT_COUNT);
    assert_eq!(level.voltage, 13000);
    assert!(level.percent >= 58, "{level:?}");
}

#[test]
fn old_readings_leave_after_the_window() {
    let (mut e, mut now) = (Estimator::default(), Instant::now());
    feed(&mut e, &mut now, 13175, 1000);
    // 5 minutes of readings plus the short average catching up
    assert_eq!(feed(&mut e, &mut now, 12945, 1000 + SHORT_COUNT).percent, 30);
    assert!(e.long.len() <= 1000);
}

#[test]
fn charging_shows_right_away_and_clears_the_history() {
    let (mut e, mut now) = (Estimator::default(), Instant::now());
    feed(&mut e, &mut now, 12825, 1000);
    let level = feed(&mut e, &mut now, 13900, SHORT_COUNT);
    assert_eq!(level, Level { percent: CHARGING_PERCENT, voltage: 13900, current: None });
    assert!(e.long.is_empty());
    // The threshold itself isn't charging.
    assert_eq!(feed(&mut e, &mut now, 13800, SHORT_COUNT).percent, 100);
    // Unplugged: the percentage comes only from readings since then.
    assert!(feed(&mut e, &mut now, 13900, SHORT_COUNT).percent == CHARGING_PERCENT);
    feed(&mut e, &mut now, 13500, SHORT_COUNT);
    assert!(e.long.iter().all(|(_, v)| *v <= CHARGING_MV));
}

#[test]
fn no_shunt_means_no_current() {
    // tied VIN+ and VIN- read within the sensor's offset
    let (mut e, mut now) = (Estimator::default(), Instant::now());
    for uv in [0, 90, -100, 999, -999] {
        let level = feed_shunt(&mut e, &mut now, 13050, uv, SHORT_COUNT);
        assert_eq!(level.current, None, "{uv} uV");
        assert_eq!(level.voltage, 13050, "{uv} uV");
    }
}

#[test]
fn a_shunt_gives_the_current_and_the_battery_voltage() {
    // 3.75 mOhm: 14,250 uV is 3.8 A, and the shunt's 14 mV drop goes back on
    let (mut e, mut now) = (Estimator::new(3750), Instant::now());
    let level = feed_shunt(&mut e, &mut now, 12866, 14250, SHORT_COUNT);
    assert_eq!(level.current, Some(3800));
    assert_eq!(level.voltage, 12880);
}

#[test]
fn reading_doesnt_pull_the_percentage_down() {
    // idle (2 A, what the curve was measured at) reads the curve as it is
    let (mut idle, mut now) = (Estimator::new(3750), Instant::now());
    let at_rest = feed_shunt(&mut idle, &mut now, 13043, 7500, 1000);
    assert_eq!(at_rest.voltage, 13050);
    assert_eq!(at_rest.percent, 60);
    // reading at 3.8 A sags the same battery by 1.8 A * 100 mOhm = 180 mV, and the shunt drops 14 mV
    let (mut reading, mut later) = (Estimator::new(3750), Instant::now());
    let loaded = feed_shunt(&mut reading, &mut later, 13050 - 180 - 14, 14250, 1000);
    assert_eq!(loaded.voltage, 12870);
    assert_eq!(loaded.percent, 60);
    // without the correction that voltage would read about 23%
    assert!(percent(12870) < 25);
}

#[test]
fn a_backwards_shunt_still_reports_but_isnt_trusted() {
    let (mut e, mut now) = (Estimator::new(3750), Instant::now());
    let level = feed_shunt(&mut e, &mut now, 13015, -7500, 1000);
    assert_eq!(level.current, Some(-2000));
    // the voltage still has the shunt's drop corrected (it's lower, wired this way round)
    assert_eq!(level.voltage, 13008);
    assert_eq!(level.percent, percent(13008));
}

#[test]
fn shunt_resistance_from_the_environment() {
    assert_eq!(shunt_microohms(None), DEFAULT_SHUNT_MICROOHMS);
    assert_eq!(shunt_microohms(Some(String::from("10000"))), 10000);
    assert_eq!(shunt_microohms(Some(String::from(" 2500 "))), 2500);
    assert_eq!(shunt_microohms(Some(String::from("0"))), DEFAULT_SHUNT_MICROOHMS);
    assert_eq!(shunt_microohms(Some(String::from("3.75"))), DEFAULT_SHUNT_MICROOHMS);
}

/// The warnings sent as the battery goes through `levels`.
fn alerts_for(levels: &[u8]) -> Vec<(u8, Alert)> {
    let mut a = Alerts::default();
    levels.iter().filter_map(|&p| a.update(p).map(|al| (p, al))).collect()
}

#[test]
fn starting_on_a_low_battery_warns() {
    // Before, the level had to cross the threshold from above, and it starts at 0.
    assert_eq!(alerts_for(&[25, 25, 24]), [(25, Alert::Low)]);
    assert_eq!(alerts_for(&[10, 10]), [(10, Alert::Critical)]);
}

#[test]
fn draining_warns_low_then_critical_once_each() {
    assert_eq!(alerts_for(&[80, 31, 30, 29, 20, 16, 15, 14, 5]), [(30, Alert::Low), (15, Alert::Critical)]);
}

#[test]
fn a_drop_past_both_thresholds_says_critical() {
    assert_eq!(alerts_for(&[40, 12, 11]), [(12, Alert::Critical)]);
}

#[test]
fn hovering_around_a_threshold_warns_once() {
    assert_eq!(alerts_for(&[31, 30, 31, 30, 33, 30]), [(30, Alert::Low)]);
    assert_eq!(alerts_for(&[16, 15, 16, 15, 19, 15]), [(16, Alert::Low), (15, Alert::Critical)]);
}

#[test]
fn warns_again_after_recovering_or_charging() {
    // Recovered well above low: both warn again.
    assert_eq!(alerts_for(&[30, 36, 30]), [(30, Alert::Low), (30, Alert::Low)]);
    // Back above critical but still low: only critical again.
    assert_eq!(alerts_for(&[15, 21, 15]), [(15, Alert::Critical), (15, Alert::Critical)]);
    // Charging, then unplugged while still low.
    assert_eq!(alerts_for(&[25, CHARGING_PERCENT, 25]), [(25, Alert::Low), (25, Alert::Low)]);
}

#[test]
fn a_sensor_that_is_not_ready_is_tried_again() {
    let keepalive = Arc::new(Mutex::new(true));
    let wait = Duration::from_millis(1);
    assert_eq!(keep_trying(5, wait, &keepalive, |attempt| (attempt == 3).then_some(attempt)), Some(3));
    // One that's never there is given up on.
    let mut tries = 0;
    assert_eq!(keep_trying(5, wait, &keepalive, |_| { tries += 1; None::<u32> }), None);
    assert_eq!(tries, 5);
    // Portal stopping ends it.
    let mut tries = 0;
    assert_eq!(keep_trying(5, wait, &keepalive, |attempt| {
        tries += 1;
        *keepalive.lock().unwrap() = attempt < 2;
        None::<u32>
    }), None);
    assert_eq!(tries, 2);
}
