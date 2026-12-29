mod commands;
mod config;
mod editor;
mod ewmh;
mod geometry;
mod layout;
mod overlay;
mod tabs;
mod wm;
mod workspace;
mod x11;

use std::thread;
use std::time::Duration;

use crate::config::Config;
use crate::wm::WindowManager;
use anyhow::Result;
use log::info;

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("parsleywm=info")).init();
    start_child_reaper();
    let mut manager = WindowManager::new(Config::load()?)?;
    manager.run_startup();
    manager.run()?;
    info!("ParsleyWM exited cleanly");
    Ok(())
}

fn start_child_reaper() {
    thread::spawn(|| {
        loop {
            let mut status = 0;
            // SAFETY: waitpid writes only to `status`, and WNOHANG prevents this
            // housekeeping thread from blocking when children are still running.
            let child = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if child <= 0 {
                thread::sleep(Duration::from_millis(100));
            }
        }
    });
}
