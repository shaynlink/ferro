//! `MapKit` view of the followed place with a live precipitation radar overlay.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::NSEvent;
use objc2_core_location::CLLocationCoordinate2D;
use objc2_foundation::{MainThreadMarker, NSString};
use objc2_map_kit::{
    MKCoordinateRegion, MKMapView, MKMapViewDelegate, MKOverlay, MKOverlayLevel, MKOverlayRenderer,
    MKPointAnnotation, MKStandardMapConfiguration, MKStandardMapEmphasisStyle, MKTileOverlay,
    MKTileOverlayRenderer,
};
use project_notebook_core::weather::{RadarLayer, WeatherLocation};

/// Area shown around the place: wide enough to see approaching precipitation.
const SPAN_METRES: f64 = 260_000.0;
/// Deepest zoom level the radar provider serves.
const RADAR_MAX_ZOOM: isize = 7;
/// Radar opacity over the muted map.
const RADAR_ALPHA: f64 = 0.8;

define_class!(
    /// Supplies renderers for the radar tile overlay.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    struct MapDelegate;

    unsafe impl NSObjectProtocol for MapDelegate {}

    unsafe impl MKMapViewDelegate for MapDelegate {
        #[unsafe(method_id(mapView:rendererForOverlay:))]
        fn renderer_for_overlay(
            &self,
            _map: &MKMapView,
            overlay: &ProtocolObject<dyn MKOverlay>,
        ) -> Retained<MKOverlayRenderer> {
            renderer(overlay)
        }
    }
);

fn renderer(overlay: &ProtocolObject<dyn MKOverlay>) -> Retained<MKOverlayRenderer> {
    let object: &AnyObject = overlay.as_ref();
    if let Some(tiles) = object.downcast_ref::<MKTileOverlay>() {
        // SAFETY: the renderer is created for the tile overlay MapKit asked about, and its
        // opacity is set before MapKit draws it.
        unsafe {
            let renderer =
                MKTileOverlayRenderer::initWithTileOverlay(MKTileOverlayRenderer::alloc(), tiles);
            renderer.setAlpha(RADAR_ALPHA);
            return Retained::into_super(renderer);
        }
    }
    // SAFETY: a plain renderer draws nothing for overlays this map does not style.
    unsafe { MKOverlayRenderer::initWithOverlay(MKOverlayRenderer::alloc(), overlay) }
}

define_class!(
    /// Map embedded in a scrolling page: scroll-wheel and trackpad scrolling move the page, while
    /// the zoom buttons and pinch gestures still zoom the map.
    #[unsafe(super = MKMapView)]
    #[thread_kind = MainThreadOnly]
    struct PageMapView;

    impl PageMapView {
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            if let Some(page) = self.enclosingScrollView() {
                page.scrollWheel(event);
            }
        }
    }
);

/// The map, its delegate, and what it currently shows.
pub struct WeatherMap {
    pub view: Retained<MKMapView>,
    _delegate: Retained<MapDelegate>,
    annotation: Retained<MKPointAnnotation>,
    radar: RefCell<Option<(String, Retained<MKTileOverlay>)>>,
    centered_on: RefCell<Option<(f64, f64)>>,
}

impl WeatherMap {
    pub fn new(mtm: MainThreadMarker) -> Self {
        // SAFETY: every call below configures a freshly created map on the main thread.
        unsafe {
            let view: Retained<PageMapView> =
                msg_send![super(PageMapView::alloc(mtm).set_ivars(())), init];
            let view = Retained::into_super(view);
            let delegate: Retained<MapDelegate> =
                msg_send![super(MapDelegate::alloc(mtm).set_ivars(())), init];
            view.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            let configuration =
                MKStandardMapConfiguration::init(MKStandardMapConfiguration::alloc());
            configuration.setEmphasisStyle(MKStandardMapEmphasisStyle::Muted);
            view.setPreferredConfiguration(&configuration);
            // The page scrolls with the trackpad, so the map takes zoom buttons rather than
            // scroll gestures.
            view.setScrollEnabled(false);
            view.setZoomEnabled(true);
            view.setRotateEnabled(false);
            view.setPitchEnabled(false);
            view.setShowsZoomControls(true);
            view.setShowsCompass(false);
            let annotation = MKPointAnnotation::new();
            view.addAnnotation(ProtocolObject::from_ref(&*annotation));
            Self {
                view,
                _delegate: delegate,
                annotation,
                radar: RefCell::new(None),
                centered_on: RefCell::new(None),
            }
        }
    }

    /// Centres on `location` and shows `radar` when it changed since the last call.
    pub fn show(&self, location: &WeatherLocation, radar: Option<&RadarLayer>) {
        let coordinate = CLLocationCoordinate2D {
            latitude: location.latitude,
            longitude: location.longitude,
        };
        let key = (location.latitude, location.longitude);
        if self.centered_on.borrow().as_ref() != Some(&key) {
            // SAFETY: plain value setters on the main-thread map and annotation.
            unsafe {
                self.annotation.setCoordinate(coordinate);
                self.annotation
                    .setTitle(Some(&NSString::from_str(&location.name)));
                self.view.setRegion_animated(
                    MKCoordinateRegion::with_distance(coordinate, SPAN_METRES, SPAN_METRES),
                    false,
                );
            }
            *self.centered_on.borrow_mut() = Some(key);
        }

        let wanted = radar.map(|layer| layer.tile_template.clone());
        let current = self
            .radar
            .borrow()
            .as_ref()
            .map(|(template, _)| template.clone());
        if wanted == current {
            return;
        }
        if let Some((_, overlay)) = self.radar.borrow_mut().take() {
            // SAFETY: removing an overlay this map added.
            unsafe { self.view.removeOverlay(ProtocolObject::from_ref(&*overlay)) };
        }
        if let Some(template) = wanted {
            // SAFETY: the template contains MapKit's `{z}`, `{x}` and `{y}` placeholders.
            let overlay = unsafe {
                MKTileOverlay::initWithURLTemplate(
                    MKTileOverlay::alloc(),
                    Some(&NSString::from_str(&template)),
                )
            };
            // SAFETY: configuring and adding an overlay owned by this map.
            unsafe {
                overlay.setCanReplaceMapContent(false);
                // Deeper zooms reuse these tiles scaled up instead of the provider's
                // "zoom level not supported" placeholders.
                overlay.setMaximumZ(RADAR_MAX_ZOOM);
                self.view.addOverlay_level(
                    ProtocolObject::from_ref(&*overlay),
                    MKOverlayLevel::AboveRoads,
                );
            }
            *self.radar.borrow_mut() = Some((template, overlay));
        }
    }
}
