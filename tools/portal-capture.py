#!/usr/bin/env python3
"""PipeWire ScreenCast capture bridge for usbcast-daemon.

Opens an xdg-desktop-portal ScreenCast session for the monitor, opens the
portal's restricted PipeWire remote, and runs a GStreamer pipewiresrc pipeline
that scales/converts the stream to BGRA and writes raw frames to stdout.

Only BGRA frames go to stdout; diagnostics go to stderr. Requires python3-gi,
gst-plugin-pipewire and a ScreenCast portal backend whose PipeWire stream can be
consumed (on Denial: xdg-desktop-portal-wlr >= 0.9.0 with the paused-buffer fix).
"""

import argparse
import os
import signal
import subprocess
import sys

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

DEST = "org.freedesktop.portal.Desktop"
OBJ = "/org/freedesktop/portal/desktop"
SCREENCAST = "org.freedesktop.portal.ScreenCast"


def log(*args):
    print("usbcast-portal:", *args, file=sys.stderr, flush=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--width", type=int, required=True)
    ap.add_argument("--height", type=int, required=True)
    args = ap.parse_args()
    if args.width < 2 or args.height < 2:
        log("invalid output size", args.width, args.height)
        return 2

    if "DBUS_SESSION_BUS_ADDRESS" not in os.environ:
        runtime = os.environ.get("XDG_RUNTIME_DIR")
        if runtime:
            os.environ["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={runtime}/bus"
    conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    if conn is None:
        log("no D-Bus session bus")
        return 1
    loop = GLib.MainLoop()
    uniq = conn.get_unique_name().lstrip(":").replace(".", "_")
    session = None
    child = None

    def sv(v):
        return GLib.Variant("s", v)

    def uv(v):
        return GLib.Variant("u", v)

    def call(method, params):
        return conn.call_sync(
            DEST, OBJ, SCREENCAST, method, params, None,
            Gio.DBusCallFlags.NONE, -1, None,
        )

    counter = [0]

    def request(method, make_params, timeout=25):
        counter[0] += 1
        token = f"usbcast{counter[0]}"
        req_path = f"/org/freedesktop/portal/desktop/request/{uniq}/{token}"
        state = {}

        def on_response(_conn, _sender, _path, _iface, _signal, params):
            state["code"], state["results"] = params.unpack()
            loop.quit()

        sub = conn.signal_subscribe(
            DEST, "org.freedesktop.portal.Request", "Response",
            req_path, None, Gio.DBusSignalFlags.NONE, on_response,
        )

        def on_timeout():
            state["timeout"] = True
            loop.quit()
            return False

        timeout_id = GLib.timeout_add_seconds(timeout, on_timeout)
        reply = call(method, make_params(token))
        handle = reply.unpack()[0]
        if handle != req_path:
            conn.signal_unsubscribe(sub)
            sub = conn.signal_subscribe(
                DEST, "org.freedesktop.portal.Request", "Response",
                handle, None, Gio.DBusSignalFlags.NONE, on_response,
            )
        while "code" not in state and "timeout" not in state:
            loop.run()
        GLib.source_remove(timeout_id)
        conn.signal_unsubscribe(sub)
        if "timeout" in state:
            raise RuntimeError(f"portal {method} timed out")
        if state["code"] != 0:
            raise RuntimeError(f"portal {method} failed with response {state['code']}")
        return state["results"]

    def unpack(results, key):
        value = results.get(key)
        return value.unpack() if isinstance(value, GLib.Variant) else value

    def cleanup():
        nonlocal child
        if child is not None and child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=2)
            except Exception:
                child.kill()
        child = None
        if session:
            try:
                conn.call_sync(
                    DEST, session, "org.freedesktop.portal.Session", "Close",
                    None, None, Gio.DBusCallFlags.NONE, 1000, None,
                )
            except Exception:
                pass

    def on_signal(signum, _frame):
        raise SystemExit(0)

    signal.signal(signal.SIGTERM, on_signal)
    signal.signal(signal.SIGINT, on_signal)

    try:
        res = request(
            "CreateSession",
            lambda t: GLib.Variant("(a{sv})", ({
                "handle_token": sv(t),
                "session_handle_token": sv(f"usbcast{os.getpid()}"),
            },)),
        )
        session = unpack(res, "session_handle")

        request(
            "SelectSources",
            lambda t: GLib.Variant("(oa{sv})", (session, {
                "handle_token": sv(t),
                "types": uv(1),  # MONITOR
                "cursor_mode": uv(1),  # Hidden
                "persist_mode": uv(0),  # host-managed portal backend, no restore token
            })),
        )
        res = request(
            "Start",
            lambda t: GLib.Variant("(osa{sv})", (session, "", {"handle_token": sv(t)})),
        )
        streams = unpack(res, "streams") or []
        if not streams:
            raise RuntimeError("portal returned no streams")
        node_id = streams[0][0]
        props = streams[0][1]

        remote_reply, fdlist = conn.call_with_unix_fd_list_sync(
            DEST, OBJ, SCREENCAST, "OpenPipeWireRemote",
            GLib.Variant("(oa{sv})", (session, {})),
            GLib.VariantType.new("(h)"), Gio.DBusCallFlags.NONE, -1, None, None,
        )
        fd = fdlist.get(remote_reply.unpack()[0])
        os.set_inheritable(fd, True)
        log(
            f"node={node_id} serial={props.get('pipewire-serial')} "
            f"fd={fd} out={args.width}x{args.height}"
        )

        pipeline = (
            f"pipewiresrc fd={fd} path={node_id} ! "
            f"video/x-raw,format=BGRx ! videoscale ! videoconvert ! "
            f"video/x-raw,format=BGRA,width={args.width},height={args.height} ! "
            f"fdsink fd=1"
        )
        child = subprocess.Popen(
            ["gst-launch-1.0", "-q"] + pipeline.split(),
            pass_fds=(fd,),
            close_fds=True,
            stdin=subprocess.DEVNULL,
        )
        rc = child.wait()
        child = None
        return 0 if rc == 0 else 1
    except SystemExit:
        return 0
    except Exception as error:
        log("error:", error)
        return 1
    finally:
        cleanup()


if __name__ == "__main__":
    sys.exit(main())
