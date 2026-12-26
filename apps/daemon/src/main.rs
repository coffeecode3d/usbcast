mod capture;
mod encoder;
mod input;
mod portal;
mod server;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use usbcast_protocol::*;

use capture::{Capture, Grabbed};
use encoder::H264Encoder;
use input::Injector;
use server::Hub;

struct Options {
    addr: String,
    fps: u32,
    bitrate: String,
    encoder: String,
    codec: String,
    downscale: u32,
    jpeg_quality: u8,
    capture: String,
    source_size: (u32, u32),
}

impl Default for Options {
    fn default() -> Self {
        Self {
            addr: "0.0.0.0:27183".into(),
            fps: 30,
            bitrate: "8M".into(),
            encoder: "auto".into(),
            codec: "h264".into(),
            downscale: 2,
            jpeg_quality: 80,
            capture: "wlr".into(),
            source_size: (1440, 3120),
        }
    }
}

fn parse_args() -> Options {
    let mut o = Options::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_default();
        match arg.as_str() {
            "--addr" | "--listen" => o.addr = value(),
            "--fps" => o.fps = value().parse().unwrap_or(30),
            "--bitrate" => o.bitrate = value(),
            "--encoder" => o.encoder = value(),
            "--codec" => o.codec = value(),
            "--downscale" => o.downscale = value().parse().unwrap_or(1).max(1),
            "--jpeg-quality" => o.jpeg_quality = value().parse().unwrap_or(80),
            "--capture" => o.capture = value(),
            "--source-size" => {
                let raw = value();
                let mut parts = raw.split(['x', 'X']);
                if let (Some(w), Some(h)) = (
                    parts.next().and_then(|v| v.parse::<u32>().ok()),
                    parts.next().and_then(|v| v.parse::<u32>().ok()),
                ) {
                    o.source_size = (w, h);
                } else {
                    eprintln!("usbcast: ignoring invalid --source-size {raw}");
                }
            }
            "--help" | "-h" => {
                println!(
                    "usbcast-daemon [--addr ADDR] [--fps N] [--bitrate 8M] \
                     [--encoder auto|x264|mfc] [--codec h264|mjpeg] \
                     [--downscale N] [--jpeg-quality N] \
                     [--capture wlr|portal] [--source-size WxH]"
                );
                std::process::exit(0);
            }
            other => eprintln!("usbcast: ignoring unknown option {other}"),
        }
    }
    o
}

enum ScreenCapture {
    Wlr(Capture),
    Portal(portal::PortalCapture),
}

impl ScreenCapture {
    fn grab(&mut self, downscale: u32) -> std::io::Result<Grabbed> {
        match self {
            ScreenCapture::Wlr(capture) => capture.grab(downscale),
            ScreenCapture::Portal(capture) => capture.grab(downscale),
        }
    }
}

fn main() {
    let opts = parse_args();
    let mut capture = match opts.capture.as_str() {
        "portal" | "pipewire" | "screencast" => {
            match portal::PortalCapture::new(opts.source_size.0, opts.source_size.1, opts.downscale) {
                Ok(capture) => ScreenCapture::Portal(capture),
                Err(error) => {
                    eprintln!("usbcast: portal ScreenCast capture: {error}");
                    std::process::exit(1);
                }
            }
        }
        "wlr" | "wlr-screencopy" | "auto" => match Capture::connect() {
            Ok(capture) => ScreenCapture::Wlr(capture),
            Err(error) => {
                eprintln!("usbcast: Wayland capture: {error}");
                std::process::exit(1);
            }
        },
        other => {
            eprintln!("usbcast: unknown --capture {other} (expected wlr or portal)");
            std::process::exit(2);
        }
    };
    let first = loop {
        match capture.grab(opts.downscale) {
            Ok(frame) => break frame,
            Err(error) => {
                eprintln!("usbcast: waiting for an active display: {error}");
                thread::sleep(Duration::from_millis(500));
            }
        }
    };
    let (out_width, out_height) = (first.width, first.height);
    let (width, height) = (first.width * opts.downscale, first.height * opts.downscale);
    let mjpeg = opts.codec.eq_ignore_ascii_case("mjpeg");
    let codec_id = if mjpeg { CODEC_MJPEG } else { CODEC_H264 };

    let injector = Arc::new(Mutex::new(Injector::new(width, height)));
    let hub = Arc::new(Hub::new());
    hub.set_hello(Hello {
        codec: codec_id,
        width: out_width,
        height: out_height,
        fps: opts.fps,
    });
    {
        let hub = hub.clone();
        let injector = injector.clone();
        let addr = opts.addr.clone();
        thread::spawn(move || {
            if let Err(error) = server::serve(&addr, (*hub).clone(), injector) {
                eprintln!("usbcast: server: {error}");
            }
        });
    }

    let interval = Duration::from_secs_f64(1.0 / opts.fps.max(1) as f64);
    let started = Instant::now();
    let mut seq = 0u32;
    let mut frame = Some(first);
    let mut last_encoded: Option<Instant> = None;
    let debug = std::env::var_os("USBCAST_DEBUG").is_some();
    let mut debug_grab = Duration::ZERO;
    let mut debug_encode = Duration::ZERO;
    let mut debug_frames = 0u32;
    let mut debug_since = Instant::now();

    if mjpeg {
        eprintln!(
            "usbcast: capturing {width}x{height} -> MJPEG {out_width}x{out_height}@{}",
            opts.fps
        );
        loop {
            if !hub.has_clients() {
                last_encoded = None;
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            if let Some(last) = last_encoded {
                let next = last + interval;
                if let Some(rest) = next.checked_duration_since(Instant::now()) {
                    thread::sleep(rest);
                }
            }
            let frame_started = Instant::now();
            let grab = match frame.take() {
                Some(grab) => grab,
                None => match capture.grab(opts.downscale) {
                    Ok(grab) => grab,
                    Err(error) => {
                        eprintln!("usbcast: capture: {error}; retrying");
                        thread::sleep(Duration::from_millis(300));
                        continue;
                    }
                },
            };
            if let Some(jpeg) = encoder::encode_mjpeg(
                &grab.bgra,
                grab.width,
                grab.height,
                grab.width,
                grab.height,
                opts.jpeg_quality,
            ) {
                let chunk = VideoChunk {
                    flags: 0,
                    seq,
                    pts_ms: started.elapsed().as_millis() as u32,
                    data: jpeg,
                };
                let mut packet = Vec::new();
                if write_video(&mut packet, &chunk).is_ok() {
                    hub.broadcast(packet);
                }
            }
            last_encoded = Some(frame_started);
            seq = seq.wrapping_add(1);
        }
    } else {
        let kind = encoder::choose(&opts.encoder);
        let mut enc: Option<H264Encoder> = None;
        let mut enc_epoch = 0u64;
        loop {
            if !hub.has_clients() {
                enc = None;
                last_encoded = None;
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            let epoch = hub.epoch();
            if enc.is_none() || enc_epoch != epoch {
                // MFC emits SPS/PPS/IDR at the start of each encoder process,
                // so restarting on a new client gives everyone a fresh keyframe.
                enc = None;
                match H264Encoder::spawn(
                    kind,
                    out_width,
                    out_height,
                    out_width,
                    out_height,
                    opts.fps,
                    &opts.bitrate,
                    hub.clone(),
                ) {
                    Ok(started_encoder) => {
                        enc = Some(started_encoder);
                        enc_epoch = epoch;
                        last_encoded = None;
                    }
                    Err(error) => {
                        eprintln!("usbcast: ffmpeg encoder: {error}");
                        thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                }
            }
            if let Some(last) = last_encoded {
                let next = last + interval;
                if let Some(rest) = next.checked_duration_since(Instant::now()) {
                    thread::sleep(rest);
                }
            }
            let frame_started = Instant::now();
            let grab_started = Instant::now();
            let grab = match frame.take() {
                Some(grab) => grab,
                None => match capture.grab(opts.downscale) {
                    Ok(grab) => grab,
                    Err(error) => {
                        eprintln!("usbcast: capture: {error}; retrying");
                        thread::sleep(Duration::from_millis(300));
                        continue;
                    }
                },
            };
            let grab_time = grab_started.elapsed();
            let encode_started = Instant::now();
            let failed = match enc.as_mut() {
                Some(current) => {
                    if let Err(error) = current.write_frame(&grab.bgra) {
                        eprintln!("usbcast: writing to encoder: {error}");
                        true
                    } else if let Some(status) = current.wait()
                        && !status.success()
                    {
                        eprintln!("usbcast: encoder ({}) exited with {status}", kind.ffmpeg_name());
                        true
                    } else {
                        false
                    }
                }
                None => true,
            };
            if failed {
                enc = None;
                last_encoded = None;
                thread::sleep(Duration::from_millis(100));
                continue;
            }
            last_encoded = Some(frame_started);
            seq = seq.wrapping_add(1);
            if debug {
                debug_grab += grab_time;
                debug_encode += encode_started.elapsed();
                debug_frames += 1;
                if debug_since.elapsed() >= Duration::from_secs(1) {
                    let secs = debug_since.elapsed().as_secs_f32();
                    eprintln!(
                        "usbcast: {:.1} fps, grab {:.1} ms, encode {:.1} ms",
                        debug_frames as f32 / secs,
                        debug_grab.as_secs_f32() * 1000.0 / debug_frames as f32,
                        debug_encode.as_secs_f32() * 1000.0 / debug_frames as f32
                    );
                    debug_grab = Duration::ZERO;
                    debug_encode = Duration::ZERO;
                    debug_frames = 0;
                    debug_since = Instant::now();
                }
            }
        }
    }
}
