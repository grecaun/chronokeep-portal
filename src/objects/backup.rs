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

use std::{path::Path, fs::File, io::Read};

use serde::{Serialize, Deserialize};

use crate::{network::api, reader, sound_board::Voice};

pub const BACKUP_FILE_PATH: &str = "./portal_backup.json";

#[derive(Serialize,  Deserialize)]
#[serde(rename_all="camelCase")]
pub struct Backup {
    pub name: String,
    pub read_window: u8,
    pub chip_type: String,
    pub play_sound: bool,
    pub volume: f32,
    pub voice: Voice,
    pub auto_remote: bool,
    pub upload_interval: u64,
    pub ntfy_url: String,
    pub ntfy_user: String,
    pub ntfy_pass: String,
    pub ntfy_topic: String,
    pub enable_ntfy: bool,

    pub readers: Vec<reader::Reader>,
    pub api: Vec<api::Api>,
}

pub fn restore_backup() -> Result<Backup, &'static str> {
    let path = Path::new(BACKUP_FILE_PATH);
    let mut file = match File::open(&path) {
        Ok(file) => file,
        Err(e) => {
            println!("Nothing to restore. {e}");
            return Err("nothing to restore")
        }
    };
    let mut s = String::new();
    match file.read_to_string(&mut s) {
        Ok(_) => {
            // process the string
            let output: Backup = match serde_json::from_str(s.as_str()) {
                Ok(it) => it,
                Err(e) => {
                    println!("Error deserializing backup. {e}");
                    return Err("unable to deserialize backed up settings")
                }
            };
            Ok(output)
        }
        Err(e) => {
            println!("Error reading file. {e}");
            Err("error reading the file")
        }
    }
}

/// Saves the backup's readers and APIs to `sqlite`. Restore runs on a new database, so
/// each is added as new: the ids in the backup belong to the old database, and saving
/// with one of them updates a row that doesn't exist here, which saves nothing.
pub fn restore_readers_and_apis(sqlite: &mut crate::database::sqlite::SQLite, backup: &Backup) {
    use crate::database::Database;
    for r in &backup.readers {
        let mut reader = r.clone();
        reader.set_id(0);
        if let Err(e) = sqlite.save_reader(&reader) {
            println!("error saving reader {e}");
        }
    }
    for a in &backup.api {
        let new = api::Api::new(
            0,
            String::from(a.nickname()),
            String::from(a.kind()),
            String::from(a.token()),
            String::from(a.uri()),
            a.enabled(),
            a.heartbeat(),
            String::from(a.device_name()),
        );
        if let Err(e) = sqlite.save_api(&new) {
            println!("error saving api {e}");
        }
    }
}

#[cfg(test)]
mod tests;

pub fn save_backup(backup: &Backup, back_path: Option<&str>) {
    let mut path = Path::new(BACKUP_FILE_PATH);
    if let Some(b_path) = back_path {
        path = Path::new(b_path);
    }
    let file = match File::create(&path) {
        Ok(file) => file,
        Err(e) => {
            println!("error creating new file {e}");
            return
        }
    };
    match serde_json::to_writer_pretty(&file, backup) {
        Ok(_) => (),
        Err(e) => {
            println!("error writing backup {e}")
        }
    }
}
