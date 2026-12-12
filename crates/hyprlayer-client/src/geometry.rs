//! Where to put the main window: pure placement rules over monitor descriptions.

use std::collections::HashMap;

pub const DEFAULT_W: f64 = 1280.0;
pub const DEFAULT_H: f64 = 800.0;
pub const MIN_W: f64 = 1180.0;
pub const MIN_H: f64 = 620.0;

pub const DEFAULT_FRACTION: f64 = 0.75;
pub const MAX_DEFAULT_W: f64 = 2560.0;
pub const MAX_DEFAULT_H: f64 = 1600.0;
pub const MAX_WORK_FRACTION: f64 = 0.94;

#[derive(Debug, Clone, Copy, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct SavedWindow {
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub prev_x: i32,
    pub prev_y: i32,
    pub maximized: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct MonitorDesc {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub work_x: i32,
    pub work_y: i32,
    pub work_w: u32,
    pub work_h: u32,
    pub scale: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Plan {
    RestoreExact { x: i32, y: i32, w: f64, h: f64 },
    DefaultCentered { x: i32, y: i32, w: f64, h: f64 },
}

impl Plan {
    pub fn rect(self) -> (i32, i32, f64, f64) {
        match self {
            Plan::RestoreExact { x, y, w, h } | Plan::DefaultCentered { x, y, w, h } => {
                (x, y, w, h)
            }
        }
    }
}

/// The saved `main` entry of the window-state plugin's file, if it has a size.
pub fn parse_saved(raw: &str) -> Option<SavedWindow> {
    let mut map: HashMap<String, SavedWindow> = serde_json::from_str(raw).ok()?;
    let s = map.remove("main")?;
    (s.width != 0 && s.height != 0).then_some(s)
}

pub fn decide(
    saved: Option<SavedWindow>,
    monitors: &[MonitorDesc],
    current: MonitorDesc,
    min_w: f64,
    min_h: f64,
    def_w: f64,
    def_h: f64,
) -> Plan {
    if let Some(s) = saved {
        let (px, py) = if s.maximized {
            (s.prev_x, s.prev_y)
        } else {
            (s.x, s.y)
        };
        if let Some(m) = monitors
            .iter()
            .find(|m| intersects(m, px, py, s.width, s.height))
        {
            let lw = s.width as f64 / m.scale;
            let lh = s.height as f64 / m.scale;
            if lw >= min_w - 1.0 && lh >= min_h - 1.0 {
                let (x, y, w, h) = clamp_to_work_area(px, py, s.width, s.height, m);
                return Plan::RestoreExact {
                    x,
                    y,
                    w: w as f64 / m.scale,
                    h: h as f64 / m.scale,
                };
            }
            return default_on(m, min_w, min_h, def_w, def_h);
        }
    }
    default_on(&current, min_w, min_h, def_w, def_h)
}

fn intersects(m: &MonitorDesc, x: i32, y: i32, w: u32, h: u32) -> bool {
    let (left, right, top, bottom) = (m.x, m.x + m.w as i32, m.y, m.y + m.h as i32);
    [
        (x, y),
        (x + w as i32, y),
        (x, y + h as i32),
        (x + w as i32, y + h as i32),
    ]
    .into_iter()
    .any(|(cx, cy)| cx >= left && cx < right && cy >= top && cy < bottom)
}

fn clamp_to_work_area(x: i32, y: i32, w: u32, h: u32, m: &MonitorDesc) -> (i32, i32, u32, u32) {
    let w = w.min(m.work_w);
    let h = h.min(m.work_h);
    let max_x = m.work_x + (m.work_w as i32 - w as i32);
    let max_y = m.work_y + (m.work_h as i32 - h as i32);
    let x = x.clamp(m.work_x, max_x.max(m.work_x));
    let y = y.clamp(m.work_y, max_y.max(m.work_y));
    (x, y, w, h)
}

fn default_on(m: &MonitorDesc, min_w: f64, min_h: f64, def_w: f64, def_h: f64) -> Plan {
    let w_l = default_axis(m.work_w as f64 / m.scale, min_w, def_w, MAX_DEFAULT_W);
    let h_l = default_axis(m.work_h as f64 / m.scale, min_h, def_h, MAX_DEFAULT_H);
    let w_px = (w_l * m.scale).round() as i32;
    let h_px = (h_l * m.scale).round() as i32;
    let x = m.work_x + (m.work_w as i32 - w_px) / 2;
    let y = m.work_y + (m.work_h as i32 - h_px) / 2;
    Plan::DefaultCentered {
        x,
        y,
        w: w_l,
        h: h_l,
    }
}

fn default_axis(work: f64, min: f64, def: f64, cap: f64) -> f64 {
    (DEFAULT_FRACTION * work)
        .max(def)
        .min(cap)
        .min(MAX_WORK_FRACTION * work)
        .max(min)
}
