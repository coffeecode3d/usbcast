fn main() {
    cc::Build::new()
        .file("src/uinput.c")
        .compile("denial_cast_uinput");
}
