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


use std::{collections::HashMap, env, fs::{File, OpenOptions}, io::{ErrorKind, Read, Write}, net::{IpAddr, Shutdown, SocketAddr, TcpStream}, str::FromStr, sync::{self, Arc, Mutex}, thread::{self, JoinHandle}, time::{Instant, SystemTime, UNIX_EPOCH}};
use std::time::Duration;

use chrono::{DateTime, Local};

use crate::{control::{self, socket::{self, MAX_CONNECTED}, sound::{SoundNotifier, SoundType}}, database::{sqlite, Database}, defaults, llrp::{self, message_types::{self, get_message_name}, parameter_types::{self, get_llrp_custom_message_name}}, notifier, objects::read, processor, reader::ANTENNA_STATUS_NONE, types};

use super::{reconnector::Reconnector, ReaderStatus, MAX_ANTENNAS};

pub mod requests;
pub mod parse;

pub use parse::TagData;

#[cfg(test)]
mod tests;

pub const DEFAULT_ZEBRA_PORT: u16 = 5084;
pub const BUFFER_SIZE: usize = 65536;
// FX7500 stops around 750k -> 900k tags, FX9600 stops around 5.5 million tags
pub const TAG_LIMIT: usize = 50000;

pub const WRITEABLE_FILE_PATH: &str = "PORTAL_WRITEABLE_FILE_PATH";
pub const ZEBRA_SHIFT: &str = "PORTAL_ZEBRA_SHIFT";
/// How long each read waits for data before the loop checks on everything else.
pub const STREAM_TIMOUT_MILLISECONDS: u64 = 100;
/// How long to wait for the reader to accept the connection.
pub const CONNECT_TIMEOUT_MILLISECONDS: u64 = 2000;
/// How long a write to the reader can take.
pub const WRITE_TIMEOUT_MILLISECONDS: u64 = 1000;
/// How long to wait for the reader's ConnectionAttemptEvent before starting the
/// connect sequence anyway, for readers that don't send one.
pub const CONNECTION_EVENT_WAIT_MILLISECONDS: u64 = 2000;
/// Times a connect step is retried after the reader reports it failed.
pub const MAX_STEP_ATTEMPTS: u16 = 5;
/// Seconds without a keepalive before the connection counts as lost.
pub const KEEPALIVE_TIMEOUT_SECONDS: u64 = 5;
/// The ROSpec portal adds to the reader.
pub const ROSPEC_ID: u32 = 100;
/// A tag that arrives this much later than the reader saw it (microseconds) was
/// held by the reader while portal was disconnected.
pub const HELD_READ_THRESHOLD_MICROSECONDS: u128 = 2_000_000;
/// How long after connecting tags held by the reader can still be arriving.
const HELD_READS_WAIT: Duration = Duration::from_secs(30);

#[derive(Debug)]
struct ReadData {
    tags: Vec<TagData>,
    antenna_data: bool,
    antennas: [u8;MAX_ANTENNAS],
    /// A keepalive came in with this read.
    keepalive_received: bool,
    /// (message type, message id, success) for each response read.
    status_messages: Vec<(u16, u32, bool)>,
    events: Vec<parse::ReaderEvents>,
}

/// Our custom boxes number their antennas differently from the Zebra FX9600 inside
/// them. With PORTAL_ZEBRA_SHIFT set, the box's numbers are used for both the antenna
/// list and reads. Takes and returns an index (antenna number minus 1): Zebra 1, 3, 5
/// and 7 are box 5 to 8, Zebra 2, 4, 6 and 8 are box 1 to 4, and the rest are unchanged.
pub(crate) fn box_antenna_index(ix: usize) -> usize {
    match ix {
        0 | 2 | 4 | 6 => ix / 2 + 4,
        1 | 3 | 5 | 7 => (ix + 1) / 2 - 1,
        _ => ix,
    }
}

/// box_antenna_index for an LLRP antenna id, which counts from 1. Id 0 (no antenna)
/// stays 0.
pub(crate) fn box_antenna_id(id: u16) -> u16 {
    if id == 0 {
        return 0;
    }
    box_antenna_index(id as usize - 1) as u16 + 1
}

/// True once no keepalive has come for KEEPALIVE_TIMEOUT_SECONDS. Timed on the
/// monotonic clock: on the wall clock, setting the time forward while reading made
/// every reader look silent (so it was dropped, with a "disconnected" alert), and
/// setting it back hid a lost connection until the clock caught up.
pub(crate) fn keepalive_lost(last_keepalive: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_keepalive) > Duration::from_secs(KEEPALIVE_TIMEOUT_SECONDS)
}

fn now_micros() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_micros()).unwrap_or(0)
}

/// True unless the reader is stopping or has stopped, when losing the connection
/// is expected and shouldn't bring it back.
fn may_reconnect(status: &Arc<Mutex<ReaderStatus>>) -> bool {
    match status.lock() {
        Ok(stat) => !matches!(*stat, ReaderStatus::Disconnected | ReaderStatus::StoppingDisableRospec | ReaderStatus::StoppingDeleteRospec),
        Err(_) => true,
    }
}

fn set_status(status: &Arc<Mutex<ReaderStatus>>, new_status: ReaderStatus) {
    if let Ok(mut stat) = status.lock() {
        *stat = new_status;
    }
}

/// Reads a reader's address. Zeros at the start of a number are allowed, as in
/// 192.168.001.050, and count as decimal: the web page takes addresses written that way,
/// but Rust's own parsing doesn't, so before, a reader saved with one could never connect.
pub(crate) fn parse_ip_address(address: &str) -> Option<IpAddr> {
    let address = address.trim();
    if let Ok(ip) = IpAddr::from_str(address) {
        return Some(ip);
    }
    let parts: Vec<u8> = address.split('.')
        .map(|p| if p.bytes().all(|b| b.is_ascii_digit()) { p.parse().ok() } else { None })
        .collect::<Option<_>>()?;
    <[u8; 4]>::try_from(parts).ok().map(IpAddr::from)
}

pub fn connect(
    reader: &mut super::Reader,
    sqlite: &Arc<Mutex<sqlite::SQLite>>,
    control: &Arc<Mutex<control::Control>>,
    read_saver: &Arc<processor::ReadSaver>,
    sound: Arc<SoundNotifier>,
    reconnector: Option<Reconnector>,
    notifier: notifier::Notifier,
) -> Result<JoinHandle<()>, &'static str> {
    let Some(ip_addr) = parse_ip_address(&reader.ip_address) else {
        println!("Error parsing ip address {}.", reader.ip_address);
        return Err("error parsing reader ip address")
    };
    let res = TcpStream::connect_timeout(&SocketAddr::new(ip_addr, reader.port), Duration::from_millis(CONNECT_TIMEOUT_MILLISECONDS));
    match res {
        Err(_) => {
            if !is_retrying(&reconnector) {
                sound.notify_custom(SoundType::Disconnected);
            }
            return Err("unable to connect")
        },
        Ok(tcp_stream) => {
            match tcp_stream.set_read_timeout(Some(Duration::from_millis(STREAM_TIMOUT_MILLISECONDS))) {
                Ok(_) => {},
                Err(e) => println!("unexpected error setting read timeout on tcp stream: {e}")
            }
            match tcp_stream.set_write_timeout(Some(Duration::from_millis(WRITE_TIMEOUT_MILLISECONDS))) {
                Ok(_) => {},
                Err(e) => println!("unexpected error setting write timeout on tcp stream: {e}")
            }
            // This connection gets its own stop flag and status. Before, it reused the
            // last connection's, so after a disconnect (which clears the flag) the new
            // reading thread stopped straight away: the reconnector gave up after one
            // timed out attempt, and Start All couldn't restart a reader stopped on its
            // own. Fresh ones also keep a thread still finishing from writing over this
            // connection's status.
            // Any earlier connection still running is told to stop, so it can't be left
            // running with nothing able to stop it.
            if let Ok(mut old) = reader.keepalive.lock() {
                *old = false;
            }
            reader.keepalive = Arc::new(sync::Mutex::new(true));
            reader.stop_requested = false;
            reader.live_name = Arc::new(Mutex::new(reader.nickname.clone()));
            // The first request goes out once the reader says it accepted the connection.
            reader.status = Arc::new(sync::Mutex::new(ReaderStatus::ConnectingKeepalive));
            // Antenna states too, so one from the last connection can't show for this one.
            reader.antennas = Arc::new(Mutex::new([super::ANTENNA_STATUS_NONE; MAX_ANTENNAS]));
            if let Ok(mut retries) = reader.status_retries.lock() {
                *retries = 0;
            }
            println!("Connection process started on reader {}.", reader.nickname());
            // copy tcp stream into the mutex
            reader.socket = match tcp_stream.try_clone() {
                Ok(stream) => sync::Mutex::new(Some(stream)),
                Err(_) => {
                    if let Ok(mut con) = reader.status.lock() {
                        *con = ReaderStatus::Errored;
                    }
                    sound.notify_custom(SoundType::Disconnected);
                    return Err("error copying stream to thread")
                }
            };
            // copy values for out thread
            let mut t_stream = tcp_stream;
            let t_mutex = reader.keepalive.clone();
            let msg_id = reader.msg_id.clone();
            let t_live_name = reader.live_name.clone();
            let mut t_reader_name = reader.nickname.clone();
            let t_sqlite = sqlite.clone();
            let t_control = control.clone();
            let t_sound = sound.clone();
            let t_antennas = reader.antennas.clone();
            let t_read_saver = read_saver.clone();
            let t_reader_status = reader.status.clone();
            let t_reader_status_retries = reader.status_retries.clone();
            let t_control_sockets = reader.control_sockets.clone();
            let t_readers = reader.readers.clone();
            let t_read_repeaters = reader.read_repeaters.clone();
            let mut t_reconnector = reconnector.clone();
            let t_uploader = reader.uploader.clone();

            let output = thread::spawn(move|| {
                let buf: &mut [u8; BUFFER_SIZE] = &mut [0; BUFFER_SIZE];
                // Bytes of a message that hasn't fully arrived yet.
                let mut pending: Vec<u8> = Vec::new();
                let mut read_map: HashMap<u128, (u128, TagData)> = HashMap::new();
                let mut count: usize = 0;
                let mut last_keepalive = Instant::now();
                let mut reconnect = false;
                let mut unsaved_reads: Vec<read::Read> = Vec::new();
                // Failed attempts at the current connect step.
                let mut attempt: u16 = 0;
                // Id of the request the current connect step is waiting on.
                let mut expected_id: Option<u32> = None;
                // The reader goes on reading while the connection is lost, and keeps one read of each
                // chip it sees. Before, portal had it throw them away on reconnecting, so every chip
                // that went past only during the outage was lost.
                let keep_held = is_retrying(&t_reconnector);
                let mut awaiting_connection = true;
                let connected_at = Instant::now();
                let box_numbering = env::var(ZEBRA_SHIFT).map(|v| !v.is_empty()).unwrap_or(false);
                // Portal time minus reader time, in microseconds.
                let mut clock_offset: Option<i128> = None;
                loop {
                    /*
                        Start of reading loop
                     */
                    // The reader may have been renamed.
                    if let Ok(name) = t_live_name.lock() {
                        if *name != t_reader_name {
                            t_reader_name.clone_from(&name);
                        }
                    }
                    if let Ok(keepalive) = t_mutex.lock() {
                        // check if we've been told to quit
                        if *keepalive == false {
                            break;
                        };
                    }
                    // Taken before anything that can change it, so the check at the end sees every change.
                    let mut starting_status = ReaderStatus::Unknown;
                    if let Ok(stat) = t_reader_status.lock()  {
                        starting_status = stat.clone();
                    }
                    if awaiting_connection && connected_at.elapsed() >= Duration::from_millis(CONNECTION_EVENT_WAIT_MILLISECONDS) {
                        awaiting_connection = false;
                        println!("No connection event from reader {t_reader_name}. Starting the connection process anyway.");
                        start_sequence(&t_reader_status, &mut t_stream, &msg_id, &mut expected_id);
                    }
                    match read(&mut t_stream, buf, &mut pending) {
                        Ok(data) => {
                            // Events first: the reader accepting the connection comes before anything else.
                            let mut closed = false;
                            for event in &data.events {
                                if let Some(utc) = event.utc {
                                    clock_offset = Some(now_micros() as i128 - utc as i128);
                                }
                                if let Some(code) = event.connection_attempt {
                                    if code == 0 {
                                        if awaiting_connection {
                                            awaiting_connection = false;
                                            start_sequence(&t_reader_status, &mut t_stream, &msg_id, &mut expected_id);
                                        }
                                    } else if code == parse::CONNECTION_ATTEMPT_BY_ANOTHER {
                                        // Sent to the client already connected, so this connection
                                        // is fine. Before, portal dropped it.
                                        println!("Something else tried to connect to reader {t_reader_name}.");
                                    } else {
                                        println!("Reader {t_reader_name} refused the connection: {}.", parse::connection_attempt_name(code));
                                        set_status(&t_reader_status, ReaderStatus::Errored);
                                    }
                                }
                                if event.connection_closed {
                                    println!("Reader {t_reader_name} is closing the connection.");
                                    closed = true;
                                }
                                if event.rospec_ended == Some(ROSPEC_ID) {
                                    if let Ok(mut stat) = t_reader_status.lock() {
                                        if *stat == ReaderStatus::Connected {
                                            println!("Reader {t_reader_name} stopped reading on its own. Reconnecting.");
                                            *stat = ReaderStatus::Errored;
                                            let date_time: DateTime<Local> = SystemTime::now().into();
                                            notifier.send_notification(notifier::Notification::StopReading, format!("{}", date_time.format("%Y/%m/%d %T")));
                                        }
                                    }
                                }
                                if let Some(message) = &event.exception {
                                    println!("Reader {t_reader_name} reported an exception: {message}");
                                }
                                if let Some(percent) = event.buffer_warning {
                                    println!("Reader {t_reader_name} report buffer is {percent}% full.");
                                }
                                if event.buffer_overflow {
                                    println!("Reader {t_reader_name} report buffer overflowed. Some reads were lost.");
                                }
                            }
                            // process any status messages
                            for (msg_kind, id, success) in data.status_messages {
                                if let Ok(mut stat) = t_reader_status.lock() {
                                    on_response(&mut stat, msg_kind, id, success, &mut attempt, &mut expected_id, &mut t_stream, &msg_id, keep_held);
                                }
                            }
                            if let Ok(mut retries) = t_reader_status_retries.lock() {
                                *retries = attempt;
                            }
                            // process tags if we were told there were some
                            if data.tags.len() > 0 {
                                count += data.tags.len();
                                let mut ignore: u16 = defaults::DEFAULT_BEEP_IGNORE;
                                if let Ok(control) = t_control.lock() {
                                    ignore = control.beep_ignore;
                                }
                                let mut tags = data.tags;
                                // Reads use the box's antenna numbers, like the antenna list.
                                if box_numbering {
                                    for tag in tags.iter_mut() {
                                        tag.antenna = box_antenna_id(tag.antenna);
                                    }
                                }
                                // Tags arriving before reading has started were held by the reader, as
                                // are any still coming just after, when it held a lot of them.
                                if let Some(offset) = clock_offset {
                                    let connecting = t_reader_status.lock().map(|s| *s != ReaderStatus::Connected).unwrap_or(false);
                                    if connecting || connected_at.elapsed() < HELD_READS_WAIT {
                                        parse::restamp_held_reads(&mut tags, offset, HELD_READ_THRESHOLD_MICROSECONDS);
                                    }
                                }
                                t_sound.notify_tags(&tags, ignore);
                                match process_tags(&mut read_map, &mut tags, &mut unsaved_reads, &t_control, &t_read_saver, t_reader_name.as_str()) {
                                    Ok(new_reads) => {
                                        if new_reads.len() > 0 {
                                            let new_count = new_reads.len();
                                            match send_new(new_reads, &t_control_sockets, &t_read_repeaters) {
                                                Ok(_) => {},
                                                Err(e) => {
                                                    println!("error sending new reads to repeaters: {e}")
                                                }
                                            }
                                            if let Some(uploader) = &t_uploader {
                                                uploader.notify_reads(new_count);
                                            }
                                        }
                                    },
                                    Err(e) => println!("Error processing tags. {e}"),
                                };
                            }
                            // if antenna data exists then we can update the readers antennas
                            if data.antenna_data {
                                let mut updated = false;
                                if let Ok(mut ant) = t_antennas.lock() {
                                    for ix in 0..MAX_ANTENNAS {
                                        if data.antennas[ix] != ANTENNA_STATUS_NONE {
                                            let ix_shift = if box_numbering { box_antenna_index(ix) } else { ix };
                                            ant[ix_shift] = data.antennas[ix];
                                        }
                                    }
                                    updated = true;
                                }
                                // send out notification that we updated the readers
                                if updated {
                                    match send_antennas(t_reader_name.as_str(), &t_antennas, &t_control_sockets) {
                                        Ok(_) => {},
                                        Err(e) => {
                                            println!("error sending antennas to control sockets: {e}")
                                        }
                                    }
                                }
                            }
                            if data.keepalive_received {
                                last_keepalive = Instant::now();
                            }
                            if closed {
                                reconnect = may_reconnect(&t_reader_status);
                                notify_lost(&notifier, &t_reconnector);
                                break;
                            }
                            if keepalive_lost(last_keepalive, Instant::now()) {
                                println!("no keep alive message received in the last {KEEPALIVE_TIMEOUT_SECONDS} seconds");
                                reconnect = may_reconnect(&t_reader_status);
                                notify_lost(&notifier, &t_reconnector);
                                break;
                            }
                        },
                        Err(e) => {
                            match e.kind() {
                                ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe | ErrorKind::InvalidData => {
                                    println!("connection to reader {t_reader_name} lost: {e}");
                                    reconnect = may_reconnect(&t_reader_status);
                                    notify_lost(&notifier, &t_reconnector);
                                    break;
                                }
                                // TimedOut == Windows, WouldBlock == Linux
                                ErrorKind::TimedOut | ErrorKind::WouldBlock => {
                                    match process_tags(&mut read_map, &mut Vec::new(), &mut unsaved_reads, &t_control, &t_read_saver, t_reader_name.as_str()) {
                                        Ok(new_reads) => {
                                            if new_reads.len() > 0 {
                                                let new_count = new_reads.len();
                                                match send_new(new_reads, &t_control_sockets, &t_read_repeaters) {
                                                    Ok(_) => {},
                                                    Err(e) => {
                                                        println!("error sending new reads to repeaters: {e}")
                                                    }
                                                }
                                                if let Some(uploader) = &t_uploader {
                                                    uploader.notify_reads(new_count);
                                                }
                                            }
                                        },
                                        Err(e) => println!("Error processing tags. {e}"),
                                    }
                                    if keepalive_lost(last_keepalive, Instant::now()) {
                                        println!("no keep alive message received in the last {KEEPALIVE_TIMEOUT_SECONDS} seconds");
                                        reconnect = may_reconnect(&t_reader_status);
                                        notify_lost(&notifier, &t_reconnector);
                                        break;
                                    }
                                },
                                _ => println!("Error reading from reader. {e}"),
                            }
                        }
                    }
                    if count > TAG_LIMIT {
                        match send_message(&mut t_stream, &msg_id, |id| requests::purge_tags(id).to_vec()) {
                            Ok(_) => {
                                count = 0;
                            },
                            Err(e) => {
                                println!("Error sending purge tag message. {e}");
                            }
                        }
                    }
                    let mut send_reader_list = false;
                    if let Ok(stat) = t_reader_status.lock()  {
                        // Check if we had a valid starting status and it's changed to Disconnected/Connected
                        // Then update the screen if we did.
                        if starting_status != ReaderStatus::Unknown
                        && starting_status != *stat
                        {
                            // Changed to disconnected then close the socket.
                            if *stat == ReaderStatus::Disconnected {
                                break;
                            } else if *stat == ReaderStatus::Errored {
                                reconnect = true;
                                break;
                            } else if *stat == ReaderStatus::Connected {
                                send_reader_list = true;
                            }
                        }
                    }
                    if send_reader_list {
                        // Reading again, so a later drop gets every reconnect attempt.
                        if let Some(rec) = t_reconnector.as_mut() {
                            rec.reset_attempts();
                        }
                        // On its own thread, as the readers are locked while portal connects to any
                        // of them. Before, this reader wasn't listened to until portal was done with
                        // the others (seconds, if one couldn't be reached), and chips it read
                        // meanwhile were given the time portal got round to them.
                        let (l_readers, l_control_sockets) = (t_readers.clone(), t_control_sockets.clone());
                        thread::spawn(move || {
                            if let Ok(u_readers) = l_readers.lock() {
                                for (_, sock) in crate::control::client::connected(&l_control_sockets) {
                                    println!("Sending reader list!");
                                    _ = socket::write_reader_list(&sock, &*u_readers);
                                }
                            }
                        });
                    }
                    /*
                        End of reading loop
                     */
                }
                stop(&mut t_stream, &t_reader_status, &t_reader_name, &msg_id);
                finalize(&mut t_stream, &msg_id);
                // The chips still in their read window go to the clients and the uploader like
                // any others. Before, they were only saved, so the last reads before a stop or
                // a drop never showed up live and waited for the next timed upload.
                let last_reads = held_reads(&read_map, &t_control, t_reader_name.as_str());
                unsaved_reads.extend(last_reads.iter().cloned());
                save_last_reads(&unsaved_reads, &t_sqlite, &t_read_saver);
                if last_reads.len() > 0 {
                    let last_count = last_reads.len();
                    if let Err(e) = send_new(last_reads, &t_control_sockets, &t_read_repeaters) {
                        println!("error sending new reads to repeaters: {e}");
                    }
                    if let Some(uploader) = &t_uploader {
                        uploader.notify_reads(last_count);
                    }
                }
                if let Err(e) = t_stream.shutdown(Shutdown::Both) {
                    println!("Error shutting down socket. {e}");
                }
                if let Ok(mut con) = t_reader_status.lock() {
                    *con = ReaderStatus::Disconnected;
                }
                // Nothing is known about the antennas once disconnected. Before, the last
                // states stayed, so a stopped reader showed its antennas as connected and
                // heartbeats said portal was still reading.
                if let Ok(mut ant) = t_antennas.lock() {
                    *ant = [super::ANTENNA_STATUS_NONE; MAX_ANTENNAS];
                }
                if let Ok(u_readers) = t_readers.lock() {
                    for (_, sock) in crate::control::client::connected(&t_control_sockets) {
                        println!("Sending reader list!");
                        _ = socket::write_reader_list(&sock, &*u_readers);
                    }
                }
                // Before reconnecting, which can take minutes: it used to play afterwards, so
                // "disconnected" was heard once the reader was already back.
                // Only when the connection is first lost, not again after each failed attempt.
                if !(reconnect && is_retrying(&t_reconnector)) {
                    sound.notify_custom(SoundType::Disconnected);
                }
                if reconnect == true {
                    if let Some(rec) = t_reconnector {
                        rec.run();
                    }
                }
                println!("Thread reading from this reader has now closed.");
            });
            Ok(output)
        },
    }
}

/// True if this connection is an attempt to get back one that was lost.
fn is_retrying(reconnector: &Option<Reconnector>) -> bool {
    reconnector.as_ref().is_some_and(|r| r.retrying())
}

/// Sends the notification that the reader's connection was lost, once per outage. Before, a
/// reader that answered but turned portal away (one still holding the old connection, say) set
/// off another with every attempt, about one a second.
fn notify_lost(notifier: &notifier::Notifier, reconnector: &Option<Reconnector>) {
    if is_retrying(reconnector) {
        return;
    }
    let date_time: DateTime<Local> = SystemTime::now().into();
    notifier.send_notification(notifier::Notification::StopReading, format!("{}", date_time.format("%Y/%m/%d %T")));
}

/// Takes the next message id.
fn next_id(msg_id: &Arc<sync::Mutex<u32>>) -> u32 {
    match msg_id.lock() {
        Ok(mut id) => {
            let out = *id;
            *id = id.wrapping_add(1);
            out
        },
        Err(_) => 0,
    }
}

/// Sends the message `build` makes with the next message id. Returns that id.
fn send_message(
    tcp_stream: &mut TcpStream,
    msg_id: &Arc<sync::Mutex<u32>>,
    build: impl FnOnce(&u32) -> Vec<u8>,
) -> Result<u32, &'static str> {
    let id = next_id(msg_id);
    match tcp_stream.write_all(&build(&id)) {
        Ok(_) => Ok(id),
        Err(_) => Err("unable to write to stream"),
    }
}

/// The response each connect or stop step waits for.
fn expected_response(status: &ReaderStatus) -> Option<u16> {
    match status {
        ReaderStatus::ConnectingKeepalive |
        ReaderStatus::ConnectingSetNoFilter |
        ReaderStatus::ConnectingSetReaderConfig => Some(message_types::SET_READER_CONFIG_RESPONSE),
        ReaderStatus::ConnectingPurgeTags => Some(message_types::CUSTOM_MESSAGE),
        ReaderStatus::ConnectingDeleteAccessSpec => Some(message_types::DELETE_ACCESS_SPEC_RESPONSE),
        ReaderStatus::ConnectingDeleteRospec |
        ReaderStatus::StoppingDeleteRospec => Some(message_types::DELETE_ROSPEC_RESPONSE),
        ReaderStatus::ConnectingAddRospec => Some(message_types::ADD_ROSPEC_RESPONSE),
        ReaderStatus::ConnectingEnableRospec => Some(message_types::ENABLE_ROSPEC_RESPONSE),
        ReaderStatus::ConnectingStartRospec => Some(message_types::START_ROSPEC_RESPONSE),
        ReaderStatus::StoppingDisableRospec => Some(message_types::DISABLE_ROSPEC_RESPONSE),
        _ => None,
    }
}

/// The step after `status` succeeds. With `keep_held`, the reader isn't told to throw away the
/// reads it's holding.
fn next_status(status: &ReaderStatus, keep_held: bool) -> ReaderStatus {
    match status {
        ReaderStatus::ConnectingKeepalive if keep_held => ReaderStatus::ConnectingSetNoFilter,
        ReaderStatus::ConnectingKeepalive => ReaderStatus::ConnectingPurgeTags,
        ReaderStatus::ConnectingPurgeTags => ReaderStatus::ConnectingSetNoFilter,
        ReaderStatus::ConnectingSetNoFilter => ReaderStatus::ConnectingSetReaderConfig,
        ReaderStatus::ConnectingSetReaderConfig => ReaderStatus::ConnectingDeleteAccessSpec,
        ReaderStatus::ConnectingDeleteAccessSpec => ReaderStatus::ConnectingDeleteRospec,
        ReaderStatus::ConnectingDeleteRospec => ReaderStatus::ConnectingAddRospec,
        ReaderStatus::ConnectingAddRospec => ReaderStatus::ConnectingEnableRospec,
        ReaderStatus::ConnectingEnableRospec => ReaderStatus::ConnectingStartRospec,
        ReaderStatus::ConnectingStartRospec => ReaderStatus::Connected,
        ReaderStatus::StoppingDisableRospec => ReaderStatus::StoppingDeleteRospec,
        ReaderStatus::StoppingDeleteRospec => ReaderStatus::Disconnected,
        other => other.clone(),
    }
}

fn is_connecting(status: &ReaderStatus) -> bool {
    matches!(status,
        ReaderStatus::ConnectingKeepalive |
        ReaderStatus::ConnectingPurgeTags |
        ReaderStatus::ConnectingSetNoFilter |
        ReaderStatus::ConnectingSetReaderConfig |
        ReaderStatus::ConnectingEnableEventsAndReports |
        ReaderStatus::ConnectingGetReaderConfig |
        ReaderStatus::ConnectingDeleteAccessSpec |
        ReaderStatus::ConnectingDeleteRospec |
        ReaderStatus::ConnectingAddRospec |
        ReaderStatus::ConnectingEnableRospec |
        ReaderStatus::ConnectingStartRospec)
}

/// Sends the request for the step `status` is on. Returns its message id, or None
/// for a status that has no request.
fn send_request(status: &ReaderStatus, tcp_stream: &mut TcpStream, msg_id: &Arc<sync::Mutex<u32>>) -> Option<Result<u32, &'static str>> {
    let result = match status {
        ReaderStatus::ConnectingKeepalive => send_message(tcp_stream, msg_id, |id| requests::set_keepalive(id).to_vec()),
        ReaderStatus::ConnectingPurgeTags => send_message(tcp_stream, msg_id, |id| requests::purge_tags(id).to_vec()),
        ReaderStatus::ConnectingSetNoFilter => send_message(tcp_stream, msg_id, |id| requests::set_no_filter(id).to_vec()),
        ReaderStatus::ConnectingSetReaderConfig => send_message(tcp_stream, msg_id, |id| requests::set_reader_config(id).to_vec()),
        // 0 deletes every AccessSpec or ROSpec
        ReaderStatus::ConnectingDeleteAccessSpec => send_message(tcp_stream, msg_id, |id| requests::delete_access_spec(id, &0).to_vec()),
        ReaderStatus::ConnectingDeleteRospec |
        ReaderStatus::StoppingDeleteRospec => send_message(tcp_stream, msg_id, |id| requests::delete_rospec(id, &0).to_vec()),
        ReaderStatus::ConnectingAddRospec => send_message(tcp_stream, msg_id, |id| requests::add_rospec(id, &ROSPEC_ID).to_vec()),
        ReaderStatus::ConnectingEnableRospec => send_message(tcp_stream, msg_id, |id| requests::enable_rospec(id, &ROSPEC_ID).to_vec()),
        ReaderStatus::ConnectingStartRospec => send_message(tcp_stream, msg_id, |id| requests::start_rospec(id, &ROSPEC_ID).to_vec()),
        ReaderStatus::StoppingDisableRospec => send_message(tcp_stream, msg_id, |id| requests::disable_rospec(id, &0).to_vec()),
        _ => return None,
    };
    Some(result)
}

/// Sends the first connect request, once the reader has accepted the connection.
fn start_sequence(
    status: &Arc<Mutex<ReaderStatus>>,
    tcp_stream: &mut TcpStream,
    msg_id: &Arc<sync::Mutex<u32>>,
    expected_id: &mut Option<u32>,
) {
    if let Ok(mut stat) = status.lock() {
        if *stat != ReaderStatus::ConnectingKeepalive {
            return;
        }
        match send_request(&stat, tcp_stream, msg_id) {
            Some(Ok(id)) => {
                *expected_id = Some(id);
                println!("-- Set Keepalive request on connection sent.");
            },
            _ => {
                *stat = ReaderStatus::Errored;
                eprintln!("error sending set keepalive message");
            },
        }
    }
}

/// Moves to the next connect or stop step and sends its request.
fn advance(
    status: &mut ReaderStatus,
    expected_id: &mut Option<u32>,
    tcp_stream: &mut TcpStream,
    msg_id: &Arc<sync::Mutex<u32>>,
    keep_held: bool,
) {
    let next = next_status(status, keep_held);
    *status = next;
    *expected_id = None;
    if *status == ReaderStatus::ConnectingDeleteAccessSpec {
        // Neither of these is answered with a status of its own. Reports held while
        // portal was away start arriving after ENABLE_EVENTS_AND_REPORTS.
        if send_message(tcp_stream, msg_id, |id| requests::enable_events_and_reports(id).to_vec()).is_err()
            || send_message(tcp_stream, msg_id, |id| requests::get_reader_config(id, &0, &2, &0, &0).to_vec()).is_err()
        {
            *status = ReaderStatus::Errored;
            eprintln!("error sending enable events and reports or get reader config message");
            return;
        }
    }
    match *status {
        ReaderStatus::Connected => println!("-- Reader status set to connected."),
        ReaderStatus::Disconnected => println!("-- Reader successfully disconnected."),
        _ => match send_request(status, tcp_stream, msg_id) {
            Some(Ok(id)) => {
                *expected_id = Some(id);
                println!("-- {:?} request sent.", status);
            },
            Some(Err(e)) => {
                eprintln!("error sending {:?} message: {e}", status);
                *status = ReaderStatus::Errored;
            },
            None => {},
        },
    }
}

/// Handles a response to one of the connect or stop requests. Responses that
/// aren't for the current step, or (while connecting) are for an earlier request,
/// are ignored.
fn on_response(
    status: &mut ReaderStatus,
    kind: u16,
    id: u32,
    success: bool,
    attempt: &mut u16,
    expected_id: &mut Option<u32>,
    tcp_stream: &mut TcpStream,
    msg_id: &Arc<sync::Mutex<u32>>,
    keep_held: bool,
) {
    let name = get_message_name(kind).unwrap_or("UNKNOWN");
    let Some(wanted) = expected_response(status) else {
        if kind == message_types::CUSTOM_MESSAGE && *status == ReaderStatus::Connected {
            if success {
                println!("Successfully purged tags while connected.");
            } else {
                println!("Unable to purge tags while connected.");
            }
        }
        return;
    };
    // A reader that can't make sense of a request answers with ERROR_MESSAGE and the request's
    // id instead of the usual response. Before, that was only logged, so a reader that did this
    // stayed on "connecting" until it was stopped.
    let not_understood = kind == message_types::ERROR_MESSAGE && is_connecting(status) && *expected_id == Some(id);
    if kind != wanted && !not_understood {
        println!("Ignoring {name} while {:?}.", status);
        return;
    }
    if is_connecting(status) {
        if let Some(expected) = *expected_id {
            if id != expected {
                println!("Ignoring {name} for an earlier request ({id}, waiting on {expected}).");
                return;
            }
        }
    }
    if !success {
        match status {
            // Deleting every AccessSpec or ROSpec fails on some readers when there
            // are none. If one couldn't be deleted, adding ours fails and is retried.
            ReaderStatus::ConnectingDeleteAccessSpec | ReaderStatus::ConnectingDeleteRospec => {
                println!("-- {name} reported nothing to delete. Carrying on.");
            },
            // Stopping carries on regardless.
            ReaderStatus::StoppingDisableRospec | ReaderStatus::StoppingDeleteRospec => {},
            _ => {
                *attempt += 1;
                if *attempt > MAX_STEP_ATTEMPTS {
                    println!("{name} failed {} times. Giving up.", *attempt);
                    *status = ReaderStatus::Errored;
                    return;
                }
                match send_request(status, tcp_stream, msg_id) {
                    Some(Ok(id)) => {
                        *expected_id = Some(id);
                        println!("-- Retrying {:?} (attempt {}).", status, *attempt + 1);
                    },
                    _ => {
                        eprintln!("error resending {:?} message", status);
                        *status = ReaderStatus::Errored;
                    },
                }
                return;
            },
        }
    }
    *attempt = 0;
    advance(status, expected_id, tcp_stream, msg_id, keep_held);
}

pub fn stop_reader(reader: &mut super::Reader) -> Result<(), &'static str> {
    if let Ok(mut r) = reader.status.lock() {
        if ReaderStatus::Connected != *r {
            return Err("not reading")
        }
        *r = ReaderStatus::StoppingDisableRospec;
    } else {
        return Err("unable to check if we're actually reading")
    }
    let msg_id = reader.get_next_id();
    if let Ok(stream) = reader.socket.lock() {
        match &*stream {
            Some(s) => {
                let mut w_stream = match s.try_clone() {
                    Ok(v) => v,
                    Err(_) => return Err("unable to copy stream"),
                };
                match stop_reading(&mut w_stream, msg_id) {
                    Ok(_) => {
                        println!("No longer reading from reader {}", reader.nickname());
                    }
                    Err(e) => return Err(e),
                }
            },
            None => {
                return Err("not connected")
            }
        }
        Ok(())
    } else {
        Err("unable to get stream mutex")
    }
}

/// Stops the ROSpec as the reading thread ends, unless the reader is already
/// stopped.
fn stop(
    socket: &mut TcpStream,
    status: &Arc<Mutex<ReaderStatus>>,
    nickname: &String,
    msg_mtx: &Arc<sync::Mutex<u32>>
) {
    if let Ok(mut r) = status.lock() {
        if ReaderStatus::Disconnected == *r || ReaderStatus::Errored == *r {
            return
        }
        *r = ReaderStatus::StoppingDisableRospec;
    }
    match stop_reading(socket, next_id(msg_mtx)) {
        Ok(_) => println!("No longer reading from reader {}", nickname),
        Err(_) => (),
    }
}

/// The reads for the chips still in their read window, as the reading thread ends.
fn held_reads(
    map: &HashMap<u128, (u128, TagData)>,
    control: &Arc<Mutex<control::Control>>,
    r_name: &str
) -> Vec<read::Read> {
    let mut reads: Vec<read::Read> = Vec::new();
    for (_, old_tag) in map.values() {
        let mut chip_type = String::from(defaults::DEFAULT_CHIP_TYPE);
        if let Ok(control) = control.lock() {
            control.chip_type.clone_into(&mut chip_type);
        }
        let chip = if chip_type == types::TYPE_CHIP_DEC {format!("{}", old_tag.tag)} else {format!("{:x}", old_tag.tag)};
        reads.push(read::Read::new(
            0,
            chip,
            (old_tag.portal_time / 1000000) as i64,
            ((old_tag.portal_time / 1000) % 1000) as u32,
            (old_tag.reader_time / 1000000) as i64,
            ((old_tag.reader_time / 1000) % 1000) as u32,
            old_tag.antenna as u32,
            String::from(r_name),
            format!("{}", old_tag.rssi),
            read::READ_UPLOADED_FALSE
        ));
    }
    reads
}

/// Saves the reading thread's last reads. If the database can't take them they go to the
/// read saver, which tries again; before, they were lost.
fn save_last_reads(
    reads: &Vec<read::Read>,
    sqlite: &Arc<Mutex<sqlite::SQLite>>,
    read_saver: &Arc<processor::ReadSaver>,
) {
    if reads.is_empty() {
        return;
    }
    let result = match sqlite.lock() {
        Ok(mut db) => db.save_reads(reads).map(|_| ()).map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    if let Err(e) = result {
        println!("Error saving reads on thread close. {e}");
        if let Err(e) = read_saver.save_reads(reads) {
            println!("Error queueing reads on thread close. {e}");
        }
    }
}

fn send_antennas(
    reader_name: &str,
    antennas: &Arc<Mutex<[u8;MAX_ANTENNAS]>>,
    control_sockets: &crate::control::client::ControlSockets
) -> Result<(), &'static str> {
    // Copy the antenna states and the clients, then send with no lock held.
    let ant = match antennas.lock() {
        Ok(a) => *a,
        Err(_) => return Err("error getting antennas mutex"),
    };
    let mut no_error = true;
    for (ix, sock) in crate::control::client::connected(control_sockets) {
        if ix < MAX_CONNECTED {
            no_error = socket::write_reader_antennas(&sock, reader_name.to_string(), &ant) && no_error;
        }
    }
    if no_error == false {
        return Err("error occurred writing to one or more sockets")
    }
    Ok(())
}

fn send_new(
    reads: Vec<read::Read>,
    control_sockets: &crate::control::client::ControlSockets,
    read_repeaters: &Arc<Mutex<[bool;MAX_CONNECTED]>>,
) -> Result<(), &'static str> {
    if !socket::broadcast_reads(control_sockets, read_repeaters, &reads) {
        return Err("error occurred writing to one or more sockets")
    }
    Ok(())
}

fn process_tags(
    map: &mut HashMap<u128, (u128, TagData)>,
    tags: &mut Vec<TagData>,
    unsaved_reads: &mut Vec<read::Read>,
    control: &Arc<Mutex<control::Control>>,
    read_saver: &Arc<processor::ReadSaver>,
    r_name: &str
) -> Result<Vec<read::Read>, &'static str> {
    let since_epoch = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(v) => v.as_micros() as u64,
        Err(_) => return Err("something went wrong trying to get current time")
    };
    // get the read window from 1/10 of a second to milliseconds
    let mut window = (defaults::DEFAULT_READ_WINDOW as u128) * 100000;
    let mut chip_type = String::from(defaults::DEFAULT_CHIP_TYPE);
    if let Ok(control) = control.lock() {
        window = (control.read_window as u128) * 100000;
        control.chip_type.clone_into(&mut chip_type);
    }
    let one_second = 1000000;
    // sort tags so the earliest seen are first
    tags.sort_by(|a, b| a.portal_time.cmp(&b.portal_time));
    let mut reads: Vec<read::Read> = Vec::new();
    for tag in tags {
        // check if the map contains the tag
        if map.contains_key(&tag.tag) {
            let (fs, old_tag) = match map.remove(&tag.tag) {
                Some(v) => v,
                None => return Err("didn't find data we expected")
            };
            // check if we're in the window
            // First Seen + Window is a value greater than when we've seen this tag
            // then we are in the window
            if fs + window > tag.portal_time {
                // if our new tag has a higher rssi we want to record it
                if tag.rssi > old_tag.rssi {
                    map.insert(tag.tag, (fs, TagData{
                        tag: tag.tag,
                        rssi: tag.rssi,
                        antenna: tag.antenna,
                        first_seen: fs,
                        last_seen: tag.last_seen,
                        reader_time: tag.reader_time,
                        portal_time: tag.portal_time,
                    }));
                } else {
                    map.insert(tag.tag, (fs, old_tag));
                }
            // otherwise we can save the old value and start a new one for this tag
            } else {
                let chip = if chip_type == types::TYPE_CHIP_DEC {format!("{}", old_tag.tag)} else {format!("{:x}", old_tag.tag)};
                reads.push(read::Read::new(
                    0,
                    chip,
                    (old_tag.portal_time / 1000000) as i64,
                    ((old_tag.portal_time / 1000) % 1000) as u32,
                    (old_tag.reader_time / 1000000) as i64,
                    ((old_tag.reader_time / 1000) % 1000) as u32,
                    old_tag.antenna as u32,
                    String::from(r_name),
                    format!("{}", old_tag.rssi),
                    read::READ_UPLOADED_FALSE
                ));
                map.insert(tag.tag, (tag.portal_time, TagData{
                    tag: tag.tag,
                    rssi: tag.rssi,
                    antenna: tag.antenna,
                    first_seen: tag.first_seen,
                    last_seen: tag.last_seen,
                    reader_time: tag.reader_time,
                    portal_time: tag.portal_time,
                }));
            }
        // else add the tag to the map
        } else {
            map.insert(tag.tag, (tag.portal_time, TagData{
                tag: tag.tag,
                rssi: tag.rssi,
                antenna: tag.antenna,
                first_seen: tag.first_seen,
                last_seen: tag.last_seen,
                reader_time: tag.reader_time,
                portal_time: tag.portal_time,
            }));
        }
    }
    let mut removed: Vec<u128> = Vec::new();
    let now: u128 = since_epoch.into();
    for (fs, old_tag) in map.values() {
        // if we're 1 second past the window
        let expired = fs + window + one_second < now;
        // Or the clock was set back past when the chip was first seen. Its read would
        // otherwise wait until the clock caught up, which could be hours.
        let clock_went_back = *fs > now + window + one_second;
        if expired || clock_went_back {
            let chip = if chip_type == types::TYPE_CHIP_DEC {format!("{}", old_tag.tag)} else {format!("{:x}", old_tag.tag)};
            reads.push(read::Read::new(
                0,
                chip,
                (old_tag.portal_time / 1000000) as i64,
                ((old_tag.portal_time / 1000) % 1000) as u32,
                (old_tag.reader_time / 1000000) as i64,
                ((old_tag.reader_time / 1000) % 1000) as u32,
                old_tag.antenna as u32,
                String::from(r_name),
                format!("{}", old_tag.rssi),
                read::READ_UPLOADED_FALSE
            ));
            removed.push(old_tag.tag);
        }
    }
    for to_remove in removed {
        map.remove(&to_remove);
    }
    if reads.len() > 0 || unsaved_reads.len() > 0 {
        let cloned_reads = &mut reads.clone();
        unsaved_reads.append(cloned_reads);
        // upload reads to database
        if let Err(_) = read_saver.save_reads(unsaved_reads) {
            println!("something went wrong saving reads");
        } else { // was able to add reads to save queue
            unsaved_reads.clear();
        }
    }
    Ok(reads)
}

fn stop_reading(t_stream: &mut TcpStream, msg_id: u32) -> Result<(), &'static str> {
    // disable rospec
    let msg = requests::disable_rospec(&msg_id, &0);
    match t_stream.write_all(&msg) {
        Ok(_) => (),
        Err(_) => return Err("unable to write to stream"),
    }
    Ok(())
}

/// Asks the reader to close the connection and gives it a moment to answer.
fn finalize(
    t_stream: &mut TcpStream,
    msg_id: &Arc<sync::Mutex<u32>>,
) {
    let close = requests::close_connection(&next_id(msg_id));
    let buf: &mut [u8; BUFFER_SIZE] = &mut [0;BUFFER_SIZE];
    let mut pending: Vec<u8> = Vec::new();
    match t_stream.write_all(&close) {
        Ok(_) => {
            match read(t_stream, buf, &mut pending) {
                Ok(_) => (),
                Err(e) => {
                    match e.kind() {
                        ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::UnexpectedEof => (),
                        _ => println!("Error reading from reader. {e}"),
                    }
                }
            }
        },
        Err(e) => {
            if e.kind() != ErrorKind::BrokenPipe {
                println!("Error closing connection. {e}")
            }
        },
    }
}

/// Largest LLRP message portal accepts. A longer length means the stream is out
/// of step, so the connection is dropped and made again.
pub const MAX_MESSAGE_LENGTH: usize = 4 * 1024 * 1024;

/// Reads what the reader has sent and handles every complete message in it.
/// Bytes of a message that hasn't fully arrived stay in `pending` for the next
/// call, however many reads it spans, and stay there through read timeouts.
/// The reader closing the connection is an UnexpectedEof error, and a message
/// header that can't be right is an InvalidData error.
fn read(
    tcp_stream: &mut TcpStream,
    buf: &mut [u8;BUFFER_SIZE],
    pending: &mut Vec<u8>,
) -> Result<ReadData, std::io::Error> {
    let mut output = ReadData {
        tags: Vec::new(),
        antenna_data: false,
        antennas: [0;MAX_ANTENNAS],
        keepalive_received: false,
        status_messages: Vec::new(),
        events: Vec::new(),
    };
    let num = tcp_stream.read(buf)?;
    if num == 0 {
        return Err(std::io::Error::new(ErrorKind::UnexpectedEof, "reader closed the connection"))
    }
    pending.extend_from_slice(&buf[..num]);
    let mut file: Option<File> = env::var(WRITEABLE_FILE_PATH).ok()
        .and_then(|path| OpenOptions::new().append(true).create(true).open(path).ok());
    let mut start = 0;
    let result = loop {
        let rest = &pending[start..];
        if rest.len() < llrp::bit_masks::MSG_HEADER_LENGTH {
            break Ok(());
        }
        let info = match llrp::bit_masks::get_msg_type(rest) {
            Ok(info) => info,
            Err(e) => break Err(e),
        };
        let length = info.length as usize;
        if length > MAX_MESSAGE_LENGTH {
            break Err("message longer than any portal expects");
        }
        if rest.len() < length {
            // wait for the rest of it
            break Ok(());
        }
        handle_message(&info, &rest[llrp::bit_masks::MSG_HEADER_LENGTH..length], tcp_stream, &mut output, &mut file);
        start += length;
    };
    pending.drain(..start);
    if let Err(e) = result {
        pending.clear();
        return Err(std::io::Error::new(ErrorKind::InvalidData, e));
    }
    Ok(output)
}

fn log_to_file(file: &mut Option<File>, line: &str) {
    if let Some(f) = file {
        if let Err(e) = writeln!(f, "{line}") {
            eprintln!("Couldn't write to file: {}", e);
        }
    }
}

fn handle_message(
    info: &llrp::bit_masks::MsgTypeInfo,
    body: &[u8],
    tcp_stream: &mut TcpStream,
    output: &mut ReadData,
    file: &mut Option<File>,
) {
    let name = get_message_name(info.kind).unwrap_or("UNKNOWN");
    match info.kind {
        message_types::KEEPALIVE => {
            output.keepalive_received = true;
            let response = requests::keepalive_ack(&info.id);
            if let Err(e) = tcp_stream.write_all(&response) {
                if e.kind() != ErrorKind::BrokenPipe {
                    eprintln!("Error responding to keepalive. {e}")
                }
            }
        },
        message_types::RO_ACCESS_REPORT => {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros();
            let (mut tags, error) = parse::tag_reports(body, now);
            if let Some(e) = error {
                println!("Error reading tag report: {e}");
            }
            output.tags.append(&mut tags);
        },
        message_types::GET_READER_CONFIG_RESPONSE => {
            match parse::reader_config(body) {
                Ok(Some(ant)) => {
                    output.antennas = ant;
                    output.antenna_data = true;
                },
                Ok(None) => {},
                Err(e) => println!("Error reading reader config: {e}"),
            }
        },
        message_types::READER_EVENT_NOTIFICATION => {
            match parse::reader_events(body) {
                Ok(events) => {
                    for (ix, state) in &events.antennas {
                        output.antennas[*ix] = *state;
                        output.antenna_data = true;
                    }
                    output.events.push(events);
                },
                Err(e) => println!("Error reading reader event: {e}"),
            }
        },
        message_types::ADD_ROSPEC_RESPONSE |
        message_types::ENABLE_ROSPEC_RESPONSE |
        message_types::START_ROSPEC_RESPONSE |
        message_types::STOP_ROSPEC_RESPONSE |
        message_types::DISABLE_ROSPEC_RESPONSE |
        message_types::DELETE_ROSPEC_RESPONSE |
        message_types::DELETE_ACCESS_SPEC_RESPONSE |
        message_types::SET_READER_CONFIG_RESPONSE => {
            let (success, response_message) = match parse::llrp_status(body) {
                Ok(None) => (true, "success".to_string()),
                Ok(Some(msg)) => (false, msg),
                Err(msg) => (false, msg.to_string()),
            };
            if !success {
                println!("{name} failed: {response_message}");
            }
            output.status_messages.push((info.kind, info.id, success));
            log_to_file(file, &format!("{name} - {response_message}"));
        },
        message_types::CUSTOM_MESSAGE => {
            match parse::custom_message(body) {
                Ok((vendor, subtype, rest)) => {
                    let subtype = subtype as u16;
                    let message_name = get_llrp_custom_message_name(vendor, subtype);
                    match (vendor, subtype) {
                        (parameter_types::MOTOROLA_VENDOR_ID, parameter_types::MOTO_PURGE_TAGS_RESPONSE) |
                        (parameter_types::MOTOROLA_VENDOR_ID, parameter_types::MOTO_UPDATE_RADIO_FIRMWARE_RESPONSE) |
                        (parameter_types::MOTOROLA_VENDOR_ID, parameter_types::MOTO_UPDATE_RADIO_CONFIG_RESPONSE) |
                        (parameter_types::MOTOROLA_VENDOR_ID, parameter_types::MOTO_GET_RADIO_UPDATE_STATUS_RESPONSE) => {
                            let (success, response_message) = match parse::llrp_status(rest) {
                                Ok(None) => (true, "success".to_string()),
                                Ok(Some(msg)) => (false, msg),
                                Err(msg) => (false, msg.to_string()),
                            };
                            output.status_messages.push((info.kind, info.id, success));
                            log_to_file(file, &format!("{message_name} - {response_message}"));
                        },
                        // Anything else the reader sends on its own isn't an answer to us.
                        _ => log_to_file(file, &format!("{message_name} - ignored")),
                    }
                },
                Err(e) => log_to_file(file, &format!("CUSTOM_MESSAGE - {e}")),
            }
        },
        message_types::ERROR_MESSAGE => {
            // The reader couldn't make sense of something portal sent.
            let detail = match parse::llrp_status(body) {
                Ok(Some(msg)) => msg,
                Ok(None) => "no details".to_string(),
                Err(e) => e.to_string(),
            };
            println!("Reader reported an error with message {}: {detail}", info.id);
            output.status_messages.push((info.kind, info.id, false));
            log_to_file(file, &format!("{name} - {detail}"));
        },
        _ => {
            log_to_file(file, &format!("Unhandled message type found! V: {} - {name}", info.version));
        },
    }
}
