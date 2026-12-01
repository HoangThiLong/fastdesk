fn main() {
    if let Err(err) = slint_build::compile("../../ui/slint/main_window.slint") {
        eprintln!("Failed to compile Slint UI: {err}");
        std::process::exit(1);
    }
}
