//! Pure-Rust real-time audio visualizers painted directly into egui (no libprojectM, low CPU).

use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};

use crate::settings::VisualizerMode;
use crate::theme::c;

pub fn draw(ui: &mut egui::Ui, rect: Rect, bands: &[f32], t: f64, paused: bool, mode: VisualizerMode, accent: Color32) {
    let p = ui.painter_at(rect);
    let bg = Color32::from_rgb(10, 12, 16);
    p.rect_filled(rect, 8.0, bg);
    let phase = if paused { 0.0 } else { t as f32 };
    match mode {
        VisualizerMode::Bars => draw_bars(&p, rect, bands, accent),
        VisualizerMode::Wave => draw_wave(&p, rect, bands, phase, accent),
        VisualizerMode::Radial => draw_radial(&p, rect, bands, phase, accent),
        VisualizerMode::Nebula => draw_nebula(&p, rect, bands, phase, accent),
    }
}

fn draw_bars(p: &egui::Painter, rect: Rect, bands: &[f32], accent: Color32) {
    let inner = rect.shrink2(Vec2::new(20.0, 24.0));
    let n = bands.len().max(1);
    let gap = (inner.width() / n as f32 * 0.25).clamp(2.0, 8.0);
    let w = ((inner.width() - gap * (n.saturating_sub(1)) as f32) / n as f32).max(2.0);
    let mid_y = inner.center().y;
    let hi = accent.lerp_to_gamma(Color32::WHITE, 0.35);
    for (i, &val) in bands.iter().enumerate() {
        let lvl = val.clamp(0.02, 1.0);
        let h = lvl * (inner.height() * 0.45);
        let x0 = inner.left() + i as f32 * (w + gap);
        let top = Rect::from_min_max(Pos2::new(x0, mid_y - h), Pos2::new(x0 + w, mid_y - 1.0));
        let bot = Rect::from_min_max(Pos2::new(x0, mid_y + 1.0), Pos2::new(x0 + w, mid_y + h * 0.65));
        let col = accent.lerp_to_gamma(hi, lvl);
        p.rect_filled(top, 3.0, col);
        p.rect_filled(bot, 3.0, Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 90));
    }
}

fn draw_wave(p: &egui::Painter, rect: Rect, bands: &[f32], phase: f32, accent: Color32) {
    let inner = rect.shrink2(Vec2::new(16.0, 24.0));
    let steps = 96usize;
    let bass = bands.iter().take(4).copied().sum::<f32>() / 4.0;
    let mid = bands.iter().skip(4).take(6).copied().sum::<f32>() / 6.0;
    let hi = bands.iter().skip(10).copied().sum::<f32>() / (bands.len().saturating_sub(10).max(1) as f32);

    for (layer, (alpha, amp, speed, freq)) in [
        (55u8, 0.36f32, 1.8f32, 2.5f32),
        (115, 0.28, 2.8, 4.2),
        (230, 0.22, 4.1, 6.0),
    ]
    .into_iter()
    .enumerate()
    {
        let mut pts = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let u = i as f32 / steps as f32;
            let env = (u * std::f32::consts::PI).sin().powf(0.8);
            let idx = ((u * (bands.len().saturating_sub(1)) as f32) as usize).min(bands.len().saturating_sub(1));
            let b = bands.get(idx).copied().unwrap_or(0.0);
            let y = (u * freq * std::f32::consts::TAU + phase * speed + layer as f32 * 0.9).sin() * (0.2 + bass * 0.9)
                + (u * freq * 2.1 * std::f32::consts::TAU - phase * 1.9).cos() * (mid + b) * 0.55
                + (u * 14.0 - phase * 5.2).sin() * hi * 0.25;
            let py = inner.center().y + y * env * inner.height() * amp;
            pts.push(Pos2::new(inner.left() + u * inner.width(), py));
        }
        let col = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), alpha);
        p.add(egui::Shape::line(pts, Stroke::new(if layer == 2 { 2.5 } else { 1.6 }, col)));
    }
}

fn draw_radial(p: &egui::Painter, rect: Rect, bands: &[f32], phase: f32, accent: Color32) {
    let center = rect.center();
    let max_r = rect.width().min(rect.height()) * 0.44;
    let base_r = max_r * 0.36;
    let bass = bands.iter().take(4).copied().sum::<f32>() / 4.0;
    let ring_r = base_r + bass * max_r * 0.08;
    p.circle_stroke(center, ring_r, Stroke::new(2.0, accent.lerp_to_gamma(Color32::WHITE, 0.25)));
    p.circle_filled(center, ring_r * 0.85, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 28));

    let count = (bands.len() * 2).max(16);
    for i in 0..count {
        let ang = (i as f32 / count as f32) * std::f32::consts::TAU + phase * 0.22;
        let b = bands[i % bands.len().max(1)].clamp(0.02, 1.0);
        let len = b * (max_r - base_r) * 0.95;
        let dir = Vec2::new(ang.cos(), ang.sin());
        let a = center + dir * (ring_r + 3.0);
        let z = center + dir * (ring_r + 3.0 + len);
        let col = accent.lerp_to_gamma(Color32::WHITE, b * 0.45);
        p.line_segment([a, z], Stroke::new(3.0, col));
    }
}

fn draw_nebula(p: &egui::Painter, rect: Rect, bands: &[f32], phase: f32, accent: Color32) {
    let center = rect.center();
    let min_side = rect.width().min(rect.height());
    let bass = bands.iter().take(4).copied().sum::<f32>() / 4.0;
    let mid = bands.iter().skip(4).take(6).copied().sum::<f32>() / 6.0;
    let hi = bands.iter().skip(10).copied().sum::<f32>() / (bands.len().saturating_sub(10).max(1) as f32);
    let sec = c().text2.lerp_to_gamma(accent, 0.45);

    for i in 0..5 {
        let fi = i as f32;
        let radius = min_side * (0.14 + fi * 0.075 + bass * 0.06);
        let drift = Vec2::new((phase * 0.7 + fi * 1.3).cos(), (phase * 0.55 + fi * 1.7).sin()) * (min_side * 0.06 * (0.2 + mid));
        let col = if i % 2 == 0 { accent } else { sec };
        p.circle_filled(center + drift, radius, Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 26));
    }
    for (i, &val) in bands.iter().enumerate() {
        let ang = phase * (0.35 + (i % 3) as f32 * 0.15) + i as f32 * 0.55;
        let orbit = min_side * (0.12 + (i as f32 / bands.len().max(1) as f32) * 0.34);
        let pos = center + Vec2::new(ang.cos(), ang.sin()) * orbit;
        let dot_r = 2.0 + val * 6.0 + hi * 2.0;
        let alpha = (90.0 + val * 165.0).clamp(40.0, 255.0) as u8;
        p.circle_filled(pos, dot_r, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), alpha));
    }
}
