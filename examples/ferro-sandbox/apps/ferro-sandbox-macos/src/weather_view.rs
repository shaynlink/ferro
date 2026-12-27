//! Native forecast page for the project's weather service.
//!
//! Layers, back to front:
//! 1. a Metal sky ([`SkyView`]) animated from the current conditions;
//! 2. a scroll view running under the toolbar (scroll-edge effect) with a large header;
//! 3. Liquid Glass cards (`NSGlassEffectView`): hourly forecast with a Core Animation chart, ten
//!    days with temperature-coloured ranges, a `MapKit` precipitation radar, and nine metric tiles
//!    with native gauges.
//!
//! The page always uses the dark appearance so text stays legible over the sky. Quantities are
//! formatted by Foundation, following the user's locale and preferred units.

use std::cell::Cell;
use std::time::Duration;

use dispatch2::{DispatchQueue, MainThreadBound};
use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSBezierPath, NSColor,
    NSFont, NSFontWeightMedium, NSFontWeightSemibold, NSFontWeightThin, NSGlassEffectView,
    NSGradient, NSImageSymbolConfiguration, NSImageView, NSLayoutAttribute,
    NSLayoutConstraintOrientation, NSScrollView, NSShadow, NSStackView, NSStackViewDistribution,
    NSTextAlignment, NSTextField, NSUserInterfaceLayoutOrientation, NSView,
};
use objc2_foundation::{
    MainThreadMarker, NSDate, NSDateFormatter, NSDateFormatterStyle, NSEdgeInsets, NSLocale,
    NSMeasurement, NSMeasurementFormatter, NSMeasurementFormatterUnitOptions, NSNumber,
    NSNumberFormatter, NSNumberFormatterStyle, NSPoint, NSRect, NSSize, NSTimeZone, NSUnitLength,
    NSUnitPressure, NSUnitSpeed, NSUnitTemperature,
};
use ferro_sandbox_core::weather::{
    Condition, DailyForecast, Forecast, PROVIDER, RADAR_PROVIDER, WeatherState, uv_category,
};

use crate::charts::{
    AIR_SCALE, BAR_COUNT, ChartPoint, Gauge, GaugeView, HUMIDITY_SCALE, HourlyChart,
    TEMPERATURE_SPAN, UV_SCALE, VISIBILITY_SCALE, temperature_color, temperature_scale,
};
use crate::sky::{SkyParams, SkyView};
use crate::views::{activate, constrained, fill, label, ns, stack, symbol, wrapping_label};
use crate::weather_map::WeatherMap;

/// Hours shown in the hourly card.
const HOURS: usize = 12;
/// Days shown in the daily card.
const DAYS: usize = 10;
/// Widest readable column for the cards.
const COLUMN_WIDTH: f64 = 700.0;
/// Precipitation chances below this percentage are not worth showing.
const NOTABLE_PRECIPITATION: f64 = 20.0;
/// Pressure range covered by the barometer dial, in hectopascals.
const PRESSURE_RANGE: (f64, f64) = (960.0, 1050.0);

/// SF Symbol for a condition, using night variants after sunset.
pub const fn condition_symbol(condition: Condition, is_day: bool) -> &'static str {
    match (condition, is_day) {
        (Condition::Clear, true) => "sun.max.fill",
        (Condition::Clear, false) => "moon.stars.fill",
        (Condition::PartlyCloudy, true) => "cloud.sun.fill",
        (Condition::PartlyCloudy, false) => "cloud.moon.fill",
        (Condition::Cloudy, _) => "cloud.fill",
        (Condition::Fog, _) => "cloud.fog.fill",
        (Condition::Drizzle, _) => "cloud.drizzle.fill",
        (Condition::Rain, _) => "cloud.rain.fill",
        (Condition::FreezingRain, _) => "cloud.sleet.fill",
        (Condition::Snow, _) => "cloud.snow.fill",
        (Condition::Showers, _) => "cloud.heavyrain.fill",
        (Condition::Thunderstorm, _) => "cloud.bolt.rain.fill",
    }
}

/// Shader inputs describing the sky for the current conditions.
#[allow(
    clippy::cast_possible_truncation,
    reason = "GPU uniforms are single precision"
)]
fn sky_params(forecast: &Forecast) -> SkyParams {
    let current = &forecast.current;
    let sun_progress = forecast
        .today()
        .and_then(|today| today.daylight_progress(&current.time))
        .unwrap_or(if current.is_day { 0.5 } else { -0.5 });
    let (rain, snow) = match current.condition {
        Condition::Drizzle => (0.35, 0.0),
        Condition::Rain | Condition::FreezingRain => (0.75, 0.0),
        Condition::Showers => (0.6, 0.0),
        Condition::Thunderstorm => (1.0, 0.0),
        Condition::Snow => (0.0, 0.85),
        _ => (0.0, 0.0),
    };
    let base_cover = match current.condition {
        Condition::Clear => 0.1,
        Condition::PartlyCloudy => 0.45,
        _ => 0.9,
    };
    SkyParams {
        sun_progress: sun_progress as f32,
        cloud_cover: current
            .cloud_cover
            .map_or(base_cover, |cover| cover / 100.0) as f32,
        rain,
        snow,
        storm: if current.condition == Condition::Thunderstorm {
            1.0
        } else {
            0.0
        },
        fog: if current.condition == Condition::Fog {
            0.7
        } else {
            0.0
        },
        is_day: if current.is_day { 1.0 } else { 0.0 },
    }
}

/// Locale-aware formatters, created once.
pub struct WeatherFormat {
    temperature: Retained<NSMeasurementFormatter>,
    measurement: Retained<NSMeasurementFormatter>,
    /// Converts to the locale's preferred unit without rescaling (hPa, mbar or inHg).
    preferred: Retained<NSMeasurementFormatter>,
    percent: Retained<NSNumberFormatter>,
    parse_hour: Retained<NSDateFormatter>,
    parse_day: Retained<NSDateFormatter>,
    hour: Retained<NSDateFormatter>,
    weekday: Retained<NSDateFormatter>,
    local_clock: Retained<NSDateFormatter>,
    clock: Retained<NSDateFormatter>,
}

/// Drops a measurement's unit type parameter, as `NSMeasurementFormatter` expects.
fn erase_unit<U: Message>(measurement: Retained<NSMeasurement<U>>) -> Retained<NSMeasurement> {
    // SAFETY: the type parameter is a compile-time marker; the Objective-C object is unchanged.
    unsafe { Retained::cast_unchecked(measurement) }
}

/// Rounding turns small negative temperatures into `-0°`; zero carries no sign.
fn without_negative_zero(text: String) -> String {
    for minus in ['-', '\u{2212}'] {
        if let Some(rest) = text.strip_prefix(minus)
            && let Some(after_zero) = rest.strip_prefix('0')
            && !after_zero
                .starts_with(|next: char| next.is_ascii_digit() || next == '.' || next == ',')
        {
            return rest.to_owned();
        }
    }
    text
}

impl WeatherFormat {
    pub fn new() -> Self {
        let temperature = NSMeasurementFormatter::new();
        temperature.setUnitStyle(objc2_foundation::NSFormattingUnitStyle::Short);
        temperature.numberFormatter().setMaximumFractionDigits(0);
        let measurement = NSMeasurementFormatter::new();
        measurement.setUnitOptions(NSMeasurementFormatterUnitOptions::NaturalScale);
        measurement.numberFormatter().setMaximumFractionDigits(1);
        let preferred = NSMeasurementFormatter::new();
        preferred.numberFormatter().setMaximumFractionDigits(0);
        let percent = NSNumberFormatter::new();
        percent.setNumberStyle(NSNumberFormatterStyle::PercentStyle);
        let posix = NSLocale::localeWithLocaleIdentifier(&ns("en_US_POSIX"));
        let parser = |format: &str| {
            let formatter = NSDateFormatter::new();
            formatter.setLocale(Some(&posix));
            formatter.setDateFormat(Some(&ns(format)));
            formatter
        };
        let template = |template: &str| {
            let formatter = NSDateFormatter::new();
            formatter.setLocalizedDateFormatFromTemplate(&ns(template));
            formatter
        };
        let short_time = || {
            let formatter = NSDateFormatter::new();
            formatter.setTimeStyle(NSDateFormatterStyle::ShortStyle);
            formatter
        };
        Self {
            temperature,
            measurement,
            preferred,
            percent,
            parse_hour: parser("yyyy-MM-dd'T'HH:mm"),
            parse_day: parser("yyyy-MM-dd"),
            hour: template("j"),
            weekday: template("EEE"),
            local_clock: short_time(),
            clock: short_time(),
        }
    }

    /// Temperature given in Celsius, in the user's preferred unit, e.g. `9°`.
    pub fn temperature(&self, celsius: f64) -> String {
        let measurement = erase_unit(
            NSMeasurement::<NSUnitTemperature>::initWithDoubleValue_unit(
                NSMeasurement::alloc(),
                celsius,
                &NSUnitTemperature::celsius(),
            ),
        );
        // SAFETY: the measurement's unit is an `NSUnitTemperature`, a dimension of `NSUnit`.
        without_negative_zero(
            unsafe { self.temperature.stringFromMeasurement(&measurement) }.to_string(),
        )
    }

    fn format(&self, measurement: &NSMeasurement) -> String {
        // SAFETY: every measurement built here uses an `NSDimension` unit.
        unsafe { self.measurement.stringFromMeasurement(measurement) }.to_string()
    }

    /// Speed given in km/h, in the user's preferred unit.
    pub fn speed(&self, kilometres_per_hour: f64) -> String {
        self.format(&erase_unit(
            NSMeasurement::<NSUnitSpeed>::initWithDoubleValue_unit(
                NSMeasurement::alloc(),
                kilometres_per_hour,
                &NSUnitSpeed::kilometersPerHour(),
            ),
        ))
    }

    fn length(&self, value: f64, unit: &NSUnitLength) -> String {
        self.format(&erase_unit(
            NSMeasurement::<NSUnitLength>::initWithDoubleValue_unit(
                NSMeasurement::alloc(),
                value,
                unit,
            ),
        ))
    }

    fn pressure(&self, hectopascals: f64) -> String {
        let measurement = erase_unit(NSMeasurement::<NSUnitPressure>::initWithDoubleValue_unit(
            NSMeasurement::alloc(),
            hectopascals,
            &NSUnitPressure::hectopascals(),
        ));
        // SAFETY: the measurement's unit is an `NSUnitPressure`, a dimension of `NSUnit`.
        unsafe { self.preferred.stringFromMeasurement(&measurement) }.to_string()
    }

    /// Percentage given on a 0–100 scale.
    pub fn percent(&self, value: f64) -> String {
        self.percent
            .stringFromNumber(&NSNumber::numberWithDouble(value / 100.0))
            .map_or_else(|| format!("{value:.0}%"), |text| text.to_string())
    }

    fn parse(&self, time: &str) -> Option<Retained<NSDate>> {
        self.parse_hour.dateFromString(&ns(time))
    }

    /// Hour label for a provider-local `YYYY-MM-DDTHH:MM` time.
    fn hour(&self, time: &str) -> String {
        self.parse(time).map_or_else(
            || time.get(11..13).unwrap_or(time).to_owned(),
            |date| self.hour.stringFromDate(&date).to_string(),
        )
    }

    /// Wall-clock time for a provider-local `YYYY-MM-DDTHH:MM` time.
    fn local_time(&self, time: &str) -> String {
        self.parse(time).map_or_else(
            || time.get(11..).unwrap_or(time).to_owned(),
            |date| self.local_clock.stringFromDate(&date).to_string(),
        )
    }

    /// Abbreviated weekday for a provider-local `YYYY-MM-DD` date.
    fn weekday(&self, date: &str) -> String {
        self.parse_day.dateFromString(&ns(date)).map_or_else(
            || date.to_owned(),
            |parsed| self.weekday.stringFromDate(&parsed).to_string(),
        )
    }

    /// The user's local wall-clock time of a UNIX instant.
    fn clock(&self, unix_seconds: f64) -> String {
        self.clock
            .stringFromDate(&NSDate::dateWithTimeIntervalSince1970(unix_seconds))
            .to_string()
    }

    /// Interprets provider times in the forecast location's time zone.
    fn use_time_zone(&self, identifier: &str) {
        let zone = NSTimeZone::timeZoneWithName(&ns(identifier));
        for formatter in [
            &self.parse_hour,
            &self.parse_day,
            &self.hour,
            &self.weekday,
            &self.local_clock,
        ] {
            formatter.setTimeZone(zone.as_deref());
        }
    }
}

/// Low, high, and the period's extremes, all in Celsius.
#[derive(Clone, Copy, Default)]
struct Span {
    low: f64,
    high: f64,
    floor: f64,
    ceiling: f64,
}

impl Span {
    /// Horizontal position of `value` within the period's range, from 0 to 1.
    fn fraction(self, value: f64) -> f64 {
        let width = self.ceiling - self.floor;
        if width <= f64::EPSILON {
            0.5
        } else {
            ((value - self.floor) / width).clamp(0.0, 1.0)
        }
    }
}

define_class!(
    /// Temperature range capsule placing a day's low and high within the period's extremes,
    /// coloured from the low's temperature to the high's.
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<Span>]
    struct RangeBar;

    impl RangeBar {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let thickness = 5.0;
            let y = bounds.origin.y + (bounds.size.height - thickness) / 2.0;
            let track = NSRect::new(NSPoint::new(bounds.origin.x, y), NSSize::new(bounds.size.width, thickness));
            NSColor::colorWithWhite_alpha(1.0, 0.18).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(track, thickness / 2.0, thickness / 2.0).fill();

            let span = self.ivars().get();
            let start = bounds.size.width * span.fraction(span.low);
            let end = (bounds.size.width * span.fraction(span.high)).max(start + thickness);
            let filled = NSRect::new(NSPoint::new(bounds.origin.x + start, y), NSSize::new(end - start, thickness));
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(filled, thickness / 2.0, thickness / 2.0);
            if let Some(gradient) = NSGradient::initWithStartingColor_endingColor(
                NSGradient::alloc(),
                &temperature_color(span.low),
                &temperature_color(span.high),
            ) {
                gradient.drawInBezierPath_angle(&path, 0.0);
            }
        }
    }
);

impl RangeBar {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: NSView's `init` fully initialises the view once the ivars are set.
        unsafe {
            msg_send![
                super(Self::alloc(mtm).set_ivars(Cell::new(Span::default()))),
                init
            ]
        }
    }

    fn show(&self, span: Span) {
        self.ivars().set(span);
        self.setNeedsDisplay(true);
    }
}

define_class!(
    /// Top-left-origin document view, as `NSScrollView` expects for content that starts at the top.
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    struct FlippedView;

    impl FlippedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

fn medium(size: f64) -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(size, unsafe { NSFontWeightMedium })
}

fn semibold(size: f64) -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(size, unsafe { NSFontWeightSemibold })
}

fn white(alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithWhite_alpha(1.0, alpha)
}

fn centered(
    text: &str,
    font: &NSFont,
    color: &NSColor,
    mtm: MainThreadMarker,
) -> Retained<NSTextField> {
    let field = label(text, font, color, mtm);
    field.setAlignment(NSTextAlignment::Center);
    field
}

/// Soft shadow that keeps header text legible over bright skies.
fn lift(view: &NSView) {
    let shadow = NSShadow::new();
    shadow.setShadowBlurRadius(10.0);
    shadow.setShadowOffset(NSSize::new(0.0, -1.0));
    shadow.setShadowColor(Some(&NSColor::colorWithWhite_alpha(0.0, 0.35)));
    view.setShadow(Some(&shadow));
}

fn weather_image(point_size: f64, mtm: MainThreadMarker) -> Retained<NSImageView> {
    let image = NSImageView::new(mtm);
    let size = NSImageSymbolConfiguration::configurationWithPointSize_weight(point_size, unsafe {
        NSFontWeightMedium
    });
    image.setSymbolConfiguration(Some(&size.configurationByApplyingConfiguration(
        &NSImageSymbolConfiguration::configurationPreferringMulticolor(),
    )));
    activate(&[
        image
            .widthAnchor()
            .constraintEqualToConstant(point_size * 1.5),
        image
            .heightAnchor()
            .constraintEqualToConstant(point_size * 1.3),
    ]);
    image
}

fn fixed_width(view: &NSView, width: f64) {
    activate(&[view.widthAnchor().constraintEqualToConstant(width)]);
}

/// Small uppercase caption with a leading symbol, as used by system cards.
fn caption(
    text: &str,
    glyph: &str,
    mtm: MainThreadMarker,
) -> (Retained<NSStackView>, Retained<NSTextField>) {
    let image = NSImageView::new(mtm);
    image.setImage(symbol(glyph).as_deref());
    image.setContentTintColor(Some(&white(0.6)));
    image.setSymbolConfiguration(Some(
        &NSImageSymbolConfiguration::configurationWithPointSize_weight(11.0, unsafe {
            NSFontWeightSemibold
        }),
    ));
    let title = label(&text.to_uppercase(), &semibold(11.0), &white(0.6), mtm);
    let row = stack(
        &[image.as_ref(), title.as_ref()],
        NSUserInterfaceLayoutOrientation::Horizontal,
        5.0,
        mtm,
    );
    (row, title)
}

define_class!(
    /// Glass platter that scrolls under the toolbar without capturing its clicks.
    ///
    /// Glass is composited above ordinary content, so a platter scrolled beneath the toolbar
    /// would otherwise win hit-testing over the toolbar's own controls.
    #[unsafe(super = NSGlassEffectView)]
    #[thread_kind = MainThreadOnly]
    struct ContentGlassView;

    impl ContentGlassView {
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            if self.is_under_toolbar(point) {
                None
            } else {
                // SAFETY: forwards to NSView's implementation with the same signature.
                unsafe { msg_send![super(self), hitTest: point] }
            }
        }
    }
);

impl ContentGlassView {
    /// Whether `point`, in the superview's coordinates, lies above the window's content area.
    fn is_under_toolbar(&self, point: NSPoint) -> bool {
        // SAFETY: reading the superview of a view that is being hit-tested inside it.
        let superview = unsafe { self.superview() };
        let (Some(window), Some(superview)) = (self.window(), superview) else {
            return false;
        };
        let content = window.contentLayoutRect();
        superview.convertPoint_toView(point, None).y > content.origin.y + content.size.height
    }
}

/// Liquid Glass platter holding one group of forecast content.
fn glass_card(content: &NSView, mtm: MainThreadMarker) -> Retained<NSView> {
    // SAFETY: `ContentGlassView` adds no ivars, so the glass view's `init` fully initialises it.
    let glass: Retained<ContentGlassView> =
        unsafe { msg_send![super(ContentGlassView::alloc(mtm).set_ivars(())), init] };
    glass.setCornerRadius(22.0);
    let padded = NSView::new(mtm);
    constrained(&content);
    padded.addSubview(content);
    activate(&[
        content
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&padded.leadingAnchor(), 16.0),
        content
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&padded.trailingAnchor(), -16.0),
        content
            .topAnchor()
            .constraintEqualToAnchor_constant(&padded.topAnchor(), 14.0),
        content
            .bottomAnchor()
            .constraintEqualToAnchor_constant(&padded.bottomAnchor(), -14.0),
    ]);
    glass.setContentView(Some(&padded));
    constrained(&padded);
    activate(&[
        padded
            .leadingAnchor()
            .constraintEqualToAnchor(&glass.leadingAnchor()),
        padded
            .trailingAnchor()
            .constraintEqualToAnchor(&glass.trailingAnchor()),
        padded
            .topAnchor()
            .constraintEqualToAnchor(&glass.topAnchor()),
        padded
            .bottomAnchor()
            .constraintEqualToAnchor(&glass.bottomAnchor()),
    ]);
    Retained::into_super(Retained::into_super(glass))
}

/// Makes `child` as wide as the readable column of `parent`: up to [`COLUMN_WIDTH`], narrower
/// when the column is. The preference sits below the window's resize priority, so the page never
/// limits how wide the window can grow.
fn readable_width(child: &NSView, parent: &NSView) {
    constrained(&child);
    let preferred = child.widthAnchor().constraintEqualToConstant(COLUMN_WIDTH);
    preferred.setPriority(490.0);
    activate(&[
        preferred,
        child
            .widthAnchor()
            .constraintLessThanOrEqualToConstant(COLUMN_WIDTH),
        child
            .widthAnchor()
            .constraintLessThanOrEqualToAnchor_constant(&parent.widthAnchor(), -56.0),
    ]);
}

fn vertical(views: &[&NSView], spacing: f64, mtm: MainThreadMarker) -> Retained<NSStackView> {
    let column = stack(
        views,
        NSUserInterfaceLayoutOrientation::Vertical,
        spacing,
        mtm,
    );
    column.setAlignment(NSLayoutAttribute::Leading);
    column
}

/// Makes each of `views` as wide as `container`.
fn full_width(views: &[&NSView], container: &NSView) {
    for view in views {
        activate(&[view
            .widthAnchor()
            .constraintEqualToAnchor(&container.widthAnchor())]);
    }
}

struct HourColumn {
    view: Retained<NSStackView>,
    time: Retained<NSTextField>,
    image: Retained<NSImageView>,
    temperature: Retained<NSTextField>,
}

struct DayRow {
    view: Retained<NSStackView>,
    day: Retained<NSTextField>,
    image: Retained<NSImageView>,
    precipitation: Retained<NSTextField>,
    low: Retained<NSTextField>,
    range: Retained<RangeBar>,
    high: Retained<NSTextField>,
}

impl HourColumn {
    fn new(mtm: MainThreadMarker) -> Self {
        let time = centered("", &semibold(12.0), &white(0.75), mtm);
        let image = weather_image(18.0, mtm);
        let temperature = centered("", &medium(15.0), &NSColor::whiteColor(), mtm);
        let view = stack(
            &[time.as_ref(), image.as_ref(), temperature.as_ref()],
            NSUserInterfaceLayoutOrientation::Vertical,
            8.0,
            mtm,
        );
        view.setAlignment(NSLayoutAttribute::CenterX);
        HourColumn {
            view,
            time,
            image,
            temperature,
        }
    }
}

impl DayRow {
    fn new(mtm: MainThreadMarker) -> Self {
        let day = label("", &medium(15.0), &NSColor::whiteColor(), mtm);
        let image = weather_image(17.0, mtm);
        let precipitation = label("", &semibold(12.0), &NSColor::systemCyanColor(), mtm);
        let low = label("", &medium(15.0), &white(0.6), mtm);
        let range = RangeBar::new(mtm);
        let high = label("", &medium(15.0), &NSColor::whiteColor(), mtm);
        low.setAlignment(NSTextAlignment::Right);
        high.setAlignment(NSTextAlignment::Right);
        fixed_width(&day, 64.0);
        fixed_width(&precipitation, 44.0);
        fixed_width(&low, 48.0);
        fixed_width(&high, 48.0);
        activate(&[
            range.heightAnchor().constraintEqualToConstant(14.0),
            range
                .widthAnchor()
                .constraintGreaterThanOrEqualToConstant(60.0),
        ]);
        range.setContentHuggingPriority_forOrientation(
            1.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let view = stack(
            &[
                day.as_ref(),
                image.as_ref(),
                precipitation.as_ref(),
                low.as_ref(),
                range.as_ref(),
                high.as_ref(),
            ],
            NSUserInterfaceLayoutOrientation::Horizontal,
            8.0,
            mtm,
        );
        view.setDistribution(NSStackViewDistribution::Fill);
        DayRow {
            view,
            day,
            image,
            precipitation,
            low,
            range,
            high,
        }
    }
}

/// One metric platter: caption, headline value, native gauge, explanation.
struct Tile {
    view: Retained<NSView>,
    title: Retained<NSTextField>,
    value: Retained<NSTextField>,
    gauge: Retained<GaugeView>,
    note: Retained<NSTextField>,
}

impl Tile {
    fn new(title: &str, glyph: &str, mtm: MainThreadMarker) -> Self {
        let (heading, title) = caption(title, glyph, mtm);
        let value = label("", &medium(26.0), &NSColor::whiteColor(), mtm);
        let gauge = GaugeView::new(mtm);
        activate(&[gauge.heightAnchor().constraintEqualToConstant(70.0)]);
        let note = wrapping_label("", &NSFont::systemFontOfSize(12.0), &white(0.75), mtm);
        note.setAlignment(NSTextAlignment::Left);
        let body = vertical(
            &[
                heading.as_ref(),
                value.as_ref(),
                gauge.as_ref(),
                note.as_ref(),
            ],
            6.0,
            mtm,
        );
        full_width(&[gauge.as_ref(), note.as_ref()], &body);
        let view = glass_card(&body, mtm);
        activate(&[view
            .heightAnchor()
            .constraintGreaterThanOrEqualToConstant(190.0)]);
        Self {
            view,
            title,
            value,
            gauge,
            note,
        }
    }

    fn show(&self, value: &str, gauge: Option<Gauge>, note: &str) {
        self.value.setStringValue(&ns(value));
        self.gauge.show(gauge);
        self.note.setStringValue(&ns(note));
    }
}

struct Tiles {
    uv: Tile,
    sun: Tile,
    wind: Tile,
    precipitation: Tile,
    feels_like: Tile,
    humidity: Tile,
    visibility: Tile,
    pressure: Tile,
    air: Tile,
}

impl Tiles {
    fn new(mtm: MainThreadMarker) -> Self {
        Self {
            uv: Tile::new("UV Index", "sun.max", mtm),
            sun: Tile::new("Sunset", "sunset", mtm),
            wind: Tile::new("Wind", "wind", mtm),
            precipitation: Tile::new("Precipitation", "drop", mtm),
            feels_like: Tile::new("Feels Like", "thermometer.medium", mtm),
            humidity: Tile::new("Humidity", "humidity", mtm),
            visibility: Tile::new("Visibility", "eye", mtm),
            pressure: Tile::new("Pressure", "gauge.with.dots.needle.33percent", mtm),
            air: Tile::new("Air Quality", "aqi.medium", mtm),
        }
    }

    fn grid(&self, mtm: MainThreadMarker) -> Retained<NSStackView> {
        let rows = [
            [&self.uv, &self.sun, &self.wind],
            [&self.precipitation, &self.feels_like, &self.humidity],
            [&self.visibility, &self.pressure, &self.air],
        ]
        .map(|row| {
            let row = stack(
                &row.map(|tile| tile.view.as_ref()),
                NSUserInterfaceLayoutOrientation::Horizontal,
                12.0,
                mtm,
            );
            row.setDistribution(NSStackViewDistribution::FillEqually);
            row.setAlignment(NSLayoutAttribute::Top);
            row
        });
        let views = rows.each_ref().map(|row| -> &NSView { row.as_ref() });
        let grid = vertical(&views, 12.0, mtm);
        full_width(&views, &grid);
        grid
    }
}

/// Large centred summary at the top of the page.
struct Header {
    view: Retained<NSStackView>,
    location: Retained<NSTextField>,
    temperature: Retained<NSTextField>,
    condition: Retained<NSTextField>,
    range: Retained<NSTextField>,
    status: Retained<NSTextField>,
}

impl Header {
    fn new(mtm: MainThreadMarker) -> Self {
        let location = centered("", &medium(30.0), &NSColor::whiteColor(), mtm);
        let thin = NSFont::systemFontOfSize_weight(84.0, unsafe { NSFontWeightThin });
        let temperature = centered("", &thin, &NSColor::whiteColor(), mtm);
        let condition = centered("", &medium(18.0), &white(0.85), mtm);
        let range = centered("", &medium(16.0), &NSColor::whiteColor(), mtm);
        let status = centered("", &NSFont::systemFontOfSize(11.0), &white(0.6), mtm);
        let view = stack(
            &[
                location.as_ref(),
                temperature.as_ref(),
                condition.as_ref(),
                range.as_ref(),
                status.as_ref(),
            ],
            NSUserInterfaceLayoutOrientation::Vertical,
            2.0,
            mtm,
        );
        view.setAlignment(NSLayoutAttribute::CenterX);
        view.setCustomSpacing_afterView(10.0, &range);
        lift(&view);
        Self {
            view,
            location,
            temperature,
            condition,
            range,
            status,
        }
    }
}

/// Next hours: conditions strip above the temperature chart.
struct HourlySection {
    card: Retained<NSView>,
    hours: Vec<HourColumn>,
    chart: Retained<HourlyChart>,
}

impl HourlySection {
    fn new(mtm: MainThreadMarker) -> Self {
        let hours = (0..HOURS).map(|_| HourColumn::new(mtm)).collect::<Vec<_>>();
        let strip = stack(
            &hours
                .iter()
                .map(|column| column.view.as_ref())
                .collect::<Vec<_>>(),
            NSUserInterfaceLayoutOrientation::Horizontal,
            0.0,
            mtm,
        );
        strip.setDistribution(NSStackViewDistribution::FillEqually);
        let chart = HourlyChart::new(mtm);
        activate(&[chart.heightAnchor().constraintEqualToConstant(120.0)]);
        let (title, _) = caption("Hourly Forecast", "clock", mtm);
        let body = vertical(&[title.as_ref(), strip.as_ref(), chart.as_ref()], 10.0, mtm);
        full_width(&[strip.as_ref(), chart.as_ref()], &body);
        Self {
            card: glass_card(&body, mtm),
            hours,
            chart,
        }
    }
}

/// Ten days with temperature ranges.
struct DailySection {
    card: Retained<NSView>,
    days: Vec<DayRow>,
}

impl DailySection {
    fn new(mtm: MainThreadMarker) -> Self {
        let days = (0..DAYS).map(|_| DayRow::new(mtm)).collect::<Vec<_>>();
        let rows = days
            .iter()
            .map(|row| -> &NSView { row.view.as_ref() })
            .collect::<Vec<_>>();
        let list = vertical(&rows, 10.0, mtm);
        full_width(&rows, &list);
        let (title, _) = caption("10-Day Forecast", "calendar", mtm);
        let body = vertical(&[title.as_ref(), list.as_ref()], 12.0, mtm);
        full_width(&[list.as_ref()], &body);
        Self {
            card: glass_card(&body, mtm),
            days,
        }
    }
}

/// Map of the place with the precipitation radar.
struct RadarSection {
    card: Retained<NSView>,
    map: WeatherMap,
    note: Retained<NSTextField>,
}

impl RadarSection {
    fn new(mtm: MainThreadMarker) -> Self {
        let map = WeatherMap::new(mtm);
        map.view.setWantsLayer(true);
        if let Some(layer) = map.view.layer() {
            layer.setCornerRadius(14.0);
            layer.setMasksToBounds(true);
        }
        activate(&[map.view.heightAnchor().constraintEqualToConstant(280.0)]);
        let note = label("", &NSFont::systemFontOfSize(11.0), &white(0.6), mtm);
        let (title, _) = caption("Precipitation Radar", "map", mtm);
        let body = vertical(
            &[title.as_ref(), map.view.as_ref(), note.as_ref()],
            10.0,
            mtm,
        );
        full_width(&[map.view.as_ref()], &body);
        Self {
            card: glass_card(&body, mtm),
            map,
            note,
        }
    }
}

/// Scroll view whose flipped document keeps `column` anchored to the top.
fn scrolling_page(column: &NSView, mtm: MainThreadMarker) -> Retained<NSScrollView> {
    let page = NSScrollView::new(mtm);
    page.setDrawsBackground(false);
    page.setHasVerticalScroller(true);
    page.setAutohidesScrollers(true);
    // SAFETY: `FlippedView` adds no ivars, so NSView's `init` fully initialises it.
    let document: Retained<FlippedView> =
        unsafe { msg_send![super(FlippedView::alloc(mtm).set_ivars(())), init] };
    fill(&document, column);
    page.setDocumentView(Some(&document));
    let clip = page.contentView();
    constrained(&*document);
    activate(&[
        document
            .topAnchor()
            .constraintEqualToAnchor(&clip.topAnchor()),
        document
            .leadingAnchor()
            .constraintEqualToAnchor(&clip.leadingAnchor()),
        document
            .widthAnchor()
            .constraintEqualToAnchor(&clip.widthAnchor()),
    ]);
    page
}

/// The forecast page shown in the detail column.
pub struct WeatherView {
    /// Container holding the sky and the scrolling page.
    pub view: Retained<NSView>,
    sky: Retained<SkyView>,
    page: Retained<NSScrollView>,
    header: Header,
    hourly: HourlySection,
    daily: DailySection,
    radar: RadarSection,
    tiles: Tiles,
    format: WeatherFormat,
}

impl WeatherView {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let header = Header::new(mtm);
        let hourly = HourlySection::new(mtm);
        let daily = DailySection::new(mtm);
        let radar = RadarSection::new(mtm);
        let tiles = Tiles::new(mtm);
        let grid = tiles.grid(mtm);
        let sections = [
            hourly.card.as_ref(),
            daily.card.as_ref(),
            radar.card.as_ref(),
            grid.as_ref(),
        ];
        let column = stack(
            &[&[header.view.as_ref()][..], &sections[..]].concat(),
            NSUserInterfaceLayoutOrientation::Vertical,
            16.0,
            mtm,
        );
        column.setAlignment(NSLayoutAttribute::CenterX);
        column.setCustomSpacing_afterView(28.0, &header.view);
        column.setEdgeInsets(NSEdgeInsets {
            top: 28.0,
            left: 28.0,
            bottom: 36.0,
            right: 28.0,
        });
        for section in sections {
            readable_width(section, &column);
        }
        let page = scrolling_page(&column, mtm);

        let sky = SkyView::new(mtm);
        sky.follow_scrolling(&page);
        let view = NSView::new(mtm);
        view.setAccessibilityIdentifier(Some(&ns("sandbox.weather")));
        fill(&view, &sky);
        fill(&view, &page);
        // SAFETY: the dark Aqua appearance name is provided by AppKit.
        let dark = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua });
        view.setAppearance(dark.as_deref());

        Self {
            view,
            sky,
            page,
            header,
            hourly,
            daily,
            radar,
            tiles,
            format: WeatherFormat::new(),
        }
    }

    /// Short temperature for sidebar badges and list rows.
    pub fn temperature_text(&self, celsius: f64) -> String {
        self.format.temperature(celsius)
    }

    /// Shows or hides the page; the sky only animates while visible.
    pub fn set_visible(&self, visible: bool) {
        let revealed = visible && self.view.isHidden();
        self.view.setHidden(!visible);
        self.sky.setHidden(!visible);
        if revealed {
            self.scroll_to_top();
        }
    }

    /// Shows the top of the forecast, just below the toolbar.
    ///
    /// The toolbar inset is only known once the window lays out the newly shown view, at the end
    /// of the current run-loop turn, so the scroll happens on the next turn of the main queue.
    fn scroll_to_top(&self) {
        let page = MainThreadBound::new(self.page.clone(), self.page.mtm());
        DispatchQueue::main().exec_async(move || {
            let mtm = MainThreadMarker::new().expect("the main queue runs on the main thread");
            let page = page.into_inner(mtm);
            let clip = page.contentView();
            clip.scrollToPoint(NSPoint::new(0.0, -page.contentInsets().top));
            page.reflectScrolledClipView(&clip);
        });
    }

    pub fn render(&self, weather: &WeatherState, forecast: &Forecast) {
        self.format.use_time_zone(&forecast.timezone);
        self.sky.set_params(sky_params(forecast));
        self.render_header(weather, forecast);
        self.render_hours(forecast);
        self.render_days(forecast);
        if let Some(location) = &weather.location {
            self.radar.map.show(location, forecast.radar.as_ref());
        }
        let note = forecast.radar.as_ref().map_or_else(
            || "Radar unavailable".to_owned(),
            |radar| {
                #[allow(
                    clippy::cast_precision_loss,
                    reason = "UNIX seconds fit an f64 exactly for centuries"
                )]
                let observed = self.format.clock(radar.observed_at as f64);
                format!("Radar by {RADAR_PROVIDER}, observed {observed}")
            },
        );
        self.radar.note.setStringValue(&ns(&note));
        self.render_tiles(forecast);
    }

    fn render_header(&self, weather: &WeatherState, forecast: &Forecast) {
        let format = &self.format;
        let current = &forecast.current;
        let name = weather
            .location
            .as_ref()
            .map_or("", |location| location.name.as_str());
        self.header.location.setStringValue(&ns(name));
        self.header
            .temperature
            .setStringValue(&ns(&format.temperature(current.temperature)));
        self.header
            .condition
            .setStringValue(&ns(current.condition.description()));
        let range = forecast.today().map_or_else(String::new, |today| {
            format!(
                "H:{}  L:{}",
                format.temperature(today.high),
                format.temperature(today.low)
            )
        });
        self.header.range.setStringValue(&ns(&range));
        let status = if weather.loading {
            "Updating…".to_owned()
        } else if let Some(error) = &weather.error {
            format!("Couldn’t update: {error}")
        } else {
            let fetched = format.clock(Duration::from_millis(forecast.fetched_at_ms).as_secs_f64());
            format!("Updated {fetched} · {PROVIDER}")
        };
        self.header.status.setStringValue(&ns(&status));
        let status_color = if weather.error.is_some() {
            NSColor::systemOrangeColor()
        } else {
            white(0.6)
        };
        self.header.status.setTextColor(Some(&status_color));
    }

    fn render_hours(&self, forecast: &Forecast) {
        let format = &self.format;
        for (index, column) in self.hourly.hours.iter().enumerate() {
            let hour = forecast.hourly.get(index);
            column.view.setHidden(hour.is_none());
            if let Some(hour) = hour {
                let time = if index == 0 {
                    "Now".to_owned()
                } else {
                    format.hour(&hour.time)
                };
                column.time.setStringValue(&ns(&time));
                column
                    .image
                    .setImage(symbol(condition_symbol(hour.condition, hour.is_day)).as_deref());
                column
                    .temperature
                    .setStringValue(&ns(&format.temperature(hour.temperature)));
            }
        }
        let points = forecast
            .hourly
            .iter()
            .take(HOURS)
            .map(|hour| ChartPoint {
                temperature: hour.temperature,
                precipitation_chance: hour.precipitation_chance.unwrap_or(0.0),
                label: format.temperature(hour.temperature),
            })
            .collect();
        self.hourly.chart.set_points(points);
    }

    fn render_days(&self, forecast: &Forecast) {
        let format = &self.format;
        let floor = forecast
            .daily
            .iter()
            .map(|day| day.low)
            .fold(f64::INFINITY, f64::min);
        let ceiling = forecast
            .daily
            .iter()
            .map(|day| day.high)
            .fold(f64::NEG_INFINITY, f64::max);
        for (index, row) in self.daily.days.iter().enumerate() {
            let day = forecast.daily.get(index);
            row.view.setHidden(day.is_none());
            if let Some(day) = day {
                let name = if index == 0 {
                    "Today".to_owned()
                } else {
                    format.weekday(&day.date)
                };
                row.day.setStringValue(&ns(&name));
                row.image
                    .setImage(symbol(condition_symbol(day.condition, true)).as_deref());
                let chance = day
                    .precipitation_chance
                    .filter(|chance| *chance >= NOTABLE_PRECIPITATION)
                    .map_or_else(String::new, |chance| format.percent(chance));
                row.precipitation.setStringValue(&ns(&chance));
                row.low.setStringValue(&ns(&format.temperature(day.low)));
                row.high.setStringValue(&ns(&format.temperature(day.high)));
                row.range.show(Span {
                    low: day.low,
                    high: day.high,
                    floor,
                    ceiling,
                });
            }
        }
    }

    fn render_tiles(&self, forecast: &Forecast) {
        let format = &self.format;
        let current = &forecast.current;
        let today = forecast.today();
        let tiles = &self.tiles;
        let unknown = "—";

        match current.uv_index {
            Some(uv) => tiles.uv.show(
                &format!("{uv:.0} {}", uv_category(uv)),
                Some(Gauge::Scale {
                    fraction: uv / 11.0,
                    stops: &UV_SCALE,
                }),
                &today
                    .and_then(|day| day.uv_index_max)
                    .map_or_else(String::new, |peak| {
                        format!("Peaks at {peak:.0} ({}) today.", uv_category(peak))
                    }),
            ),
            None => tiles.uv.show(unknown, None, "No UV data for this place."),
        }

        self.render_sun(forecast, today);

        let from = current.wind_direction.map_or_else(String::new, |degrees| {
            format!(" from the {}", compass_point(degrees))
        });
        let gusts = current.wind_gusts.map_or_else(
            || "Wind".to_owned(),
            |gusts| format!("Gusts up to {}", format.speed(gusts)),
        );
        tiles.wind.show(
            &format.speed(current.wind_speed),
            current
                .wind_direction
                .map(|degrees| Gauge::Compass { degrees }),
            &format!("{gusts}{from}."),
        );

        let today_total = today.and_then(|day| day.precipitation).unwrap_or(0.0);
        let upcoming = format.length(
            forecast.upcoming_precipitation(),
            &NSUnitLength::millimeters(),
        );
        let mut hourly = [0.0; BAR_COUNT];
        for (slot, hour) in hourly.iter_mut().zip(&forecast.hourly) {
            *slot = hour.precipitation.unwrap_or(0.0);
        }
        tiles.precipitation.show(
            &format.length(today_total, &NSUnitLength::millimeters()),
            Some(Gauge::Bars { values: hourly }),
            &format!("Today’s total. {upcoming} expected in the next 24 hours."),
        );

        let (coldest, hottest) = TEMPERATURE_SPAN;
        tiles.feels_like.show(
            &format.temperature(current.apparent_temperature),
            Some(Gauge::Scale {
                fraction: (current.apparent_temperature - coldest) / (hottest - coldest),
                stops: temperature_scale(),
            }),
            feels_like_note(
                current.temperature,
                current.apparent_temperature,
                current.wind_speed,
            ),
        );

        self.render_atmosphere_tiles(forecast);
    }

    /// Humidity, visibility, pressure and air quality.
    fn render_atmosphere_tiles(&self, forecast: &Forecast) {
        let format = &self.format;
        let current = &forecast.current;
        let tiles = &self.tiles;
        let unknown = "—";

        tiles.humidity.show(
            &format.percent(current.humidity),
            Some(Gauge::Scale {
                fraction: current.humidity / 100.0,
                stops: &HUMIDITY_SCALE,
            }),
            &current.dew_point.map_or_else(String::new, |dew| {
                format!("The dew point is {} right now.", format.temperature(dew))
            }),
        );

        match current.visibility {
            Some(metres) => tiles.visibility.show(
                &format.length(metres, &NSUnitLength::meters()),
                Some(Gauge::Scale {
                    fraction: metres / 20_000.0,
                    stops: &VISIBILITY_SCALE,
                }),
                visibility_note(metres),
            ),
            None => tiles.visibility.show(unknown, None, ""),
        }

        match current.pressure {
            Some(pressure) => {
                let (low, high) = PRESSURE_RANGE;
                tiles.pressure.show(
                    &format.pressure(pressure),
                    Some(Gauge::Dial {
                        fraction: (pressure - low) / (high - low),
                    }),
                    pressure_note(pressure),
                );
            }
            None => tiles.pressure.show(unknown, None, ""),
        }

        match &forecast.air_quality {
            Some(air) => {
                let particles = air
                    .pm2_5
                    .map_or_else(String::new, |pm| format!("PM2.5 {pm:.1} µg/m³. "));
                tiles.air.show(
                    &format!("{:.0} {}", air.european_aqi, air.category()),
                    Some(Gauge::Scale {
                        fraction: air.european_aqi / 100.0,
                        stops: &AIR_SCALE,
                    }),
                    &format!("{particles}European AQI."),
                );
            }
            None => tiles
                .air
                .show(unknown, None, "Air quality is unavailable for this place."),
        }
    }

    fn render_sun(&self, forecast: &Forecast, today: Option<&DailyForecast>) {
        let format = &self.format;
        let sun_tile = &self.tiles.sun;
        let Some(today) = today else {
            sun_tile.show("—", None, "");
            return;
        };
        let progress = today.daylight_progress(&forecast.current.time);
        let sunrise = today.sunrise.as_deref().map(|time| format.local_time(time));
        let sunset = today.sunset.as_deref().map(|time| format.local_time(time));
        let daytime = progress.is_some_and(|progress| (0.0..=1.0).contains(&progress));
        let after_sunset = progress.is_some_and(|progress| progress > 1.0);
        let (title, value, note) = if daytime {
            (
                "SUNSET",
                sunset,
                sunrise.map(|time| format!("Sunrise: {time}")),
            )
        } else {
            let next = if after_sunset {
                forecast.daily.get(1).and_then(|day| day.sunrise.as_deref())
            } else {
                today.sunrise.as_deref()
            };
            (
                "SUNRISE",
                next.map(|time| format.local_time(time)),
                sunset.map(|time| format!("Sunset: {time}")),
            )
        };
        sun_tile.title.setStringValue(&ns(title));
        sun_tile.show(
            value.as_deref().unwrap_or("—"),
            progress.map(|progress| Gauge::Sun { progress }),
            note.as_deref().unwrap_or(""),
        );
    }
}

fn compass_point(degrees: f64) -> &'static str {
    const POINTS: [&str; 8] = [
        "north",
        "northeast",
        "east",
        "southeast",
        "south",
        "southwest",
        "west",
        "northwest",
    ];
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the value is non-negative and reduced modulo 8"
    )]
    let index = ((degrees.rem_euclid(360.0) + 22.5) / 45.0) as usize % 8;
    POINTS[index]
}

fn feels_like_note(actual: f64, apparent: f64, wind: f64) -> &'static str {
    match apparent - actual {
        difference if difference.abs() < 2.0 => "Similar to the actual temperature.",
        difference if difference < 0.0 && wind >= 10.0 => "Wind is making it feel colder.",
        difference if difference < 0.0 => "Feels colder than the actual temperature.",
        _ => "Humidity is making it feel warmer.",
    }
}

fn visibility_note(metres: f64) -> &'static str {
    match metres {
        value if value >= 10_000.0 => "Perfectly clear view.",
        value if value >= 5_000.0 => "Clear view.",
        value if value >= 1_000.0 => "Haze is reducing visibility.",
        _ => "Fog is limiting visibility.",
    }
}

fn pressure_note(hectopascals: f64) -> &'static str {
    match hectopascals {
        value if value < 1000.0 => "Low pressure: unsettled weather is likely.",
        value if value > 1025.0 => "High pressure: settled weather is likely.",
        _ => "Normal pressure.",
    }
}

#[cfg(test)]
mod tests {
    use super::{compass_point, without_negative_zero};

    #[test]
    fn negative_zero_loses_its_sign_only() {
        assert_eq!(without_negative_zero("-0°".to_owned()), "0°");
        assert_eq!(without_negative_zero("\u{2212}0 °C".to_owned()), "0 °C");
        assert_eq!(without_negative_zero("-0,5 °C".to_owned()), "-0,5 °C");
        assert_eq!(without_negative_zero("-3°".to_owned()), "-3°");
    }

    #[test]
    fn bearings_map_to_compass_points() {
        assert_eq!(compass_point(356.0), "north");
        assert_eq!(compass_point(90.0), "east");
        assert_eq!(compass_point(200.0), "south");
        assert_eq!(compass_point(-45.0), "northwest");
    }
}
