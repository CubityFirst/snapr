//! macOS menu bar item via `NSStatusItem`.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, Sel};
use objc2::{
    AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use std::cell::{Cell, OnceCell};

use objc2_app_kit::{
    NSApplication, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSImage, NSMenu,
    NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{NSData, NSObjectNSDelayedPerforming, NSSize, NSString};

use super::{Callback, TrayAction, capture_label, record_label};
use crate::settings::{ToolAction, TrayClick, TrayIconStyle};

struct Ivars {
    callback: Callback,
    /// For showing the menu on a right-click, when a left-click does
    /// something else.
    status_item: OnceCell<Retained<NSStatusItem>>,
    menu: OnceCell<Retained<NSMenu>>,
    /// A left-click shows the menu: the item has it as its own unless a
    /// double-click does something, when `singleClick:` shows it.
    menu_on_click: Cell<bool>,
    /// A double-click does something, so a click waits to see if another
    /// follows.
    double_click: Cell<bool>,
    /// A click is waiting on `singleClick:` for a second one.
    click_pending: Cell<bool>,
}

define_class!(
    // Receives menu item actions and clicks on the icon, and forwards them
    // to the callback.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SnaprTrayTarget"]
    #[ivars = Ivars]
    struct Target;

    impl Target {
        /// The icon was clicked while it has no menu of its own.
        #[unsafe(method(clicked:))]
        fn clicked(&self, _sender: Option<&AnyObject>) {
            let event = NSApplication::sharedApplication(self.mtm()).currentEvent();
            let right = event.is_some_and(|e| {
                e.r#type() == NSEventType::RightMouseUp
                    || e.modifierFlags().contains(NSEventModifierFlags::Control)
            });
            if right {
                self.show_menu();
            } else if !self.ivars().double_click.get() {
                (self.ivars().callback)(TrayAction::Click);
            } else if self.ivars().click_pending.replace(false) {
                self.cancel_single_click();
                (self.ivars().callback)(TrayAction::DoubleClick);
            } else {
                self.ivars().click_pending.set(true);
                let system = std::time::Duration::from_secs_f64(NSEvent::doubleClickInterval().max(0.0));
                let wait = super::double_click_wait(system).as_secs_f64();
                let this: &NSObject = self;
                // SAFETY: `singleClick:` is ours and takes an optional sender.
                unsafe { this.performSelector_withObject_afterDelay(sel!(singleClick:), None, wait) };
            }
        }

        /// No second click came in time after the first.
        #[unsafe(method(singleClick:))]
        fn single_click(&self, _sender: Option<&AnyObject>) {
            if !self.ivars().click_pending.replace(false) {
                return;
            }
            if self.ivars().menu_on_click.get() {
                self.show_menu();
            } else {
                (self.ivars().callback)(TrayAction::Click);
            }
        }

        #[unsafe(method(capture:))]
        fn capture(&self, _sender: Option<&AnyObject>) {
            (self.ivars().callback)(TrayAction::Capture);
        }

        #[unsafe(method(record:))]
        fn record(&self, _sender: Option<&AnyObject>) {
            (self.ivars().callback)(TrayAction::Record);
        }

        #[unsafe(method(pickColor:))]
        fn pick_color(&self, _sender: Option<&AnyObject>) {
            (self.ivars().callback)(TrayAction::Tool(ToolAction::PickColor));
        }

        #[unsafe(method(scanQr:))]
        fn scan_qr(&self, _sender: Option<&AnyObject>) {
            (self.ivars().callback)(TrayAction::Tool(ToolAction::ScanQr));
        }

        #[unsafe(method(pinRegion:))]
        fn pin_region(&self, _sender: Option<&AnyObject>) {
            (self.ivars().callback)(TrayAction::Tool(ToolAction::PinRegion));
        }

        #[unsafe(method(uploadClipboard:))]
        fn upload_clipboard(&self, _sender: Option<&AnyObject>) {
            (self.ivars().callback)(TrayAction::Tool(ToolAction::UploadClipboard));
        }

        #[unsafe(method(drawOnScreen:))]
        fn draw_on_screen(&self, _sender: Option<&AnyObject>) {
            (self.ivars().callback)(TrayAction::Tool(ToolAction::DrawOnScreen));
        }

        #[unsafe(method(recent:))]
        fn recent(&self, _sender: Option<&AnyObject>) {
            (self.ivars().callback)(TrayAction::Recent);
        }

        #[unsafe(method(settings:))]
        fn settings(&self, _sender: Option<&AnyObject>) {
            (self.ivars().callback)(TrayAction::Settings);
        }

        #[unsafe(method(openFolder:))]
        fn open_folder(&self, _sender: Option<&AnyObject>) {
            (self.ivars().callback)(TrayAction::OpenFolder);
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            (self.ivars().callback)(TrayAction::Quit);
        }
    }
);

impl Target {
    fn new(mtm: MainThreadMarker, callback: Callback) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            callback,
            status_item: OnceCell::new(),
            menu: OnceCell::new(),
            menu_on_click: Cell::new(false),
            double_click: Cell::new(false),
            click_pending: Cell::new(false),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn cancel_single_click(&self) {
        let target: &AnyObject = self;
        // SAFETY: cancels what `clicked:` asked of this target.
        unsafe {
            NSObject::cancelPreviousPerformRequestsWithTarget_selector_object(
                target,
                sel!(singleClick:),
                None,
            )
        };
    }

    /// Drops the menu down from the icon, as if it were the icon's own.
    fn show_menu(&self) {
        let (Some(item), Some(menu)) = (self.ivars().status_item.get(), self.ivars().menu.get())
        else {
            return;
        };
        item.setMenu(Some(menu));
        if let Some(button) = item.button(self.mtm()) {
            // Returns once the menu closes.
            unsafe { button.performClick(None) };
        }
        item.setMenu(None);
    }
}

pub struct Tray {
    status_item: Retained<NSStatusItem>,
    capture_item: Retained<NSMenuItem>,
    record_item: Retained<NSMenuItem>,
    menu: Retained<NSMenu>,
    _target: Retained<Target>,
}

impl Tray {
    pub fn new(hotkey: Option<&str>, callback: Callback) -> Result<Self, String> {
        let mtm = MainThreadMarker::new().ok_or("the tray must be created on the main thread")?;
        let target = Target::new(mtm, callback);
        let menu = NSMenu::new(mtm);
        let add_to = |menu: &NSMenu, title: &str, action: Option<Sel>| {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(title),
                    action,
                    &NSString::from_str(""),
                )
            };
            unsafe { item.setTarget(Some(&target)) };
            menu.addItem(&item);
            item
        };
        let add = |title: &str, action: Sel| add_to(&menu, title, Some(action));
        let capture_item = add(&capture_label(hotkey), sel!(capture:));
        let record_item = add(record_label(false), sel!(record:));
        let tools = NSMenu::new(mtm);
        for tool in ToolAction::ALL {
            let action = match tool {
                ToolAction::PickColor => sel!(pickColor:),
                ToolAction::ScanQr => sel!(scanQr:),
                ToolAction::PinRegion => sel!(pinRegion:),
                ToolAction::UploadClipboard => sel!(uploadClipboard:),
                ToolAction::DrawOnScreen => sel!(drawOnScreen:),
                // Not a tool: not in `ALL`.
                ToolAction::CaptureDisplay
                | ToolAction::CaptureLastRegion
                | ToolAction::CaptureWindow
                | ToolAction::CaptureEverything => continue,
            };
            add_to(&tools, tool.label(), Some(action));
        }
        add_to(&menu, "Tools", None).setSubmenu(Some(&tools));
        add("Recent screenshots\u{2026}", sel!(recent:));
        add("Settings\u{2026}", sel!(settings:));
        add("Open screenshots folder", sel!(openFolder:));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add("Quit snapr", sel!(quit:));

        let status_item =
            NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = status_item.button(mtm) {
            if let Some(image) = icon_image(None) {
                button.setImage(Some(&image));
            }
            button.setToolTip(Some(&NSString::from_str("snapr")));
            // Only used while the item has no menu; with one, any click shows it.
            unsafe {
                button.setTarget(Some(&target));
                button.setAction(Some(sel!(clicked:)));
            }
            button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
        }
        let _ = target.ivars().status_item.set(status_item.clone());
        let _ = target.ivars().menu.set(menu.clone());

        let tray = Self {
            status_item,
            capture_item,
            record_item,
            menu,
            _target: target,
        };
        tray.set_click(TrayClick::default(), false);
        Ok(tray)
    }

    /// With `Menu`, the item keeps its menu and macOS shows it on any click,
    /// unless a double-click does something, when the menu waits as any other
    /// single click does; otherwise a left-click is sent as
    /// `TrayAction::Click` and a right-click (or Control-click) shows the menu.
    pub fn set_click(&self, click: TrayClick, double_click: bool) {
        let ivars = self._target.ivars();
        ivars.menu_on_click.set(click == TrayClick::Menu);
        ivars.double_click.set(double_click);
        let menu = (click == TrayClick::Menu && !double_click).then_some(&*self.menu);
        self.status_item.setMenu(menu);
    }

    pub fn set_hotkey(&self, hotkey: Option<&str>) {
        self.capture_item
            .setTitle(&NSString::from_str(&capture_label(hotkey)));
    }

    /// Whether a recording is in progress, for the Record item's label.
    pub fn set_recording(&self, recording: bool) {
        self.record_item
            .setTitle(&NSString::from_str(record_label(recording)));
    }

    /// macOS tints the icon to suit the menu bar, whatever the style.
    pub fn set_style(&self, _style: TrayIconStyle) {}

    /// Shows how far the uploads have got on the icon, or the plain icon
    /// with `None`.
    pub fn set_progress(&self, progress: Option<super::Progress>) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        if let Some(button) = self.status_item.button(mtm) {
            if let Some(image) = icon_image(progress) {
                button.setImage(Some(&image));
            }
            let tip = match progress {
                Some(p) => format!("snapr \u{2014} uploading, {}% done", p.percent),
                None => "snapr".into(),
            };
            button.setToolTip(Some(&NSString::from_str(&tip)));
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.status_item);
    }
}

/// The icon as a template image, so macOS tints it to match the menu bar.
fn icon_image(progress: Option<super::Progress>) -> Option<Retained<NSImage>> {
    const SIZE: u32 = 36;
    let img = image::RgbaImage::from_raw(SIZE, SIZE, super::icon_with_progress(SIZE, progress, super::BLUE))?;
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(&png))?;
    image.setSize(NSSize::new(18.0, 18.0));
    image.setTemplate(true);
    Some(image)
}
