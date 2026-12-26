use std::ffi::c_int;

use denial_cast_protocol::*;

unsafe extern "C" {
    fn dc_touch_open(max_x: c_int, max_y: c_int) -> c_int;
    fn dc_touch(fd: c_int, x: c_int, y: c_int, down: c_int);
    fn dc_keyboard_open() -> c_int;
    fn dc_key(fd: c_int, code: c_int, down: c_int);
}

pub struct Injector {
    touch: c_int,
    keyboard: c_int,
    width: u32,
    height: u32,
}

impl Injector {
    pub fn new(width: u32, height: u32) -> Self {
        let touch = unsafe { dc_touch_open(width as i32 - 1, height as i32 - 1) };
        let keyboard = unsafe { dc_keyboard_open() };
        if touch < 0 {
            eprintln!("denial-cast: /dev/uinput is not writable; input injection is off");
        }
        Self {
            touch,
            keyboard,
            width: width.max(1),
            height: height.max(1),
        }
    }

    fn point(&self, x: u16, y: u16) -> (c_int, c_int) {
        let px = (x as u64 * self.width as u64 / 65535) as c_int;
        let py = (y as u64 * self.height as u64 / 65535) as c_int;
        (px, py)
    }

    pub fn apply(&mut self, event: &InputEvent) {
        match event.kind {
            INPUT_DOWN => {
                let (x, y) = self.point(event.x, event.y);
                unsafe { dc_touch(self.touch, x, y, 1) };
            }
            INPUT_MOVE => {
                let (x, y) = self.point(event.x, event.y);
                unsafe { dc_touch(self.touch, x, y, 1) };
            }
            INPUT_UP => {
                let (x, y) = self.point(event.x, event.y);
                unsafe { dc_touch(self.touch, x, y, 0) };
            }
            INPUT_KEY_DOWN => unsafe { dc_key(self.keyboard, event.detail, 1) },
            INPUT_KEY_UP => unsafe { dc_key(self.keyboard, event.detail, 0) },
            // Scroll arrives as a short vertical swipe along the screen's centre.
            INPUT_SCROLL => {
                let x = (self.width / 2) as c_int;
                let dy = (event.detail as f32 * 4.0).clamp(-1200.0, 1200.0) as c_int;
                let mid = (self.height / 2) as c_int;
                let start = mid - dy / 2;
                let end = mid + dy / 2;
                unsafe {
                    dc_touch(self.touch, x, start, 1);
                    let steps = 8;
                    for i in 1..=steps {
                        let y = start + (end - start) * i / steps;
                        dc_touch(self.touch, x, y, 1);
                    }
                    dc_touch(self.touch, x, end, 0);
                }
            }
            _ => {}
        }
    }
}
