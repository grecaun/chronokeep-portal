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

use std::{sync::{Arc, Condvar, Mutex, WaitTimeoutResult}, time::Duration};

use chrono::Utc;
use reqwest::header::{HeaderMap, AUTHORIZATION, CONTENT_TYPE};

use crate::{control::{Control, socket::notifications::APINotification}, network::api::Api, objects::notification::RemoteNotification, remote::{self, remote_util}};

#[derive(Clone, Debug)]
pub enum Notification {
    Start,
    Stop,
    BatteryLow,
    BatteryCritical,
    BatteryUnknown,
    HighTemp,
    MaxTemp,
    StartReading,
    StopReading,
    UnableToStartReading,
    Location,
    Shutdown,
}

/// Every Chronokeep Remote API saved on the portal that is turned on. Nothing is sent
/// to a turned off API.
pub fn remote_apis(sqlite: &Arc<Mutex<crate::database::sqlite::SQLite>>) -> Vec<Api> {
    use crate::database::Database;
    use crate::network::api;
    let Ok(sq) = sqlite.lock() else { return Vec::new() };
    match sq.get_apis() {
        Ok(apis) => apis.into_iter()
            .filter(|a| (a.kind() == api::API_TYPE_CHRONOKEEP_REMOTE || a.kind() == api::API_TYPE_CHRONOKEEP_REMOTE_SELF) && a.enabled())
            .collect(),
        Err(e) => {
            println!("Error trying to get apis: {e}");
            Vec::new()
        }
    }
}

#[derive(Clone)]
pub struct Notifier {
    keepalive: Arc<Mutex<bool>>,
    control: Arc<Mutex<Control>>,
    notifications: Arc<Mutex<Vec<(Notification, String, i8)>>>,
    api_notifications: Arc<Mutex<Vec<(Api, APINotification)>>>,
    waiter: Arc<(Mutex<bool>, Condvar)>,
}

impl Notifier {
    pub fn new(
        keepalive: Arc<Mutex<bool>>,
        control: Arc<Mutex<Control>>,
    ) -> Self {
        Self {
            keepalive,
            control,
            notifications: Arc::new(Mutex::new(vec!())),
            api_notifications: Arc::new(Mutex::new(vec!())),
            waiter: Arc::new((Mutex::new(true), Condvar::new())),
        }
    }

    pub fn send_notification(&self, note: Notification, time: String) {
        if let Ok(mut notifications) = self.notifications.lock() {
            notifications.push((note, time, 0));
        }
        let (lock, cvar) = &*self.waiter;
        let mut waiting = lock.lock().unwrap();
        *waiting = false;
        cvar.notify_one();
        drop(waiting);
    }

    /// Tells everyone about something on the portal itself, like a low battery or high
    /// temperature: every client connected to the control socket, and, while auto upload is
    /// on, every Chronokeep Remote API.
    pub fn send_device_notification(
        &self,
        notification: APINotification,
        control_sockets: &crate::control::client::ControlSockets,
        sqlite: &Arc<Mutex<crate::database::sqlite::SQLite>>,
    ) {
        let time = Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S").to_string();
        println!("notifying connected sockets");
        for (_, sock) in crate::control::client::connected(control_sockets) {
            _ = crate::control::socket::write_notification(&sock, &notification, &time);
        }
        self.send_remote_notification(notification, sqlite);
    }

    /// Sends a notification to every Chronokeep Remote API while auto upload is on.
    pub fn send_remote_notification(
        &self,
        notification: APINotification,
        sqlite: &Arc<Mutex<crate::database::sqlite::SQLite>>,
    ) {
        let auto_remote = self.control.lock().map(|c| c.auto_remote).unwrap_or(false);
        if !auto_remote {
            return;
        }
        for api in remote_apis(sqlite) {
            self.send_api_notification(&api, notification.clone());
        }
    }

    pub fn send_api_notification(&self, api: &Api, note: APINotification) {
        if let Ok(mut notifications) = self.api_notifications.lock() {
            notifications.push((api.clone(), note));
        }
        let (lock, cvar) = &*self.waiter;
        let mut waiting = lock.lock().unwrap();
        *waiting = false;
        cvar.notify_one();
        drop(waiting);
    }

    pub fn run(&mut self) {
        let http_client: reqwest::blocking::Client;
        match remote_util::http_client(Duration::from_secs(5)) {
            Ok(client) => {
                http_client = client;
            },
            Err(_) => {
                println!("Unable to get our http client. Cannot start notifier thread.");
                return;
            },
        }
        loop {
            if let Ok(keepalive) = self.keepalive.try_lock() {
                if *keepalive == false {
                    println!("Notifier thread stopping.");
                    break;
                }
            }
            let (lock, cvar) = &*self.waiter.clone();
            let mut waiting = lock.lock().unwrap();
            let mut result: WaitTimeoutResult;
            while *waiting {
                (waiting, result) = cvar.wait_timeout(waiting, Duration::from_secs(30)).unwrap();
                if result.timed_out() {
                    break;
                }
            }
            *waiting = true;
            drop(waiting);
            // Send NTFY notification.
            let mut work_list: Vec<(Notification, String, i8)> = vec!();
            if let Ok(mut notifications) = self.notifications.lock() {
                work_list.append(&mut *notifications);
            }
            for (note, time, retry) in work_list.iter() {
                let mut name = String::from("Chronokeep Portal");
                let mut url = String::from("");
                let mut topic = String::from("");
                let mut user = String::from("");
                let mut pass = String::from("");
                let mut enabled: bool = false;
                if let Ok(control) = self.control.lock() {
                    name = control.name.clone();
                    url = control.ntfy_url.clone();
                    topic = control.ntfy_topic.clone();
                    user = control.ntfy_user.clone();
                    pass = control.ntfy_pass.clone();
                    enabled = control.enable_ntfy;
                }
                let mut priority: u8 = 3;
                let tag: String;
                let message = match note {
                    Notification::Start => {
                        tag = String::from("green_circle");
                        format!("{time} - {name} has started.")
                    },
                    Notification::Stop => {
                        tag = String::from("red_square");
                        format!("{time} - {name} is shutting down.")
                    },
                    Notification::BatteryLow => {
                        tag = String::from("battery");
                        priority = 4;
                        format!("{time} - Battery is low on {name}.")
                    },
                    Notification::BatteryCritical => {
                        tag = String::from("battery");
                        priority = 5;
                        format!("{time} - Warning! Battery critical on {name}.")
                    },
                    Notification::BatteryUnknown => {
                        tag = String::from("battery");
                        format!("{time} - {name} is unable to detect the battery level.")
                    },
                    Notification::HighTemp => {
                        tag = String::from("thermometer");
                        priority = 4;
                        format!("{time} - {name} is running hot.")
                    },
                    Notification::MaxTemp => {
                        tag = String::from("thermometer");
                        priority = 5;
                        format!("{time} - Warning! {name} is too hot and may slow down or shut off.")
                    },
                    Notification::Location => {
                        tag = String::from("world_map");
                        format!("{time} - Location for {name} is...")
                    },
                    Notification::StartReading => { // used when Auto Start is set
                        tag = String::from("medal_sports");
                        format!("{time} - {name} has successfully connected to the reader.")
                    },
                    Notification::StopReading => {
                        tag = String::from("warning");
                        priority = 5;
                        format!("{time} - A reader on {name} has unexpectedly disconnected.")
                    },
                    Notification::UnableToStartReading => {
                        tag = String::from("warning");
                        priority = 5;
                        format!("{time} - Unable to connect to a reader on {name}.")
                    },
                    Notification::Shutdown => {
                        tag = String::from("stop_sign");
                        format!("{time} - {name} is shutting down.")
                    }
                };
                if enabled && !url.is_empty() && !topic.is_empty() && !user.is_empty() && !pass.is_empty() {
                    match http_client.post(format!("{}{}", url, topic))
                        .headers(construct_headers(priority, tag))
                        .basic_auth(user, Some(pass))
                        .body(message)
                        .send() {
                            Ok(resp) => {
                                match resp.status() {
                                    reqwest::StatusCode::OK | reqwest::StatusCode::NO_CONTENT => {}, // success
                                    other => {
                                        println!("Unknown status code trying to send notification: {other}");
                                    }
                                }
                            },
                            Err(e) => {
                                println!("Error sending notification: {e}");
                                if *retry < 5 {
                                    if let Ok(mut notifications) = self.notifications.lock() {
                                        notifications.push((note.clone(), time.clone(), *retry + 1));
                                    }
                                }
                            }
                        };
                }
            };
            // Send notifications to Chronokeep APIs
            let mut api_list: Vec<(Api, APINotification)> = vec!();
            if let Ok(mut notifications) = self.api_notifications.lock() {
                api_list.append(&mut notifications);
            }
            for (api, note) in api_list.iter() {
                let url = api.uri();
                let Some(headers) = construct_api_headers(api.token()) else {
                    println!("Unable to send a notification to {}: the API key has characters that can't be sent", api.nickname());
                    continue;
                };
                let _ = match http_client.post(format!("{url}notifications/save"))
                    .headers(headers)
                    .json(&remote::requests::SaveNotificationRequest {
                        notification: RemoteNotification {
                            kind: note.clone(),
                            when: Utc::now().naive_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string()
                        }
                    })
                    .send() {
                        Ok(response) => {
                            match response.status() {
                                reqwest::StatusCode::OK | reqwest::StatusCode::NO_CONTENT => {},
                                default => {
                                    println!("invalid status code returned: {default}")
                                },
                            }
                        },
                        Err(e) => {
                            println!("error trying to talk to api: {e}")
                        }
                    };
            }
        } // end loop
    }
}

fn construct_headers(priority: u8, tag: String) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("X-Priority", format!("{}", priority).parse().unwrap());
    headers.insert("X-Tags", tag.parse().unwrap());
    headers
}

/// Headers for a request to a Chronokeep Remote API, or None if the key has characters
/// a header can't hold (say, a pasted newline). Before, such a key panicked and took the
/// notifier thread down with it.
fn construct_api_headers(key: &str) -> Option<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, reqwest::header::HeaderValue::from_static("application/json"));
    headers.insert(AUTHORIZATION, format!("Bearer {key}").parse().ok()?);
    Some(headers)
}

#[cfg(test)]
mod tests;
