mod capture;
mod encoder;
mod input;
mod server;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use usbcast_protocol::*;

use capture::Capture;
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
            "--help" | "-h" => {
                println!(
                    "usbcast-daemon [--addr ADDR] [--fps N] [--bitrate 8M] \
                     [--encoder auto|x264|mfc] [--codec h264|mjpeg] \
                     [--downscale N] [--jpeg-quality N]"
                );
                std::process::exit(0);
            }
            other => eprintln!("usbcast: ignoring unknown option {other}"),
        }
    }
    o
}

fn main() {
    let opts = parse_args();
    let mut capture = match Capture::connect() {
        Ok(capture) => capture,
        Err(error) => {
            eprintln!("usbcast: Wayland capture: {error}");
            std::process::exit(1);
        }
    };
    let first = loop {
        match capture.grab() {
            Ok(frame) => break frame,
            Err(error) => {
                eprintln!("usbcast: waiting for an active display: {error}");
                thread::sleep(Duration::from_millis(500));
            }
        }
    };
    let (width, height) = (first.width, first.height);
    let even = |n: u32| (n / 2 * 2).max(2);
    let out_width = even(width / opts.downscale);
    let out_height = even(height / opts.downscale);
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

    if mjpeg {
        eprintln!(
            "usbcast: capturing {width}x{height} -> MJPEG {out_width}x{out_height}@{}",
            opts.fps
        );
        loop {
            let next = started + interval * seq;
            if let Some(rest) = next.checked_duration_since(Instant::now()) {
                thread::sleep(rest);
            }
            let grab = match frame.take() {
                Some(grab) => grab,
                None => match capture.grab() {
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
                out_width,
                out_height,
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
            seq = seq.wrapping_add(1);
        }
    } else {
        let kind = encoder::choose(&opts.encoder);
        let mut enc = match H264Encoder::spawn(
            kind,
            width,
            height,
            out_width,
            out_height,
            opts.fps,
            &opts.bitrate,
            hub.clone(),
        ) {
            Ok(enc) => enc,
            Err(error) => {
                eprintln!("usbcast: ffmpeg encoder: {error}");
                std::process::exit(1);
            }
        };
        loop {
            let next = started + interval * seq;
            if let Some(rest) = next.checked_duration_since(Instant::now()) {
                thread::sleep(rest);
            }
            let grab = match frame.take() {
                Some(grab) => grab,
                None => match capture.grab() {
                    Ok(grab) => grab,
                    Err(error) => {
                        eprintln!("usbcast: capture: {error}; retrying");
                        thread::sleep(Duration::from_millis(300));
                        continue;
                    }
                },
            };
            if let Err(error) = enc.write_frame(&grab.bgra) {
                eprintln!("usbcast: writing to encoder: {error}");
                break;
            }
            if let Some(status) = enc.wait()
                && !status.success()
            {
                eprintln!("usbcast: encoder ({}) exited with {status}", kind.ffmpeg_name());
                break;
            }
            seq = seq.wrapping_add(1);
        }
    }
    let _ = std::io::stdout().flush();
}
