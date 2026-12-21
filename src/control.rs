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

use crate::{database::{self, sqlite, DBError, Database}, defaults, objects::setting, sound_board::{SoundBoard, Voice}};

pub mod socket;
pub mod client;
pub mod zero_conf;
pub mod sound;
pub mod exit;

/// BATTERY_LOW is sent when the battery drops to this percentage.
pub const BATTERY_LOW_PERCENT: u8 = 30;
/// BATTERY_CRITICAL is sent when the battery drops to this percentage.
pub const BATTERY_CRITICAL_PERCENT: u8 = 15;
/// Battery percentages above this mean the portal is charging (see battery.rs).
pub const BATTERY_CHARGING_PERCENT: u8 = 110;

pub const SETTING_PORTAL_NAME: &str = "SETTING_PORTAL_NAME";
pub const SETTING_CHIP_TYPE: &str = "SETTING_CHIP_TYPE";
pub const SETTING_READ_WINDOW: &str = "SETTING_READ_WINDOW";
pub const SETTING_PLAY_SOUND: &str = "SETTING_PLAY_SOUND";
pub const SETTING_VOLUME: &str = "SETTING_VOLUME";
pub const SETTING_VOICE: &str = "SETTING_VOICE";
pub const SETTING_AUTO_REMOTE: &str = "SETTING_AUTO_REMOTE";
pub const SETTING_UPLOAD_INTERVAL: &str = "SETTING_UPLOAD_INTERVAL";
pub const SETTING_NTFY_URL: &str = "SETTING_NTFY_URL";
pub const SETTING_NTFY_USER: &str = "SETTING_NTFY_USER";
pub const SETTING_NTFY_PASS: &str = "SETTING_NTFY_PASS";
pub const SETTING_NTFY_TOPIC: &str = "SETTING_NTFY_TOPIC";
pub const SETTING_ENABLE_NTFY: &str = "SETTING_ENABLE_NTFY";
pub const SETTING_SCREEN_TYPE: &str = "SETTING_SCREEN_TYPE";
pub const SETTING_BEEP_IGNORE: &str = "SETTING_BEEP_IGNORE";

/// Reads a beep interval (seconds). Values outside 0 to MAX_BEEP_IGNORE snap to
/// the nearest end of the range; anything that isn't a number uses the default.
pub fn clamp_beep_ignore(value: &str) -> u16 {
    clamp_number(value, 0.0, defaults::MAX_BEEP_IGNORE as f64).map(|v| v as u16).unwrap_or(defaults::DEFAULT_BEEP_IGNORE)
}

/// Rounds a stored number and snaps it into `min..=max`. None if it isn't a number.
/// Settings come from the database, which any control program can write to, so
/// reading them back must never fail.
fn clamp_number(value: &str, min: f64, max: f64) -> Option<f64> {
    match value.trim().parse::<f64>() {
        Ok(v) if v.is_finite() => Some(v.round().clamp(min, max)),
        _ => None,
    }
}

/// Read window in tenths of a second.
fn parse_read_window(value: &str) -> u8 {
    clamp_number(value, 0.0, u8::MAX as f64).map(|v| v as u8).unwrap_or(defaults::DEFAULT_READ_WINDOW)
}

/// Upload interval in seconds.
fn parse_upload_interval(value: &str) -> u64 {
    clamp_number(value, 0.0, u32::MAX as f64).map(|v| v as u64).unwrap_or(defaults::DEFAULT_UPLOAD_INTERVAL)
}

/// Volume from 0.0 to 1.0 (not rounded).
fn parse_volume(value: &str) -> f32 {
    match value.trim().parse::<f32>() {
        Ok(v) if v.is_finite() => v.clamp(0.0, 1.0),
        _ => defaults::DEFAULT_VOLUME,
    }
}

pub struct Control {
    pub name: String,
    pub read_window: u8,
    pub chip_type: String,
    pub play_sound: bool,
    pub volume: f32,
    pub sound_board: SoundBoard,
    pub auto_remote: bool,
    pub upload_interval: u64,
    pub ntfy_url: String,
    pub ntfy_user: String,
    pub ntfy_pass: String,
    pub ntfy_topic: String,
    pub enable_ntfy: bool,
    pub battery: u8,
    pub battery_voltage: String,
    /// The current drawn from the battery in mA, or None without a current shunt (not saved to the database).
    pub battery_current: Option<i32>,
    /// The CPU temperature in °C, or None when it can't be read (see temperature.rs).
    pub temperature: Option<f32>,
    pub screen_type: String,
    pub beep_ignore: u16,
    /// What to do once the program has stopped (not saved to the database).
    pub exit_action: exit::ExitAction,
}

impl Control {
    /// Records what to do after the program stops. The first shutdown, restart
    /// or update request wins; a later request (or a plain quit) doesn't replace it.
    pub fn request_exit(&mut self, action: exit::ExitAction) {
        if self.exit_action == exit::ExitAction::Quit {
            self.exit_action = action;
        }
    }

    pub fn update(&mut self, new_control: Control) -> Result<(), ()> {
        if self.name != new_control.name {
            self.name = new_control.name
        }
        if self.read_window != new_control.read_window {
            self.read_window = new_control.read_window
        }
        if self.chip_type != new_control.chip_type {
            self.chip_type = new_control.chip_type
        }
        if self.play_sound != new_control.play_sound {
            self.play_sound = new_control.play_sound
        }
        if self.volume != new_control.volume {
            self.volume = new_control.volume
        }
        if self.auto_remote != new_control.auto_remote {
            self.auto_remote = new_control.auto_remote
        }
        if self.upload_interval != new_control.upload_interval {
            self.upload_interval = new_control.upload_interval   
        }
        if self.ntfy_url != new_control.ntfy_url {
            self.ntfy_url = new_control.ntfy_url   
        }
        if self.ntfy_user != new_control.ntfy_user {
            self.ntfy_user = new_control.ntfy_user   
        }
        if self.ntfy_pass != new_control.ntfy_pass {
            self.ntfy_pass = new_control.ntfy_pass   
        }
        if self.ntfy_topic != new_control.ntfy_topic {
            self.ntfy_topic = new_control.ntfy_topic   
        }
        if self.enable_ntfy != new_control.enable_ntfy {
            self.enable_ntfy = new_control.enable_ntfy
        }
        if self.screen_type != new_control.screen_type {
            self.screen_type = new_control.screen_type;
        }
        if self.beep_ignore != new_control.beep_ignore {
            self.beep_ignore = new_control.beep_ignore;
        }
        if self.sound_board.get_voice() != new_control.sound_board.get_voice() {
            return self.sound_board.change_voice(new_control.sound_board.get_voice())
        }
        Ok(())
    }

    pub fn new(sqlite: &mut sqlite::SQLite) -> Result<Control, database::DBError> {
        let mut output = Control {
            name: String::from(""),
            chip_type: String::from(defaults::DEFAULT_CHIP_TYPE),
            read_window: defaults::DEFAULT_READ_WINDOW,
            play_sound: defaults::DEFAULT_PLAY_SOUND,
            volume: defaults::DEFAULT_VOLUME,
            sound_board: SoundBoard::new(defaults::DEFAULT_VOICE),
            auto_remote: defaults::DEFAULT_AUTO_REMOTE,
            upload_interval: defaults::DEFAULT_UPLOAD_INTERVAL,
            ntfy_url: String::from(""),
            ntfy_user: String::from(""),
            ntfy_pass: String::from(""),
            ntfy_topic: String::from(""),
            enable_ntfy: defaults::DEFAULT_ENABLE_NTFY,
            battery: 0,
            battery_voltage: String::from("0"),
            battery_current: None,
            temperature: None,
            screen_type: String::from(defaults::DEFAULT_SCREEN_TYPE),
            beep_ignore: defaults::DEFAULT_BEEP_IGNORE,
            exit_action: exit::ExitAction::Quit,
        };
        match sqlite.get_setting(SETTING_PORTAL_NAME) {
            Ok(s) => {
                output.name = String::from(s.value());
            },
            Err(DBError::NotFound) => {
                let rval: u8 = rand::random::<u8>();
                let n = format!("Chrono Portal {}", rval);
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_PORTAL_NAME),
                    n,
                )) {
                    Ok(s) => {
                        output.name = String::from(s.value());
                        println!("Name successfully set to '{}'.", s.value());
                    }
                    Err(e) => return Err(e)
                }
            }
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_CHIP_TYPE) {
            Ok(s) => {
                output.chip_type = String::from(s.value());
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_CHIP_TYPE),
                    String::from(defaults::DEFAULT_CHIP_TYPE),
                )) {
                    Ok(s) => {
                        output.chip_type = String::from(s.value());
                        println!("Chip type successfully set to '{}'.", s.value());
                    },
                    Err(e) => return Err(e)
                }
            }
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_READ_WINDOW) {
            Ok(s) => {
                let rw: u8 = parse_read_window(s.value());
                output.read_window = rw;
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_READ_WINDOW),
                    format!("{}", defaults::DEFAULT_READ_WINDOW),
                )) {
                    Ok(s) => {
                        let rw: u8 = parse_read_window(s.value());
                        output.read_window = rw;
                        println!("Read window successfully set to '{}'.", s.value());
                    },
                    Err(e) => return Err(e)
                }
            }
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_PLAY_SOUND) {
            Ok(s) => {
                let ps: bool = s.value().eq_ignore_ascii_case("true");
                output.play_sound = ps;
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_PLAY_SOUND),
                    format!("{}", defaults::DEFAULT_PLAY_SOUND),
                )) {
                    Ok(s) => {
                        let ps: bool = s.value().eq_ignore_ascii_case("true");
                        output.play_sound = ps;
                        println!("Play sound successfully set to '{}'.", s.value());
                    },
                    Err(e) => return Err(e)
                }
            },
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_VOLUME) {
            Ok(s) => {
                let vol: f32 = parse_volume(s.value());
                output.volume = vol;
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_VOLUME),
                    format!("{}", defaults::DEFAULT_VOLUME)
                )) {
                    Ok(s) => {
                        let vol: f32 = parse_volume(s.value());
                        output.volume = vol;
                        println!("Volume successfully set to '{}'.", s.value());
                    },
                    Err(e) => return Err(e)
                }
            },
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_VOICE) {
            Ok(s) => {
                _ = output.sound_board.change_voice(Voice::from_str(s.value()));
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_VOICE),
                    String::from(Voice::Emily.as_str())
                )) {
                    Ok(s) => {
                        if let Ok(_) = output.sound_board.change_voice(Voice::from_str(s.value())){
                            println!("Voice successfully set as '{}'.", s.value());
                        }
                    },
                    Err(e) => return Err(e)
                }
            },
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_AUTO_REMOTE) {
            Ok(s) => {
                let ar: bool = s.value().eq_ignore_ascii_case("true");
                output.auto_remote = ar;
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_AUTO_REMOTE),
                    format!("{}", defaults::DEFAULT_AUTO_REMOTE),
                )) {
                    Ok(s) => {
                        let ar: bool = s.value().eq_ignore_ascii_case("true");
                        output.auto_remote = ar;
                        println!("Auto remote successfully set to '{}'.", s.value());
                    },
                    Err(e) => return Err(e)
                }
            },
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_UPLOAD_INTERVAL) {
            Ok(s) => {
                let up: u64 = parse_upload_interval(s.value());
                output.upload_interval = up;
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_UPLOAD_INTERVAL),
                    format!("{}", defaults::DEFAULT_UPLOAD_INTERVAL))) {
                        Ok(s) => {
                            let up: u64 = parse_upload_interval(s.value());
                            output.upload_interval = up;
                            println!("Upload interval successfully set to '{}'.", s.value());
                        },
                        Err(e) => return Err(e)
                    }
            }
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_NTFY_URL) {
            Ok(s) => {
                output.ntfy_url = String::from(s.value());
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_NTFY_URL),
                    String::new(),
                )) {
                    Ok(s) => {
                        output.ntfy_url = String::from(s.value());
                        println!("NTFY url successfully set to '{}'.", s.value());
                    },
                    Err(e) => return Err(e)
                }
            }
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_NTFY_USER) {
            Ok(s) => {
                output.ntfy_user = String::from(s.value());
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_NTFY_USER),
                    String::new(),
                )) {
                    Ok(s) => {
                        output.ntfy_user = String::from(s.value());
                        println!("NTFY user successfully set to '{}'.", s.value());
                    },
                    Err(e) => return Err(e)
                }
            }
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_NTFY_PASS) {
            Ok(s) => {
                output.ntfy_pass = String::from(s.value());
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_NTFY_PASS),
                    String::new(),
                )) {
                    Ok(s) => {
                        output.ntfy_pass = String::from(s.value());
                        println!("NTFY pass successfully set to '{}'.", s.value());
                    },
                    Err(e) => return Err(e)
                }
            }
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_NTFY_TOPIC) {
            Ok(s) => {
                output.ntfy_topic = String::from(s.value());
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_NTFY_TOPIC),
                    String::new(),
                )) {
                    Ok(s) => {
                        output.ntfy_topic = String::from(s.value());
                        println!("NTFY topic successfully set to '{}'.", s.value());
                    },
                    Err(e) => return Err(e)
                }
            }
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_ENABLE_NTFY) {
            Ok(s) => {
                let e_ntfy: bool = s.value().eq_ignore_ascii_case("true");
                output.enable_ntfy = e_ntfy;
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_ENABLE_NTFY),
                    format!("{}", defaults::DEFAULT_ENABLE_NTFY),
                )) {
                    Ok(s) => {
                        let e_ntfy: bool = s.value().eq_ignore_ascii_case("true");
                        output.enable_ntfy = e_ntfy;
                        println!("Enable ntfy successfully set to '{}'.", s.value());
                    },
                    Err(e) => return Err(e)
                }
            },
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_SCREEN_TYPE) {
            Ok(s) => {
                output.screen_type = String::from(s.value());
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_SCREEN_TYPE),
                    String::from(defaults::DEFAULT_SCREEN_TYPE),
                )) {
                    Ok(s) => {
                        output.screen_type = String::from(s.value());
                        println!("Chip type successfully set to '{}'.", s.value());
                    },
                    Err(e) => return Err(e)
                }
            }
            Err(e) => {
                return Err(e)
            }
        }
        match sqlite.get_setting(SETTING_BEEP_IGNORE) {
            Ok(s) => {
                output.beep_ignore = clamp_beep_ignore(s.value());
            },
            Err(DBError::NotFound) => {
                match sqlite.set_setting(&setting::Setting::new(
                    String::from(SETTING_BEEP_IGNORE),
                    format!("{}", defaults::DEFAULT_BEEP_IGNORE),
                )) {
                    Ok(s) => {
                        output.beep_ignore = clamp_beep_ignore(s.value());
                        println!("Beep ignore successfully set to '{}'.", s.value());
                    },
                    Err(e) => return Err(e)
                }
            }
            Err(e) => {
                return Err(e)
            }
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests;
