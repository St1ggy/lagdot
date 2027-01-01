mod bookmarks;
mod history;

use super::{
    Action, ChartScale, ChartStyle, Controller, InterfaceSettings, Language, LanguageChoice, Mode,
    SavedAddresses, SettingsPage, State, Theme,
};
use crate::ping::{DEFAULT_HISTORY, HISTORY_CHOICES, Sample, Settings};
use bookmarks::BookmarkSelector;
use history::History;
pub(super) use history::ecg_lookback;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::*;
use objc2_foundation::{
    NSArray, NSAttributedString, NSData, NSDictionary, NSError, NSMouseInRect, NSPoint, NSRect,
    NSRectEdge, NSSize, NSString,
};
use objc2_quartz_core::CATransaction;
use objc2_service_management::SMAppServiceStatus;
use std::cell::Cell;
use std::time::{Duration, Instant};

const WIDTH: f64 = 334.0;
const MINIMAL_WIDTH: f64 = 294.0;
const INSET: f64 = 16.0;
const INNER: f64 = WIDTH - 2.0 * INSET;
const CONTROL: f64 = 30.0;
const CONTROL_GAP: f64 = 8.0;
const TOOLBAR_BUTTON: f64 = 28.0;
const ADDRESS_Y: f64 = 47.0;
const ADDRESS_TEXT_INSET_X: f64 = 8.0;
const ADDRESS_TEXT_INSET_Y: f64 = 6.0;
const ADDRESS_BUTTON: f64 = 24.0;
const METRIC_Y: f64 = 84.0;
const GAUGE_Y: f64 = 136.0;
const GAUGE_HEIGHT: f64 = 7.0;
const NOTICE_Y: f64 = 148.0;
const STATUS_WIDTH: f64 = 52.0;
const SYMBOL_SIZE: f64 = 11.0;

pub(super) fn text(value: &str) -> Retained<NSString> {
    NSString::from_str(value)
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

define_class!(
    // SAFETY: this is a main-thread NSView subclass. NSView permits subclassing and
    // does not require the subclass to implement Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = bool]
    #[name = "LagDotTopView"]
    struct TopView;

    impl TopView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            if *self.ivars() {
                // Let the NSStatusBarButton handle every click on its indicator.
                None
            } else {
                // SAFETY: this method delegates to NSView's hitTest: implementation.
                unsafe { msg_send![super(self), hitTest: point] }
            }
        }
    }
);

impl TopView {
    fn new(frame: NSRect, passive: bool, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(passive);
        // SAFETY: initializes the NSView superclass with a valid frame.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

define_class!(
    // SAFETY: NSTextField stays on the main thread; only the focus outline is customized.
    #[unsafe(super(NSTextField))]
    #[thread_kind = MainThreadOnly]
    #[name = "LagDotAddressField"]
    struct AddressField;

    impl AddressField {
        #[unsafe(method(focusRingMaskBounds))]
        fn focus_ring_bounds(&self) -> NSRect {
            let size = self.bounds().size;
            // SAFETY: AppKit asks on the main thread; reading the parent's bounds does not change it.
            let width = unsafe { self.superview() }
                .map_or(size.width, |plate| plate.bounds().size.width);
            rect(
                -ADDRESS_TEXT_INSET_X,
                -ADDRESS_TEXT_INSET_Y,
                width,
                size.height + 2.0 * ADDRESS_TEXT_INSET_Y,
            )
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring(&self) {
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                self.focusRingMaskBounds(), 6.0, 6.0,
            ).fill();
        }
    }
);

fn color(hex: u32) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from((hex >> 16) & 255) / 255.0,
        f64::from((hex >> 8) & 255) / 255.0,
        f64::from(hex & 255) / 255.0,
        1.0,
    )
}

fn background(view: &NSView, radius: f64, hex: u32) {
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        layer.setCornerRadius(radius);
        layer.setBackgroundColor(Some(&color(hex).CGColor()));
    }
}

fn outline(view: &NSView, width: f64, hex: u32) {
    if let Some(layer) = view.layer() {
        layer.setBorderWidth(width);
        layer.setBorderColor(Some(&color(hex).CGColor()));
    }
}

fn swatch(parent: &NSView, frame: NSRect, radius: f64, hex: u32) -> Retained<NSView> {
    let view = NSView::initWithFrame(NSView::alloc(parent.mtm()), frame);
    parent.addSubview(&view);
    background(&view, radius, hex);
    view
}

fn rounded(size: f64, semibold: bool, numbers: bool) -> Retained<NSFont> {
    // SAFETY: these are immutable, framework-provided font weights and the rounded design identifier.
    unsafe {
        let weight = if semibold {
            NSFontWeightSemibold
        } else {
            NSFontWeightRegular
        };
        let font = if numbers {
            NSFont::monospacedDigitSystemFontOfSize_weight(size, weight)
        } else {
            NSFont::systemFontOfSize_weight(size, weight)
        };
        font.fontDescriptor()
            .fontDescriptorWithDesign(NSFontDescriptorSystemDesignRounded)
            .and_then(|descriptor| NSFont::fontWithDescriptor_size(&descriptor, size))
            .unwrap_or(font)
    }
}

fn label(
    parent: &NSView,
    frame: NSRect,
    value: &str,
    size: f64,
    semibold: bool,
    alignment: NSTextAlignment,
) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&text(value), parent.mtm());
    label.setFont(Some(&rounded(size, semibold, true)));
    label.setAlignment(alignment);
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label.setFrame(frame);
    parent.addSubview(&label);
    label
}

fn entry(
    parent: &NSView,
    frame: NSRect,
    content: &str,
    description: &str,
) -> Retained<NSTextField> {
    let field = NSTextField::initWithFrame(NSTextField::alloc(parent.mtm()), frame);
    configure_entry(&field, content, description);
    parent.addSubview(&field);
    field
}

fn configure_entry(field: &NSTextField, content: &str, description: &str) {
    field.setFont(Some(&rounded(12.0, false, false)));
    field.setStringValue(&text(content));
    field.setAccessibilityLabel(Some(&text(description)));
    field.setToolTip(Some(&text(description)));
    field.setBezeled(false);
    field.setBordered(false);
    field.setDrawsBackground(false);
    if let Some(cell) = field.cell() {
        cell.setScrollable(true);
    }
}

fn symbol(name: &str, title: &str) -> Option<Retained<NSImage>> {
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &text(name),
        Some(&text(title)),
    )?;
    let config = NSImageSymbolConfiguration::configurationWithPointSize_weight(
        SYMBOL_SIZE,
        // SAFETY: the weight is a read-only framework constant.
        unsafe { NSFontWeightSemibold },
    );
    image.imageWithSymbolConfiguration(&config).or(Some(image))
}

fn wave_icon(title: &str) -> Option<Retained<NSImage>> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="14" height="12" viewBox="0 0 14 12">
  <path d="M1 9C4 9 4 3 7 3S10 7 13 7" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round"/>
</svg>"#;
    template_icon(SVG, title)
}

fn template_icon(svg: &[u8], title: &str) -> Option<Retained<NSImage>> {
    let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(svg))?;
    image.setTemplate(true);
    image.setAccessibilityDescription(Some(&text(title)));
    Some(image)
}

fn icon(parent: &NSView, frame: NSRect, name: &str, title: &str) -> Retained<NSImageView> {
    icon_view(parent, frame, symbol(name, title).as_deref(), title)
}

fn icon_view(
    parent: &NSView,
    frame: NSRect,
    image: Option<&NSImage>,
    title: &str,
) -> Retained<NSImageView> {
    let icon = NSImageView::initWithFrame(NSImageView::alloc(parent.mtm()), frame);
    icon.setImage(image);
    icon.setImageScaling(NSImageScaling::ScaleProportionallyDown);
    icon.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
    icon.setToolTip(Some(&text(title)));
    icon.setAccessibilityElement(false);
    parent.addSubview(&icon);
    icon
}

fn configure_icon(button: &NSButton, name: &str, title: &str) {
    button.setImage(symbol(name, title).as_deref());
    button.setTitle(&text(""));
    button.setImagePosition(NSCellImagePosition::ImageOnly);
    button.setToolTip(Some(&text(title)));
    button.setAccessibilityLabel(Some(&text(title)));
}

fn target(control: &NSControl, controller: &Controller, action: Action) {
    // SAFETY: the controller is retained for the application's run loop and implements lagdotAction:.
    unsafe {
        control.setTarget(Some(controller.as_ref()));
        control.setAction(Some(sel!(lagdotAction:)));
    }
    control.setTag(action as isize);
}

fn button(
    parent: &NSView,
    frame: NSRect,
    controller: &Controller,
    action: Action,
) -> Retained<NSButton> {
    let button = plain_button(parent, frame);
    target(&button, controller, action);
    button
}

fn plain_button(parent: &NSView, frame: NSRect) -> Retained<NSButton> {
    let button = NSButton::initWithFrame(NSButton::alloc(parent.mtm()), frame);
    button.setButtonType(NSButtonType::MomentaryPushIn);
    button.setBordered(false);
    button.setTitle(&text(""));
    button.setFocusRingType(NSFocusRingType::Exterior);
    parent.addSubview(&button);
    button
}

fn segment_appearance(control: &NSSegmentedControl, palette: Palette) {
    control.setSelectedSegmentBezelColor(Some(&color(palette.selection)));
}

fn control_string(control: &NSControl) -> String {
    control.currentEditor().map_or_else(
        || control.stringValue().to_string(),
        |editor| editor.string().to_string(),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Palette {
    panel: u32,
    field: u32,
    inset: u32,
    edge: u32,
    text: u32,
    muted: u32,
    soft: u32,
    accent: u32,
    on_accent: u32,
    button: u32,
    selection: u32,
    bookmark_selection: u32,
    track: u32,
    active: u32,
    history: u32,
    ok: u32,
    error: u32,
    loss_band: u32,
    status_track: u32,
    status_fill: u32,
}

impl Palette {
    fn for_view(view: &NSView) -> Self {
        // SAFETY: AppKit exports these immutable appearance names.
        let (light, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
        let names = NSArray::from_slice(&[light, dark]);
        let appearance = view
            .effectiveAppearance()
            .bestMatchFromAppearancesWithNames(&names);
        if appearance.as_deref() == Some(dark) {
            Self {
                panel: 0x222638,
                field: 0x2c3146,
                inset: 0x1a1f30,
                edge: 0x414961,
                text: 0xf0f3fc,
                muted: 0xb9c4de,
                soft: 0xa0adc8,
                accent: 0xa8beff,
                on_accent: 0x17254b,
                button: 0x363d54,
                selection: 0x404c67,
                bookmark_selection: 0x404c67,
                track: 0x37415d,
                active: 0x86a4ff,
                history: 0x6179bb,
                ok: 0x78d7af,
                error: 0xffa3b0,
                loss_band: 0x402936,
                status_track: 0x577294,
                status_fill: 0xffdb4e,
            }
        } else {
            Self {
                panel: 0xf8f9fc,
                field: 0xffffff,
                inset: 0xedf0f6,
                edge: 0xd6dce7,
                text: 0x182138,
                muted: 0x4d5c76,
                soft: 0x65728a,
                accent: 0x244fca,
                on_accent: 0xffffff,
                button: 0xffffff,
                selection: 0xffffff,
                bookmark_selection: 0xe7edff,
                track: 0xdde4f2,
                active: 0x3562df,
                history: 0x7488c3,
                ok: 0x167057,
                error: 0xaa2d42,
                loss_band: 0xfae8eb,
                status_track: 0xc3cbd8,
                status_fill: 0x956300,
            }
        }
    }
}

struct Meter {
    view: Retained<TopView>,
    track: Retained<NSView>,
    fill: Retained<NSView>,
    loss_marker: Retained<NSImageView>,
}

impl Meter {
    fn new(
        parent: &NSView,
        frame: NSRect,
        track_color: u32,
        fill_color: u32,
        lang: Language,
    ) -> Self {
        let view = TopView::new(frame, false, parent.mtm());
        parent.addSubview(&view);
        let NSSize { width, height } = frame.size;
        let track = swatch(
            &view,
            rect(0.0, 0.0, width, height),
            height / 2.0,
            track_color,
        );
        track.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        let fill = swatch(&view, rect(0.0, 0.0, 0.0, height), height / 2.0, fill_color);
        let loss_marker = icon(
            &view,
            rect(width / 2.0 - 3.5, (height - 7.0) / 2.0, 7.0, 7.0),
            "xmark",
            lang.t("Timed out", "Таймаут"),
        );
        loss_marker.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMaxXMargin,
        );
        let description = lang.t(
            "Relative to the maximum this run",
            "Доля от максимума за запуск",
        );
        view.setToolTip(Some(&text(description)));
        Self {
            view,
            track,
            fill,
            loss_marker,
        }
    }

    fn state(&self, latest: Option<Sample>, lang: Language) {
        self.view.setHidden(latest.is_none());
        let marker = match latest {
            Some(Sample::Timeout) => Some(("xmark", lang.t("Timed out", "Таймаут"))),
            Some(Sample::NetworkError) => {
                Some(("exclamationmark", lang.t("Network error", "Ошибка сети")))
            }
            _ => None,
        };
        self.loss_marker.setHidden(marker.is_none());
        if let Some((glyph, title)) = marker {
            self.loss_marker.setImage(symbol(glyph, title).as_deref());
            self.loss_marker.setToolTip(Some(&text(title)));
        }
    }

    fn set_ratio(&self, value: f64) {
        let size = self.view.bounds().size;
        self.fill
            .setFrame(rect(0.0, 0.0, size.width * value, size.height));
        self.fill.setHidden(value == 0.0);
    }

    fn colors(&self, track: u32, fill: u32, error: u32) {
        let radius = self.view.bounds().size.height / 2.0;
        background(&self.track, radius, track);
        background(&self.fill, radius, fill);
        self.loss_marker.setContentTintColor(Some(&color(error)));
    }
}

struct Indicator {
    item: Retained<NSStatusItem>,
    button: Retained<NSStatusBarButton>,
    view: Retained<TopView>,
    value: Retained<NSTextField>,
    meter: Meter,
}

impl Indicator {
    fn new(controller: &Controller, lang: Language, existing: Option<&Indicator>) -> Self {
        let status_bar = NSStatusBar::systemStatusBar();
        let item = if let Some(existing) = existing {
            existing.view.removeFromSuperview();
            existing.item.clone()
        } else {
            status_bar.statusItemWithLength(STATUS_WIDTH + 4.0)
        };
        let button = item.button(controller.mtm()).expect("status item button");
        target(&button, controller, Action::Status);
        button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
        let height = button.bounds().size.height.clamp(22.0, 26.0);
        let y = ((button.bounds().size.height - height) / 2.0).max(0.0);
        let view = TopView::new(rect(2.0, y, STATUS_WIDTH, height), true, controller.mtm());
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMinYMargin | NSAutoresizingMaskOptions::ViewMaxYMargin,
        );
        button.addSubview(&view);
        let palette = Palette::for_view(&button);
        let value = label(
            &view,
            rect(1.0, 1.0, STATUS_WIDTH - 2.0, 16.0),
            "",
            11.0,
            true,
            NSTextAlignment::Center,
        );
        value.setAccessibilityElement(false);
        let meter = Meter::new(
            &view,
            rect(7.0, height - 7.0, 38.0, 3.0),
            palette.status_track,
            palette.status_fill,
            lang,
        );
        Self {
            item,
            button,
            view,
            value,
            meter,
        }
    }

    fn render(&self, state: &State, lang: Language) {
        let palette = Palette::for_view(&self.button);
        let latest = state.cycle.latest();
        let idle = latest.is_none() && state.monitor.is_none();
        let track = if idle {
            palette.soft
        } else {
            palette.status_track
        };
        self.meter.colors(track, palette.status_fill, palette.error);
        self.meter.state(latest, lang);
        if idle {
            self.meter.view.setHidden(false);
        }
        self.meter
            .track
            .setAlphaValue(if idle { 0.30 } else { 1.0 });
        let (value, description) = match latest {
            Some(Sample::Reply(ms)) => {
                let value = lang.latency(Some(ms));
                (value.clone(), value)
            }
            Some(Sample::Timeout) => ("—".into(), lang.t("Timed out", "Таймаут").into()),
            Some(Sample::NetworkError) => {
                ("!".into(), lang.t("Network error", "Ошибка сети").into())
            }
            None if !idle => (
                "…".into(),
                lang.t("Waiting for the first reply", "Ожидание первого ответа")
                    .into(),
            ),
            None if state.notice.is_some() => (
                "—".into(),
                lang.t("Monitoring error", "Ошибка проверки").into(),
            ),
            None => (
                "—".into(),
                lang.t("Monitoring stopped", "Проверка остановлена").into(),
            ),
        };
        let y = if !idle && latest.is_none() {
            (self.view.bounds().size.height - 16.0) / 2.0
        } else {
            1.0
        };
        self.value.setFrameOrigin(NSPoint::new(1.0, y));
        self.value.setFont(Some(&rounded(
            if value.chars().count() > 7 {
                10.0
            } else {
                11.0
            },
            true,
            true,
        )));
        self.value.setStringValue(&text(&value));
        let text_color = if latest.is_some_and(Sample::is_loss) {
            color(palette.error)
        } else if idle {
            NSColor::secondaryLabelColor()
        } else {
            NSColor::labelColor()
        };
        self.value.setTextColor(Some(&text_color));
        let title = text(&format!("LagDot: {description}"));
        self.button.setAccessibilityLabel(Some(&title));
        self.button.setToolTip(Some(&title));
    }
}

struct Reading {
    value: Retained<NSTextField>,
    image: Retained<NSImageView>,
    font: Retained<NSFont>,
    title: &'static str,
}

impl Reading {
    fn new(parent: &NSView, frame: NSRect, glyph: &str, title: &'static str, right: bool) -> Self {
        Self::with_image(parent, frame, symbol(glyph, title).as_deref(), title, right)
    }

    fn with_image(
        parent: &NSView,
        frame: NSRect,
        image: Option<&NSImage>,
        title: &'static str,
        right: bool,
    ) -> Self {
        let (x, y) = (frame.origin.x, frame.origin.y);
        let image = icon_view(parent, rect(x, y + 1.0, 14.0, 14.0), image, title);
        let value = label(
            parent,
            rect(x + 19.0, y, frame.size.width - 19.0, 18.0),
            "—",
            11.5,
            !right,
            if right {
                NSTextAlignment::Right
            } else {
                NSTextAlignment::Left
            },
        );
        value.setToolTip(Some(&text(title)));
        let font = value.font().expect("reading label font");
        Self {
            value,
            image,
            font,
            title,
        }
    }

    fn set(&self, value: &str, ink: u32, glyph: u32) {
        let string = text(value);
        if *self.value.stringValue() != *string {
            self.value.setFont(Some(&self.font));
            self.value.setStringValue(&string);
            let width = self.value.frame().size.width;
            if let Some(cell) = self.value.cell() {
                let needed = cell.cellSize().width;
                if needed > width {
                    let size = (self.font.pointSize() * (width - 1.0) / needed).max(8.0);
                    let fitted = NSFont::fontWithDescriptor_size(&self.font.fontDescriptor(), size);
                    self.value.setFont(fitted.as_deref().or(Some(&*self.font)));
                }
            }
        }
        let description = text(&format!("{}: {value}", self.title));
        self.value.setAccessibilityLabel(Some(&description));
        self.value.setToolTip(Some(&description));
        self.value.setTextColor(Some(&color(ink)));
        self.image.setContentTintColor(Some(&color(glyph)));
    }
}

struct NumberSpec {
    label: &'static str,
    hint: &'static str,
    error: (&'static str, &'static str),
    unit: &'static str,
    min: f64,
    max: f64,
    increment: f64,
    decimals: usize,
    action: Action,
}

struct NumberField {
    plate: Retained<NSView>,
    label: Retained<NSTextField>,
    hint: Retained<NSTextField>,
    input: Retained<NSTextField>,
    unit: Retained<NSTextField>,
    stepper: Retained<NSStepper>,
    last_step: Cell<f64>,
    spec: NumberSpec,
    lang: Language,
}

impl NumberField {
    const WIDTH: f64 = 112.0;

    fn new(view: &NSView, y: f64, value: f64, spec: NumberSpec, controller: &Controller) -> Self {
        let title = label(
            view,
            rect(0.0, y, INNER - Self::WIDTH - 10.0, 17.0),
            spec.label,
            11.5,
            true,
            NSTextAlignment::Left,
        );
        let hint = label(
            view,
            rect(0.0, y + 17.0, INNER - Self::WIDTH - 10.0, 17.0),
            spec.hint,
            10.5,
            false,
            NSTextAlignment::Left,
        );
        for label in [&title, &hint] {
            label.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        }
        let plate = NSView::initWithFrame(
            NSView::alloc(view.mtm()),
            rect(INNER - Self::WIDTH, y + 2.0, Self::WIDTH, CONTROL),
        );
        plate.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
        view.addSubview(&plate);
        let input = entry(&plate, rect(7.0, 6.0, 46.0, 19.0), "", spec.label);
        input.setFont(Some(&rounded(12.0, false, true)));
        input.setToolTip(Some(&text(spec.hint)));
        input.setAccessibilityHelp(Some(&text(spec.hint)));
        let unit = label(
            &plate,
            rect(52.0, 7.0, 33.0, 17.0),
            spec.unit,
            10.5,
            false,
            NSTextAlignment::Left,
        );
        unit.setAccessibilityElement(false);
        let stepper = NSStepper::initWithFrame(
            NSStepper::alloc(plate.mtm()),
            rect(Self::WIDTH - 24.0, 4.0, 20.0, 22.0),
        );
        stepper.setControlSize(NSControlSize::Small);
        stepper.setMinValue(spec.min);
        stepper.setMaxValue(spec.max);
        stepper.setIncrement(spec.increment);
        stepper.setValueWraps(false);
        stepper.setAccessibilityLabel(Some(&text(spec.label)));
        target(&stepper, controller, spec.action);
        plate.addSubview(&stepper);
        let field = Self {
            plate,
            label: title,
            hint,
            input,
            unit,
            stepper,
            last_step: Cell::new(value),
            spec,
            lang: controller.ivars().lang.get(),
        };
        field.set(value);
        field
    }

    fn apply_palette(&self, palette: Palette) {
        background(&self.plate, 6.0, palette.field);
        outline(&self.plate, 1.0, palette.edge);
        self.label.setTextColor(Some(&color(palette.text)));
        self.input.setTextColor(Some(&color(palette.text)));
        self.hint.setTextColor(Some(&color(palette.muted)));
        self.unit.setTextColor(Some(&color(palette.muted)));
    }

    fn read(&self) -> Result<f64, (&'static str, &'static str)> {
        let value = control_string(&self.input).trim().replace(',', ".");
        let value = value.parse::<f64>().map_err(|_| self.spec.error)?;
        if !(self.spec.min..=self.spec.max).contains(&value)
            || (self.spec.decimals == 0 && value.fract() != 0.0)
        {
            return Err(self.spec.error);
        }
        Ok(value)
    }

    fn set(&self, value: f64) {
        let mut formatted = self.lang.number(value, self.spec.decimals);
        if self.spec.decimals > 1 {
            while formatted.ends_with("00")
                || (formatted.ends_with('0')
                    && !formatted.ends_with(".0")
                    && !formatted.ends_with(",0"))
            {
                formatted.pop();
            }
        }
        self.input.abortEditing();
        self.input.setStringValue(&text(&formatted));
        self.stepper.setDoubleValue(value);
        self.last_step.set(value);
    }

    fn step(&self) {
        let new_step = self.stepper.doubleValue();
        let previous = self.last_step.get();
        let base = self.read().unwrap_or(previous);
        self.set((base + new_step - previous).clamp(self.spec.min, self.spec.max));
    }
}

pub(super) struct SettingsPanel {
    view: Retained<TopView>,
    fields: [NumberField; 3],
    numeric: Retained<NSButton>,
    title: Retained<NSTextField>,
    numeric_title: Retained<NSTextField>,
    numeric_hint: Retained<NSTextField>,
    pending: Retained<NSTextField>,
    rules: [Retained<NSView>; 4],
}

impl SettingsPanel {
    const HEIGHT: f64 = 224.0;

    fn new(parent: &NSView, controller: &Controller) -> Self {
        let lang = controller.ivars().lang.get();
        let settings = controller.ivars().preferences.settings();
        let view = TopView::new(rect(INSET, 0.0, INNER, Self::HEIGHT), false, parent.mtm());
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        parent.addSubview(&view);
        let palette = Palette::for_view(parent);
        let rules = [0.0, 69.0, 114.0, 159.0].map(|y| {
            let rule = swatch(&view, rect(0.0, y, INNER, 1.0), 0.0, palette.edge);
            rule.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
            rule
        });
        let title = label(
            &view,
            rect(0.0, 9.0, INNER, 19.0),
            lang.t("Ping settings", "Параметры ping"),
            12.0,
            true,
            NSTextAlignment::Left,
        );
        let fields = [
            NumberField::new(
                &view,
                29.0,
                settings.interval.as_secs_f64(),
                NumberSpec {
                    label: lang.t("Interval", "Интервал"),
                    hint: lang.t("Time between packets", "Пауза между отправками"),
                    error: (
                        "Interval must be 0.01–600 seconds.",
                        "Интервал должен быть от 0,01 до 600 секунд.",
                    ),
                    unit: lang.t("s", "с"),
                    min: Settings::MIN_INTERVAL_MS as f64 / 1000.0,
                    max: Settings::MAX_INTERVAL_MS as f64 / 1000.0,
                    increment: 0.1,
                    decimals: 3,
                    action: Action::IntervalStep,
                },
                controller,
            ),
            NumberField::new(
                &view,
                74.0,
                f64::from(settings.packet_size),
                NumberSpec {
                    label: lang.t("Packet size", "Размер пакета"),
                    hint: lang.t("Payload bytes per packet", "Байты данных в пакете"),
                    error: (
                        "Packet size must be 16–65507 bytes.",
                        "Размер пакета должен быть от 16 до 65507 байт.",
                    ),
                    unit: lang.t("bytes", "байт"),
                    min: Settings::MIN_PACKET_SIZE.into(),
                    max: Settings::MAX_PACKET_SIZE.into(),
                    increment: 1.0,
                    decimals: 0,
                    action: Action::PacketStep,
                },
                controller,
            ),
            NumberField::new(
                &view,
                119.0,
                settings.timeout.as_millis() as f64,
                NumberSpec {
                    label: lang.t("Timeout", "Таймаут"),
                    hint: lang.t("How long to wait for a reply", "Сколько ждать ответ"),
                    error: (
                        "Timeout must be 10–60000 ms.",
                        "Таймаут должен быть от 10 до 60000 мс.",
                    ),
                    unit: lang.milliseconds(),
                    min: Settings::MIN_TIMEOUT_MS as f64,
                    max: Settings::MAX_TIMEOUT_MS as f64,
                    increment: 50.0,
                    decimals: 0,
                    action: Action::TimeoutStep,
                },
                controller,
            ),
        ];
        let numeric_text = lang.t("Numeric addresses", "Числовые адреса");
        let hint = lang.t("Skip reverse DNS lookup", "Без обратного DNS-поиска");
        let numeric_title = label(
            &view,
            rect(0.0, 164.0, 216.0, 17.0),
            numeric_text,
            11.5,
            true,
            NSTextAlignment::Left,
        );
        let numeric_hint = label(
            &view,
            rect(0.0, 181.0, 216.0, 17.0),
            hint,
            10.5,
            false,
            NSTextAlignment::Left,
        );
        let numeric = NSButton::initWithFrame(
            NSButton::alloc(view.mtm()),
            rect(INNER - 20.0, 169.0, 20.0, 22.0),
        );
        numeric.setButtonType(NSButtonType::Switch);
        numeric.setControlSize(NSControlSize::Small);
        numeric.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
        numeric.setTitle(&text(""));
        numeric.setState(if settings.numeric {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        numeric.setAccessibilityLabel(Some(&text(numeric_text)));
        numeric.setToolTip(Some(&text(hint)));
        view.addSubview(&numeric);
        let pending = label(
            &view,
            rect(0.0, 207.0, INNER, 17.0),
            lang.t(
                "Changes apply to the next run.",
                "Изменения — со следующего запуска.",
            ),
            10.5,
            false,
            NSTextAlignment::Left,
        );
        pending.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        Self {
            view,
            fields,
            numeric,
            title,
            numeric_title,
            numeric_hint,
            pending,
            rules,
        }
    }

    fn apply_palette(&self, palette: Palette) {
        self.title.setTextColor(Some(&color(palette.text)));
        self.numeric_title.setTextColor(Some(&color(palette.text)));
        self.numeric_hint.setTextColor(Some(&color(palette.muted)));
        self.pending.setTextColor(Some(&color(palette.muted)));
        for rule in &self.rules {
            background(rule, 0.0, palette.edge);
        }
        for field in &self.fields {
            field.apply_palette(palette);
        }
    }

    pub(super) fn read(&self) -> Result<Settings, (&'static str, &'static str)> {
        let interval = self.fields[0].read()?;
        let packet_size = self.fields[1].read()?;
        let timeout = self.fields[2].read()?;
        Ok(Settings {
            interval: Duration::from_millis((interval * 1000.0).round() as u64),
            packet_size: packet_size as u16,
            timeout: Duration::from_millis(timeout as u64),
            numeric: self.numeric.state() == NSControlStateValueOn,
        })
    }

    pub(super) fn update_step(&self, tag: isize) {
        if let Some(field) = self
            .fields
            .iter()
            .find(|field| field.spec.action as isize == tag)
        {
            field.step();
        }
    }
}

struct InterfacePanel {
    view: Retained<TopView>,
    labels: [Retained<NSTextField>; 3],
    history: Retained<NSPopUpButton>,
    language: Retained<NSPopUpButton>,
    theme: Retained<NSPopUpButton>,
    login_item: Retained<NSButton>,
    login_hint: Retained<NSTextField>,
}

impl InterfacePanel {
    const HEIGHT: f64 = 136.0;
    const HINT_HEIGHT: f64 = 18.0;

    fn new(parent: &NSView, lang: Language, controller: &Controller) -> Self {
        let view = TopView::new(rect(INSET, 0.0, INNER, Self::HEIGHT), false, parent.mtm());
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        parent.addSubview(&view);

        let titles = [
            lang.t("Checks on chart", "Отметок на графике"),
            lang.t("Language", "Язык"),
            lang.t("Appearance", "Тема"),
        ];
        let labels = std::array::from_fn(|i| {
            label(
                &view,
                rect(0.0, 10.0 + 34.0 * i as f64, INNER - 142.0, 18.0),
                titles[i],
                11.5,
                true,
                NSTextAlignment::Left,
            )
        });
        let popup = |i: usize, action, choices: &[&str]| {
            let control = NSPopUpButton::initWithFrame_pullsDown(
                NSPopUpButton::alloc(view.mtm()),
                rect(INNER - 128.0, 5.0 + 34.0 * i as f64, 128.0, 28.0),
                false,
            );
            control.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
            control.setAccessibilityLabel(Some(&text(titles[i])));
            for choice in choices {
                control.addItemWithTitle(&text(choice));
            }
            target(&control, controller, action);
            view.addSubview(&control);
            control
        };
        let counts = HISTORY_CHOICES.map(|count| count.to_string());
        let history = popup(
            0,
            Action::InterfaceHistory,
            &counts.each_ref().map(String::as_str),
        );
        history.setToolTip(Some(&text(lang.t(
            "History window for the chart and its statistics",
            "Окно истории для графика и статистики под ним",
        ))));
        let language = popup(
            1,
            Action::InterfaceLanguage,
            &[lang.t("System", "Системный"), "Русский", "English"],
        );
        let theme = popup(
            2,
            Action::InterfaceTheme,
            &[
                lang.t("System", "Системная"),
                lang.t("Light", "Светлая"),
                lang.t("Dark", "Тёмная"),
            ],
        );
        let login_item =
            NSButton::initWithFrame(NSButton::alloc(view.mtm()), rect(0.0, 109.0, INNER, 24.0));
        login_item.setButtonType(NSButtonType::Switch);
        login_item.setControlSize(NSControlSize::Small);
        login_item.setFont(Some(&rounded(11.5, true, false)));
        login_item.setTitle(&text(lang.t("Launch at login", "Запускать при входе")));
        login_item.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        target(&login_item, controller, Action::LoginItem);
        view.addSubview(&login_item);
        let login_hint = label(
            &view,
            rect(20.0, 132.0, INNER - 20.0, 17.0),
            "",
            10.5,
            false,
            NSTextAlignment::Left,
        );
        login_hint.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        login_hint.setHidden(true);
        Self {
            view,
            labels,
            history,
            language,
            theme,
            login_item,
            login_hint,
        }
    }

    fn update_login_item(
        &self,
        status: Option<SMAppServiceStatus>,
        error: Option<&NSError>,
        lang: Language,
    ) {
        let needs_approval = status == Some(SMAppServiceStatus::RequiresApproval);
        let registered = status == Some(SMAppServiceStatus::Enabled) || needs_approval;
        self.login_item.setEnabled(status.is_some());
        self.login_item.setState(if registered {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        let hint = if status.is_none() {
            lang.t("Available in LagDot.app.", "Доступно в LagDot.app.")
        } else if error.is_some() {
            lang.t(
                "Couldn’t change launch at login.",
                "Не удалось изменить автозапуск.",
            )
        } else if needs_approval {
            lang.t(
                "Allow LagDot in macOS Login Items.",
                "Разрешите LagDot в объектах входа macOS.",
            )
        } else {
            ""
        };
        let details = error.map(NSError::localizedDescription);
        self.login_hint.setToolTip(details.as_deref());
        self.login_hint.setStringValue(&text(hint));
        self.login_hint.setHidden(hint.is_empty());
        let height = Self::HEIGHT
            + if hint.is_empty() {
                0.0
            } else {
                Self::HINT_HEIGHT
            };
        self.view
            .setFrameSize(NSSize::new(self.view.frame().size.width, height));
    }

    fn select(&self, settings: InterfaceSettings) {
        let count = HISTORY_CHOICES
            .iter()
            .position(|size| *size == settings.history)
            .unwrap_or(1);
        self.history.selectItemAtIndex(count as isize);
        self.language.selectItemAtIndex(settings.language as isize);
        self.theme.selectItemAtIndex(settings.theme as isize);
    }

    fn settings(&self) -> InterfaceSettings {
        InterfaceSettings {
            history: HISTORY_CHOICES
                .get(self.history.indexOfSelectedItem() as usize)
                .copied()
                .unwrap_or(DEFAULT_HISTORY),
            language: LanguageChoice::ALL
                .get(self.language.indexOfSelectedItem() as usize)
                .copied()
                .unwrap_or_default(),
            theme: Theme::ALL
                .get(self.theme.indexOfSelectedItem() as usize)
                .copied()
                .unwrap_or_default(),
        }
    }
}

#[derive(Clone, Copy)]
struct UnpinnedWindow {
    number: isize,
    level: NSWindowLevel,
    collection_behavior: NSWindowCollectionBehavior,
    hides_on_deactivate: bool,
}

pub(super) struct Ui {
    lang: Language,
    indicator: Indicator,
    pub(super) popover: Retained<NSPopover>,
    surface: Retained<TopView>,
    root: Retained<TopView>,
    logo_tile: Retained<NSView>,
    logo: Retained<NSImageView>,
    status_light: Retained<NSView>,
    pub(super) modes: Retained<NSSegmentedControl>,
    pin: Retained<NSButton>,
    unpinned_window: Cell<Option<UnpinnedWindow>>,
    options_button: Retained<NSButton>,
    host_plate: Retained<TopView>,
    host: Retained<AddressField>,
    clear: Retained<NSButton>,
    bookmark: Retained<NSButton>,
    bookmarks: BookmarkSelector,
    run: Retained<NSButton>,
    value: Retained<NSTextField>,
    unit: Retained<NSTextField>,
    count: Reading,
    maximum: Reading,
    meter: Meter,
    message: Retained<NSTextField>,
    history: History,
    menu: Retained<NSMenu>,
    pub(super) settings: SettingsPanel,
    settings_tabs: Retained<NSSegmentedControl>,
    interface_panel: InterfacePanel,
    theme: Cell<Theme>,
    size: Cell<NSSize>,
    palette: Cell<Option<Palette>>,
    last_controls: Cell<Option<(bool, bool)>>,
}

impl Ui {
    pub(super) fn new(controller: &Controller) -> Self {
        Self::build(controller, None)
    }

    fn build(controller: &Controller, existing: Option<&Indicator>) -> Self {
        let mtm = controller.mtm();
        let lang = controller.ivars().lang.get();
        let preferences = &controller.ivars().preferences;
        let indicator = Indicator::new(controller, lang, existing);
        let root = TopView::new(rect(0.0, 0.0, WIDTH, 164.0), false, mtm);
        let surface = TopView::new(root.frame(), false, mtm);
        surface.addSubview(&root);
        let popover = NSPopover::new(mtm);
        let view_controller = NSViewController::new(mtm);
        view_controller.setView(&surface);
        popover.setContentViewController(Some(&view_controller));
        popover.setHasFullSizeContent(true);
        popover.setBehavior(NSPopoverBehavior::Transient);
        popover.setDelegate(Some(ProtocolObject::from_ref(controller)));

        let palette = Palette::for_view(&root);
        let logo_tile = swatch(&root, rect(INSET, 11.0, 30.0, 28.0), 7.0, palette.inset);
        let logo = icon(
            &logo_tile,
            rect(7.0, 6.0, 16.0, 16.0),
            "waveform.path.ecg",
            "LagDot",
        );
        let status_light = swatch(&root, rect(52.0, 22.0, 6.0, 6.0), 3.0, palette.soft);

        let pin_x = WIDTH - INSET - 2.0 * TOOLBAR_BUTTON - CONTROL_GAP;
        let modes = NSSegmentedControl::initWithFrame(
            NSSegmentedControl::alloc(mtm),
            rect(pin_x - 76.0, 12.0, 69.0, 26.0),
        );
        modes.setSegmentCount(2);
        modes.setSegmentStyle(NSSegmentStyle::TexturedRounded);
        modes.setTrackingMode(NSSegmentSwitchTracking::SelectOne);
        modes.setAccessibilityLabel(Some(&text(lang.t("Panel view", "Вид панели"))));
        for (i, glyph, title) in [
            (0, "number", lang.t("Minimal view", "Вид Minimal")),
            (1, "chart.xyaxis.line", lang.t("Pulse view", "Вид Pulse")),
        ] {
            modes.setImage_forSegment(symbol(glyph, title).as_deref(), i);
            modes.setWidth_forSegment(33.0, i);
            modes.setToolTip_forSegment(Some(&text(title)), i);
        }
        target(&modes, controller, Action::Mode);
        root.addSubview(&modes);
        let pin = button(
            &root,
            rect(pin_x, 11.0, TOOLBAR_BUTTON, TOOLBAR_BUTTON),
            controller,
            Action::Pin,
        );
        pin.setButtonType(NSButtonType::PushOnPushOff);
        let options_button = button(
            &root,
            rect(
                WIDTH - INSET - TOOLBAR_BUTTON,
                11.0,
                TOOLBAR_BUTTON,
                TOOLBAR_BUTTON,
            ),
            controller,
            Action::Settings,
        );
        let host_width = INNER - CONTROL - CONTROL_GAP;
        let host_plate = TopView::new(rect(INSET, ADDRESS_Y, host_width, CONTROL), false, mtm);
        host_plate.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        root.addSubview(&host_plate);
        let host_frame = rect(
            ADDRESS_TEXT_INSET_X,
            ADDRESS_TEXT_INSET_Y,
            host_width - 2.0 * ADDRESS_BUTTON - ADDRESS_TEXT_INSET_X - 4.0,
            CONTROL - 2.0 * ADDRESS_TEXT_INSET_Y,
        );
        // SAFETY: NSTextField initializes this subclass in the usual control frame.
        let host: Retained<AddressField> =
            unsafe { msg_send![AddressField::alloc(mtm), initWithFrame: host_frame] };
        configure_entry(
            &host,
            &preferences.host(),
            lang.t("Host to ping", "Адрес для ping"),
        );
        host_plate.addSubview(&host);
        host.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        // SAFETY: the controller is retained until the run loop exits.
        unsafe { host.setDelegate(Some(ProtocolObject::from_ref(controller))) };
        target(&host, controller, Action::Run);
        if let Some(cell) = host.cell() {
            cell.setSendsActionOnEndEditing(false);
        }
        let clear = button(
            &host_plate,
            rect(
                host_width - 2.0 * ADDRESS_BUTTON - 3.0,
                3.0,
                ADDRESS_BUTTON,
                24.0,
            ),
            controller,
            Action::ClearAddress,
        );
        configure_icon(
            &clear,
            "xmark.circle.fill",
            lang.t("Clear address", "Очистить адрес"),
        );
        let bookmark = button(
            &host_plate,
            rect(host_width - ADDRESS_BUTTON - 3.0, 3.0, ADDRESS_BUTTON, 24.0),
            controller,
            Action::Bookmarks,
        );
        for control in [&clear, &bookmark] {
            control.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
        }
        let run = button(
            &root,
            rect(WIDTH - INSET - CONTROL, ADDRESS_Y, CONTROL, CONTROL),
            controller,
            Action::Run,
        );
        let value = label(
            &root,
            rect(INSET - 2.0, METRIC_Y, 160.0, 41.0),
            "—",
            35.0,
            true,
            NSTextAlignment::Left,
        );
        let unit = label(
            &root,
            rect(INSET, METRIC_Y + 14.0, 32.0, 20.0),
            lang.milliseconds(),
            13.0,
            true,
            NSTextAlignment::Left,
        );
        unit.setAccessibilityElement(false);
        let count = Reading::new(
            &root,
            rect(WIDTH - 82.0, METRIC_Y + 3.0, 68.0, 18.0),
            "list.bullet",
            lang.t("Checks this run", "Проверки за запуск"),
            true,
        );
        let maximum = Reading::new(
            &root,
            rect(WIDTH - 82.0, METRIC_Y + 24.0, 68.0, 18.0),
            "arrow.up.to.line",
            lang.t("Maximum this run", "Максимум за запуск"),
            true,
        );
        let meter = Meter::new(
            &root,
            rect(INSET, GAUGE_Y, INNER, GAUGE_HEIGHT),
            palette.track,
            palette.active,
            lang,
        );
        meter
            .view
            .setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        let anchored_right: [&NSView; 8] = [
            &modes,
            &pin,
            &options_button,
            &run,
            &count.image,
            &count.value,
            &maximum.image,
            &maximum.value,
        ];
        for view in anchored_right {
            view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
        }
        let message = label(
            &root,
            rect(INSET - 2.0, NOTICE_Y, INNER + 4.0, 18.0),
            "",
            11.0,
            false,
            NSTextAlignment::Left,
        );
        message.setMaximumNumberOfLines(2);
        message.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        let history = History::new(&root, lang, controller);
        let settings = SettingsPanel::new(&root, controller);
        let interface_panel = InterfacePanel::new(&root, lang, controller);
        let settings_tabs = NSSegmentedControl::initWithFrame(
            NSSegmentedControl::alloc(mtm),
            rect(INSET, 0.0, 156.0, 26.0),
        );
        settings_tabs.setSegmentCount(2);
        settings_tabs.setSegmentStyle(NSSegmentStyle::TexturedRounded);
        settings_tabs.setTrackingMode(NSSegmentSwitchTracking::SelectOne);
        settings_tabs.setLabel_forSegment(&text(lang.t("Interface", "Интерфейс")), 0);
        settings_tabs.setLabel_forSegment(&text("Ping"), 1);
        settings_tabs.setWidth_forSegment(94.0, 0);
        settings_tabs.setWidth_forSegment(58.0, 1);
        settings_tabs
            .setAccessibilityLabel(Some(&text(lang.t("Settings section", "Раздел настроек"))));
        target(&settings_tabs, controller, Action::SettingsPage);
        root.addSubview(&settings_tabs);
        // Add the selector last so it floats above the existing panel content.
        let bookmarks = BookmarkSelector::new(&root, lang, controller);

        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &text("LagDot"));
        let quit_label = text(lang.t("Quit LagDot", "Завершить LagDot"));
        // SAFETY: the menu item points at the live controller's lagdotQuit: selector.
        unsafe {
            let quit = NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &quit_label,
                Some(sel!(lagdotQuit:)),
                &text("q"),
            );
            quit.setTarget(Some(controller.as_ref()));
            menu.addItem(&quit);
        }
        Self {
            lang,
            indicator,
            popover,
            surface,
            root,
            logo_tile,
            logo,
            status_light,
            modes,
            pin,
            unpinned_window: Cell::new(None),
            options_button,
            host_plate,
            host,
            clear,
            bookmark,
            bookmarks,
            run,
            value,
            unit,
            count,
            maximum,
            meter,
            message,
            history,
            menu,
            settings,
            settings_tabs,
            interface_panel,
            theme: Cell::new(Theme::System),
            size: Cell::new(NSSize::new(0.0, 0.0)),
            palette: Cell::new(None),
            last_controls: Cell::new(None),
        }
    }

    pub(super) fn localized(&self, controller: &Controller) -> Self {
        let host = self.host_string();
        let draft = self
            .settings
            .fields
            .each_ref()
            .map(|field| control_string(&field.input));
        self.popover.setAnimates(false);
        self.popover.close();
        let ui = Self::build(controller, Some(&self.indicator));
        ui.set_host_string(&host);
        for ((new, old), value) in ui
            .settings
            .fields
            .iter()
            .zip(&self.settings.fields)
            .zip(draft)
        {
            new.input.setStringValue(&text(&value));
            new.last_step.set(old.last_step.get());
            new.stepper.setDoubleValue(old.stepper.doubleValue());
        }
        ui.settings.numeric.setState(self.settings.numeric.state());
        ui.pin.setState(self.pin.state());
        ui
    }

    pub(super) fn settings_page(&self) -> SettingsPage {
        if self.settings_tabs.selectedSegment() == 1 {
            SettingsPage::Ping
        } else {
            SettingsPage::Interface
        }
    }

    pub(super) fn interface_settings(&self) -> InterfaceSettings {
        self.interface_panel.settings()
    }

    pub(super) fn wants_login_item(&self) -> bool {
        self.interface_panel.login_item.state() == NSControlStateValueOn
    }

    pub(super) fn update_login_item(
        &self,
        status: Option<SMAppServiceStatus>,
        error: Option<&NSError>,
    ) {
        self.interface_panel
            .update_login_item(status, error, self.lang);
    }

    pub(super) fn host_string(&self) -> String {
        control_string(&self.host)
    }

    pub(super) fn chart_style(&self) -> ChartStyle {
        self.history.chart_style()
    }

    pub(super) fn set_host_string(&self, address: &str) {
        self.host.abortEditing();
        self.host.setStringValue(&text(address));
        self.update_run_enabled();
    }

    pub(super) fn clear_address(&self) {
        self.set_host_string("");
        if let Some(window) = self.host.window() {
            window.makeFirstResponder(Some(&self.host));
        }
    }

    pub(super) fn update_bookmark(&self, selected: Option<usize>, valid_address: bool) {
        self.bookmarks.selected.set(selected);
        self.bookmarks.valid_address.set(valid_address);
        let lang = self.lang;
        let title = if self.bookmarks_are_open() {
            lang.t("Hide bookmarks", "Свернуть закладки")
        } else if selected.is_some() {
            lang.t(
                "Show bookmarks — current address saved",
                "Показать закладки — текущий адрес сохранён",
            )
        } else {
            lang.t("Show bookmarks", "Показать закладки")
        };
        let glyph = if selected.is_some() {
            "bookmark.fill"
        } else {
            "bookmark"
        };
        configure_icon(&self.bookmark, glyph, title);
        self.apply_bookmark_palette(Palette::for_view(&self.root));
    }

    pub(super) fn bookmarks_are_open(&self) -> bool {
        !self.bookmarks.view.isHidden()
    }

    pub(super) fn open_bookmarks(&self, controller: &Controller, saved: &SavedAddresses) {
        self.bookmarks.populate(saved, controller);
        self.bookmarks.set_open(true);
    }

    pub(super) fn reveal_selected_bookmark(&self) {
        self.bookmarks.reveal_selection();
    }

    pub(super) fn close_bookmarks(&self) {
        self.bookmarks.set_open(false);
    }

    pub(super) fn contains_bookmark_event(&self, event: &NSEvent) -> bool {
        if !self.is_panel_event(event) {
            return false;
        }
        let point = self
            .root
            .convertPoint_fromView(event.locationInWindow(), None);
        NSMouseInRect(point, self.host_plate.frame(), true)
            || NSMouseInRect(point, self.bookmarks.view.frame(), true)
    }

    pub(super) fn is_panel_event(&self, event: &NSEvent) -> bool {
        self.root
            .window()
            .is_some_and(|window| window.windowNumber() == event.windowNumber())
    }

    pub(super) fn update_run_enabled(&self) {
        let editable = self.host.isEditable();
        let address = self.host_string();
        self.clear.setHidden(!editable || address.is_empty());
        self.run.setEnabled(!editable || !address.trim().is_empty());
        self.apply_run_palette(Palette::for_view(&self.root));
    }

    fn apply_run_palette(&self, palette: Palette) {
        let (fill, edge, ink) = if !self.host.isEditable() {
            (palette.button, palette.edge, palette.text)
        } else if self.run.isEnabled() {
            (palette.active, palette.active, palette.on_accent)
        } else {
            (palette.inset, palette.edge, palette.soft)
        };
        background(&self.run, 7.0, fill);
        outline(&self.run, 1.0, edge);
        self.run.setContentTintColor(Some(&color(ink)));
    }

    fn apply_bookmark_palette(&self, palette: Palette) {
        self.clear.setContentTintColor(Some(&color(palette.soft)));
        let open = self.bookmarks_are_open();
        if open {
            background(&self.bookmark, 5.0, palette.bookmark_selection);
            self.bookmarks
                .apply_palette(palette, self.lang, self.host.isEditable());
        } else if let Some(layer) = self.bookmark.layer() {
            layer.setBackgroundColor(None);
        }
        outline(
            &self.host_plate,
            1.0,
            if open { palette.active } else { palette.edge },
        );
        let ink = if self.bookmarks.selected.get().is_some() {
            palette.accent
        } else {
            palette.muted
        };
        self.bookmark.setContentTintColor(Some(&color(ink)));
    }

    fn is_pinned(&self) -> bool {
        self.pin.state() == NSControlStateValueOn
    }

    fn apply_pin_palette(&self, palette: Palette) {
        let (glyph, title, fill, ink) = if self.is_pinned() {
            (
                "pin.fill",
                self.lang.t("Unpin panel", "Открепить панель"),
                palette.selection,
                palette.accent,
            )
        } else {
            (
                "pin",
                self.lang.t(
                    "Keep panel above other windows",
                    "Закрепить панель поверх окон",
                ),
                palette.inset,
                palette.muted,
            )
        };
        configure_icon(&self.pin, glyph, title);
        background(&self.pin, 7.0, fill);
        self.pin.setContentTintColor(Some(&color(ink)));
    }

    fn apply_window_pinning(&self, window: &NSWindow) {
        let number = window.windowNumber();
        if self.is_pinned() {
            let original = self
                .unpinned_window
                .get()
                .filter(|original| original.number == number)
                .unwrap_or_else(|| UnpinnedWindow {
                    number,
                    level: window.level(),
                    collection_behavior: window.collectionBehavior(),
                    hides_on_deactivate: window.hidesOnDeactivate(),
                });
            self.unpinned_window.set(Some(original));
            self.popover
                .setBehavior(NSPopoverBehavior::ApplicationDefined);

            use NSWindowCollectionBehavior as Behavior;
            let mut collection = original.collection_behavior;
            collection.remove(
                Behavior::MoveToActiveSpace
                    | Behavior::FullScreenPrimary
                    | Behavior::FullScreenNone
                    | Behavior::Primary
                    | Behavior::Auxiliary,
            );
            collection.insert(
                Behavior::CanJoinAllSpaces
                    | Behavior::FullScreenAuxiliary
                    | Behavior::CanJoinAllApplications,
            );
            window.setCollectionBehavior(collection);
            window.setHidesOnDeactivate(false);
            window.setLevel(original.level.max(NSStatusWindowLevel));
            window.orderFrontRegardless();
        } else {
            self.popover.setBehavior(NSPopoverBehavior::Transient);
            if let Some(original) = self
                .unpinned_window
                .take()
                .filter(|original| original.number == number)
            {
                window.setCollectionBehavior(original.collection_behavior);
                window.setHidesOnDeactivate(original.hides_on_deactivate);
                window.setLevel(original.level);
            }
        }
    }

    pub(super) fn pin_changed(&self) {
        if let Some(window) = self.root.window() {
            self.apply_window_pinning(&window);
        }
        self.apply_pin_palette(Palette::for_view(&self.root));
    }

    fn apply_palette(&self, palette: Palette) {
        background(&self.surface, 0.0, palette.panel);
        background(&self.logo_tile, 7.0, palette.inset);
        self.logo.setContentTintColor(Some(&color(palette.accent)));
        background(&self.host_plate, 6.0, palette.field);
        outline(&self.host_plate, 1.0, palette.edge);
        self.host.setTextColor(Some(&color(palette.text)));
        let placeholder = text(self.lang.t("Domain, URL or IP", "Домен, URL или IP"));
        let ink = color(palette.muted);
        // SAFETY: the attribute key is an AppKit constant and its value is an NSColor.
        let styled = unsafe {
            let attributes =
                NSDictionary::from_slices(&[NSForegroundColorAttributeName], &[ink.as_ref()]);
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                &placeholder,
                Some(&attributes),
            )
        };
        self.host.setPlaceholderAttributedString(Some(&styled));
        self.value.setTextColor(Some(&color(palette.text)));
        self.unit.setTextColor(Some(&color(palette.muted)));
        self.meter
            .colors(palette.track, palette.active, palette.error);
        segment_appearance(&self.modes, palette);
        self.apply_bookmark_palette(palette);
        self.apply_pin_palette(palette);
        self.settings.apply_palette(palette);
        segment_appearance(&self.settings_tabs, palette);
        for label in &self.interface_panel.labels {
            label.setTextColor(Some(&color(palette.text)));
        }
        self.interface_panel
            .login_hint
            .setTextColor(Some(&color(palette.muted)));
    }

    pub(super) fn show(&self) {
        let button = &*self.indicator.button;
        if button.window().is_some() && self.indicator.item.isVisible() {
            self.sync_appearance();
            self.popover.showRelativeToRect_ofView_preferredEdge(
                button.bounds(),
                button,
                NSRectEdge::MinY,
            );
            if let Some(window) = self.root.window() {
                if self.is_pinned() {
                    self.apply_window_pinning(&window);
                }
                if self.host.isEditable() && self.host_string().is_empty() {
                    window.makeFirstResponder(Some(&self.host));
                } else {
                    window.makeFirstResponder(None);
                }
            }
        }
    }

    pub(super) fn dismiss_or_raise(&self) {
        if self.is_pinned() {
            if let Some(window) = self.root.window() {
                window.orderFrontRegardless();
            }
        } else {
            self.popover.close();
        }
    }

    pub(super) fn open_menu(&self) {
        if !self.is_pinned() {
            self.popover.close();
        }
        self.menu.popUpMenuPositioningItem_atLocation_inView(
            None,
            NSPoint::new(0.0, 0.0),
            Some(&self.indicator.button),
        );
    }

    fn sync_appearance(&self) {
        // The menu bar's appearance can be dark even when applications are light.
        // SAFETY: the appearance names are AppKit's immutable string constants.
        let appearance = unsafe {
            match self.theme.get() {
                Theme::System => None,
                Theme::Light => NSAppearance::appearanceNamed(NSAppearanceNameAqua),
                Theme::Dark => NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua),
            }
        }
        .unwrap_or_else(|| NSApplication::sharedApplication(self.root.mtm()).effectiveAppearance());
        if self.popover.appearance().as_deref() != Some(&*appearance) {
            self.popover.setAppearance(Some(&appearance));
        }
    }

    fn set_panel_size(&self, size: NSSize) {
        // Full-size content colors the native arrow as well. Keep the controls inside
        // AppKit's safe area regardless of which edge the arrow is attached to.
        let insets = self.surface.safeAreaInsets();
        let outer = NSSize::new(
            size.width + insets.left + insets.right,
            size.height + insets.top + insets.bottom,
        );
        if self.popover.contentSize() != outer {
            self.popover.setContentSize(outer);
        }
        let frame = NSRect::new(self.surface.safeAreaRect().origin, size);
        if self.root.frame() != frame {
            self.root.setFrame(frame);
        }
        self.size.set(size);
    }

    pub(super) fn set_fill(&self, ratio: f64) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.indicator.meter.set_ratio(ratio);
        self.meter.set_ratio(ratio);
        CATransaction::commit();
    }

    pub(super) fn render(&self, state: &State, now: Instant) {
        self.render_sample(state, now, None);
    }

    pub(super) fn animate_history(&self, now: Instant, scale: Option<ChartScale>) {
        if self.popover.isShown() && !self.history.view.isHidden() {
            self.history.animate(now, scale);
        }
    }

    pub(super) fn render_sample(
        &self,
        state: &State,
        now: Instant,
        chart_duration: Option<Duration>,
    ) {
        let lang = self.lang;
        self.theme.set(state.interface.theme);
        self.indicator.render(state, lang);
        let ratio = state.animation.value(now);
        let running = state.monitor.is_some();
        let controls = (running, state.settings_open);
        let previous = self.last_controls.replace(Some(controls));
        if previous != Some(controls) {
            if running && !previous.is_some_and(|(was_running, _)| was_running) {
                if let Some(window) = self.host.window() {
                    if self.host.currentEditor().is_some() {
                        window.makeFirstResponder(None);
                    }
                }
            }
            self.host.setEditable(!running);
            self.update_run_enabled();
            let (glyph, title) = if running {
                (
                    "stop.fill",
                    lang.t("Stop monitoring", "Остановить проверку"),
                )
            } else {
                (
                    "play.fill",
                    lang.t("Start monitoring", "Запустить проверку"),
                )
            };
            configure_icon(&self.run, glyph, title);
            configure_icon(
                &self.options_button,
                "gearshape",
                if state.settings_open {
                    lang.t("Hide settings", "Свернуть параметры")
                } else {
                    lang.t("Settings", "Настройки")
                },
            );
        }
        self.modes.setSelectedSegment(state.mode.segment());
        // Only the status item needs live rendering while the popover is closed.
        if self.size.get().height > 0.0 && !self.popover.isShown() {
            self.set_fill(ratio);
            return;
        }

        self.sync_appearance();
        let palette = Palette::for_view(&self.root);
        let theme_changed = self.palette.replace(Some(palette)) != Some(palette);
        if theme_changed {
            self.apply_palette(palette);
        }
        if theme_changed || previous != Some(controls) {
            let (fill, ink) = if state.settings_open {
                (palette.selection, palette.accent)
            } else {
                (palette.inset, palette.muted)
            };
            background(&self.options_button, 7.0, fill);
            self.options_button.setContentTintColor(Some(&color(ink)));
            self.apply_run_palette(palette);
            self.apply_bookmark_palette(palette);
        }
        let pulse = state.mode == Mode::Pulse;
        let width = if pulse { WIDTH } else { MINIMAL_WIDTH };
        let latest = state.cycle.latest();
        let waiting = running && latest.is_none();
        let lost = latest.is_some_and(Sample::is_loss);
        let has_error = state.notice.is_some();
        let reply = match latest {
            Some(Sample::Reply(ms)) => Some(ms),
            _ => None,
        };
        let dot_color = if lost || has_error {
            palette.error
        } else if waiting {
            palette.active
        } else if running {
            palette.ok
        } else {
            palette.soft
        };
        background(&self.status_light, 3.0, dot_color);
        self.meter.state(latest, lang);
        self.value
            .setStringValue(&text(&reply.map_or_else(|| "—".into(), |ms| lang.rtt(ms))));
        self.value.sizeToFit();
        self.value
            .setFrameOrigin(NSPoint::new(INSET - 2.0, METRIC_Y));
        self.value.setAccessibilityLabel(Some(&text(&format!(
            "{}: {}",
            lang.t("Latency", "Задержка"),
            lang.latency(reply),
        ))));
        self.unit.setHidden(reply.is_none());
        let value_frame = self.value.frame();
        self.unit.setFrameOrigin(NSPoint::new(
            value_frame.origin.x + value_frame.size.width + 1.0,
            METRIC_Y + 14.0,
        ));
        self.count
            .set(&state.cycle.checks.to_string(), palette.muted, palette.soft);
        self.maximum
            .set(&lang.latency(state.cycle.peak), palette.muted, palette.soft);

        let (notice, detail) = if let Some(issue) = &state.notice {
            (lang.t(issue.label.0, issue.label.1), issue.detail.as_str())
        } else if waiting {
            (
                lang.t("Waiting for the first reply…", "Ожидание первого ответа…"),
                "",
            )
        } else if matches!(latest, Some(Sample::Timeout)) {
            (
                lang.t(
                    "No reply before the timeout.",
                    "Нет ответа до истечения таймаута.",
                ),
                "",
            )
        } else if matches!(latest, Some(Sample::NetworkError)) {
            (
                lang.t(
                    "Network error. Retrying…",
                    "Ошибка сети. Повторяем проверку…",
                ),
                "",
            )
        } else {
            ("", "")
        };
        self.message.setStringValue(&text(notice));
        self.message
            .setToolTip((!detail.is_empty()).then(|| text(detail)).as_deref());
        let message_color = if has_error || lost {
            color(palette.error)
        } else {
            color(palette.muted)
        };
        self.message.setTextColor(Some(&message_color));
        self.message.setHidden(notice.is_empty());

        let notice_width = width - 2.0 * INSET + 4.0;
        let mut bottom = if pulse { 154.0_f64 } else { 147.0_f64 };
        if !notice.is_empty() {
            let notice_height = self.message.cell().map_or(17.0, |cell| {
                cell.cellSizeForBounds(rect(0.0, 0.0, notice_width, 44.0))
                    .height
                    .ceil()
                    .max(17.0)
            });
            self.message
                .setFrame(rect(INSET - 2.0, NOTICE_Y, notice_width, notice_height));
            bottom = bottom.max(NOTICE_Y + notice_height + 5.0);
        }
        self.history.view.setHidden(!pulse);
        if pulse {
            self.history
                .view
                .setFrameOrigin(NSPoint::new(INSET, bottom));
            self.history
                .render(state, lang, palette, now, chart_duration);
            bottom += History::HEIGHT;
        }
        let ping_page = state.settings_page == SettingsPage::Ping;
        self.settings_tabs.setHidden(!state.settings_open);
        self.settings
            .view
            .setHidden(!state.settings_open || !ping_page);
        self.interface_panel
            .view
            .setHidden(!state.shows_interface_settings());
        if state.settings_open {
            bottom += if pulse { 8.0 } else { 13.0 };
            self.settings_tabs
                .setFrameOrigin(NSPoint::new(INSET, bottom));
            self.settings_tabs
                .setSelectedSegment(isize::from(ping_page));
            bottom += 31.0;
            if ping_page {
                self.settings
                    .view
                    .setFrameOrigin(NSPoint::new(INSET, bottom));
                self.settings.pending.setHidden(!running);
                bottom += SettingsPanel::HEIGHT - if running { 0.0 } else { 24.0 };
            } else {
                self.interface_panel
                    .view
                    .setFrameOrigin(NSPoint::new(INSET, bottom));
                self.interface_panel.select(state.interface);
                bottom += self.interface_panel.view.frame().size.height;
            }
        }
        let panel_size = NSSize::new(width, bottom + INSET);
        self.set_panel_size(panel_size);
        self.bookmarks.layout(self.host_plate.frame(), panel_size);
        self.set_fill(ratio);
    }
}
