use super::{Palette, TopView, background, color, icon, label, outline, plain_button, rect, text};
use crate::macos::{Controller, Language, SavedAddresses, TOGGLE_SAVED};
use objc2::rc::Retained;
use objc2::{MainThreadOnly, sel};
use objc2_app_kit::{
    NSAccessibility, NSAutoresizingMaskOptions, NSButton, NSImageView, NSScrollView,
    NSScrollerStyle, NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use std::cell::{Cell, RefCell};

const HEADER: f64 = 25.0;
const ROW: f64 = 24.0;
const FOOTER: f64 = 35.0;
const VISIBLE_ROWS: usize = 4;
const GAP: f64 = 6.0;

struct BookmarkRow {
    button: Retained<NSButton>,
    name: Retained<NSTextField>,
    check: Retained<NSImageView>,
}

pub(super) struct BookmarkSelector {
    pub(super) view: Retained<TopView>,
    backdrop: Retained<TopView>,
    scroll: Retained<NSScrollView>,
    document: Retained<TopView>,
    heading: Retained<NSTextField>,
    empty: Retained<NSTextField>,
    separator: Retained<NSView>,
    footer: Retained<NSButton>,
    footer_title: Retained<NSTextField>,
    footer_icon: Retained<NSImageView>,
    rows: RefCell<Vec<BookmarkRow>>,
    pub(super) selected: Cell<Option<usize>>,
    pub(super) valid_address: Cell<bool>,
}

impl BookmarkSelector {
    pub(super) fn new(parent: &NSView, lang: Language, controller: &Controller) -> Self {
        let mtm = parent.mtm();
        let zero = rect(0.0, 0.0, 0.0, 0.0);
        let backdrop = TopView::new(zero, true, mtm);
        backdrop.setAlphaValue(0.88);
        backdrop.setHidden(true);
        parent.addSubview(&backdrop);
        let view = TopView::new(zero, false, mtm);
        view.setHidden(true);
        parent.addSubview(&view);
        let heading = label(
            &view,
            zero,
            lang.t("Bookmarks", "Закладки"),
            11.0,
            true,
            NSTextAlignment::Left,
        );
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), zero);
        scroll.setDrawsBackground(false);
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll.setAutohidesScrollers(true);
        view.addSubview(&scroll);
        let document = TopView::new(zero, false, mtm);
        scroll.setDocumentView(Some(&document));
        let empty = label(
            &document,
            zero,
            lang.t("No saved addresses", "Нет сохранённых адресов"),
            11.5,
            false,
            NSTextAlignment::Left,
        );
        let separator = NSView::initWithFrame(NSView::alloc(mtm), zero);
        view.addSubview(&separator);
        let footer = plain_button(&view, zero);
        Self::target(&footer, controller, TOGGLE_SAVED);
        let footer_content = TopView::new(zero, true, mtm);
        footer_content.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        footer.addSubview(&footer_content);
        let footer_icon = icon(&footer_content, rect(7.0, 6.0, 14.0, 14.0), "bookmark", "");
        let footer_title = label(
            &footer_content,
            zero,
            "",
            11.5,
            false,
            NSTextAlignment::Left,
        );
        footer_title.setAccessibilityElement(false);
        Self {
            view,
            backdrop,
            scroll,
            document,
            heading,
            empty,
            separator,
            footer,
            footer_title,
            footer_icon,
            rows: RefCell::new(Vec::new()),
            selected: Cell::new(None),
            valid_address: Cell::new(false),
        }
    }

    fn target(button: &NSButton, controller: &Controller, tag: isize) {
        // SAFETY: the controller owns the panel and implements lagdotSavedAddress: for NSButton.
        unsafe {
            button.setTarget(Some(controller.as_ref()));
            button.setAction(Some(sel!(lagdotSavedAddress:)));
        }
        button.setTag(tag);
    }

    pub(super) fn populate(&self, saved: &SavedAddresses, controller: &Controller) {
        let mut rows = self.rows.borrow_mut();
        for row in rows.drain(..) {
            row.button.removeFromSuperview();
        }
        let frame = rect(0.0, 0.0, 0.0, ROW);
        for (i, address) in saved.entries().iter().enumerate() {
            let button = plain_button(&self.document, frame);
            Self::target(&button, controller, i as isize);
            button.setToolTip(Some(&text(&address.input)));
            let content = TopView::new(frame, true, button.mtm());
            content.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
            button.addSubview(&content);
            let name = label(
                &content,
                rect(6.0, 3.0, 0.0, 18.0),
                &address.host,
                12.0,
                false,
                NSTextAlignment::Left,
            );
            name.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
            name.setAccessibilityElement(false);
            let check = icon(&content, rect(-22.0, 5.0, 14.0, 14.0), "checkmark", "");
            check.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
            rows.push(BookmarkRow {
                button,
                name,
                check,
            });
        }
        self.empty.setHidden(!rows.is_empty());
        self.scroll
            .contentView()
            .scrollToPoint(NSPoint::new(0.0, 0.0));
    }

    pub(super) fn set_open(&self, open: bool) {
        self.backdrop.setHidden(!open);
        self.view.setHidden(!open);
    }

    pub(super) fn layout(&self, field: NSRect, panel: NSSize) {
        if self.view.isHidden() {
            return;
        }
        let field_bottom = field.origin.y + field.size.height;
        self.backdrop.setFrame(rect(
            0.0,
            field_bottom,
            panel.width,
            panel.height - field_bottom,
        ));
        let y = field_bottom + GAP;
        let width = field.size.width;
        let max_height = panel.height - y - GAP;
        let compact = max_height < HEADER + 2.0 * ROW + FOOTER;
        let (header, row_height, footer) = if compact {
            (3.0, 20.0, 31.0)
        } else {
            (HEADER, ROW, FOOTER)
        };
        let rows = self.rows.borrow();
        let count = rows.len().max(1);
        let document_height = count as f64 * row_height;
        let list_height = (count.min(VISIBLE_ROWS) as f64 * row_height)
            .min((max_height - header - footer).max(0.0));
        let list_width = width - 10.0;
        self.view.setFrame(rect(
            field.origin.x,
            y,
            width,
            header + list_height + footer,
        ));
        self.heading.setHidden(compact);
        self.heading.setFrame(rect(11.0, 5.0, width - 22.0, 17.0));
        let scrolls = document_height > list_height;
        if self.scroll.hasVerticalScroller() != scrolls {
            self.scroll.setHasVerticalScroller(scrolls);
        }
        self.scroll
            .setFrame(rect(5.0, header, list_width, list_height));
        self.document
            .setFrameSize(NSSize::new(list_width, document_height));
        let label_y = (row_height - 18.0) / 2.0;
        self.empty
            .setFrame(rect(6.0, label_y, list_width - 12.0, 18.0));
        for (i, row) in rows.iter().enumerate() {
            row.button
                .setFrame(rect(0.0, i as f64 * row_height, list_width, row_height));
            row.name
                .setFrame(rect(6.0, label_y, list_width - 36.0, 18.0));
            row.check.setFrame(rect(
                list_width - 26.0,
                (row_height - 14.0) / 2.0,
                14.0,
                14.0,
            ));
        }
        let list_bottom = header + list_height;
        self.separator
            .setFrame(rect(9.0, list_bottom + 3.0, width - 18.0, 1.0));
        self.footer
            .setFrame(rect(5.0, list_bottom + 5.0, list_width, 24.0));
        self.footer_title
            .setFrame(rect(25.0, 4.0, list_width - 32.0, 17.0));
    }

    pub(super) fn reveal_selection(&self) {
        if let Some(index) = self.selected.get() {
            let frame = self.rows.borrow().get(index).map(|row| row.button.frame());
            if let Some(frame) = frame {
                self.document.scrollRectToVisible(frame);
            }
        }
    }

    pub(super) fn apply_palette(&self, palette: Palette, lang: Language, editable: bool) {
        background(&self.backdrop, 0.0, palette.panel);
        background(&self.view, 8.0, palette.field);
        outline(&self.view, 1.0, palette.edge);
        background(&self.separator, 0.0, palette.edge);
        self.heading.setTextColor(Some(&color(palette.muted)));
        self.empty.setTextColor(Some(&color(palette.muted)));
        let selected = self.selected.get();
        for (i, row) in self.rows.borrow().iter().enumerate() {
            let current = selected == Some(i);
            if current {
                background(&row.button, 5.0, palette.bookmark_selection);
            } else if let Some(layer) = row.button.layer() {
                layer.setBackgroundColor(None);
            }
            row.button.setEnabled(editable);
            let name = row.name.stringValue();
            let description = if current {
                text(&format!("{name}, {}", lang.t("selected", "выбрано")))
            } else {
                name
            };
            row.button.setAccessibilityLabel(Some(&description));
            row.name.setTextColor(Some(&color(if editable {
                palette.text
            } else {
                palette.muted
            })));
            row.check.setHidden(!current);
            row.check.setContentTintColor(Some(&color(palette.accent)));
        }
        let (glyph, title) = if selected.is_some() {
            (
                "bookmark.slash",
                lang.t("Remove from bookmarks", "Убрать из закладок"),
            )
        } else {
            (
                "bookmark",
                lang.t("Save current address", "Сохранить текущий адрес"),
            )
        };
        let enabled = self.valid_address.get();
        let ink = color(if enabled { palette.muted } else { palette.soft });
        self.footer.setEnabled(enabled);
        self.footer.setAccessibilityLabel(Some(&text(title)));
        self.footer_title.setStringValue(&text(title));
        self.footer_title.setTextColor(Some(&ink));
        self.footer_icon
            .setImage(super::symbol(glyph, title).as_deref());
        self.footer_icon.setContentTintColor(Some(&ink));
    }
}
