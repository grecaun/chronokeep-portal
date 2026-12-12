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

use std::{collections::HashMap, sync::{Arc, Condvar, Mutex}, time::{Duration, Instant}};

use crate::{reader::zebra::TagData, sound_board};

pub struct Sounds {
    control: Arc<Mutex<super::Control>>,
    keepalive: Arc<Mutex<bool>>,
    sound_notifier: Arc<SoundNotifier>
}

/// Sounds waiting to be played.
#[derive(Default)]
struct Pending {
    beep: bool,
    /// The chips (and when) the beep was asked for, so they can be forgotten
    /// if no beep plays.
    beep_chips: Vec<(u128, Instant)>,
    sounds: Vec<SoundType>,
}

/// Tells the sound thread what to play. Requests are kept under the same lock
/// the sound thread waits on, so one made while a sound is playing is never missed.
pub struct SoundNotifier {
    pending: Mutex<Pending>,
    wake: Condvar,
    tag_list: Mutex<HashMap<u128, Instant>>,
}

pub enum SoundType {
    /// A short high tone, like after changing the volume on the screen.
    Success,
    Volume,
    Introduction,
    StartupFinished,
    StartupInProgress,
    CustomNotAvailable,
    Connected,
    Disconnected,
    Malfunction,
}

/// Whether to play the connected sound after starting every reader: at least one started and
/// none failed. Before, it played with no readers saved at all, and didn't when one of them
/// was already reading.
pub(crate) fn all_started(started: usize, failed: usize) -> bool {
    started > 0 && failed == 0
}

impl SoundNotifier {
    pub fn new() -> SoundNotifier {
        SoundNotifier {
            pending: Mutex::new(Pending::default()),
            wake: Condvar::new(),
            tag_list: Mutex::new(HashMap::new()),
        }
    }

    pub fn notify_tags(&self, tags: &Vec<TagData>, ignore: u16) {
        self.notify_tags_at(tags, ignore, Instant::now());
    }

    /// Beep times use the monotonic clock, so setting the system clock back
    /// doesn't mute chips that were already seen.
    fn notify_tags_at(&self, tags: &Vec<TagData>, ignore: u16, now: Instant) {
        let mut chips = Vec::new();
        let interval = Duration::from_secs(ignore as u64);
        let mut t_list = self.tag_list.lock().unwrap_or_else(|e| e.into_inner());
        for tag in tags {
            // Play a sound if we haven't seen the tag ever, or not within the beep interval.
            let quiet = t_list.get(&tag.tag()).is_some_and(|last| now.saturating_duration_since(*last) < interval);
            if !quiet {
                // Update the time we've played a sound.
                t_list.insert(tag.tag(), now);
                chips.push((tag.tag(), now));
            }
        }
        drop(t_list);
        if !chips.is_empty() {
            if let Ok(mut pending) = self.pending.lock() {
                pending.beep = true;
                pending.beep_chips.append(&mut chips);
            }
            self.wake.notify_all();
        }
    }

    /// Forgets that these chips beeped, so the next sighting beeps. A chip seen
    /// and marked again since is left alone.
    fn forget(&self, chips: &[(u128, Instant)]) {
        if chips.is_empty() {
            return;
        }
        let mut t_list = self.tag_list.lock().unwrap_or_else(|e| e.into_inner());
        for (chip, at) in chips {
            if t_list.get(chip) == Some(at) {
                t_list.remove(chip);
            }
        }
    }

    pub fn notify_one(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.beep = true;
        }
        self.wake.notify_all();
    }

    pub fn notify_custom(&self, sound: SoundType) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.sounds.push(sound);
        }
        self.wake.notify_all();
    }

    /// How many times the disconnected sound is waiting to be played.
    #[cfg(test)]
    pub fn disconnected_sounds(&self) -> usize {
        self.pending.lock().unwrap().sounds.iter().filter(|s| matches!(s, SoundType::Disconnected)).count()
    }

    /// Waits until there's something to play and takes it (no polling).
    fn take(&self) -> Option<Pending> {
        let guard = self.pending.lock().ok()?;
        let mut pending = self.wake.wait_while(guard, |p| !p.beep && p.sounds.is_empty()).ok()?;
        Some(std::mem::take(&mut *pending))
    }
}

impl Sounds {
    pub fn new(
        control: Arc<Mutex<super::Control>>,
        keepalive: Arc<Mutex<bool>>
    ) -> Sounds {
        Sounds {
            control,
            keepalive,
            sound_notifier: Arc::new(SoundNotifier::new())
        }
    }

    pub fn get_notifier(&self) -> Arc<SoundNotifier> {
        self.sound_notifier.clone()
    }

    pub fn run(&mut self) {
        let mut last_sound = Instant::now();
        let mut separation: u64 = sound_board::BEEP_SEPARATION + rand::random_range(0..sound_board::BEEP_SEP_RAND_MAX);
        // Whether the last beep reached the speaker, so a missing speaker is
        // logged once rather than on every chip.
        let mut speaker_ok = true;
        loop {
            if let Ok(ka) = self.keepalive.try_lock() {
                if *ka == false {
                    break
                }
            }
            let Some(pending) = self.sound_notifier.take() else {
                println!("Error waiting to play a sound.");
                break;
            };
            // Copy what's needed and let go of control before playing: each sound
            // plays to the end, and readers need control to process tags.
            let (play_sound, volume, board) = match self.control.lock() {
                Ok(control) => (control.play_sound, control.volume, control.sound_board.clone()),
                Err(_) => {
                    self.sound_notifier.forget(&pending.beep_chips);
                    continue
                },
            };
            if !play_sound {
                // Chips seen while sound is off beep when next seen with it on.
                self.sound_notifier.forget(&pending.beep_chips);
                continue;
            }
            let Pending { beep, beep_chips, sounds } = pending;
            // A sound that panics is logged and skipped, so beeps keep working.
            let played = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut beeped = true;
                // Beeps closer together than the separation are skipped on purpose.
                if beep && last_sound.elapsed() >= Duration::from_millis(separation) {
                    beeped = board.play_sound(volume);
                    last_sound = Instant::now();
                    separation = sound_board::BEEP_SEPARATION + rand::random_range(0..sound_board::BEEP_SEP_RAND_MAX);
                }
                play_all(&board, volume, sounds);
                beeped
            }));
            let beeped = match played {
                Ok(beeped) => beeped,
                Err(_) => {
                    println!("A sound failed to play.");
                    false
                }
            };
            if beep && !beeped {
                // Nothing was heard, so these chips beep when next seen.
                self.sound_notifier.forget(&beep_chips);
                if speaker_ok {
                    println!("Unable to beep: the speaker couldn't be opened.");
                }
            } else if beep && !speaker_ok {
                println!("Beeping again: the speaker is working.");
            }
            if beep {
                speaker_ok = beeped;
            }
        }
    }
}

fn play_all(board: &sound_board::SoundBoard, volume: f32, sounds: Vec<SoundType>) {
    for sound in sounds {
        match sound {
            SoundType::Success => board.play_success(volume),
            SoundType::Volume => board.play_volume(volume),
            SoundType::Introduction => board.play_introduction(volume),
            SoundType::StartupFinished => board.play_startup_finished(volume),
            SoundType::StartupInProgress => board.play_startup_in_progress(volume),
            SoundType::CustomNotAvailable => board.play_custom_not_available(volume),
            SoundType::Connected => board.play_connected(volume),
            SoundType::Disconnected => board.play_disconnected(volume),
            SoundType::Malfunction => board.play_malfunction(volume),
        }
    }
}

#[cfg(test)]
mod tests;
