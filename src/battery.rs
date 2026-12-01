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

use crate::{battery_level::{Estimator, Level}, control::{Control, BATTERY_CRITICAL_PERCENT, BATTERY_LOW_PERCENT, socket::notifications::APINotification}, sqlite, notifier};

pub const BATT_SLEEP_MILLISEC: u64 = 300;

pub struct Checker {
    keepalive: Arc<Mutex<bool>>,
    control: Arc<Mutex<Control>>,
    notifier: notifier::Notifier,
    control_sockets: crate::control::client::ControlSockets,
    sqlite: Arc<Mutex<sqlite::SQLite>>,
    last_low: u64,
    last_crit: u64,
    estimator: Estimator,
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
            last_low: 0,
            last_crit: 0,
            estimator: Estimator::default(),
        }
    }

    pub fn run(&mut self) {
        println!("Starting battery checker thread.");
        if let Ok(device) = I2c::with_bus(1) {
            println!("I2C initialized.");
            if let Ok(mut ina) = SyncIna219::new(device, Address::from_byte(0x40).unwrap()) {
                println!("ina219 initiailized.");
                if let Ok(config) = ina.configuration() {
                    println!("Configuration pulled.");
                    if let Some(time) = config.conversion_time_us() {
                        println!("Conversion time gathered.");
                        let conversion_time = Duration::from_micros(time as u64);
                        thread::sleep(conversion_time);
                        println!("Getting measurement.");
                        if let Ok(Some(_)) = ina.next_measurement() {
                            if let Ok(voltage) = ina.bus_voltage() {
                                self.set_percentage(voltage.voltage_mv());
                            } else {
                                println!("Error checking voltage on startup.");
                            }
                        } else {
                            println!("Error checking for measurement on startup.");
                        }
                        
                        loop {
                            thread::sleep(conversion_time);
                            if let Ok(Some(_)) = ina.next_measurement() {
                                if let Ok(voltage) = ina.bus_voltage() {
                                    self.set_percentage(voltage.voltage_mv());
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
                    } else {
                        println!("Error getting conversion time for ina219 device.");
                    }
                } else {
                    println!("Error setting configuration for ina219 device.");
                }
            } else {
                println!("Error connecting to ina219 device.")
            }
        } else {
            println!("Error initializing i2c for ina219 device.")
        }
    }

    fn set_percentage(&mut self, voltage: u16) {
        let Level { percent: percentage, voltage: average_voltage } = self.estimator.update(voltage, Instant::now());
        let now = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(t) => { t.as_secs() }
            Err(_) => { 0 }
        };
        if now % 30 == 0 {
            eprintln!("{} {}% {}mV -- {}mV", now, percentage, average_voltage, voltage);
        }
        let mut batt = 0;
        if let Ok(mut control) = self.control.lock() {
            batt = control.battery;
            control.battery = percentage;
            control.battery_voltage = format!("{}", average_voltage);
        }
        if batt > BATTERY_LOW_PERCENT && percentage <= BATTERY_LOW_PERCENT && now > self.last_low + 60 {
            let date_time: DateTime<Local> = SystemTime::now().into();
            self.notifier.send_notification(notifier::Notification::BatteryLow, format!("{}", date_time.format("%Y/%m/%d %T")));
            self.send_notification(APINotification::BatteryLow);
            self.last_low = now;
        } else if batt > BATTERY_CRITICAL_PERCENT && percentage <= BATTERY_CRITICAL_PERCENT && now > self.last_crit + 60 {
            let date_time: DateTime<Local> = SystemTime::now().into();
            self.notifier.send_notification(notifier::Notification::BatteryCritical, format!("{}", date_time.format("%Y/%m/%d %T")));
            self.send_notification(APINotification::BatteryCritical);
            self.last_crit = now;
        }
    }

    fn send_notification(&self, notification: APINotification) {
        self.notifier.send_device_notification(notification, &self.control_sockets, &self.sqlite);
    }
}
