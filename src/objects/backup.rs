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

use std::{path::{Path, PathBuf}, fs::File, io::Read};

use serde::{Serialize, Deserialize};

use crate::{network::api, reader, sound_board::Voice};

pub const BACKUP_FILE_NAME: &str = "portal_backup.json";

/// Where the backup goes: next to the database. Before, it went in the folder portal
/// was started from, which is "/" for the installed service, where portal usually
/// can't write, so there was no backup to restore.
pub fn backup_path(database: &Path) -> PathBuf {
    database.with_file_name(BACKUP_FILE_NAME)
}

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
    /// Missing from backups written before these were added.
    #[serde(default)]
    pub screen_type: Option<String>,
    #[serde(default)]
    pub beep_ignore: Option<u16>,

    pub readers: Vec<reader::Reader>,
    pub api: Vec<api::Api>,
}

pub fn restore_backup(path: &Path) -> Result<Backup, &'static str> {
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
            // The same address rule as saving an API from the app: Chronokeep Remote
            // gets its own address, and others end in "/". Before, a backup's address
            // was saved as it was, so one without the "/" broke uploads.
            crate::control::socket::api_uri(a.kind(), a.uri()),
            a.enabled(),
            a.heartbeat(),
            String::from(a.device_name()),
        );
        if let Err(e) = sqlite.save_api(&new) {
            println!("error saving api {e}");
        }
    }
}

/// A backup of everything saved in `sqlite`: settings, readers and APIs.
pub fn from_database(sqlite: &mut crate::database::sqlite::SQLite) -> Result<Backup, crate::database::DBError> {
    use crate::database::Database;
    let control = crate::control::Control::new(sqlite)?;
    let readers = sqlite.get_readers()?;
    let api = sqlite.get_apis()?;
    Ok(Backup {
        name: control.name,
        read_window: control.read_window,
        chip_type: control.chip_type,
        play_sound: control.play_sound,
        volume: control.volume,
        voice: control.sound_board.get_voice(),
        auto_remote: control.auto_remote,
        upload_interval: control.upload_interval,
        ntfy_url: control.ntfy_url,
        ntfy_user: control.ntfy_user,
        ntfy_pass: control.ntfy_pass,
        ntfy_topic: control.ntfy_topic,
        enable_ntfy: control.enable_ntfy,
        screen_type: Some(control.screen_type),
        beep_ignore: Some(control.beep_ignore),
        readers,
        api,
    })
}

/// Saves the backup's settings to `sqlite`. A setting the backup doesn't have keeps
/// what's there.
pub fn restore_settings(sqlite: &mut crate::database::sqlite::SQLite, backup: &Backup) {
    use crate::{control, database::Database, objects::setting::Setting};
    let mut settings = vec![
        (control::SETTING_PORTAL_NAME, backup.name.clone()),
        (control::SETTING_READ_WINDOW, backup.read_window.to_string()),
        (control::SETTING_CHIP_TYPE, backup.chip_type.clone()),
        (control::SETTING_PLAY_SOUND, backup.play_sound.to_string()),
        (control::SETTING_VOLUME, backup.volume.to_string()),
        (control::SETTING_VOICE, String::from(backup.voice.as_str())),
        (control::SETTING_AUTO_REMOTE, backup.auto_remote.to_string()),
        (control::SETTING_UPLOAD_INTERVAL, backup.upload_interval.to_string()),
        (control::SETTING_NTFY_URL, backup.ntfy_url.clone()),
        (control::SETTING_NTFY_USER, backup.ntfy_user.clone()),
        (control::SETTING_NTFY_PASS, backup.ntfy_pass.clone()),
        (control::SETTING_NTFY_TOPIC, backup.ntfy_topic.clone()),
        (control::SETTING_ENABLE_NTFY, backup.enable_ntfy.to_string()),
    ];
    if let Some(screen_type) = &backup.screen_type {
        settings.push((control::SETTING_SCREEN_TYPE, screen_type.clone()));
    }
    if let Some(beep_ignore) = backup.beep_ignore {
        settings.push((control::SETTING_BEEP_IGNORE, beep_ignore.to_string()));
    }
    for (name, value) in settings {
        if let Err(e) = sqlite.set_setting(&Setting::new(String::from(name), value)) {
            println!("error saving setting {name}: {e}");
        }
    }
}

#[cfg(test)]
mod tests;

/// Saves the backup to `path`. Written to a temporary file that then takes its place: before,
/// the last backup was emptied first, so losing power while saving left nothing to restore.
pub fn save_backup(backup: &Backup, path: &Path) {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".new");
    let temporary = PathBuf::from(temporary);
    if let Err(e) = write_backup(backup, &temporary).and_then(|_| std::fs::rename(&temporary, path)) {
        println!("error writing backup {e}");
        _ = std::fs::remove_file(&temporary);
    }
}

fn write_backup(backup: &Backup, path: &Path) -> std::io::Result<()> {
    let file = File::create(path)?;
    serde_json::to_writer_pretty(&file, backup)?;
    file.sync_all()
}
