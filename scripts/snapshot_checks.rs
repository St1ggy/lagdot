fn click(button: &NSButton) {
    assert!(button.isEnabled());
    // SAFETY: offscreen checks run on the main thread with live control targets.
    unsafe { button.performClick(None) };
}

fn bookmark_button_at(ui: &Ui, y: f64) -> Retained<NSButton> {
    let point = ui
        .bookmarks
        .view
        .convertPoint_toView(NSPoint::new(16.0, y), Some(&ui.surface));
    ui.root
        .hitTest(point)
        .expect("selector hit")
        .downcast::<NSButton>()
        .expect("bookmark button at hit point")
}

fn bookmark_footer(ui: &Ui) -> Retained<NSButton> {
    bookmark_button_at(ui, ui.bookmarks.view.bounds().size.height - 14.0)
}

fn verify_bookmark_actions(controller: &Controller) {
    let ui = controller.ui();
    let parts = controller.ivars();
    ui.modes.setSelectedSegment(0);
    controller.handle_action(Action::Mode as isize);
    {
        let mut saved = parts.saved.borrow_mut();
        *saved = SavedAddresses::default();
        for i in 1..=8 {
            saved.add(&format!("https://node-{i}.example.net/status"));
        }
    }

    ui.set_host_string("");
    controller.refresh_saved_address();
    assert!(ui.clear.isHidden());
    assert!(!ui.run.isEnabled());
    click(&ui.bookmark);
    assert!(ui.bookmarks_are_open());
    assert!(!bookmark_footer(&ui).isEnabled());
    click(&ui.bookmark);
    assert!(!ui.bookmarks_are_open());

    ui.set_host_string("https://NODE-8.EXAMPLE.NET/other-path");
    controller.refresh_saved_address();
    assert!(!ui.bookmarks_are_open());
    assert_eq!(ui.bookmarks.selected.get(), Some(7));
    click(&ui.bookmark);
    let selected = bookmark_button_at(&ui, 33.0);
    assert_eq!(selected.tag(), 7, "scroll to the matching bookmark");
    click(&selected);
    assert_eq!(ui.host_string(), "https://node-8.example.net/status");
    assert!(!ui.bookmarks_are_open());
    assert!(parts.state.borrow().monitor.is_none());

    click(&ui.bookmark);
    click(&ui.clear);
    assert!(ui.host_string().is_empty() && ui.clear.isHidden());
    assert!(ui.bookmarks_are_open());
    assert!(!bookmark_footer(&ui).isEnabled());
    assert_eq!(parts.saved.borrow().entries().len(), 8);
    click(&ui.bookmark);

    ui.set_host_string("https://new.example.net/status");
    controller.refresh_saved_address();
    assert!(!ui.clear.isHidden() && ui.run.isEnabled());
    click(&ui.bookmark);
    click(&bookmark_footer(&ui));
    assert!(!ui.bookmarks_are_open());
    assert!(
        parts
            .preferences
            .saved_addresses()
            .find("new.example.net")
            .is_some()
    );
    click(&ui.bookmark);
    click(&bookmark_footer(&ui));
    assert!(
        parts
            .preferences
            .saved_addresses()
            .find("new.example.net")
            .is_none()
    );
    assert_eq!(parts.saved.borrow().entries().len(), 8);

    let now = Instant::now();
    let (monitor, _events) = crate::ping::Monitor::for_snapshot(now);
    parts.state.borrow_mut().monitor = Some(monitor);
    ui.render(&parts.state.borrow(), now);
    assert!(!ui.host.isEditable() && ui.clear.isHidden());
    click(&ui.bookmark);
    assert!(!bookmark_button_at(&ui, 13.0).isEnabled());
    assert!(bookmark_footer(&ui).isEnabled());
    click(&ui.run);
    assert!(!ui.bookmarks_are_open() && ui.host.isEditable());
    assert!(parts.state.borrow().monitor.is_none());
}

fn verify_ping_settings(controller: &Controller) {
    let ui = controller.ui();
    let [interval, packet, timeout] = &ui.settings.fields;
    for (field, value) in [(interval, " 0,025 "), (packet, "128"), (timeout, "250")] {
        field.input.setStringValue(&text(value));
    }
    ui.settings.numeric.setState(NSControlStateValueOff);
    assert_eq!(
        ui.settings.read().unwrap(),
        Settings {
            interval: Duration::from_millis(25),
            packet_size: 128,
            timeout: Duration::from_millis(250),
            numeric: false,
        }
    );
    for (field, valid, invalid) in [
        (interval, ["0.01", "600"], ["0.009", "600.001", "NaN", ""]),
        (packet, ["16", "65507"], ["15", "65508", "56.5", "inf"]),
        (timeout, ["10", "60000"], ["9", "60001", "10.5", "-1"]),
    ] {
        let original = field.input.stringValue();
        for input in valid {
            field.input.setStringValue(&text(input));
            assert!(ui.settings.read().is_ok(), "{input}");
        }
        for input in invalid {
            field.input.setStringValue(&text(input));
            assert_eq!(ui.settings.read(), Err(field.spec.error), "{input}");
        }
        field.input.setStringValue(&original);
    }
    interval.set(1.0);
    interval.input.setStringValue(&text("1.45"));
    interval.stepper.setDoubleValue(1.1);
    controller.handle_action(Action::IntervalStep as isize);
    assert_eq!(
        ui.settings.read().unwrap().interval,
        Duration::from_millis(1550)
    );

    ui.set_host_string("not a host");
    click(&ui.run);
    assert_eq!(
        ui.message.stringValue().to_string(),
        ui.lang.t(
            "Enter a domain, URL or IP address.",
            "Введите домен, URL или IP-адрес.",
        )
    );
    ui.set_host_string("example.net");
    packet.input.setStringValue(&text("15"));
    click(&ui.run);
    assert!(!ui.settings.view.isHidden());
    assert_eq!(
        ui.message.stringValue().to_string(),
        ui.lang.t(packet.spec.error.0, packet.spec.error.1)
    );
    assert!(controller.ivars().state.borrow().monitor.is_none());
    packet.set(56.0);
}

fn verify_interface_changes_during_monitoring(controller: &Controller) {
    let ui = controller.ui();
    let now = Instant::now();
    let (monitor, _events) = crate::ping::Monitor::for_snapshot(now);
    {
        let mut state = controller.ivars().state.borrow_mut();
        state.stop();
        state.monitor = Some(monitor);
        state.cycle.record(Sample::Reply(24.0), now);
    }
    ui.set_host_string("example.net");
    ui.settings_tabs.setSelectedSegment(0);
    controller.handle_action(Action::SettingsPage as isize);
    ui.interface_panel.history.selectItemAtIndex(3);
    controller.handle_action(Action::InterfaceHistory as isize);
    ui.interface_panel.theme.selectItemAtIndex(2);
    controller.handle_action(Action::InterfaceTheme as isize);
    let language = match ui.lang {
        Language::English => LanguageChoice::Russian,
        Language::Russian => LanguageChoice::English,
    };
    ui.interface_panel
        .language
        .selectItemAtIndex(language as isize);
    controller.handle_action(Action::InterfaceLanguage as isize);

    let updated = controller.ui();
    assert!(!std::rc::Rc::ptr_eq(&ui, &updated));
    assert!(updated.lang == language.language());
    assert_eq!(updated.host_string(), "example.net");
    assert!(!updated.host.isEditable());
    assert_eq!(
        updated.settings.read().unwrap().interval,
        Duration::from_millis(1550)
    );
    assert!(!updated.settings.read().unwrap().numeric);
    assert_eq!(
        updated.maximum.value.stringValue().to_string(),
        updated.lang.latency(Some(24.0))
    );
    let saved = controller.ivars().preferences.interface();
    assert_eq!(saved.history, 20);
    assert!(saved.theme == Theme::Dark && saved.language == language);
    assert!(updated.theme.get() == Theme::Dark);

    updated.modes.setSelectedSegment(1);
    controller.handle_action(Action::Mode as isize);
    assert!(!updated.history.view.isHidden());
    let style = updated
        .history
        .view
        .viewWithTag(Action::ChartStyle as isize)
        .unwrap()
        .downcast::<NSSegmentedControl>()
        .unwrap();
    for (segment, expected) in [
        (0, ChartStyle::Bars),
        (1, ChartStyle::Ecg),
        (2, ChartStyle::Wave),
    ] {
        style.setSelectedSegment(segment);
        controller.handle_action(Action::ChartStyle as isize);
        assert!(updated.chart_style() == expected);
        assert!(controller.ivars().preferences.chart_style() == expected);
    }
    assert_eq!(controller.ivars().state.borrow().cycle.checks, 1);
    click(&updated.run);
}

fn verify_monitor_events(controller: &Controller) {
    use crate::ping::{Event, ProbeError};

    let ui = controller.ui();
    let parts = controller.ivars();
    let now = Instant::now();
    let (monitor, events) = crate::ping::Monitor::for_snapshot(now);
    parts.state.borrow_mut().monitor = Some(monitor);
    events
        .send(Event::Sample(Sample::Reply(24.0), now))
        .unwrap();
    controller.handle_tick();
    assert_eq!(ui.value.stringValue().to_string(), "24");
    assert!(!ui.unit.isHidden());
    for (sample, expected) in [
        (
            Sample::Timeout,
            ui.lang.t(
                "No reply before the timeout.",
                "Нет ответа до истечения таймаута.",
            ),
        ),
        (
            Sample::NetworkError,
            ui.lang.t(
                "Network error. Retrying…",
                "Ошибка сети. Повторяем проверку…",
            ),
        ),
    ] {
        events.send(Event::Sample(sample, Instant::now())).unwrap();
        controller.handle_tick();
        assert!(parts.state.borrow().monitor.is_some());
        assert_eq!(ui.message.stringValue().to_string(), expected);
        assert!(ui.unit.isHidden());
    }
    assert_eq!(parts.state.borrow().cycle.checks, 3);
    assert_eq!(parts.state.borrow().cycle.peak, Some(24.0));

    for (error, title) in [
        (
            ProbeError::Lookup("fixture DNS failure".into()),
            ui.lang
                .t("Couldn’t resolve the host.", "Не удалось найти хост."),
        ),
        (
            ProbeError::Command("fixture command failure".into()),
            ui.lang
                .t("Ping stopped with an error.", "Ping завершился с ошибкой."),
        ),
    ] {
        let detail = match &error {
            ProbeError::Lookup(detail) | ProbeError::Command(detail) => detail.clone(),
        };
        let (monitor, events) = crate::ping::Monitor::for_snapshot(Instant::now());
        parts.state.borrow_mut().monitor = Some(monitor);
        events.send(Event::Error(error)).unwrap();
        controller.handle_tick();
        assert_eq!(ui.message.stringValue().to_string(), title);
        assert_eq!(ui.message.toolTip().unwrap().to_string(), detail);
        assert!(ui.host.isEditable() && parts.state.borrow().monitor.is_none());
        assert_eq!(parts.state.borrow().cycle.checks, 0);
    }

    let (monitor, events) = crate::ping::Monitor::for_snapshot(Instant::now());
    parts.state.borrow_mut().monitor = Some(monitor);
    drop(events);
    controller.handle_tick();
    assert!(parts.state.borrow().monitor.is_none());
    assert_eq!(
        ui.message.stringValue().to_string(),
        ui.lang
            .t("Ping stopped unexpectedly.", "Ping неожиданно остановился.",)
    );
}

pub(super) fn check_offscreen_actions(controller: &Controller) {
    verify_bookmark_actions(controller);
    verify_ping_settings(controller);
    verify_interface_changes_during_monitoring(controller);
    verify_monitor_events(controller);
    assert!(controller.ui().surface.window().is_none());
}
