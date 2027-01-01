#!/usr/bin/env python3
"""Render the LagDot panel and status indicator to PNGs without showing windows."""

import argparse
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory


CONTROLLER = r"""
pub fn snapshot() {
    let mtm = MainThreadMarker::new().unwrap();
    autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(mtm);
        assert_eq!(app.activationPolicy(), NSApplicationActivationPolicy::Prohibited);
        let controller = Controller::new(mtm);
        controller.install_ui();
        ui::snapshot(&controller);
        ui::check_offscreen_actions(&controller);
        controller.ivars().preferences.store.removePersistentDomainForName(&text(BUNDLE_ID));
        assert!(!app.isActive());
        assert!(app.windows().iter().all(|window| !window.isVisible()));
        println!("Offscreen UI checks passed.");
    });
}
"""

MONITOR = r"""
impl Monitor {
    pub(crate) fn for_snapshot(started_at: Instant) -> (Self, Sender<Event>) {
        let (sender, events) = mpsc::channel();
        let (stop, _) = mpsc::channel();
        (
            Self {
                events,
                started_at,
                interval: Duration::from_secs(1),
                stop,
                process: Arc::new(Process::default()),
            },
            sender,
        )
    }
}
"""

WAVE_CHECK = r"""
pub(super) fn assert_wave_color_transition(palette: Palette, mtm: MainThreadMarker) {
    let view = PlotView::new(rect(0.0, 0.0, INNER, PLOT_HEIGHT), mtm);
    let mut cycle = Cycle::default();
    let reply = Sample::Reply((BOTTOM - ECG_MID) / AMPLITUDE);
    let now = Instant::now();
    for sample in [reply, Sample::Timeout, reply] {
        cycle.record(sample, now);
    }
    let frame = ChartFrame::from_measurements(cycle.measurements(), DEFAULT_HISTORY);
    let scale = ChartScale { gain: 1.0, zero_ratio: 0.0 };
    let points: Vec<_> = frame.wave_points(scale).map(|(_, point)| point).collect();
    let enter = points[1].incoming.unwrap();
    let leave = points[2].incoming.unwrap();
    view.ivars().set(Some(PlotData {
        style: ChartStyle::Wave, frame, scale, palette, ecg: None,
    }));
    let bounds = view.bounds();
    let bitmap = view.bitmapImageRepForCachingDisplayInRect(bounds).expect("Wave bitmap");
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
    let x_scale = bitmap.pixelsWide() as f64 / bounds.size.width;
    let y = bitmap.pixelsHigh() / 2;
    let space = objc2_app_kit::NSColorSpace::sRGBColorSpace();
    let blue = color(palette.active).redComponent();
    let red = color(palette.error).redComponent();
    let tint = |point: NSPoint| {
        let x = (point.x * x_scale).floor() as isize;
        // Use the most covered pixel near the centerline. The transparent fixture lets
        // the hue be measured independently of antialiasing and the runner's backing scale.
        let pixel = (y - 1..=y + 1)
            .filter_map(|row| bitmap.colorAtX_y(x, row))
            .max_by(|a, b| a.alphaComponent().total_cmp(&b.alphaComponent()))
            .unwrap();
        assert!(pixel.alphaComponent() > 0.45, "Wave stroke missing at {point:?}");
        let component = pixel.colorUsingColorSpace(&space).unwrap().redComponent();
        (component - blue) / (red - blue)
    };
    for fraction in [0.25, 0.5, 0.75] {
        let incoming = tint(enter.point(fraction));
        let outgoing = tint(leave.point(1.0 - fraction));
        assert!((incoming - fraction).abs() < 0.15, "Wave entry tint at {fraction}: {incoming}");
        assert!((outgoing - incoming).abs() < 0.1, "Wave exit tint at {fraction}: {outgoing}");
    }
    let spiral = points[1].spiral.as_ref().unwrap();
    let center = tint(spiral.point(0.5));
    assert!((center - 1.0).abs() < 0.1, "Wave spiral should stay red: {center}");
}
"""

CAPTURE = r"""
fn save_snapshot(view: &NSView, name: &str) {
    let bounds = view.bounds();
    let bitmap = view.bitmapImageRepForCachingDisplayInRect(bounds).expect("bitmap");
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
    // SAFETY: the empty dictionary contains no invalid image-representation properties.
    let data = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
    .expect("PNG representation");
    assert!(data.writeToFile_atomically(&text(name), true), "write {name}");
}

pub(super) fn snapshot(controller: &Controller) {
    let ui = controller.ui();
    let app = NSApplication::sharedApplication(controller.mtm());
    ui.set_host_string("example.com");
    controller.refresh_saved_address();
    let now = Instant::now();
    let started = now - Duration::from_secs(11);
    let (monitor, _events) = crate::ping::Monitor::for_snapshot(started);
    let mut state = controller.ivars().state.borrow_mut();
    // Capture a known fixture regardless of the installed app's preferences.
    state.interface = InterfaceSettings {
        history: DEFAULT_HISTORY,
        language: LanguageChoice::System,
        theme: Theme::System,
    };
    state.settings_page = SettingsPage::Interface;
    state.monitor = Some(monitor);
    for (i, sample) in [
        Sample::Reply(60.0), Sample::Reply(25.0), Sample::Reply(28.0),
        Sample::Reply(32.0), Sample::Reply(18.0), Sample::Reply(42.0),
        Sample::Reply(19.0), Sample::Timeout, Sample::Reply(27.0), Sample::Reply(24.0),
    ].into_iter().enumerate() {
        state.cycle.record(sample, started + Duration::from_secs(i as u64 + 1));
    }
    let peak = state.cycle.peak;
    state.chart_scale.update(peak, false, now);
    state.animation.update(0.4, None, now);

    // SAFETY: the appearance names are AppKit's immutable string constants.
    let appearances = unsafe { [("light", NSAppearanceNameAqua), ("dark", NSAppearanceNameDarkAqua)] };
    assert!(controller.ivars().login_item.is_none());
    for (name, appearance) in appearances {
        let appearance = NSAppearance::appearanceNamed(appearance);
        app.setAppearance(appearance.as_deref());
        ui.surface.setAppearance(appearance.as_deref());
        ui.indicator.button.setAppearance(appearance.as_deref());
        history::assert_wave_color_transition(Palette::for_view(&ui.surface), controller.mtm());
        ui.update_login_item(Some(SMAppServiceStatus::NotRegistered), None);
        assert!(ui.interface_panel.login_item.isEnabled() && !ui.wants_login_item());
        assert!(ui.interface_panel.login_hint.isHidden());
        for (mode, style, settings, label) in [
            (Mode::Minimal, ChartStyle::Bars, false, "minimal"),
            (Mode::Pulse, ChartStyle::Bars, false, "bars"),
            (Mode::Pulse, ChartStyle::Ecg, false, "ecg"),
            (Mode::Pulse, ChartStyle::Wave, false, "wave"),
            (Mode::Pulse, ChartStyle::Wave, true, "interface"),
        ] {
            state.mode = mode;
            state.chart_style = style;
            state.settings_open = settings;
            ui.render(&state, now);
            ui.surface.setFrameSize(ui.root.frame().size);
            ui.surface.layoutSubtreeIfNeeded();
            save_snapshot(&ui.surface, &format!("{name}-{label}.png"));
        }
        save_snapshot(&ui.indicator.view, &format!("{name}-status-active.png"));
        drop(state);
        // SAFETY: this is an offscreen control on the main thread with a live controller target.
        unsafe { ui.interface_panel.login_item.performClick(None) };
        assert!(!ui.interface_panel.login_item.isEnabled() && !ui.wants_login_item());
        assert!(!ui.interface_panel.login_hint.isHidden());
        state = controller.ivars().state.borrow_mut();
        state.mode = Mode::Minimal;
        ui.update_login_item(Some(SMAppServiceStatus::Enabled), None);
        assert!(ui.wants_login_item() && ui.interface_panel.login_hint.isHidden());
        ui.update_login_item(Some(SMAppServiceStatus::RequiresApproval), None);
        assert!(ui.wants_login_item() && !ui.interface_panel.login_hint.isHidden());
        ui.render(&state, now);
        ui.surface.setFrameSize(ui.root.frame().size);
        ui.surface.layoutSubtreeIfNeeded();
        save_snapshot(&ui.surface, &format!("{name}-login-approval.png"));
    }
    state.stop();
    for (name, appearance) in appearances {
        let appearance = NSAppearance::appearanceNamed(appearance);
        ui.indicator.button.setAppearance(appearance.as_deref());
        ui.render(&state, now);
        save_snapshot(&ui.indicator.view, &format!("{name}-status-stopped.png"));
    }
    state.mode = Mode::Minimal;
    state.settings_open = false;
    drop(state);
    {
        let mut saved = controller.ivars().saved.borrow_mut();
        *saved = SavedAddresses::default();
        for host in ["example.com", "1.1.1.1", "9.9.9.9"] {
            saved.add(host);
        }
    }
    for (name, appearance) in appearances {
        let appearance = NSAppearance::appearanceNamed(appearance);
        app.setAppearance(appearance.as_deref());
        ui.surface.setAppearance(appearance.as_deref());
        for (mode, label) in [(Mode::Minimal, "bookmarks"), (Mode::Pulse, "pulse-bookmarks")] {
            controller.ivars().state.borrow_mut().mode = mode;
            ui.set_host_string("9.9.9.9");
            controller.refresh_saved_address();
            ui.render(&controller.ivars().state.borrow(), now);
            let panel_size = ui.popover.contentSize();
            let metric_frame = ui.value.frame();
            controller.handle_action(Action::Bookmarks as isize);
            assert!(ui.bookmarks_are_open());
            assert_eq!(ui.popover.contentSize(), panel_size, "bookmarks resized the panel");
            assert_eq!(ui.value.frame(), metric_frame, "bookmarks moved the latency reading");
            assert_eq!(ui.bookmarks.selected.get(), Some(2));
            let selector = &ui.bookmarks.view;
            let frame = selector.frame();
            let field = ui.host_plate.frame();
            assert_eq!(frame.origin.x, field.origin.x);
            assert_eq!(frame.size.width, field.size.width);
            assert!(frame.origin.y + frame.size.height <= ui.root.bounds().size.height);
            let point = selector.convertPoint_toView(
                NSPoint::new(14.0, frame.size.height / 2.0),
                Some(&ui.surface),
            );
            assert!(ui.root.hitTest(point).unwrap().isDescendantOf(selector));
            ui.surface.setFrameSize(ui.root.frame().size);
            ui.surface.layoutSubtreeIfNeeded();
            save_snapshot(&ui.surface, &format!("{name}-{label}.png"));
            controller.handle_action(Action::Bookmarks as isize);
            assert!(!ui.bookmarks_are_open());
            assert_eq!(ui.popover.contentSize(), panel_size);
        }
    }
    assert!(ui.surface.window().is_none());
    assert!(ui.indicator.button.window().is_none());
}
"""


def substitute(source, old, new):
    if source.count(old) != 1:
        raise ValueError(f"Expected a single snapshot hook: {old.strip()}")
    return source.replace(old, new)


def configure_preview(source):
    main = source / "main.rs"
    content = substitute(main.read_text(), "macos::run()", "macos::snapshot()")
    main.write_text(substitute(content, "mod macos;", "#[allow(dead_code)]\nmod macos;"))
    controller = source / "macos.rs"
    snapshot_domain = f"dev.lagdot.snapshot.{source.parent.name}"
    controller.write_text(
        substitute(controller.read_text(), '"dev.lagdot.app"', f'"{snapshot_domain}"') + CONTROLLER
    )
    monitor = source / "ping.rs"
    monitor.write_text(monitor.read_text() + MONITOR)
    history = source / "macos/ui/history.rs"
    history.write_text(history.read_text() + WAVE_CHECK)
    ui = source / "macos/ui.rs"
    content = ui.read_text()
    start = content.index("        let status_bar = NSStatusBar::systemStatusBar();")
    stop = content.index("        target(&button, controller, Action::Status);", start)
    content = (
        content[:start]
        + "        let button = NSButton::initWithFrame(NSButton::alloc(controller.mtm()),\n"
        + "            rect(0.0, 0.0, STATUS_WIDTH + 4.0, 26.0));\n"
        + content[stop:]
    )
    content = substitute(content, "    item: Retained<NSStatusItem>,\n", "")
    content = substitute(
        content, "    button: Retained<NSStatusBarButton>,", "    button: Retained<NSButton>,"
    )
    content = substitute(content, "            item,\n", "")
    content = substitute(content, "NSRectEdge,", "")
    content = substitute(
        content, "lang: Language, existing: Option<&Indicator>",
        "lang: Language, _existing: Option<&Indicator>",
    )
    content = substitute(
        content,
        """        if self.size.get().height > 0.0 && !self.popover.isShown() {
            self.set_fill(ratio);
            return;
        }
""",
        "",
    )
    show = content.index("    pub(super) fn show(&self) {")
    next_method = content.index("    pub(super) fn dismiss_or_raise", show)
    content = (
        content[:show]
        + '    pub(super) fn show(&self) { panic!("Snapshot must never show a panel"); }\n\n'
        + content[next_method:]
    )
    checks = Path(__file__).with_name("snapshot_checks.rs").read_text()
    ui.write_text(content + CAPTURE + "\n" + checks)


def main():
    project = Path(__file__).resolve().parents[1]
    target = project / "target"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", nargs="?", type=Path, default=target / "snapshots")
    args = parser.parse_args()
    output = args.output.resolve()
    target.mkdir(exist_ok=True)
    with TemporaryDirectory(prefix="snapshot-", dir=target) as directory:
        preview = Path(directory)
        shutil.copytree(project / "src", preview / "src")
        shutil.copy2(project / "Cargo.lock", preview)
        manifest = preview / "Cargo.toml"
        manifest.write_text(
            (project / "Cargo.toml").read_text()
            + '\n[[bin]]\nname = "lagdot-snapshot"\npath = "src/main.rs"\n'
        )
        configure_preview(preview / "src")
        subprocess.run(
            [
                "cargo", "build", "--locked", "--bin", "lagdot-snapshot",
                "--manifest-path", str(manifest), "--target-dir", str(target),
            ],
            check=True,
        )
        for language in ("ru", "en"):
            destination = output / language
            destination.mkdir(parents=True, exist_ok=True)
            subprocess.run(
                [str(target / "debug/lagdot-snapshot"), "-AppleLanguages", f"({language})"],
                cwd=destination,
                check=True,
                timeout=30,
            )
    print(f"Offscreen PNGs: {output}")


if __name__ == "__main__":
    main()
