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

use std::{sync::{Arc, Mutex}, thread::JoinHandle};
use crate::{control::{Control, socket::MAX_CONNECTED, sound::SoundNotifier}, database::sqlite, notifier, processor, reader::{self, auto_connect}, remote::uploader::{Uploader, info::UploadInfo}};
#[cfg(target_os = "linux")]
use crate::{types};

mod display;
#[cfg(target_os = "linux")]
mod lcd;

pub const EMPTY_STRING: &str = "                    ";

pub const MAIN_MENU: u8 = 0;
pub const SETTINGS_MENU: u8 = 1;
pub const READING_MENU: u8 = 2;
pub const ABOUT_MENU: u8 = 3;
pub const SHUTDOWN_MENU: u8 = 4;
pub const STARTUP_MENU: u8 = 5;
pub const RESTART_MENU: u8 = 6;
pub const MANUAL_TIME_MENU: u8 = 7;
pub const UPDATE_MENU: u8 = 8;
pub const DELETE_READS_MENU: u8 = 9;
pub const DELETE_READS_MENU_TWO: u8 = 10;
pub const SCREEN_OFF: u8 = 15;

pub const MAIN_START_READING: u8 = 0;
pub const MAIN_SETTINGS: u8 = 1;
pub const MAIN_ABOUT: u8 = 2;
pub const MAIN_UPDATE: u8 = 3;
pub const MAIN_RESTART: u8 = 4;
pub const MAIN_SHUTDOWN: u8 = 5;

pub const SETTINGS_MENU_READ_WINDOW: u8 = 0;
pub const SETTINGS_MENU_CHIP_TYPE: u8 = 1;
pub const SETTINGS_MENU_PLAY_SOUND: u8 = 2;
pub const SETTINGS_MENU_VOLUME: u8 = 3;
pub const SETTINGS_MENU_BEEP_IGNORE: u8 = 4;
pub const SETTINGS_MENU_VOICE: u8 = 5;
pub const SETTINGS_MENU_AUTO_UPLOAD: u8 = 6;
pub const SETTINGS_MENU_MANUAL_UPLOAD: u8 = 7;
pub const SETTINGS_MENU_UPLOAD_INTERVAL: u8 = 8;
pub const SETTINGS_MENU_ENABLE_NTFY: u8 = 9;
pub const SETTINGS_MENU_DELETE_CHIP_READS: u8 = 10;
pub const SETTINGS_MENU_SET_TIME_WEB: u8 = 11;
pub const SETTINGS_MENU_SET_TIME_MANUAL: u8 = 12;

pub const TIME_MENU_YEAR: u8 = 0;
pub const TIME_MENU_MONTH: u8 = 1;
pub const TIME_MENU_DAY: u8 = 2;
pub const TIME_MENU_HOUR: u8 = 3;
pub const TIME_MENU_MINUTE: u8 = 4;
pub const TIME_MENU_SECOND: u8 = 5;

pub const READING_MENU_NIL: u8 = 0;
pub const READING_MENU_STOP: u8 = 1;
pub const READING_MENU_UPLOAD: u8 = 2;

/// Queues a button press for the screen thread. Waits for the queue, which is only
/// ever held for a moment: before, a press made while the screen thread held it
/// was thrown away.
#[cfg_attr(not(target_os = "linux"), allow(unused))]
pub(crate) fn push_press(queue: &Mutex<Vec<ButtonPress>>, press: ButtonPress) {
    queue.lock().unwrap_or_else(|e| e.into_inner()).push(press);
}

/// Takes every queued press, leaving the queue empty and free. Before, the screen
/// thread held the queue while it acted on the presses, which can take minutes (a
/// manual upload) or seconds (starting readers, playing a voice), and every button
/// pressed meanwhile was lost.
#[cfg_attr(not(target_os = "linux"), allow(unused))]
pub(crate) fn take_presses(queue: &Mutex<Vec<ButtonPress>>) -> Vec<ButtonPress> {
    std::mem::take(&mut *queue.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The volume, in tenths, one step up or down from `current` (0.0 to 1.0). Worked out
/// from the live setting: the screen used to step from its own copy, which started
/// at full volume and was only refreshed when the settings menu opened, so the first
/// press while reading could jump to full volume.
#[cfg_attr(not(target_os = "linux"), allow(unused))]
pub(crate) fn volume_step(current: f32, up: bool) -> u8 {
    let tenths = if current.is_finite() { (current * 10.0).round().clamp(0.0, 10.0) as u8 } else { 10 };
    if up { (tenths + 1).min(10) } else { tenths.saturating_sub(1) }
}

/// The beep interval, in seconds, one step (5 seconds) up or down from `current`.
#[cfg_attr(not(target_os = "linux"), allow(unused))]
pub(crate) fn beep_ignore_step(current: u16, up: bool) -> u16 {
    let current = current.min(crate::defaults::MAX_BEEP_IGNORE);
    if up { (current + 5).min(crate::defaults::MAX_BEEP_IGNORE) } else { current.saturating_sub(5) }
}

/// Characters on one line of the screen.
pub const LINE_WIDTH: usize = 20;

/// `line` cut or padded to exactly one screen line. The screen's lines are written
/// one after another, so a longer one (a long reader or portal name) ran into the
/// next and scrambled everything shown after it. The screen takes one byte per
/// place and only shows plain ASCII, so any other character is shown as "?".
/// Before, one like the "é" in "Café" was sent as two bytes, so its line was a
/// place too long and pushed everything after it along.
#[cfg_attr(not(target_os = "linux"), allow(unused))]
pub(crate) fn fit_line(line: &str) -> String {
    line.chars()
        .map(|c| if c.is_ascii() && !c.is_ascii_control() { c } else { '?' })
        .chain(std::iter::repeat(' '))
        .take(LINE_WIDTH)
        .collect()
}

/// A connected reader's line while reading: its name, cut short if need be, then its
/// antennas. Before, a name over 11 characters pushed the antennas off the screen.
#[cfg_attr(not(target_os = "linux"), allow(unused))]
pub(crate) fn reader_line(name: &str, antennas: &str) -> String {
    let room = LINE_WIDTH.saturating_sub(antennas.len() + 1);
    let name: String = name.chars().take(room).collect();
    format!("{} {antennas}", name.trim_end())
}

/// The battery on the title bar. Blank on a portal with no battery monitor, whose
/// `voltage` (mV) stays "0": it used to say "cri". Over 110% means charging.
#[cfg_attr(not(target_os = "linux"), allow(unused))]
pub(crate) fn battery_label(percent: u8, voltage: &str) -> &'static str {
    use crate::control::{BATTERY_CHARGING_PERCENT, BATTERY_CRITICAL_PERCENT, BATTERY_LOW_PERCENT};
    if voltage.trim().parse::<u32>().unwrap_or(0) == 0 {
        return "   ";
    }
    match percent {
        p if p > BATTERY_CHARGING_PERCENT => "chg",
        p if p >= 60 => " ok",
        p if p > BATTERY_LOW_PERCENT => "mid",
        p if p > BATTERY_CRITICAL_PERCENT => "low",
        _ => "cri",
    }
}

/// The three lines under the title while reading, in the order the screen is written
/// (line 3, line 2, line 4): the first three connected readers, centred. The list can
/// be empty when the last reader disconnects while the screen is being drawn; before,
/// that panicked the screen thread and the screen stopped until portal restarted.
#[cfg_attr(not(target_os = "linux"), allow(unused))]
pub(crate) fn reader_rows(readers: &[String]) -> [String; 3] {
    let row = |ix: usize| format!("{:^20}", readers.get(ix).map(String::as_str).unwrap_or(""));
    match readers.len() {
        0 | 1 => [row(0), row(1), row(2)],
        2 => [row(0), row(2), row(1)],
        _ => [row(1), row(0), row(2)],
    }
}

/// Days in `month` (1 to 12) of `year`.
#[cfg_attr(not(target_os = "linux"), allow(unused))]
pub(crate) fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 400 == 0 || (year % 4 == 0 && year % 100 != 0) => 29,
        2 => 28,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presses_made_while_the_screen_is_busy_are_kept() {
        let queue = Mutex::new(Vec::new());
        push_press(&queue, ButtonPress::Down);
        let taken = take_presses(&queue);
        assert_eq!(taken, [ButtonPress::Down]);
        // The screen is still acting on `taken`; the queue is free for new presses.
        push_press(&queue, ButtonPress::Enter);
        push_press(&queue, ButtonPress::Up);
        assert_eq!(take_presses(&queue), [ButtonPress::Enter, ButtonPress::Up]);
        assert!(take_presses(&queue).is_empty());
    }

    #[test]
    fn reader_rows_cope_with_any_number_of_readers() {
        let names = |n: usize| ["A", "B", "C", "D"][..n].iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let rows = |n: usize| reader_rows(&names(n)).map(|r| r.trim().to_string());
        // Written as line 3, line 2, line 4.
        assert_eq!(rows(0), ["", "", ""]);
        assert_eq!(rows(1), ["A", "", ""]);
        assert_eq!(rows(2), ["A", "", "B"]);
        assert_eq!(rows(3), ["B", "A", "C"]);
        assert_eq!(rows(4), ["B", "A", "C"]);
    }

    #[test]
    fn a_long_reader_name_leaves_room_for_its_antennas() {
        assert_eq!(reader_line("Finish", "--xx"), "Finish --xx");
        assert_eq!(reader_line("Finish", ""), "Finish ");
        let line = reader_line("Finish Line Reader Two", "--------");
        assert_eq!(line, "Finish Line --------");
        assert_eq!(fit_line(&line), line);
        // One character, so one place, each.
        assert_eq!(reader_line("éééééééééééééééé", "----xxxx").chars().count(), LINE_WIDTH);
    }

    #[test]
    fn battery_label_matches_the_warnings() {
        assert_eq!(battery_label(0, "0"), "   ");
        assert_eq!(battery_label(150, "13900"), "chg");
        assert_eq!(battery_label(100, "13700"), " ok");
        assert_eq!(battery_label(31, "12950"), "mid");
        // The same levels the low and critical warnings are sent at.
        assert_eq!(battery_label(30, "12945"), "low");
        assert_eq!(battery_label(15, "12715"), "cri");
        assert_eq!(battery_label(0, "9000"), "cri");
    }

    #[test]
    fn every_line_is_one_screen_line() {
        assert_eq!(fit_line("Finish"), "Finish              ");
        assert_eq!(fit_line("A very long reader name indeed"), "A very long reader n");
        assert_eq!(fit_line(""), " ".repeat(LINE_WIDTH));
        // The screen takes bytes, one per place, so every line is exactly 20 of them.
        assert_eq!(fit_line("Café"), "Caf?                ");
        assert_eq!(fit_line("Café").len(), LINE_WIDTH);
        assert_eq!(fit_line("Zürich 🏁 Finish Line Two").len(), LINE_WIDTH);
        assert_eq!(fit_line("tab\there"), "tab?here            ");
    }

    #[test]
    fn days_in_each_month() {
        assert_eq!(days_in_month(2027, 1), 31);
        assert_eq!(days_in_month(2027, 4), 30);
        assert_eq!(days_in_month(2027, 2), 28);
        assert_eq!(days_in_month(2028, 2), 29);
        assert_eq!(days_in_month(2100, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29);
        assert_eq!(days_in_month(2027, 12), 31);
    }

    #[test]
    fn volume_steps_from_the_live_setting() {
        assert_eq!(volume_step(0.3, true), 4);
        assert_eq!(volume_step(0.3, false), 2);
        assert_eq!(volume_step(1.0, true), 10);
        assert_eq!(volume_step(0.0, false), 0);
        // Set elsewhere to a value between steps.
        assert_eq!(volume_step(0.55, true), 7);
        assert_eq!(volume_step(0.7, false), 6);
    }

    #[test]
    fn beep_interval_steps_by_five_within_its_range() {
        let max = crate::defaults::MAX_BEEP_IGNORE;
        assert_eq!(beep_ignore_step(60, true), 65);
        assert_eq!(beep_ignore_step(60, false), 55);
        assert_eq!(beep_ignore_step(3, false), 0);
        assert_eq!(beep_ignore_step(max - 2, true), max);
        assert_eq!(beep_ignore_step(max, true), max);
    }
}

#[allow(unused)]
#[derive(Clone)]
pub struct CharacterDisplay {
    keepalive: Arc<Mutex<bool>>,
    control: Arc<Mutex<Control>>,
    readers: Arc<Mutex<Vec<reader::Reader>>>,
    sqlite: Arc<Mutex<sqlite::SQLite>>,
    control_sockets: crate::control::client::ControlSockets,
    read_repeaters: Arc<Mutex<[bool;MAX_CONNECTED]>>,
    button_presses: Arc<Mutex<Vec<ButtonPress>>>,
    ac_state: Arc<Mutex<auto_connect::State>>,
    read_saver: Arc<processor::ReadSaver>,
    sound: Arc<SoundNotifier>,
    uploader: Arc<Uploader>,
    joiners: Arc<Mutex<Vec<JoinHandle<()>>>>,
    info: Arc<Mutex<DisplayInfo>>,
    upload_info: Arc<Mutex<UploadInfo>>,
    notifier: notifier::Notifier,
    control_port: u16,
    current_menu: [u8; 3],
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    seconds: u8,
    volume: u8,
    beep_ignore: u16,
}

#[allow(unused)]
pub struct DisplayInfo {
    title_bar: String,
    reader_info: Vec<String>,
    main_menu: Vec<String>,
    settings_menu: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ButtonPress {
    Up,
    Down,
    Left,
    Right,
    Enter
}

impl CharacterDisplay {
    pub fn new(
        keepalive: Arc<Mutex<bool>>,
        control: Arc<Mutex<Control>>,
        readers: Arc<Mutex<Vec<reader::Reader>>>,
        sqlite: Arc<Mutex<sqlite::SQLite>>,
        control_sockets: crate::control::client::ControlSockets,
        read_repeaters: Arc<Mutex<[bool;MAX_CONNECTED]>>,
        ac_state: Arc<Mutex<auto_connect::State>>,
        read_saver: Arc<processor::ReadSaver>,
        sound: Arc<SoundNotifier>,
        joiners: Arc<Mutex<Vec<JoinHandle<()>>>>,
        control_port: u16,
        notifier: notifier::Notifier,
        upload: Arc<Uploader>,
        up_info: Arc<Mutex<UploadInfo>>,
    ) -> Self {
        Self {
            keepalive,
            control,
            readers,
            sqlite,
            control_sockets,
            read_repeaters,
            button_presses: Arc::new(Mutex::new(Vec::new())),
            info: Arc::new(Mutex::new(DisplayInfo {
                title_bar: format!("{:<20}", "Chronokeep"),
                reader_info: Vec::new(),
                main_menu: vec![
                    " > Start Reading    ".to_string(),
                    "   Settings         ".to_string(),
                    "   About            ".to_string(),
                    "   Update           ".to_string(),
                    "   Restart          ".to_string(),
                    "   Shutdown         ".to_string(),
                ],
                settings_menu: Vec::new(),
            })),
            current_menu: [0, 0, 0],
            ac_state,
            read_saver,
            sound,
            uploader: upload,
            joiners,
            control_port,
            notifier,
            year: 0,
            month: 0,
            day: 0,
            hour: 0,
            minute: 0,
            seconds: 0,
            volume: 10,
            beep_ignore: 60,
            upload_info: up_info,
        }
    }

    #[cfg(target_os = "linux")]
    fn update_menu(&mut self) {
        if let Ok(mut info) = self.info.lock() {
            match self.current_menu[0] {
                MAIN_MENU => { // main menu, max ix 4
                    for line in info.main_menu.iter_mut() {
                        line.replace_range(1..2, " ");
                    }
                    info.main_menu[self.current_menu[1] as usize].replace_range(1..2, ">");
                },
                SETTINGS_MENU => { // settings menu, max ix 8
                    for line in info.settings_menu.iter_mut() {
                        line.replace_range(1..2, " ");
                    }
                    info.settings_menu[self.current_menu[1] as usize].replace_range(1..2, ">");
                }
                _ => {}
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn update_settings(&mut self) {
        if let Ok(mut info) = self.info.lock() {
            info.settings_menu.clear();
            if let Ok(control) = self.control.lock() {
                let mut play_sound = "no";
                if control.play_sound {
                    play_sound = "yes";
                }
                let mut auto_upload = "no";
                if control.auto_remote {
                    auto_upload = "yes";
                }
                let mut enable_ntfy = "no";
                if control.enable_ntfy {
                    enable_ntfy = "yes";
                }
                self.volume = (control.volume * 10.0) as u8;
                self.beep_ignore = control.beep_ignore;
                info.settings_menu.push(format!("   Read Window {:>4} ", control.read_window));
                info.settings_menu.push(format!("   Chip Type   {:>4} ", control.chip_type));
                info.settings_menu.push(format!("   Play Sounds {:>4} ", play_sound));
                info.settings_menu.push(format!("   Volume      {:>4} ", self.volume));
                info.settings_menu.push(format!("   Beep Ignore {:>4} ", control.beep_ignore));
                info.settings_menu.push(format!("   Voice    {:>7} ", control.sound_board.get_voice().as_str()));
                info.settings_menu.push(format!("   Auto Upload {:>4} ", auto_upload));
                info.settings_menu.push(format!("   Manual Upload    "));
                info.settings_menu.push(format!("   Upload Int  {:>4} ", control.upload_interval));
                info.settings_menu.push(format!("   Enable NTFY {:>4} ", enable_ntfy));
                info.settings_menu.push(String::from("   Delete Reads     "));
                info.settings_menu.push(String::from("   Set Time (Web)   "));
                info.settings_menu.push(String::from("   Set Time (Manual)"));
            }
            for line in info.settings_menu.iter_mut() {
                line.replace_range(1..2, " ");
            }
            info.settings_menu[self.current_menu[1] as usize].replace_range(1..2, ">");
        }
    }
       
    #[allow(unused)]
    pub fn run(&mut self, bus: u8) {
        #[cfg(target_os = "linux")]
        {
            let mut adafruit = true;
            if let Ok(control) = self.control.lock() {
                if control.screen_type == types::TYPE_SCREEN_PCF8574T {
                    adafruit = false;
                }
            }
            self.display_run(adafruit, bus);
        }
    }

    pub fn register_button(&self, button: ButtonPress) {
        push_press(&self.button_presses, button);
    }
}
