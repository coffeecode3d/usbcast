# usbcast

A scrcpy-style screen stream for Linux phones (including Denial) and Linux
computers: the phone captures its Wayland output, encodes it, and sends it down
the USB data link to a GPUI client styled to match Denial's look through the
shared `denial-look` widgets. No Android, no adb and no DisplayPort Alt Mode
required.

> usbcast is an independent project and is not affiliated with or endorsed by
> the Denial project.

```
phone: usbcast-daemon                     computer: usbcast-client (GPUI)
  wlr-screencopy ──► ffmpeg/libx264             USB ECM link (10.77.71.2:27183)
  or s5p-mfc (h264_v4l2m2m) ──► H.264 chunks ──► ffmpeg decode ──► GPUI image
        ▲                                     │
        └────── USB ECM TCP input ◄───────────┘ mouse/touch/key events
                (uinput touch + keyboard)
```

## Workspace

- `crates/protocol` — length-prefixed TCP protocol (`Hello`, `Video`, `Input`).
- `apps/daemon` — phone-side daemon: Wayland wlr-screencopy capture, H.264
  (libx264 or Samsung MFC `h264_v4l2m2m`) and MJPEG encoders, TCP server over
  the phone's USB ECM gadget interface, input injection through `/dev/uinput`.
- `apps/client` — GPUI client for the computer: connects to the daemon, decodes
  H.264/MJPEG, draws the phone screen in a Denial-look window, and forwards
  pointer and keyboard events back.

## Running the phone daemon

Build on the phone (or cross-compile for aarch64) with the sibling GPUI checkout
for the client and only Rust + ffmpeg for the daemon:

```sh
cargo build --release -p usbcast-daemon
XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-1 \
  ./target/release/usbcast-daemon \
    --addr 0.0.0.0:27183 --fps 30 --bitrate 8M --downscale 2 --encoder auto
```

Options:

| option | default | meaning |
| --- | --- | --- |
| `--addr` | `0.0.0.0:27183` | TCP listen address (use the `usb0` address `10.77.71.2:27183`) |
| `--codec` | `h264` | `h264` or `mjpeg` |
| `--encoder` | `auto` | `auto` picks MFC when a `s5p-mfc-enc` V4L2 node exists, else x264; `x264` and `mfc` force one |
| `--downscale` | `2` | integer divisor for the encoded size (phone native is 1440×3120) |
| `--fps` | `30` | capture target |
| `--bitrate` | `8M` | H.264 bitrate |
| `--jpeg-quality` | `80` | MJPEG quality |
| `--capture` | `wlr` | capture backend: `wlr` (pipelined wlr-screencopy) or `portal` (PipeWire ScreenCast) |
| `--source-size` | `1440x3120` | native output size used by `--capture portal` before `--downscale` |

Input injection needs write access to `/dev/uinput` (run as root, or add a udev
rule/group for the user). Wayland capture runs as the session user; root can
also connect to the session socket if `XDG_RUNTIME_DIR`/`WAYLAND_DISPLAY` are
set.

### MFC hardware encoder

The daemon has a dedicated MFC path: when `/sys/class/video4linux/video*/name`
contains `s5p-mfc-enc` (the kernel's `s5p-mfc` V4L2 M2M encoder device),
`--encoder auto` selects ffmpeg's `h264_v4l2m2m` and `--encoder mfc` forces it.
The Pixel 7 Pro kernel now exposes `s5p-mfc-enc` (`/dev/video3`), so auto picks
MFC and hardware-encodes 720×1560 H.264 at about 30 fps; `--encoder x264`
falls back to software if needed.

### PipeWire ScreenCast backend (`--capture portal`)

`--capture portal` replaces per-frame `wlr-screencopy` requests with an
`org.freedesktop.portal.ScreenCast` session. The daemon runs
`tools/portal-capture.py` as the graphical session user (auto-detected from
`XDG_RUNTIME_DIR`), which creates the portal session with
`SelectSources(types=MONITOR, cursor_mode=Hidden)`, opens the restricted
PipeWire remote with `OpenPipeWireRemote`, and runs:

```sh
gst-launch-1.0 -q pipewiresrc fd=<portal-fd> path=<node> \
  ! video/x-raw,format=BGRx ! videoscale ! videoconvert \
  ! video/x-raw,format=BGRA,width=720,height=1560 ! fdsink fd=1
```

The daemon reads raw BGRA frames from that pipe and feeds the same MFC/x264
encoder loop. If the portal stream disappears the helper is restarted on the
next capture attempt. Requirements on the phone: `python3-gi`,
`gst-plugin-pipewire` (`pipewiresrc`), and `xdg-desktop-portal-wlr` 0.9.0 or
newer. On Denial, route the session output deterministically with
`~/.config/xdg-desktop-portal-wlr/config` (or `/etc/xdg/...` as coffee):

```ini
[screencast]
output_name=DSI-1
chooser_type=none
max_fps=60
```

#### Upstream portal-wlr fixes needed

Two bugs in `xdg-desktop-portal-wlr` show up with Denial's strict
`ext-image-copy-capture-v1` implementation:

- 0.9.0 and newer include upstream commit `5724a432` ("tie frame lifetime to
  the buffer"), fixing `create_frame sent before the previous frame was
  destroyed` when a format change pauses the stream mid-capture.
- On top of 0.9.0, `tools/patches/xdg-desktop-portal-wlr-paused-frame.patch`
  keeps the already-dequeued PipeWire buffer across a `PAUSED` -> `STREAMING`
  transition instead of queueing a corrupt frame while paused. Without it the
  stream can stall at `out of buffers` after the first frame (or crash on
  session close).

Build/install on the phone (meson + ninja):

```sh
git clone https://github.com/emersion/xdg-desktop-portal-wlr /tmp/xdpw-src
git -C /tmp/xdpw-src checkout v0.9.0
git -C /tmp/xdpw-src apply /path/to/usbcast/tools/patches/xdg-desktop-portal-wlr-paused-frame.patch
meson setup /tmp/xdpw-build /tmp/xdpw-src -Dman-pages=disabled -Dsystemd=disabled -Dbuildtype=release
ninja -C /tmp/xdpw-build
sudo cp -a /usr/lib/xdg-desktop-portal-wlr /usr/lib/xdg-desktop-portal-wlr.pkgorig  # original only once
sudo install -m755 /tmp/xdpw-build/xdg-desktop-portal-wlr /usr/lib/xdg-desktop-portal-wlr
systemctl --user restart xdg-desktop-portal-wlr
```

Measured on the Pixel 7 Pro (Denial 0.7.12, 1440x3120 output animated at ~44
fps, MFC `h264_v4l2m2m`, no other capture client):

| path | end-to-end daemon fps | notes |
| --- | --- | --- |
| pipelined `wlr-screencopy` | ~15 | current default; `grab` ~50 ms, encode ~14 ms |
| portal PipeWire ScreenCast, 1 stream | ~12 | one frame in flight per stream; `grab` ~60-70 ms, encode ~14 ms |
| portal PipeWire ScreenCast, 2-3 streams | ~15-16 total | every session shares Denial's capture worker ceiling |

The portal protocol only permits one frame object per stream, and Denial's
`ext-image-copy-capture` path serializes snapshots/transfers through its
capture worker, so multiple portal streams split the same ~16 fps total rather
than raising it. The portal backend is therefore opt-in (`--capture portal`);
beating the ~16 fps ceiling needs a push-style ScreenCast source in Denial or a
faster capture worker, not more client-side portal plumbing.

## Running the GPUI client

On the computer (needs ffmpeg on `PATH` for H.264 decoding, and the sibling
`gpui` checkout plus `denial-look`/`denial-look-gpui` in `vendor/`):

```sh
cargo build --release -p usbcast-client
./target/release/usbcast-client 10.77.71.2:27183
```

- The window is a Denial-look island/frost surface (`Look::load()` theme from
  Denial, falling back to the defaults), phone picture centred with aspect
  preserved, floating status pill showing connection, fps and transport.
- Left click/drag maps to touch down/move/up; scroll maps to a vertical swipe;
  keyboard keys map to Linux key codes and go through the daemon's uinput
  keyboard. Esc quits.
- `--encoder` / codec choice comes from the daemon's Hello packet; the client
  handles both H.264 (ffmpeg subprocess, BGRA rawvideo) and MJPEG (image crate).

## USB transport notes

The phone's Phonewave USB gadget exposes ECM (`usb0`, `10.77.71.2`) and ACM.
The daemon binds to TCP, so any host with an ECM/RNDIS network interface on the
other end can connect; there is no adb dependency.

Current hardware/kernel notes for the Pixel 7 Pro:

- The UDC currently enumerates at **full-speed (12 Mbps)** (`current_speed`),
  even though the gadget config advertises super-speed-plus. That is enough for
  a smoke test at reduced resolution, but high-speed (480 Mbps) is the next
  thing to fix for decent fps/quality.
- A normal USB-C HDMI hub (e.g. Hiearcool UCN3286) is DP Alt Mode and stays
  dark without alt mode; this project uses only USB data lanes, so it works
  over the same cable without alt mode.
- `usb0` is exposed by the phone's gadget; the host PC needs an IP in
  `10.77.71.0/30` (e.g. `10.77.71.1/30`) and must allow ECM/NCM.

## Verified so far

On the Pixel 7 Pro (Denial session, screen awake):

- `usbcast-daemon` captures the 1440×3120 output via wlr-screencopy.
- **MFC hardware H.264** (`h264_v4l2m2m`) at 720×1560: verified at 30 fps on
  the phone; ffprobe decodes the stream cleanly; a late client receives a
  cached GOP (from the last SPS) so it starts without waiting for the next
  keyframe.
- MJPEG at 480×1040: first chunk is a valid baseline JPEG.
- Input injection opens the uinput touchscreen and keyboard as root.
- **GPUI client**: built with `cargo build --release -p usbcast-client` on the
  CachyOS desktop (target on the external PenPen drive) and verified end to
  end over the LAN: Denial-look window with the phone picture centred, floating
  status pill, live H.264 MFC/MJPEG frames and fps counter. `tools/install-client.sh`
  installs the binary, icon and desktop launcher; `tools/install-phone.sh`
  installs the root systemd daemon service.

## Still to do

- Raise the USB gadget link from full-speed to high-speed/SuperSpeed and test
  end-to-end over `usb0` (`10.77.71.2`) with the PC.
- Raise Denial's capture throughput past ~16 fps (pipelined wlr-screencopy and
  the portal PipeWire ScreenCast path both hit the same compositor capture
  worker ceiling); see the PipeWire ScreenCast measurements above.
- Client: settings/quality/fullscreen controls, scroll-wheel and modifier
  mapping, clipboard, audio, file drop; package and autostart.
- Keep the phone display awake while the daemon runs; screenshot fails when
  Denial powers the output off (the daemon now retries rather than exiting).
