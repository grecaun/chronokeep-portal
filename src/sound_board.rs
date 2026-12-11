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

use std::{fs::File, io::{BufReader, Cursor}, path::Path, sync::{Arc, Mutex, MutexGuard}};

use serde::{Deserialize, Serialize};

pub const EMILY_START:                  &'static [u8] = include_bytes!("sounds/emily-started.mp3");
pub const EMILY_SHUTDOWN:               &'static [u8] = include_bytes!("sounds/emily-shutdown.mp3");
pub const EMILY_VOLUME_01:              &'static [u8] = include_bytes!("sounds/emily-volume-01.mp3");
pub const EMILY_VOLUME_02:              &'static [u8] = include_bytes!("sounds/emily-volume-02.mp3");
pub const EMILY_VOLUME_03:              &'static [u8] = include_bytes!("sounds/emily-volume-03.mp3");
pub const EMILY_VOLUME_04:              &'static [u8] = include_bytes!("sounds/emily-volume-04.mp3");
pub const EMILY_VOLUME_05:              &'static [u8] = include_bytes!("sounds/emily-volume-05.mp3");
pub const EMILY_VOLUME_06:              &'static [u8] = include_bytes!("sounds/emily-volume-06.mp3");
pub const EMILY_VOLUME_07:              &'static [u8] = include_bytes!("sounds/emily-volume-07.mp3");
pub const EMILY_VOLUME_08:              &'static [u8] = include_bytes!("sounds/emily-volume-08.mp3");
pub const EMILY_VOLUME_09:              &'static [u8] = include_bytes!("sounds/emily-volume-09.mp3");
pub const EMILY_VOLUME_10:              &'static [u8] = include_bytes!("sounds/emily-volume-10.mp3");
pub const EMILY_INTRODUCTION:           &'static [u8] = include_bytes!("sounds/emily-introduction.mp3");
pub const EMILY_STARTUP_FINISHED:       &'static [u8] = include_bytes!("sounds/emily-startup-finished.mp3");
pub const EMILY_STARTUP_IN_PROGRESS:    &'static [u8] = include_bytes!("sounds/emily-startup-in-progress.mp3");
pub const EMILY_CUSTOM_NOT_AVAILABLE:   &'static [u8] = include_bytes!("sounds/emily-custom-not-available.mp3");
//pub const EMILY_BATTERY_LOW:            &'static [u8] = include_bytes!("sounds/emily-battery-low.mp3");
//pub const EMILY_BATTERY_UNKNOWN:        &'static [u8] = include_bytes!("sounds/emily-battery-unknown.mp3");
//pub const EMILY_BATTERY_CRITICAL:       &'static [u8] = include_bytes!("sounds/emily-battery-critical.mp3");

pub const MICHAEL_START:                &'static [u8] = include_bytes!("sounds/michael-started.mp3");
pub const MICHAEL_SHUTDOWN:             &'static [u8] = include_bytes!("sounds/michael-shutdown.mp3");
pub const MICHAEL_VOLUME_01:            &'static [u8] = include_bytes!("sounds/michael-volume-01.mp3");
pub const MICHAEL_VOLUME_02:            &'static [u8] = include_bytes!("sounds/michael-volume-02.mp3");
pub const MICHAEL_VOLUME_03:            &'static [u8] = include_bytes!("sounds/michael-volume-03.mp3");
pub const MICHAEL_VOLUME_04:            &'static [u8] = include_bytes!("sounds/michael-volume-04.mp3");
pub const MICHAEL_VOLUME_05:            &'static [u8] = include_bytes!("sounds/michael-volume-05.mp3");
pub const MICHAEL_VOLUME_06:            &'static [u8] = include_bytes!("sounds/michael-volume-06.mp3");
pub const MICHAEL_VOLUME_07:            &'static [u8] = include_bytes!("sounds/michael-volume-07.mp3");
pub const MICHAEL_VOLUME_08:            &'static [u8] = include_bytes!("sounds/michael-volume-08.mp3");
pub const MICHAEL_VOLUME_09:            &'static [u8] = include_bytes!("sounds/michael-volume-09.mp3");
pub const MICHAEL_VOLUME_10:            &'static [u8] = include_bytes!("sounds/michael-volume-10.mp3");
pub const MICHAEL_INTRODUCTION:         &'static [u8] = include_bytes!("sounds/michael-introduction.mp3");
pub const MICHAEL_STARTUP_FINISHED:     &'static [u8] = include_bytes!("sounds/michael-startup-finished.mp3");
pub const MICHAEL_STARTUP_IN_PROGRESS:  &'static [u8] = include_bytes!("sounds/michael-startup-in-progress.mp3");
pub const MICHAEL_CUSTOM_NOT_AVAILABLE: &'static [u8] = include_bytes!("sounds/michael-custom-not-available.mp3");
//pub const MICHAEL_BATTERY_LOW:          &'static [u8] = include_bytes!("sounds/michael-battery-low.mp3");
//pub const MICHAEL_BATTERY_UNKNOWN:      &'static [u8] = include_bytes!("sounds/michael-battery-unknown.mp3");
//pub const MICHAEL_BATTERY_CRITICAL:     &'static [u8] = include_bytes!("sounds/michael-battery-critical.mp3");

pub const CUSTOM_START:                 &'static str = "./sound/started.mp3";
pub const CUSTOM_SHUTDOWN:              &'static str = "./sound/shutdown.mp3";
pub const CUSTOM_VOLUME_01:             &'static str = "./sound/volume-01.mp3";
pub const CUSTOM_VOLUME_02:             &'static str = "./sound/volume-02.mp3";
pub const CUSTOM_VOLUME_03:             &'static str = "./sound/volume-03.mp3";
pub const CUSTOM_VOLUME_04:             &'static str = "./sound/volume-04.mp3";
pub const CUSTOM_VOLUME_05:             &'static str = "./sound/volume-05.mp3";
pub const CUSTOM_VOLUME_06:             &'static str = "./sound/volume-06.mp3";
pub const CUSTOM_VOLUME_07:             &'static str = "./sound/volume-07.mp3";
pub const CUSTOM_VOLUME_08:             &'static str = "./sound/volume-08.mp3";
pub const CUSTOM_VOLUME_09:             &'static str = "./sound/volume-09.mp3";
pub const CUSTOM_VOLUME_10:             &'static str = "./sound/volume-10.mp3";
pub const CUSTOM_INTRODUCTION:          &'static str = "./sound/introduction.mp3";
pub const CUSTOM_STARTUP_FINISHED:      &'static str = "./sound/startup-finished.mp3";
pub const CUSTOM_STARTUP_IN_PROGRESS:   &'static str = "./sound/startup-in-progress.mp3";
//pub const CUSTOM_BATTERY_LOW:           &'static str = "./sounds/custom-battery-low.mp3";
//pub const CUSTOM_BATTERY_UNKNOWN:       &'static str = "./sounds/custom-battery-unknown.mp3";
//pub const CUSTOM_BATTERY_CRITICAL:      &'static str = "./sounds/custom-battery-critical.mp3";

pub const BEEP_FREQUENCY: f32 = 1000.0;
pub const BEEP_DURATION: u64 = 75; //75
pub const BEEP_RAND_MAX: u64 = 350; //350
pub const BEEP_SEPARATION: u64 = 50; //50
pub const BEEP_SEP_RAND_MAX: u64 = 450; //450

static SHUTDOWN_SOUND_PLAYED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Opens a custom voice file. A file removed since startup is logged and that
/// sound is skipped, instead of panicking the thread that plays it.
pub(crate) fn open_custom(path: &str) -> Option<BufReader<File>> {
    match File::open(path) {
        Ok(f) => Some(BufReader::new(f)),
        Err(e) => {
            println!("Unable to open custom sound {path}. {e}");
            None
        }
    }
}

/// True the first time it's called, false after that.
pub(crate) fn claim_shutdown_sound() -> bool {
    !SHUTDOWN_SOUND_PLAYED.swap(true, std::sync::atomic::Ordering::SeqCst)
}

#[derive(Clone)]
pub struct SoundBoard {
    current_voice: Arc<Mutex<Voice>>,
    /// Held while a sound plays, so sounds are played one at a time.
    playing: Arc<Mutex<()>>,
    custom_available: bool,
}

impl SoundBoard {
    pub fn new(voice: Voice) -> SoundBoard {
        return SoundBoard{
            custom_available:
                Path::new(CUSTOM_START).exists() &&
                Path::new(CUSTOM_SHUTDOWN).exists() &&
                Path::new(CUSTOM_VOLUME_01).exists() &&
                Path::new(CUSTOM_VOLUME_02).exists() &&
                Path::new(CUSTOM_VOLUME_03).exists() &&
                Path::new(CUSTOM_VOLUME_04).exists() &&
                Path::new(CUSTOM_VOLUME_05).exists() &&
                Path::new(CUSTOM_VOLUME_06).exists() &&
                Path::new(CUSTOM_VOLUME_07).exists() &&
                Path::new(CUSTOM_VOLUME_08).exists() &&
                Path::new(CUSTOM_VOLUME_09).exists() &&
                Path::new(CUSTOM_VOLUME_10).exists() &&
                Path::new(CUSTOM_INTRODUCTION).exists() &&
                Path::new(CUSTOM_STARTUP_FINISHED).exists() &&
                Path::new(CUSTOM_STARTUP_IN_PROGRESS).exists(),
            current_voice: Arc::new(Mutex::new(voice)),
            playing: Arc::new(Mutex::new(())),
        }
    }

    /// Waits for any sound already playing to end, and returns the voice to use. Sounds wait
    /// while the guard is held. The voice itself isn't locked while a sound plays: the screen
    /// and settings requests read it while holding the portal's settings, which readers need
    /// to process chips, so before, a spoken message could hold up reading until it ended.
    /// A sound that panicked doesn't stop every later sound, beeps included.
    fn begin_sound(&self) -> (Voice, MutexGuard<'_, ()>) {
        let playing = self.playing.lock().unwrap_or_else(|e| e.into_inner());
        (self.get_voice(), playing)
    }

    pub fn custom_available(&self) -> bool {
        return self.custom_available;
    }

    pub fn change_voice(&mut self, new_voice: Voice) -> Result<(), ()> {
        if new_voice == Voice::Custom && !self.custom_available {
            println!("Custom voice is not available at this time.");
            return Err(())
        }
        *self.current_voice.lock().unwrap_or_else(|e| e.into_inner()) = new_voice;
        Ok(())
    }

    pub fn get_voice(&self) -> Voice {
        self.current_voice.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn play_started(&self, volume: f32) {
        {
            let (voice, _playing) = self.begin_sound();
            if let Ok(mut handle) = rodio::DeviceSinkBuilder::open_default_sink() {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(&handle.mixer());
                player.set_volume(volume);
                match voice {
                    Voice::Emily => {
                        let slice = Cursor::new(EMILY_START);
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    Voice::Michael => {
                        let slice = Cursor::new(MICHAEL_START);
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    Voice::Custom => {
                        let slice = match open_custom(CUSTOM_START) { Some(s) => s, None => return };
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                }
                player.sleep_until_end();
            }
        }
    }

    pub fn play_startup_finished(&self, volume: f32) {
        {
            let (voice, _playing) = self.begin_sound();
            if let Ok(mut handle) = rodio::DeviceSinkBuilder::open_default_sink() {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(&handle.mixer());
                player.set_volume(volume);
                match voice {
                    Voice::Emily => {
                        let slice = Cursor::new(EMILY_STARTUP_FINISHED);
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    Voice::Michael => {
                        let slice = Cursor::new(MICHAEL_STARTUP_FINISHED);
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    Voice::Custom => {
                        let slice = match open_custom(CUSTOM_STARTUP_FINISHED) { Some(s) => s, None => return };
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                }
                player.sleep_until_end();
            }
        }
    }

    /// Plays the shutdown sound. Only the first call in the program's life plays
    /// it, however the program is stopped, so it's never heard twice.
    pub fn play_shutdown(&self, volume: f32) {
        if !claim_shutdown_sound() {
            return;
        }
        {
            let (voice, _playing) = self.begin_sound();
            if let Ok(mut handle) = rodio::DeviceSinkBuilder::open_default_sink() {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(&handle.mixer());
                player.set_volume(volume);
                match voice {
                    Voice::Emily => {
                        let slice = Cursor::new(EMILY_SHUTDOWN);
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    Voice::Michael => {
                        let slice = Cursor::new(MICHAEL_SHUTDOWN);
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    Voice::Custom => {
                        let slice = match open_custom(CUSTOM_SHUTDOWN) { Some(s) => s, None => return };
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                }
                player.sleep_until_end();
            }
        }
    }

    pub fn play_introduction(&self, volume: f32) {
        {
            let (voice, _playing) = self.begin_sound();
            if let Ok(mut handle) = rodio::DeviceSinkBuilder::open_default_sink() {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(&handle.mixer());
                player.set_volume(volume);
                match voice {
                    Voice::Emily => {
                        let slice = Cursor::new(EMILY_INTRODUCTION);
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    Voice::Michael => {
                        let slice = Cursor::new(MICHAEL_INTRODUCTION);
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    Voice::Custom => {
                        let slice = match open_custom(CUSTOM_INTRODUCTION) { Some(s) => s, None => return };
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                }
                player.sleep_until_end();
            }
        }
    }

    pub fn play_custom_not_available(&self, volume: f32) {
        {
            let (voice, _playing) = self.begin_sound();
            if let Ok(mut handle) = rodio::DeviceSinkBuilder::open_default_sink() {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(&handle.mixer());
                player.set_volume(volume);
                match voice {
                    Voice::Michael => {
                        let slice = Cursor::new(MICHAEL_CUSTOM_NOT_AVAILABLE);
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    _ => {
                        let slice = Cursor::new(EMILY_CUSTOM_NOT_AVAILABLE);
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                }
                player.sleep_until_end();
            }
        }
    }

    pub fn play_startup_in_progress(&self, volume: f32) {
        {
            let (voice, _playing) = self.begin_sound();
            if let Ok(mut handle) = rodio::DeviceSinkBuilder::open_default_sink() {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(&handle.mixer());
                player.set_volume(volume);
                match voice {
                    Voice::Emily => {
                        let slice = Cursor::new(EMILY_STARTUP_IN_PROGRESS);
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    Voice::Michael => {
                        let slice = Cursor::new(MICHAEL_STARTUP_IN_PROGRESS);
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    Voice::Custom => {
                        let slice = match open_custom(CUSTOM_STARTUP_IN_PROGRESS) { Some(s) => s, None => return };
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                }
                player.sleep_until_end();
            }
        }
    }

    pub fn play_volume(&self, volume: f32) {
        let number: i32 = (volume * 10.0).trunc() as i32;
        {
            let (voice, _playing) = self.begin_sound();
            if let Ok(mut handle) = rodio::DeviceSinkBuilder::open_default_sink() {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(&handle.mixer());
                player.set_volume(volume);
                match voice {
                    Voice::Emily => {
                        let slice: Cursor<&[u8]>;
                        match number {
                            1 => slice = Cursor::new(EMILY_VOLUME_01),
                            2 => slice = Cursor::new(EMILY_VOLUME_02),
                            3 => slice = Cursor::new(EMILY_VOLUME_03),
                            4 => slice = Cursor::new(EMILY_VOLUME_04),
                            5 => slice = Cursor::new(EMILY_VOLUME_05),
                            6 => slice = Cursor::new(EMILY_VOLUME_06),
                            7 => slice = Cursor::new(EMILY_VOLUME_07),
                            8 => slice = Cursor::new(EMILY_VOLUME_08),
                            9 => slice = Cursor::new(EMILY_VOLUME_09),
                            10 => slice = Cursor::new(EMILY_VOLUME_10),
                            _ => return
                        }
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    Voice::Michael => {
                        let slice: Cursor<&[u8]>;
                        match number {
                            1 => slice = Cursor::new(MICHAEL_VOLUME_01),
                            2 => slice = Cursor::new(MICHAEL_VOLUME_02),
                            3 => slice = Cursor::new(MICHAEL_VOLUME_03),
                            4 => slice = Cursor::new(MICHAEL_VOLUME_04),
                            5 => slice = Cursor::new(MICHAEL_VOLUME_05),
                            6 => slice = Cursor::new(MICHAEL_VOLUME_06),
                            7 => slice = Cursor::new(MICHAEL_VOLUME_07),
                            8 => slice = Cursor::new(MICHAEL_VOLUME_08),
                            9 => slice = Cursor::new(MICHAEL_VOLUME_09),
                            10 => slice = Cursor::new(MICHAEL_VOLUME_10),
                            _ => return
                        }
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                    Voice::Custom => {
                        let slice: BufReader<File>;
                        match number {
                            1 => slice = match open_custom(CUSTOM_VOLUME_01) { Some(s) => s, None => return },
                            2 => slice = match open_custom(CUSTOM_VOLUME_02) { Some(s) => s, None => return },
                            3 => slice = match open_custom(CUSTOM_VOLUME_03) { Some(s) => s, None => return },
                            4 => slice = match open_custom(CUSTOM_VOLUME_04) { Some(s) => s, None => return },
                            5 => slice = match open_custom(CUSTOM_VOLUME_05) { Some(s) => s, None => return },
                            6 => slice = match open_custom(CUSTOM_VOLUME_06) { Some(s) => s, None => return },
                            7 => slice = match open_custom(CUSTOM_VOLUME_07) { Some(s) => s, None => return },
                            8 => slice = match open_custom(CUSTOM_VOLUME_08) { Some(s) => s, None => return },
                            9 => slice = match open_custom(CUSTOM_VOLUME_09) { Some(s) => s, None => return },
                            10 => slice = match open_custom(CUSTOM_VOLUME_10) { Some(s) => s, None => return },
                            _ => return
                        }
                        match rodio::Decoder::new(slice) {
                            Ok(source) => player.append(source),
                            Err(e) => { println!("Unable to play a sound. {e}"); return }
                        }
                    }
                }
                player.sleep_until_end();
            }
        }
    }

    /// Plays a beep. False if the speaker couldn't be opened.
    pub fn play_sound(&self, volume: f32) -> bool {
        {
            let (_voice, _playing) = self.begin_sound();
            if let Ok(mut handle) = rodio::DeviceSinkBuilder::open_default_sink() {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(&handle.mixer());
                player.set_volume(volume);
                let source = rodio::source::SineWave::new(BEEP_FREQUENCY);
                player.append(source);
                std::thread::sleep(std::time::Duration::from_millis(BEEP_DURATION + rand::random_range(0..BEEP_RAND_MAX)));
                return true;
            }
        }
        false
    }

    pub fn play_connected(&self, volume: f32) {
        {
            let (_voice, _playing) = self.begin_sound();
            if let Ok(mut handle) = rodio::DeviceSinkBuilder::open_default_sink() {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(&handle.mixer());
                player.set_volume(volume);
                let source = rodio::source::SineWave::new(BEEP_FREQUENCY-200.0);
                player.append(source);
                std::thread::sleep(std::time::Duration::from_millis(BEEP_DURATION));
                player.stop();
                std::thread::sleep(std::time::Duration::from_millis(BEEP_DURATION/3));
                let source = rodio::source::SineWave::new(BEEP_FREQUENCY+200.0);
                player.append(source);
                std::thread::sleep(std::time::Duration::from_millis(BEEP_DURATION));
            }
        }
    }

    pub fn play_success(&self, volume: f32) {
        {
            let (_voice, _playing) = self.begin_sound();
            if let Ok(mut handle) = rodio::DeviceSinkBuilder::open_default_sink() {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(&handle.mixer());
                player.set_volume(volume);
                let source = rodio::source::SineWave::new(BEEP_FREQUENCY+500.0);
                player.append(source);
                std::thread::sleep(std::time::Duration::from_millis(BEEP_DURATION));
            }
        }
    }

    pub fn play_disconnected(&self, volume: f32) {
        {
            let (_voice, _playing) = self.begin_sound();
            if let Ok(mut handle) = rodio::DeviceSinkBuilder::open_default_sink() {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(&handle.mixer());
                player.set_volume(volume);
                let source = rodio::source::SineWave::new(BEEP_FREQUENCY-300.0);
                player.append(source);
                std::thread::sleep(std::time::Duration::from_millis(BEEP_DURATION));
                player.stop();
                std::thread::sleep(std::time::Duration::from_millis(BEEP_DURATION/3));
                let source = rodio::source::SineWave::new(BEEP_FREQUENCY+500.0);
                player.append(source);
                std::thread::sleep(std::time::Duration::from_millis(BEEP_DURATION));
                player.stop();
                std::thread::sleep(std::time::Duration::from_millis(BEEP_DURATION/3));
                let source = rodio::source::SineWave::new(BEEP_FREQUENCY-200.0);
                player.append(source);
                std::thread::sleep(std::time::Duration::from_millis(BEEP_DURATION));
            }
        }
    }

    pub fn play_malfunction(&self, volume: f32) {
        {
            let (_voice, _playing) = self.begin_sound();
            if let Ok(mut handle) = rodio::DeviceSinkBuilder::open_default_sink() {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(&handle.mixer());
                player.set_volume(volume);
                let source = rodio::source::SineWave::new(BEEP_FREQUENCY+400.0);
                player.append(source);
                std::thread::sleep(std::time::Duration::from_millis(BEEP_DURATION*8));
            }
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub enum Voice {
    Emily,
    Michael,
    Custom,
}

impl Voice {
    pub fn as_str(&self) -> &'static str {
        match self {
            Voice::Emily => "emily",
            Voice::Michael => "michael",
            Voice::Custom => "custom",
        }
    }

    pub fn from_str(voice: &str) -> Voice {
        match voice {
            "emily" => Voice::Emily,
            "michael" => Voice::Michael,
            "custom" => Voice::Custom,
            _ => Voice::Emily,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_voice_can_be_read_and_changed_while_a_sound_plays() {
        let board = SoundBoard::new(Voice::Emily);
        let (voice, playing) = board.begin_sound();
        assert_eq!(voice, Voice::Emily);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut other = board.clone();
        std::thread::spawn(move || {
            _ = other.change_voice(Voice::Michael);
            _ = tx.send(other.get_voice());
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(Voice::Michael), "not held up by the sound");
        // Another sound does wait for this one.
        assert!(board.playing.try_lock().is_err());
        drop(playing);
        assert_eq!(board.begin_sound().0, Voice::Michael);
    }
}
