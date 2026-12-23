fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("__engine")) {
        disktop_engine::run_stdio();
        return;
    }
    std::process::exit(disktop::run::main());
}
