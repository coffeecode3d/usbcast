// Minimal uinput devices for the phone side of Denial Cast: one absolute
// multitouch screen and one keyboard, created once and fed from the PC.
#include <linux/input.h>
#include <sys/ioctl.h>
#include <linux/uinput.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <time.h>
#include <errno.h>

static void emit(int fd, int type, int code, int value) {
    struct input_event ev;
    memset(&ev, 0, sizeof(ev));
    ev.type = type; ev.code = code; ev.value = value;
    if (write(fd, &ev, sizeof(ev)) != (ssize_t)sizeof(ev)) { /* ignore */ }
}

static void nap(long us) {
    struct timespec ts = { .tv_sec = us / 1000000, .tv_nsec = (us % 1000000) * 1000 };
    nanosleep(&ts, NULL);
}

int dc_touch_open(int max_x, int max_y) {
    int fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
    if (fd < 0) { perror("open /dev/uinput"); return -1; }
    ioctl(fd, UI_SET_EVBIT, EV_SYN);
    ioctl(fd, UI_SET_EVBIT, EV_ABS);
    ioctl(fd, UI_SET_EVBIT, EV_KEY);
    ioctl(fd, UI_SET_KEYBIT, BTN_TOUCH);
    ioctl(fd, UI_SET_PROPBIT, INPUT_PROP_DIRECT);
    ioctl(fd, UI_SET_ABSBIT, ABS_MT_SLOT);
    ioctl(fd, UI_SET_ABSBIT, ABS_MT_TRACKING_ID);
    ioctl(fd, UI_SET_ABSBIT, ABS_MT_POSITION_X);
    ioctl(fd, UI_SET_ABSBIT, ABS_MT_POSITION_Y);
    ioctl(fd, UI_SET_ABSBIT, ABS_MT_TOUCH_MAJOR);
    struct uinput_abs_setup abs;
    memset(&abs, 0, sizeof(abs));
    abs.code = ABS_MT_POSITION_X; abs.absinfo.minimum = 0; abs.absinfo.maximum = max_x; abs.absinfo.resolution = 1; ioctl(fd, UI_ABS_SETUP, &abs);
    abs.code = ABS_MT_POSITION_Y; abs.absinfo.minimum = 0; abs.absinfo.maximum = max_y; abs.absinfo.resolution = 1; ioctl(fd, UI_ABS_SETUP, &abs);
    abs.code = ABS_MT_TOUCH_MAJOR; abs.absinfo.minimum = 0; abs.absinfo.maximum = 100; abs.absinfo.resolution = 1; ioctl(fd, UI_ABS_SETUP, &abs);
    abs.code = ABS_MT_SLOT; abs.absinfo.minimum = 0; abs.absinfo.maximum = 9; abs.absinfo.resolution = 1; ioctl(fd, UI_ABS_SETUP, &abs);
    abs.code = ABS_MT_TRACKING_ID; abs.absinfo.minimum = 0; abs.absinfo.maximum = 65535; abs.absinfo.resolution = 1; ioctl(fd, UI_ABS_SETUP, &abs);
    struct uinput_setup setup;
    memset(&setup, 0, sizeof(setup));
    strcpy(setup.name, "Denial Cast Touch");
    setup.id.bustype = BUS_VIRTUAL; setup.id.vendor = 0x1234; setup.id.product = 0x567d; setup.id.version = 1;
    if (ioctl(fd, UI_DEV_SETUP, &setup) < 0) perror("setup touch");
    if (ioctl(fd, UI_DEV_CREATE) < 0) { perror("create touch"); close(fd); return -1; }
    nap(600000);
    return fd;
}

static int touch_down = 0;
static int tracking = 1;

void dc_touch(int fd, int x, int y, int down) {
    if (fd < 0) return;
    if (down && !touch_down) {
        touch_down = 1;
        tracking += 1;
        emit(fd, EV_ABS, ABS_MT_SLOT, 0);
        emit(fd, EV_ABS, ABS_MT_TRACKING_ID, tracking);
        emit(fd, EV_ABS, ABS_MT_TOUCH_MAJOR, 10);
        emit(fd, EV_ABS, ABS_MT_POSITION_X, x);
        emit(fd, EV_ABS, ABS_MT_POSITION_Y, y);
        emit(fd, EV_KEY, BTN_TOUCH, 1);
        emit(fd, EV_SYN, SYN_REPORT, 0);
    } else if (down && touch_down) {
        emit(fd, EV_ABS, ABS_MT_SLOT, 0);
        emit(fd, EV_ABS, ABS_MT_POSITION_X, x);
        emit(fd, EV_ABS, ABS_MT_POSITION_Y, y);
        emit(fd, EV_SYN, SYN_REPORT, 0);
    } else if (!down && touch_down) {
        touch_down = 0;
        emit(fd, EV_ABS, ABS_MT_SLOT, 0);
        emit(fd, EV_ABS, ABS_MT_TRACKING_ID, -1);
        emit(fd, EV_KEY, BTN_TOUCH, 0);
        emit(fd, EV_SYN, SYN_REPORT, 0);
    }
}

int dc_keyboard_open(void) {
    int fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
    if (fd < 0) { perror("open /dev/uinput"); return -1; }
    ioctl(fd, UI_SET_EVBIT, EV_SYN);
    ioctl(fd, UI_SET_EVBIT, EV_KEY);
    ioctl(fd, UI_SET_KEYBIT, KEY_ESC);
    ioctl(fd, UI_SET_KEYBIT, KEY_BACKSPACE);
    ioctl(fd, UI_SET_KEYBIT, KEY_TAB);
    ioctl(fd, UI_SET_KEYBIT, KEY_ENTER);
    ioctl(fd, UI_SET_KEYBIT, KEY_LEFTCTRL);
    ioctl(fd, UI_SET_KEYBIT, KEY_LEFTSHIFT);
    ioctl(fd, UI_SET_KEYBIT, KEY_LEFTALT);
    ioctl(fd, UI_SET_KEYBIT, KEY_UP);
    ioctl(fd, UI_SET_KEYBIT, KEY_DOWN);
    ioctl(fd, UI_SET_KEYBIT, KEY_LEFT);
    ioctl(fd, UI_SET_KEYBIT, KEY_RIGHT);
    for (int c = KEY_1; c <= KEY_0; c++) ioctl(fd, UI_SET_KEYBIT, c);
    for (int c = KEY_Q; c <= KEY_P; c++) ioctl(fd, UI_SET_KEYBIT, c);
    for (int c = KEY_A; c <= KEY_L; c++) ioctl(fd, UI_SET_KEYBIT, c);
    for (int c = KEY_Z; c <= KEY_M; c++) ioctl(fd, UI_SET_KEYBIT, c);
    struct uinput_setup setup;
    memset(&setup, 0, sizeof(setup));
    strcpy(setup.name, "Denial Cast Keyboard");
    setup.id.bustype = BUS_VIRTUAL; setup.id.vendor = 0x1234; setup.id.product = 0x567e; setup.id.version = 1;
    if (ioctl(fd, UI_DEV_SETUP, &setup) < 0) perror("setup key");
    if (ioctl(fd, UI_DEV_CREATE) < 0) { perror("create key"); close(fd); return -1; }
    nap(600000);
    return fd;
}

void dc_key(int fd, int code, int down) {
    if (fd < 0) return;
    emit(fd, EV_KEY, code, down ? 1 : 0);
    emit(fd, EV_SYN, SYN_REPORT, 0);
}
