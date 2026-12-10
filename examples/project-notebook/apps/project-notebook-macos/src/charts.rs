//! Native charts and gauges for the forecast page.
//!
//! The hourly chart is built from Core Animation layers so the GPU composites it and the curve
//! can draw itself in; gauges are small Core Graphics drawings. Colours use Display P3 so the
//! temperature ramp keeps its saturation on wide-gamut displays.

use std::cell::{Cell, RefCell};
use std::f64::consts::PI;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSFont, NSFontAttributeName, NSFontWeightSemibold,
    NSForegroundColorAttributeName, NSGradient, NSLineCapStyle, NSStringDrawing, NSView,
    NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString,
};
use objc2_quartz_core::{
    CABasicAnimation, CAGradientLayer, CALayer, CAMediaTiming, CAMediaTimingFunction, CAShapeLayer,
    CATextLayer, kCAAlignmentCenter, kCAMediaTimingFunctionEaseOut,
};

/// Temperature (°C) to colour stops, from deep cold to heat.
const TEMPERATURE_RAMP: [(f64, [f64; 3]); 7] = [
    (-10.0, [0.45, 0.55, 1.0]),
    (0.0, [0.35, 0.75, 1.0]),
    (10.0, [0.30, 0.88, 0.80]),
    (18.0, [0.75, 0.90, 0.35]),
    (25.0, [1.0, 0.80, 0.25]),
    (32.0, [1.0, 0.50, 0.22]),
    (40.0, [0.95, 0.25, 0.25]),
];

/// UV index colours (WHO scale), positioned on a 0–11 track.
pub const UV_SCALE: [(f64, [f64; 3]); 5] = [
    (0.0, [0.35, 0.85, 0.35]),
    (0.3, [1.0, 0.85, 0.2]),
    (0.55, [1.0, 0.55, 0.15]),
    (0.75, [0.95, 0.25, 0.25]),
    (1.0, [0.65, 0.35, 0.95]),
];

/// European air-quality index colours, positioned on a 0–100 track.
pub const AIR_SCALE: [(f64, [f64; 3]); 6] = [
    (0.0, [0.3, 0.85, 0.6]),
    (0.2, [0.55, 0.85, 0.35]),
    (0.4, [1.0, 0.85, 0.2]),
    (0.6, [1.0, 0.55, 0.15]),
    (0.8, [0.95, 0.25, 0.3]),
    (1.0, [0.6, 0.2, 0.45]),
];

/// Humidity colours, from dry to saturated.
pub const HUMIDITY_SCALE: [(f64, [f64; 3]); 3] = [
    (0.0, [0.95, 0.8, 0.45]),
    (0.5, [0.45, 0.8, 0.95]),
    (1.0, [0.3, 0.5, 1.0]),
];

/// Visibility colours, from fog to a clear view, positioned on a 0–20 km track.
pub const VISIBILITY_SCALE: [(f64, [f64; 3]); 3] = [
    (0.0, [0.55, 0.55, 0.6]),
    (0.4, [0.6, 0.75, 0.9]),
    (1.0, [0.35, 0.7, 1.0]),
];

/// Range of temperatures (°C) covered by [`temperature_scale`].
pub const TEMPERATURE_SPAN: (f64, f64) = (-10.0, 40.0);

/// The temperature ramp normalised to a 0–1 track spanning [`TEMPERATURE_SPAN`].
pub const fn temperature_scale() -> &'static [(f64, [f64; 3])] {
    const NORMALISED: [(f64, [f64; 3]); 7] = [
        (0.0, TEMPERATURE_RAMP[0].1),
        (0.2, TEMPERATURE_RAMP[1].1),
        (0.4, TEMPERATURE_RAMP[2].1),
        (0.56, TEMPERATURE_RAMP[3].1),
        (0.7, TEMPERATURE_RAMP[4].1),
        (0.84, TEMPERATURE_RAMP[5].1),
        (1.0, TEMPERATURE_RAMP[6].1),
    ];
    &NORMALISED
}

/// Hours shown by [`Gauge::Bars`].
pub const BAR_COUNT: usize = 12;

fn p3(rgb: [f64; 3], alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithDisplayP3Red_green_blue_alpha(rgb[0], rgb[1], rgb[2], alpha)
}

fn interpolate(stops: &[(f64, [f64; 3])], position: f64) -> [f64; 3] {
    let Some(first) = stops.first() else {
        return [1.0; 3];
    };
    if position <= first.0 {
        return first.1;
    }
    for pair in stops.windows(2) {
        let ((start, from), (end, to)) = (pair[0], pair[1]);
        if position <= end {
            let t = (position - start) / (end - start);
            return [
                from[0] + (to[0] - from[0]) * t,
                from[1] + (to[1] - from[1]) * t,
                from[2] + (to[2] - from[2]) * t,
            ];
        }
    }
    stops.last().map_or([1.0; 3], |last| last.1)
}

/// Display P3 colour for a temperature in degrees Celsius.
pub fn temperature_color(celsius: f64) -> Retained<NSColor> {
    p3(interpolate(&TEMPERATURE_RAMP, celsius), 1.0)
}

fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

fn cg_colors(colors: &[Retained<NSColor>]) -> Retained<NSArray> {
    let colors = colors
        .iter()
        .map(|color| color.CGColor())
        .collect::<Vec<_>>();
    let objects = colors
        .iter()
        .map(|color| -> &AnyObject { color.as_ref() })
        .collect::<Vec<_>>();
    NSArray::from_slice(&objects)
}

/// One column of the hourly chart.
#[derive(Clone, Debug, PartialEq)]
pub struct ChartPoint {
    pub temperature: f64,
    /// Precipitation probability, 0–100.
    pub precipitation_chance: f64,
    /// Formatted temperature, shown for the warmest and coldest hours.
    pub label: String,
}

pub struct ChartIvars {
    points: RefCell<Vec<ChartPoint>>,
    /// Set when new data arrives, so the next layout draws the curve in.
    animate: Cell<bool>,
}

define_class!(
    /// Temperature curve over the next hours, with precipitation probability bars beneath.
    /// Columns line up with the hourly strip above it.
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = ChartIvars]
    pub struct HourlyChart;

    impl HourlyChart {
        #[unsafe(method(layout))]
        fn layout(&self) {
            // SAFETY: forwards to NSView's implementation with the same signature.
            let () = unsafe { msg_send![super(self), layout] };
            self.rebuild();
        }
    }
);

impl HourlyChart {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let ivars = ChartIvars {
            points: RefCell::new(Vec::new()),
            animate: Cell::new(false),
        };
        // SAFETY: NSView's `init` fully initialises the view once the ivars are set.
        let this: Retained<Self> =
            unsafe { msg_send![super(Self::alloc(mtm).set_ivars(ivars)), init] };
        this.setWantsLayer(true);
        this
    }

    pub fn set_points(&self, points: Vec<ChartPoint>) {
        if *self.ivars().points.borrow() == points {
            return;
        }
        *self.ivars().points.borrow_mut() = points;
        self.ivars().animate.set(!reduce_motion());
        self.setNeedsLayout(true);
    }

    fn rebuild(&self) {
        let Some(root) = self.layer() else {
            return;
        };
        // SAFETY: clearing the sublayers of this view's own layer.
        unsafe { root.setSublayers(None) };
        let points = self.ivars().points.borrow();
        let size = self.bounds().size;
        if points.len() < 2 || size.width < 1.0 {
            return;
        }
        let scale = self
            .window()
            .map_or(2.0, |window| window.backingScaleFactor());
        let geometry = ChartGeometry::new(&points, size.width, size.height);
        add_bars(&root, &points, &geometry);
        add_area(&root, &geometry);
        let stroke = add_curve(&root, &points, &geometry);
        add_marker(&root, &points, &geometry);
        add_extreme_labels(&root, &points, &geometry, scale);
        if self.ivars().animate.replace(false) {
            draw_in(&stroke);
        }
    }
}

/// Layout of a chart: one column per point, temperatures above a band for precipitation bars.
struct ChartGeometry {
    width: f64,
    height: f64,
    column: f64,
    positions: Vec<NSPoint>,
}

impl ChartGeometry {
    /// Height reserved at the bottom for precipitation bars.
    const BAR_ZONE: f64 = 26.0;

    fn new(points: &[ChartPoint], width: f64, height: f64) -> Self {
        let (low, high) = points
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), point| {
                (low.min(point.temperature), high.max(point.temperature))
            });
        let span = (high - low).max(1.0);
        #[allow(
            clippy::cast_precision_loss,
            reason = "a chart has at most a few dozen columns"
        )]
        let column = width / points.len() as f64;
        let positions = points
            .iter()
            .enumerate()
            .map(|(index, point)| {
                #[allow(
                    clippy::cast_precision_loss,
                    reason = "a chart has at most a few dozen columns"
                )]
                let x = (index as f64 + 0.5) * column;
                let y = Self::BAR_ZONE
                    + 10.0
                    + (point.temperature - low) / span * (height - Self::BAR_ZONE - 34.0);
                NSPoint::new(x, y)
            })
            .collect();
        Self {
            width,
            height,
            column,
            positions,
        }
    }

    fn frame(&self) -> CGRect {
        CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(self.width, self.height))
    }
}

/// Precipitation probability bars along the bottom band.
fn add_bars(root: &CALayer, points: &[ChartPoint], geometry: &ChartGeometry) {
    let bars = NSBezierPath::bezierPath();
    let bar_width = (geometry.column * 0.32).min(10.0);
    for (point, position) in points.iter().zip(&geometry.positions) {
        let bar_height =
            (point.precipitation_chance / 100.0 * (ChartGeometry::BAR_ZONE - 6.0)).max(1.5);
        bars.appendBezierPathWithRoundedRect_xRadius_yRadius(
            NSRect::new(
                NSPoint::new(position.x - bar_width / 2.0, 2.0),
                NSSize::new(bar_width, bar_height),
            ),
            bar_width / 2.0,
            bar_width / 2.0,
        );
    }
    let layer = CAShapeLayer::new();
    layer.setPath(Some(&bars.CGPath()));
    layer.setFillColor(Some(&p3([0.35, 0.75, 1.0], 0.7).CGColor()));
    root.addSublayer(&layer);
}

/// Soft white gradient under the curve.
fn add_area(root: &CALayer, geometry: &ChartGeometry) {
    let area = smooth_curve(&geometry.positions);
    if let (Some(first), Some(last)) = (geometry.positions.first(), geometry.positions.last()) {
        area.lineToPoint(NSPoint::new(last.x, ChartGeometry::BAR_ZONE));
        area.lineToPoint(NSPoint::new(first.x, ChartGeometry::BAR_ZONE));
        area.closePath();
    }
    let mask = CAShapeLayer::new();
    mask.setPath(Some(&area.CGPath()));
    let fill = CAGradientLayer::new();
    fill.setFrame(geometry.frame());
    // SAFETY: the array holds `CGColor` objects, as `colors` requires.
    unsafe {
        fill.setColors(Some(&cg_colors(&[
            NSColor::colorWithWhite_alpha(1.0, 0.28),
            NSColor::colorWithWhite_alpha(1.0, 0.0),
        ])));
        fill.setMask(Some(&mask));
    }
    fill.setStartPoint(CGPoint::new(0.5, 1.0));
    fill.setEndPoint(CGPoint::new(0.5, 0.0));
    root.addSublayer(&fill);
}

/// The temperature curve, coloured along its length; returns the stroke so it can animate.
fn add_curve(
    root: &CALayer,
    points: &[ChartPoint],
    geometry: &ChartGeometry,
) -> Retained<CAShapeLayer> {
    let stroke = CAShapeLayer::new();
    stroke.setPath(Some(&smooth_curve(&geometry.positions).CGPath()));
    stroke.setFillColor(None);
    stroke.setStrokeColor(Some(&NSColor::whiteColor().CGColor()));
    stroke.setLineWidth(3.0);
    let line = CAGradientLayer::new();
    line.setFrame(geometry.frame());
    let colors = points
        .iter()
        .map(|point| temperature_color(point.temperature))
        .collect::<Vec<_>>();
    let locations = geometry
        .positions
        .iter()
        .map(|position| NSNumber::numberWithDouble(position.x / geometry.width))
        .collect::<Vec<_>>();
    // SAFETY: the array holds `CGColor` objects, as `colors` requires.
    unsafe {
        line.setColors(Some(&cg_colors(&colors)));
        line.setMask(Some(&stroke));
    }
    line.setLocations(Some(&NSArray::from_retained_slice(&locations)));
    line.setStartPoint(CGPoint::new(0.0, 0.5));
    line.setEndPoint(CGPoint::new(1.0, 0.5));
    root.addSublayer(&line);
    stroke
}

/// Marker on the current hour.
fn add_marker(root: &CALayer, points: &[ChartPoint], geometry: &ChartGeometry) {
    let (Some(now), Some(point)) = (geometry.positions.first(), points.first()) else {
        return;
    };
    let dot = CAShapeLayer::new();
    let oval = NSRect::new(
        NSPoint::new(now.x - 5.0, now.y - 5.0),
        NSSize::new(10.0, 10.0),
    );
    dot.setPath(Some(&NSBezierPath::bezierPathWithOvalInRect(oval).CGPath()));
    dot.setFillColor(Some(&NSColor::whiteColor().CGColor()));
    dot.setStrokeColor(Some(&temperature_color(point.temperature).CGColor()));
    dot.setLineWidth(2.5);
    root.addSublayer(&dot);
}

/// Labels above the warmest hour and below the coldest.
fn add_extreme_labels(root: &CALayer, points: &[ChartPoint], geometry: &ChartGeometry, scale: f64) {
    let by_temperature = |a: &(usize, &ChartPoint), b: &(usize, &ChartPoint)| {
        a.1.temperature.total_cmp(&b.1.temperature)
    };
    let warmest = points.iter().enumerate().max_by(by_temperature);
    let coldest = points.iter().enumerate().min_by(by_temperature);
    for (extreme, above) in [(warmest, true), (coldest, false)] {
        let Some((index, point)) = extreme else {
            continue;
        };
        let position = geometry.positions[index];
        let text = CATextLayer::new();
        // SAFETY: a text layer's `string` accepts an NSString.
        unsafe { text.setString(Some(&NSString::from_str(&point.label))) };
        text.setFontSize(11.0);
        text.setForegroundColor(Some(&NSColor::colorWithWhite_alpha(1.0, 0.85).CGColor()));
        // SAFETY: the alignment mode constant is provided by Core Animation.
        text.setAlignmentMode(unsafe { kCAAlignmentCenter });
        text.setContentsScale(scale);
        let y = if above {
            position.y + 6.0
        } else {
            position.y - 20.0
        };
        text.setFrame(CGRect::new(
            CGPoint::new(position.x - 24.0, y),
            CGSize::new(48.0, 14.0),
        ));
        root.addSublayer(&text);
    }
}

/// Draws the curve in from left to right.
fn draw_in(stroke: &CAShapeLayer) {
    let animation = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("strokeEnd")));
    // SAFETY: `strokeEnd` animates between NSNumber values.
    unsafe {
        animation.setFromValue(Some(&NSNumber::numberWithDouble(0.0)));
        animation.setToValue(Some(&NSNumber::numberWithDouble(1.0)));
    }
    animation.setDuration(1.1);
    // SAFETY: the timing function name constant is provided by Core Animation.
    animation.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(unsafe {
        kCAMediaTimingFunctionEaseOut
    })));
    stroke.addAnimation_forKey(&animation, Some(&NSString::from_str("drawIn")));
}

/// Catmull-Rom spline through `points`, expressed as cubic Bézier segments.
fn smooth_curve(points: &[NSPoint]) -> Retained<NSBezierPath> {
    let path = NSBezierPath::bezierPath();
    let Some(first) = points.first() else {
        return path;
    };
    path.moveToPoint(*first);
    for index in 0..points.len().saturating_sub(1) {
        let previous = points[index.saturating_sub(1)];
        let current = points[index];
        let next = points[index + 1];
        let after = points[(index + 2).min(points.len() - 1)];
        let control1 = NSPoint::new(
            current.x + (next.x - previous.x) / 6.0,
            current.y + (next.y - previous.y) / 6.0,
        );
        let control2 = NSPoint::new(
            next.x - (after.x - current.x) / 6.0,
            next.y - (after.y - current.y) / 6.0,
        );
        path.curveToPoint_controlPoint1_controlPoint2(next, control1, control2);
    }
    path
}

/// What a [`GaugeView`] draws.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gauge {
    /// Coloured track with a marker at `fraction` (UV index, air quality, humidity).
    Scale {
        fraction: f64,
        stops: &'static [(f64, [f64; 3])],
    },
    /// Sun path between sunrise and sunset; `progress` outside 0–1 is night.
    Sun { progress: f64 },
    /// Wind compass; `degrees` is the direction the wind blows from.
    Compass { degrees: f64 },
    /// Barometer dial; `fraction` places the needle between low and high pressure.
    Dial { fraction: f64 },
    /// Hourly precipitation amounts in millimetres, as small bars.
    Bars { values: [f64; BAR_COUNT] },
}

define_class!(
    /// A small native gauge drawn with Core Graphics.
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<Option<Gauge>>]
    pub struct GaugeView;

    impl GaugeView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            match self.ivars().get() {
                Some(Gauge::Scale { fraction, stops }) => draw_scale(bounds, fraction, stops),
                Some(Gauge::Sun { progress }) => draw_sun(bounds, progress),
                Some(Gauge::Compass { degrees }) => draw_compass(bounds, degrees),
                Some(Gauge::Dial { fraction }) => draw_dial(bounds, fraction),
                Some(Gauge::Bars { values }) => draw_bars(bounds, &values),
                None => {}
            }
        }
    }
);

impl GaugeView {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: NSView's `init` fully initialises the view once the ivars are set.
        unsafe { msg_send![super(Self::alloc(mtm).set_ivars(Cell::new(None))), init] }
    }

    pub fn show(&self, gauge: Option<Gauge>) {
        if self.ivars().replace(gauge) != gauge {
            self.setNeedsDisplay(true);
        }
    }
}

fn gradient(stops: &[(f64, [f64; 3])]) -> Option<Retained<NSGradient>> {
    let colors = stops
        .iter()
        .map(|(_, rgb)| p3(*rgb, 1.0))
        .collect::<Vec<_>>();
    let locations = stops
        .iter()
        .map(|(location, _)| *location)
        .collect::<Vec<_>>();
    // SAFETY: `locations` holds one entry per colour and outlives the call.
    unsafe {
        NSGradient::initWithColors_atLocations_colorSpace(
            NSGradient::alloc(),
            &NSArray::from_retained_slice(&colors),
            locations.as_ptr(),
            &objc2_app_kit::NSColorSpace::displayP3ColorSpace(),
        )
    }
}

fn draw_scale(bounds: NSRect, fraction: f64, stops: &[(f64, [f64; 3])]) {
    let thickness = 6.0;
    let y = bounds.origin.y + (bounds.size.height - thickness) / 2.0;
    let track = NSRect::new(
        NSPoint::new(bounds.origin.x + 4.0, y),
        NSSize::new(bounds.size.width - 8.0, thickness),
    );
    let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        track,
        thickness / 2.0,
        thickness / 2.0,
    );
    if let Some(gradient) = gradient(stops) {
        gradient.drawInBezierPath_angle(&path, 0.0);
    }
    let x = track.origin.x + track.size.width * fraction.clamp(0.0, 1.0);
    let marker = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
        NSPoint::new(x - 5.0, y - 2.0),
        NSSize::new(10.0, 10.0),
    ));
    NSColor::whiteColor().setFill();
    marker.fill();
    NSColor::colorWithWhite_alpha(0.0, 0.35).setStroke();
    marker.setLineWidth(1.5);
    marker.stroke();
}

fn draw_sun(bounds: NSRect, progress: f64) {
    let horizon = bounds.origin.y + bounds.size.height * 0.35;
    let amplitude = bounds.size.height * 0.55;
    let left = bounds.origin.x + 4.0;
    let width = bounds.size.width - 8.0;
    // The arc spans a little before sunrise to a little after sunset, inside the bounds.
    let point_at = |t: f64| {
        NSPoint::new(
            left + width * (t + 0.12) / 1.24,
            horizon + (PI * t).sin() * amplitude,
        )
    };

    let arc = NSBezierPath::bezierPath();
    arc.moveToPoint(point_at(-0.12));
    for step in 1..=40 {
        arc.lineToPoint(point_at(-0.12 + f64::from(step) / 40.0 * 1.24));
    }
    arc.setLineWidth(2.0);
    NSColor::colorWithWhite_alpha(1.0, 0.25).setStroke();
    arc.stroke();

    let line = NSBezierPath::bezierPath();
    line.moveToPoint(NSPoint::new(left, horizon));
    line.lineToPoint(NSPoint::new(left + width, horizon));
    line.setLineWidth(1.0);
    NSColor::colorWithWhite_alpha(1.0, 0.35).setStroke();
    line.stroke();

    let clamped = progress.clamp(-0.12, 1.12);
    let sun = point_at(clamped);
    let daytime = (0.0..=1.0).contains(&progress);
    let glow = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
        NSPoint::new(sun.x - 10.0, sun.y - 10.0),
        NSSize::new(20.0, 20.0),
    ));
    p3([1.0, 0.85, 0.35], if daytime { 0.35 } else { 0.12 }).setFill();
    glow.fill();
    let disc = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
        NSPoint::new(sun.x - 5.5, sun.y - 5.5),
        NSSize::new(11.0, 11.0),
    ));
    p3([1.0, 0.9, 0.55], if daytime { 1.0 } else { 0.45 }).setFill();
    disc.fill();
}

fn draw_compass(bounds: NSRect, degrees: f64) {
    let radius = bounds.size.width.min(bounds.size.height) / 2.0 - 2.0;
    let center = NSPoint::new(
        bounds.origin.x + bounds.size.width / 2.0,
        bounds.origin.y + bounds.size.height / 2.0,
    );
    // Compass bearings run clockwise from north; screen angles run counter-clockwise from east.
    let point = |bearing: f64, distance: f64| {
        let angle = (90.0 - bearing).to_radians();
        NSPoint::new(
            center.x + angle.cos() * distance,
            center.y + angle.sin() * distance,
        )
    };
    for tick in 0..72 {
        let bearing = f64::from(tick) * 5.0;
        let major = tick % 18 == 0;
        let path = NSBezierPath::bezierPath();
        path.moveToPoint(point(bearing, radius));
        path.lineToPoint(point(bearing, radius - if major { 7.0 } else { 3.5 }));
        path.setLineWidth(if major { 1.6 } else { 0.8 });
        NSColor::colorWithWhite_alpha(1.0, if major { 0.75 } else { 0.3 }).setStroke();
        path.stroke();
    }
    let font = NSFont::systemFontOfSize_weight(8.0, unsafe { NSFontWeightSemibold });
    let color = NSColor::colorWithWhite_alpha(1.0, 0.7);
    // SAFETY: the attribute keys are AppKit constants paired with values of the expected types.
    let attributes = unsafe {
        NSDictionary::<objc2_foundation::NSAttributedStringKey, AnyObject>::from_slices(
            &[NSFontAttributeName, NSForegroundColorAttributeName],
            &[font.as_ref(), color.as_ref()],
        )
    };
    for (letter, bearing) in [("N", 0.0), ("E", 90.0), ("S", 180.0), ("W", 270.0)] {
        let text = NSString::from_str(letter);
        // SAFETY: `attributes` maps attribute names to a font and a colour.
        let size = unsafe { text.sizeWithAttributes(Some(&attributes)) };
        let at = point(bearing, radius - 13.0);
        // SAFETY: as above.
        unsafe {
            text.drawAtPoint_withAttributes(
                NSPoint::new(at.x - size.width / 2.0, at.y - size.height / 2.0),
                Some(&attributes),
            );
        };
    }
    // The arrow points where the wind is going: from `degrees` towards the opposite bearing.
    let tail = point(degrees, radius - 6.0);
    let head = point(degrees + 180.0, radius - 6.0);
    let shaft = NSBezierPath::bezierPath();
    shaft.moveToPoint(tail);
    shaft.lineToPoint(head);
    shaft.setLineWidth(2.5);
    shaft.setLineCapStyle(NSLineCapStyle::Round);
    NSColor::whiteColor().setStroke();
    shaft.stroke();
    let direction = (degrees + 180.0).to_radians();
    let tip = NSBezierPath::bezierPath();
    let back = |offset: f64| {
        let angle = PI / 2.0 - direction + PI + offset;
        NSPoint::new(head.x + angle.cos() * 9.0, head.y + angle.sin() * 9.0)
    };
    tip.moveToPoint(head);
    tip.lineToPoint(back(0.45));
    tip.lineToPoint(back(-0.45));
    tip.closePath();
    NSColor::whiteColor().setFill();
    tip.fill();
    let hub = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
        NSPoint::new(tail.x - 3.0, tail.y - 3.0),
        NSSize::new(6.0, 6.0),
    ));
    hub.fill();
}

fn draw_bars(bounds: NSRect, values: &[f64; BAR_COUNT]) {
    let peak = values.iter().copied().fold(1.0_f64, f64::max);
    #[allow(clippy::cast_precision_loss, reason = "a dozen bars")]
    let slot = bounds.size.width / BAR_COUNT as f64;
    let width = (slot * 0.55).min(12.0);
    let baseline = bounds.origin.y + 4.0;
    let line = NSBezierPath::bezierPath();
    line.moveToPoint(NSPoint::new(bounds.origin.x, baseline));
    line.lineToPoint(NSPoint::new(bounds.origin.x + bounds.size.width, baseline));
    line.setLineWidth(1.0);
    NSColor::colorWithWhite_alpha(1.0, 0.25).setStroke();
    line.stroke();
    for (index, value) in values.iter().enumerate() {
        #[allow(clippy::cast_precision_loss, reason = "a dozen bars")]
        let x = bounds.origin.x + slot * (index as f64 + 0.5) - width / 2.0;
        let height = (value / peak * (bounds.size.height - 10.0)).max(2.0);
        let bar = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            NSRect::new(NSPoint::new(x, baseline + 1.0), NSSize::new(width, height)),
            width / 3.0,
            width / 3.0,
        );
        p3([0.35, 0.7, 1.0], if *value > 0.0 { 0.9 } else { 0.3 }).setFill();
        bar.fill();
    }
}

fn draw_dial(bounds: NSRect, fraction: f64) {
    let radius = bounds.size.width.min(bounds.size.height * 1.4) / 2.0 - 4.0;
    let center = NSPoint::new(
        bounds.origin.x + bounds.size.width / 2.0,
        bounds.origin.y + radius * 0.45 + 4.0,
    );
    let start = 210.0;
    let sweep = 240.0;
    for tick in 0..=40 {
        let angle = (start - sweep * f64::from(tick) / 40.0).to_radians();
        let inner = radius - if tick % 10 == 0 { 8.0 } else { 4.0 };
        let path = NSBezierPath::bezierPath();
        path.moveToPoint(NSPoint::new(
            center.x + angle.cos() * inner,
            center.y + angle.sin() * inner,
        ));
        path.lineToPoint(NSPoint::new(
            center.x + angle.cos() * radius,
            center.y + angle.sin() * radius,
        ));
        path.setLineWidth(1.2);
        NSColor::colorWithWhite_alpha(1.0, if tick % 10 == 0 { 0.7 } else { 0.3 }).setStroke();
        path.stroke();
    }
    let angle = (start - sweep * fraction.clamp(0.0, 1.0)).to_radians();
    let needle = NSBezierPath::bezierPath();
    needle.moveToPoint(center);
    needle.lineToPoint(NSPoint::new(
        center.x + angle.cos() * (radius - 10.0),
        center.y + angle.sin() * (radius - 10.0),
    ));
    needle.setLineWidth(3.0);
    needle.setLineCapStyle(NSLineCapStyle::Round);
    NSColor::whiteColor().setStroke();
    needle.stroke();
    let hub = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
        NSPoint::new(center.x - 4.0, center.y - 4.0),
        NSSize::new(8.0, 8.0),
    ));
    NSColor::whiteColor().setFill();
    hub.fill();
}

#[cfg(test)]
mod tests {
    use super::{TEMPERATURE_RAMP, interpolate};

    #[test]
    fn ramp_interpolates_and_clamps() {
        assert_eq!(interpolate(&TEMPERATURE_RAMP, -40.0), TEMPERATURE_RAMP[0].1);
        assert_eq!(interpolate(&TEMPERATURE_RAMP, 99.0), TEMPERATURE_RAMP[6].1);
        let midway = interpolate(&TEMPERATURE_RAMP, -5.0);
        assert!((midway[0] - 0.40).abs() < 1e-9);
    }
}
