use super::{
    INNER, INSET, Palette, Reading, TopView, background, color, label, rect, segment_appearance,
    symbol, target, template_icon, text, wave_icon,
};
use crate::macos::{Action, ChartScale, ChartStyle, Controller, Language, State, eased_progress};
use crate::ping::{Cycle, DEFAULT_HISTORY, MAX_HISTORY, Measurement, Sample, Settings};
use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSBezierPath, NSGradient, NSGradientDrawingOptions, NSGraphicsContext,
    NSImageScaling, NSImageView, NSLineCapStyle, NSLineJoinStyle, NSSegmentStyle,
    NSSegmentSwitchTracking, NSSegmentedControl, NSTextAlignment, NSTextField, NSView, NSWorkspace,
};
use objc2_core_graphics::{CGLineCap, CGLineJoin, CGPath};
use objc2_foundation::{NSPoint, NSRect};
use objc2_quartz_core::CATransaction;
use std::cell::{Cell, LazyCell, RefCell};
use std::f64::consts::{PI, TAU};
use std::time::{Duration, Instant};

const PLOT_Y: f64 = 26.0;
const PLOT_HEIGHT: f64 = 70.0;
const PADDING: f64 = 10.0;
const PLOT_WIDTH: f64 = INNER - 2.0 * PADDING;
const PLOT_RIGHT: f64 = PADDING + PLOT_WIDTH;
const BOTTOM: f64 = 55.0;
const AMPLITUDE: f64 = 39.0;
const ECG_MID: f64 = PLOT_HEIGHT / 2.0;
const ECG_AMPLITUDE: f64 = ECG_MID - 8.0;
const LOSS_AMPLITUDE: f64 = 0.15 * PLOT_HEIGHT;
const ECG_MIN_GRID_MS: u64 = 50;
const TRACE_LINE_WIDTH: f64 = 1.8;
const PLOT_RADIUS: f64 = 7.0;
// Include one outgoing division and a probe that started before the lookback.
const FRAME_SLOTS: usize =
    (MAX_HISTORY + 1) * ECG_MIN_GRID_MS.div_ceil(Settings::MIN_INTERVAL_MS) as usize + 2;
const MEAN_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 14 14">
  <path d="M3.3 3.2h7.4M4 6.4l6 5.2m0-5.2L4 11.6" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round"/>
</svg>"#;

fn ecg_grid_interval(interval: Duration) -> Duration {
    // Keep the strip legible at both very fast and very slow probe rates.
    interval.clamp(
        Duration::from_millis(ECG_MIN_GRID_MS),
        Duration::from_secs(2),
    )
}

pub(in crate::macos) fn ecg_lookback(interval: Duration) -> Duration {
    ecg_grid_interval(interval) * (MAX_HISTORY as u32 + 1)
}

fn ecg_points(left: f64, width: f64, ratio: f64) -> [NSPoint; 6] {
    let height = ECG_AMPLITUDE * ratio;
    [
        NSPoint::new(left, ECG_MID),
        NSPoint::new(left + 0.23 * width, ECG_MID),
        NSPoint::new(left + 0.39 * width, ECG_MID - height),
        NSPoint::new(left + 0.58 * width, ECG_MID + height),
        NSPoint::new(left + 0.75 * width, ECG_MID),
        NSPoint::new(left + width, ECG_MID),
    ]
}

fn ecg_loss_points(left: f64, width: f64) -> impl Iterator<Item = NSPoint> {
    const STEPS: usize = 48;
    (1..STEPS)
        .map(move |step| {
            let t = step as f64 / STEPS as f64;
            let envelope = (PI * t).sin().powi(2);
            let height = LOSS_AMPLITUDE * envelope * (7.0 * PI * t).sin();
            NSPoint::new(left + width * t, ECG_MID - height)
        })
        .chain(std::iter::once(NSPoint::new(left + width, ECG_MID)))
}

struct WaveSpiral {
    center_x: f64,
    radius_x: f64,
    radius_y: f64,
    entry_tilt: f64,
    exit_tilt: f64,
    progress: f64,
}

impl WaveSpiral {
    fn point(&self, progress: f64) -> NSPoint {
        let arm = 2.0 * progress - 1.0;
        let inward = 1.0 - arm.abs();
        let tilt = if arm < 0.0 {
            self.entry_tilt
        } else {
            self.exit_tilt
        };
        // Ease the rotation near the joins, keeping both arms aligned at the center.
        let angle = tilt * smoothstep(arm.abs()) + TAU * spiral_turn(inward);
        let (sin, cos) = angle.sin_cos();
        NSPoint::new(
            self.center_x + self.radius_x * arm * cos,
            ECG_MID + self.radius_y * arm * sin,
        )
    }

    fn append(&self, path: &NSBezierPath) {
        const STEPS: f64 = 80.0;
        let steps = (STEPS * self.progress).ceil() as usize;
        for step in 1..steps {
            path.lineToPoint(self.point(step as f64 / STEPS));
        }
        path.lineToPoint(self.point(self.progress));
    }
}

fn spiral_turn(t: f64) -> f64 {
    const RAMP: f64 = 0.2;
    let distance = t.min(1.0 - t);
    let half_turn = if distance < RAMP {
        let u = distance / RAMP;
        RAMP * u.powi(3) * (1.0 - u / 2.0)
    } else {
        distance - RAMP / 2.0
    } / (1.0 - RAMP);
    if t <= 0.5 { half_turn } else { 1.0 - half_turn }
}

fn smoothstep(t: f64) -> f64 {
    t * t * t * (10.0 + t * (-15.0 + 6.0 * t))
}

#[derive(Clone, Copy)]
struct WaveAnchor {
    point: NSPoint,
    slope: f64,
}

#[derive(Clone, Copy)]
struct WaveSegment {
    start: WaveAnchor,
    target: WaveAnchor,
    progress: f64,
}

impl WaveSegment {
    fn point(self, t: f64) -> NSPoint {
        let start = self.start.point;
        let end = self.target.point;
        let span = end.x - start.x;
        let u = 1.0 - t;
        // Quintic Hermite interpolation: prescribed tangents and zero curvature at both ends.
        let entrance = t * u.powi(3) * (1.0 + 3.0 * t);
        let exit = -u * t.powi(3) * (1.0 + 3.0 * u);
        NSPoint::new(
            start.x + span * t,
            start.y
                + (end.y - start.y) * smoothstep(t)
                + span * (entrance * self.start.slope + exit * self.target.slope),
        )
    }

    fn tip(self) -> NSPoint {
        self.point(self.progress)
    }

    fn append(self, path: &NSBezierPath) {
        const STEPS: f64 = 32.0;
        path.moveToPoint(self.start.point);
        let steps = (STEPS * self.progress).ceil() as usize;
        for step in 1..steps {
            path.lineToPoint(self.point(step as f64 / STEPS));
        }
        path.lineToPoint(self.tip());
    }
}

struct WavePoint {
    position: NSPoint,
    anchor: WaveAnchor,
    incoming: Option<WaveSegment>,
    spiral: Option<WaveSpiral>,
}

impl WavePoint {
    fn reply(target: NSPoint, previous: Option<WaveAnchor>, progress: f64) -> Self {
        let anchor = WaveAnchor {
            point: target,
            slope: 0.0,
        };
        let incoming = previous.map(|start| WaveSegment {
            start,
            target: anchor,
            progress,
        });
        Self {
            position: incoming.map_or(target, WaveSegment::tip),
            anchor,
            incoming,
            spiral: None,
        }
    }

    fn loss(
        center_x: f64,
        radius_x: f64,
        previous: Option<WaveAnchor>,
        next: Option<(NSPoint, f64)>,
        progress: f64,
    ) -> Self {
        const APPROACH: f64 = 0.3;
        let entry_slope = previous.map_or(0.0, |previous| {
            ((ECG_MID - previous.point.y) / (center_x - previous.point.x)).clamp(-0.65, 0.65)
        });
        let exit_slope = next.map_or(0.0, |(next, reveal)| {
            ((next.y - ECG_MID) / (next.x - center_x)).clamp(-0.65, 0.65) * reveal
        });
        let radius_y = LOSS_AMPLITUDE.min(radius_x * 1.4);
        let tilt = |slope| f64::atan(slope * radius_x / radius_y);
        let spiral = WaveSpiral {
            center_x,
            radius_x,
            radius_y,
            entry_tilt: tilt(entry_slope),
            exit_tilt: tilt(exit_slope),
            progress: if previous.is_some() {
                ((progress - APPROACH) / (1.0 - APPROACH)).max(0.0)
            } else {
                progress
            },
        };
        let entry = WaveAnchor {
            point: spiral.point(0.0),
            slope: entry_slope,
        };
        let anchor = WaveAnchor {
            point: spiral.point(1.0),
            slope: exit_slope,
        };
        let incoming = previous.map(|start| WaveSegment {
            start,
            target: entry,
            progress: (progress / APPROACH).min(1.0),
        });
        let position = if spiral.progress > 0.0 {
            spiral.point(spiral.progress)
        } else {
            incoming.map_or(entry.point, WaveSegment::tip)
        };
        Self {
            position,
            anchor,
            incoming,
            spiral: Some(spiral),
        }
    }
}

#[derive(Clone, Copy)]
struct ChartPoint {
    sample: Sample,
    at: Instant,
    reveal: f64,
}

impl ChartPoint {
    fn reply_ratio(self, scale: ChartScale) -> Option<f64> {
        match self.sample {
            Sample::Reply(ms) => Some(scale.ratio(ms)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct ChartFrame {
    points: [Option<ChartPoint>; FRAME_SLOTS],
    offset: f64,
    count: usize,
}

impl Default for ChartFrame {
    fn default() -> Self {
        Self {
            points: [None; FRAME_SLOTS],
            offset: 0.0,
            count: DEFAULT_HISTORY,
        }
    }
}

impl ChartFrame {
    fn from_measurements<'a>(
        measurements: impl DoubleEndedIterator<Item = &'a Measurement>,
        count: usize,
    ) -> Self {
        let mut frame = Self {
            count,
            ..Self::default()
        };
        for (slot, measurement) in frame.points.iter_mut().rev().zip(measurements.rev()) {
            *slot = Some(ChartPoint {
                sample: measurement.sample,
                at: measurement.at,
                reveal: 1.0,
            });
        }
        frame
    }

    fn slot_width(&self) -> f64 {
        PLOT_WIDTH / self.count as f64
    }

    fn first_visible(&self) -> usize {
        FRAME_SLOTS - self.count
    }

    fn slot_left(&self, index: usize) -> f64 {
        PADDING + (index as f64 - self.first_visible() as f64) * self.slot_width() + self.offset
    }

    fn slot_center(&self, index: usize) -> f64 {
        self.slot_left(index) + self.slot_width() / 2.0
    }

    fn wave_point(&self, index: usize, ratio: f64) -> NSPoint {
        NSPoint::new(self.slot_center(index), BOTTOM - AMPLITUDE * ratio)
    }

    fn wave_points(&self, scale: ChartScale) -> impl Iterator<Item = (usize, WavePoint)> + '_ {
        // When probes arrive during a slide, finish each path in order rather than
        // attaching a new segment to a moving point inside a spiral.
        let mut remaining: f64 = self.points.iter().flatten().map(|point| point.reveal).sum();
        self.points
            .iter()
            .enumerate()
            .scan(None, move |previous, (index, point)| {
                let plotted = point.map(|point| {
                    let progress = remaining.clamp(0.0, 1.0);
                    remaining -= progress;
                    match point.reply_ratio(scale) {
                        Some(ratio) => {
                            WavePoint::reply(self.wave_point(index, ratio), *previous, progress)
                        }
                        None => {
                            let next = self.points.get(index + 1).and_then(|next| {
                                let ratio = (*next)?.reply_ratio(scale)?;
                                Some((self.wave_point(index + 1, ratio), remaining.clamp(0.0, 1.0)))
                            });
                            WavePoint::loss(
                                self.slot_center(index),
                                LOSS_AMPLITUDE.min(self.slot_width() / 2.0 - 2.0),
                                *previous,
                                next,
                                progress,
                            )
                        }
                    }
                });
                *previous = plotted.as_ref().map(|point| point.anchor);
                Some(plotted.map(|point| (index, point)))
            })
            .flatten()
    }
}

struct Slide {
    started: Instant,
    duration: Duration,
    target: ChartFrame,
    from_reveals: [f64; FRAME_SLOTS],
}

#[derive(Default)]
struct ChartAnimation {
    checks: u64,
    settled: ChartFrame,
    slide: Option<Slide>,
}

impl ChartAnimation {
    fn update(
        &mut self,
        cycle: &Cycle,
        count: usize,
        now: Instant,
        duration: Option<Duration>,
    ) -> ChartFrame {
        let advance = cycle.checks.saturating_sub(self.checks);
        let previous = self.frame(now);
        self.checks = cycle.checks;
        self.settled = ChartFrame::from_measurements(cycle.recent(count), count);

        self.slide = duration
            .filter(|_| previous.count == count && (1..count as u64).contains(&advance))
            .map(|duration| {
                let shift = advance as usize;
                let mut target = self.settled;
                let mut from_reveals = [0.0; FRAME_SLOTS];
                target.offset = previous.offset + shift as f64 * target.slot_width();
                for (index, previous_point) in previous.points.into_iter().skip(shift).enumerate() {
                    if let Some(point) = previous_point {
                        if index < target.first_visible() {
                            target.points[index] = Some(point);
                        }
                        from_reveals[index] = point.reveal;
                    }
                }
                Slide {
                    started: now,
                    duration,
                    target,
                    from_reveals,
                }
            });
        self.frame(now)
    }

    fn frame(&self, now: Instant) -> ChartFrame {
        let Some(slide) = &self.slide else {
            return self.settled;
        };
        let progress = eased_progress(slide.started, now, slide.duration);
        if progress >= 1.0 {
            return self.settled;
        }
        let mut frame = slide.target;
        frame.offset *= 1.0 - progress;
        for (point, from) in frame.points.iter_mut().zip(slide.from_reveals) {
            if let Some(point) = point {
                point.reveal = from + (point.reveal - from) * progress;
            }
        }
        frame
    }

    fn tick(&mut self, now: Instant) -> Option<ChartFrame> {
        let slide = self.slide.as_ref()?;
        if now.duration_since(slide.started) >= slide.duration {
            self.slide = None;
        }
        Some(self.frame(now))
    }
}

#[derive(Clone, Copy)]
struct EcgTrace {
    started: Instant,
    now: Instant,
    grid_interval: f64,
    pulse_width: f64,
    slot_width: f64,
}

impl EcgTrace {
    fn new(started: Instant, now: Instant, probe_interval: Duration, count: usize) -> Self {
        let seconds = probe_interval.as_secs_f64();
        let grid_interval = ecg_grid_interval(probe_interval).as_secs_f64();
        let slot_width = INNER / count as f64;
        Self {
            started,
            now,
            grid_interval,
            pulse_width: slot_width * 0.84 * (seconds / grid_interval).min(1.0),
            slot_width,
        }
    }

    fn x(self, at: Instant) -> f64 {
        INNER
            - self.slot_width * self.now.saturating_duration_since(at).as_secs_f64()
                / self.grid_interval
    }

    fn grid_offset(self) -> f64 {
        let seconds = self
            .now
            .saturating_duration_since(self.started)
            .as_secs_f64();
        (seconds / self.grid_interval).fract() * self.slot_width
    }
}

#[derive(Clone, Copy)]
struct PlotData {
    style: ChartStyle,
    frame: ChartFrame,
    scale: ChartScale,
    palette: Palette,
    ecg: Option<EcgTrace>,
}

impl PlotData {
    fn horizontal_bounds(&self) -> (f64, f64) {
        if self.ecg.is_some() {
            (0.0, INNER)
        } else {
            (PADDING, PLOT_RIGHT)
        }
    }

    fn span(&self, index: usize, point: ChartPoint) -> (f64, f64) {
        let Some(ecg) = self.ecg else {
            return (self.frame.slot_left(index), self.frame.slot_width());
        };
        let left = ecg.x(point.at);
        let width = self
            .frame
            .points
            .get(index + 1)
            .copied()
            .flatten()
            .map_or(ecg.pulse_width, |next| {
                ecg.pulse_width.min(ecg.x(next.at) - left)
            });
        (left, width)
    }

    fn draw(self) {
        if self.ecg.is_none() && self.frame.points.iter().all(Option::is_none) {
            return;
        }
        if self.style != ChartStyle::Ecg {
            let axis = NSBezierPath::bezierPath();
            axis.setLineWidth(1.0);
            axis.moveToPoint(NSPoint::new(PADDING, BOTTOM + 0.5));
            axis.lineToPoint(NSPoint::new(PLOT_RIGHT, BOTTOM + 0.5));
            color(self.palette.track).setStroke();
            axis.stroke();
        }

        NSGraphicsContext::saveGraphicsState_class();
        if self.ecg.is_some() {
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                rect(0.0, 0.0, INNER, PLOT_HEIGHT),
                PLOT_RADIUS,
                PLOT_RADIUS,
            )
            .addClip();
        } else {
            NSBezierPath::clipRect(rect(PADDING, 0.0, PLOT_WIDTH, PLOT_HEIGHT));
        }
        match self.style {
            ChartStyle::Bars => {
                for (i, point) in self.frame.points.into_iter().enumerate() {
                    if let Some(ratio) =
                        point.and_then(|point| Some(point.reply_ratio(self.scale)? * point.reveal))
                    {
                        let height = (AMPLITUDE * ratio).max(3.0);
                        let bar = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                            rect(
                                self.frame.slot_left(i) + 4.5,
                                BOTTOM - height,
                                self.frame.slot_width() - 9.0,
                                height,
                            ),
                            3.0,
                            3.0,
                        );
                        color(if i == FRAME_SLOTS - 1 {
                            self.palette.active
                        } else {
                            self.palette.history
                        })
                        .setFill();
                        bar.fill();
                    }
                }
                if self.frame.points[FRAME_SLOTS - 1].is_some() {
                    let middle = self.frame.slot_center(FRAME_SLOTS - 1);
                    color(self.palette.active).setFill();
                    NSBezierPath::bezierPathWithOvalInRect(rect(
                        middle - 1.5,
                        BOTTOM + 6.0,
                        3.0,
                        3.0,
                    ))
                    .fill();
                }
            }
            ChartStyle::Ecg => self.draw_ecg(),
            ChartStyle::Wave => self.draw_wave(),
        }
        NSGraphicsContext::restoreGraphicsState_class();
    }

    fn draw_wave(self) {
        let trace = NSBezierPath::bezierPath();
        let dots = NSBezierPath::bezierPath();
        let losses = NSBezierPath::bezierPath();
        let gradient = LazyCell::new(|| {
            NSGradient::initWithStartingColor_endingColor(
                NSGradient::alloc(),
                &color(self.palette.active),
                &color(self.palette.error),
            )
            .expect("Wave gradient between two sRGB colors")
        });
        let mut previous_loss = false;
        for (i, point) in self.frame.wave_points(self.scale) {
            let is_loss = point.spiral.is_some();
            let from_loss = std::mem::replace(&mut previous_loss, is_loss);
            if let Some(segment) = point.incoming {
                if segment.progress == 0.0 {
                    continue;
                }
                if from_loss != is_loss {
                    Self::stroke_wave_transition(segment, &gradient, is_loss);
                } else {
                    segment.append(if is_loss { &losses } else { &trace });
                }
            }
            if let Some(spiral) = point.spiral {
                if spiral.progress > 0.0 {
                    losses.moveToPoint(spiral.point(0.0));
                    spiral.append(&losses);
                }
                continue;
            }
            let p = point.position;
            let r = if i == FRAME_SLOTS - 1 { 3.0 } else { 1.8 };
            let dot = rect(p.x - r, p.y - r, 2.0 * r, 2.0 * r);
            let reveal = point.incoming.map_or(1.0, |segment| segment.progress);
            if from_loss && reveal < 1.0 {
                gradient.interpolatedColorAtLocation(1.0 - reveal).setFill();
                NSBezierPath::bezierPathWithOvalInRect(dot).fill();
            } else {
                dots.appendBezierPathWithOvalInRect(dot);
            }
        }
        Self::stroke(&losses, self.palette.error);
        Self::stroke(&trace, self.palette.active);
        color(self.palette.active).setFill();
        dots.fill();
    }

    fn stroke_wave_transition(segment: WaveSegment, gradient: &NSGradient, to_loss: bool) {
        let path = NSBezierPath::bezierPath();
        segment.append(&path);
        // SAFETY: a null transform strokes the source path in its original coordinates.
        let Some(outline) = (unsafe {
            CGPath::new_copy_by_stroking_path(
                Some(&path.CGPath()),
                std::ptr::null(),
                TRACE_LINE_WIDTH,
                CGLineCap::Round,
                CGLineJoin::Round,
                10.0,
            )
        }) else {
            return;
        };
        // The full segment fixes the color at each x even while the stroke is being revealed.
        let start = NSPoint::new(segment.start.point.x, 0.0);
        let end = NSPoint::new(segment.target.point.x, 0.0);
        let (blue, red) = if to_loss { (start, end) } else { (end, start) };
        NSGraphicsContext::saveGraphicsState_class();
        NSBezierPath::bezierPathWithCGPath(&outline).addClip();
        gradient.drawFromPoint_toPoint_options(
            blue,
            red,
            NSGradientDrawingOptions::DrawsBeforeStartingLocation
                | NSGradientDrawingOptions::DrawsAfterEndingLocation,
        );
        NSGraphicsContext::restoreGraphicsState_class();
    }

    fn draw_ecg(self) {
        if let Some(ecg) = self.ecg {
            let grid = NSBezierPath::bezierPath();
            grid.setLineWidth(1.0);
            let offset = ecg.grid_offset();
            for i in 1..=self.frame.count {
                let x = i as f64 * ecg.slot_width - offset;
                grid.moveToPoint(NSPoint::new(x, 8.0));
                grid.lineToPoint(NSPoint::new(x, PLOT_HEIGHT - 8.0));
            }
            color(self.palette.track)
                .colorWithAlphaComponent(0.45)
                .setStroke();
            grid.stroke();
        }

        let trace = NSBezierPath::bezierPath();
        let losses = NSBezierPath::bezierPath();
        let (left_edge, right_edge) = self.horizontal_bounds();
        let mut tail = left_edge;
        for (i, point) in self.frame.points.into_iter().enumerate() {
            let Some(point) = point else {
                continue;
            };
            let (left, width) = self.span(i, point);
            if width <= 0.0
                || left + width + TRACE_LINE_WIDTH / 2.0 <= left_edge
                || left >= right_edge
            {
                continue;
            }
            let start = NSPoint::new(left, ECG_MID);
            trace.moveToPoint(NSPoint::new(tail.min(left), ECG_MID));
            trace.lineToPoint(start);
            if let Some(ratio) = point.reply_ratio(self.scale) {
                for point in ecg_points(left, width, ratio).into_iter().skip(1) {
                    trace.lineToPoint(point);
                }
            } else {
                losses.moveToPoint(start);
                for point in ecg_loss_points(left, width) {
                    losses.lineToPoint(point);
                }
            }
            tail = left + width;
        }
        trace.moveToPoint(NSPoint::new(tail.min(right_edge), ECG_MID));
        trace.lineToPoint(NSPoint::new(right_edge, ECG_MID));
        Self::stroke(&trace, self.palette.active);
        Self::stroke(&losses, self.palette.error);
    }

    fn stroke(path: &NSBezierPath, ink: u32) {
        path.setLineWidth(TRACE_LINE_WIDTH);
        path.setLineCapStyle(NSLineCapStyle::Round);
        path.setLineJoinStyle(NSLineJoinStyle::Round);
        color(ink).setStroke();
        path.stroke();
    }
}

define_class!(
    // SAFETY: AppKit allows NSView subclasses; the chart and its drawing state stay on the main thread.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<Option<PlotData>>]
    #[name = "LagDotPlotView"]
    struct PlotView;

    impl PlotView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_chart(&self, _dirty: NSRect) {
            if let Some(data) = self.ivars().get() {
                data.draw();
            }
        }
    }
);

impl PlotView {
    fn new(frame: NSRect, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Cell::new(None));
        // SAFETY: initializes the NSView superclass with a valid frame.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

struct PlotSlot {
    view: Retained<TopView>,
    marker: Retained<NSImageView>,
}

impl PlotSlot {
    fn place(&self, left: f64, width: f64) {
        let marker_width = width.min(13.0);
        self.view
            .setFrame(rect(left, 4.0, width, PLOT_HEIGHT - 8.0));
        self.marker.setFrame(rect(
            (width - marker_width) / 2.0,
            (PLOT_HEIGHT - 21.0) / 2.0,
            marker_width,
            13.0,
        ));
    }

    fn render(&self, sample: Option<Sample>, lang: Language, palette: Palette, style: ChartStyle) {
        self.view.setHidden(sample.is_none());
        let Some(sample) = sample else { return };
        let (title, glyph) = match sample {
            Sample::Reply(ms) => (lang.latency(Some(ms)), None),
            Sample::Timeout => (lang.t("Timed out", "Таймаут").into(), Some("xmark")),
            Sample::NetworkError => (
                lang.t("Network error", "Ошибка сети").into(),
                Some("exclamationmark.triangle"),
            ),
        };
        let label = text(&title);
        self.view.setToolTip(Some(&label));
        self.view.setAccessibilityLabel(Some(&label));
        let glyph = glyph.filter(|_| style == ChartStyle::Bars);
        self.marker.setHidden(glyph.is_none());
        if let Some(glyph) = glyph {
            background(&self.view, 4.0, palette.loss_band);
            self.marker.setImage(symbol(glyph, &title).as_deref());
            self.marker.setContentTintColor(Some(&color(palette.error)));
        } else if let Some(layer) = self.view.layer() {
            layer.setBackgroundColor(None);
        }
    }
}

pub(super) struct History {
    pub(super) view: Retained<TopView>,
    style: Retained<NSSegmentedControl>,
    plot: Retained<PlotView>,
    empty: Retained<NSTextField>,
    viewport: Retained<TopView>,
    slots: [PlotSlot; FRAME_SLOTS],
    animation: RefCell<ChartAnimation>,
    check_count: Reading,
    loss_count: Reading,
    statistics: [Reading; 4],
}

impl History {
    pub(super) const HEIGHT: f64 = 136.0;

    pub(super) fn new(parent: &NSView, lang: Language, controller: &Controller) -> Self {
        let mtm = parent.mtm();
        let view = TopView::new(rect(INSET, 0.0, INNER, Self::HEIGHT), false, mtm);
        parent.addSubview(&view);
        let check_count = Reading::new(
            &view,
            rect(0.0, 1.0, 59.0, 18.0),
            "list.number",
            lang.t("Chart history size", "Размер окна истории"),
            false,
        );

        let style = NSSegmentedControl::initWithFrame(
            NSSegmentedControl::alloc(mtm),
            rect((INNER - 92.0) / 2.0, -2.0, 92.0, 24.0),
        );
        style.setSegmentCount(3);
        style.setSegmentStyle(NSSegmentStyle::TexturedRounded);
        style.setTrackingMode(NSSegmentSwitchTracking::SelectOne);
        style.setAccessibilityLabel(Some(&text(lang.t("Chart style", "Вид графика"))));
        for (i, (glyph, title)) in [
            (Some("chart.bar.fill"), lang.t("Bars", "Столбики")),
            (
                Some("waveform.path.ecg"),
                lang.t("ECG — live trace", "Кардиограмма"),
            ),
            (None, lang.t("Wave", "Волна")),
        ]
        .into_iter()
        .enumerate()
        {
            let i = i as isize;
            style.setWidth_forSegment(29.0, i);
            let image = glyph.map_or_else(
                || wave_icon(title).or_else(|| symbol("water.waves", title)),
                |name| symbol(name, title),
            );
            style.setImage_forSegment(image.as_deref(), i);
            style.setToolTip_forSegment(Some(&text(title)), i);
        }
        target(&style, controller, Action::ChartStyle);
        view.addSubview(&style);
        let loss_count = Reading::new(
            &view,
            rect(INNER - 40.0, 1.0, 42.0, 18.0),
            "exclamationmark.circle",
            lang.t("Errors and timeouts", "Ошибки и таймауты"),
            true,
        );
        let plot = PlotView::new(rect(0.0, PLOT_Y, INNER, PLOT_HEIGHT), mtm);
        view.addSubview(&plot);
        let empty = label(
            &view,
            rect(
                PADDING,
                PLOT_Y + (PLOT_HEIGHT - 18.0) / 2.0,
                PLOT_WIDTH,
                18.0,
            ),
            lang.t("No checks yet", "Нет проверок"),
            12.0,
            false,
            NSTextAlignment::Center,
        );
        let viewport = TopView::new(rect(PADDING, PLOT_Y, PLOT_WIDTH, PLOT_HEIGHT), false, mtm);
        viewport.setClipsToBounds(true);
        view.addSubview(&viewport);
        let empty_frame = rect(0.0, 0.0, 0.0, 0.0);
        let slots = std::array::from_fn(|_| {
            let slot = TopView::new(empty_frame, false, mtm);
            viewport.addSubview(&slot);
            slot.setAccessibilityElement(true);
            let marker = NSImageView::initWithFrame(NSImageView::alloc(mtm), empty_frame);
            marker.setImageScaling(NSImageScaling::ScaleProportionallyDown);
            marker.setAccessibilityElement(false);
            slot.addSubview(&marker);
            PlotSlot { view: slot, marker }
        });
        let roles = [
            (
                Some("arrow.down"),
                lang.t("Minimum in chart history", "Минимум за окно истории"),
            ),
            (
                None,
                lang.t(
                    "Average latency in chart history",
                    "Средняя задержка за окно истории",
                ),
            ),
            (
                Some("arrow.up"),
                lang.t("Maximum in chart history", "Максимум за окно истории"),
            ),
            (
                Some("xmark.circle"),
                lang.t("Packet loss in chart history", "Потери за окно истории"),
            ),
        ];
        let statistics = std::array::from_fn(|i| {
            let (glyph, title) = roles[i];
            let x = 1.0 + i as f64 * 76.0;
            match glyph {
                Some(glyph) => Reading::new(&view, rect(x, 109.0, 72.0, 18.0), glyph, title, false),
                None => {
                    let image =
                        template_icon(MEAN_ICON_SVG, title).or_else(|| symbol("equal", title));
                    Reading::with_image(
                        &view,
                        rect(x, 109.0, 76.0, 18.0),
                        image.as_deref(),
                        title,
                        false,
                    )
                }
            }
        });
        Self {
            view,
            style,
            plot,
            empty,
            viewport,
            slots,
            animation: RefCell::new(ChartAnimation::default()),
            check_count,
            loss_count,
            statistics,
        }
    }

    pub(super) fn chart_style(&self) -> ChartStyle {
        ChartStyle::ALL
            .get(self.style.selectedSegment() as usize)
            .copied()
            .unwrap_or_default()
    }

    fn display_frame(&self, data: PlotData) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let (left_edge, right_edge) = data.horizontal_bounds();
        for (i, (slot, point)) in self.slots.iter().zip(data.frame.points).enumerate() {
            let Some(point) = point else {
                slot.view.setHidden(true);
                continue;
            };
            let (left, width) = data.span(i, point);
            let visible = width > 0.0 && left + width > left_edge && left < right_edge;
            slot.view.setHidden(!visible);
            if visible {
                let inset = (width / 6.0).min(1.0);
                slot.place(left - left_edge + inset, width - 2.0 * inset);
            }
        }
        self.plot.ivars().set(Some(data));
        self.plot.setNeedsDisplay(true);
        CATransaction::commit();
    }

    pub(super) fn animate(&self, now: Instant, scale: Option<ChartScale>) {
        let Some(mut data) = self.plot.ivars().get() else {
            return;
        };
        if let Some(scale) = scale {
            data.scale = scale;
        }
        if let Some(ecg) = &mut data.ecg {
            ecg.now = now;
        } else if let Some(frame) = self.animation.borrow_mut().tick(now) {
            data.frame = frame;
        } else if scale.is_none() {
            return;
        }
        self.display_frame(data);
    }

    pub(super) fn render(
        &self,
        state: &State,
        lang: Language,
        palette: Palette,
        now: Instant,
        duration: Option<Duration>,
    ) {
        let style = state.chart_style;
        let cycle = &state.cycle;
        let count = state.interface.history;
        let ecg = state
            .monitor
            .as_ref()
            .filter(|_| {
                style == ChartStyle::Ecg
                    && !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
            })
            .map(|monitor| EcgTrace::new(monitor.started_at, now, monitor.interval, count));

        self.style.setSelectedSegment(style.segment());
        segment_appearance(&self.style, palette);
        background(&self.plot, PLOT_RADIUS, palette.inset);
        self.empty.setTextColor(Some(&color(palette.muted)));
        self.empty
            .setHidden(ecg.is_some() || cycle.latest().is_some());
        let duration = duration.filter(|_| style != ChartStyle::Ecg);
        let frame = if ecg.is_some() {
            ChartFrame::from_measurements(cycle.measurements(), count)
        } else {
            self.animation
                .borrow_mut()
                .update(cycle, count, now, duration)
        };
        for (slot, point) in self.slots.iter().zip(frame.points) {
            slot.render(point.map(|point| point.sample), lang, palette, style);
        }
        let data = PlotData {
            style,
            frame,
            scale: state.chart_scale.value(now),
            palette,
            ecg,
        };
        let (left, right) = data.horizontal_bounds();
        self.viewport
            .setFrame(rect(left, PLOT_Y, right - left, PLOT_HEIGHT));
        self.display_frame(data);

        let losses = cycle
            .recent(count)
            .filter(|measurement| measurement.sample.is_loss())
            .count();
        self.check_count
            .set(&count.to_string(), palette.muted, palette.muted);
        self.loss_count
            .set(&losses.to_string(), palette.error, palette.error);
        self.loss_count.value.setHidden(losses == 0);
        self.loss_count.image.setHidden(losses == 0);
        let summary = cycle.summary(count);
        for (reading, value) in
            self.statistics[..3]
                .iter()
                .zip([summary.min, summary.avg, summary.max])
        {
            reading.set(&lang.latency(value), palette.text, palette.muted);
        }
        let loss = summary
            .loss_percent
            .map_or_else(|| "—".into(), |loss| format!("{loss:.0}%"));
        let (loss_text, loss_glyph) = if losses > 0 {
            (palette.error, palette.error)
        } else {
            (palette.text, palette.muted)
        };
        self.statistics[3].set(&loss, loss_text, loss_glyph);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macos::{ChartScaleAnimation, SAMPLE_TRANSITION};

    const SLOT: f64 = PLOT_WIDTH / DEFAULT_HISTORY as f64;

    #[test]
    fn ecg_mirrors_amplitude_above_and_below_the_axis() {
        let [start, _, top, bottom, _, end] = ecg_points(20.0, SLOT, 0.4);
        assert_eq!(start.y, ECG_MID);
        assert_eq!(end.y, ECG_MID);
        assert!(((ECG_MID - top.y) - (bottom.y - ECG_MID)).abs() < 1e-10);
        assert_eq!(ecg_points(20.0, SLOT, 1.0)[2].y, 8.0);
    }

    #[test]
    fn ecg_loss_has_a_fixed_peak_and_returns_to_the_axis() {
        for width in [4.0, 48.0] {
            let points: Vec<_> = ecg_loss_points(0.0, width).collect();
            let peak = |range: std::ops::Range<usize>| {
                points[range]
                    .iter()
                    .map(|point| (point.y - ECG_MID).abs())
                    .fold(0.0, f64::max)
            };
            let middle = peak(16..32);
            assert!((middle / PLOT_HEIGHT - 0.15).abs() < 1e-10);
            assert!(peak(0..8) < middle);
            assert!(peak(40..48) < middle);
            assert!(points.iter().any(|point| point.y > ECG_MID));
            assert!(points.iter().any(|point| point.y < ECG_MID));
            assert_eq!(points.last(), Some(&NSPoint::new(width, ECG_MID)));
        }
    }

    #[test]
    fn wave_stays_connected_through_consecutive_losses() {
        let now = Instant::now();
        let mut cycle = Cycle::default();
        for sample in [
            Sample::Reply(20.0),
            Sample::Reply(30.0),
            Sample::Timeout,
            Sample::NetworkError,
            Sample::Reply(70.0),
            Sample::Reply(80.0),
        ] {
            cycle.record(sample, now);
        }
        let mut scale = ChartScaleAnimation::default();
        scale.update(cycle.peak, false, now);
        let frame = ChartFrame::from_measurements(cycle.recent(DEFAULT_HISTORY), DEFAULT_HISTORY);
        let start = FRAME_SLOTS - 6;
        let points: Vec<_> = frame.wave_points(scale.value(now)).collect();
        assert_eq!(points.len(), 6);
        assert!(points[0].1.incoming.is_none());
        for ((previous_index, previous), (index, point)) in points.iter().zip(&points[1..]) {
            assert_eq!(*index, previous_index + 1);
            let incoming = point.incoming.unwrap();
            assert_eq!(incoming.start.point, previous.position);
            assert_eq!(incoming.start.slope, previous.anchor.slope);
            if [start + 2, start + 3].contains(index) {
                let spiral = point.spiral.as_ref().unwrap();
                assert_eq!(incoming.tip(), spiral.point(0.0));
                assert_eq!(point.position, spiral.point(1.0));
            } else {
                assert!(point.spiral.is_none());
                assert_eq!(incoming.tip(), point.position);
            }
        }
    }

    #[test]
    fn wave_draws_a_loss_from_its_approach_through_the_spiral() {
        let start = NSPoint::new(54.0, 20.0);
        let center_x = 82.0;
        let previous = WaveAnchor {
            point: start,
            slope: 0.0,
        };
        let next = Some((NSPoint::new(110.0, 50.0), 1.0));
        let at =
            |progress| WavePoint::loss(center_x, LOSS_AMPLITUDE, Some(previous), next, progress);
        assert_eq!(at(0.0).position, start);
        let approach = at(0.15);
        assert!(approach.position.x > start.x && approach.position.y > start.y);
        assert_eq!(approach.spiral.unwrap().progress, 0.0);

        let middle = at(0.65);
        assert!((middle.position.x - center_x).abs() < 1e-10);
        assert!((middle.position.y - ECG_MID).abs() < 1e-10);
        let end = at(1.0);
        assert_eq!(end.position, end.spiral.as_ref().unwrap().point(1.0));
        let spiral = end.spiral.unwrap();
        let segment = end.incoming.unwrap();
        let slope = |start: NSPoint, end: NSPoint| (end.y - start.y) / (end.x - start.x);
        let step = 0.0001;
        let entry_slope = slope(spiral.point(0.0), spiral.point(step));
        let exit_slope = slope(spiral.point(1.0 - step), spiral.point(1.0));
        assert!((entry_slope - slope(segment.point(1.0 - step), segment.tip())).abs() < 0.001);
        assert!((exit_slope - end.anchor.slope).abs() < 0.001);
    }

    #[test]
    fn wave_extends_from_the_previous_reply_without_touching_the_axis() {
        let now = Instant::now();
        let end = now + SAMPLE_TRANSITION;
        let mut cycle = Cycle::default();
        let mut animation = ChartAnimation::default();
        let mut scale = ChartScaleAnimation::default();
        cycle.record(Sample::Reply(30.0), now);
        scale.update(cycle.peak, false, now);
        animation.update(&cycle, DEFAULT_HISTORY, now, None);
        cycle.record(Sample::Reply(15.0), now);
        animation.update(&cycle, DEFAULT_HISTORY, now, Some(SAMPLE_TRANSITION));

        let segment_at = |time| {
            let frame = animation.frame(time);
            let segment = frame
                .wave_points(scale.value(time))
                .last()
                .unwrap()
                .1
                .incoming
                .unwrap();
            (segment.start.point, segment.tip())
        };
        let (start, tip) = segment_at(now);
        assert_eq!(tip, start);
        let (start, tip) = segment_at(now + SAMPLE_TRANSITION / 2);
        let (final_start, final_tip) = segment_at(end);
        assert!(tip.x > start.x && tip.x < start.x + SLOT);
        assert!(tip.y > start.y && tip.y < final_tip.y);
        assert_eq!(final_start.y, BOTTOM - AMPLITUDE);
        assert_eq!(final_tip.y, BOTTOM - AMPLITUDE / 2.0);
        assert_eq!(
            final_tip.x,
            ChartFrame::default().slot_center(FRAME_SLOTS - 1)
        );
    }

    #[test]
    fn a_reply_arriving_mid_spiral_waits_for_the_visible_trace() {
        let now = Instant::now();
        let mut cycle = Cycle::default();
        let mut scale = ChartScaleAnimation::default();
        cycle.record(Sample::Reply(30.0), now);
        scale.update(cycle.peak, false, now);
        let scale = scale.value(now);
        let mut animation = ChartAnimation::default();
        animation.update(&cycle, DEFAULT_HISTORY, now, None);
        cycle.record(Sample::Timeout, now);
        animation.update(&cycle, DEFAULT_HISTORY, now, Some(SAMPLE_TRANSITION));
        let next = now + SAMPLE_TRANSITION / 2;
        let frame = animation.frame(next);
        let tip = frame.wave_points(scale).last().unwrap().1.position;
        cycle.record(Sample::Reply(15.0), next);
        let frame = animation.update(&cycle, DEFAULT_HISTORY, next, Some(SAMPLE_TRANSITION));
        let points: Vec<_> = frame.wave_points(scale).map(|(_, point)| point).collect();
        assert_eq!(points[1].position, tip);
        assert_eq!(points[2].incoming.unwrap().progress, 0.0);
    }

    #[test]
    fn history_slides_while_the_chart_rescales() {
        let mut cycle = Cycle::default();
        let now = Instant::now();
        for _ in 0..DEFAULT_HISTORY {
            cycle.record(Sample::Reply(10.0), now);
        }
        let mut animation = ChartAnimation::default();
        let mut scale = ChartScaleAnimation::default();
        let duration = SAMPLE_TRANSITION;
        scale.update(cycle.peak, true, now);
        animation.update(&cycle, DEFAULT_HISTORY, now, None);
        cycle.record(Sample::Reply(20.0), now);
        scale.update(cycle.peak, true, now);

        let first = animation.update(&cycle, DEFAULT_HISTORY, now, Some(duration));
        assert_eq!(first.offset, SLOT);
        assert_eq!(
            first.points[first.first_visible() - 1].unwrap().sample,
            Sample::Reply(10.0)
        );
        let ratio = |frame: ChartFrame, index: usize, time: Instant| {
            let point = frame.points[index].unwrap();
            point.reply_ratio(scale.value(time)).unwrap() * point.reveal
        };
        assert_eq!(ratio(first, FRAME_SLOTS - 1, now), 0.0);
        let halfway = now + duration / 2;
        let middle = animation.tick(halfway).unwrap();
        assert_eq!(middle.offset, SLOT / 2.0);
        assert!((ratio(middle, FRAME_SLOTS - 2, halfway) - 0.75).abs() < 1e-10);
        assert_eq!(ratio(middle, FRAME_SLOTS - 1, halfway), 0.5);
        let end = now + duration;
        let settled = animation.tick(end).unwrap();
        assert_eq!(settled.offset, 0.0);
        assert!(settled.points[settled.first_visible() - 1].is_none());
        assert_eq!(ratio(settled, FRAME_SLOTS - 2, end), 0.5);
        assert_eq!(ratio(settled, FRAME_SLOTS - 1, end), 1.0);
        assert!(animation.tick(now + duration * 2).is_none());
    }

    #[test]
    fn scale_retargets_from_the_current_height_and_respects_reduced_motion() {
        let mut scale = ChartScaleAnimation::default();
        let now = Instant::now();
        scale.update(Some(20.0), true, now);
        scale.update(Some(40.0), true, now);
        assert_eq!(scale.value(now).ratio(20.0), 1.0);

        let retarget = now + SAMPLE_TRANSITION / 2;
        let current = scale.value(retarget).ratio(20.0);
        assert!((current - 0.75).abs() < 1e-10);
        scale.update(Some(80.0), true, retarget);
        assert_eq!(scale.value(retarget).ratio(20.0), current);
        scale.update(Some(80.0), true, retarget + SAMPLE_TRANSITION / 2);
        let end = retarget + SAMPLE_TRANSITION;
        assert_eq!(scale.frame(end).unwrap().ratio(20.0), 0.25);
        assert!(scale.frame(end).is_none());
        scale.update(Some(160.0), false, end);
        assert_eq!(scale.value(end).ratio(20.0), 0.125);
        assert!(scale.frame(end).is_none());
    }

    #[test]
    fn a_loss_during_motion_rebases_positions_and_stop_clears_the_animation() {
        let mut cycle = Cycle::default();
        let mut animation = ChartAnimation::default();
        let now = Instant::now();
        let duration = Duration::from_millis(200);
        cycle.record(Sample::Reply(40.0), now);
        animation.update(&cycle, DEFAULT_HISTORY, now, Some(duration));

        let next = now + duration / 2;
        let before = animation.tick(next).unwrap();
        cycle.record(Sample::Timeout, next);
        let after = animation.update(&cycle, DEFAULT_HISTORY, next, Some(duration));
        assert_eq!(
            before.slot_left(FRAME_SLOTS - 1),
            after.slot_left(FRAME_SLOTS - 2)
        );
        assert_eq!(
            after.points[FRAME_SLOTS - 1].unwrap().sample,
            Sample::Timeout
        );
        assert_eq!(
            before.points[FRAME_SLOTS - 1].unwrap().reveal,
            after.points[FRAME_SLOTS - 2].unwrap().reveal
        );
        let stopped = animation.update(&Cycle::default(), DEFAULT_HISTORY, next, None);
        assert!(stopped.points.iter().all(Option::is_none));
        assert!(animation.tick(next).is_none());
    }

    #[test]
    fn ecg_pulse_scrolls_through_the_right_edge_without_another_sample() {
        let started = Instant::now();
        let at = started + Duration::from_secs(2);
        let mut trace = EcgTrace::new(started, at, Duration::from_secs(1), DEFAULT_HISTORY);
        let peak_x = |trace: EcgTrace| ecg_points(trace.x(at), trace.pulse_width, 1.0);

        assert!(peak_x(trace)[2].x > INNER);
        trace.now += Duration::from_millis(400);
        let [_, _, top, bottom, _, _] = peak_x(trace);
        assert!(top.x < INNER && bottom.x > INNER);
        assert!(trace.grid_offset() > 0.0);
        trace.now += Duration::from_millis(650);
        let [_, _, next_top, next_bottom, _, end] = peak_x(trace);
        assert!(next_top.x < top.x && next_bottom.x < bottom.x && end.x < INNER);
    }

    #[test]
    fn ecg_retains_outgoing_loss_after_it_leaves_the_statistics() {
        let interval = Duration::from_secs(1);
        let started = Instant::now();
        let mut cycle = Cycle::with_lookback(ecg_lookback(interval));
        cycle.record(Sample::Timeout, started);
        for i in 1..=DEFAULT_HISTORY as u32 {
            cycle.record(Sample::Reply(20.0), started + i * interval);
        }

        assert_eq!(cycle.summary(DEFAULT_HISTORY).loss_percent, Some(0.0));
        let frame = ChartFrame::from_measurements(cycle.measurements(), DEFAULT_HISTORY);
        let point = frame.points[frame.first_visible() - 1].unwrap();
        assert_eq!(point.sample, Sample::Timeout);
        let now = started + DEFAULT_HISTORY as u32 * interval + Duration::from_millis(300);
        let trace = EcgTrace::new(started, now, interval, DEFAULT_HISTORY);
        let left = trace.x(point.at);
        assert!(left < 0.0 && left + trace.pulse_width > 0.0);

        let after_exit = started + ecg_lookback(interval);
        let trace = EcgTrace::new(started, after_exit, interval, DEFAULT_HISTORY);
        assert!(trace.x(point.at) + trace.pulse_width + TRACE_LINE_WIDTH / 2.0 <= 0.0);
        for i in DEFAULT_HISTORY + 1..=MAX_HISTORY {
            cycle.record(Sample::Reply(20.0), started + i as u32 * interval);
        }
        cycle.record(Sample::Reply(20.0), after_exit);
        assert_eq!(cycle.measurements().count(), MAX_HISTORY + 1);
        assert!(cycle.measurements().all(|point| !point.sample.is_loss()));
    }
}
