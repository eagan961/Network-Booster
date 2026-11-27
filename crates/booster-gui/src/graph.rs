use booster_core::Point;
use gtk::prelude::*;
use std::{cell::RefCell, rc::Rc};

pub struct Graph {
    pub area: gtk::DrawingArea,
    points: Rc<RefCell<Vec<Point>>>,
}
impl Graph {
    pub fn new(latency: bool) -> Self {
        let area = gtk::DrawingArea::new();
        area.set_content_height(126);
        area.set_hexpand(true);
        area.set_tooltip_text(Some(if latency {
            "Observed TCP round-trip time"
        } else {
            "Download in green, upload in blue"
        }));
        let points = Rc::new(RefCell::new(Vec::<Point>::new()));
        let samples = points.clone();
        area.set_draw_func(move |widget, ctx, w, h| {
            let data = samples.borrow();
            let color = widget.style_context().color();
            let fg = |ctx: &gtk::cairo::Context, alpha| {
                ctx.set_source_rgba(
                    color.red() as f64,
                    color.green() as f64,
                    color.blue() as f64,
                    alpha,
                )
            };
            fg(ctx, 0.8);
            let has_points = data.len() > 1
                && (!latency || data.iter().filter(|p| p.rtt_ms.is_some()).count() > 1);
            if !has_points {
                ctx.move_to(8., 28.);
                let _ = ctx.show_text("Waiting for measurements");
                return;
            }
            let first = data[0].unix;
            let span = data.last().unwrap().unix.saturating_sub(first).max(1) as f64;
            let max = data
                .iter()
                .map(|p| {
                    if latency {
                        p.rtt_ms.unwrap_or(0.)
                    } else {
                        p.rx_bps.max(p.tx_bps) as f64
                    }
                })
                .fold(1., f64::max);
            let left = 76.;
            let width = (w as f64 - left - 8.).max(1.);
            let height = (h as f64 - 36.).max(1.);
            ctx.move_to(2., 14.);
            let unit = if latency {
                format!("{max:.0} ms")
            } else {
                super::shared::rate(Some(max as u64))
            };
            let _ = ctx.show_text(&unit);
            ctx.move_to(left, h as f64 - 3.);
            let _ = ctx.show_text(&format!("−{span:.0} s"));
            ctx.move_to(w as f64 - 27., h as f64 - 3.);
            let _ = ctx.show_text("Now");
            for i in 0..=3 {
                fg(ctx, 0.18);
                let y = 10. + height * (i as f64) / 3.;
                ctx.move_to(left, y);
                ctx.line_to(left + width, y);
                let _ = ctx.stroke();
            }
            for series in 0..if latency { 1 } else { 2 } {
                if latency {
                    ctx.set_source_rgb(0.78, 0.49, 0.14)
                } else if series == 0 {
                    ctx.set_source_rgb(0.09, 0.68, 0.45)
                } else {
                    ctx.set_source_rgb(0.21, 0.52, 0.89)
                }
                ctx.set_line_width(2.);
                let mut start = true;
                for p in data.iter() {
                    let val = if latency {
                        p.rtt_ms
                    } else if series == 0 {
                        Some(p.rx_bps as f64)
                    } else {
                        Some(p.tx_bps as f64)
                    };
                    if let Some(val) = val {
                        let x = left + width * p.unix.saturating_sub(first) as f64 / span;
                        let y = 10. + height * (1. - val / max);
                        if start {
                            ctx.move_to(x, y);
                            start = false
                        } else {
                            ctx.line_to(x, y);
                        }
                    } else {
                        start = true
                    }
                }
                let _ = ctx.stroke();
            }
        });
        Self { area, points }
    }
    pub fn update(&self, history: &[Point]) {
        self.points.replace(history.to_vec());
        self.area.queue_draw();
    }
}
