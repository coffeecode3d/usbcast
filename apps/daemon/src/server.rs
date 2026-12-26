use std::collections::HashMap;
use std::io::{self, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use usbcast_protocol::*;

use crate::input::Injector;

#[derive(Clone)]
pub struct Hub {
    clients: Arc<Mutex<HashMap<u64, Sender<Vec<u8>>>>>,
    next: Arc<AtomicU64>,
    hello: Arc<Mutex<Option<Vec<u8>>>>,
    /// Bumped whenever a client joins, so the capture loop restarts its
    /// encoder and gives everyone a fresh SPS/PPS/IDR.
    epoch: Arc<AtomicU64>,
}

impl Hub {
    pub fn new() -> Self {
        Self {
            clients: Arc::new(Mutex::new(HashMap::new())),
            next: Arc::new(AtomicU64::new(1)),
            hello: Arc::new(Mutex::new(None)),
            epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn set_hello(&self, hello: Hello) {
        let mut bytes = Vec::new();
        let _ = write_hello(&mut bytes, &hello);
        *self.hello.lock().unwrap() = Some(bytes);
    }

    pub fn register(&self, tx: Sender<Vec<u8>>) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.clients.lock().unwrap().insert(id, tx);
        self.epoch.fetch_add(1, Ordering::SeqCst);
        id
    }

    pub fn unregister(&self, id: u64) {
        self.clients.lock().unwrap().remove(&id);
    }

    pub fn has_clients(&self) -> bool {
        !self.clients.lock().unwrap().is_empty()
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    pub fn broadcast(&self, packet: Vec<u8>) {
        let mut clients = self.clients.lock().unwrap();
        clients.retain(|_, client| client.send(packet.clone()).is_ok());
    }
}

/// Takes over a client connection: sends the Hello packet, feeds it the
/// server's packets from the hub, and injects its input events.
fn handle_client(stream: TcpStream, hub: Hub, injector: Arc<Mutex<Injector>>) {
    let _ = stream.set_nodelay(true);
    let Ok(mut writer) = stream.try_clone() else { return };
    let Ok(mut reader) = stream.try_clone() else { return };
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
    let Some(hello) = hello else { return };
    if writer.write_all(&hello).is_err() {
        return;
    }
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let id = hub.register(tx);
    thread::spawn(move || {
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
    hub.unregister(id);
}

pub fn serve(addr: &str, hub: Hub, injector: Arc<Mutex<Injector>>) -> io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    eprintln!("usbcast: listening on {addr}");
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let hub = hub.clone();
        let injector = injector.clone();
        thread::spawn(move || handle_client(stream, hub, injector));
    }
    Ok(())
}
