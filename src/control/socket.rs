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

use std::{env, io::{ErrorKind, Read}, net::{Shutdown, SocketAddr, TcpListener, TcpStream}, sync::{Arc, Mutex, MutexGuard}, thread::{self, JoinHandle}, time::{Duration, Instant, SystemTime}};
#[cfg(target_os = "linux")]
use crate::buttons::Buttons;
#[cfg(target_os = "linux")]
use crate::battery;
#[cfg(target_os = "linux")]
use crate::{screen::CharacterDisplay};

use chrono::{DateTime, Local, TimeZone, Utc};
use socket2::{Socket, Type, Protocol, Domain};

use crate::{control::{client::{self, Client}, exit, SETTING_AUTO_REMOTE, SETTING_PORTAL_NAME, socket::requests::AutoUploadQuery, sound::{self, SoundType}}, database::{Database, sqlite}, network::api::{self, Api}, notifier::{self, Notifier}, objects::{read, setting::{self, Setting}}, processor, reader::{self, MAX_ANTENNAS, auto_connect, reconnector::Reconnector, zebra}, remote::{self, heartbeat::Heartbeat, remote_util, uploader::{self, Uploader, info::UploadInfo}}, sound_board::Voice};

use self::notifications::APINotification;

use super::{sound::SoundNotifier, zero_conf::ZeroConf};

pub mod requests;
pub mod responses;
pub mod errors;
pub mod notifications;

// Four for control programs such as Chronokeep desktop, plus two for the built-in web page.
pub const MAX_CONNECTED: usize = 6;
pub const CONNECTION_TYPE: &str = "chrono_portal";
pub const CONNECTION_VERS: usize = 1;

pub const CONNECTION_CHANGE_PAUSE: u64 = 500;

pub const READ_TIMEOUT_SECONDS: u64 = 5;
pub const KEEPALIVE_INTERVAL_SECONDS: u64 = 30;

pub const UPDATE_SCRIPT_ENV: &str = "PORTAL_UPDATE_SCRIPT";

pub const JSON_START_CHAR: char = '{';
pub const JSON_END_CHAR: char = '}';

pub fn control_loop(
    sqlite: Arc<Mutex<sqlite::SQLite>>,
    control: &Arc<Mutex<super::Control>>,
    keepalive: Arc<Mutex<bool>>,
    quick: bool
) {
    // Joiners are join handles for threads we spin up.
    let joiners: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
    // Readers are chip readers that are saved.  They may be connected or reading as well.
    let readers: Arc<Mutex<Vec<reader::Reader>>> = Arc::new(Mutex::new(Vec::new()));

    // Control sockets are sockets that are connected and should be relayed any changes in settings / readers / apis
    // when another socket changes/deletes/adds something. -- Last spot is reserved for localhost to send shutdown command
    let control_sockets: crate::control::client::ControlSockets = Arc::new(Mutex::new(Default::default()));
    // Read repeaters are sockets that want reads to be sent to them as they're being saved.
    let read_repeaters: Arc<Mutex<[bool;MAX_CONNECTED]>> = Arc::new(Mutex::new([false;MAX_CONNECTED]));
    
    // Our control port will be semi-random at the start to try to ensure we don't try to get a port in use.
    let control_port = get_available_port();

    let socket = match Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)) {
        Ok(sock) => sock,
        Err(e) => {
            println!("Error creating socket to listen to: {e}");
            return
        }
    };

    let address: SocketAddr = match format!("0.0.0.0:{control_port}").parse() {
        Ok(addr) => addr,
        Err(e) => {
            println!("Error getting address: {e}");
            return
        }
    };

    let address = address.into();
    // on windows specifically, SO_REUSEADDR must be set before bind or
    // it does not work
    match socket.set_reuse_address(true) {
        Ok(_) => {}
        Err(e) => {
            println!("Unable to set SO_REUSEADDR to true: {e}");
            return
        }
    }
    match socket.bind(&address) {
        Ok(_) => {
            println!("Control socket successfully bound.");
        }
        Err(e) => {
            println!("Error binding control socket: {e}");
            return
        }
    }
    match socket.listen(512) {
        Ok(_) => {},
        Err(e) => {
            println!("Socket Listen call failed: {e}");
            return
        }
    }
    let _ = socket.set_read_timeout(Some(Duration::from_secs(READ_TIMEOUT_SECONDS)));
    let listener: TcpListener = socket.into();

    // create our zero configuration udp socket struct
    match ZeroConf::new(
        sqlite.clone(),
        &control_port,
        keepalive.clone()
    ) {
        Ok(zero) => {
            // then start the thread and push the join handle to our bunch of handles
            let z_joiner = thread::spawn(move|| {
                zero.run_loop();
            });
            if let Ok(mut j) = joiners.lock() {
                j.push(z_joiner);
            } else {
                println!("Unable to get joiners lock.");
            }
        },
        // Reading chips matters more than being found on the network. Before, portal
        // stopped here.
        Err(e) => println!("Error getting zero conf: {e}. Carrying on, but apps won't be able to find this portal."),
    }

    // Serve the web page. It talks to the portal through this control socket,
    // which is already listening, so it can connect whenever it's ready.
    crate::web::start(control_port, keepalive.clone(), sqlite.clone(), control.clone());

    // Get all known readers so we can work on them later.
    match sqlite.lock() {
        Ok(sq) => {
            match sq.get_readers() {
                Ok(mut r) => {
                    if let Ok(mut reads) = readers.lock() {
                        reads.append(&mut r);
                    }
                },
                Err(e) => {
                    println!("Error getting readers mutex. {e}");
                    return
                },
            }
        }
        Err(e) => {
            println!("Error getting database mutex. {e}");
            return
        },
    }

    // start a thread to play sounds if we are told we want to
    let mut sound = sound::Sounds::new(
        control.clone(),
        keepalive.clone()
    );
    let sound_notifier = sound.get_notifier();
    thread::spawn(move || {
        sound.run();
    });

    // start a thread to save reads from a reader so we don't tie up the readers when auto uploading
    // Kept apart from the other threads: it's stopped last, once readers have
    // handed over their final reads.
    let read_saver = Arc::new(processor::ReadSaver::new(
        sqlite.clone(),
    ));
    let z_read_saver = read_saver.clone();
    let read_saver_thread = thread::spawn(move|| {
        z_read_saver.start();
    });

    // Start a thread to enable notifications.
    let notifier = Notifier::new(keepalive.clone(), control.clone());
    let mut t_notifier = notifier.clone();
    let n_joiner = thread::spawn(move|| {
        t_notifier.run();
    });
    if let Ok(mut j) = joiners.lock() {
        j.push(n_joiner);
    }
    
    // Create an object for tracking upload status/errors.
    let upload_info = Arc::new(Mutex::new(UploadInfo::new(uploader::Status::Unknown, 0, 0)));

    // create our reads uploader struct for auto uploading if the user wants to
    let uploader = Arc::new(uploader::Uploader::new(keepalive.clone(), sqlite.clone(), control_sockets.clone(), control.clone(), upload_info.clone()));
    let mut auto_upload = false;
    if let Ok(control) = control.lock() {
        auto_upload = control.auto_remote;
    };
    if auto_upload == true {
        println!("Starting auto upload thread.");
        let t_uploader = uploader.clone();
        let t_joiner = thread::spawn(move|| {
            t_uploader.run();
        });
        if let Ok(mut j) = joiners.lock() {
            j.push(t_joiner);
        }
    } else {
        if let Ok(mut info) = upload_info.lock() {
            info.update_status(uploader::Status::Stopped, 0);
        }
    }

    // create the auto connector for automatically connecting to readers
    let ac_state = Arc::new(Mutex::new(auto_connect::State::Unknown));
    let mut auto_connector = auto_connect::AutoConnector::new(
        keepalive.clone(),
        ac_state.clone(),
        readers.clone(),
        joiners.clone(),
        control_sockets.clone(),
        read_repeaters.clone(),
        control.clone(),
        sqlite.clone(),
        read_saver.clone(),
        sound_notifier.clone(),
        notifier.clone(),
        uploader.clone(),
    );
    // start a thread to automatically connect to readers
    thread::spawn(move|| {
        auto_connector.run(quick);
    });

    // Check if we can start a screen
    #[cfg(target_os = "linux")]
    {
        let screen: Arc<Mutex<Option<CharacterDisplay>>> = Arc::new(Mutex::new(None));
        println!("Checking if there's a screen to display information on.");
        if let Ok(screen_bus) = std::env::var("PORTAL_SCREEN_BUS") {
            let bus: u8 = screen_bus.parse().unwrap_or(255);
            if bus < 50 {
                println!("Screen bus is {bus}.");
                if let Ok(mut screen) = screen.lock() {
                    let mut new_screen = CharacterDisplay::new(
                        keepalive.clone(),
                        control.clone(),
                        readers.clone(),
                        sqlite.clone(),
                        control_sockets.clone(),
                        read_repeaters.clone(),
                        ac_state.clone(),
                        read_saver.clone(),
                        sound_notifier.clone(),
                        joiners.clone(),
                        control_port,
                        notifier.clone(),
                        uploader.clone(),
                        upload_info.clone(),
                    );
                    *screen = Some(new_screen.clone());
                    thread::spawn(move|| {
                        new_screen.run(bus);
                    });
                }
                // Start buttons
                println!("Starting button thread.");
                let btns = Buttons::new(
                    screen.clone(), 
                    keepalive.clone()
                );
                thread::spawn(move|| {
                    btns.run();
                });
            }
        }
    }

    // Watch the CPU temperature. This stops by itself where there's no temperature to read.
    let mut temp_check = crate::temperature::Checker::new(keepalive.clone(), control.clone(), notifier.clone(), control_sockets.clone(), sqlite.clone());
    let t_joiner = thread::spawn(move|| {
        temp_check.run();
    });
    if let Ok(mut j) = joiners.lock() {
        j.push(t_joiner);
    }

    // Start our code to check the battery level.
    #[cfg(target_os = "linux")]
    let mut bat_check = battery::Checker::new(keepalive.clone(), control.clone(), notifier.clone(), control_sockets.clone(), sqlite.clone());
    #[cfg(target_os = "linux")]
    let b_joiner = thread::spawn(move|| {
        #[cfg(target_os = "linux")]
        bat_check.run();
    });
    #[cfg(target_os = "linux")]
    if let Ok(mut j) = joiners.lock() {
        j.push(b_joiner);
    }

    // Set control sockets & readers on all the readers.
    if let Ok(mut u_readers) = readers.lock() {
        for reader in u_readers.iter_mut() {
            reader.set_control_sockets(control_sockets.clone());
            reader.set_readers(readers.clone());
            reader.set_uploader(uploader.clone());
        }
    }

    // play a sound to let the user know we've booted up fully and can accept control connections
    // The control lock isn't held while it plays, since readers and clients need it.
    let started = control.lock().ok().filter(|c| c.play_sound).map(|c| (c.sound_board.clone(), c.volume));
    if let Some((board, volume)) = started {
        board.play_started(volume);
    }

    let date_time: DateTime<Local> = SystemTime::now().into();
    notifier.send_notification(notifier::Notification::Start, format!("{}", date_time.format("%Y/%m/%d %T")));

    let heartbeat: Arc<Heartbeat> = Arc::new(Heartbeat::new(control.clone(), sqlite.clone(), readers.clone(), upload_info.clone()));
    let heartbeat_thread = remote::heartbeat::spawn(heartbeat.clone());

    loop {
        if let Ok(ka) = keepalive.lock() {
            if *ka == false {
                break;
            }
        } else {
            println!("Error getting keep alive mutex. Exiting.");
            break;
        }
        match listener.accept() {
            Ok((stream, addr)) => {
                // set read_timeout for stream so we don't always block the entire time
                match stream.set_read_timeout(Some(Duration::from_secs(READ_TIMEOUT_SECONDS))) {
                    Ok(_) => (),
                    Err(e) => {
                        println!("Error setting read timeout: {e}");
                    }
                }
                println!("New connection: {}", addr);
                let t_stream = match stream.try_clone() {
                    Ok(st) => st,
                    Err(e) => {
                        println!("Error cloning stream. {e}");
                        continue
                    }
                };
                let t_keepalive = keepalive.clone();
                let t_control = control.clone();
                let t_readers = readers.clone();
                let t_joiners = joiners.clone();
                let t_read_repeaters = read_repeaters.clone();
                let t_sqlite = sqlite.clone();
                let t_control_sockets = control_sockets.clone();
                let t_uploader = uploader.clone();
                let t_ac_state = ac_state.clone();
                let t_sound_notifier = sound_notifier.clone();
                let t_read_saver = read_saver.clone();
                let t_notifier = notifier.clone();

                let mut placed = MAX_CONNECTED + 2;
                // Writes to this client go through its own writer thread (with a write timeout).
                if let Ok(c_sock) = Client::new(&stream) {
                    if let Ok(mut c_sockets) = control_sockets.lock() {
                        for i in 0..(MAX_CONNECTED + 1) {
                            if c_sockets[i].is_none() && i < MAX_CONNECTED {
                                c_sockets[i] = Some(c_sock.clone());
                                placed = i;
                                break;
                            // Index MAX_CONNECTED is reserved for the system to tell itself to stop running in case of 
                            // power failure or some other reason the system needs to shut itself off.
                            } else if i == MAX_CONNECTED && addr.ip().is_loopback() && c_sockets[MAX_CONNECTED].is_none() {
                                c_sockets[i] = Some(c_sock.clone());
                                placed = i;
                                break;
                            }
                        }
                    }
                    if placed <= MAX_CONNECTED {
                        let l_joiner = thread::spawn(move|| {
                            handle_stream(
                                placed,
                                t_stream,
                                c_sock,
                                t_keepalive,
                                t_control,
                                &control_port,
                                t_readers,
                                t_joiners,
                                t_read_repeaters,
                                t_control_sockets,
                                t_sqlite,
                                t_uploader,
                                t_ac_state,
                                t_read_saver,
                                t_sound_notifier,
                                t_notifier,
                            );
                        });
                        if let Ok(mut j) = joiners.lock() {
                            // Drop threads that have already finished (closed connections)
                            // so the list doesn't grow with every connection.
                            j.retain(|h| !h.is_finished());
                            j.push(l_joiner);
                        } else {
                            println!("Unable to get joiners lock.");
                        }
                    } else {
                        _ = write_error(&c_sock, errors::Errors::TooManyConnections);
                        c_sock.end();
                    }
                } else {
                    println!("Unable to set up writing to the new connection.");
                }
            },
            Err(e) => {
                if e.kind() != ErrorKind::WouldBlock {
                    println!("Connection failed. {e}");
                    // Some errors (too many open files) come back at once, every time, so
                    // trying again straight away would use a whole CPU core.
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
    println!("Shutting down control thread.");
    // Queue the shutdown notifications first so the notifier sends them before it stops.
    let date_time: DateTime<Local> = SystemTime::now().into();
    notifier.send_notification(notifier::Notification::Shutdown, format!("{}", date_time.format("%Y/%m/%d %T")));
    notifier.send_remote_notification(APINotification::ShuttingDown, &sqlite);
    // The notifier sends everything queued, these included, then stops.
    notifier.stop();
    // Stop heartbeats so none go out while shutting down. This waits for at
    // most one request already in progress.
    heartbeat.stop();
    _ = heartbeat_thread.join();
    // Then one last one saying why, unless the program is stopping because something broke.
    let requested = keepalive.lock().map(|ka| !*ka).unwrap_or(false);
    if let (true, Ok(action)) = (requested, control.lock().map(|c| c.exit_action)) {
        let last = heartbeat.finish(action.reason());
        if let Ok(mut j) = joiners.lock() {
            j.push(last);
        }
    }
    if uploader.running() {
        uploader.stop();
    }
    println!("Stopping readers.");
    if let Ok(mut r) = readers.lock() {
        for reader in r.iter_mut() {
            _ = reader.disconnect();
        }
    }
    // Reader threads save their remaining reads as they exit; the other threads
    // (uploader, notifier, ...) stop on their own now that keepalive is off.
    println!("Waiting for threads to stop.");
    if !join_all(&joiners, THREAD_STOP_WAIT) {
        println!("Some threads didn't stop within {} seconds; continuing shutdown.", THREAD_STOP_WAIT.as_secs());
    }
    // Readers are done, so everything they handed over is queued; save it.
    read_saver.stop();
    if !join_all(&Arc::new(Mutex::new(vec![read_saver_thread])), THREAD_STOP_WAIT) {
        println!("Read saver didn't stop within {} seconds.", THREAD_STOP_WAIT.as_secs());
    }
    // Tell any client whose thread didn't stop in time, then give their writer threads a moment to
    // send that before the connections close.
    let clients = client::connected(&control_sockets);
    let time = Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S").to_string();
    for (_, sock) in &clients {
        _ = write_notification(sock, &APINotification::ShuttingDown, &time);
        _ = write_disconnect(sock);
        sock.end();
    }
    for (_, sock) in &clients {
        sock.finish(CLIENT_FINISH_WAIT);
    }
    println!("Finished control thread shutdown.");
}

/// Sends reads to every client that asked for new reads. The clients are copied
/// out first, so no lock is held while sending; a client that can't take them
/// is disconnected and unsubscribed. Returns false if any client failed.
pub fn broadcast_reads(
    control_sockets: &client::ControlSockets,
    read_repeaters: &Arc<Mutex<[bool;MAX_CONNECTED]>>,
    reads: &Vec<read::Read>,
) -> bool {
    let wanted: [bool; MAX_CONNECTED] = match read_repeaters.lock() {
        Ok(r) => *r,
        Err(_) => return false,
    };
    let mut ok = true;
    for (ix, sock) in client::connected(control_sockets) {
        if ix < MAX_CONNECTED && wanted[ix] && !write_reads(&sock, reads) {
            ok = false;
            sock.close();
            if let Ok(mut r) = read_repeaters.lock() {
                r[ix] = false;
            }
        }
    }
    ok
}

/// How long shutdown waits for each client to be sent its last messages.
pub(crate) const CLIENT_FINISH_WAIT: Duration = Duration::from_secs(1);

/// How long shutdown waits for threads to stop before carrying on.
pub(crate) const THREAD_STOP_WAIT: Duration = Duration::from_secs(15);

/// Joins every thread in `joiners` (including any added while waiting), giving
/// up after `limit`. Returns true if they all finished. A helper thread does
/// the joining so the wait is a single timed receive, not a polling loop.
pub(crate) fn join_all(joiners: &Arc<Mutex<Vec<JoinHandle<()>>>>, limit: Duration) -> bool {
    let joiners = joiners.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        loop {
            let batch = match joiners.lock() {
                Ok(mut j) => std::mem::take(&mut *j),
                Err(_) => break,
            };
            if batch.is_empty() {
                break;
            }
            for handle in batch {
                _ = handle.join();
            }
        }
        _ = done_tx.send(());
    });
    done_rx.recv_timeout(limit).is_ok()
}

/// Parses one message from a control connection. Anything before the opening
/// brace (stray bytes, leftovers from a garbled message) is ignored so it
/// doesn't take the request with it.
fn parse_request(message: &str) -> Result<requests::Request, serde_json::Error> {
    let start = message.find(JSON_START_CHAR).unwrap_or(0);
    serde_json::from_str(&message[start..])
}

/// Adds bytes read from a control connection to the text buffer. A character
/// split across two reads (e.g. the "é" in "Café") is held in `pending` until
/// the rest arrives; bytes that can never be valid UTF-8 become U+FFFD.
fn push_received(pending: &mut Vec<u8>, buffer: &mut String, data: &[u8]) {
    pending.extend_from_slice(data);
    loop {
        match std::str::from_utf8(pending) {
            Ok(s) => {
                buffer.push_str(s);
                pending.clear();
                return;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                // Safe: everything before valid_up_to is valid UTF-8.
                buffer.push_str(std::str::from_utf8(&pending[..valid]).unwrap_or_default());
                match e.error_len() {
                    // Invalid bytes: replace them and keep going.
                    Some(bad) => {
                        println!("Invalid text received on a control connection.");
                        buffer.push(char::REPLACEMENT_CHARACTER);
                        pending.drain(..valid + bad);
                    }
                    // The end is a partial character: wait for the rest.
                    None => {
                        pending.drain(..valid);
                        return;
                    }
                }
            }
        }
    }
}

/// What to do about a client, given when portal last heard from it.
#[derive(Debug, PartialEq)]
pub(crate) enum ClientKeepalive {
    Fine,
    /// Quiet for KEEPALIVE_INTERVAL_SECONDS: send a keepalive.
    Ask,
    /// Quiet for twice that: it's gone.
    Gone,
}

/// Timed on the monotonic clock. On the wall clock, setting the time forward
/// disconnected every other client at once, and setting it back stopped portal
/// noticing a client had gone until the clock caught up.
pub(crate) fn client_keepalive(last_received_at: Instant, now: Instant) -> ClientKeepalive {
    let quiet = now.saturating_duration_since(last_received_at);
    if quiet > Duration::from_secs(2 * KEEPALIVE_INTERVAL_SECONDS) {
        ClientKeepalive::Gone
    } else if quiet > Duration::from_secs(KEEPALIVE_INTERVAL_SECONDS) {
        ClientKeepalive::Ask
    } else {
        ClientKeepalive::Fine
    }
}

/// Ok if a command ran and exited successfully, otherwise an error saying why.
pub(crate) fn command_succeeded(result: std::io::Result<std::process::ExitStatus>) -> Result<(), String> {
    match result {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("command failed ({status})")),
        Err(e) => Err(e.to_string()),
    }
}

/// Runs a command with sudo. Err says why it didn't work.
pub(crate) fn sudo(args: &[&str]) -> Result<(), String> {
    command_succeeded(std::process::Command::new("sudo").args(args).status())
}

/// Sets this computer's clock by running `command`, then saves the time to the hardware
/// clock. `run` runs a command. Not being able to save it only goes in the log: there may be
/// no hardware clock (a Raspberry Pi doesn't come with one), and the time was still set.
/// Before, that was reported as the time not being set.
pub(crate) fn set_clock(mut run: impl FnMut(&[&str]) -> Result<(), String>, command: &[&str]) -> Result<(), String> {
    run(command)?;
    if let Err(e) = run(&["hwclock", "-w"]) {
        println!("The time was set, but not on the hardware clock: {e}");
    }
    Ok(())
}

/// The id to save a reader under: `id` if it has one, otherwise that of a listed reader
/// with the same name (ignoring case), so adding a reader again updates it. Before, that
/// added a second row when the case differed (the database's names are case-sensitive),
/// and replaced the row with a new id the list didn't know when it didn't.
pub(crate) fn reader_id_for_save(u_readers: &[reader::Reader], id: i64, name: &str) -> i64 {
    if id > 0 {
        return id;
    }
    u_readers.iter().find(|r| r.nickname().eq_ignore_ascii_case(name.trim())).map(|r| r.id()).unwrap_or(0)
}

/// Puts a reader just saved to the database (with id `saved_id`) into the reader list.
/// The listed reader with its id is updated in place, keeping its connection; otherwise
/// `saved` is added, with the saved id.
pub(crate) fn apply_saved_reader(u_readers: &mut Vec<reader::Reader>, mut saved: reader::Reader, saved_id: i64) {
    let old_id = if saved.id() > 0 { saved.id() } else { saved_id };
    // Any other reader with exactly this name was replaced in the database (names are
    // unique there), so it goes too, stopped first so it can't keep reading unseen.
    for ix in (0..u_readers.len()).rev() {
        let r = &u_readers[ix];
        if r.id() != old_id && r.id() != saved_id && r.nickname() == saved.nickname() {
            let mut gone = u_readers.remove(ix);
            _ = gone.disconnect();
        }
    }
    let found = u_readers.iter().position(|x| x.id() == old_id);
    match found {
        Some(ix) => {
            let mut existing = u_readers.remove(ix);
            existing.set_id(saved_id);
            existing.set_nickname(String::from(saved.nickname()));
            existing.set_ip_address(String::from(saved.ip_address()));
            existing.set_port(saved.port());
            existing.set_auto_connect(saved.auto_connect());
            u_readers.insert(ix, existing);
        },
        None => {
            saved.set_id(saved_id);
            u_readers.push(saved);
        }
    }
}

/// Reads to send to the API with id `api_id` for a manual upload: those with a read time
/// (Unix seconds) between `start` and `end` inclusive, either of which may be left open.
/// Without either, it's those saved while uploading to it was on, the same as auto upload.
/// Only ones from `reader_name` (ignoring case) if one is given.
pub(crate) fn reads_for_manual_upload(
    sq: &sqlite::SQLite,
    api_id: i64,
    start: Option<i64>,
    end: Option<i64>,
    reader_name: Option<&str>,
) -> Result<Vec<read::Read>, crate::database::DBError> {
    let mut reads = match (start, end) {
        (None, None) => sq.get_reads_while_uploading(api_id)?,
        (start, end) => sq.get_reads(start.unwrap_or(i64::MIN), end.unwrap_or(i64::MAX))?,
    };
    if let Some(name) = reader_name.map(str::trim).filter(|n| !n.is_empty()) {
        reads.retain(|r| r.reader().eq_ignore_ascii_case(name));
    }
    Ok(reads)
}

/// Finds the index of the last byte of the first JSON object in `buffer` (or of
/// the newline right after it). Returns the last index if the object isn't complete.
/// Braces inside strings (names, API keys, passwords) don't count.
#[cfg(test)]
fn find_json_end(buffer: &String) -> usize {
    complete_json_end(buffer).unwrap_or(buffer.len().saturating_sub(1))
}

/// Takes the next whole message off the front of `buffer`, or returns None if the
/// message there isn't complete yet. Text with no message start in it is dropped, so
/// stray bytes can't pile up. Before, a complete message that didn't parse (one this
/// portal doesn't know, say) was put back to wait for more, so the client heard
/// nothing about it until it sent something else.
fn take_message(buffer: &mut String) -> Option<String> {
    match complete_json_end(buffer) {
        Some(end) => Some(buffer.drain(..=end).collect()),
        None => {
            if !buffer.contains(JSON_START_CHAR) {
                buffer.clear();
            }
            None
        }
    }
}

/// Like find_json_end, but None if the first object in `buffer` isn't complete.
fn complete_json_end(buffer: &str) -> Option<usize> {
    let chars = buffer.as_bytes();
    let mut depth: usize = 0;
    let mut started = false;
    let mut in_string = false;
    let mut escaped = false;
    for (ix, &c) in chars.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == b'"' {
                in_string = false;
            }
            continue;
        }
        if !started {
            // get to the first start char
            if c == JSON_START_CHAR as u8 {
                started = true;
                depth = 1;
            }
            continue;
        }
        if c == b'"' {
            in_string = true;
        } else if c == JSON_START_CHAR as u8 {
            depth += 1;
        } else if c == JSON_END_CHAR as u8 {
            depth -= 1;
            if depth == 0 {
                if ix + 1 < chars.len() && chars[ix + 1] == '\n' as u8 {
                    return Some(ix + 1);
                }
                return Some(ix);
            }
        }
    }
    None
}

fn handle_stream(
    index: usize,
    mut stream: TcpStream,
    client: Client,
    keepalive: Arc<Mutex<bool>>,
    control: Arc<Mutex<super::Control>>,
    control_port: &u16,
    readers: Arc<Mutex<Vec<reader::Reader>>>,
    joiners: Arc<Mutex<Vec<JoinHandle<()>>>>,
    read_repeaters: Arc<Mutex<[bool;MAX_CONNECTED]>>,
    control_sockets: crate::control::client::ControlSockets,
    sqlite: Arc<Mutex<sqlite::SQLite>>,
    uploader: Arc<uploader::Uploader>,
    ac_state: Arc<Mutex<auto_connect::State>>,
    read_saver: Arc<processor::ReadSaver>,
    sound: Arc<SoundNotifier>,
    notifier: notifier::Notifier
) {
    println!("Starting control loop for index {index}");
    let mut data = [0 as u8; 51200];
    let mut buffer = String::new();
    // Bytes of a character split across two reads, waiting for the rest.
    let mut pending_bytes: Vec<u8> = Vec::new();
    let mut no_error = true;
    let mut client_disconnected = false;
    let mut last_received_at = Instant::now();
    loop {
        if let Ok(ka) = keepalive.lock() {
            if *ka == false {
                break;
            }
        } else {
            println!("Error getting keep alive mutex. Exiting.");
            break;
        }
        let size = match stream.read(&mut data) {
            // The client closed the connection.
            Ok(0) => break,
            Ok(size) => size,
            Err(e) => {
                match e.kind() {
                    ErrorKind::TimedOut |
                    ErrorKind::WouldBlock => {
                        0
                    },
                    _ => {
                        println!("Error reading from socket. {e}");
                        break;
                    }
                }
            },
        };
        if size > 0 {
            last_received_at = Instant::now();
            push_received(&mut pending_bytes, &mut buffer, &data[0..size]);
        }
        let mut handled = false;
        while let Some(single_line) = take_message(&mut buffer) {
            handled = true;
            let cmd: requests::Request = match parse_request(&single_line) {
                Ok(data) => {
                    match data {
                        requests::Request::KeepaliveAck => {},
                        requests::Request::TimeGet => {},
                        _ => {
                            println!("Received message: {}", requests::for_log(&single_line));
                        }
                    }
                    data
                },
                Err(e) => {
                    println!("Error deserializing request. {e}");
                    requests::Request::Unknown
                },
            };
            match cmd {
                requests::Request::Disconnect => {
                    // client requested to close the connection
                    // break the loop to exit the thread
                    client_disconnected = true;
                    break;
                },
                requests::Request::Connect { reads } => {
                    let mut name = String::from("Unknown");
                    if let Ok(sq) = sqlite.lock() {
                        if let Ok(set) = sq.get_setting(SETTING_PORTAL_NAME) {
                            name = String::from(set.value())
                        }
                    }
                    // The reserved local slot (index MAX_CONNECTED) has no read repeater.
                    if let Ok(mut repeaters) = read_repeaters.lock() {
                        if index < MAX_CONNECTED {
                            repeaters[index] = reads;
                        }
                    }
                    // Waits for the readers lock; with try_lock a busy lock refused the connection.
                    if let Ok(u_readers) = readers.lock() {
                        no_error = write_connection_successful(&client, name, reads, &*u_readers, &uploader);
                    } else {
                        no_error = write_error(&client, errors::Errors::ServerError { message: String::from("unable to get readers mutex") })
                    }
                },
                requests::Request::KeepaliveAck => { },
                requests::Request::ReaderList => {
                    if let Ok(ac) = ac_state.lock() {
                        match *ac {
                            auto_connect::State::Finished |
                            auto_connect::State::Unknown |
                            // the control app is only allowed to get a list of readers while the auto connect
                            // for readers is not finished (or before it's started)
                            auto_connect::State::Waiting => {
                                if let Ok(u_readers) = readers.lock() {
                                    no_error = write_reader_list(&client, &*u_readers);
                                }
                            }
                            _ => {
                                println!("Auto connect is working right now.");
                                sound.notify_custom(SoundType::StartupInProgress);
                                no_error = write_error(&client, errors::Errors::StartingUp)
                            }
                        }
                    } else {
                        println!("Auto connect is working right now.");
                        sound.notify_custom(SoundType::StartupInProgress);
                        no_error = write_error(&client, errors::Errors::StartingUp)
                    }
                },
                requests::Request::ReaderAdd { id, name, kind, ip_address, port, auto_connect } => {
                    if let Ok(ac) = ac_state.lock() {
                        match *ac {
                            auto_connect::State::Finished |
                            auto_connect::State::Unknown => {
                                if let Ok(mut sq) = sqlite.lock() {
                                    let mut loc_ac = reader::AUTO_CONNECT_FALSE;
                                    if auto_connect == true {
                                        loc_ac = reader::AUTO_CONNECT_TRUE
                                    }
                                    // Saved with the port it will use, so the database and the
                                    // reader list agree (before, only an edited reader got it).
                                    let port = if port < 100 {zebra::DEFAULT_ZEBRA_PORT} else {port};
                                    let id = match readers.lock() {
                                        Ok(u_readers) => reader_id_for_save(&u_readers, id, &name),
                                        Err(_) => id,
                                    };
                                    match reader::Reader::new_no_repeaters(
                                        id,
                                        kind,
                                        name,
                                        ip_address,
                                        port,
                                        loc_ac,
                                    ) {
                                        Ok(reader) => {
                                            let tmp = reader;
                                            match sq.save_reader(&tmp) {
                                                Ok(val) => {
                                                    if let Ok(mut u_readers) = readers.lock() {
                                                        apply_saved_reader(&mut u_readers, tmp, val);
                                                        let clients = crate::control::client::connected(&control_sockets);
                                                        if clients.is_empty() {
                                                            no_error = write_reader_list(&client, &*u_readers);
                                                        }
                                                        for (_, sock) in clients {
                                                            // we might be writing to other sockets
                                                            // so errors here shouldn't close our connection
                                                            _ = write_reader_list(&sock, &*u_readers);
                                                        }
                                                    }
                                                },
                                                Err(e) => {
                                                    println!("Error saving reader to database: {e}");
                                                    no_error = write_error(&client, errors::Errors::DatabaseError {
                                                        message: format!("unexpected error saving reader to database: {e}"),
                                                    });
                                                },
                                            };
                                        },
                                        Err(e) => {
                                            no_error = write_error(&client, errors::Errors::InvalidReaderType {
                                                message: e.to_string()
                                             });
                                        },
                                    }
                                }
                            }
                            _ => {
                                println!("Auto connect is working right now.");
                                sound.notify_custom(SoundType::StartupInProgress);
                                no_error = write_error(&client, errors::Errors::StartingUp)
                            }
                        }
                    } else {
                        println!("Auto connect is working right now.");
                        sound.notify_custom(SoundType::StartupInProgress);
                        no_error = write_error(&client, errors::Errors::StartingUp)
                    }
                },
                requests::Request::ReaderRemove { id } => {
                    if let Ok(ac) = ac_state.lock() {
                        match *ac {
                            auto_connect::State::Finished |
                            auto_connect::State::Unknown => {
                                if let Ok(mut sq) = sqlite.lock() {
                                    if let Ok(mut u_readers) = readers.lock() {
                                        match sq.delete_reader(&id) {
                                            Ok(_) => {
                                                if let Some(ix) = u_readers.iter().position(|x| x.id() == id) {
                                                    // Stopped first: before, a connected reader kept
                                                    // reading with no way left to stop it.
                                                    let mut gone = u_readers.remove(ix);
                                                    _ = gone.disconnect();
                                                }
                                            },
                                            Err(e) => {
                                                println!("Error removing database from reader: {e}");
                                                no_error = write_error(&client, errors::Errors::DatabaseError {
                                                    message: format!("unexpected error removing reader from database: {e}")
                                                });
                                            },
                                        }
                                        let clients = crate::control::client::connected(&control_sockets);
                                        if clients.is_empty() {
                                            no_error = write_reader_list(&client, &*u_readers);
                                        }
                                        for (_, sock) in clients {
                                            // we might be writing to other sockets
                                            // so errors here shouldn't close our connection
                                            _ = write_reader_list(&sock, &*u_readers);
                                        }
                                    }
                                }
                            },
                            _ => {
                                println!("Auto connect is working right now.");
                                sound.notify_custom(SoundType::StartupInProgress);
                                no_error = write_error(&client, errors::Errors::StartingUp)
                            }
                        }
                    } else {
                        println!("Auto connect is working right now.");
                        sound.notify_custom(SoundType::StartupInProgress);
                        no_error = write_error(&client, errors::Errors::StartingUp)
                    }
                },
                requests::Request::ReaderConnect { id } | requests::Request::ReaderStart { id } => {
                    if let Ok(ac) = ac_state.lock() {
                        match *ac {
                            auto_connect::State::Finished |
                            auto_connect::State::Unknown => {
                                if let Ok(mut u_readers) = readers.lock() {
                                    match u_readers.iter().position(|x| x.id() == id) {
                                        Some(ix) => {
                                            let old_reader = u_readers.remove(ix);
                                            if old_reader.is_busy() != Some(true) {
                                                match reader::Reader::new(
                                                    old_reader.id(),
                                                    String::from(old_reader.kind()),
                                                    String::from(old_reader.nickname()),
                                                    String::from(old_reader.ip_address()),
                                                    old_reader.port(),
                                                    old_reader.auto_connect(),
                                                    control_sockets.clone(),
                                                    read_repeaters.clone(),
                                                    readers.clone(),
                                                ) {
                                                    Ok(mut reader) => {
                                                        // So its reads wake auto upload, as with every other way of
                                                        // starting a reader (before, these waited for the interval).
                                                        reader.set_uploader(uploader.clone());
                                                        let reconnector = Reconnector::new(
                                                            readers.clone(),
                                                            joiners.clone(),
                                                            control_sockets.clone(),
                                                            read_repeaters.clone(),
                                                            control.clone(),
                                                            sqlite.clone(),
                                                            read_saver.clone(),
                                                            sound.clone(),
                                                            reader.id(),
                                                            1,
                                                            notifier.clone(),
                                                            uploader.clone(),
                                                        );
                                                        match reader.connect(
                                                                &sqlite.clone(),
                                                                &control.clone(),
                                                                &read_saver.clone(),
                                                                sound.clone(),
                                                                Some(reconnector),
                                                                notifier.clone(),
                                                            ) {
                                                            Ok(j) => {
                                                                if let Ok(mut join) = joiners.lock() {
                                                                    join.push(j);
                                                                }
                                                                sound.notify_custom(SoundType::Connected);
                                                            },
                                                            Err(e) => {
                                                                println!("Error connecting to reader: {e}");
                                                                no_error = write_error(&client, errors::Errors::ReaderConnection {
                                                                    message: format!("error connecting to reader: {e}")
                                                                });
                                                            }
                                                        }
                                                        u_readers.insert(ix, reader);
                                                    },
                                                    Err(e) => {
                                                        u_readers.insert(ix, old_reader);
                                                        no_error = write_error(&client, errors::Errors::InvalidReaderType { message: e.to_string() });
                                                    }
                                                };
                                            } else {
                                                // Back in the list. Before, starting a reader that was already
                                                // connecting or reading dropped it from the list, so it kept
                                                // reading with no way left to stop it.
                                                u_readers.insert(ix, old_reader);
                                                no_error = write_error(&client, errors::Errors::AlreadyRunning);
                                            }
                                        },
                                        None => {
                                            no_error = write_error(&client, errors::Errors::NotFound);
                                        }
                                    };
                                }
                            }
                            _ => {
                                println!("Auto connect is working right now.");
                                sound.notify_custom(SoundType::StartupInProgress);
                                no_error = write_error(&client, errors::Errors::StartingUp)
                            }
                        }
                    } else {
                        println!("Auto connect is working right now.");
                        sound.notify_custom(SoundType::StartupInProgress);
                        no_error = write_error(&client, errors::Errors::StartingUp)
                    }
                },
                requests::Request::ReaderDisconnect { id } | requests::Request::ReaderStop { id }  => {
                    if let Ok(ac) = ac_state.lock() {
                        match *ac {
                            auto_connect::State::Finished |
                            auto_connect::State::Unknown => {
                                if let Ok(mut u_readers) = readers.lock() {
                                    match u_readers.iter().position(|x| x.id() == id) {
                                        Some(ix) => {
                                            let mut reader = u_readers.remove(ix);
                                            // Only a reader that's reading has reading to stop. Stopping one
                                            // still connecting used to be reported as an error, though the
                                            // disconnect below stops it.
                                            if reader.is_reading() == Some(true) {
                                                if let Err(e) = reader.stop() {
                                                    println!("Error stopping reader: {e}");
                                                    no_error = write_error(&client, errors::Errors::ReaderConnection {
                                                        message: format!("error stopping reader: {e}")
                                                    });
                                                }
                                            }
                                            match reader.disconnect() {
                                                Ok(_) => {},
                                                Err(e) => {
                                                    println!("Error connecting to reader: {e}");
                                                    no_error = write_error(&client, errors::Errors::ReaderConnection {
                                                        message: format!("error disconnecting reader: {e}")
                                                    });
                                                }
                                            }
                                            u_readers.insert(ix, reader);
                                        },
                                        None => {
                                            no_error = write_error(&client, errors::Errors::NotFound);
                                        }
                                    };
                                    thread::sleep(Duration::from_millis(CONNECTION_CHANGE_PAUSE));
                                    let clients = crate::control::client::connected(&control_sockets);
                                    if clients.is_empty() {
                                        no_error = write_reader_list(&client, &*u_readers) && no_error;
                                    }
                                    for (_, sock) in clients {
                                        // Errors on other clients' sockets shouldn't close this one.
                                        _ = write_reader_list(&sock, &*u_readers);
                                    }
                                }
                            }
                            _ => {
                                println!("Auto connect is working right now.");
                                sound.notify_custom(SoundType::StartupInProgress);
                                no_error = write_error(&client, errors::Errors::StartingUp)
                            }
                        }
                    } else {
                        println!("Auto connect is working right now.");
                        sound.notify_custom(SoundType::StartupInProgress);
                        no_error = write_error(&client, errors::Errors::StartingUp)
                    }
                },
                requests::Request::ReaderStartAll => { // START ALL
                    if let Ok(ac) = ac_state.lock() {
                        match *ac {
                            auto_connect::State::Finished |
                            auto_connect::State::Unknown => {
                                if let Ok(mut u_readers) = readers.lock() {
                                    // make sure to iterate through the vec in reverse so we don't have some weird loop issues
                                    let num_readers = u_readers.len();
                                    let mut connected_readers: usize = 0;
                                    let mut failed_readers: usize = 0;
                                    for ix in (0..num_readers).rev() {
                                        let mut reader = u_readers.remove(ix);
                                        if reader.is_busy() != Some(true) {
                                            reader.set_control_sockets(control_sockets.clone());
                                            reader.set_readers(readers.clone());
                                            reader.set_read_repeaters(read_repeaters.clone());
                                            reader.set_uploader(uploader.clone());
                                            let reconnector = Reconnector::new(
                                                readers.clone(),
                                                joiners.clone(),
                                                control_sockets.clone(),
                                                read_repeaters.clone(),
                                                control.clone(),
                                                sqlite.clone(),
                                                read_saver.clone(),
                                                sound.clone(),
                                                reader.id(),
                                                1,
                                                notifier.clone(),
                                                uploader.clone(),
                                            );
                                            match reader.connect(
                                                    &sqlite.clone(), 
                                                    &control.clone(),
                                                    &read_saver.clone(),
                                                    sound.clone(),
                                                    Some(reconnector),
                                                    notifier.clone(),
                                                ) {
                                                Ok(j) => {
                                                    if let Ok(mut join) = joiners.lock() {
                                                        join.push(j);
                                                    }
                                                    connected_readers += 1;
                                                },
                                                Err(e) => {
                                                    println!("Error connecting to reader: {e}");
                                                    failed_readers += 1;
                                                    no_error = write_error(&client, errors::Errors::ReaderConnection {
                                                        message: format!("error connecting to reader: {e}")
                                                    });
                                                }
                                            }
                                        }
                                        u_readers.insert(ix, reader);
                                    }
                                    if sound::all_started(connected_readers, failed_readers) {
                                        sound.notify_custom(SoundType::Connected);
                                    }
                                    thread::sleep(Duration::from_millis(CONNECTION_CHANGE_PAUSE));
                                    let clients = crate::control::client::connected(&control_sockets);
                                    if clients.is_empty() {
                                        no_error = write_reader_list(&client, &*u_readers) && no_error;
                                    }
                                    for (_, sock) in clients {
                                        // Errors on other clients' sockets shouldn't close this one.
                                        _ = write_reader_list(&sock, &*u_readers);
                                    }
                                }
                            },
                            _ => {
                                println!("Auto connect is working right now.");
                                sound.notify_custom(SoundType::StartupInProgress);
                                no_error = write_error(&client, errors::Errors::StartingUp);
                            }
                        }
                    } else {
                        println!("Auto connect is working right now.");
                        sound.notify_custom(SoundType::StartupInProgress);
                        no_error = write_error(&client, errors::Errors::StartingUp)
                    }
                },
                requests::Request::ReaderStopAll => {  // STOP ALL
                    if let Ok(ac) = ac_state.lock() {
                        match *ac {
                            auto_connect::State::Finished |
                            auto_connect::State::Unknown => {
                                if let Ok(mut u_readers) = readers.lock() {
                                    for ix in (0..u_readers.len()).rev() {
                                        let mut reader = u_readers.remove(ix);
                                        if reader.is_reading() == Some(true) {
                                            match reader.stop() {
                                                Ok(_) => {},
                                                Err(e) => {
                                                    println!("Error connecting to reader: {e}");
                                                    no_error = write_error(&client, errors::Errors::ReaderConnection {
                                                        message: format!("error stopping reader: {e}")
                                                    });
                                                }
                                            }
                                        }
                                        // Every reader, not only connected ones: one still connecting,
                                        // or waiting to reconnect, would otherwise start reading after.
                                        match reader.disconnect() {
                                            Ok(_) => {},
                                            Err(e) => {
                                                println!("Error disconnecting reader: {e}");
                                                no_error = write_error(&client, errors::Errors::ReaderConnection {
                                                    message: format!("error disconnecting reader: {e}")
                                                });
                                            }
                                        }
                                        u_readers.insert(ix, reader);
                                    }
                                    thread::sleep(Duration::from_millis(CONNECTION_CHANGE_PAUSE));
                                    let clients = crate::control::client::connected(&control_sockets);
                                    if clients.is_empty() {
                                        no_error = write_reader_list(&client, &*u_readers) && no_error;
                                    }
                                    for (_, sock) in clients {
                                        // Errors on other clients' sockets shouldn't close this one.
                                        _ = write_reader_list(&sock, &*u_readers);
                                    }
                                }
                            },
                            _ => {
                                println!("Auto connect is working right now.");
                                sound.notify_custom(SoundType::StartupInProgress);
                                no_error = write_error(&client, errors::Errors::StartingUp)
                            },
                        }
                    } else {
                        println!("Auto connect is working right now.");
                        sound.notify_custom(SoundType::StartupInProgress);
                        no_error = write_error(&client, errors::Errors::StartingUp)
                    }
                },
                requests::Request::ReaderGetAll => {
                    if let Ok(u_readers) = readers.lock() {
                        no_error = write_reader_list(&client, &*u_readers) && no_error;
                    }
                }
                requests::Request::SettingsGet => {
                    if let Ok(sq) = sqlite.lock() {
                        no_error = write_settings(&client, &get_settings(&sq));
                    }
                },
                requests::Request::SettingsGetAll => {
                    if let Ok(sq) = sqlite.lock() {
                        let settings = get_settings(&sq);
                        match sq.get_apis() {
                            Ok(apis) => {
                                if let Ok(u_readers) = readers.lock() {
                                    no_error = write_all_settings(&client, &settings, &*u_readers, &apis, uploader.status());
                                } else {
                                    no_error = write_error(&client, errors::Errors::ServerError { message: String::from("error getting the readers mutex") });
                                }
                            },
                            Err(e) => {
                                println!("error getting api list. {e}");
                                no_error = write_error(&client, errors::Errors::DatabaseError {
                                    message: format!("error getting api list: {e}")
                                });
                            }
                        }
                    }
                },
                requests::Request::SettingsSet { settings } => {
                    if let Ok(mut control) = control.lock() {
                        let old_volume = control.volume;
                        let old_interval = control.upload_interval;
                        let old_play_sound = control.play_sound;
                        let old_voice = control.sound_board.get_voice();
                        let mut custom_error = false;
                        if let Ok(mut sq) = sqlite.lock() {
                            for setting in settings {
                                match setting.name() {
                                    super::SETTING_VOICE => {
                                        let new_voice = Voice::from_str(setting.value());
                                        if new_voice == Voice::Custom && !control.sound_board.custom_available() {
                                            println!("Custom voice selected but not available.");
                                            custom_error = true;
                                        } else {
                                            match sq.set_setting(&setting) {
                                                Ok(_) => {
                                                    if let Ok(new_control) = super::Control::new(&mut sq) {
                                                        _ = control.update(new_control);
                                                    } else {
                                                        let settings = get_settings(&sq);
                                                        no_error = write_settings(&client, &settings);
                                                    }
                                                },
                                                Err(e) => {
                                                    println!("Error saving setting. {e}");
                                                    no_error = write_error(&client, errors::Errors::DatabaseError {
                                                        message: format!("error saving setting: {e}")
                                                    });
                                                }
                                            }
                                        }
                                    },
                                    super::SETTING_NTFY_URL => {
                                        let mut t_uri = String::from(setting.value().trim());
                                        if !t_uri.is_empty() && !t_uri.ends_with("/") {
                                            t_uri = format!("{t_uri}/")
                                        }
                                        match sq.set_setting(&Setting::new(String::from(setting.name()), t_uri)) {
                                            Ok(_) => {
                                                if let Ok(new_control) = super::Control::new(&mut sq) {
                                                    _ = control.update(new_control);
                                                } else {
                                                    let settings = get_settings(&sq);
                                                    no_error = write_settings(&client, &settings);
                                                }
                                            },
                                            Err(e) => {
                                                println!("Error saving setting. {e}");
                                                no_error = write_error(&client, errors::Errors::DatabaseError {
                                                    message: format!("error saving setting: {e}")
                                                });
                                            }
                                        }
                                    },
                                    super::SETTING_CHIP_TYPE |
                                    super::SETTING_PORTAL_NAME |
                                    super::SETTING_READ_WINDOW |
                                    super::SETTING_PLAY_SOUND |
                                    super::SETTING_UPLOAD_INTERVAL |
                                    super::SETTING_VOLUME |
                                    super::SETTING_NTFY_USER |
                                    super::SETTING_NTFY_PASS |
                                    super::SETTING_NTFY_TOPIC | 
                                    super::SETTING_ENABLE_NTFY |
                                    super::SETTING_SCREEN_TYPE |
                                    super::SETTING_BEEP_IGNORE => {
                                        // Out of range beep intervals snap to the nearest end of the range.
                                        let setting = if setting.name() == super::SETTING_BEEP_IGNORE {
                                            Setting::new(String::from(setting.name()), super::clamp_beep_ignore(setting.value()).to_string())
                                        } else {
                                            setting
                                        };
                                        match sq.set_setting(&setting) {
                                            Ok(_) => {
                                                if let Ok(new_control) = super::Control::new(&mut sq) {
                                                    _ = control.update(new_control);
                                                } else {
                                                    let settings = get_settings(&sq);
                                                    no_error = write_settings(&client, &settings);
                                                }
                                            },
                                            Err(e) => {
                                                println!("Error saving setting. {e}");
                                                no_error = write_error(&client, errors::Errors::DatabaseError {
                                                    message: format!("error saving setting: {e}")
                                                });
                                            }
                                        }
                                    },
                                    other => {
                                        println!("'{other}' is not a valid setting");
                                        no_error = write_error(&client, errors::Errors::DatabaseError {
                                            message: format!("'{other}' is not a valid setting")
                                        });
                                    }
                                }
                            }
                            let settings = get_settings(&sq);
                            for (_, sock) in crate::control::client::connected(&control_sockets) {
                                // we might be writing to other sockets
                                // so errors here shouldn't close our connection
                                _ = write_settings(&sock, &settings);
                            }
                        }
                        if old_interval != control.upload_interval {
                            // Used now. Before, a shorter interval was only used once the old,
                            // longer one had finished.
                            uploader.wake();
                        }
                        if custom_error && control.play_sound {
                            sound.notify_custom(SoundType::CustomNotAvailable);
                        } else if old_voice != control.sound_board.get_voice() && control.play_sound  {
                            sound.notify_custom(SoundType::Introduction);
                        }
                        if (old_play_sound != control.play_sound || old_volume != control.volume) && control.play_sound {
                            sound.notify_custom(SoundType::Volume);
                        }
                    } else {
                        if let Ok(sq) = sqlite.lock() {
                            let settings = get_settings(&sq);
                            no_error = write_settings(&client, &settings);
                        }
                    }
                },
                requests::Request::Quit => {
                    exit::begin(&control, &keepalive, exit::ExitAction::Quit, *control_port);
                },
                // Shutdown and restart only stop the program here; main shuts down
                // or restarts once every thread has stopped and all reads are saved.
                // Refused where they can't be done. Before, portal stopped anyway, so on Windows
                // a restart left it stopped.
                requests::Request::Shutdown | requests::Request::Restart => {
                    let (action, name) = match cmd {
                        requests::Request::Shutdown => (exit::ExitAction::Shutdown, "shutting down"),
                        _ => (exit::ExitAction::Restart, "restarting"),
                    };
                    match exit::check(action, std::env::consts::OS, None) {
                        Ok(()) => exit::begin(&control, &keepalive, action, *control_port),
                        Err(e) => {
                            println!("error {name}: {e}");
                            no_error = write_error(&client, errors::Errors::ServerError { message: format!("error {name}: {e}") })
                        }
                    }
                },
                requests::Request::ApiList => {
                    if let Ok(sq) = sqlite.lock() {
                        match sq.get_apis() {
                            Ok(apis) => {
                                no_error = write_api_list(&client, &apis);
                            },
                            Err(e) => {
                                println!("error getting api list. {e}");
                                no_error = write_error(&client, errors::Errors::DatabaseError {
                                    message: format!("error getting api list: {e}")
                                });
                            }
                        }
                    }
                },
                requests::Request::ApiSave { id, name, kind, uri, token, enabled, heartbeat, device_name } => {
                    match kind.as_str() {
                        api::API_TYPE_CHRONOKEEP_REMOTE |
                        api::API_TYPE_CHRONOKEEP_REMOTE_SELF => {
                            if let Ok(mut sq) = sqlite.lock() {
                                match save_one_api(&mut sq, api::Api::from_save(id, name, kind, token, uri, enabled, heartbeat, device_name)) {
                                    Ok(_) => {
                                        match sq.get_apis() {
                                            Ok(apis) => {
                                                let clients = crate::control::client::connected(&control_sockets);
                                                if clients.is_empty() {
                                                    no_error = write_api_list(&client, &apis);
                                                }
                                                for (_, sock) in clients {
                                                    // we might be writing to other sockets
                                                    // so errors here shouldn't close our connection
                                                    _ = write_api_list(&sock, &apis);
                                                }
                                            },
                                            Err(e) => {
                                                println!("error getting api list. {e}");
                                                no_error = write_error(&client, errors::Errors::DatabaseError {
                                                    message: format!("error getting api list: {e}")
                                                });
                                            }
                                        }
                                    },
                                    Err(e) => {
                                        println!("Error saving api {e}");
                                        no_error = write_error(&client, errors::Errors::DatabaseError {
                                            message: format!("error saving api: {e}")
                                        });
                                    }
                                }
                            }
                        },
                        other => {
                            println!("'{other}' is not a valid api type");
                            no_error = write_error(&client, errors::Errors::InvalidApiType {
                                message: format!("'{other}' is not a valid api type")
                            });
                        }
                    }
                },
                requests::Request::ApiSaveAll { list } => {
                    if let Ok(mut sq) = sqlite.lock() {
                        match save_api_list(&mut sq, list) {
                            Err(e) => {
                                println!("Error saving apis: {e:?}");
                                no_error = write_error(&client, e);
                            },
                            // send everyone connected the updated list of apis
                            Ok(()) => match sq.get_apis() {
                                Ok(apis) => {
                                    let clients = crate::control::client::connected(&control_sockets);
                                    if clients.is_empty() {
                                        no_error = write_api_list(&client, &apis);
                                    }
                                    for (_, sock) in clients {
                                        // we might be writing to other sockets
                                        // so errors here shouldn't close our connection
                                        _ = write_api_list(&sock, &apis);
                                    }
                                },
                                Err(e) => {
                                    println!("error getting api list. {e}");
                                    no_error = write_error(&client, errors::Errors::DatabaseError {
                                        message: format!("error getting api list: {e}")
                                    });
                                }
                            },
                        }
                    }
                },
                requests::Request::ApiRemove { id } => {
                    if let Ok(mut sq) = sqlite.lock() {
                        match sq.delete_api(&id) {
                            Ok(_) => {
                                match sq.get_apis() {
                                    Ok(apis) => {
                                        let clients = crate::control::client::connected(&control_sockets);
                                        if clients.is_empty() {
                                            no_error = write_api_list(&client, &apis);
                                        }
                                        for (_, sock) in clients {
                                            // we might be writing to other sockets
                                            // so errors here shouldn't close our connection
                                            _ = write_api_list(&sock, &apis);
                                        }
                                    },
                                    Err(e) => {
                                        println!("error getting api list. {e}");
                                        no_error = write_error(&client, errors::Errors::DatabaseError {
                                            message: format!("error getting api list: {e}")
                                        });
                                    }
                                }
                            },
                            Err(e) => {
                                println!("Error deleting api {e}");
                                no_error = write_error(&client, errors::Errors::DatabaseError {
                                    message: format!("error deleting api: {e}")
                                });
                            }
                        }
                    }
                },
                requests::Request::ApiRemoteManualUpload { start_seconds, end_seconds, reader_name } => {
                    let mut upload_apis: Vec<(api::Api, Vec<read::Read>)> = Vec::new();
                    if let Ok(sq) = sqlite.lock() {
                        match sq.get_apis() {
                            Ok(apis) => {
                                let mut found = false;
                                for api in apis {
                                    if api.kind() == api::API_TYPE_CHRONOKEEP_REMOTE || api.kind() == api::API_TYPE_CHRONOKEEP_REMOTE_SELF {
                                        found = true;
                                        upload_apis.push((api, Vec::new()));
                                    }
                                }
                                if found == false {
                                    no_error = write_error(&client, errors::Errors::NoRemoteApi);
                                } else {
                                    for ix in 0..upload_apis.len() {
                                        match reads_for_manual_upload(&sq, upload_apis[ix].0.id(), start_seconds, end_seconds, reader_name.as_deref()) {
                                            Ok(reads) => upload_apis[ix].1 = reads,
                                            Err(e) => {
                                                println!("Error geting reads to upload. {e}");
                                                no_error = write_error(&client, errors::Errors::DatabaseError { message: format!("error getting reads to upload: {e}") });
                                                upload_apis.clear();
                                                break;
                                            }
                                        }
                                    }
                                }
                            },
                            Err(e) => {
                                println!("error getting apis: {e}");
                                no_error = write_error(&client, errors::Errors::DatabaseError {
                                    message: format!("error getting apis: {e}")
                                });
                            }
                        }
                    }
                    // upload any reads we found in the database if we found our remote API
                    let mut uploaded: usize = 0;
                    let mut failures: Vec<String> = Vec::new();
                    let http_client = match remote_util::http_client(Duration::from_secs(5)) {
                        Ok(c) => Some(c),
                        Err(e) => {
                            println!("Unable to create http client: {e}");
                            None
                        }
                    };
                    for (api, to_upload) in &upload_apis {
                        if to_upload.len() > 0 && api.enabled() {
                            let Some(http_client) = &http_client else {
                                failures.push(format!("{} (unable to create http client)", api.nickname()));
                                continue;
                            };
                            println!("Uploading {} reads to {} at {}", to_upload.len(), api.nickname(), api.uri());
                            // Stops if the API is changed or turned off, or portal is stopping.
                            let keep_going = || {
                                keepalive.lock().map(|ka| *ka).unwrap_or(false) && remote_util::still_wanted(&sqlite, api)
                            };
                            let outcome = remote_util::upload_reads_to(http_client, api, to_upload, &keep_going);
                            let modified_reads = outcome.uploaded;
                            println!("Uploaded {} reads to {} at {}. Error count: {}", modified_reads.len(), api.nickname(), api.uri(), outcome.errors);
                            uploaded = uploaded.max(modified_reads.len());
                            if outcome.stopped && !keep_going() {
                                failures.push(format!("{} (stopped after {} of {} reads)", api.nickname(), modified_reads.len(), to_upload.len()));
                            } else if outcome.stopped {
                                failures.push(format!("{} ({} of {} reads sent: {})", api.nickname(), modified_reads.len(), to_upload.len(), outcome.unavailable.as_deref().unwrap_or("it stopped answering")));
                            } else if !outcome.rejected.is_empty() {
                                failures.push(format!("{} (turned down {} of {} reads)", api.nickname(), outcome.rejected.len(), to_upload.len()));
                            }
                            remote_util::record_uploaded(&sqlite, api, &modified_reads);
                        }
                    }
                    // Tell the requester how it went (an error was already sent if there was no API).
                    if !upload_apis.is_empty() {
                        if !upload_apis.iter().any(|(a, _)| a.enabled()) {
                            no_error = write_error(&client, errors::Errors::NotAllowed {
                                message: String::from("every remote API is turned off")
                            });
                        } else if !failures.is_empty() {
                            no_error = write_error(&client, errors::Errors::ServerError {
                                message: format!("some reads didn't upload to {}", failures.join(", "))
                            });
                        } else {
                            no_error = write_success(&client, uploaded);
                        }
                    }
                },
                requests::Request::ApiRemoteAutoUpload { query } => {
                    match query {
                        AutoUploadQuery::Start => {
                            if uploader.running() {
                                no_error = write_error(&client, errors::Errors::AlreadyRunning);
                            } else {
                                let t_uploader = uploader.clone();
                                let t_joiner = thread::spawn(move|| {
                                    t_uploader.run();
                                });
                                if let Ok(mut j) = joiners.lock() {
                                    j.push(t_joiner);
                                }
                            }
                            // control before sqlite, the order used everywhere else, so this
                            // can't deadlock with a thread holding control and waiting on sqlite.
                            if let Ok(mut control) = control.lock() {
                                if let Ok(mut sq) = sqlite.lock() {
                                    match sq.set_setting(&Setting::new(String::from(SETTING_AUTO_REMOTE), String::from("true"))) {
                                        Ok(_) => {
                                            control.auto_remote = true;
                                        },
                                        Err(e) => {
                                            println!("Error saving auto upload setting: {:?}", e);
                                            no_error = write_error(&client, errors::Errors::ServerError { message: String::from("error saving auto upload setting") });
                                        }
                                    }
                                }
                            };
                        }
                        AutoUploadQuery::Stop => {
                            if !uploader.cancel() {
                                no_error = write_error(&client, errors::Errors::NotRunning);
                            }
                            // control before sqlite, the order used everywhere else, so this
                            // can't deadlock with a thread holding control and waiting on sqlite.
                            if let Ok(mut control) = control.lock() {
                                if let Ok(mut sq) = sqlite.lock() {
                                    match sq.set_setting(&Setting::new(String::from(SETTING_AUTO_REMOTE), String::from("false"))) {
                                        Ok(_) => {
                                            control.auto_remote = false;
                                        },
                                        Err(e) => {
                                            println!("Error saving auto upload setting: {:?}", e);
                                            no_error = write_error(&client, errors::Errors::ServerError { message: String::from("error saving auto upload setting") });
                                        }
                                    }
                                }
                            };
                        }
                        AutoUploadQuery::Status => {
                            no_error = write_uploader_status(&client, uploader.status());
                        }
                    }
                },
                requests::Request::ReadsGet { start_seconds, end_seconds } => {
                    if let Ok(sq) = sqlite.lock() {
                        match sq.get_reads(start_seconds, end_seconds) {
                            Ok(reads) => {
                                no_error = write_reads(&client, &reads);
                            },
                            Err(e) => {
                                println!("Error getting reads. {e}");
                                no_error = write_error(&client, errors::Errors::DatabaseError {
                                    message: format!("error getting reads: {e}")
                                });
                            }
                        }
                    }
                },
                requests::Request::ReadsGetAll => {
                    if let Ok(sq) = sqlite.lock() {
                        match sq.get_all_reads() {
                            Ok(reads) => {
                                no_error = write_reads(&client, &reads);
                            },
                            Err(e) => {
                                println!("Error getting reads. {e}");
                                no_error = write_error(&client, errors::Errors::DatabaseError {
                                    message: format!("error getting reads: {e}")
                                });
                            }
                        }
                    }
                },
                requests::Request::ReadsDelete { start_seconds, end_seconds } => {
                    if let Ok(mut sq) = sqlite.lock() {
                        match sq.delete_reads(start_seconds, end_seconds) {
                            Ok(count) => {
                                no_error = write_success(&client, count);
                            },
                            Err(e) => {
                                println!("Error deleting reads. {e}");
                                no_error = write_error(&client, errors::Errors::DatabaseError {
                                    message: format!("error deleting reads: {e}")
                                });
                            }
                        }
                    }
                },
                requests::Request::ReadsDeleteAll => {
                    if let Ok(mut sq) = sqlite.lock() {
                        match sq.delete_all_reads() {
                            Ok(count) => {
                                no_error = write_success(&client, count);
                            },
                            Err(e) => {
                                println!("Error deleting reads. {e}");
                                no_error = write_error(&client, errors::Errors::DatabaseError {
                                    message: format!("error deleting reads: {e}")
                                });
                            }
                        }
                    }
                },
                requests::Request::TimeGet => {
                    no_error = write_time(&client);
                },
                requests::Request::TimeSet { time } => {
                    match std::env::consts::OS {
                        "linux" => {
                            // A command that runs but fails (say, a time date can't read) is an
                            // error too; before, only one that couldn't start was.
                            match set_clock(sudo, &["date", &format!("--set={time}")]) {
                                Ok(_) => no_error = write_time(&client),
                                Err(e) => {
                                    println!("error setting time: {e}");
                                    no_error = write_error(&client, errors::Errors::ServerError { message: format!("error setting time: {e}") })
                                }
                            }
                        },
                        other => {
                            println!("not supported on this platform ({other})");
                            no_error = write_error(&client, errors::Errors::ServerError { message: format!("not supported on this platform ({other})") })
                        }
                    }
                },
                requests::Request::Subscribe { reads } => {
                    let mut message:String = String::from("");
                    if let Ok(mut repeaters) = read_repeaters.lock() {
                        if index >= MAX_CONNECTED {
                            message = String::from("reads can't be sent to this connection")
                        } else if (repeaters[index] == true && reads == true)
                        || (repeaters[index] == false && reads == false) {
                            message = format!("reads already set to {reads}")
                        } else {
                            repeaters[index] = reads
                        }
                    }
                    if message.len() > 0 {
                        no_error = write_error(&client, errors::Errors::AlreadySubscribed { message: message });
                    }
                },
                requests::Request::Update => {
                    // Checked now so the caller hears about problems while portal is
                    // still running. The script itself runs from main once every thread
                    // has stopped and all reads are saved.
                    match exit::check(exit::ExitAction::Update, std::env::consts::OS, env::var(UPDATE_SCRIPT_ENV).ok()) {
                        Ok(()) => {
                            no_error = write_success(&client, 0);
                            exit::begin(&control, &keepalive, exit::ExitAction::Update, *control_port);
                        },
                        Err(e) => {
                            println!("error updating: {e}");
                            no_error = write_error(&client, errors::Errors::ServerError { message: format!("error updating: {e}") })
                        }
                    }
                },
                requests::Request::SetNoficiation { kind: notification } => {
                    if let Ok(sock) = stream.local_addr() {
                        //println!("sock found");
                        // only programs on the portal itself, like portal-exit, can send these
                        if sock.ip().is_loopback() {
                            notifier.send_device_notification(notification, &control_sockets, &sqlite);
                        }
                    }
                },
                _ => {
                    println!("Unknown command received - line was {}", requests::for_log(&single_line));
                    no_error = write_error(&client, errors::Errors::UnknownCommand)
                },
            }
            if no_error == false {
                break;
            }
        }
        if client_disconnected {
            break;
        }
        // The client was waiting on portal while its request ran, so that time doesn't count
        // as it being quiet. Before, a request that took over a minute (a long manual
        // upload) ended with portal disconnecting the client that asked for it.
        if handled {
            last_received_at = Instant::now();
        }
        match client_keepalive(last_received_at, Instant::now()) {
            ClientKeepalive::Gone => break,
            ClientKeepalive::Ask => no_error = write_keepalive(&client) && no_error,
            ClientKeepalive::Fine => {},
        }
        // check if we've encountered an error
        // exit the loop if we have
        if no_error == false {
            break;
        }
    }
    // if we've exited the loop we should ensure the program knows we can close this stream
    println!("Closing socket for index {index}.");
    // unsubscribe to notifications
    if let Ok(mut repeaters) = read_repeaters.lock() {
        if index < MAX_CONNECTED {
            repeaters[index] = false;
        }
    }
    // Sent here because portal waits for this thread, which frees the client's slot,
    // before the end of its own shutdown. Before, it was only sent there, when no
    // client was left to get it.
    if keepalive.lock().map(|ka| !*ka).unwrap_or(false) {
        let time = Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S").to_string();
        _ = write_notification(&client, &APINotification::ShuttingDown, &time);
    }
    _ = write_disconnect(&client);
    // Close once the disconnect message is written.
    client.end();
    _ = stream.shutdown(Shutdown::Read);
    if let Ok(mut c_socks) = control_sockets.lock() {
        // Includes the slot kept for this computer; before, it was never freed, so
        // after one use portal-quit couldn't connect to stop portal.
        if index <= MAX_CONNECTED {
            c_socks[index] = None;
        }
    }
}

fn get_available_port() -> u16 {
    match (4488..5588).find(|port| {
        match TcpListener::bind(("0.0.0.0", *port)) {
            Ok(_) => true,
            Err(_) => false,
        }
    }) {
        Some(port) => port,
        None => 0
    }
}

pub fn write_notification(
    stream: &Client,
    notification: &notifications::APINotification,
    time: &String
) -> bool {
    stream.send(&responses::Responses::Notification {
        kind: notification.clone(),
        time: String::from(time)
    })
}

fn write_error(
    stream: &Client,
    error: errors::Errors
) -> bool {
    stream.send(&responses::Responses::Error{
        error,
    })
}

fn write_time(
    stream: &Client
) -> bool {
    let time = Utc::now();
    let utc = time.naive_utc();
    let local = Local.from_utc_datetime(&utc).format("%Y-%m-%d %H:%M:%S").to_string();
    let utc = utc.format("%Y-%m-%d %H:%M:%S").to_string();
    stream.send(&responses::Responses::Time{
        local,
        utc,
    })
}

pub(crate) fn get_settings(sqlite: &MutexGuard<sqlite::SQLite>) -> Vec<setting::Setting> {
    let setting_names = [
        super::SETTING_CHIP_TYPE,
        super::SETTING_PORTAL_NAME,
        super::SETTING_READ_WINDOW,
        super::SETTING_PLAY_SOUND,
        super::SETTING_VOLUME,
        super::SETTING_VOICE,
        super::SETTING_UPLOAD_INTERVAL,
        super::SETTING_NTFY_URL,
        super::SETTING_NTFY_USER,
        super::SETTING_NTFY_PASS,
        super::SETTING_NTFY_TOPIC,
        super::SETTING_ENABLE_NTFY,
        super::SETTING_SCREEN_TYPE,
        super::SETTING_BEEP_IGNORE,
    ];
    let mut settings: Vec<setting::Setting> = Vec::new();
    for name in setting_names {
        match sqlite.get_setting(name) {
            Ok(s) => {
                settings.push(s);
            },
            Err(_) => (),
        }
    }
    settings
}

pub(crate) fn write_settings(
    stream: &Client,
    settings: &Vec<setting::Setting>
) -> bool {
    stream.send(&responses::Responses::Settings{
        settings: settings.to_vec(),
    })
}

fn write_all_settings(
    stream: &Client,
    settings: &Vec<setting::Setting>,
    u_readers: &Vec<reader::Reader>,
    apis: &Vec<Api>,
    status: uploader::Status
) -> bool {
    let mut list: Vec<responses::Reader> = Vec::new();
    for r in u_readers.iter() {
        let mut antennas: [u8;MAX_ANTENNAS] = [0;MAX_ANTENNAS];
        if let Ok(ant) = r.antennas.lock() {
            for ix in 0..16 {
                antennas[ix] = ant[ix];
            };
        }
        list.push(responses::Reader{
            id: r.id(),
            name: String::from(r.nickname()),
            kind: String::from(r.kind()),
            ip_address: String::from(r.ip_address()),
            port: r.port(),
            reading: r.is_reading(),
            connected: r.is_connected(),
            auto_connect: r.auto_connect() == reader::AUTO_CONNECT_TRUE,
            antennas
        })
    };
    stream.send(&responses::Responses::SettingsAll {
        settings: settings.to_vec(),
        readers: list,
        apis: apis.to_vec(),
        auto_upload: status,
        portal_version: env!("CARGO_PKG_VERSION")
    })
}

pub fn write_reader_list(
    stream: &Client,
    u_readers: &Vec<reader::Reader>
) -> bool {
    let mut list: Vec<responses::Reader> = Vec::new();
    for r in u_readers.iter() {
        let mut antennas: [u8;MAX_ANTENNAS] = [0;MAX_ANTENNAS];
        if let Ok(ant) = r.antennas.lock() {
            for ix in 0..16 {
                antennas[ix] = ant[ix];
            };
        }
        list.push(responses::Reader{
            id: r.id(),
            name: String::from(r.nickname()),
            kind: String::from(r.kind()),
            ip_address: String::from(r.ip_address()),
            port: r.port(),
            reading: r.is_reading(),
            connected: r.is_connected(),
            auto_connect: r.auto_connect() == reader::AUTO_CONNECT_TRUE,
            antennas
        })
    };
    stream.send(&responses::Responses::Readers{
        readers: list,
    })
}

fn write_api_list(
    stream: &Client,
    apis: &Vec<api::Api>
) -> bool {
    stream.send(&responses::Responses::ApiList{
        apis: apis.to_vec()
    })
}

pub fn write_reader_antennas(
    stream: &Client,
    reader_name: String,
    antennas: &[u8;MAX_ANTENNAS]
) -> bool {
    stream.send(&responses::Responses::ReaderAntennas{
        reader_name,
        antennas: antennas.clone()
    })
}

pub fn write_reads(
    stream: &Client,
    reads: &Vec<read::Read>
) -> bool {
    stream.send(&responses::Responses::Reads{
        list: reads.to_vec(),
    })
}

fn write_success(
    stream: &Client,
    count: usize
) -> bool {
    stream.send(&responses::Responses::Success {
        count
    })
}

fn write_connection_successful(
    stream: &Client,
    name: String,
    reads: bool,
    u_readers: &Vec<reader::Reader>,
    uploader: &Arc<Uploader>
) -> bool {
    let mut list: Vec<responses::Reader> = Vec::new();
    for r in u_readers.iter() {
        let mut antennas: [u8;MAX_ANTENNAS] = [0;MAX_ANTENNAS];
        if let Ok(ant) = r.antennas.lock() {
            for ix in 0..16 {
                antennas[ix] = ant[ix];
            };
        }
        list.push(responses::Reader{
            id: r.id(),
            name: String::from(r.nickname()),
            kind: String::from(r.kind()),
            ip_address: String::from(r.ip_address()),
            port: r.port(),
            reading: r.is_reading(),
            connected: r.is_connected(),
            auto_connect: r.auto_connect() == reader::AUTO_CONNECT_TRUE,
            antennas,
        })
    };
    let mut updatable: bool = false;
    if let Ok(env) = env::var(UPDATE_SCRIPT_ENV) {
        if env.len() > 0 {
            updatable = true;
        }
    }
    stream.send(&responses::Responses::ConnectionSuccessful{
        name,
        kind: String::from(CONNECTION_TYPE),
        version: CONNECTION_VERS,
        reads_subscribed: reads,
        readers: list,
        updatable: updatable,
        auto_upload: uploader.status(),
        portal_version: env!("CARGO_PKG_VERSION"),
    })
}

pub fn write_keepalive(
    stream: &Client
) -> bool {
    stream.send(&responses::Responses::Keepalive)
}

pub fn write_disconnect(
    stream: &Client
) -> bool {
    stream.send(&responses::Responses::Disconnect)
}

pub fn write_uploader_status(
    stream: &Client,
    status: uploader::Status
) -> bool {
    stream.send(&responses::Responses::ReadAutoUpload {
        status
    })
}

/// The address to save for an API: Chronokeep Remote's own for that kind, otherwise
/// the one given, trimmed and ending in "/". Saving the whole list used to keep the
/// given address even for Chronokeep Remote, so a wrong or blank one broke uploads.
pub(crate) fn api_uri(kind: &str, uri: &str) -> String {
    if kind == api::API_TYPE_CHRONOKEEP_REMOTE {
        return String::from(api::API_URI_CHRONOKEEP_REMOTE);
    }
    let mut uri = String::from(uri.trim());
    if !uri.ends_with('/') {
        uri.push('/');
    }
    uri
}

/// Saves an API sent by a client. Anything the client left out stays as it was saved.
/// One added as new with the address and key of an API already saved updates that one.
/// Before, the database replaced it, so it was turned back on if it had been turned off,
/// and every read was sent to it again.
pub(crate) fn save_one_api(sq: &mut sqlite::SQLite, api: Api) -> Result<i64, crate::database::DBError> {
    let uri = api_uri(api.kind(), api.uri());
    let apis = sq.get_apis()?;
    let saved = apis.iter().find(|s| api.id() > 0 && s.id() == api.id())
        .or_else(|| apis.iter().find(|s| s.uri() == uri && s.token() == api.token()));
    let id = saved.map(|s| s.id()).unwrap_or(0);
    let api = api.fill_unset(saved);
    sq.save_api(&api::Api::new(
        id,
        String::from(api.nickname()),
        String::from(api.kind()),
        String::from(api.token()),
        uri,
        api.enabled(),
        api.heartbeat(),
        String::from(api.device_name()),
    ))
}

/// Saves a list of APIs sent by a client. Any number of Chronokeep Remote APIs can be saved,
/// but nothing is saved if one of them is another kind of API. Each URI is saved ending in "/",
/// since request URLs are built by adding a path straight onto it.
pub(crate) fn save_api_list(sq: &mut sqlite::SQLite, list: Vec<Api>) -> Result<(), errors::Errors> {
    if list.iter().any(|a| a.kind() != api::API_TYPE_CHRONOKEEP_REMOTE && a.kind() != api::API_TYPE_CHRONOKEEP_REMOTE_SELF) {
        return Err(errors::Errors::InvalidApiType { message: String::from("one or more invalid api types found") });
    }
    let mut error_saving = false;
    for a in list {
        if save_one_api(sq, a).is_err() {
            error_saving = true;
        }
    }
    if error_saving {
        return Err(errors::Errors::DatabaseError { message: String::from("error saving one or more apis") });
    }
    Ok(())
}

/// Sends one request with `reads` to `api`. Returns how many reads it saved.
pub fn upload_reads(
    http_client: &reqwest::blocking::Client,
    api: &Api,
    reads: &[read::Read]
) -> Result<usize, errors::Errors> {
    remote_util::post_reads(http_client, api, reads)
        .map_err(|e| errors::Errors::ServerError { message: e.to_string() })
}

#[cfg(test)]
mod tests;
