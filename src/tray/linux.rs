//! Linux tray icon via the StatusNotifierItem D-Bus protocol (KDE, most
//! desktops; GNOME needs the AppIndicator extension).

use std::sync::{Arc, Mutex};

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem, SubMenu};

use super::{Callback, TrayAction, capture_label, record_label};
use crate::settings::{ToolAction, TrayClick, TrayIconStyle};

struct Sni {
    capture_label: String,
    /// A recording is in progress, so the Record item stops it.
    recording: bool,
    callback: Callback,
    /// How far the uploads have got, while there are any.
    progress: Option<super::Progress>,
    color: [u8; 4],
    /// A double-click does something, so a click waits to see if another
    /// follows.
    double_click: bool,
    /// The click waiting for a second one, numbered so that a wait that's
    /// over can tell if its click is still the one waiting.
    pending: Arc<Mutex<Option<u64>>>,
    clicks: u64,
}

impl ksni::Tray for Sni {
    fn id(&self) -> String {
        "snapr".into()
    }

    fn title(&self) -> String {
        "snapr".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        const SIZE: u32 = 32;
        // RGBA -> ARGB, as the protocol requires.
        let data = super::icon_with_progress(SIZE, self.progress, self.color)
            .as_chunks::<4>().0.iter()
            .flat_map(|p| [p[3], p[0], p[1], p[2]])
            .collect();
        vec![ksni::Icon {
            width: SIZE as i32,
            height: SIZE as i32,
            data,
        }]
    }

    /// A left-click, which the host sends for each click of a double-click
    /// too, so they're counted here.
    fn activate(&mut self, _x: i32, _y: i32) {
        if !self.double_click {
            return (self.callback)(TrayAction::Click);
        }
        let mut pending = self.pending.lock().unwrap();
        if pending.take().is_some() {
            drop(pending);
            return (self.callback)(TrayAction::DoubleClick);
        }
        self.clicks += 1;
        let click = self.clicks;
        *pending = Some(click);
        let (waiting, callback) = (self.pending.clone(), self.callback.clone());
        std::thread::spawn(move || {
            std::thread::sleep(super::DOUBLE_CLICK_WAIT_MIN);
            let mut waiting = waiting.lock().unwrap();
            if *waiting == Some(click) {
                *waiting = None;
                drop(waiting);
                callback(TrayAction::Click);
            }
        });
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: String, action: TrayAction| -> MenuItem<Self> {
            StandardItem {
                label,
                activate: Box::new(move |t: &mut Self| (t.callback)(action)),
                ..Default::default()
            }
            .into()
        };
        vec![
            item(self.capture_label.clone(), TrayAction::Capture),
            item(record_label(self.recording).into(), TrayAction::Record),
            SubMenu {
                label: "Tools".into(),
                submenu: ToolAction::ALL
                    .into_iter()
                    .map(|t| item(t.label().into(), TrayAction::Tool(t)))
                    .collect(),
                ..Default::default()
            }
            .into(),
            item("Recent screenshots\u{2026}".into(), TrayAction::Recent),
            item("Settings\u{2026}".into(), TrayAction::Settings),
            item("Open screenshots folder".into(), TrayAction::OpenFolder),
            MenuItem::Separator,
            item("Quit snapr".into(), TrayAction::Quit),
        ]
    }
}

pub struct Tray {
    handle: Handle<Sni>,
}

impl Tray {
    pub fn new(hotkey: Option<&str>, callback: Callback) -> Result<Self, String> {
        let sni = Sni {
            capture_label: capture_label(hotkey),
            recording: false,
            callback,
            progress: None,
            color: super::color(TrayIconStyle::default()),
            double_click: false,
            pending: Arc::default(),
            clicks: 0,
        };
        let handle = sni.spawn().map_err(|e| format!("tray unavailable: {e}"))?;
        Ok(Self { handle })
    }

    pub fn set_hotkey(&self, hotkey: Option<&str>) {
        let label = capture_label(hotkey);
        self.handle.update(|t| t.capture_label = label);
    }

    /// Whether a recording is in progress, for the Record item's label.
    pub fn set_recording(&self, recording: bool) {
        self.handle.update(|t| t.recording = recording);
    }

    /// A left-click always sends `TrayAction::Click` here (or makes half of
    /// a `DoubleClick`): the menu is only shown by a right-click.
    pub fn set_click(&self, _click: TrayClick, double_click: bool) {
        self.handle.update(|t| t.double_click = double_click);
    }

    /// Shows how far the uploads have got on the icon, or the plain icon
    /// with `None`.
    pub fn set_progress(&self, progress: Option<super::Progress>) {
        self.handle.update(|t| t.progress = progress);
    }

    pub fn set_style(&self, style: TrayIconStyle) {
        let color = super::color(style);
        self.handle.update(|t| t.color = color);
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.handle.shutdown().wait();
    }
}
