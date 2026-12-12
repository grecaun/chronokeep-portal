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

use std::{sync::{atomic::{AtomicBool, Ordering}, Arc, Condvar, Mutex, WaitTimeoutResult}, time::Duration};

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

/// A notification waiting to be sent to a Remote API.
struct ApiNote {
    api: Api,
    note: APINotification,
    /// To check the API is still turned on when its turn comes.
    sqlite: Arc<Mutex<crate::database::sqlite::SQLite>>,
    /// When it happened, which can be well before it's sent.
    when: String,
    /// Times it's been tried again.
    retry: i8,
}

/// Times a notification that couldn't be sent is tried again.
const MAX_RETRIES: i8 = 5;

#[derive(Clone)]
pub struct Notifier {
    keepalive: Arc<Mutex<bool>>,
    control: Arc<Mutex<Control>>,
    notifications: Arc<Mutex<Vec<(Notification, String, i8)>>>,
    api_notifications: Arc<Mutex<Vec<ApiNote>>>,
    waiter: Arc<(Mutex<bool>, Condvar)>,
    /// Set by stop(): send what's queued, then finish.
    stopped: Arc<AtomicBool>,
}

/// If portal is stopping but stop() is never called, the notifier finishes after this
/// many passes, so it can't hold up the stop forever.
const PASSES_AFTER_KEEPALIVE: usize = 2;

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
            stopped: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Sends everything already queued, then stops the notifier thread. Before, the
    /// thread stopped as soon as portal began stopping, so notifications queued while it
    /// was busy (like "shutting down" right after "battery critical") were never sent.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let (lock, cvar) = &*self.waiter;
        if let Ok(mut waiting) = lock.lock() {
            *waiting = false;
        }
        cvar.notify_one();
    }

    pub fn send_notification(&self, note: Notification, time: String) {
        if let Ok(mut notifications) = self.notifications.lock() {
            notifications.push((note, time, 0));
        }
        let (lock, cvar) = &*self.waiter;
        let mut waiting = lock.lock().unwrap_or_else(|e| e.into_inner());
        *waiting = false;
        cvar.notify_one();
        drop(waiting);
    }

    /// How many notifications are waiting to be sent.
    #[cfg(test)]
    pub fn queued(&self) -> usize {
        self.notifications.lock().unwrap().len()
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
            self.send_api_notification(&api, notification.clone(), sqlite);
        }
    }

    pub fn send_api_notification(&self, api: &Api, note: APINotification, sqlite: &Arc<Mutex<crate::database::sqlite::SQLite>>) {
        if let Ok(mut notifications) = self.api_notifications.lock() {
            notifications.push(ApiNote {
                api: api.clone(),
                note,
                sqlite: sqlite.clone(),
                when: Utc::now().naive_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
                retry: 0,
            });
        }
        let (lock, cvar) = &*self.waiter;
        let mut waiting = lock.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut passes_after_keepalive = 0;
        loop {
            let stopping = self.stopped.load(Ordering::SeqCst);
            if stopping {
                println!("Notifier sending what's left, then stopping.");
            } else {
                let (lock, cvar) = &*self.waiter.clone();
                let mut waiting = lock.lock().unwrap_or_else(|e| e.into_inner());
                let mut result: WaitTimeoutResult;
                while *waiting && !self.stopped.load(Ordering::SeqCst) {
                    (waiting, result) = match cvar.wait_timeout(waiting, Duration::from_secs(30)) {
                        Ok(r) => r,
                        Err(e) => e.into_inner(),
                    };
                    if result.timed_out() {
                        break;
                    }
                }
                *waiting = true;
                drop(waiting);
            }
            self.send_queued(&http_client, stopping);
            if stopping {
                break;
            }
            if self.keepalive.lock().map(|ka| !*ka).unwrap_or(true) {
                passes_after_keepalive += 1;
                if passes_after_keepalive > PASSES_AFTER_KEEPALIVE {
                    println!("Notifier thread stopping.");
                    break;
                }
            }
        } // end loop
    }

    /// Sends every queued notification once. While `stopping`, one that fails isn't
    /// queued again.
    fn send_queued(&self, http_client: &reqwest::blocking::Client, stopping: bool) {
        {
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
                if enabled && !url.is_empty() && !topic.is_empty() {
                    let mut request = http_client.post(ntfy_address(&url, &topic))
                        .headers(construct_headers(priority, tag))
                        .body(message);
                    // Log in only when a username is set. Before, nothing was sent without
                    // both a username and password, so a topic open to anyone (as ntfy.sh
                    // allows) never got any notifications.
                    if !user.is_empty() {
                        request = request.basic_auth(user, Some(pass));
                    }
                    match request.send() {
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
                                if *retry < MAX_RETRIES && !stopping {
                                    if let Ok(mut notifications) = self.notifications.lock() {
                                        notifications.push((note.clone(), time.clone(), *retry + 1));
                                    }
                                }
                            }
                        };
                }
            };
            // Send notifications to Chronokeep APIs
            let mut api_list: Vec<ApiNote> = vec!();
            if let Ok(mut notifications) = self.api_notifications.lock() {
                api_list.append(&mut notifications);
            }
            for queued in api_list {
                let ApiNote { api, note, sqlite, when, retry } = &queued;
                // It may have been turned off, changed or removed while this waited its turn
                // behind slow requests. Nothing is sent to a turned off API.
                if !remote_util::still_wanted(sqlite, api) {
                    continue;
                }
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
                            when: when.clone()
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
                            println!("error trying to talk to api: {e}");
                            // Tried again, as for ntfy. Before, a battery or temperature warning
                            // was lost if the network was down for a moment, since each is only
                            // sent once.
                            if *retry < MAX_RETRIES && !stopping {
                                let again = ApiNote { retry: retry + 1, ..queued };
                                if let Ok(mut notifications) = self.api_notifications.lock() {
                                    notifications.push(again);
                                }
                            }
                        }
                    };
            }
        }
    }
}

/// Where to post a notification for `topic` on the ntfy server at `url`. Saving the
/// address from the app adds the "/" between them, but one from a restored backup or
/// an older portal might not have it, and the address and topic then ran together
/// ("https://ntfy.shfinish"), so no notification arrived.
pub(crate) fn ntfy_address(url: &str, topic: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let topic = topic.trim().trim_start_matches('/');
    format!("{url}/{topic}")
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
    headers.insert(AUTHORIZATION, format!("Bearer {}", key.trim()).parse().ok()?);
    Some(headers)
}

#[cfg(test)]
mod tests;
