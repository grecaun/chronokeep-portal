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

use core::panic;
use std::env;
use std::sync::Arc;
use std::sync::Mutex;
use dotenv::dotenv;
use crate::database::sqlite;
use crate::database::Database;
use crate::objects::backup;
use crate::objects::backup::Backup;
use crate::objects::setting;

pub mod control;
pub mod defaults;
pub mod database;
pub mod network;
pub mod objects;
pub mod reader;
pub mod types;
pub mod util;
pub mod llrp;
pub mod remote;
pub mod processor;
pub mod sound_board;
pub mod screen;
pub mod buttons;
pub mod notifier;
pub mod web;
#[cfg(target_os = "linux")]
pub mod battery;
#[cfg(any(target_os = "linux", test))]
pub mod battery_level;
pub mod temperature;

fn main() {
    println!("Chronokeep Portal starting up...");
    if let Ok(_) = dotenv() {
        println!(".env file loaded successfully.")
    }
    let args: Vec<String> = env::args().collect();
    let mut quick = false;
    if args.len() > 1 && (args[1].eq_ignore_ascii_case("--quick") || args[1].eq_ignore_ascii_case("-q")) {
        quick = true;
    }
    let restore = sqlite::SQLite::already_exists() == false;
    let mut sqlite = sqlite::SQLite::new().unwrap();
    match sqlite.setup() {
        Ok(_) => println!("Database successfully setup."),
        Err(e) => {
            println!("Error setting up database: {e}");
            panic!()
        }
    }
    // Not being able to shrink the database (say, not enough free space for VACUUM's
    // temporary copy) shouldn't stop portal from starting.
    let compact_start = std::time::Instant::now();
    match sqlite.compact() {
        Ok(r) => {
            if r.removed_upload_records > 0 {
                println!("Removed {} upload records for reads or APIs that no longer exist.", r.removed_upload_records);
            }
            if r.vacuumed {
                println!("Compacted database from {} KB to {} KB in {:.1}s.", r.size_before / 1024, r.size_after / 1024, compact_start.elapsed().as_secs_f32());
            }
        },
        Err(e) => println!("Unable to compact database: {e}"),
    }
    if restore {
        match backup::restore_backup() {
            Ok(val) => {
                for reader in val.readers {
                    match sqlite.save_reader(&reader) {
                        Ok(_) => {},
                        Err(e) => {
                            println!("error saving reader {e}");
                        }
                    }
                }
                for a in val.api {
                    match sqlite.save_api(&a) {
                        Ok(_) => {},
                        Err(e) => {
                            println!("error saving api {e}");
                        }
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_PORTAL_NAME),
                    val.name
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving portal name {e}");
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_READ_WINDOW),
                    val.read_window.to_string()
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving read window {e}");
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_CHIP_TYPE),
                    val.chip_type
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving chip type {e}");
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_PLAY_SOUND),
                    val.play_sound.to_string()
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving chip type {e}");
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_VOLUME),
                    val.volume.to_string()
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving chip type {e}");
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_VOICE),
                    String::from(val.voice.as_str())
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving chip type {e}");
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_AUTO_REMOTE),
                    val.auto_remote.to_string()
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving chip type {e}");
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_UPLOAD_INTERVAL),
                    val.upload_interval.to_string()
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving chip type {e}");
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_NTFY_URL),
                    val.ntfy_url
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving ntfy url {e}");
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_NTFY_USER),
                    val.ntfy_user
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving ntfy user {e}");
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_NTFY_PASS),
                    val.ntfy_pass
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving ntfy pass {e}");
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_NTFY_TOPIC),
                    val.ntfy_topic
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving ntfy topic {e}");
                    }
                }
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(control::SETTING_ENABLE_NTFY),
                    val.enable_ntfy.to_string()
                )) {
                    Ok(_) => {},
                    Err(e) => {
                        println!("error saving enable ntfy {e}");
                    }
                }
            },
            Err(_) => (),
        };
    }
    let control = Arc::new(Mutex::new(control::Control::new(&mut sqlite).unwrap()));
    let sqlite = Arc::new(Mutex::new(sqlite));
    println!("Control values retrieved from database.");
    if let Ok(control) = control.lock() {
        println!("Portal is named '{}'.", control.name);
        println!("Portal version is '{}'", env!("CARGO_PKG_VERSION"));
        println!("Play sound value set to {}.", control.play_sound);
    }
    else {
        println!("Unable to get control mutex for some reason.");
    }
    let keepalive: Arc<Mutex<bool>> = Arc::new(Mutex::new(true));
    // Returns once every thread has stopped and all reads are saved.
    control::socket::control_loop(sqlite.clone(), &control, keepalive.clone(), quick);
    let exit_action = control.lock().map(|c| c.exit_action).unwrap_or_default();
    if let Ok(mut sq) = sqlite.lock() {
        let control: control::Control = control::Control::new(&mut sq).unwrap();
        let readers = sq.get_readers().unwrap();
        let api = sq.get_apis().unwrap();
        let backup = Backup{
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
            readers,
            api
        };
        backup::save_backup(&backup, None);
    }
    println!("Goodbye!");
    // The only place the shutdown sound plays, and it plays at most once.
    if let Ok(control) = control.lock() {
        if control.play_sound {
            control.sound_board.play_shutdown(control.volume);
        }
    };
    // Shut down, restart or update now that everything is saved.
    control::exit::run(exit_action);
}
