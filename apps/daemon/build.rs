fn main() {
    cc::Build::new()
        .file("src/uinput.c")
        .compile("usbcast_uinput");
}
