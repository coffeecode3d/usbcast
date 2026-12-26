//! Screen capture of the Denial Wayland output through wlr-screencopy, with
//! several frames pipelined in flight so a compositor tick can complete more
//! than one capture.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};

use wayland_client::{
    Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle, WEnum, backend::ObjectId,
    delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer,
        wl_output::WlOutput,
        wl_registry::WlRegistry,
        wl_shm::{Format as WlShmFormat, WlShm},
        wl_shm_pool::WlShmPool,
    },
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{Event as FrameEvent, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

const PIPELINE: usize = 8;

struct BufferInfo {
    format: WlShmFormat,
    width: u32,
    height: u32,
    stride: u32,
}

#[derive(Default)]
struct Events {
    infos: HashMap<ObjectId, BufferInfo>,
    done: HashMap<ObjectId, bool>,
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for Events {
    fn event(
        state: &mut Self,
        proxy: &ZwlrScreencopyFrameV1,
        event: FrameEvent,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let id = proxy.id();
        match event {
            FrameEvent::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                if let WEnum::Value(format) = format {
                    state.infos.insert(
                        id,
                        BufferInfo {
                            format,
                            width,
                            height,
                            stride,
                        },
                    );
                }
            }
            FrameEvent::Ready { .. } => {
                state.done.insert(id, true);
            }
            FrameEvent::Failed => {
                state.done.insert(id, false);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Events {
    fn event(
        _state: &mut Self,
        _proxy: &WlRegistry,
        _event: <WlRegistry as Proxy>::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(Events: ignore WlBuffer);
delegate_noop!(Events: ignore WlOutput);
delegate_noop!(Events: ignore WlShm);
delegate_noop!(Events: ignore ZwlrScreencopyManagerV1);
delegate_noop!(Events: ignore WlShmPool);

fn way(error: DispatchError) -> io::Error {
    io::Error::other(format!("wayland: {error}"))
}

pub struct Grabbed {
    pub width: u32,
    pub height: u32,
    /// Rows of BGRA, stride == width * 4.
    pub bgra: Vec<u8>,
}

struct InFlight {
    frame: ZwlrScreencopyFrameV1,
    buffer: WlBuffer,
    pool: WlShmPool,
    pool_fd: OwnedFd,
    ptr: *mut libc::c_void,
    size: usize,
    width: u32,
    height: u32,
    stride: u32,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
        self.frame.destroy();
        if !self.ptr.is_null() {
            unsafe { libc::munmap(self.ptr, self.size) };
        }
    }
}

pub struct Capture {
    _conn: Connection,
    events: Events,
    queue: EventQueue<Events>,
    qh: QueueHandle<Events>,
    manager: ZwlrScreencopyManagerV1,
    output: WlOutput,
    shm: WlShm,
    inflight: Vec<InFlight>,
    ready: VecDeque<Grabbed>,
}

impl Capture {
    pub fn connect() -> io::Result<Self> {
        let conn = Connection::connect_to_env()
            .map_err(|e| io::Error::other(format!("wayland connect: {e}")))?;
        let (globals, queue) = registry_queue_init::<Events>(&conn)
            .map_err(|e| io::Error::other(format!("wayland registry: {e}")))?;
        let qh = queue.handle();
        let manager: ZwlrScreencopyManagerV1 = globals
            .bind(&qh, 1..=3, ())
            .map_err(|e| io::Error::other(format!("wlr-screencopy: {e}")))?;
        let shm: WlShm = globals
            .bind(&qh, 1..=1, ())
            .map_err(|e| io::Error::other(format!("wl_shm: {e}")))?;
        let output: WlOutput = globals
            .bind(&qh, 1..=4, ())
            .map_err(|e| io::Error::other(format!("wl_output: {e}")))?;
        Ok(Self {
            _conn: conn,
            events: Events::default(),
            queue,
            qh,
            manager,
            output,
            shm,
            inflight: Vec::new(),
            ready: VecDeque::new(),
        })
    }

    fn start_one(&mut self) -> io::Result<()> {
        let frame = self.manager.capture_output(0, &self.output, &self.qh, ());
        let id = frame.id();
        while !self.events.infos.contains_key(&id) && !self.events.done.contains_key(&id) {
            self.queue.roundtrip(&mut self.events).map_err(way)?;
        }
        if self.events.done.get(&id) == Some(&false) || self.events.done.contains_key(&id) {
            self.events.infos.remove(&id);
            self.events.done.remove(&id);
            frame.destroy();
            return Err(io::Error::other("screencopy failed"));
        }
        let info = self.events.infos.remove(&id).unwrap();
        if info.width == 0 || info.height == 0 || info.stride < info.width * 4 {
            frame.destroy();
            return Err(io::Error::other("unsupported screencopy buffer"));
        }
        let size = info.stride as usize * info.height as usize;
        let fd = unsafe {
            libc::memfd_create(b"usbcast\0".as_ptr() as *const libc::c_char, 0)
        };
        if fd < 0 {
            frame.destroy();
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::ftruncate(fd, size as libc::off_t) } < 0 {
            unsafe { libc::close(fd) };
            frame.destroy();
            return Err(io::Error::last_os_error());
        }
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            unsafe { libc::close(fd) };
            frame.destroy();
            return Err(io::Error::last_os_error());
        }
        let pool_fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let pool = self
            .shm
            .create_pool(pool_fd.as_fd(), size as i32, &self.qh, ());
        let buffer = pool.create_buffer(
            0,
            info.width as i32,
            info.height as i32,
            info.stride as i32,
            info.format,
            &self.qh,
            (),
        );
        frame.copy(&buffer);
        self.inflight.push(InFlight {
            frame,
            buffer,
            pool,
            pool_fd,
            ptr,
            size,
            width: info.width,
            height: info.height,
            stride: info.stride,
        });
        Ok(())
    }

    /// Takes the oldest completed frame downscaled by `div` (BGRA, nearest
    /// sampling), refilling the pipeline before it returns so captures
    /// overlap whenever the compositor allows it.
    pub fn grab(&mut self, div: u32) -> io::Result<Grabbed> {
        while self.inflight.len() < PIPELINE {
            self.start_one()?;
        }
        loop {
            self.queue.roundtrip(&mut self.events).map_err(way)?;
            let mut index = 0;
            while index < self.inflight.len() {
                let id = self.inflight[index].frame.id();
                if let Some(ok) = self.events.done.remove(&id) {
                    self.events.infos.remove(&id);
                    let item = self.inflight.remove(index);
                    if !ok {
                        drop(item);
                        continue;
                    }
                    let (width, height, stride) = (item.width, item.height, item.stride);
                    let d = div.max(1) as usize;
                    let (ow, oh) = ((width as usize / d) as u32, (height as usize / d) as u32);
                    let src = unsafe {
                        std::slice::from_raw_parts(item.ptr as *const u8, item.size)
                    };
                    let mut bgra = vec![0u8; ow as usize * oh as usize * 4];
                    if d == 1 && stride as usize == width as usize * 4 {
                        let n = bgra.len();
                        bgra.copy_from_slice(&src[..n]);
                    } else {
                        for y in 0..oh as usize {
                            let sy = y * d;
                            let src_row = &src[sy * stride as usize..];
                            let dst_row = &mut bgra[y * ow as usize * 4..(y + 1) * ow as usize * 4];
                            for x in 0..ow as usize {
                                let sx = x * d * 4;
                                dst_row[x * 4..x * 4 + 4]
                                    .copy_from_slice(&src_row[sx..sx + 4]);
                            }
                        }
                    }
                    drop(item);
                    self.ready.push_back(Grabbed { width: ow, height: oh, bgra });
                } else {
                    index += 1;
                }
            }
            if let Some(frame) = self.ready.pop_front() {
                while self.inflight.len() < PIPELINE {
                    if self.start_one().is_err() {
                        break;
                    }
                }
                return Ok(frame);
            }
        }
    }
}
