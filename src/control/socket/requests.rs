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

use serde::Deserialize;

use crate::{control::SETTING_NTFY_PASS, network::api, objects::setting::Setting};

use super::notifications;

#[derive(Deserialize, Debug)]
#[serde(tag="command", rename_all="snake_case")]
pub enum Request {
    Unknown,
    // Api related requests
    ApiSave {
        id: i64,
        name: String,
        kind: String,
        uri: String,
        token: String,
        enabled: Option<bool>,
        heartbeat: Option<bool>,
        device_name: Option<String>,
    },
    ApiSaveAll{
        list: Vec<api::Api>,
    },
    ApiList,
    ApiRemoteAutoUpload {
        query: AutoUploadQuery,
    },
    // Uploads stored reads to every enabled remote API. With no fields it sends
    // every read; start/end (read time, Unix seconds) and reader limit what's sent.
    ApiRemoteManualUpload {
        start_seconds: Option<i64>,
        end_seconds: Option<i64>,
        reader_name: Option<String>,
    },
    ApiRemove {
        id: i64,
    },
    // Connection or program related requests
    Connect {
        reads: bool,
    },
    Disconnect,
    KeepaliveAck,
    Quit,
    Shutdown,
    Restart,
    // Reader related requests
    ReaderAdd {
        id: i64,
        name: String,
        kind: String,
        ip_address: String,
        port: u16,
        auto_connect: bool,
    },
    ReaderConnect {
        id: i64,
    },
    ReaderDisconnect {
        id: i64,
    },
    ReaderList,
    ReaderRemove {
        id: i64,
    },
    ReaderStart {
        id: i64,
    },
    ReaderStop {
        id: i64,
    },
    ReaderStartAll,
    ReaderStopAll,
    ReaderGetAll,
    // Reads related requests
    ReadsDeleteAll,
    ReadsDelete {
        start_seconds: i64,
        end_seconds: i64,
    },
    ReadsGetAll,
    ReadsGet {
        start_seconds: i64,
        end_seconds: i64,
    },
    // Settings related requests
    SettingsSet {
        settings: Vec<Setting>
    },
    SettingsGet,
    SettingsGetAll,
    // Subscription request to subscribe to new reads/sightings.
    Subscribe {
        reads: bool,
    },
    // Time related requests
    TimeGet,
    TimeSet {
        time: String,
    },
    // Request to update the software.
    Update,
    SetNoficiation {
        kind: notifications::APINotification,
    },
}

#[derive(Deserialize, Debug)]
#[serde(rename_all="snake_case")]
pub enum AutoUploadQuery {
    Stop,
    Start,
    Status,
}

/// A message from a client as it goes in the log, without API keys or the ntfy password.
/// Before, every key saved was written to the log files as it was.
pub fn for_log(message: &str) -> String {
    let message = message.trim();
    match serde_json::from_str::<serde_json::Value>(message) {
        Ok(mut value) => {
            hide_secrets(&mut value);
            value.to_string()
        },
        // Can't tell which part of it is the secret.
        Err(_) if message.contains("token") || message.contains(SETTING_NTFY_PASS) => format!("(unreadable, {} bytes)", message.len()),
        Err(_) => format!("{message:?}"),
    }
}

fn hide_secrets(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            let password = map.get("name").and_then(|n| n.as_str()) == Some(SETTING_NTFY_PASS);
            for (key, v) in map.iter_mut() {
                if key == "token" || (password && key == "value") {
                    *v = serde_json::Value::from("(hidden)");
                } else {
                    hide_secrets(v);
                }
            }
        },
        serde_json::Value::Array(list) => list.iter_mut().for_each(hide_secrets),
        _ => {},
    }
}

#[cfg(test)]
mod tests;
