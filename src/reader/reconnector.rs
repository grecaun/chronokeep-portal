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

use std::{sync::{Arc, Mutex}, thread::{self, JoinHandle}, time::{Duration, Instant}};

use crate::{control::{self, socket::{self, MAX_CONNECTED}, sound::SoundNotifier}, database::sqlite, notifier, processor::{self}, remote::uploader};

use super::ReaderStatus;

/// The pause between the first RECONNECT_ATTEMPTS attempts.
pub const WAITING_PERIOD_SECONDS: u64 = 1;
pub const RECONNECT_ATTEMPTS: i32 = 30;
/// The pause between attempts after that, for a reader that's off or unplugged for a while.
pub const LONG_WAITING_PERIOD_SECONDS: u64 = 30;
/// How long a connection attempt has to get the reader reading.
pub const CONNECT_WAIT_SECONDS: u64 = 15;

#[derive(Clone)]
pub struct Reconnector {
    readers: Arc<Mutex<Vec<super::Reader>>>,
    joiners: Arc<Mutex<Vec<JoinHandle<()>>>>,
    control_sockets: crate::control::client::ControlSockets,
    read_repeaters: Arc<Mutex<[bool;MAX_CONNECTED]>>,
    control: Arc<Mutex<control::Control>>,
    sqlite: Arc<Mutex<sqlite::SQLite>>,
    read_saver: Arc<processor::ReadSaver>,
    sound: Arc<SoundNotifier>,
    id: i64,
    count: i32,
    notifier: notifier::Notifier,
    uploader: Arc<uploader::Uploader>,
    /// The status of the connection this reconnector last made, to tell its own
    /// attempt apart from one someone else started.
    own_status: Option<Arc<Mutex<ReaderStatus>>>,
}


impl Reconnector {
    pub fn new(
        readers: Arc<Mutex<Vec<super::Reader>>>,
        joiners: Arc<Mutex<Vec<JoinHandle<()>>>>,
        control_sockets: crate::control::client::ControlSockets,
        read_repeaters: Arc<Mutex<[bool;MAX_CONNECTED]>>,
        control: Arc<Mutex<control::Control>>,
        sqlite: Arc<Mutex<sqlite::SQLite>>,
        read_saver: Arc<processor::ReadSaver>,
        sound: Arc<SoundNotifier>,
        id: i64,
        count: i32,
        notifier: notifier::Notifier,
        uploader: Arc<uploader::Uploader>
    ) -> Reconnector {
        Reconnector {
            readers,
            joiners,
            control_sockets,
            read_repeaters,
            control,
            sqlite,
            read_saver,
            sound,
            id,
            count,
            notifier,
            uploader,
            own_status: None,
        }
    }

    /// Starts the count of attempts over, once the reader is reading again.
    pub fn reset_attempts(&mut self) {
        self.count = 1;
    }

    /// True while trying to get a lost connection back, from the first attempt until the reader
    /// is reading again. Everyone has been told it was lost by then.
    pub fn retrying(&self) -> bool {
        self.count > 1
    }

    /// How long to wait before the next attempt.
    pub(crate) fn wait(&self) -> Duration {
        Duration::from_secs(if self.count > RECONNECT_ATTEMPTS {
            LONG_WAITING_PERIOD_SECONDS
        } else {
            WAITING_PERIOD_SECONDS
        })
    }

    /// Waits before the next attempt. A long wait ends early once there's nothing to reconnect, so it
    /// doesn't hold up portal shutting down.
    fn pause(&self) {
        let until = Instant::now() + self.wait();
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || !self.wanted() {
                return;
            }
            thread::sleep(left.min(Duration::from_secs(WAITING_PERIOD_SECONDS)));
        }
    }

    /// If the reader is still there and hasn't been stopped or started by someone else.
    fn wanted(&self) -> bool {
        let Ok(readers) = self.readers.lock() else { return false };
        readers.iter().find(|x| x.id() == self.id)
            .is_some_and(|x| !x.stop_requested() && !started_elsewhere(x, self.own_status.as_ref()))
    }

    /// Tries to connect to the reader again until it's reading, or it's stopped, removed or
    /// started by someone else. The readers list is locked only while connecting, never while
    /// waiting, so everything else that uses it keeps working.
    pub fn run(mut self) {
        // Carrying on from an attempt that connected but then failed. Before, only an attempt
        // that couldn't connect at all was followed by a pause, so a reader that answered
        // but refused (one still holding the old connection, say) used up every attempt in
        // a few seconds and was given up on.
        if self.count > 1 {
            self.pause();
        }
        loop {
            println!("Attempting to reconnect to reader. Attempt {0}.", self.count);
            match self.attempt() {
                Attempt::Reading => {
                    println!("Sending reader updates to connected sockets.");
                    if let Ok(readers) = self.readers.lock() {
                        for (_, sock) in crate::control::client::connected(&self.control_sockets) {
                            _ = socket::write_reader_list(&sock, &readers);
                        }
                    }
                    return;
                },
                Attempt::HandedOff => return,
                Attempt::Failed => {
                    self.count = self.count.saturating_add(1);
                    self.pause();
                },
            }
        }
    }

    fn attempt(&mut self) -> Attempt {
        let status = {
            let Ok(mut readers) = self.readers.lock() else { return Attempt::HandedOff };
            let Some(ix) = readers.iter().position(|x| x.id() == self.id) else {
                // The reader was removed; nothing to reconnect.
                return Attempt::HandedOff
            };
            if readers[ix].stop_requested() {
                println!("Reader {} was stopped; not reconnecting.", readers[ix].nickname());
                return Attempt::HandedOff
            }
            if started_elsewhere(&readers[ix], self.own_status.as_ref()) {
                println!("Reader {} was started again while waiting to reconnect.", readers[ix].nickname());
                return Attempt::HandedOff
            }
            let mut old_reader = readers.remove(ix);
            println!("Reconnecting to reader {}.", old_reader.nickname());
            old_reader.set_control_sockets(self.control_sockets.clone());
            old_reader.set_readers(self.readers.clone());
            old_reader.set_read_repeaters(self.read_repeaters.clone());
            old_reader.set_uploader(self.uploader.clone());
            // Takes over if this connection fails partway, carrying on the count.
            let reconnector = Reconnector::new(
                self.readers.clone(),
                self.joiners.clone(),
                self.control_sockets.clone(),
                self.read_repeaters.clone(),
                self.control.clone(),
                self.sqlite.clone(),
                self.read_saver.clone(),
                self.sound.clone(),
                self.id,
                self.count.saturating_add(1),
                self.notifier.clone(),
                self.uploader.clone(),
            );
            println!("Initializing reader.");
            let result = old_reader.connect(
                &self.sqlite,
                &self.control,
                &self.read_saver,
                self.sound.clone(),
                Some(reconnector),
                self.notifier.clone(),
            );
            let status = old_reader.status.clone();
            self.own_status = Some(status.clone());
            // Back where it was: before, it went to the end, so the order on the screen and
            // in the app changed with every reconnect.
            readers.insert(ix, old_reader);
            match result {
                Ok(j) => {
                    if let Ok(mut join) = self.joiners.lock() {
                        join.push(j);
                    }
                },
                Err(e) => {
                    println!("Error connecting to reader: {e}");
                    return Attempt::Failed;
                }
            }
            status
        };
        // Wait for the whole connect sequence, which can take a few seconds.
        let deadline = Instant::now() + Duration::from_secs(CONNECT_WAIT_SECONDS);
        loop {
            let current = status.lock().map(|s| s.clone()).unwrap_or(ReaderStatus::Unknown);
            match current {
                ReaderStatus::Connected => return Attempt::Reading,
                // The reading thread has ended. If it errored, its own reconnector
                // (handed over above) tries again.
                ReaderStatus::Errored | ReaderStatus::Disconnected => return Attempt::HandedOff,
                _ => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                },
            }
        }
        println!("Reader didn't finish connecting within {CONNECT_WAIT_SECONDS} seconds.");
        if let Ok(mut readers) = self.readers.lock() {
            if let Some(reader) = readers.iter_mut().find(|x| x.id() == self.id) {
                // Not disconnect(): that would count as being asked to stop.
                reader.drop_connection();
            }
        }
        Attempt::Failed
    }
}

/// True when the reader is connecting or reading on a connection this reconnector
/// didn't make: someone started it while the reconnector was waiting.
pub(crate) fn started_elsewhere(reader: &super::Reader, own_status: Option<&Arc<Mutex<ReaderStatus>>>) -> bool {
    let ours = own_status.is_some_and(|s| Arc::ptr_eq(s, &reader.status));
    !ours && reader.is_busy() == Some(true)
}

enum Attempt {
    Reading,
    /// Nothing more for this reconnector to do.
    HandedOff,
    Failed,
}
