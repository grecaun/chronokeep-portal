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

/// Uploads `reads` to `api`, returning the reads it took and the number of failed
/// requests. If the API has been `failing`, one batch is sent first, and the rest
/// only if that one works, so an API that's down costs one request a pass.
fn upload_to_api(
    http_client: &reqwest::blocking::Client,
    api: &api::Api,
    mut reads: Vec<read::Read>,
    failing: bool,
) -> (Vec<read::Read>, usize) {
    if !failing || reads.len() <= NUMBER_READS_PER_UPLOAD {
        return remote_util::upload_all_reads(http_client, api, reads);
    }
    let rest = reads.split_off(NUMBER_READS_PER_UPLOAD);
    let (mut uploaded, e_count) = remote_util::upload_all_reads(http_client, api, reads);
    if e_count > 0 {
        return (uploaded, e_count);
    }
    let (mut more, e_count) = remote_util::upload_all_reads(http_client, api, rest);
    uploaded.append(&mut more);
    (uploaded, e_count)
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
            *r = Status::Stopping
        }
        // let everyone know we're stopping
        self.update_control_socks(0);
        // stop waiting for the upload interval so the loop can exit
        self.wake();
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
        let _running = match self.run_lock.lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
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
        let mut warned_no_api = false;
        // work loop
        loop {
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
            // Reads that arrive from here on count toward the next upload.
            if let Ok(mut state) = self.waiter.0.lock() {
                state.new_reads = 0;
                state.wake = false;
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
            // APIs that are working go first, so one that's down doesn't hold them up.
            apis.sort_by_key(|a| failures.get(&a.id()).copied().unwrap_or(0));
            // Set when an API has more reads waiting than one pass sends.
            let mut more_waiting = false;
            for api in &apis {
                if self.generation.load(Ordering::SeqCst) != my_run {
                    break;
                }
                // Each API gets the reads it hasn't been sent yet, so one turned on
                // later (or that was down) catches up on everything it missed.
                let mut to_upload: Vec<read::Read> = Vec::new();
                if let Ok(sq) = self.sqlite.lock() {
                    match sq.get_reads_not_uploaded_to(api.id(), MAX_READS_PER_PASS) {
                        Ok(reads) => to_upload = reads,
                        Err(e) => println!("Error getting reads to upload to {}: {e}", api.nickname()),
                    }
                }
                if to_upload.is_empty() {
                    continue;
                }
                let full_pass = to_upload.len() >= MAX_READS_PER_PASS;
                let failing = failures.get(&api.id()).copied().unwrap_or(0) > 1;
                println!("Uploading {} reads to {} at {}", to_upload.len(), api.nickname(), api.uri());
                let (uploaded, e_count) = upload_to_api(&http_client, api, to_upload, failing);
                println!("Uploaded {} reads to {} at {}. Error count: {}", uploaded.len(), api.nickname(), api.uri(), e_count);
                if !uploaded.is_empty() {
                    if let Ok(mut sq) = self.sqlite.lock() {
                        if let Err(e) = sq.mark_reads_uploaded_to(api.id(), &uploaded) {
                            println!("Error updating uploaded reads: {e}");
                        }
                    }
                }
                if e_count > 0 {
                    *failures.entry(api.id()).or_insert(0) += e_count;
                } else {
                    failures.remove(&api.id());
                    more_waiting |= full_pass;
                }
                self.update_control_socks(failures.values().sum());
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
