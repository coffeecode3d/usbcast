//! usbcast client: receives the phone's screen over the USB ECM link and
//! draws it in a GPUI window dressed with Denial's own look.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use usbcast_protocol::*;
use denial_look::Look;
use denial_look_gpui::{backing, island, say, solid};
use gpui::{
    AnyElement, App, Bounds, Context, Div, Entity, FocusHandle, Focusable, Font, FontWeight,
    IntoElement, MouseButton, MouseMoveEvent, ObjectFit, Pixels, Point,
    QuitMode, Render, RenderImage, SharedString, Stateful, StyleRefinement, Window,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, actions, div, img, prelude::*, px,
    size,
};
use gpui_platform::application;
use image::{Frame, RgbaImage};

actions!(client, [Escape]);

enum UiEvent {
    Status(String),
    Size(u32, u32),
    Frame { width: u32, height: u32, bgra: Vec<u8> },
}

struct Client {
    look: Rc<Look>,
    font: Font,
    focus_handle: FocusHandle,
    frame: Option<Arc<RenderImage>>,
    phone_aspect: f32,
    status: String,
    connected: bool,
    queue: Arc<Mutex<VecDeque<InputEvent>>>,
    pressing: bool,
    fps_frames: u32,
    fps_since: Instant,
    fps: f32,
    controls: bool,
}

impl Focusable for Client {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Client {
    fn new(address: String, cx: &mut Context<Self>) -> Self {
        let look = Rc::new(Look::load());
        let font = gpui::font(look.font_family(&cx.text_system().all_font_names()));
        let (tx, rx) = async_channel::unbounded::<UiEvent>();
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        {
            let tx = tx.clone();
            let queue = queue.clone();
            thread::spawn(move || net_loop(address, tx, queue));
        }
        let state = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            while let Ok(event) = rx.recv().await {
                // Keep only the newest picture if frames arrived faster than
                // the window could paint them; never build a backlog.
                let mut events = vec![event];
                while let Ok(next) = rx.try_recv() {
                    events.push(next);
                }
                let last_frame = events
                    .iter()
                    .rposition(|event| matches!(event, UiEvent::Frame { .. }));
                let _ = state.update(cx, |client, cx| {
                    for (index, event) in events.into_iter().enumerate() {
                        if matches!(event, UiEvent::Frame { .. })
                            && Some(index) != last_frame
                        {
                            continue;
                        }
                        match event {
                        UiEvent::Status(status) => {
                            client.connected = status == "connected";
                            client.status = status;
                        }
                        UiEvent::Size(w, h) => {
                            if h > 0 {
                                client.phone_aspect = w as f32 / h as f32;
                            }
                        }
                        UiEvent::Frame { width, height, bgra } => {
                            if let Some(image) = RgbaImage::from_raw(width, height, bgra) {
                                let bitmap: Arc<RenderImage> =
                                    Arc::new(RenderImage::new([Frame::new(image)]));
                                if let Some(old) = client.frame.replace(bitmap) {
                                    cx.drop_image(old, None);
                                }
                                client.phone_aspect = width as f32 / height.max(1) as f32;
                                client.fps_frames += 1;
                                let elapsed = client.fps_since.elapsed().as_secs_f32();
                                if elapsed >= 0.5 {
                                    client.fps = client.fps_frames as f32 / elapsed;
                                    client.fps_frames = 0;
                                    client.fps_since = Instant::now();
                                }
                            }
                        }
                    }
                    }
                    cx.notify();
                });
                // Let GPUI paint and process input between frames instead of
                // staying inside this task while the decoder is busy.
                cx.background_executor()
                    .timer(Duration::from_millis(2))
                    .await;
            }
        })
        .detach();
        Self {
            look,
            font,
            focus_handle: cx.focus_handle(),
            frame: None,
            phone_aspect: 1440.0 / 3120.0,
            status: "connecting".into(),
            connected: false,
            queue,
            pressing: false,
            fps_frames: 0,
            fps_since: Instant::now(),
            fps: 0.0,
            controls: true,
        }
    }

    fn send(&self, event: InputEvent) {
        self.queue.lock().unwrap().push_back(event);
    }

    /// Where the phone's picture sits inside `viewport`, in pixels.
    fn picture_rect(&self, viewport: gpui::Size<Pixels>) -> (f32, f32, f32, f32) {
        let vw = f32::from(viewport.width);
        let vh = f32::from(viewport.height);
        let pw = self.phone_aspect;
        let ph = 1.0;
        let scale = (vw / pw).min(vh / ph);
        let w = pw * scale;
        let h = ph * scale;
        ((vw - w) / 2.0, (vh - h) / 2.0, w, h)
    }

    fn normalise(&self, position: Point<Pixels>, window: &Window) -> Option<(u16, u16)> {
        let (left, top, w, h) = self.picture_rect(window.viewport_size());
        let x = (f32::from(position.x) - left) / w;
        let y = (f32::from(position.y) - top) / h;
        if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
            return None;
        }
        Some((
            (x * 65535.0).round() as u16,
            (y * 65535.0).round() as u16,
        ))
    }

    fn mouse_down(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            return;
        }
        window.focus(&self.focus_handle, cx);
        if let Some((x, y)) = self.normalise(event.position, window) {
            self.pressing = true;
            self.send(InputEvent {
                kind: INPUT_DOWN,
                x,
                y,
                buttons: 1,
                detail: 0,
            });
        }
    }

    fn mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if !self.pressing && event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        if let Some((x, y)) = self.normalise(event.position, window) {
            self.pressing = true;
            self.send(InputEvent {
                kind: INPUT_MOVE,
                x,
                y,
                buttons: 1,
                detail: 0,
            });
        }
    }

    fn mouse_up(
        &mut self,
        event: &gpui::MouseUpEvent,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left || !self.pressing {
            return;
        }
        self.pressing = false;
        let (x, y) = self
            .normalise(event.position, window)
            .unwrap_or((32767, 32767));
        self.send(InputEvent {
            kind: INPUT_UP,
            x,
            y,
            buttons: 0,
            detail: 0,
        });
    }

    fn key_down(&mut self, event: &gpui::KeyDownEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        if let Some(code) = linux_keycode(event.keystroke.key.as_str()) {
            self.send(InputEvent {
                kind: INPUT_KEY_DOWN,
                x: 0,
                y: 0,
                buttons: 0,
                detail: code,
            });
            self.send(InputEvent {
                kind: INPUT_KEY_UP,
                x: 0,
                y: 0,
                buttons: 0,
                detail: code,
            });
        }
    }

    fn toolbar(&self) -> Div {
        let dot = if self.connected {
            solid(self.look.palette.success)
        } else {
            solid(self.look.palette.error)
        };
        let title = if self.connected {
            format!("usbcast  ·  {:.0} fps", self.fps)
        } else {
            format!("usbcast  ·  {}", self.status)
        };
        island(&self.look)
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(14.))
            .py(px(9.))
            .child(div().size(px(9.)).rounded(px(5.)).bg(dot))
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .ml(px(6.))
                    .text_size(px(11.))
                    .text_color(solid(self.look.palette.secondary))
                    .child(say("USB")),
            )
    }
}

impl Render for Client {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let radius = px(self.look.interface_radius.min(18.0) * 1.0);
        let bg = backing(&self.look);
        let frame = self.frame.clone();
        let waiting = frame.is_none();
        let connected = self.connected;
        let status = self.status.clone();
        let toolbar = self.controls.then(|| {
            div()
                .absolute()
                .top(px(12.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(self.toolbar())
        });
        div()
            .key_context("Client")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &Escape, _, cx| cx.quit()))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_key_down(cx.listener(Self::key_down))
            .relative()
            .size_full()
            .bg(bg)
            .text_color(solid(self.look.palette.foreground))
            .font(self.font.clone())
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_some(frame, |root, image| {
                        root.child(
                            img(image)
                                .w_full()
                                .h_full()
                                .object_fit(ObjectFit::Contain),
                        )
                    })
                    .when(waiting, |root| {
                        root.child(
                            island(&self.look)
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(8.))
                                .px(px(20.))
                                .py(px(16.))
                                .child(
                                    div()
                                        .text_size(px(16.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(say(if connected {
                                            "Waiting for the phone's picture"
                                        } else {
                                            "Waiting for the phone"
                                        })),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(solid(self.look.palette.secondary))
                                        .child(SharedString::from(status)),
                                ),
                        )
                    }),
            )
            .children(toolbar)
    }
}

fn net_loop(address: String, tx: async_channel::Sender<UiEvent>, queue: Arc<Mutex<VecDeque<InputEvent>>>)
{
    loop {
        let _ = tx.send_blocking(UiEvent::Status(format!("connecting to {address}")));
        match TcpStream::connect(&address) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                let _ = tx.send_blocking(UiEvent::Status("connected".into()));
                if let Err(error) = session(stream, &tx, &queue) {
                    let _ = tx.send_blocking(UiEvent::Status(format!("disconnected: {error}")));
                }
                let _ = tx.send_blocking(UiEvent::Status("disconnected".into()));
            }
            Err(error) => {
                let _ = tx.send_blocking(UiEvent::Status(format!("{error}")));
            }
        }
        thread::sleep(Duration::from_millis(800));
    }
}

fn session(
    stream: TcpStream,
    tx: &async_channel::Sender<UiEvent>,
    queue: &Arc<Mutex<VecDeque<InputEvent>>>,
) -> io::Result<()> {
    let mut reader = stream.try_clone()?;
    let mut writer = stream;
    let alive = Arc::new(AtomicBool::new(true));
    {
        let alive = alive.clone();
        let queue = queue.clone();
        thread::spawn(move || {
            while alive.load(Ordering::Relaxed) {
                let events: Vec<InputEvent> = {
                    let mut q = queue.lock().unwrap();
                    q.drain(..).collect()
                };
                for event in events {
                    if write_input(&mut writer, &event).is_err() {
                        alive.store(false, Ordering::Relaxed);
                        return;
                    }
                }
                thread::sleep(Duration::from_millis(4));
            }
        });
    }
    let hello = loop {
        match read_server_packet(&mut reader)? {
            ServerPacket::Hello(hello) => break hello,
            ServerPacket::Ping => {}
            _ => {}
        }
    };
    let _ = tx.send_blocking(UiEvent::Size(hello.width, hello.height));
    if hello.codec == CODEC_MJPEG {
        loop {
            match read_server_packet(&mut reader) {
                Ok(ServerPacket::Video(chunk)) => {
                    let Ok(image) = image::load_from_memory(&chunk.data) else {
                        continue;
                    };
                    let mut rgba = image.to_rgba8();
                    for px in rgba.chunks_exact_mut(4) {
                        px.swap(0, 2);
                    }
                    let (w, h) = rgba.dimensions();
                    let _ = tx.send_blocking(UiEvent::Frame {
                        width: w,
                        height: h,
                        bgra: rgba.into_raw(),
                    });
                }
                Ok(ServerPacket::Ping) => {}
                Ok(_) => {}
                Err(_) => break,
            }
        }
    } else {
        let mut decoder = Decoder::spawn(hello.width, hello.height, tx.clone())?;
        loop {
            match read_server_packet(&mut reader) {
                Ok(ServerPacket::Video(chunk)) => decoder.write(&chunk.data)?,
                Ok(ServerPacket::Ping) => {}
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    alive.store(false, Ordering::Relaxed);
    Ok(())
}

struct Decoder {
    _child: Child,
    stdin: ChildStdin,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self._child.kill();
        let _ = self._child.wait();
    }
}

impl Decoder {
    fn spawn(
        width: u32,
        height: u32,
        tx: async_channel::Sender<UiEvent>,
    ) -> io::Result<Self> {
        let mut child = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-probesize",
                "32",
                "-analyzeduration",
                "0",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "bgra",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("ffmpeg stdin"))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("ffmpeg stdout"))?;
        thread::spawn(move || {
            let size = width as usize * height as usize * 4;
            let mut frame = vec![0u8; size];
            loop {
                let mut filled = 0;
                while filled < size {
                    match stdout.read(&mut frame[filled..]) {
                        Ok(0) => return,
                        Ok(n) => filled += n,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => return,
                    }
                }
                if tx
                    .send_blocking(UiEvent::Frame {
                        width,
                        height,
                        bgra: frame.clone(),
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        Ok(Self {
            _child: child,
            stdin,
        })
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.stdin.write_all(data)?;
        self.stdin.flush()
    }
}

fn linux_keycode(key: &str) -> Option<i32> {
    let code = match key {
        "escape" => 1,
        "backspace" => 14,
        "tab" => 15,
        "enter" | "return" => 28,
        "leftctrl" | "control" => 29,
        "leftshift" | "shift" => 42,
        "leftalt" | "alt" => 56,
        "space" => 57,
        "up" => 103,
        "left" => 105,
        "right" => 106,
        "down" => 108,
        "delete" => 111,
        "home" => 102,
        "end" => 107,
        "-" => 12,
        "=" => 13,
        "[" => 26,
        "]" => 27,
        ";" => 39,
        "'" => 40,
        "`" => 41,
        "\\" => 43,
        "," => 51,
        "." => 52,
        "/" => 53,
        c if c.len() == 1 => {
            let ch = c.chars().next()?;
            match ch {
                'a'..='z' => {
                    const ROW: [i32; 10] = [30, 48, 46, 32, 18, 33, 34, 35, 23, 36];
                    const MID: [i32; 9] = [16, 31, 50, 50, 19, 49, 17, 45, 47];
                    const BOT: [i32; 7] = [44, 22, 3, 54, 37, 53, 38];
                    let text = ch.to_string();
                    let at = "qwertyuiop".find(&text).or_else(|| "asdfghjkl".find(&text)).or_else(|| "zxcvbnm".find(&text));
                    // find() returns byte offset; all these letters are ASCII, one byte each.
                    match at {
                        Some(i) if i < ROW.len() && text.as_bytes()[0] >= b'q' => ROW[i],
                        Some(i) if i < MID.len() && text.as_bytes()[0] >= b'a' && text.as_bytes()[0] <= b'l' => MID[i],
                        Some(i) if i < BOT.len() => BOT[i],
                        _ => return None,
                    }
                }
                '1'..='9' => 2 + (ch as i32 - '1' as i32),
                '0' => 11,
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(code)
}

fn main() {
    let address = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "10.77.71.2:27183".into());
    denial_look_gpui::zoom_app(denial_look::Surface::Window);
    application()
        .with_assets(denial_look_gpui::Assets)
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            cx.bind_keys([gpui::KeyBinding::new("escape", Escape, None)]);
            let bounds = Bounds::centered(None, size(px(520.), px(1040.)), cx);
            let open = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_background: WindowBackgroundAppearance::Transparent,
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("usbcast".into()),
                        ..Default::default()
                    }),
                    app_id: Some("io.github.coffeecode3d.Usbcast".into()),
                    ..Default::default()
                },
                move |window, cx| {
                    let address = address.clone();
                    let client = cx.new(|cx| Client::new(address, cx));
                    let focus = client.read(cx).focus_handle.clone();
                    window.focus(&focus, cx);
                    client
                },
            );
            cx.spawn(async move |cx| {
                if let Ok(window) = open.await {
                    let _ = window.update(cx, |_, window, _| window.activate_window());
                }
            })
            .detach();
            cx.activate(true);
        });
}
