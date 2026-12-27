//! Live visualizer of the Mac's sound output.
//!
//! A Metal canvas reads the latest [`AudioFrame`] from the capture tap on every display frame and
//! turns it into shader uniforms: spectrum, waveform, band energies, a beat pulse, a palette that
//! rotates with the music, and a slow loudness average for the background. Native controls float
//! on a Liquid Glass bar: a segmented control for the style, a slider for sensitivity and a level
//! meter. Reduce Motion calms the animation: no beat flashes and slower movement.

use std::cell::{Cell, OnceCell, RefCell};
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSColor, NSControlSize,
    NSFont, NSGlassEffectView, NSImageView, NSLayoutAttribute, NSLayoutGuide, NSLevelIndicator,
    NSLevelIndicatorStyle, NSSegmentSwitchTracking, NSSegmentedControl, NSSlider,
    NSUserInterfaceLayoutOrientation, NSView,
};
use objc2_foundation::{MainThreadMarker, NSArray};
use objc2_quartz_core::{CADisplayLink, CALayer};
use ferro_sandbox_audio::{AudioFrame, BANDS, WAVEFORM};
use ferro_sandbox_core::visualizer::{
    CaptureStatus, SENSITIVITY_RANGE, VisualizerState, VisualizerStyle,
};

use crate::audio_capture::AudioTap;
use crate::metal_canvas::{
    ShaderRenderer, display_link, headroom, is_on_screen, pace, reduce_motion,
};
use crate::views::{activate, constrained, fill, label, ns, stack, symbol};

/// Metal Shading Language source, compiled once at runtime by the system's Metal compiler.
const SHADER: &str = include_str!("visualizer.metal");
/// Music deserves smooth motion: full display rate, up to 60 fps.
const FRAMES_PER_SECOND: f32 = 60.0;
/// The visualizer is crisp, so it renders at the backing resolution.
const RENDER_SCALE: f64 = 1.0;
/// How long sound must stay silent before suggesting to play something.
const SILENCE_HINT_AFTER: Duration = Duration::from_secs(2);
/// How fast the scene follows the pointer, per second.
const POINTER_EASING: f32 = 4.0;
/// Farthest pointer offset taken into account, in shader units.
const POINTER_REACH: f32 = 0.6;
/// Loudness under which the output counts as silent.
const SILENCE_LEVEL: f32 = 0.02;

/// Mirrors `VisualizerUniforms` in `visualizer.metal`; field order and `repr(C)` keep the
/// layouts equal.
#[repr(C)]
#[derive(Clone, Copy)]
struct Uniforms {
    resolution: [f32; 2],
    focus: [f32; 2],
    pointer: [f32; 2],
    time: f32,
    level: f32,
    bass: f32,
    mid: f32,
    treble: f32,
    pulse: f32,
    style: f32,
    headroom: f32,
    hue: f32,
    energy: f32,
    bands: [f32; BANDS],
    wave: [f32; WAVEFORM],
}

/// Motion derived from the audio between frames.
#[derive(Clone, Copy)]
struct Motion {
    time: f32,
    pulse: f32,
    hue: f32,
    energy: f32,
    beats: u64,
    /// Smoothed pointer offset from the scene's centre, in shader units.
    pointer: [f32; 2],
    last_tick: Option<Instant>,
}

pub struct CanvasIvars {
    renderer: OnceCell<ShaderRenderer>,
    tap: Arc<AudioTap>,
    style: Cell<VisualizerStyle>,
    sensitivity: Cell<f32>,
    motion: Cell<Motion>,
    silent_since: Cell<Option<Instant>>,
    meter: OnceCell<Retained<NSLevelIndicator>>,
    hint: OnceCell<Retained<NSView>>,
    /// Visible part of the page, whose centre the scene is drawn around.
    area: OnceCell<Retained<NSLayoutGuide>>,
    /// Exists only while the view is in a window: the link retains its target.
    link: RefCell<Option<Retained<CADisplayLink>>>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = CanvasIvars]
    struct VisualizerCanvas;

    impl VisualizerCanvas {
        #[unsafe(method_id(makeBackingLayer))]
        fn make_backing_layer(&self) -> Retained<CALayer> {
            match self.ivars().renderer.get() {
                Some(renderer) => Retained::into_super(renderer.layer.clone()),
                None => CALayer::new(),
            }
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            if self.window().is_some() {
                self.install_link();
            } else if let Some(link) = self.ivars().link.borrow_mut().take() {
                link.invalidate();
            }
            self.update_link();
        }

        #[unsafe(method(setHidden:))]
        fn set_hidden(&self, hidden: bool) {
            // SAFETY: forwards to NSView's implementation with the same signature.
            let () = unsafe { msg_send![super(self), setHidden: hidden] };
            self.update_link();
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            // SAFETY: forwards to NSView's implementation with the same signature.
            let () = unsafe { msg_send![super(self), layout] };
            if let Some(renderer) = self.ivars().renderer.get() {
                renderer.fit(self, RENDER_SCALE);
            }
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn backing_changed(&self) {
            if let Some(renderer) = self.ivars().renderer.get() {
                renderer.fit(self, RENDER_SCALE);
            }
        }

        #[unsafe(method(step:))]
        fn step(&self, _link: &CADisplayLink) {
            self.render_frame();
        }
    }
);

impl VisualizerCanvas {
    fn new(tap: Arc<AudioTap>, mtm: MainThreadMarker) -> Retained<Self> {
        let ivars = CanvasIvars {
            renderer: OnceCell::new(),
            tap,
            style: Cell::new(VisualizerStyle::default()),
            sensitivity: Cell::new(1.0),
            motion: Cell::new(Motion {
                time: 0.0,
                pulse: 0.0,
                hue: 0.0,
                energy: 0.0,
                beats: 0,
                pointer: [0.0, 0.0],
                last_tick: None,
            }),
            silent_since: Cell::new(None),
            meter: OnceCell::new(),
            hint: OnceCell::new(),
            area: OnceCell::new(),
            link: RefCell::new(None),
        };
        match ShaderRenderer::new(SHADER, "visualizer_vertex", "visualizer_fragment") {
            Ok(renderer) => assert!(ivars.renderer.set(renderer).is_ok(), "renderer is set once"),
            Err(reason) => eprintln!("Ferro Sandbox: visualizer disabled: {reason}"),
        }
        // SAFETY: NSView's `init` fully initialises the view once the ivars are set.
        let this: Retained<Self> =
            unsafe { msg_send![super(Self::alloc(mtm).set_ivars(ivars)), init] };
        this.setWantsLayer(true);
        this
    }

    fn install_link(&self) {
        if self.ivars().link.borrow().is_some() || self.ivars().renderer.get().is_none() {
            return;
        }
        // SAFETY: `step:` takes the display link; the link is invalidated when the view leaves
        // its window.
        let link = unsafe { display_link(self, self, sel!(step:)) };
        *self.ivars().link.borrow_mut() = Some(link);
    }

    /// Runs the display link only while the visualizer is shown.
    fn update_link(&self) {
        if let Some(link) = self.ivars().link.borrow().as_ref() {
            let running = self.ivars().renderer.get().is_some()
                && self.window().is_some()
                && !self.isHiddenOrHasHiddenAncestor();
            pace(link, FRAMES_PER_SECOND, running);
        }
    }

    /// Advances beat pulse, palette and energy from `frame`, `elapsed` seconds after the last one.
    fn advance(&self, frame: &AudioFrame, elapsed: f32, calm: bool, pointer: [f32; 2]) -> Motion {
        let mut motion = self.ivars().motion.get();
        // The view eases towards the pointer rather than snapping to it.
        let follow = 1.0 - (-elapsed * POINTER_EASING).exp();
        for (current, target) in motion.pointer.iter_mut().zip(pointer) {
            *current += (target - *current) * follow;
        }
        let beat = frame.beats != motion.beats;
        motion.beats = frame.beats;
        motion.time += elapsed * if calm { 0.25 } else { 1.0 };
        motion.pulse = if beat && !calm {
            1.0
        } else {
            motion.pulse * (-elapsed * 6.0).exp()
        };
        motion.hue =
            (motion.hue + elapsed * (0.015 + frame.level * 0.08) + if beat { 0.04 } else { 0.0 })
                .fract();
        motion.energy += (frame.level - motion.energy) * (1.0 - (-elapsed / 1.5).exp());
        self.ivars().motion.set(motion);
        motion
    }

    fn render_frame(&self) {
        let Some(renderer) = self.ivars().renderer.get() else {
            return;
        };
        if !is_on_screen(self) {
            return;
        }
        let now = Instant::now();
        let mut motion = self.ivars().motion.get();
        let elapsed = motion
            .last_tick
            .map_or(0.0, |tick| now.duration_since(tick).as_secs_f32())
            .min(0.1);
        motion.last_tick = Some(now);
        self.ivars().motion.set(motion);

        let gain = self.ivars().sensitivity.get();
        let mut frame = self.ivars().tap.frame();
        for band in &mut frame.bands {
            *band = (*band * gain).min(1.0);
        }
        for value in [
            &mut frame.level,
            &mut frame.bass,
            &mut frame.mid,
            &mut frame.treble,
        ] {
            *value = (*value * gain).min(1.0);
        }
        let calm = reduce_motion();
        let focus = self.focus();
        let pointer = if calm {
            [0.0, 0.0]
        } else {
            self.pointer_offset(focus)
        };
        let motion = self.advance(&frame, elapsed, calm, pointer);
        self.update_meter(&frame, now);

        let style = match self.ivars().style.get() {
            VisualizerStyle::Orbit => 0.0,
            VisualizerStyle::Spectrum => 1.0,
            VisualizerStyle::Tunnel => 2.0,
        };
        renderer.draw(&Uniforms {
            resolution: renderer.resolution(),
            focus,
            pointer: motion.pointer,
            time: motion.time,
            level: frame.level,
            bass: frame.bass,
            mid: frame.mid,
            treble: frame.treble,
            pulse: motion.pulse,
            style,
            headroom: headroom(self),
            hue: motion.hue,
            energy: motion.energy,
            bands: frame.bands,
            wave: frame.waveform,
        });
    }

    /// Offset of the mouse pointer from `focus`, in shader units (screen height = 1), limited to
    /// [`POINTER_REACH`]. Zero when the pointer is outside the canvas.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "GPU uniforms are single precision"
    )]
    fn pointer_offset(&self, focus: [f32; 2]) -> [f32; 2] {
        let Some(window) = self.window() else {
            return [0.0, 0.0];
        };
        let bounds = self.bounds();
        let point = self.convertPoint_fromView(window.mouseLocationOutsideOfEventStream(), None);
        let inside = point.x >= 0.0
            && point.y >= 0.0
            && point.x <= bounds.size.width
            && point.y <= bounds.size.height;
        if !inside || bounds.size.height < 1.0 {
            return [0.0, 0.0];
        }
        let aspect = (bounds.size.width / bounds.size.height) as f32;
        let x = ((point.x / bounds.size.width) as f32 - focus[0]) * aspect;
        // The canvas is not flipped: its y grows upwards, the shader's downwards.
        let y = (1.0 - (point.y / bounds.size.height) as f32) - focus[1];
        let length = x.hypot(y);
        let scale = if length > POINTER_REACH {
            POINTER_REACH / length
        } else {
            1.0
        };
        [x * scale, y * scale]
    }

    /// Centre of the visible area, in the shader's top-left-origin unit coordinates.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "GPU uniforms are single precision"
    )]
    fn focus(&self) -> [f32; 2] {
        let bounds = self.bounds();
        let Some(area) = self.ivars().area.get().map(|area| area.frame()) else {
            return [0.5, 0.5];
        };
        if bounds.size.width < 1.0 || bounds.size.height < 1.0 {
            return [0.5, 0.5];
        }
        let x = (area.origin.x + area.size.width / 2.0) / bounds.size.width;
        let y = 1.0 - (area.origin.y + area.size.height / 2.0) / bounds.size.height;
        [x as f32, y as f32]
    }

    /// Updates the level meter and shows the hint after a stretch of silence.
    fn update_meter(&self, frame: &AudioFrame, now: Instant) {
        if let Some(meter) = self.ivars().meter.get() {
            meter.setDoubleValue(f64::from(frame.level));
        }
        let silent = frame.level < SILENCE_LEVEL;
        let since = if silent {
            Some(self.ivars().silent_since.get().unwrap_or(now))
        } else {
            None
        };
        self.ivars().silent_since.set(since);
        if let Some(hint) = self.ivars().hint.get() {
            let quiet = since.is_some_and(|since| now.duration_since(since) >= SILENCE_HINT_AFTER);
            if hint.isHidden() == quiet {
                hint.setHidden(!quiet);
            }
        }
    }
}

/// Floating Liquid Glass bar with the visualizer's controls.
struct Controls {
    view: Retained<NSView>,
    styles: Retained<NSSegmentedControl>,
    sensitivity: Retained<NSSlider>,
    meter: Retained<NSLevelIndicator>,
}

impl Controls {
    fn new(
        target: &AnyObject,
        style_action: Sel,
        sensitivity_action: Sel,
        mtm: MainThreadMarker,
    ) -> Self {
        let titles = VisualizerStyle::ALL.map(|style| ns(style.title()));
        // SAFETY: `target` implements both actions and outlives the controls.
        let (styles, sensitivity) = unsafe {
            (
                NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                    &NSArray::from_retained_slice(&titles),
                    NSSegmentSwitchTracking::SelectOne,
                    Some(target),
                    Some(style_action),
                    mtm,
                ),
                NSSlider::sliderWithValue_minValue_maxValue_target_action(
                    1.0,
                    SENSITIVITY_RANGE.0,
                    SENSITIVITY_RANGE.1,
                    Some(target),
                    Some(sensitivity_action),
                    mtm,
                ),
            )
        };
        styles.setControlSize(NSControlSize::Large);
        sensitivity.setControlSize(NSControlSize::Small);
        activate(&[sensitivity.widthAnchor().constraintEqualToConstant(120.0)]);
        let quiet = NSImageView::new(mtm);
        quiet.setImage(symbol("speaker.wave.1").as_deref());
        let loud = NSImageView::new(mtm);
        loud.setImage(symbol("speaker.wave.3").as_deref());
        for icon in [&quiet, &loud] {
            icon.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        }
        let meter = NSLevelIndicator::new(mtm);
        meter.setLevelIndicatorStyle(NSLevelIndicatorStyle::ContinuousCapacity);
        meter.setMaxValue(1.0);
        meter.setWarningValue(0.75);
        meter.setCriticalValue(0.92);
        activate(&[meter.widthAnchor().constraintEqualToConstant(90.0)]);
        meter.setToolTip(Some(&ns("Output level")));
        let row = stack(
            &[
                styles.as_ref(),
                quiet.as_ref(),
                sensitivity.as_ref(),
                loud.as_ref(),
                meter.as_ref(),
            ],
            NSUserInterfaceLayoutOrientation::Horizontal,
            10.0,
            mtm,
        );
        row.setCustomSpacing_afterView(18.0, &styles);
        row.setCustomSpacing_afterView(18.0, &loud);
        row.setAlignment(NSLayoutAttribute::CenterY);

        let glass = NSGlassEffectView::new(mtm);
        glass.setCornerRadius(26.0);
        let padded = NSView::new(mtm);
        constrained(&row);
        padded.addSubview(&row);
        activate(&[
            row.leadingAnchor()
                .constraintEqualToAnchor_constant(&padded.leadingAnchor(), 16.0),
            row.trailingAnchor()
                .constraintEqualToAnchor_constant(&padded.trailingAnchor(), -16.0),
            row.topAnchor()
                .constraintEqualToAnchor_constant(&padded.topAnchor(), 10.0),
            row.bottomAnchor()
                .constraintEqualToAnchor_constant(&padded.bottomAnchor(), -10.0),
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
        Self {
            view: Retained::into_super(glass),
            styles,
            sensitivity,
            meter,
        }
    }
}

/// The visualizer page: canvas, floating controls and a silence hint.
pub struct VisualizerPage {
    pub view: Retained<NSView>,
    canvas: Retained<VisualizerCanvas>,
    controls: Controls,
}

impl VisualizerPage {
    /// Creates the page inside `parent`, centred on `area`.
    pub fn new(
        parent: &NSView,
        area: &NSLayoutGuide,
        tap: Arc<AudioTap>,
        target: &AnyObject,
        mtm: MainThreadMarker,
    ) -> Self {
        let canvas = VisualizerCanvas::new(tap, mtm);
        let controls = Controls::new(
            target,
            sel!(setVisualizerStyle:),
            sel!(setSensitivity:),
            mtm,
        );
        let hint = label(
            "Play something — the visualizer listens to your Mac’s sound output.",
            &NSFont::systemFontOfSize(13.0),
            &NSColor::secondaryLabelColor(),
            mtm,
        );
        hint.setHidden(true);

        let view = NSView::new(mtm);
        view.setAccessibilityIdentifier(Some(&ns("sandbox.visualizer")));
        fill(&view, &canvas);
        for overlay in [controls.view.as_ref(), hint.as_ref()] {
            constrained(&overlay);
            view.addSubview(overlay);
        }
        fill(parent, &view);
        activate(&[
            controls
                .view
                .centerXAnchor()
                .constraintEqualToAnchor(&area.centerXAnchor()),
            controls
                .view
                .bottomAnchor()
                .constraintEqualToAnchor_constant(&area.bottomAnchor(), -24.0),
            hint.centerXAnchor()
                .constraintEqualToAnchor(&area.centerXAnchor()),
            hint.bottomAnchor()
                .constraintEqualToAnchor_constant(&controls.view.topAnchor(), -14.0),
        ]);
        assert!(
            canvas.ivars().area.set(area.retain()).is_ok(),
            "the area is attached once"
        );
        assert!(
            canvas.ivars().meter.set(controls.meter.clone()).is_ok(),
            "the meter is attached once"
        );
        assert!(
            canvas
                .ivars()
                .hint
                .set(Retained::into_super(Retained::into_super(hint)))
                .is_ok(),
            "the hint is attached once"
        );
        // SAFETY: the dark Aqua appearance name is provided by AppKit.
        let dark = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua });
        view.setAppearance(dark.as_deref());
        Self {
            view,
            canvas,
            controls,
        }
    }

    /// Shows or hides the page; the canvas only renders while visible.
    pub fn set_visible(&self, visible: bool) {
        self.view.setHidden(!visible);
        self.canvas.setHidden(!visible);
    }

    pub fn render(&self, state: &VisualizerState) {
        let ivars = self.canvas.ivars();
        ivars.style.set(state.style);
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a UI multiplier needs no double precision"
        )]
        ivars.sensitivity.set(state.sensitivity as f32);
        let index = VisualizerStyle::ALL
            .iter()
            .position(|style| *style == state.style)
            .unwrap_or(0);
        if let Ok(index) = isize::try_from(index)
            && self.controls.styles.selectedSegment() != index
        {
            self.controls.styles.setSelectedSegment(index);
        }
        if (self.controls.sensitivity.doubleValue() - state.sensitivity).abs() > f64::EPSILON {
            self.controls.sensitivity.setDoubleValue(state.sensitivity);
        }
        let running = state.status == CaptureStatus::Running;
        self.controls.meter.setEnabled(running);
        if !running {
            self.controls.meter.setDoubleValue(0.0);
        }
    }
}

/// Style at `index` of the segmented control.
pub fn style_at(index: isize) -> Option<VisualizerStyle> {
    usize::try_from(index)
        .ok()
        .and_then(|index| VisualizerStyle::ALL.get(index).copied())
}
