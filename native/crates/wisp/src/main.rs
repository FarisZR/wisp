#[cfg(target_os = "linux")]
mod bus;
#[cfg(target_os = "linux")]
mod cli;
#[cfg(target_os = "linux")]
mod daemon;
#[cfg(target_os = "linux")]
mod notify;
#[cfg(target_os = "linux")]
mod system;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    cli::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("The Wisp daemon only runs on Linux so far.");
    std::process::exit(1);
}
