//! Waiting for threads to stop during shutdown.

use std::{sync::{mpsc, Arc, Mutex}, thread, time::{Duration, Instant}};

use crate::control::socket::join_all;

#[test]
fn join_all_waits_for_every_thread() {
    let done = Arc::new(Mutex::new(0));
    let handles = (0..3).map(|i| {
        let done = done.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(20 * i));
            *done.lock().unwrap() += 1;
        })
    }).collect();
    let joiners = Arc::new(Mutex::new(handles));
    assert!(join_all(&joiners, Duration::from_secs(5)));
    assert_eq!(*done.lock().unwrap(), 3);
    assert!(joiners.lock().unwrap().is_empty());
}

#[test]
fn join_all_with_nothing_to_wait_for() {
    let joiners = Arc::new(Mutex::new(Vec::new()));
    let begin = Instant::now();
    assert!(join_all(&joiners, Duration::from_secs(5)));
    assert!(begin.elapsed() < Duration::from_secs(1));
}

#[test]
fn join_all_gives_up_after_the_limit() {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let stuck = thread::spawn(move || { _ = release_rx.recv(); });
    let joiners = Arc::new(Mutex::new(vec![stuck]));
    let begin = Instant::now();
    assert!(!join_all(&joiners, Duration::from_millis(200)));
    let waited = begin.elapsed();
    assert!(waited >= Duration::from_millis(200) && waited < Duration::from_secs(2), "waited {waited:?}");
    drop(release_tx); // let the stuck thread finish
}

#[test]
fn join_all_includes_threads_added_while_waiting() {
    let joiners: Arc<Mutex<Vec<thread::JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
    let finished = Arc::new(Mutex::new(false));
    let (t_joiners, t_finished) = (joiners.clone(), finished.clone());
    // Like a reader reconnecting during shutdown: one thread starts another.
    let first = thread::spawn(move || {
        let late = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            *t_finished.lock().unwrap() = true;
        });
        t_joiners.lock().unwrap().push(late);
    });
    joiners.lock().unwrap().push(first);
    assert!(join_all(&joiners, Duration::from_secs(5)));
    assert!(*finished.lock().unwrap(), "thread added during the wait was joined");
}

#[test]
fn clients_are_told_portal_is_shutting_down() {
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use crate::control::{client::{Client, ControlSockets}, socket::{handle_stream, MAX_CONNECTED}, sound::Sounds, Control};
    use crate::reader::auto_connect::State;
    use crate::remote::uploader::{info::UploadInfo, Status, Uploader};

    let path = "./test_shutting_down_message.sqlite";
    let mut sq = crate::database::sqlite::tests::setup_tests(path);
    let control = Arc::new(Mutex::new(Control::new(&mut sq).unwrap()));
    let sqlite = Arc::new(Mutex::new(sq));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let app = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    app.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let (stream, _) = listener.accept().unwrap();
    let client = Client::new(&stream).unwrap();
    let sockets: ControlSockets = Arc::new(Mutex::new(Default::default()));
    sockets.lock().unwrap()[0] = Some(client.clone());
    // Portal has been told to stop.
    let keepalive = Arc::new(Mutex::new(false));
    let info = Arc::new(Mutex::new(UploadInfo::new(Status::Unknown, 0, 0)));
    handle_stream(
        0,
        stream,
        client,
        keepalive.clone(),
        control.clone(),
        &0,
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new([false; MAX_CONNECTED])),
        sockets.clone(),
        sqlite.clone(),
        Arc::new(Uploader::new(keepalive.clone(), sqlite.clone(), sockets.clone(), control.clone(), info)),
        Arc::new(Mutex::new(State::Finished)),
        Arc::new(crate::processor::ReadSaver::new(sqlite.clone())),
        Sounds::new(control.clone(), keepalive.clone()).get_notifier(),
        crate::notifier::Notifier::new(keepalive, control),
    );
    assert!(sockets.lock().unwrap()[0].is_none(), "slot freed");
    let got: Vec<String> = BufReader::new(app).lines().map_while(|l| l.ok()).collect();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[0].contains("SHUTTING_DOWN"), "{got:?}");
    assert!(got[1].contains("disconnect"), "{got:?}");
    drop(sqlite);
    _ = std::fs::remove_file(path);
}
