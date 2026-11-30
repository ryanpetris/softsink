use android_activity::WindowManagerFlags as Flags;
use std::sync::mpsc::Receiver;

pub fn run(states: Receiver<bool>) {
    let Ok(app) = super::app() else { return };
    for active in states {
        let flag = Flags::KEEP_SCREEN_ON;
        if active {
            app.set_window_flags(flag, Flags::empty());
        } else {
            app.set_window_flags(Flags::empty(), flag);
        }
    }
    app.set_window_flags(Flags::empty(), Flags::KEEP_SCREEN_ON);
}
