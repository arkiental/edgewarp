use crate::util::{exe_dir, log};

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub mag_h: f64,
    pub mag_v: f64,
    pub curve: f64,
    pub center_x: f64,
    pub center_y: f64,
    pub filter: i32,
    pub overlay: i32,
    pub scale_percent: u32,
    pub refresh: u32,
    pub tv_device: String,
    pub virtual_device: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            mag_h: 1.5,
            mag_v: 1.5,
            curve: 1.0,
            center_x: 50.0,
            center_y: 50.0,
            filter: 1,
            overlay: 0,
            scale_percent: 100,
            refresh: 60,
            tv_device: String::new(),
            virtual_device: String::new(),
        }
    }
}

impl Config {
    fn path() -> std::path::PathBuf {
        exe_dir().join("edgewarp.ini")
    }

    pub fn load() -> Config {
        let mut c = Config::default();
        let Ok(text) = std::fs::read_to_string(Self::path()) else {
            c.save();
            return c;
        };
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let k = k.trim().to_ascii_lowercase();
            let v = v.split(';').next().unwrap_or("").trim();
            if !c.set(&k, v) {
                log(&format!("edgewarp.ini: unknown key {k}"));
            }
        }
        c
    }

    /// Set one value from text. Returns false for unknown keys.
    pub fn set(&mut self, k: &str, v: &str) -> bool {
        let num = |d: f64| v.parse::<f64>().ok().filter(|x| x.is_finite()).unwrap_or(d);
        match k {
            "mag_h" => self.mag_h = num(self.mag_h).clamp(1.0, 4.0),
            "mag_v" => self.mag_v = num(self.mag_v).clamp(1.0, 4.0),
            "curve" => self.curve = num(self.curve).clamp(0.3, 4.0),
            "center_x" => self.center_x = num(self.center_x).clamp(5.0, 95.0),
            "center_y" => self.center_y = num(self.center_y).clamp(5.0, 95.0),
            "filter" => self.filter = if v.eq_ignore_ascii_case("bilinear") || v == "0" { 0 } else { 1 },
            "overlay" => self.overlay = num(self.overlay as f64).clamp(0.0, 2.0) as i32,
            "scale_percent" => self.scale_percent = num(self.scale_percent as f64) as u32,
            "refresh" => self.refresh = num(self.refresh as f64) as u32,
            "tv_device" => self.tv_device = v.to_string(),
            "virtual_device" => self.virtual_device = v.to_string(),
            _ => return false,
        }
        true
    }

    pub fn save(&self) {
        let text = format!(
            r#"; EdgeWarp settings. While EdgeWarp is on you can change all of this live at http://127.0.0.1:47800

; How much bigger things are drawn at the left/right edges and at the top/bottom edges.
; (These set the size of the virtual desktop, so changing them changes its resolution.)
mag_h = {}
mag_v = {}

; 1 = grows in a straight line from the center; higher = center stays 1x longer, edges grow faster.
curve = {}

; Where the 1x spot is, in percent of the screen (50/50 = the middle).
center_x = {}
center_y = {}

; catmull = sharper edges, bilinear = softer
filter = {}

; 0 = none, 1 = magnification heat map, 2 = desktop grid (for tuning)
overlay = {}

; Windows scaling for the virtual desktop (100, 125, 150, 175, 200 ...)
scale_percent = {}

; Refresh rate of the virtual desktop (match the TV).
refresh = {}

; Leave empty to detect automatically, or set e.g. \\.\DISPLAY1
tv_device = {}
virtual_device = {}
"#,
            self.mag_h,
            self.mag_v,
            self.curve,
            self.center_x,
            self.center_y,
            if self.filter == 1 { "catmull" } else { "bilinear" },
            self.overlay,
            self.scale_percent,
            self.refresh,
            self.tv_device,
            self.virtual_device
        );
        if let Err(e) = std::fs::write(Self::path(), text) {
            log(&format!("could not save edgewarp.ini: {e}"));
        }
    }
}
