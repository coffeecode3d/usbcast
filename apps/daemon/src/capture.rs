//! Screen capture of the Denial Wayland output through wlr-screencopy.

use std::io;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};

use wayland_client::{
    Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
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

struct BufferInfo {
    format: WlShmFormat,
    width: u32,
    height: u32,
    stride: u32,
}

#[derive(Default)]
struct Events {
    info: Option<BufferInfo>,
    ready: bool,
    failed: bool,
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for Events {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrScreencopyFrameV1,
        event: FrameEvent,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            FrameEvent::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                if let WEnum::Value(format) = format {
                    state.info = Some(BufferInfo {
                        format,
                        width,
                        height,
                        stride,
                    });
                }
            }
            FrameEvent::Ready { .. } => state.ready = true,
            FrameEvent::Failed => state.failed = true,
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

pub struct Capture {
    _conn: Connection,
    events: Events,
    queue: EventQueue<Events>,
    qh: QueueHandle<Events>,
    manager: ZwlrScreencopyManagerV1,
    output: WlOutput,
    shm: WlShm,
}

pub struct Grabbed {
    pub width: u32,
    pub height: u32,
    /// Rows of BGRA, stride == width * 4.
    pub bgra: Vec<u8>,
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
        })
    }

    pub fn grab(&mut self) -> io::Result<Grabbed> {
        let debug = std::env::var_os("USBCAST_CAP_DEBUG").is_some();
        let t0 = std::time::Instant::now();
        self.events = Events::default();
        let frame = self.manager.capture_output(0, &self.output, &self.qh, ());
        while self.events.info.is_none() && !self.events.failed {
            self.queue.roundtrip(&mut self.events).map_err(way)?;
        }
        if self.events.failed {
            frame.destroy();
            return Err(io::Error::other("screencopy failed"));
        }
        let info = self.events.info.take().unwrap();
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
        let t1 = std::time::Instant::now();
        frame.copy(&buffer);
        self.events.ready = false;
        self.events.failed = false;
        while !self.events.ready && !self.events.failed {
            self.queue.roundtrip(&mut self.events).map_err(way)?;
        }
        let t2 = std::time::Instant::now();
        let failed = self.events.failed;
        let bgra = if failed {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(ptr as *const u8, size).to_vec() }
        };
        buffer.destroy();
        pool.destroy();
        frame.destroy();
        drop(pool_fd);
        unsafe { libc::munmap(ptr, size) };
        if debug {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n < 8 {
                eprintln!("cap: alloc+first {:.1} ms, ready {:.1} ms, copy+free {:.1} ms", (t1-t0).as_secs_f32()*1000.0, (t2-t1).as_secs_f32()*1000.0, t2.elapsed().as_secs_f32()*1000.0);
            }
        }
        if failed {
            return Err(io::Error::other("screencopy buffer failed"));
        }
        // Drop any row padding so callers always see tightly packed BGRA.
        let row = info.width as usize * 4;
        let bgra = if info.stride as usize == row {
            bgra
        } else {
            let (width, height) = (info.width as usize, info.height as usize);
            let mut tight = Vec::with_capacity(width * height * 4);
            for y in 0..height {
                let start = y * info.stride as usize;
                if start + row <= bgra.len() {
                    tight.extend_from_slice(&bgra[start..start + row]);
                }
            }
            tight
        };
        Ok(Grabbed {
            width: info.width,
            height: info.height,
            bgra,
        })
    }
}
