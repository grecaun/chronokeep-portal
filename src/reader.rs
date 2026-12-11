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

use std::{io::Write, net::TcpStream, sync::{self, Arc, Mutex}, thread::JoinHandle};

use reconnector::Reconnector;
use serde::{Deserialize, Serialize};

use crate::{control::{self, socket::MAX_CONNECTED, sound::{SoundNotifier, SoundType}}, database::{DBError, sqlite}, notifier, processor, remote::uploader};

pub mod zebra;
pub mod auto_connect;
pub mod reconnector;
pub mod helpers;

pub const READER_KIND_ZEBRA: &str = "ZEBRA";
pub const READER_KIND_RFID: &str = "RFID";
pub const READER_KIND_IMPINJ: &str = "IMPINJ";

pub const AUTO_CONNECT_TRUE: u8 = 1;
pub const AUTO_CONNECT_FALSE: u8 = 0;

pub const MAX_ANTENNAS: usize = 16;
pub const ANTENNA_STATUS_NONE: u8 = 0;
pub const ANTENNA_STATUS_DISCONNECTED: u8 = 1;
pub const ANTENNA_STATUS_CONNECTED: u8 = 2;

#[derive(PartialEq, Eq, Clone, Debug)]
pub enum ReaderStatus {
    Disconnected,
    Errored,
    ConnectingKeepalive,
    ConnectingPurgeTags,
    ConnectingSetNoFilter,
    ConnectingSetReaderConfig,
    ConnectingEnableEventsAndReports,
    ConnectingGetReaderConfig,
    ConnectingDeleteAccessSpec,
    ConnectingDeleteRospec,
    ConnectingAddRospec,
    ConnectingEnableRospec,
    ConnectingStartRospec,
    Connected,
    StoppingDisableRospec,
    StoppingDeleteRospec,
    Unknown,
}

impl ReaderStatus {
    /// Connecting or reading: starting the reader now would make a second connection.
    pub fn is_busy(&self) -> bool {
        !matches!(self, ReaderStatus::Disconnected | ReaderStatus::Errored | ReaderStatus::Unknown
            | ReaderStatus::StoppingDisableRospec | ReaderStatus::StoppingDeleteRospec)
    }
}

impl Default for ReaderStatus {
    fn default() -> Self { ReaderStatus::Disconnected }
}

#[derive(Serialize, Deserialize)]
pub struct Reader {
    id: i64,
    nickname: String,
    kind: String,
    ip_address: String,
    port: u16,
    auto_connect: u8,

    #[serde(skip)]
    pub antennas: Arc<Mutex<[u8;MAX_ANTENNAS]>>,

    #[serde(skip)]
    pub socket: sync::Mutex<Option<TcpStream>>,
    #[serde(skip)]
    pub keepalive: Arc<sync::Mutex<bool>>,
    #[serde(skip)]
    pub msg_id: Arc<sync::Mutex<u32>>,

    #[serde(skip)]
    pub status: Arc<sync::Mutex<ReaderStatus>>,
    #[serde(skip)]
    pub status_retries: Arc<sync::Mutex<u16>>,
    
    #[serde(skip)]
    control_sockets: crate::control::client::ControlSockets,
    #[serde(skip)]
    read_repeaters: Arc<Mutex<[bool;MAX_CONNECTED]>>,
    #[serde(skip)]
    readers: Arc<Mutex<Vec<Reader>>>,
    #[serde(skip)]
    uploader: Option<Arc<uploader::Uploader>>,
    /// Set when the reader is asked to stop (and cleared when it's started), so a
    /// reconnector waiting to try again leaves it stopped.
    #[serde(skip)]
    stop_requested: bool,
    /// The name the reading thread gives its reads. Shared with that thread, so a rename
    /// reaches a reader that's already reading.
    #[serde(skip)]
    live_name: Arc<Mutex<String>>,
}

impl Clone for Reader {
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            nickname: self.nickname.clone(),
            kind: self.kind.clone(),
            ip_address: self.ip_address.clone(),
            port: self.port.clone(),
            auto_connect: self.auto_connect.clone(),
            antennas: self.antennas.clone(),
            socket: Mutex::new(None),
            keepalive: self.keepalive.clone(),
            msg_id: self.msg_id.clone(),
            status: self.status.clone(),
            status_retries: self.status_retries.clone(),
            control_sockets: self.control_sockets.clone(),
            read_repeaters: self.read_repeaters.clone(),
            readers: self.readers.clone(),
            uploader: self.uploader.clone(),
            stop_requested: self.stop_requested,
            live_name: self.live_name.clone(),
        }
    }
}

impl Reader {
    pub(crate) fn new_internal(
        id: i64,
        kind: String,
        nickname: String,
        ip_address: String,
        port: u16,
        auto_connect: u8,
    ) -> Reader {
        Reader {
            id,
            kind,
            nickname,
            ip_address,
            port,
            socket: Mutex::new(None),
            keepalive: Arc::new(Mutex::new(true)),
            msg_id: Arc::new(Mutex::new(0)),
            status: Arc::new(Mutex::new(ReaderStatus::Disconnected)),
            status_retries: Arc::new(Mutex::new(0)),
            auto_connect,
            control_sockets: Arc::new(Mutex::new(Default::default())),
            read_repeaters: Arc::new(Mutex::new(Default::default())),
            antennas: Arc::new(Mutex::new([0;MAX_ANTENNAS])),
            readers: Arc::new(Mutex::new(Vec::new())),
            uploader: None,
            stop_requested: false,
            live_name: Arc::new(Mutex::new(String::new())),
        }
    }

    pub fn new_no_repeaters(
        id: i64,
        kind: String,
        nickname: String,
        ip_address: String,
        port: u16,
        auto_connect: u8,
    ) -> Result<Reader, DBError> {
        match kind.as_str() {
            READER_KIND_ZEBRA => {
                return Ok(Reader::new_internal(id, kind, nickname, ip_address, port, auto_connect))
            },
            READER_KIND_IMPINJ => return Err(DBError::DataRetrievalError(String::from("not yet implemented"))),
            READER_KIND_RFID => return Err(DBError::DataRetrievalError(String::from("not yet implemented"))),
            _ => return Err(DBError::DataRetrievalError(String::from("unknown reader kind specified")))
        }
    }

    pub fn new(
        id: i64,
        kind: String,
        nickname: String,
        ip_address: String,
        port: u16,
        auto_connect: u8,
        control_sockets: crate::control::client::ControlSockets,
        read_repeaters: Arc<Mutex<[bool;MAX_CONNECTED]>>,
        readers: Arc<Mutex<Vec<Reader>>>,
    ) -> Result<Reader, DBError> {
        match kind.as_str() {
            READER_KIND_ZEBRA => {
                Ok(Reader {
                    id,
                    kind,
                    nickname,
                    ip_address,
                    port,
                    socket: sync::Mutex::new(None),
                    keepalive: Arc::new(sync::Mutex::new(true)),
                    msg_id: Arc::new(sync::Mutex::new(0)),
                    status: Arc::new(sync::Mutex::new(ReaderStatus::Disconnected)),
                    status_retries: Arc::new(Mutex::new(0)),
                    auto_connect,
                    control_sockets,
                    read_repeaters,
                    antennas: Arc::new(Mutex::new([0;MAX_ANTENNAS])),
                    readers,
                    uploader: None,
                    stop_requested: false,
                    live_name: Arc::new(Mutex::new(String::new())),
                })
            },
            READER_KIND_IMPINJ => return Err(DBError::DataRetrievalError(String::from("not yet implemented"))),
            READER_KIND_RFID => return Err(DBError::DataRetrievalError(String::from("not yet implemented"))),
            _ => return Err(DBError::DataRetrievalError(String::from("unknown reader kind specified")))
        }
    }
    
    pub fn set_id(&mut self, id: i64) {
        self.id = id
    }

    pub fn id(&self) -> i64 {
        self.id
    }

    /// Renames the reader, along with the reads it takes from now on. Before, a reader
    /// renamed while reading kept using its old name until it was started again.
    pub fn set_nickname(&mut self, name: String) {
        if let Ok(mut live) = self.live_name.lock() {
            live.clone_from(&name);
        }
        self.nickname = name
    }

    pub fn nickname(&self) -> &str {
        self.nickname.as_str()
    }
    
    pub fn set_kind(&mut self, kind: String) {
        self.kind = kind
    }

    pub fn kind(&self) -> &str {
        self.kind.as_str()
    }

    pub fn set_ip_address(&mut self, ip_address: String) {
        self.ip_address = ip_address
    }

    pub fn ip_address(&self) -> &str {
        self.ip_address.as_str()
    }

    pub fn set_port(&mut self, port: u16) {
        self.port = port
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn set_auto_connect(&mut self, ac: u8) {
        self.auto_connect = ac
    }

    pub fn auto_connect(&self) -> u8 {
        self.auto_connect
    }

    pub fn set_control_sockets(&mut self, c_sockets: crate::control::client::ControlSockets) {
        self.control_sockets = c_sockets
    }

    pub fn set_read_repeaters(&mut self, r_repeaters: Arc<Mutex<[bool;MAX_CONNECTED]>>) {
        self.read_repeaters = r_repeaters
    }

    pub fn set_readers(&mut self, readers: Arc<Mutex<Vec<Reader>>>) {
        self.readers = readers
    }

    pub fn set_uploader(&mut self, uploader: Arc<uploader::Uploader>) {
        self.uploader = Some(uploader)
    }

    pub fn equal(&self, other: &Reader) -> bool {
        self.nickname == other.nickname() &&
            self.kind == other.kind() &&
            self.ip_address == other.ip_address() &&
            self.port == other.port()
    }

    /// Whether the reader is connected. Waits for the status lock (it's only held
    /// briefly) instead of skipping: a busy lock used to read as "not connected",
    /// so a connected reader could be connected a second time.
    pub fn is_connected(&self) -> Option<bool> {
        let mut output: Option<bool> = None;
        if let Ok(con) = self.status.lock() {
            output = Some(ReaderStatus::Connected == *con)
        }
        output
    }

    /// Whether the reader is connecting or reading. Starting it is skipped while it is:
    /// a reader that hadn't finished connecting used to be connected a second time.
    pub fn is_busy(&self) -> Option<bool> {
        self.status.lock().ok().map(|s| s.is_busy())
    }

    pub fn is_reading(&self) -> Option<bool> {
        self.is_connected()
    }

    /// Stops the reader and keeps it stopped: a reconnector waiting to try again
    /// leaves it alone. Before, one could reconnect a reader after Stop, or while
    /// portal was shutting down.
    pub fn disconnect(&mut self) -> Result<(), &'static str> {
        self.stop_requested = true;
        self.drop_connection();
        Ok(())
    }

    /// Whether the reader was asked to stop since it was last started.
    pub fn stop_requested(&self) -> bool {
        self.stop_requested
    }

    /// Ends the current connection without asking for the reader to stay stopped,
    /// for the reconnector giving up on one of its own attempts.
    pub(crate) fn drop_connection(&mut self) {
        _ = self.stop();
        if let Ok(mut keepalive) = self.keepalive.lock() {
            *keepalive = false;
        };
    }

    pub fn send(&mut self, buf: &[u8]) -> Result<(), &'static str> {
        if let Ok(stream) = self.socket.lock() {
            match &*stream {
                Some(s) => {
                    let mut w_stream = match s.try_clone() {
                        Ok(v) => v,
                        Err(_) => return Err("unable to copy stream")
                    };
                    match w_stream.write_all(buf) {
                        Ok(_) => (),
                        Err(_) => return Err("error writing data")
                    }
                    Ok(())
                },
                None => {
                    Err("not connected")
                },
            }
        } else {
            Err("unable to get mutex")
        }
    }
    
    pub fn get_next_id(&mut self) -> u32 {
        let mut output: u32 = 0;
        if let Ok(mut v) = self.msg_id.lock() {
            output = *v + 1;
            *v = output;
        }
        output
    }

    pub fn connect(
        &mut self,
        sqlite: &Arc<Mutex<sqlite::SQLite>>,
        control: &Arc<Mutex<control::Control>>,
        read_saver: &Arc<processor::ReadSaver>,
        sound: Arc<SoundNotifier>,
        reconnector: Option<Reconnector>,
        notifier: notifier::Notifier,
    ) -> Result<JoinHandle<()>, &'static str> {
        match self.kind.as_str() {
            READER_KIND_ZEBRA => {
                zebra::connect(self, sqlite, control, read_saver, sound, reconnector, notifier)
            }
            _ => {
                sound.notify_custom(SoundType::Malfunction);
                Err("reader type not supported")
            }
        }
    }

    pub fn stop(&mut self) -> Result<(), &'static str>  {
        match self.kind.as_str() {
            READER_KIND_ZEBRA => {
                zebra::stop_reader(self)
            }
            _ => {
                Err("reader type not supported")
            }
        }
    }
}
