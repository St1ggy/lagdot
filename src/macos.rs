mod addresses;
mod ui;

use crate::ping::{
    self, Cycle, DEFAULT_HISTORY, Event, HISTORY_CHOICES, Monitor, ProbeError, Sample, Settings,
};
use addresses::SavedAddresses;
use block2::RcBlock;
use objc2::rc::{Retained, Weak, autoreleasepool};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSControl,
    NSControlTextEditingDelegate, NSEvent, NSEventMask, NSEventType, NSPopoverDelegate,
    NSTextFieldDelegate, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSBundle, NSDictionary, NSKeyValueChangeKey, NSKeyValueObservingOptions, NSLocale,
    NSNotification, NSObject, NSObjectNSKeyValueObserverRegistration, NSObjectProtocol, NSRunLoop,
    NSRunLoopCommonModes, NSString, NSTimer, NSUserDefaults,
};
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};
use ui::{Ui, ecg_lookback, text};

const BUNDLE_ID: &str = "dev.lagdot.app";
const LEGACY_BUNDLE_ID: &str = "dev.pingy.app";
const SAMPLE_TRANSITION: Duration = Duration::from_millis(220);
const TOGGLE_SAVED: isize = -1;
const ESCAPE_KEY: u16 = 53;
const APPEARANCE_KEY: &str = "effectiveAppearance";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Language {
    English,
    Russian,
}

impl Language {
    fn preferred() -> Self {
        let languages = NSLocale::preferredLanguages();
        for i in 0..languages.count() {
            let locale = languages.objectAtIndex(i).to_string();
            match locale.split(['-', '_']).next() {
                Some("ru") => return Self::Russian,
                Some("en") => return Self::English,
                _ => {}
            }
        }
        Self::English
    }

    fn t<'a>(self, en: &'a str, ru: &'a str) -> &'a str {
        match self {
            Self::English => en,
            Self::Russian => ru,
        }
    }

    fn number(self, value: f64, decimals: usize) -> String {
        let value = format!("{value:.decimals$}");
        match self {
            Self::English => value,
            Self::Russian => value.replace('.', ","),
        }
    }

    fn rtt(self, ms: f64) -> String {
        let precision = if ms == 0.0 {
            0
        } else if ms < 1.0 {
            2
        } else if ms < 10.0 {
            1
        } else {
            0
        };
        if (0.0..0.01).contains(&ms) && ms > 0.0 {
            format!("<{}", self.number(0.01, 2))
        } else {
            self.number(ms, precision)
        }
    }

    fn milliseconds(self) -> &'static str {
        self.t("ms", "мс")
    }

    fn latency(self, value: Option<f64>) -> String {
        value.map_or_else(
            || "—".into(),
            |ms| format!("{} {}", self.rtt(ms), self.milliseconds()),
        )
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum LanguageChoice {
    #[default]
    System,
    Russian,
    English,
}

impl LanguageChoice {
    const ALL: [Self; 3] = [Self::System, Self::Russian, Self::English];

    fn language(self) -> Language {
        match self {
            Self::System => Language::preferred(),
            Self::Russian => Language::Russian,
            Self::English => Language::English,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Russian => "ru",
            Self::English => "en",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

#[derive(Clone, Copy)]
struct InterfaceSettings {
    history: usize,
    language: LanguageChoice,
    theme: Theme,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SettingsPage {
    #[default]
    Interface,
    Ping,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Minimal,
    Pulse,
}

impl Mode {
    fn segment(self) -> isize {
        isize::from(self == Self::Pulse)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ChartStyle {
    Bars,
    #[default]
    Ecg,
    Wave,
}

impl ChartStyle {
    const ALL: [Self; 3] = [Self::Bars, Self::Ecg, Self::Wave];

    fn key(self) -> &'static str {
        match self {
            Self::Bars => "bars",
            Self::Ecg => "ecg",
            Self::Wave => "wave",
        }
    }

    fn segment(self) -> isize {
        self as isize
    }
}

#[derive(Clone, Copy)]
#[repr(isize)]
enum Action {
    Status = 1,
    Run,
    Mode,
    Settings,
    IntervalStep,
    PacketStep,
    TimeoutStep,
    Bookmarks,
    ChartStyle,
    Pin,
    SettingsPage,
    InterfaceHistory,
    InterfaceLanguage,
    InterfaceTheme,
    ClearAddress,
    LoginItem,
}

struct Preferences {
    store: Retained<NSUserDefaults>,
}

impl Preferences {
    fn new(bundled: bool) -> Self {
        let bundle_id = text(BUNDLE_ID);
        let store = if bundled {
            let store = NSUserDefaults::standardUserDefaults();
            Self::import_previous_domain(&store, &text(LEGACY_BUNDLE_ID), &bundle_id);
            store
        } else {
            NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&bundle_id))
                .unwrap_or_else(NSUserDefaults::standardUserDefaults)
        };
        Self { store }
    }

    fn import_previous_domain(store: &NSUserDefaults, previous: &NSString, current: &NSString) {
        if store.persistentDomainForName(current).is_some() {
            return;
        }
        if let Some(values) = store.persistentDomainForName(previous) {
            // SAFETY: macOS returned these values as a valid property-list dictionary.
            unsafe { store.setPersistentDomain_forName(&values, current) };
        }
    }

    fn host(&self) -> String {
        self.store
            .stringForKey(&text("host"))
            .map_or_else(String::new, |value| value.to_string())
    }

    fn mode(&self) -> Mode {
        if self
            .store
            .stringForKey(&text("mode"))
            .is_some_and(|value| *value == *text("minimal"))
        {
            Mode::Minimal
        } else {
            Mode::Pulse
        }
    }

    fn save_mode(&self, mode: Mode) {
        let value = text(if mode == Mode::Minimal {
            "minimal"
        } else {
            "pulse"
        });
        // SAFETY: the stored value is an NSString, a valid property-list type.
        unsafe { self.store.setObject_forKey(Some(&value), &text("mode")) };
    }

    fn chart_style(&self) -> ChartStyle {
        self.store
            .stringForKey(&text("chartStyle"))
            .and_then(|value| {
                ChartStyle::ALL
                    .into_iter()
                    .find(|style| *value == *text(style.key()))
            })
            .unwrap_or_default()
    }

    fn save_chart_style(&self, style: ChartStyle) {
        // SAFETY: the stored value is an NSString, a valid property-list type.
        unsafe {
            self.store
                .setObject_forKey(Some(&text(style.key())), &text("chartStyle"));
        }
    }

    fn interface(&self) -> InterfaceSettings {
        let history = self.store.integerForKey(&text("historyLength"));
        let language = self.store.stringForKey(&text("interfaceLanguage"));
        let theme = self.store.stringForKey(&text("interfaceTheme"));
        InterfaceSettings {
            history: HISTORY_CHOICES
                .into_iter()
                .find(|count| *count as isize == history)
                .unwrap_or(DEFAULT_HISTORY),
            language: LanguageChoice::ALL
                .into_iter()
                .find(|choice| language.as_deref() == Some(&*text(choice.key())))
                .unwrap_or_default(),
            theme: Theme::ALL
                .into_iter()
                .find(|choice| theme.as_deref() == Some(&*text(choice.key())))
                .unwrap_or_default(),
        }
    }

    fn save_interface(&self, settings: InterfaceSettings) {
        self.store
            .setInteger_forKey(settings.history as isize, &text("historyLength"));
        // SAFETY: both settings are stored as NSString property-list values.
        unsafe {
            self.store.setObject_forKey(
                Some(&text(settings.language.key())),
                &text("interfaceLanguage"),
            );
            self.store
                .setObject_forKey(Some(&text(settings.theme.key())), &text("interfaceTheme"));
        }
    }

    fn settings(&self) -> Settings {
        let defaults = Settings::default();
        let read = |key, min, max, fallback| {
            let value = self.store.integerForKey(&text(key));
            u64::try_from(value)
                .ok()
                .filter(|v| (min..=max).contains(v))
                .unwrap_or(fallback)
        };
        Settings {
            interval: Duration::from_millis(read(
                "intervalMs",
                Settings::MIN_INTERVAL_MS,
                Settings::MAX_INTERVAL_MS,
                1000,
            )),
            packet_size: read(
                "packetSize",
                Settings::MIN_PACKET_SIZE.into(),
                Settings::MAX_PACKET_SIZE.into(),
                56,
            ) as u16,
            timeout: Duration::from_millis(read(
                "timeoutMs",
                Settings::MIN_TIMEOUT_MS,
                Settings::MAX_TIMEOUT_MS,
                1000,
            )),
            numeric: if self.store.objectForKey(&text("numeric")).is_some() {
                self.store.boolForKey(&text("numeric"))
            } else {
                defaults.numeric
            },
        }
    }

    fn save(&self, host: &str, settings: Settings) {
        self.save_host(host);
        self.store
            .setInteger_forKey(settings.interval.as_millis() as isize, &text("intervalMs"));
        self.store
            .setInteger_forKey(settings.packet_size as isize, &text("packetSize"));
        self.store
            .setInteger_forKey(settings.timeout.as_millis() as isize, &text("timeoutMs"));
        self.store
            .setBool_forKey(settings.numeric, &text("numeric"));
    }

    fn save_host(&self, host: &str) {
        // SAFETY: the stored value is an NSString, a valid property-list type.
        unsafe {
            self.store
                .setObject_forKey(Some(&text(host)), &text("host"))
        };
    }

    fn saved_addresses(&self) -> SavedAddresses {
        let mut saved = SavedAddresses::default();
        if let Some(values) = self.store.stringArrayForKey(&text("savedAddresses")) {
            for index in 0..values.count() {
                saved.add(&values.objectAtIndex(index).to_string());
            }
        }
        saved
    }

    fn save_addresses(&self, saved: &SavedAddresses) {
        let entries: Vec<_> = saved
            .entries()
            .iter()
            .map(|address| text(&address.input))
            .collect();
        let entries = NSArray::from_retained_slice(&entries);
        // SAFETY: the stored array contains only property-list strings.
        unsafe {
            self.store
                .setObject_forKey(Some(&entries), &text("savedAddresses"));
        }
    }
}

struct Notice {
    label: (&'static str, &'static str),
    detail: String,
}

#[derive(Default)]
struct ValueAnimation {
    change: Option<(Instant, Duration, f64)>,
    target: f64,
}

fn eased_progress(started: Instant, now: Instant, duration: Duration) -> f64 {
    let progress =
        (now.saturating_duration_since(started).as_secs_f64() / duration.as_secs_f64()).min(1.0);
    progress * progress * (3.0 - 2.0 * progress)
}

impl ValueAnimation {
    fn value(&self, now: Instant) -> f64 {
        let Some((started, duration, from)) = self.change else {
            return self.target;
        };
        from + (self.target - from) * eased_progress(started, now, duration)
    }

    fn update(&mut self, to: f64, duration: Option<Duration>, now: Instant) {
        self.change = match duration {
            None => None,
            Some(_) if to == self.target => return,
            Some(duration) => Some((now, duration, self.value(now))),
        };
        self.target = to;
    }

    fn frame(&mut self, now: Instant) -> Option<f64> {
        let (started, duration, _) = self.change?;
        if now.duration_since(started) >= duration {
            self.change = None;
        }
        Some(self.value(now))
    }
}

#[derive(Clone, Copy)]
struct ChartScale {
    gain: f64,
    zero_ratio: f64,
}

impl ChartScale {
    fn ratio(self, ms: f64) -> f64 {
        if ms == 0.0 {
            self.zero_ratio
        } else {
            (ms * self.gain).min(1.0)
        }
    }
}

#[derive(Default)]
struct ChartScaleAnimation {
    gain: ValueAnimation,
    zero_ratio: ValueAnimation,
    initialized: bool,
}

impl ChartScaleAnimation {
    fn update(&mut self, peak: Option<f64>, animate: bool, now: Instant) {
        let Some(peak) = peak else {
            *self = Self::default();
            return;
        };
        let duration = (animate && self.initialized).then_some(SAMPLE_TRANSITION);
        // Interpolate the height per millisecond so even a large new peak
        // moves existing points evenly through the transition.
        let (gain, zero_ratio) = if peak == 0.0 {
            (0.0, 1.0)
        } else {
            (peak.recip().min(f64::MAX), 0.0)
        };
        self.gain.update(gain, duration, now);
        self.zero_ratio.update(zero_ratio, duration, now);
        self.initialized = true;
    }

    fn value(&self, now: Instant) -> ChartScale {
        ChartScale {
            gain: self.gain.value(now),
            zero_ratio: self.zero_ratio.value(now),
        }
    }

    fn frame(&mut self, now: Instant) -> Option<ChartScale> {
        let gain = self.gain.frame(now);
        let zero = self.zero_ratio.frame(now);
        (gain.is_some() || zero.is_some()).then(|| self.value(now))
    }
}

struct State {
    mode: Mode,
    chart_style: ChartStyle,
    settings_open: bool,
    settings_page: SettingsPage,
    interface: InterfaceSettings,
    cycle: Cycle,
    monitor: Option<Monitor>,
    timer: Option<Retained<NSTimer>>,
    animation: ValueAnimation,
    chart_scale: ChartScaleAnimation,
    notice: Option<Notice>,
}

impl State {
    fn shows_interface_settings(&self) -> bool {
        self.settings_open && self.settings_page == SettingsPage::Interface
    }

    fn stop(&mut self) {
        self.monitor = None;
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
        self.cycle = Cycle::default();
        self.animation = ValueAnimation::default();
        self.chart_scale = ChartScaleAnimation::default();
        self.notice = None;
    }
}

struct ControllerIvars {
    lang: Cell<Language>,
    preferences: Preferences,
    login_item: Option<Retained<SMAppService>>,
    state: RefCell<State>,
    saved: RefCell<SavedAddresses>,
    ui: RefCell<Option<Rc<Ui>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; all access is on the main thread.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ControllerIvars]
    #[name = "LagDotController"]
    struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    unsafe impl NSControlTextEditingDelegate for Controller {
        #[unsafe(method(controlTextDidChange:))]
        fn host_changed(&self, _notification: &NSNotification) {
            if let Some(ui) = self.ivars().ui.borrow().as_ref() {
                ui.update_run_enabled();
                self.refresh_saved_address();
            }
        }
    }

    unsafe impl NSTextFieldDelegate for Controller {}

    unsafe impl NSPopoverDelegate for Controller {
        #[unsafe(method(popoverDidClose:))]
        fn popover_did_close(&self, _notification: &NSNotification) {
            if !self.ui().popover.isShown() {
                self.dismiss_bookmarks();
            }
        }
    }

    unsafe impl NSApplicationDelegate for Controller {
        #[unsafe(method(applicationDidBecomeActive:))]
        fn application_did_become_active(&self, _notification: &NSNotification) {
            let ui = self.ui();
            let Ok(state) = self.ivars().state.try_borrow() else {
                return;
            };
            if ui.popover.isShown() && state.shows_interface_settings() {
                self.refresh_login_item(&ui);
                ui.render(&state, Instant::now());
            }
        }

        #[unsafe(method(applicationDidResignActive:))]
        fn application_did_resign_active(&self, _notification: &NSNotification) {
            self.dismiss_bookmarks();
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _notification: &NSNotification) {
            self.stop_observing_appearance();
            self.remember_preferences();
            self.ivars().state.borrow_mut().stop();
        }
    }

    impl Controller {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn appearance_changed(
            &self,
            _key_path: Option<&NSString>,
            _object: Option<&AnyObject>,
            _change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            _context: *mut c_void,
        ) {
            if let Ok(state) = self.ivars().state.try_borrow() {
                if state.interface.theme == Theme::System {
                    self.ui().render(&state, Instant::now());
                }
            }
        }

        #[unsafe(method(lagdotAction:))]
        fn action(&self, sender: &NSControl) {
            self.handle_action(sender.tag());
        }

        #[unsafe(method(lagdotSavedAddress:))]
        fn saved_address(&self, sender: &NSControl) {
            self.choose_saved_action(sender.tag());
        }

        #[unsafe(method(lagdotTick:))]
        fn tick(&self, _timer: &NSTimer) {
            self.handle_tick();
        }

        #[unsafe(method(lagdotQuit:))]
        fn quit(&self, _item: &AnyObject) {
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }
    }
);

impl Controller {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let bundled =
            NSBundle::mainBundle().bundleIdentifier().as_deref() == Some(&*text(BUNDLE_ID));
        let preferences = Preferences::new(bundled);
        let mode = preferences.mode();
        let chart_style = preferences.chart_style();
        let interface = preferences.interface();
        let saved = preferences.saved_addresses();
        // SAFETY: SMAppService is available on macOS 13+, and LagDot requires macOS 14+.
        let login_item = bundled.then(|| unsafe { SMAppService::mainAppService() });
        let this = Self::alloc(mtm).set_ivars(ControllerIvars {
            lang: Cell::new(interface.language.language()),
            preferences,
            login_item,
            saved: RefCell::new(saved),
            state: RefCell::new(State {
                mode,
                chart_style,
                settings_open: false,
                settings_page: SettingsPage::default(),
                interface,
                cycle: Cycle::default(),
                monitor: None,
                timer: None,
                animation: ValueAnimation::default(),
                chart_scale: ChartScaleAnimation::default(),
                notice: None,
            }),
            ui: RefCell::new(None),
        });
        // SAFETY: the ivars have been initialized, and NSObject initializes the instance.
        unsafe { objc2::msg_send![super(this), init] }
    }

    fn install_ui(&self) {
        self.ivars().ui.replace(Some(Rc::new(Ui::new(self))));
    }

    fn observe_appearance(&self) {
        let app = NSApplication::sharedApplication(self.mtm());
        // SAFETY: AppKit reports appearance changes on the main thread. The observer
        // implements the KVO selector and is removed before the controller is released.
        unsafe {
            app.addObserver_forKeyPath_options_context(
                self,
                &text(APPEARANCE_KEY),
                NSKeyValueObservingOptions::empty(),
                ptr::null_mut(),
            );
        }
    }

    fn stop_observing_appearance(&self) {
        let app = NSApplication::sharedApplication(self.mtm());
        // SAFETY: run registers this observer once before starting the application loop.
        unsafe {
            app.removeObserver_forKeyPath_context(self, &text(APPEARANCE_KEY), ptr::null_mut());
        }
    }

    fn ui(&self) -> Rc<Ui> {
        self.ivars()
            .ui
            .borrow()
            .as_ref()
            .expect("installed interface")
            .clone()
    }

    fn remember_preferences(&self) {
        let ui = self.ui();
        if let Ok(settings) = ui.settings.read() {
            self.ivars().preferences.save(&ui.host_string(), settings);
        }
    }

    fn refresh_saved_address(&self) {
        let ui = self.ui();
        let host = ping::host_from_input(&ui.host_string());
        let selected = host
            .as_deref()
            .and_then(|host| self.ivars().saved.borrow().find(host));
        ui.update_bookmark(selected, host.is_some());
    }

    fn refresh_login_item(&self, ui: &Ui) {
        // SAFETY: the retained service represents this app on a supported macOS version.
        let status = self
            .ivars()
            .login_item
            .as_ref()
            .map(|item| unsafe { item.status() });
        ui.update_login_item(status, None);
    }

    fn change_login_item(&self, ui: &Ui) {
        let Some(item) = &self.ivars().login_item else {
            ui.update_login_item(None, None);
            return;
        };
        let enabled = ui.wants_login_item();
        // SAFETY: this is the signed bundle's main app service. The user toggled the checkbox.
        let result = unsafe {
            if enabled {
                item.registerAndReturnError()
            } else {
                item.unregisterAndReturnError()
            }
        };
        // SAFETY: the retained service represents this app on a supported macOS version.
        let status = unsafe { item.status() };
        let reached = matches!(
            (enabled, status),
            (
                true,
                SMAppServiceStatus::Enabled | SMAppServiceStatus::RequiresApproval
            ) | (false, SMAppServiceStatus::NotRegistered)
        );
        let error = result.err().filter(|_| !reached);
        ui.update_login_item(Some(status), error.as_deref());
    }

    fn dismiss_bookmarks(&self) {
        let ui = self.ui();
        if ui.bookmarks_are_open() {
            ui.close_bookmarks();
            self.refresh_saved_address();
        }
    }

    fn handle_bookmark_event(&self, event: &NSEvent) -> bool {
        let ui = self.ui();
        if !ui.bookmarks_are_open() {
            return false;
        }
        if event.r#type() == NSEventType::KeyDown {
            if event.keyCode() == ESCAPE_KEY && ui.is_panel_event(event) {
                self.dismiss_bookmarks();
                return true;
            }
        } else if !ui.contains_bookmark_event(event) {
            self.dismiss_bookmarks();
        }
        false
    }

    fn bookmark_event_monitor(&self) -> Option<Retained<AnyObject>> {
        let controller = Weak::new(self);
        let handler = RcBlock::new(move |event: NonNull<NSEvent>| {
            if let Some(controller) = controller.load() {
                // SAFETY: AppKit provides a live event and calls local monitors on the main thread.
                if controller.handle_bookmark_event(unsafe { event.as_ref() }) {
                    return ptr::null_mut();
                }
            }
            event.as_ptr()
        });
        let mask = NSEventMask::KeyDown
            | NSEventMask::LeftMouseDown
            | NSEventMask::RightMouseDown
            | NSEventMask::OtherMouseDown;
        // SAFETY: the handler returns the live event supplied by AppKit or nil to consume Escape.
        unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &handler) }
    }

    fn choose_saved_action(&self, tag: isize) {
        let ui = self.ui();
        let parts = self.ivars();
        if !ui.bookmarks_are_open() {
            return;
        }
        if tag == TOGGLE_SAVED {
            let mut saved = parts.saved.borrow_mut();
            if !saved.toggle(&ui.host_string()) {
                return;
            }
            parts.preferences.save_addresses(&saved);
        } else if let Ok(index) = usize::try_from(tag) {
            let mut state = parts.state.borrow_mut();
            if state.monitor.is_some() {
                return;
            }
            let saved = parts.saved.borrow();
            let Some(address) = saved.entries().get(index) else {
                return;
            };
            ui.set_host_string(&address.input);
            parts.preferences.save_host(&address.input);
            state.notice = None;
        }
        self.dismiss_bookmarks();
        ui.render(&parts.state.borrow(), Instant::now());
    }

    fn handle_action(&self, action: isize) {
        let ui = self.ui();
        let parts = self.ivars();
        if action == Action::Status as isize {
            let app = NSApplication::sharedApplication(self.mtm());
            if app
                .currentEvent()
                .is_some_and(|event| event.r#type() == NSEventType::RightMouseUp)
            {
                ui.open_menu();
            } else if ui.popover.isShown() {
                ui.dismiss_or_raise();
            } else {
                app.activate();
                if parts.state.borrow().shows_interface_settings() {
                    self.refresh_login_item(&ui);
                }
                ui.show();
                ui.render(&parts.state.borrow(), Instant::now());
            }
            return;
        }

        if action == Action::Pin as isize {
            ui.pin_changed();
            return;
        }

        if [
            Action::InterfaceHistory,
            Action::InterfaceLanguage,
            Action::InterfaceTheme,
        ]
        .iter()
        .any(|choice| *choice as isize == action)
        {
            self.apply_interface_settings(&ui);
            return;
        }

        if action == Action::Bookmarks as isize {
            if ui.bookmarks_are_open() {
                self.dismiss_bookmarks();
            } else {
                ui.open_bookmarks(self, &parts.saved.borrow());
                self.refresh_saved_address();
                ui.render(&parts.state.borrow(), Instant::now());
                ui.reveal_selected_bookmark();
            }
            return;
        }

        let mut state = parts.state.borrow_mut();
        if action == Action::Run as isize {
            self.dismiss_bookmarks();
            if state.monitor.is_some() {
                state.stop();
            } else {
                self.start(&mut state);
            }
        } else if action == Action::ClearAddress as isize {
            if state.monitor.is_none() {
                ui.clear_address();
                state.notice = None;
                self.refresh_saved_address();
            }
        } else if action == Action::Settings as isize {
            state.settings_open = !state.settings_open;
            if state.shows_interface_settings() {
                self.refresh_login_item(&ui);
            }
        } else if action == Action::SettingsPage as isize {
            state.settings_page = ui.settings_page();
            if state.shows_interface_settings() {
                self.refresh_login_item(&ui);
            }
        } else if action == Action::LoginItem as isize {
            self.change_login_item(&ui);
        } else if action == Action::Mode as isize {
            state.mode = if ui.modes.selectedSegment() == 0 {
                Mode::Minimal
            } else {
                Mode::Pulse
            };
            parts.preferences.save_mode(state.mode);
        } else if action == Action::ChartStyle as isize {
            state.chart_style = ui.chart_style();
            parts.preferences.save_chart_style(state.chart_style);
        } else {
            ui.settings.update_step(action);
        }
        ui.render(&state, Instant::now());
    }

    fn apply_interface_settings(&self, ui: &Ui) {
        let parts = self.ivars();
        let interface = ui.interface_settings();
        parts.preferences.save_interface(interface);
        parts.state.borrow_mut().interface = interface;
        let language = interface.language.language();
        let ui = if parts.lang.replace(language) == language {
            self.ui()
        } else {
            let shown = ui.popover.isShown();
            let localized = Rc::new(ui.localized(self));
            parts.ui.replace(Some(localized.clone()));
            self.refresh_saved_address();
            self.refresh_login_item(&localized);
            localized.render(&parts.state.borrow(), Instant::now());
            if shown {
                localized.show();
            }
            localized
        };
        ui.render(&parts.state.borrow(), Instant::now());
    }

    fn start(&self, state: &mut State) {
        let ui = self.ui();
        let input = ui.host_string();
        let Some(host) = ping::host_from_input(&input) else {
            state.notice = Some(Notice {
                label: (
                    "Enter a domain, URL or IP address.",
                    "Введите домен, URL или IP-адрес.",
                ),
                detail: String::new(),
            });
            return;
        };
        let settings = match ui.settings.read() {
            Ok(settings) => settings,
            Err(message) => {
                state.settings_open = true;
                state.settings_page = SettingsPage::Ping;
                state.notice = Some(Notice {
                    label: message,
                    detail: String::new(),
                });
                return;
            }
        };
        state.stop();
        self.ivars().preferences.save(&input, settings);
        match Monitor::start(host, settings) {
            Ok(monitor) => {
                state.cycle = Cycle::with_lookback(ecg_lookback(monitor.interval));
                state.monitor = Some(monitor);
                // SAFETY: lagdotTick: is a void selector taking an NSTimer, and uses the main run loop.
                let timer = unsafe {
                    let timer = NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                        1.0 / 40.0,
                        self.as_ref(),
                        sel!(lagdotTick:),
                        None,
                        true,
                    );
                    NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
                    timer
                };
                state.timer = Some(timer);
            }
            Err(error) => {
                state.notice = Some(Notice {
                    label: ("Couldn’t start ping.", "Не удалось запустить ping."),
                    detail: error.to_string(),
                });
            }
        }
    }

    fn handle_tick(&self) {
        let ui = self.ui();
        let mut state = self.ivars().state.borrow_mut();
        let mut changed = false;
        while let Some(monitor) = &state.monitor {
            match monitor.events.try_recv() {
                Ok(Event::Sample(sample, at)) => {
                    state.cycle.record(sample, at);
                    changed = true;
                }
                Ok(Event::Error(error)) => {
                    state.stop();
                    state.notice = Some(match error {
                        ProbeError::Lookup(detail) => Notice {
                            label: ("Couldn’t resolve the host.", "Не удалось найти хост."),
                            detail,
                        },
                        ProbeError::Command(detail) => Notice {
                            label: ("Ping stopped with an error.", "Ping завершился с ошибкой."),
                            detail,
                        },
                    });
                    changed = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    state.stop();
                    state.notice = Some(Notice {
                        label: ("Ping stopped unexpectedly.", "Ping неожиданно остановился."),
                        detail: String::new(),
                    });
                    changed = true;
                    break;
                }
            }
        }
        let now = Instant::now();
        if changed {
            let animate = !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
            let duration = state.monitor.as_ref().filter(|_| animate).map(|monitor| {
                SAMPLE_TRANSITION.min(monitor.interval.max(Duration::from_millis(50)))
            });
            let ratio = match state.cycle.latest() {
                Some(Sample::Reply(ms)) => state.cycle.ratio(ms),
                _ => 0.0,
            };
            let peak = state.cycle.peak;
            state.animation.update(ratio, duration, now);
            state.chart_scale.update(peak, animate, now);
            ui.render_sample(&state, now, duration);
        } else {
            if let Some(frame) = state.animation.frame(now) {
                ui.set_fill(frame);
            }
            ui.animate_history(now, state.chart_scale.frame(now));
        }
    }
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("LagDot must start on the main thread");
    autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let controller = Controller::new(mtm);
        controller.install_ui();
        controller.observe_appearance();
        controller.refresh_saved_address();
        let bookmark_monitor = controller.bookmark_event_monitor();
        app.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        controller
            .ui()
            .render(&controller.ivars().state.borrow(), Instant::now());
        app.run();
        if let Some(monitor) = bookmark_monitor {
            // SAFETY: this token was returned by AppKit when installing the local monitor.
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_preferences(domain: &NSString) -> Preferences {
        Preferences {
            store: NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(domain))
                .expect("test preference domain"),
        }
    }

    #[test]
    fn app_rename_imports_existing_preferences_once() {
        autoreleasepool(|_| {
            let domain = format!("dev.lagdot.migration-test.{}", std::process::id());
            let previous = text(&format!("{domain}.old"));
            let current = text(&format!("{domain}.new"));
            let old = test_preferences(&previous);
            let new = test_preferences(&current);
            let address = "https://example.com/status";
            let mut bookmarks = SavedAddresses::default();
            bookmarks.add(address);
            old.save_host(address);
            old.save_addresses(&bookmarks);

            Preferences::import_previous_domain(&new.store, &previous, &current);
            let imported_host = new.host();
            let imported_bookmarks = new.saved_addresses();
            new.save_host("example.net");
            Preferences::import_previous_domain(&new.store, &previous, &current);
            let retained_host = new.host();

            new.store.removePersistentDomainForName(&current);
            old.store.removePersistentDomainForName(&previous);

            assert_eq!(imported_host, address);
            assert_eq!(imported_bookmarks.entries()[0].input, address);
            assert_eq!(retained_host, "example.net");
        });
    }

    #[test]
    fn preferences_round_trip_across_instances_including_numeric_off() {
        autoreleasepool(|_| {
            let domain = text(&format!(
                "dev.lagdot.round-trip-test.{}",
                std::process::id()
            ));
            let preferences = test_preferences(&domain);
            let settings = Settings {
                interval: Duration::from_millis(125),
                packet_size: 128,
                timeout: Duration::from_millis(2500),
                numeric: false,
            };
            preferences.save("https://example.net/status", settings);
            preferences.save_mode(Mode::Minimal);
            preferences.save_chart_style(ChartStyle::Wave);
            preferences.save_interface(InterfaceSettings {
                history: 20,
                language: LanguageChoice::English,
                theme: Theme::Dark,
            });
            let reloaded = test_preferences(&domain);
            let observed_settings = reloaded.settings();
            let host = reloaded.host();
            let mode = reloaded.mode();
            let style = reloaded.chart_style();
            let interface = reloaded.interface();
            reloaded.store.removePersistentDomainForName(&domain);

            assert_eq!(observed_settings, settings);
            assert_eq!(host, "https://example.net/status");
            assert!(matches!(mode, Mode::Minimal));
            assert!(matches!(style, ChartStyle::Wave));
            assert_eq!(interface.history, 20);
            assert!(matches!(interface.language, LanguageChoice::English));
            assert!(matches!(interface.theme, Theme::Dark));
        });
    }

    #[test]
    fn falls_back_to_defaults_for_out_of_range_or_unknown_preferences() {
        autoreleasepool(|_| {
            let domain = text(&format!(
                "dev.lagdot.invalid-prefs-test.{}",
                std::process::id()
            ));
            let preferences = test_preferences(&domain);
            let store = &preferences.store;
            for (key, value) in [
                ("intervalMs", 9),
                ("packetSize", 65_508),
                ("timeoutMs", 60_001),
                ("historyLength", 12),
            ] {
                store.setInteger_forKey(value, &text(key));
            }
            for key in ["mode", "chartStyle", "interfaceLanguage", "interfaceTheme"] {
                // SAFETY: this fixture stores a valid property-list string containing an unknown option.
                unsafe { store.setObject_forKey(Some(&text("obsolete")), &text(key)) };
            }
            let settings = preferences.settings();
            let mode = preferences.mode();
            let style = preferences.chart_style();
            let interface = preferences.interface();
            store.removePersistentDomainForName(&domain);

            assert_eq!(settings, Settings::default());
            assert!(matches!(mode, Mode::Pulse));
            assert!(matches!(style, ChartStyle::Ecg));
            assert_eq!(interface.history, 10);
            assert!(matches!(interface.language, LanguageChoice::System));
            assert!(matches!(interface.theme, Theme::System));
        });
    }

    #[test]
    fn formats_latency_in_both_languages_without_rounding_tiny_replies_to_zero() {
        for (latency, english, russian) in [
            (None, "—", "—"),
            (Some(0.0), "0 ms", "0 мс"),
            (Some(0.006), "<0.01 ms", "<0,01 мс"),
            (Some(0.123), "0.12 ms", "0,12 мс"),
            (Some(4.23), "4.2 ms", "4,2 мс"),
            (Some(35.64), "36 ms", "36 мс"),
        ] {
            assert_eq!(Language::English.latency(latency), english);
            assert_eq!(Language::Russian.latency(latency), russian);
        }
    }

    #[test]
    fn indicator_fill_retargets_from_its_current_value_and_can_update_immediately() {
        let mut fill = ValueAnimation::default();
        let now = Instant::now();
        let duration = Duration::from_millis(200);
        fill.update(1.0, Some(duration), now);
        assert_eq!(fill.frame(now), Some(0.0));
        let midway = now + duration / 2;
        assert_eq!(fill.frame(midway), Some(0.5));

        fill.update(0.0, Some(duration), midway);
        assert_eq!(fill.frame(midway), Some(0.5));
        assert_eq!(fill.frame(midway + duration / 2), Some(0.25));
        assert_eq!(fill.frame(midway + duration), Some(0.0));
        assert_eq!(fill.frame(midway + duration * 2), None);

        fill.update(1.0, Some(duration), now + duration * 3);
        fill.update(0.75, None, now + duration * 3);
        assert_eq!(fill.value(now + duration * 3), 0.75);
        assert_eq!(fill.frame(now + duration * 3), None);
    }
}
