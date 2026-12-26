use std::io::{self, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use denial_cast_protocol::*;

use crate::input::Injector;

#[derive(Clone)]
pub struct Hub {
    clients: Arc<Mutex<Vec<Sender<Vec<u8>>>>>,
    hello: Arc<Mutex<Option<Vec<u8>>>>,
    history: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Hub {
    pub fn new() -> Self {
        Self {
            clients: Arc::new(Mutex::new(Vec::new())),
            hello: Arc::new(Mutex::new(None)),
            history: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn set_hello(&self, hello: Hello) {
        let mut bytes = Vec::new();
        let _ = write_hello(&mut bytes, &hello);
        *self.hello.lock().unwrap() = Some(bytes);
    }

    pub fn broadcast(&self, packet: Vec<u8>) {
        let mut clients = self.clients.lock().unwrap();
        let mut history = self.history.lock().unwrap();
        let key = packet.windows(5).any(|w| w == [0, 0, 0, 1, 0x67])
            || packet.windows(4).any(|w| w == [0, 0, 1, 0x67]);
        if key {
            history.clear();
        }
        history.push(packet.clone());
        if history.len() > 240 {
            history.remove(0);
        }
        drop(history);
        clients.retain(|client| client.send(packet.clone()).is_ok());
    }
}

/// Takes over a client connection: sends the Hello packet, feeds it the
/// server's packets from the hub, and injects its input events.
fn handle_client(stream: TcpStream, hub: Hub, injector: Arc<Mutex<Injector>>) {
    let _ = stream.set_nodelay(true);
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let Ok(mut reader) = stream.try_clone() else {
        return;
    };
    let hello = {
        let start = Instant::now();
        loop {
            if let Some(hello) = hub.hello.lock().unwrap().clone() {
                break Some(hello);
            }
            if start.elapsed() > Duration::from_secs(5) {
                break None;
            }
            thread::sleep(Duration::from_millis(10));
        }
    };
    let Some(hello) = hello else {
        return;
    };
    if writer.write_all(&hello).is_err() {
        return;
    }
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let backlog = {
        let mut clients = hub.clients.lock().unwrap();
        clients.push(tx);
        hub.history.lock().unwrap().clone()
    };
    thread::spawn(move || {
        for packet in backlog {
            if writer.write_all(&packet).is_err() {
                return;
            }
        }
        while let Ok(packet) = rx.recv() {
            if writer.write_all(&packet).is_err() {
                break;
            }
        }
    });
    loop {
        match read_client_packet(&mut reader) {
            Ok(Some(event)) => injector.lock().unwrap().apply(&event),
            Ok(None) => {}
            Err(_) => break,
        }
    }
}

pub fn serve(addr: &str, hub: Hub, injector: Arc<Mutex<Injector>>) -> io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    eprintln!("denial-cast: listening on {addr}");
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let hub = hub.clone();
        let injector = injector.clone();
        thread::spawn(move || handle_client(stream, hub, injector));
    }
    Ok(())
}
