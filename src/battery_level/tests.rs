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
    let mut level = Level { percent: 0, voltage: 0 };
    for _ in 0..count {
        *now += Duration::from_millis(300);
        level = e.update(mv, *now);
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
    assert_eq!(e.update(13015, Instant::now()), Level { percent: 50, voltage: 13015 });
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
    assert_eq!(level, Level { percent: CHARGING_PERCENT, voltage: 13900 });
    assert!(e.long.is_empty());
    // The threshold itself isn't charging.
    assert_eq!(feed(&mut e, &mut now, 13800, SHORT_COUNT).percent, 100);
    // Unplugged: the percentage comes only from readings since then.
    assert!(feed(&mut e, &mut now, 13900, SHORT_COUNT).percent == CHARGING_PERCENT);
    feed(&mut e, &mut now, 13500, SHORT_COUNT);
    assert!(e.long.iter().all(|(_, v)| *v <= CHARGING_MV));
}
