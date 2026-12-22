fn main() {
    let filter = std::env::args().skip(1).find(|arg| !arg.starts_with('-'));
    let rc = didactum_desktop_lib::control::native::selftest(filter.as_deref());
    std::process::exit(rc);
}
