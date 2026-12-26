//! H.264 encoding through ffmpeg's libx264 (software) or h264_v4l2m2m
//! (Samsung s5p-mfc hardware encoder on the phone), plus the MJPEG path.

use std::io::{self, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::Instant;

use usbcast_protocol::*;
use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;

use crate::server::Hub;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncoderKind {
    X264,
    Mfc,
}

impl EncoderKind {
    pub(crate) fn ffmpeg_name(self) -> &'static str {
        match self {
            EncoderKind::X264 => "libx264",
            EncoderKind::Mfc => "h264_v4l2m2m",
        }
    }
}

/// A Samsung MFC hardware encoder exposed through V4L2 M2M exists when one
/// of the video nodes is named s5p-mfc-enc.
pub fn mfc_available() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/video4linux") else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path().join("name");
        if let Ok(name) = std::fs::read_to_string(path)
            && name.to_lowercase().contains("s5p-mfc-enc")
        {
            return true;
        }
    }
    false
}

pub fn choose(kind: &str) -> EncoderKind {
    match kind {
        "x264" => EncoderKind::X264,
        "mfc" => EncoderKind::Mfc,
        _ if mfc_available() => EncoderKind::Mfc,
        _ => EncoderKind::X264,
    }
}

pub struct H264Encoder {
    child: Child,
    stdin: ChildStdin,
}

impl H264Encoder {
    pub fn spawn(
        kind: EncoderKind,
        width: u32,
        height: u32,
        out_width: u32,
        out_height: u32,
        fps: u32,
        bitrate: &str,
        hub: Arc<Hub>,
    ) -> io::Result<Self> {
        let mut args: Vec<String> = vec![
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-f".into(),
            "rawvideo".into(),
            "-pix_fmt".into(),
            "bgra".into(),
            "-s".into(),
            format!("{out_width}x{out_height}"),
            "-r".into(),
            fps.to_string(),
            "-i".into(),
            "pipe:0".into(),
        ];
        let gop = fps.max(1).to_string();
        match kind {
            EncoderKind::X264 => {
                for a in [
                    "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
                    "-profile:v", "baseline", "-pix_fmt", "yuv420p", "-g",
                ] {
                    args.push(a.into());
                }
                args.push(gop.clone());
                args.push("-keyint_min".into());
                args.push(gop.clone());
                for a in [
                    "-sc_threshold", "0", "-b:v", bitrate, "-maxrate", bitrate,
                    "-bufsize", "4M", "-x264-params", "repeat-headers=1:aud=1",
                    "-flush_packets", "1", "-f", "h264", "pipe:1",
                ] {
                    args.push(a.into());
                }
            }
            EncoderKind::Mfc => {
                for a in [
                    "-c:v", "h264_v4l2m2m", "-pix_fmt", "nv12", "-b:v", bitrate,
                    "-g",
                ] {
                    args.push(a.into());
                }
                args.push(gop.clone());
                for a in ["-bf", "0", "-num_capture_buffers", "4", "-f", "h264", "pipe:1"] {
                    args.push(a.into());
                }
            }
        }
        eprintln!(
            "usbcast: encoding {}x{}@{fps} with {} ({bitrate})",
            out_width,
            out_height,
            kind.ffmpeg_name()
        );
        let mut child = Command::new("ffmpeg")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| io::Error::other("ffmpeg stdin"))?;
        let mut stdout = child.stdout.take().ok_or_else(|| io::Error::other("ffmpeg stdout"))?;
        let seq = Arc::new(AtomicU32::new(0));
        let started = Instant::now();
        thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                    Ok(n) => {
                        let s = seq.fetch_add(1, Ordering::Relaxed);
                        let chunk = VideoChunk {
                            flags: 0,
                            seq: s,
                            pts_ms: started.elapsed().as_millis() as u32,
                            data: buf[..n].to_vec(),
                        };
                        let mut packet = Vec::with_capacity(24 + n);
                        if write_video(&mut packet, &chunk).is_ok() {
                            hub.broadcast(packet);
                        }
                    }
                }
            }
        });
        Ok(Self { child, stdin })
    }

    pub fn write_frame(&mut self, bgra: &[u8]) -> io::Result<()> {
        self.stdin.write_all(bgra)?;
        self.stdin.flush()
    }

    pub fn wait(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().ok().flatten()
    }
}

/// Nearest-neighbour downscale of a tightly packed BGRA frame.
pub fn downscale_bgra(src: &[u8], width: u32, height: u32, div: u32) -> Vec<u8> {
    let (w, h, d) = (width as usize, height as usize, div.max(1) as usize);
    if d == 1 || src.len() < w * h * 4 {
        return src.to_vec();
    }
    let (ow, oh) = (w / d, h / d);
    let mut out = vec![0u8; ow * oh * 4];
    for y in 0..oh {
        let sy = y * d;
        let src_row = &src[sy * w * 4..(sy + 1) * w * 4];
        let dst_row = &mut out[y * ow * 4..(y + 1) * ow * 4];
        for x in 0..ow {
            let sx = x * d * 4;
            dst_row[x * 4..x * 4 + 4].copy_from_slice(&src_row[sx..sx + 4]);
        }
    }
    out
}

/// MJPEG path: downscale with nearest sampling, convert BGRA to RGB and
/// encode a JPEG with the image crate.
pub fn encode_mjpeg(
    bgra: &[u8],
    width: u32,
    height: u32,
    out_width: u32,
    out_height: u32,
    quality: u8,
) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if bgra.len() < w * h * 4 {
        return None;
    }
    let (ow, oh) = (out_width as usize, out_height as usize);
    let mut rgb = vec![0u8; ow * oh * 3];
    for y in 0..oh {
        let sy = (y * h / oh).min(h - 1);
        for x in 0..ow {
            let sx = (x * w / ow).min(w - 1);
            let src = (sy * w + sx) * 4;
            let dst = (y * ow + x) * 3;
            rgb[dst] = bgra[src + 2];
            rgb[dst + 1] = bgra[src + 1];
            rgb[dst + 2] = bgra[src];
        }
    }
    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, quality);
    encoder
        .encode(&rgb, out_width, out_height, ExtendedColorType::Rgb8)
        .ok()?;
    Some(jpeg)
}

impl Drop for H264Encoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
