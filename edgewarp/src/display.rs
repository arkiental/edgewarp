//! Display topology: find the TV and the virtual display, switch between "warp on" and "normal",
//! set Windows scaling on the virtual display, and configure/reload the Virtual Display Driver.

use crate::config::Config;
use crate::util::*;
use std::io::Write;
use std::mem::size_of;
use windows::core::PCWSTR;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;

pub const VDD_DIR: &str = r"C:\VirtualDisplayDriver";
const VDD_PIPE: &str = r"\\.\pipe\MTTVirtualDisplayPipe";

#[derive(Clone, Debug)]
pub struct Dev {
    pub name: String, // \\.\DISPLAYn
    pub desc: String, // adapter description
    pub attached: bool,
    pub primary: bool,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub hz: u32,
}

pub fn list() -> Vec<Dev> {
    let mut v = Vec::new();
    for i in 0.. {
        let mut dd = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0) }.as_bool() {
            break;
        }
        let name = from_wide(&dd.DeviceName);
        let attached = dd.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0;
        let primary = dd.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0;
        let mut d = Dev { name, desc: from_wide(&dd.DeviceString), attached, primary, x: 0, y: 0, w: 0, h: 0, hz: 0 };
        if attached {
            let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
            let wn = wide(&d.name);
            if unsafe { EnumDisplaySettingsW(PCWSTR(wn.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() {
                let p = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
                d.x = p.x;
                d.y = p.y;
                d.w = dm.dmPelsWidth;
                d.h = dm.dmPelsHeight;
                d.hz = dm.dmDisplayFrequency;
            }
        }
        v.push(d);
    }
    v
}

pub fn has_mode(name: &str, w: u32, h: u32) -> bool {
    let wn = wide(name);
    for i in 0.. {
        let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
        if !unsafe { EnumDisplaySettingsW(PCWSTR(wn.as_ptr()), ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm) }.as_bool() {
            return false;
        }
        if dm.dmPelsWidth == w && dm.dmPelsHeight == h {
            return true;
        }
    }
    false
}

pub fn is_virtual(d: &Dev, cfg: &Config) -> bool {
    if !cfg.virtual_device.is_empty() {
        return d.name.eq_ignore_ascii_case(&cfg.virtual_device);
    }
    d.desc.to_ascii_lowercase().contains("virtual display")
}

pub fn find_virtual(devs: &[Dev], cfg: &Config) -> Option<Dev> {
    devs.iter().find(|d| is_virtual(d, cfg)).cloned()
}

pub fn find_tv(devs: &[Dev], cfg: &Config) -> Option<Dev> {
    if !cfg.tv_device.is_empty() {
        return devs.iter().find(|d| d.name.eq_ignore_ascii_case(&cfg.tv_device)).cloned();
    }
    // The biggest attached real display.
    devs.iter()
        .filter(|d| d.attached && !is_virtual(d, cfg))
        .max_by_key(|d| d.w as u64 * d.h as u64)
        .cloned()
}

fn set_mode(name: &str, x: i32, y: i32, w: u32, h: u32, hz: u32, primary: bool) -> R<()> {
    let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    dm.dmFields = DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT;
    if hz > 0 {
        dm.dmFields |= DM_DISPLAYFREQUENCY;
        dm.dmDisplayFrequency = hz;
    }
    dm.Anonymous1.Anonymous2.dmPosition = POINTL { x, y };
    dm.dmPelsWidth = w;
    dm.dmPelsHeight = h;
    let mut flags = CDS_UPDATEREGISTRY | CDS_NORESET;
    if primary {
        flags |= CDS_SET_PRIMARY;
    }
    let wn = wide(name);
    let r = unsafe { ChangeDisplaySettingsExW(PCWSTR(wn.as_ptr()), Some(&dm), None, flags, None) };
    if r != DISP_CHANGE_SUCCESSFUL {
        return Err(format!("ChangeDisplaySettingsEx({name}, {w}x{h}@{x},{y}) failed: {}", r.0));
    }
    Ok(())
}

fn commit() -> R<()> {
    let r = unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
    if r != DISP_CHANGE_SUCCESSFUL {
        return Err(format!("applying display changes failed: {}", r.0));
    }
    Ok(())
}

/// Virtual display becomes the main desktop at (0,0); the TV sits to its right (covered by the compositor).
pub fn apply_on(tv: &Dev, vd: &Dev, w: u32, h: u32, hz: u32) -> R<()> {
    set_mode(&vd.name, 0, 0, w, h, hz, true)?;
    set_mode(&tv.name, w as i32, 0, tv.w, tv.h, tv.hz, false)?;
    commit()
}

/// Attach every connected display (the same as Win+P > Extend).
pub fn extend_all() {
    let r = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
    if r != 0 {
        log(&format!("Extend returned {r}"));
    }
}

/// TV back to the only desktop display; virtual display detached.
pub fn apply_off(tv: &Dev, vd: &Dev) -> R<()> {
    set_mode(&tv.name, 0, 0, tv.w, tv.h, tv.hz, true)?;
    let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    dm.dmFields = DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT;
    let wn = wide(&vd.name);
    let r = unsafe { ChangeDisplaySettingsExW(PCWSTR(wn.as_ptr()), Some(&dm), None, CDS_UPDATEREGISTRY | CDS_NORESET, None) };
    if r != DISP_CHANGE_SUCCESSFUL {
        log(&format!("detaching virtual display returned {}", r.0));
    }
    commit()
}

// ---------------------------------------------------------------- Windows scaling (undocumented DisplayConfig calls,
// the same ones the Settings app uses)
#[repr(C)]
struct DpiGet {
    h: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min: i32,
    cur: i32,
    max: i32,
}
#[repr(C)]
struct DpiSet {
    h: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    scale: i32,
}
const DPI_VALUES: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

fn find_source(gdi: &str) -> R<(LUID, u32)> {
    let (mut np, mut nm) = (0u32, 0u32);
    unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) }.ok().ctx("GetDisplayConfigBufferSizes")?;
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
    unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) }
        .ok()
        .ctx("QueryDisplayConfig")?;
    for p in &paths[..np as usize] {
        let mut sn = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        sn.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        sn.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        sn.header.adapterId = p.sourceInfo.adapterId;
        sn.header.id = p.sourceInfo.id;
        if unsafe { DisplayConfigGetDeviceInfo(&mut sn.header) } == 0 && from_wide(&sn.viewGdiDeviceName).eq_ignore_ascii_case(gdi) {
            return Ok((p.sourceInfo.adapterId, p.sourceInfo.id));
        }
    }
    Err(format!("no active display path for {gdi}"))
}

pub fn get_scale(gdi: &str) -> R<u32> {
    let (adapter, id) = find_source(gdi)?;
    let mut g = DpiGet {
        h: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(-3), size: size_of::<DpiGet>() as u32, adapterId: adapter, id },
        min: 0,
        cur: 0,
        max: 0,
    };
    let r = unsafe { DisplayConfigGetDeviceInfo(&mut g.h) };
    if r != 0 {
        return Err(format!("get scale failed: {r}"));
    }
    let rec = (-g.min) as i32;
    let idx = (rec + g.cur).clamp(0, DPI_VALUES.len() as i32 - 1) as usize;
    Ok(DPI_VALUES[idx])
}

pub fn set_scale(gdi: &str, percent: u32) -> R<()> {
    let (adapter, id) = find_source(gdi)?;
    let mut g = DpiGet {
        h: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(-3), size: size_of::<DpiGet>() as u32, adapterId: adapter, id },
        min: 0,
        cur: 0,
        max: 0,
    };
    let r = unsafe { DisplayConfigGetDeviceInfo(&mut g.h) };
    if r != 0 {
        return Err(format!("get scale failed: {r}"));
    }
    let target = DPI_VALUES.iter().position(|&v| v == percent).ctx("scale_percent must be one of 100,125,150,175,200,...")? as i32;
    let rel = (target - (-g.min)).clamp(g.min, g.max);
    let s = DpiSet {
        h: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(-4), size: size_of::<DpiSet>() as u32, adapterId: adapter, id },
        scale: rel,
    };
    let r = unsafe { DisplayConfigSetDeviceInfo(&s.h) };
    if r != 0 {
        return Err(format!("set scale failed: {r}"));
    }
    Ok(())
}

// ---------------------------------------------------------------- Virtual Display Driver settings

fn replace_between(s: &str, open: &str, close: &str, inner: &str) -> Option<String> {
    let a = s.find(open)? + open.len();
    let b = a + s[a..].find(close)?;
    Some(format!("{}{}{}", &s[..a], inner, &s[b..]))
}

/// Make sure the driver offers exactly the resolution we need (and uses the TV's GPU). Returns true if the
/// settings file changed and the driver was told to reload.
pub fn vdd_configure(sizes: &[(u32, u32)], hz: u32, gpu: &str) -> R<bool> {
    let path = std::path::Path::new(VDD_DIR).join("vdd_settings.xml");
    let old = std::fs::read_to_string(&path).ctx("reading vdd_settings.xml (is the driver installed?)")?;
    // Reloading the driver is risky (it once failed to come back), so only do it when the set of sizes or the
    // GPU really changed - never just because of ordering.
    let existing = xml_sizes(&old);
    let mut wanted: Vec<(u32, u32)> = sizes.to_vec();
    wanted.sort();
    wanted.dedup();
    let gpu_ok = old.contains(&format!("<friendlyname>{gpu}</friendlyname>"));
    if existing == wanted && gpu_ok {
        return Ok(false);
    }
    let mut block = String::from("\n");
    for &(rw, rh) in sizes {
        block += &format!("        <resolution>\n            <width>{rw}</width>\n            <height>{rh}</height>\n            <refresh_rate>{hz}</refresh_rate>\n        </resolution>\n");
    }
    block += "    ";
    let mut new = replace_between(&old, "<resolutions>", "</resolutions>", &block).ctx("vdd_settings.xml has no <resolutions>")?;
    if let Some(n) = replace_between(&new, "<friendlyname>", "</friendlyname>", gpu) {
        new = n;
    }
    if let Some(n) = replace_between(&new, "<count>", "</count>", "1") {
        new = n;
    }
    if new == old {
        return Ok(false);
    }
    std::fs::write(&path, &new).ctx("writing vdd_settings.xml")?;
    vdd_command("RELOAD_DRIVER")?;
    Ok(true)
}

/// The (width, height) pairs listed in a vdd_settings.xml, sorted.
fn xml_sizes(xml: &str) -> Vec<(u32, u32)> {
    let num = |s: &str, tag: &str| -> Option<u32> {
        let a = s.find(&format!("<{tag}>"))? + tag.len() + 2;
        let b = a + s[a..].find(&format!("</{tag}>"))?;
        s[a..b].trim().parse().ok()
    };
    let mut v: Vec<(u32, u32)> = xml
        .split("<resolution>")
        .skip(1)
        .filter_map(|r| Some((num(r, "width")?, num(r, "height")?)))
        .collect();
    v.sort();
    v.dedup();
    v
}

pub fn vdd_command(cmd: &str) -> R<()> {
    let mut f = std::fs::OpenOptions::new().read(true).write(true).open(VDD_PIPE).ctx("opening the driver's control pipe")?;
    let bytes: Vec<u8> = cmd.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    f.write_all(&bytes).ctx("writing to the driver's control pipe")?;
    Ok(())
}
