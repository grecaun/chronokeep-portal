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

//! Tests for the control socket, one file per part.

use std::{sync::{Arc, Mutex}, time::Duration};

use super::{find_json_end, parse_request, requests::Request};

mod messages;
mod received;
mod manual_upload;
mod shutdown;
mod clients;
mod upload_reads;
mod api_save;
mod readers;
mod settings;

/// Splits a buffer into messages the same way `handle_stream` does.
fn split(buffer: &str) -> Vec<String> {
    let mut buf = String::from(buffer);
    let mut out = Vec::new();
    while buf.len() > 0 {
        let mut end = find_json_end(&buf);
        if end < buf.len() {
            end += 1;
        }
        out.push(buf.drain(..end).collect());
    }
    out
}

/// Parses every message in a buffer, failing the test if one doesn't parse.
fn parse_all(buffer: &str) -> Vec<Request> {
    split(buffer).iter().map(|m| {
        parse_request(m).unwrap_or_else(|e| panic!("couldn't parse {m:?}: {e}"))
    }).collect()
}

/// Runs one client's connection on a new test database at `path`: it sends `input` and
/// hangs up. Returns every line portal sent it.
fn serve(path: &str, keepalive: bool, readers: Arc<Mutex<Vec<crate::reader::Reader>>>, input: &str) -> Vec<String> {
    let got = serve_with(path, keepalive, readers, input, |_, _, _| {});
    _ = std::fs::remove_file(path);
    got
}

/// `serve`, with `prepare` called before the client is. The caller removes the database.
fn serve_with(
    path: &str,
    keepalive: bool,
    readers: Arc<Mutex<Vec<crate::reader::Reader>>>,
    input: &str,
    prepare: impl FnOnce(&Arc<Mutex<crate::control::Control>>, &Arc<Mutex<crate::database::sqlite::SQLite>>, &Arc<crate::remote::uploader::Uploader>),
) -> Vec<String> {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use crate::control::{client::{Client, ControlSockets}, socket::{handle_stream, MAX_CONNECTED}, sound::Sounds, Control};
    use crate::remote::uploader::{info::UploadInfo, Status, Uploader};

    let mut sq = crate::database::sqlite::tests::setup_tests(path);
    let control = Arc::new(Mutex::new(Control::new(&mut sq).unwrap()));
    let sqlite = Arc::new(Mutex::new(sq));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut app = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    app.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    app.write_all(input.as_bytes()).unwrap();
    app.shutdown(Shutdown::Write).unwrap();
    let (stream, _) = listener.accept().unwrap();
    let client = Client::new(&stream).unwrap();
    let sockets: ControlSockets = Arc::new(Mutex::new(Default::default()));
    sockets.lock().unwrap()[0] = Some(client.clone());
    let keepalive = Arc::new(Mutex::new(keepalive));
    let info = Arc::new(Mutex::new(UploadInfo::new(Status::Unknown, 0, 0)));
    let uploader = Arc::new(Uploader::new(keepalive.clone(), sqlite.clone(), sockets.clone(), control.clone(), info));
    prepare(&control, &sqlite, &uploader);
    handle_stream(
        0,
        stream,
        client,
        keepalive.clone(),
        control.clone(),
        &0,
        readers,
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new([false; MAX_CONNECTED])),
        sockets.clone(),
        sqlite.clone(),
        uploader,
        Arc::new(Mutex::new(crate::reader::auto_connect::State::Finished)),
        Arc::new(crate::processor::ReadSaver::new(sqlite.clone())),
        Sounds::new(control.clone(), keepalive.clone()).get_notifier(),
        crate::notifier::Notifier::new(keepalive, control),
    );
    assert!(sockets.lock().unwrap()[0].is_none(), "slot freed");
    BufReader::new(app).lines().map_while(|l| l.ok()).collect()
}
