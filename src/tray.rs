//! The status icon: an NSStatusItem on macOS, a StatusNotifierItem on Linux
//! (any bar with a system tray: DankMaterialShell, waybar, KDE, …). Both show
//! the connection state and the same small menu.

use std::{env, process::Command, sync::Arc, thread};

use crate::daemon::Daemon;

pub use platform::run;

fn open_settings() {
    let child = env::current_exe().and_then(|exe| Command::new(exe).arg("gui").spawn());
    match child {
        // Reaped in the background so it does not linger as a zombie.
        Ok(mut child) => drop(thread::spawn(move || child.wait())),
        Err(e) => eprintln!("cliperr: cannot open settings: {e}"),
    }
}

/// The menu rows above the actions.
fn status_lines(daemon: &Daemon) -> (crate::daemon::Snapshot, Vec<String>) {
    let s = daemon.snapshot();
    let mut lines = vec![format!("{}: {}", s.name, s.summary())];
    if s.peers.is_empty() {
        lines.push("No peers yet, add one in Settings".into());
    }
    lines.extend(s.peers.iter().cloned());
    (s, lines)
}

#[cfg(target_os = "macos")]
mod platform {
    use std::cell::RefCell;

    use dispatch2::DispatchQueue;
    use objc2::{
        MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::AnyObject,
        sel,
    };
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSColor, NSImage, NSMenu, NSMenuItem,
        NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
    };
    use objc2_foundation::{NSObject, NSObjectProtocol, NSString, ns_string};

    use super::*;
    use crate::daemon::Level;

    const TAG_TOGGLE: isize = 1;
    const TAG_SETTINGS: isize = 2;
    const TAG_QUIT: isize = 3;

    define_class!(
        // SAFETY: NSObject has no subclassing requirements and Handler does
        // not implement Drop.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "CliperrHandler"]
        struct Handler;

        impl Handler {
            #[unsafe(method(menuAction:))]
            fn menu_action(&self, sender: &NSMenuItem) {
                on_menu(sender.tag());
            }
        }

        unsafe impl NSObjectProtocol for Handler {}
    );

    struct App {
        mtm: MainThreadMarker,
        daemon: Arc<Daemon>,
        status_item: Retained<NSStatusItem>,
        menu: Retained<NSMenu>,
        // Menu item targets are weak references.
        handler: Retained<Handler>,
    }

    thread_local! {
        static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    }

    fn with_app(f: impl FnOnce(&App)) {
        APP.with(|app| {
            if let Some(app) = app.borrow().as_ref() {
                f(app);
            }
        });
    }

    impl App {
        fn add(&self, title: &str, tag: Option<isize>) {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(self.mtm),
                    &NSString::from_str(title),
                    tag.map(|_| sel!(menuAction:)),
                    ns_string!(""),
                )
            };
            match tag {
                Some(tag) => {
                    let handler: &AnyObject = &self.handler;
                    unsafe { item.setTarget(Some(handler)) };
                    item.setTag(tag);
                }
                None => item.setEnabled(false),
            }
            self.menu.addItem(&item);
        }

        fn render(&self) {
            let (s, lines) = status_lines(&self.daemon);
            if let Some(button) = self.status_item.button(self.mtm) {
                // Filled only while connected, so the state does not hang on
                // the colour alone.
                let symbol = match s.level {
                    Level::Connected => ns_string!("doc.on.clipboard.fill"),
                    _ => ns_string!("doc.on.clipboard"),
                };
                let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    symbol,
                    Some(ns_string!("cliperr")),
                );
                button.setImage(image.as_deref());
                let tint = match s.level {
                    Level::Connected => Some(NSColor::systemGreenColor()),
                    Level::Partial => Some(NSColor::systemYellowColor()),
                    Level::Disconnected => Some(NSColor::systemRedColor()),
                    Level::Paused => Some(NSColor::tertiaryLabelColor()),
                    Level::Idle => None,
                };
                button.setContentTintColor(tint.as_deref());
                button.setToolTip(Some(&NSString::from_str(&format!(
                    "cliperr: {}",
                    s.summary()
                ))));
            }

            self.menu.removeAllItems();
            for line in &lines {
                self.add(line, None);
            }
            self.menu.addItem(&NSMenuItem::separatorItem(self.mtm));
            self.add(
                if s.enabled {
                    "Pause sync"
                } else {
                    "Resume sync"
                },
                Some(TAG_TOGGLE),
            );
            self.add("Settings…", Some(TAG_SETTINGS));
            self.menu.addItem(&NSMenuItem::separatorItem(self.mtm));
            self.add("Quit cliperr", Some(TAG_QUIT));
        }
    }

    fn on_menu(tag: isize) {
        match tag {
            TAG_TOGGLE => with_app(|app| app.daemon.set_enabled(!app.daemon.snapshot().enabled)),
            TAG_SETTINGS => open_settings(),
            TAG_QUIT => std::process::exit(0),
            _ => {}
        }
    }

    pub fn run(daemon: Arc<Daemon>) -> ! {
        let mtm = MainThreadMarker::new().expect("must run on the main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let status_item =
            NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        status_item.setMenu(Some(&menu));
        let state = App {
            mtm,
            daemon: daemon.clone(),
            status_item,
            menu,
            handler: Handler::new(mtm),
        };
        state.render();
        APP.with(|a| *a.borrow_mut() = Some(state));

        daemon.on_change(|| DispatchQueue::main().exec_async(|| with_app(App::render)));
        app.run();
        std::process::exit(0)
    }

    impl Handler {
        fn new(mtm: MainThreadMarker) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(());
            unsafe { msg_send![super(this), init] }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use std::sync::mpsc;

    use ksni::{blocking::TrayMethods, menu::StandardItem};

    use super::*;
    use crate::daemon::Level;

    struct Tray {
        daemon: Arc<Daemon>,
    }

    /// A clipboard with the state drawn on it, so it does not depend on what
    /// the icon theme ships. The state is a shape as well as a colour: bars
    /// like DankMaterialShell can tint tray icons to a single colour.
    fn icon(level: Level) -> ksni::Icon {
        const SIZE: i32 = 32;
        let [r, g, b] = match level {
            Level::Connected => [0xa6, 0xd1, 0x89],
            Level::Partial => [0xe5, 0xc8, 0x90],
            Level::Disconnected => [0xe7, 0x82, 0x84],
            Level::Paused | Level::Idle => [0x94, 0x9c, 0xbb],
        };
        let mut data = vec![0u8; (SIZE * SIZE * 4) as usize];
        let mut fill = |xs: std::ops::Range<i32>, ys: std::ops::Range<i32>| {
            for y in ys {
                for x in xs.clone() {
                    let i = ((y * SIZE + x) * 4) as usize;
                    data[i..i + 4].copy_from_slice(&[0xff, r, g, b]);
                }
            }
        };
        // The board's outline and its clip.
        fill(4..28, 5..8);
        fill(4..28, 28..31);
        fill(4..7, 5..31);
        fill(25..28, 5..31);
        fill(11..21, 1..10);
        // A 3 px wide stroke from one point to another.
        let mut stroke = |(x0, y0): (i32, i32), (x1, y1): (i32, i32)| {
            let steps = (x1 - x0).abs().max((y1 - y0).abs());
            for i in 0..=steps {
                let (x, y) = (x0 + (x1 - x0) * i / steps, y0 + (y1 - y0) * i / steps);
                fill(x - 1..x + 2, y - 1..y + 2);
            }
        };
        match level {
            // A check mark.
            Level::Connected => {
                stroke((10, 19), (14, 23));
                stroke((14, 23), (21, 14));
            }
            // An exclamation mark.
            Level::Partial => {
                stroke((16, 13), (16, 20));
                stroke((16, 24), (16, 25));
            }
            // A cross.
            Level::Disconnected => {
                stroke((11, 14), (20, 23));
                stroke((20, 14), (11, 23));
            }
            // A pause sign.
            Level::Paused => {
                for x in [11, 12, 19, 20] {
                    stroke((x, 15), (x, 23));
                }
            }
            // Three dots: waiting.
            Level::Idle => {
                for x in [10, 16, 22] {
                    stroke((x, 19), (x, 20));
                }
            }
        }
        ksni::Icon {
            width: SIZE,
            height: SIZE,
            data,
        }
    }

    impl ksni::Tray for Tray {
        const MENU_ON_ACTIVATE: bool = true;

        fn id(&self) -> String {
            "cliperr".into()
        }

        fn title(&self) -> String {
            "cliperr".into()
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            vec![icon(self.daemon.snapshot().level)]
        }

        fn tool_tip(&self) -> ksni::ToolTip {
            let (_, lines) = status_lines(&self.daemon);
            ksni::ToolTip {
                title: format!("cliperr on {}", lines[0]),
                description: lines[1..].join("\n"),
                ..Default::default()
            }
        }

        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            let (s, lines) = status_lines(&self.daemon);
            let action = |label: &str, activate: fn(&mut Self)| -> ksni::MenuItem<Self> {
                StandardItem {
                    label: label.into(),
                    activate: Box::new(activate),
                    ..Default::default()
                }
                .into()
            };
            let mut menu: Vec<ksni::MenuItem<Self>> = lines
                .iter()
                // A single underscore would mark an access key.
                .map(|line| {
                    StandardItem {
                        label: line.replace('_', "__"),
                        enabled: false,
                        ..Default::default()
                    }
                    .into()
                })
                .collect();
            menu.push(ksni::MenuItem::Separator);
            menu.push(action(
                if s.enabled {
                    "Pause sync"
                } else {
                    "Resume sync"
                },
                |tray| {
                    // Off this thread: the reload refreshes the tray, which
                    // would wait for this very callback to return.
                    let daemon = tray.daemon.clone();
                    thread::spawn(move || daemon.set_enabled(!daemon.snapshot().enabled));
                },
            ));
            menu.push(action("Settings…", |_| open_settings()));
            menu.push(ksni::MenuItem::Separator);
            menu.push(action("Quit cliperr", |_| std::process::exit(0)));
            menu
        }
    }

    pub fn run(daemon: Arc<Daemon>) -> ! {
        let (tx, rx) = mpsc::channel();
        daemon.on_change(move || {
            let _ = tx.send(());
        });
        // The bar may start after us; ksni then registers once it is there.
        match (Tray { daemon }).assume_sni_available(true).spawn() {
            Ok(handle) => {
                while rx.recv().is_ok() {
                    while rx.try_recv().is_ok() {}
                    handle.update(|_| {});
                }
            }
            // No session bus: sync still works, just without an icon.
            Err(e) => eprintln!("cliperr: no tray icon: {e}"),
        }
        drop(rx);
        loop {
            thread::park();
        }
    }
}
