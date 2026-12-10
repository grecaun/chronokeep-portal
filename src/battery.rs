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

use crate::{battery_level::{Alert, Alerts, Estimator, Level}, control::{Control, socket::notifications::APINotification}, sqlite, notifier};

pub const BATT_SLEEP_MILLISEC: u64 = 300;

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
            estimator: Estimator::default(),
            alerts: Alerts::default(),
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
        if let Ok(mut control) = self.control.lock() {
            control.battery = percentage;
            control.battery_voltage = format!("{}", average_voltage);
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
