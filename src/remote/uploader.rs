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

use std::{collections::HashMap, sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex}, time::{Duration, Instant}};

use serde::Serialize;

use crate::{control::{Control, socket::write_uploader_status}, database::{Database, sqlite}, defaults, network::api, objects::read, remote::uploader::info::UploadInfo};
use crate::remote::remote_util::{self, NUMBER_READS_PER_UPLOAD};

pub mod info;

/// Upload as soon as this many new reads have come in, without waiting for the
/// upload interval.
pub const UPLOAD_READ_THRESHOLD: usize = 25;

/// Most reads sent to one API in one pass. When there are more (say, an API just
/// turned on catching up), the next pass starts straight away, so a stop never
/// waits on a long backlog.
pub const MAX_READS_PER_PASS: usize = 20 * NUMBER_READS_PER_UPLOAD;

/// Where the next pass for an API starts: every read with an id up to this one has
/// been sent to it, or turned down by it. Keyed by API id, URI and key, since
/// changing the URI or key starts that API over.
type Cursors = HashMap<(i64, String, String), i64>;

fn cursor_key(api: &api::Api) -> (i64, String, String) {
    (api.id(), String::from(api.uri()), String::from(api.token()))
}

/// The cursor after a pass over `sent` (in id order): just before the first read
/// that was neither uploaded nor turned down, or the last read if all were.
fn next_cursor(sent: &[read::Read], outcome: &remote_util::UploadOutcome, current: i64) -> i64 {
    let done: std::collections::HashSet<i64> = outcome.uploaded.iter().chain(outcome.rejected.iter()).map(|r| r.id()).collect();
    match sent.iter().find(|r| !done.contains(&r.id())) {
        Some(first_left) => (first_left.id() - 1).max(current),
        None => sent.last().map(|r| r.id()).unwrap_or(current).max(current),
    }
}

/// Marks the uploader stopped if its thread panics, so its status doesn't stay
/// Running with nothing running.
struct StopOnPanic<'a>(&'a Uploader);

impl Drop for StopOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut status = self.0.status.lock().unwrap_or_else(|e| e.into_inner());
            *status = Status::Stopped;
            drop(status);
            if let Ok(mut inf) = self.0.info.lock() {
                inf.update_status(Status::Stopped, 0);
            }
            println!("Auto upload stopped after an error.");
        }
    }
}

/// What the upload loop is waiting on between uploads.
#[derive(Default)]
struct WaitState {
    /// New reads since the last upload started.
    new_reads: usize,
    /// Set to stop waiting right away (e.g. when stopping).
    wake: bool,
}

type Waiter = (Mutex<WaitState>, std::sync::Condvar);

fn add_new_reads(waiter: &Waiter, count: usize) {
    let (lock, cvar) = waiter;
    if let Ok(mut state) = lock.lock() {
        state.new_reads += count;
        if state.new_reads >= UPLOAD_READ_THRESHOLD {
            cvar.notify_one();
        }
    }
}

/// Waits until `interval` is up, UPLOAD_READ_THRESHOLD new reads have come in,
/// or the uploader is woken (e.g. to stop), whichever comes first.
fn wait_for_next_upload(waiter: &Waiter, interval: Duration) {
    let deadline = Instant::now() + interval;
    let (lock, cvar) = waiter;
    if let Ok(mut state) = lock.lock() {
        while !state.wake && state.new_reads < UPLOAD_READ_THRESHOLD {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = match cvar.wait_timeout(state, left) {
                Ok((s, _)) => s,
                Err(_) => break,
            };
        }
    }
}

#[cfg(test)]
mod tests;

#[derive(Clone, PartialEq, Serialize, Debug)]
pub enum Status {
    Running,
    Stopping,
    Stopped,
    Unknown
}

pub struct Uploader {
    server_keepalive: Arc<Mutex<bool>>,
    /// Number of the run that should be going; stop() and each new run change
    /// it, so an older run knows to finish.
    generation: Arc<AtomicU64>,
    /// Held by the run in progress, so a new run waits for the old one to finish.
    run_lock: Arc<Mutex<()>>,
    sqlite: Arc<Mutex<sqlite::SQLite>>,
    status: Arc<Mutex<Status>>,
    control_sockets: crate::control::client::ControlSockets,
    control: Arc<Mutex<Control>>,
    waiter: Arc<Waiter>,
    info: Arc<Mutex<UploadInfo>>,
}

impl Uploader {
    pub fn new(
        keepalive: Arc<Mutex<bool>>,
        sqlite: Arc<Mutex<sqlite::SQLite>>,
        control_sockets: crate::control::client::ControlSockets,
        control: Arc<Mutex<Control>>,
        info: Arc<Mutex<UploadInfo>>,
    ) -> Uploader {
        Uploader {
            server_keepalive: keepalive,
            generation: Arc::new(AtomicU64::new(0)),
            run_lock: Arc::new(Mutex::new(())),
            sqlite,
            status: Arc::new(Mutex::new(Status::Stopped)),
            control_sockets,
            control,
            waiter: Arc::new((Mutex::new(WaitState::default()), std::sync::Condvar::new())),
            info,
        }
    }

    pub fn status(&self) -> Status {
        let mut output = Status::Unknown;
        if let Ok(stat) = self.status.lock() {
            output = stat.clone();
        }
        output
    }

    pub fn running(&self) -> bool {
        let mut output = false;
        if let Ok(r) = self.status.lock() {
            output = Status::Running == *r
        }
        output
    }

    pub fn stop(&self) {
        // Ends the current run (and any run still waiting to start).
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut r) = self.status.lock() {
            // With no run going there's nothing to finish stopping, so it would have
            // said "stopping" for good.
            *r = match *r {
                Status::Running | Status::Stopping => Status::Stopping,
                Status::Stopped | Status::Unknown => Status::Stopped,
            };
        }
        // let everyone know we're stopping
        self.update_control_socks(0);
        // stop waiting for the upload interval so the loop can exit
        self.wake();
    }

    /// Stops uploading, along with a start still waiting for the last run to finish. Returns
    /// false if there was nothing to stop. Before, a stop asked for during that wait was
    /// turned down as "not running", and uploading then started anyway.
    pub fn cancel(&self) -> bool {
        let going = matches!(self.status(), Status::Running | Status::Stopping);
        self.stop();
        going
    }

    /// Wakes the upload loop now instead of at the end of the upload interval.
    pub fn wake(&self) {
        let (lock, cvar) = &*self.waiter;
        if let Ok(mut state) = lock.lock() {
            state.wake = true;
            cvar.notify_one();
        }
    }

    /// Tells the uploader new reads came in. It uploads once UPLOAD_READ_THRESHOLD
    /// have arrived, or when the upload interval is up, whichever comes first.
    pub fn notify_reads(&self, count: usize) {
        add_new_reads(&self.waiter, count);
    }

    pub fn run(&self) {
        // This run replaces any earlier one: that one sees the change and finishes,
        // and this one waits for it, so only one ever uploads.
        let my_run = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.wake();
        // A run that panicked leaves the lock poisoned; that run is over, so carry on.
        let _running = self.run_lock.lock().unwrap_or_else(|e| e.into_inner());
        let _stop_on_panic = StopOnPanic(self);
        if self.generation.load(Ordering::SeqCst) != my_run {
            // Stopped, or replaced by a newer run, while waiting. If it was a stop,
            // the earlier run may already be gone, so finish the stop here (a newer
            // run sets Running itself).
            let mut stopped = false;
            if let Ok(mut r) = self.status.lock() {
                if *r == Status::Stopping {
                    *r = Status::Stopped;
                    stopped = true;
                }
            }
            if stopped {
                self.update_control_socks(0);
            }
            return;
        }
        if let Ok(mut r) = self.status.lock() {
            *r = Status::Running;
        }
        // let everyone know we're running
        self.update_control_socks(0);
        let http_client: reqwest::blocking::Client;
        match remote_util::http_client(Duration::from_secs(5)) {
            Ok(client) => {
                http_client = client;
            },
            Err(_) => {
                if let Ok(mut r) = self.status.lock() {
                    *r = Status::Stopped;
                    // let everyone know we're stopped
                }
                self.update_control_socks(0);
                println!("Unable to get our http client. Auto upload terminating.");
                return;
            },
        }
        // Consecutive failed upload requests for each Remote API, by API id.
        let mut failures: HashMap<i64, usize> = HashMap::new();
        let mut cursors: Cursors = HashMap::new();
        let mut warned_no_api = false;
        // Stop between requests once this run is stopped, replaced, or portal is shutting down.
        let keep_going = || {
            self.generation.load(Ordering::SeqCst) == my_run
                && self.server_keepalive.lock().map(|ka| *ka).unwrap_or(false)
        };
        // work loop
        loop {
            // Reads that arrive from here on count toward the next upload. Before the
            // checks below, so a stop that comes after them still ends the wait.
            if let Ok(mut state) = self.waiter.0.lock() {
                state.new_reads = 0;
                state.wake = false;
            }
            // exit our loop if this run was stopped or replaced by a newer one
            if self.generation.load(Ordering::SeqCst) != my_run {
                break;
            }
            // exit our loop and terminate if server is shutting down
            if let Ok(ka) = self.server_keepalive.lock() {
                if *ka == false {
                    break;
                }
            } else {
                println!("Unable to grab server keep alive mutex. Exiting.");
                break;
            }
            let mut apis: Vec<api::Api> = Vec::new();
            if let Ok(sq) = self.sqlite.lock() {
                match sq.get_apis() {
                    Ok(all) => {
                        apis = all.into_iter().filter(|a| {
                            (a.kind() == api::API_TYPE_CHRONOKEEP_REMOTE || a.kind() == api::API_TYPE_CHRONOKEEP_REMOTE_SELF) && a.enabled()
                        }).collect();
                    },
                    Err(e) => {
                        println!("Unable to get apis: {e}");
                    }
                }
            }
            // Keep running with no API turned on; uploads start once one is.
            if apis.is_empty() {
                if !warned_no_api {
                    println!("No remote API turned on. Waiting for one.");
                    warned_no_api = true;
                }
            } else {
                warned_no_api = false;
            }
            failures.retain(|id, _| apis.iter().any(|a| a.id() == *id));
            cursors.retain(|key, _| apis.iter().any(|a| cursor_key(a) == *key));
            // APIs that are working go first, so one that's down doesn't hold them up.
            apis.sort_by_key(|a| failures.get(&a.id()).copied().unwrap_or(0));
            // Set when an API has more reads waiting than one pass sends.
            let mut more_waiting = false;
            for api in &apis {
                if !keep_going() {
                    break;
                }
                // Each API gets the reads saved while uploading to it was on that it hasn't
                // been sent yet, so one that was down catches up on everything it missed.
                let key = cursor_key(api);
                let cursor = cursors.get(&key).copied().unwrap_or(0);
                let mut to_upload: Vec<read::Read> = Vec::new();
                if let Ok(sq) = self.sqlite.lock() {
                    match sq.get_reads_not_uploaded_to_after(api.id(), cursor, MAX_READS_PER_PASS) {
                        Ok(reads) => to_upload = reads,
                        Err(e) => println!("Error getting reads to upload to {}: {e}", api.nickname()),
                    }
                }
                if to_upload.is_empty() {
                    failures.remove(&api.id());
                    continue;
                }
                let full_pass = to_upload.len() >= MAX_READS_PER_PASS;
                println!("Uploading {} reads to {} at {}", to_upload.len(), api.nickname(), api.uri());
                let still_going = || keep_going() && remote_util::still_wanted(&self.sqlite, api);
                let outcome = remote_util::upload_reads_to(&http_client, api, &to_upload, &still_going);
                println!("Uploaded {} reads to {} at {}. Error count: {}", outcome.uploaded.len(), api.nickname(), api.uri(), outcome.errors);
                if let Ok(mut inf) = self.info.lock() {
                    inf.add_errors(outcome.errors);
                }
                let recorded = outcome.uploaded.is_empty() || remote_util::record_uploaded(&self.sqlite, api, &outcome.uploaded);
                if !outcome.rejected.is_empty() {
                    println!("{} turned down {} reads. They'll be sent again when portal next starts.", api.nickname(), outcome.rejected.len());
                }
                // Only move on once what was sent is recorded, so nothing is skipped.
                if recorded {
                    cursors.insert(key, next_cursor(&to_upload, &outcome, cursor));
                }
                if outcome.stopped && outcome.errors > 0 {
                    *failures.entry(api.id()).or_insert(0) += outcome.errors;
                } else {
                    failures.remove(&api.id());
                    // Not when the pass couldn't be recorded: the cursor didn't move, so
                    // going straight on would send the same reads again with no pause.
                    more_waiting |= full_pass && !outcome.stopped && recorded;
                }
                self.update_control_socks(failures.values().sum());
            }
            // A failing API that's turned off, removed or has nothing left to be sent isn't
            // failing any more. Before, its errors stayed until another API was sent reads, so
            // the screen went on showing an upload error.
            let errors: usize = failures.values().sum();
            if self.info.lock().map(|i| i.errors != errors).unwrap_or(false) {
                self.update_control_socks(errors);
            }
            if more_waiting {
                // Carry on straight away with the rest.
                continue;
            }
            let mut upload_pause: u64 = defaults::DEFAULT_UPLOAD_INTERVAL;
            if let Ok(control) = self.control.lock() {
                upload_pause = control.upload_interval;
            }
            wait_for_next_upload(&self.waiter, Duration::from_secs(upload_pause.max(1)));
        } // end auto upload loop
        // Stopped, unless a newer run is taking over (it sets Running itself).
        let replaced = self.generation.load(Ordering::SeqCst) != my_run;
        if let Ok(mut r) = self.status.lock() {
            if !replaced || *r == Status::Stopping {
                *r = Status::Stopped;
            }
        }
        // let everyone know
        self.update_control_socks(0);
        println!("Auto upload of reads finished.")
    }

    fn update_control_socks(&self, err_count: usize) {
        // let all the control sockets know of our status
        let stat = self.status();
        for (_, sock) in crate::control::client::connected(&self.control_sockets) {
            _ = write_uploader_status(&sock, stat.clone());
        }
        if let Ok(mut inf) = self.info.lock() {
            inf.update_status(stat, err_count);
        }
    }
}
