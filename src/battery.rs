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

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use ina219::address::Address;
use ina219::SyncIna219;
use rppal::i2c::I2c;
use chrono::{DateTime, Local};

use crate::{battery_level::{keep_trying, shunt_microohms, Alert, Alerts, Estimator, Level}, control::{Control, socket::notifications::APINotification}, sqlite, notifier};

pub const BATT_SLEEP_MILLISEC: u64 = 300;
/// How many times, and how far apart, to try to connect to the battery sensor.
const CONNECT_ATTEMPTS: u32 = 60;
const CONNECT_WAIT: Duration = Duration::from_secs(1);

pub struct Checker {
    keepalive: Arc<Mutex<bool>>,
    control: Arc<Mutex<Control>>,
    notifier: notifier::Notifier,
    control_sockets: crate::control::client::ControlSockets,
    sqlite: Arc<Mutex<sqlite::SQLite>>,
    estimator: Estimator,
    alerts: Alerts,
}

impl Checker {
    pub fn new(
        keepalive: Arc<Mutex<bool>>,
        control: Arc<Mutex<Control>>,
        notifier: notifier::Notifier,
        control_sockets: crate::control::client::ControlSockets,
        sqlite: Arc<Mutex<sqlite::SQLite>>,
    ) -> Self {
        Self {
            keepalive,
            control,
            notifier,
            control_sockets,
            sqlite,
            estimator: Estimator::new(shunt_microohms(std::env::var("PORTAL_SHUNT_MICROOHMS").ok())),
            alerts: Alerts::default(),
        }
    }

    pub fn run(&mut self) {
        println!("Starting battery checker thread.");
        // Tried for a while, as the i2c bus may not be ready this soon after the computer
        // starts. Before, it was only tried once, so a sensor that wasn't ready meant no
        // battery level or battery warnings until portal was started again.
        let keepalive = self.keepalive.clone();
        let sensor = keep_trying(CONNECT_ATTEMPTS, CONNECT_WAIT, &keepalive, |attempt| {
            let result = I2c::with_bus(1)
                .map_err(|e| format!("error initializing i2c: {e}"))
                .and_then(|device| SyncIna219::new(device, Address::from_byte(0x40).unwrap())
                    .map_err(|_| String::from("error connecting to the device")))
                .and_then(|mut ina| match ina.configuration().map(|c| c.conversion_time_us()) {
                    Ok(Some(time)) => Ok((ina, Duration::from_micros(time as u64))),
                    Ok(None) => Err(String::from("the device isn't measuring")),
                    Err(_) => Err(String::from("error getting its configuration")),
                });
            match result {
                Ok(sensor) => Some(sensor),
                Err(e) => {
                    // Once, so a portal without a sensor doesn't fill the log.
                    if attempt == 1 {
                        println!("Unable to use the ina219 battery sensor, trying again: {e}");
                    }
                    None
                }
            }
        });
        let Some((mut ina, conversion_time)) = sensor else {
            println!("No battery sensor, not watching the battery.");
            return;
        };
        println!("ina219 initialized.");
        loop {
            thread::sleep(conversion_time);
            if let Ok(Some(_)) = ina.next_measurement() {
                if let Ok(voltage) = ina.bus_voltage() {
                    // portals without a current shunt have VIN+ and VIN- tied together, so this reads about 0
                    let shunt_uv: i32 = match ina.shunt_voltage() {
                        Ok(shunt) => shunt.shunt_voltage_uv(),
                        Err(_) => 0,
                    };
                    self.set_percentage(voltage.voltage_mv(), shunt_uv);
                } else {
                    println!("Error checking voltage.");
                }
            }
            thread::sleep(Duration::from_millis(BATT_SLEEP_MILLISEC));
            if let Ok(keepalive) = self.keepalive.lock() {
                if *keepalive == false {
                    break;
                }
            }
        }
    }

    fn set_percentage(&mut self, voltage: u16, shunt_uv: i32) {
        let Level { percent: percentage, voltage: average_voltage, current } = self.estimator.update(voltage, shunt_uv, Instant::now());
        let now = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(t) => { t.as_secs() }
            Err(_) => { 0 }
        };
        if now % 30 == 0 {
            match current {
                Some(ma) => eprintln!("{} {}% {}mV -- {}mV {}mA {}uV", now, percentage, average_voltage, voltage, ma, shunt_uv),
                None => eprintln!("{} {}% {}mV -- {}mV", now, percentage, average_voltage, voltage),
            }
        }
        if let Ok(mut control) = self.control.lock() {
            control.battery = percentage;
            control.battery_voltage = format!("{}", average_voltage);
            control.battery_current = current;
        }
        let date_time: DateTime<Local> = SystemTime::now().into();
        let time = format!("{}", date_time.format("%Y/%m/%d %T"));
        match self.alerts.update(percentage) {
            Some(Alert::Low) => {
                self.notifier.send_notification(notifier::Notification::BatteryLow, time);
                self.send_notification(APINotification::BatteryLow);
            },
            Some(Alert::Critical) => {
                self.notifier.send_notification(notifier::Notification::BatteryCritical, time);
                self.send_notification(APINotification::BatteryCritical);
            },
            None => {},
        }
    }

    fn send_notification(&self, notification: APINotification) {
        self.notifier.send_device_notification(notification, &self.control_sockets, &self.sqlite);
    }
}
