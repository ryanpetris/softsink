use std::error::Error;

use winit::event_loop::EventLoop;

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    if let Some(arg) = args.next() {
        if arg == "--version" && args.next().is_none() {
            let version = option_env!("SOFTSINK_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
            println!("softsink {version}");
            return Ok(());
        }
        return Err("expected no arguments or --version".into());
    }

    softsink::run(EventLoop::with_user_event().build()?)
}
