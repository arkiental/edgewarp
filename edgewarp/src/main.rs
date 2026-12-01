//! EdgeWarp - whole-screen edge magnifier for very large displays.
//!
//!   edgewarp            toggle: turn the warp on (or off if it is running)
//!   edgewarp on         turn on (virtual display becomes the desktop, the TV shows it warped)
//!   edgewarp off        turn off / emergency restore of the normal display layout
//!   edgewarp test DIR   capture the TV as it is now, warp it offscreen and save PNGs (changes nothing)
//!   edgewarp list       write the display list to edgewarp.log
//!
//! While on: Ctrl+Alt+Shift+E turns it off.

#![windows_subsystem = "windows"]

mod config;
mod display;
mod lut;
mod server;
mod util;
mod warp;

use config::Config;
use std::time::{Duration, Instant};
use util::*;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "toggle".into());
    let r = match cmd.as_str() {
        "toggle" => {
            if signal_running() { Ok(()) } else { cmd_on() }
        }
        "on" => cmd_on(),
        "off" => cmd_off(),
        "run" => warp::run(),
        "test" => warp::test(args.get(2).map(|s| s.as_str()).unwrap_or("edgewarp-test")),
        "list" => {
            cmd_list();
            Ok(())
        }
        other => Err(format!("unknown command '{other}'")),
    };
    if let Err(e) = r {
        log(&format!("'{cmd}' failed: {e}"));
        std::process::exit(1);
    }
}

/// Ask a running compositor to stop. Returns true if one was running.
fn signal_running() -> bool {
    unsafe {
        if let Ok(h) = FindWindowW(warp::WINDOW_CLASS, None) {
            if !h.is_invalid() {
                let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
                log("asked the running compositor to stop");
                return true;
            }
        }
    }
    false
}

fn cmd_list() {
    for d in display::list() {
        let scale = if d.attached { display::get_scale(&d.name).map(|s| format!("{s}%")).unwrap_or_else(|e| e) } else { "-".into() };
        log(&format!(
            "{} '{}' attached={} primary={} {}x{}@{}Hz at {},{} scale {}",
            d.name, d.desc, d.attached, d.primary, d.w, d.h, d.hz, d.x, d.y, scale
        ));
    }
}

fn cmd_off() -> R<()> {
    if signal_running() {
        return Ok(()); // the guard process restores the layout when the compositor exits
    }
    let cfg = Config::load();
    let devs = display::list();
    let tv = display::find_tv(&devs, &cfg).ctx("TV not found")?;
    if let Some(vd) = display::find_virtual(&devs, &cfg) {
        display::apply_off(&tv, &vd)?;
    }
    log("display layout restored");
    Ok(())
}

fn cmd_on() -> R<()> {
    // One guard at a time.
    let _mutex = unsafe { CreateMutexW(None, true, w!("Local\\EdgeWarp.Guard")) }.ctx("mutex")?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Err("EdgeWarp is already starting or running".into());
    }
    let cfg = Config::load();
    let devs = display::list();
    let tv = display::find_tv(&devs, &cfg).ctx("TV not found")?;
    if display::find_virtual(&devs, &cfg).is_none() {
        return Err("Virtual Display Driver not found (install it first)".into());
    }
    let (vw, vh) = warp::virtual_size(&cfg, tv.w, tv.h);
    log(&format!("turning on: TV {} {}x{}, desktop will be {vw}x{vh}", tv.name, tv.w, tv.h));

    // Offer a ladder of sizes so the control page can change the magnification without reloading the driver.
    let (lw, lh) = lut::ladder(tv.w, tv.h);
    let mut sizes: Vec<(u32, u32)> = vec![(vw, vh)];
    for &w in &lw {
        for &h in &lh {
            if !sizes.contains(&(w, h)) {
                sizes.push((w, h));
            }
        }
    }
    if display::vdd_configure(&sizes, cfg.refresh, &tv.desc)? {
        log("virtual display settings changed, driver reloading");
        std::thread::sleep(Duration::from_millis(1500));
    }
    // A detached display reports no modes, so just try the switch until the (re)loaded driver accepts it.
    let start = Instant::now();
    let mut extended = false;
    let vd = loop {
        let devs = display::list();
        let attempt = match display::find_virtual(&devs, &cfg) {
            Some(vd) => display::apply_on(&tv, &vd, vw, vh, cfg.refresh).map(|_| vd),
            None => Err("virtual display not present yet".to_string()),
        };
        match attempt {
            Ok(vd) => break vd,
            Err(e) if !extended && start.elapsed() > Duration::from_secs(2) => {
                // Windows sometimes refuses to attach a detached display directly; "Extend" (like Win+P) attaches it.
                log(&format!("direct switch refused ({e}), attaching the virtual display with Extend first"));
                display::extend_all();
                extended = true;
                std::thread::sleep(Duration::from_millis(1500));
            }
            Err(e) if start.elapsed() > Duration::from_secs(25) => {
                let _ = display::apply_off(&tv, &display::find_virtual(&display::list(), &cfg).unwrap_or(tv.clone()));
                return Err(format!("could not switch the virtual display to {vw}x{vh}: {e}"));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(500)),
        }
    };
    log(&format!("switched to {} {vw}x{vh} after {:?}", vd.name, start.elapsed()));
    std::thread::sleep(Duration::from_millis(1500));
    match display::set_scale(&vd.name, cfg.scale_percent) {
        Ok(()) => log(&format!("virtual desktop scaling set to {}%", cfg.scale_percent)),
        Err(e) => log(&format!("could not set scaling: {e}")),
    }

    // Run the compositor as a child; whatever happens to it, put the normal layout back afterwards.
    let exe = std::env::current_exe().ctx("exe path")?;
    let status = std::process::Command::new(exe).arg("run").status();
    log(&format!("compositor ended: {status:?}"));
    let devs = display::list();
    let vd = display::find_virtual(&devs, &cfg).unwrap_or(vd);
    display::apply_off(&tv, &vd)?;
    log("display layout restored");
    Ok(())
}
