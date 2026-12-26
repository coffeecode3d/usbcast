//! The wire protocol between the Denial Cast daemon on the phone and the
//! GPUI client on the computer: one full-duplex TCP connection over the USB
//! ECM link.
//!
//! Every packet starts with an 8-byte header: `magic` (u32 LE), `version`
//! (u8), `tag` (u8), `reserved` (u16). The body depends on the tag.

use std::io::{self, Read, Write};

pub const MAGIC: u32 = 0x4443_4153; // "DCAS" in little endian
pub const VERSION: u8 = 1;

pub const TAG_HELLO: u8 = 1;
pub const TAG_VIDEO: u8 = 2;
pub const TAG_INPUT: u8 = 3;
pub const TAG_PING: u8 = 4;
pub const TAG_PONG: u8 = 5;

pub const CODEC_H264: u8 = 1;
pub const CODEC_MJPEG: u8 = 2;

pub const INPUT_DOWN: u8 = 0;
pub const INPUT_MOVE: u8 = 1;
pub const INPUT_UP: u8 = 2;
pub const INPUT_SCROLL: u8 = 3;
pub const INPUT_KEY_DOWN: u8 = 4;
pub const INPUT_KEY_UP: u8 = 5;

#[derive(Clone, Debug)]
pub struct Hello {
    pub codec: u8,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

#[derive(Clone, Debug)]
pub struct VideoChunk {
    pub flags: u8,
    pub seq: u32,
    pub pts_ms: u32,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct InputEvent {
    pub kind: u8,
    /// Normalised 0..65535 over the phone screen, for pointer events.
    pub x: u16,
    pub y: u16,
    /// Which button or modifier bit; 0 for touch.
    pub buttons: u8,
    /// Scroll delta in pixels or Linux key code for key events.
    pub detail: i32,
}

fn write_header(w: &mut impl Write, tag: u8) -> io::Result<()> {
    w.write_all(&MAGIC.to_le_bytes())?;
    w.write_all(&[VERSION, tag, 0, 0])
}

fn read_header(r: &mut impl Read) -> io::Result<u8> {
    let mut h = [0u8; 8];
    r.read_exact(&mut h)?;
    if u32::from_le_bytes(h[0..4].try_into().unwrap()) != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a denial-cast stream"));
    }
    if h[4] != VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "unsupported protocol version"));
    }
    Ok(h[5])
}

pub fn write_hello(w: &mut impl Write, hello: &Hello) -> io::Result<()> {
    write_header(w, TAG_HELLO)?;
    w.write_all(&[hello.codec, 0, 0, 0])?;
    w.write_all(&hello.width.to_le_bytes())?;
    w.write_all(&hello.height.to_le_bytes())?;
    w.write_all(&hello.fps.to_le_bytes())
}

pub fn read_hello(r: &mut impl Read) -> io::Result<Hello> {
    let mut body = [0u8; 16];
    r.read_exact(&mut body)?;
    Ok(Hello {
        codec: body[0],
        width: u32::from_le_bytes(body[4..8].try_into().unwrap()),
        height: u32::from_le_bytes(body[8..12].try_into().unwrap()),
        fps: u32::from_le_bytes(body[12..16].try_into().unwrap()),
    })
}

pub fn write_video(w: &mut impl Write, chunk: &VideoChunk) -> io::Result<()> {
    write_header(w, TAG_VIDEO)?;
    w.write_all(&[chunk.flags, 0, 0, 0])?;
    w.write_all(&chunk.seq.to_le_bytes())?;
    w.write_all(&chunk.pts_ms.to_le_bytes())?;
    w.write_all(&(chunk.data.len() as u32).to_le_bytes())?;
    w.write_all(&chunk.data)
}

pub fn write_input(w: &mut impl Write, event: &InputEvent) -> io::Result<()> {
    write_header(w, TAG_INPUT)?;
    w.write_all(&[event.kind, event.buttons])?;
    w.write_all(&event.x.to_le_bytes())?;
    w.write_all(&event.y.to_le_bytes())?;
    w.write_all(&event.detail.to_le_bytes())
}

/// What the client's reader loop got from the phone.
pub enum ServerPacket {
    Hello(Hello),
    Video(VideoChunk),
    Ping,
    Pong,
}

/// Reads one packet from the server side of the connection. Input packets
/// (which only travel the other way) are reported as `Pong`-less `Err`.
pub fn read_server_packet(r: &mut impl Read) -> io::Result<ServerPacket> {
    let tag = read_header(r)?;
    match tag {
        TAG_HELLO => Ok(ServerPacket::Hello(read_hello(r)?)),
        TAG_VIDEO => {
            let mut head = [0u8; 16];
            r.read_exact(&mut head)?;
            let len = u32::from_le_bytes(head[12..16].try_into().unwrap()) as usize;
            if len > 64 * 1024 * 1024 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
            }
            let mut data = vec![0u8; len];
            r.read_exact(&mut data)?;
            Ok(ServerPacket::Video(VideoChunk {
                flags: head[0],
                seq: u32::from_le_bytes(head[4..8].try_into().unwrap()),
                pts_ms: u32::from_le_bytes(head[8..12].try_into().unwrap()),
                data,
            }))
        }
        TAG_PING => Ok(ServerPacket::Ping),
        TAG_PONG => Ok(ServerPacket::Pong),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected packet tag {other}"),
        )),
    }
}

/// Reads one packet from the phone side: either an input event or nothing
/// (pongs are ignored).
pub fn read_client_packet(r: &mut impl Read) -> io::Result<Option<InputEvent>> {
    let tag = read_header(r)?;
    match tag {
        TAG_INPUT => {
            let mut body = [0u8; 10];
            r.read_exact(&mut body)?;
            Ok(Some(InputEvent {
                kind: body[0],
                buttons: body[1],
                x: u16::from_le_bytes(body[2..4].try_into().unwrap()),
                y: u16::from_le_bytes(body[4..6].try_into().unwrap()),
                detail: i32::from_le_bytes(body[6..10].try_into().unwrap()),
            }))
        }
        TAG_PING | TAG_PONG => Ok(None),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected client packet tag {other}"),
        )),
    }
}

pub fn write_ping(w: &mut impl Write) -> io::Result<()> {
    write_header(w, TAG_PING)
}

pub fn write_pong(w: &mut impl Write) -> io::Result<()> {
    write_header(w, TAG_PONG)
}
