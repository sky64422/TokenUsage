use serde::{Deserialize, Serialize};

pub const DEPTH: f64 = 56.;
pub const CELL: f64 = 72.;
pub const CELL_HORIZONTAL: f64 = 96.;
pub const SHOULDER: f64 = DEPTH / 2.;
pub const INNER_RADIUS: f64 = DEPTH - SHOULDER;
pub const END_PADDING: f64 = 44.;
pub const DETAIL_RADIUS: f64 = 16.;
pub const DETAIL_WIDTH: f64 = 260.;
pub const DETAIL_HEIGHT: f64 = 560.;
pub const MIN_DETAIL_HEIGHT: f64 = 48.;
pub const GAP: f64 = 8.;
pub const TOAST_WIDTH: f64 = 210.;
pub const TOAST_HEIGHT: f64 = 72.;
const CONTENT_REFERENCE_SHORT_SIDE: f64 = 1440.;
pub const MIN_CONTENT_SCALE: f64 = 0.92;

pub fn calculate_content_scale(short_side: f64) -> f64 {
    let raw = (short_side / CONTENT_REFERENCE_SHORT_SIDE).sqrt();
    (1.0 - (1.0 - raw.min(1.0)) * 0.5).clamp(MIN_CONTENT_SCALE, 1.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NotchEdge { Top, #[default] Right, Bottom, Left }
impl NotchEdge { pub fn vertical(self) -> bool { matches!(self, Self::Right | Self::Left) } }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotchPlacement { pub edge: NotchEdge, pub monitor_hint: Option<String>, pub offset: f64 }
impl Default for NotchPlacement {
    fn default() -> Self { Self { edge: NotchEdge::Right, monitor_hint: None, offset: 0.5 } }
}
impl NotchPlacement {
    pub fn validate(&self) -> Result<(), String> {
        if !self.offset.is_finite() || !(0. ..=1.).contains(&self.offset) {
            return Err("Notch offset must be between 0 and 1".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect { pub x: f64, pub y: f64, pub width: f64, pub height: f64 }
impl Rect {
    pub fn contains(self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }
    fn union(self, r: Self) -> Self {
        let (x, y) = (self.x.min(r.x), self.y.min(r.y));
        Self { x, y, width: (self.x + self.width).max(r.x + r.width) - x, height: (self.y + self.height).max(r.y + r.height) - y }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MonitorArea { pub name: String, pub bounds: Rect, pub work: Rect, pub scale: f64 }
impl MonitorArea {
    pub fn matches_hint(&self, hint: &str) -> u32 {
        let t = hint.trim();
        if t.is_empty() { return 0; }
        if self.name == t { return 100; }
        if let Some((xs, ys)) = t.split_once(',') {
            if let (Ok(x), Ok(y)) = (xs.trim().parse::<f64>(), ys.trim().parse::<f64>()) {
                if (self.bounds.x - x).abs() < 1.0 && (self.bounds.y - y).abs() < 1.0 { return 90; }
            }
        }
        let primary = self.bounds.x == 0. && self.bounds.y == 0.;
        if (t.eq_ignore_ascii_case("main") || t.contains("DISPLAY1")) && primary { return 70; }
        if (t.eq_ignore_ascii_case("other") || (!t.contains("DISPLAY1") && (t.contains("DISPLAY") || t.starts_with(r"\\.\")))) && !primary { return 70; }
        0
    }
}

pub fn find_monitor<'a>(areas: &'a [MonitorArea], hint: Option<&str>) -> Option<&'a MonitorArea> {
    let hint = hint.map(str::trim).filter(|h| !h.is_empty());
    hint.and_then(|h| areas.iter().filter_map(|a| { let s = a.matches_hint(h); (s > 0).then_some((a, s)) }).max_by_key(|(_, s)| *s).map(|(a, _)| a))
        .or_else(|| areas.first())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnchorX { Left, Right }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnchorY { Top, Bottom }

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NotchMetrics {
    pub content_scale: f64, pub depth: f64, pub cell: f64, pub shoulder: f64,
    pub inner_radius: f64, pub inset: f64, pub detail_radius: f64,
    pub drag_threshold: f64, pub rest_depth: f64, pub rest_length: f64,
}
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NotchLayout {
    pub edge: NotchEdge, pub anchor_x: AnchorX, pub anchor_y: AnchorY,
    pub notch: Rect, pub detail: Option<Rect>, pub toast: Option<Rect>,
    pub window: Rect, pub scale: f64, pub monitor: String, pub metrics: NotchMetrics,
}

impl NotchLayout {
    fn hit_panel(&self, panel: Rect, x: f64, y: f64) -> bool {
        if panel.contains(x, y) {
            let r = (DETAIL_RADIUS * self.scale).min(panel.width / 2.).min(panel.height / 2.);
            let (min_x, max_x) = (panel.x + r, panel.x + panel.width - r);
            let (min_y, max_y) = (panel.y + r, panel.y + panel.height - r);
            let cx = if min_x <= max_x { x.clamp(min_x, max_x) } else { (min_x + max_x) * 0.5 };
            let cy = if min_y <= max_y { y.clamp(min_y, max_y) } else { (min_y + max_y) * 0.5 };
            let (dx, dy) = (x - cx, y - cy);
            if dx * dx + dy * dy <= r * r { return true; }
        }
        let (n, gap) = (self.notch, (GAP * self.scale).round());
        let bridge = if self.edge.vertical() {
            Rect {
                x: if self.edge == NotchEdge::Left { n.x + n.width } else { n.x.min(panel.x + panel.width) },
                y: n.y.max(panel.y), width: gap,
                height: (n.y + n.height).min(panel.y + panel.height) - n.y.max(panel.y),
            }
        } else {
            Rect {
                x: n.x.max(panel.x),
                y: if self.edge == NotchEdge::Top { n.y + n.height } else { n.y.min(panel.y + panel.height) },
                width: (n.x + n.width).min(panel.x + panel.width) - n.x.max(panel.x), height: gap,
            }
        };
        bridge.contains(x, y)
    }

    pub fn hit(&self, x: f64, y: f64) -> bool {
        if self.detail.is_some_and(|d| self.hit_panel(d, x, y)) || self.toast.is_some_and(|t| self.hit_panel(t, x, y)) {
            return true;
        }
        if !self.notch.contains(x, y) { return false; }
        let (n, s, depth, shoulder, inner) = (self.notch, self.scale, self.metrics.depth, self.metrics.shoulder, self.metrics.inner_radius);
        let across_scale = if self.edge.vertical() { n.width } else { n.height } / depth;
        let (across, along, length) = match self.edge {
            NotchEdge::Right => ((x - n.x) / across_scale, (y - n.y) / s, n.height / s),
            NotchEdge::Left => ((n.x + n.width - x) / across_scale, (y - n.y) / s, n.height / s),
            NotchEdge::Bottom => ((y - n.y) / across_scale, (x - n.x) / s, n.width / s),
            NotchEdge::Top => ((n.y + n.height - y) / across_scale, (x - n.x) / s, n.width / s),
        };
        let end = along.min(length - along);
        let boundary = if end < shoulder {
            depth - shoulder + (shoulder.powi(2) - end.powi(2)).max(0.).sqrt()
        } else if end < shoulder + inner {
            inner - (inner.powi(2) - (end - shoulder - inner).powi(2)).max(0.).sqrt()
        } else { 0. };
        across >= boundary
    }
}

pub fn calculate_layout(m: &MonitorArea, p: &NotchPlacement, count: usize, expanded: bool, detail_height: f64) -> Result<NotchLayout, String> {
    calculate_layout_full(m, p, count, expanded, detail_height, None, false)
}
pub fn calculate_layout_target(m: &MonitorArea, p: &NotchPlacement, count: usize, expanded: bool, detail_height: f64, target: Option<f64>) -> Result<NotchLayout, String> {
    calculate_layout_full(m, p, count, expanded, detail_height, target, false)
}

pub fn calculate_layout_full(
    m: &MonitorArea, p: &NotchPlacement, count: usize, expanded: bool,
    detail_height: f64, target: Option<f64>, toast_active: bool,
) -> Result<NotchLayout, String> {
    p.validate()?;
    let rect_valid = |r: Rect| {
        r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite()
            && r.width >= 0. && r.height >= 0.
    };
    if !m.scale.is_finite() || m.scale <= 0. || count == 0 || count > super::types::ProviderId::all().len()
        || !rect_valid(m.bounds) || !rect_valid(m.work)
        || !detail_height.is_finite() || target.is_some_and(|t| !t.is_finite())
    {
        return Err("Invalid notch dimensions".into());
    }
    let (b, w, s) = (m.bounds, m.work, m.scale);
    let cs = calculate_content_scale(b.width.min(b.height) / s);
    let available = |e| match e {
        NotchEdge::Right => w.x + w.width >= b.x + b.width,
        NotchEdge::Left => w.x <= b.x,
        NotchEdge::Top => w.y <= b.y,
        NotchEdge::Bottom => true,
    };
    let edge = [p.edge, NotchEdge::Right, NotchEdge::Left, NotchEdge::Top, NotchEdge::Bottom]
        .into_iter().find(|e| available(*e)).ok_or("No screen edge available")?;
    let cell = if edge.vertical() { CELL } else { CELL_HORIZONTAL } * cs;
    let inset = END_PADDING * cs;
    let len = ((count as f64 * cell + inset * 2.) * s).round();
    let depth = (DEPTH * cs * s).round();
    let gap = (GAP * s).round();
    let span = if edge.vertical() { w.height } else { w.width };
    if len < 1. || depth < 1. || len > span || depth > w.width.min(w.height) {
        return Err("Display is too small for the notch".into());
    }
    let offset = ((span - len) * p.offset).round();
    let notch = match edge {
        NotchEdge::Right => Rect { x: b.x + b.width - depth, y: w.y + offset, width: depth, height: len },
        NotchEdge::Left => Rect { x: b.x, y: w.y + offset, width: depth, height: len },
        NotchEdge::Top => Rect { x: w.x + offset, y: b.y, width: len, height: depth },
        NotchEdge::Bottom => Rect { x: w.x + offset, y: b.y + b.height - depth, width: len, height: depth },
    };
    let anchor_x = match edge {
        NotchEdge::Left => AnchorX::Left,
        NotchEdge::Right => AnchorX::Right,
        _ => if p.offset <= 0.5 { AnchorX::Left } else { AnchorX::Right },
    };
    let anchor_y = if edge == NotchEdge::Bottom { AnchorY::Bottom } else { AnchorY::Top };

    let place_inward = |pw: f64, ph: f64, target_offset: Option<f64>, anchor_top: bool| -> Rect {
        let (x, y) = if edge.vertical() {
            let x = if edge == NotchEdge::Right { notch.x - gap - pw } else { notch.x + depth + gap };
            let center = target_offset.map(|t| notch.y + t * s).unwrap_or(notch.y + notch.height / 2.0);
            let ideal = center - if anchor_top { MIN_DETAIL_HEIGHT * cs * s } else { ph } / 2.0;
            (x, ideal.clamp(w.y, (w.y + w.height - ph).max(w.y)))
        } else {
            let y = if edge == NotchEdge::Top { notch.y + depth + gap } else { notch.y - gap - ph };
            let center = target_offset.map(|t| notch.x + t * s).unwrap_or(notch.x + notch.width / 2.0);
            let ideal = center - pw / 2.0;
            let x = if target_offset.is_some() && pw <= notch.width {
                ideal.clamp(notch.x, notch.x + notch.width - pw)
            } else {
                ideal.clamp(w.x, (w.x + w.width - pw).max(w.x))
            };
            (x, y)
        };
        Rect { x: x.round(), y: y.round(), width: pw, height: ph }
    };

    let max_w = w.width - if edge.vertical() { depth + gap } else { 0. };
    let detail = if expanded {
        let dw = (DETAIL_WIDTH * cs * s).ceil().min(max_w);
        let dh = (detail_height.max(MIN_DETAIL_HEIGHT * cs) * s).ceil().min(available_detail_height(notch, w, edge, gap));
        if dw <= 0. || dh <= 0. { return Err("Display is too small for usage details".into()); }
        Some(place_inward(dw, dh, target, true))
    } else { None };
    let toast = if toast_active {
        let (tw, th) = (
            (TOAST_WIDTH * cs * s).ceil().min(max_w),
            (TOAST_HEIGHT * cs * s).ceil().min(available_detail_height(notch, w, edge, gap)),
        );
        (tw > 0. && th > 0.).then(|| place_inward(tw, th, None, false))
    } else { None };
    let mut window = surface_canvas(notch, w, edge, s, cs);
    if let Some(d) = detail { window = window.union(d); }
    if let Some(t) = toast { window = window.union(t); }

    Ok(NotchLayout {
        edge, anchor_x, anchor_y, notch, detail, toast,
        window, scale: s, monitor: m.name.clone(),
        metrics: NotchMetrics {
            content_scale: cs, depth: DEPTH * cs, cell, shoulder: SHOULDER * cs,
            inner_radius: INNER_RADIUS * cs, inset, detail_radius: DETAIL_RADIUS * cs,
            drag_threshold: DRAG_THRESHOLD * cs, rest_depth: super::reveal::REST_DEPTH * cs,
            rest_length: super::reveal::REST_LENGTH * cs,
        },
    })
}

fn surface_canvas(notch: Rect, work: Rect, edge: NotchEdge, scale: f64, cs: f64) -> Rect {
    let gap = (GAP * scale).round();
    let width = (DETAIL_WIDTH * cs * scale).ceil().min(work.width - if edge.vertical() { notch.width + gap } else { 0. });
    let height = available_detail_height(notch, work, edge, gap);
    if width <= 0. || height <= 0. { return notch; }
    let reserve = if edge.vertical() {
        let center = notch.y + notch.height / 2.;
        let top = (center - height).floor().clamp(work.y, (work.y + work.height - height).max(work.y));
        let bottom = (center + height).ceil().min(work.y + work.height);
        Rect { x: if edge == NotchEdge::Left { notch.x + notch.width + gap } else { notch.x - gap - width }, y: top, width, height: bottom - top }
    } else {
        let center = notch.x + notch.width / 2.;
        let left = (center - width).floor().clamp(work.x, (work.x + work.width - width).max(work.x));
        let right = (center + width).ceil().min(work.x + work.width);
        Rect { x: left, y: if edge == NotchEdge::Top { notch.y + notch.height + gap } else { notch.y - gap - height }, width: right - left, height }
    };
    notch.union(reserve)
}

fn available_detail_height(notch: Rect, work: Rect, edge: NotchEdge, gap: f64) -> f64 {
    match edge {
        NotchEdge::Left | NotchEdge::Right => work.height,
        NotchEdge::Top => work.y + work.height - notch.y - notch.height - gap,
        NotchEdge::Bottom => notch.y - gap - work.y,
    }.clamp(0., work.height.max(0.))
}

mod drag;
use drag::DRAG_THRESHOLD;
pub use drag::NotchDrag;
