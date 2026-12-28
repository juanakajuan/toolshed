//! The icon in the system tray, shown while Toolshed keeps running in the background.

use anyhow::Result;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem};

use crate::catalog::{Tool, find};
use crate::i18n::tr;
use crate::instance::Request;

pub struct Icon {
    requests: async_channel::Sender<Request>,
    quit: async_channel::Sender<()>,
    recent: Vec<String>,
}

pub type Tray = Handle<Icon>;

/// Fails when the desktop has no tray to show the icon in.
pub fn show(requests: async_channel::Sender<Request>, quit: async_channel::Sender<()>, recent: Vec<String>) -> Result<Tray> {
    Ok(Icon { requests, quit, recent }.spawn()?)
}

/// Changes the tools in the menu. Doesn't block, so the window never waits for the desktop.
pub fn set_recent(tray: &Tray, recent: Vec<String>) {
    let tray = tray.clone();
    std::thread::spawn(move || tray.update(|icon| icon.recent = recent));
}

impl Icon {
    fn ask(&self, request: Request) {
        let _ = self.requests.try_send(request.with_token(ksni::current_xdg_activation_token()));
    }
}

/// The app icon as pixels, for when its file isn't installed.
fn picture(side: i32) -> ksni::Icon {
    let scale = 128. / side as f32;
    let shapes: [([f32; 4], f32, [u8; 3]); 4] =
        [([8., 8., 112., 112.], 27., [0x2b, 0x2b, 0x2e]), ([28., 28., 44., 72.], 10., [0x14, 0x7b, 0xff]), ([78., 28., 22., 33.], 7., [0xf4, 0xf4, 0xf6]), ([78., 67., 22., 33.], 7., [0x34, 0xc7, 0x59])];
    let mut data = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            let (px, py) = ((x as f32 + 0.5) * scale, (y as f32 + 0.5) * scale);
            let mut pixel = [0; 4];
            for ([left, top, width, height], radius, [r, g, b]) in shapes {
                // Distance to the rectangle that is left when its corners are taken off.
                let dx = (px - (left + width / 2.)).abs() - (width / 2. - radius);
                let dy = (py - (top + height / 2.)).abs() - (height / 2. - radius);
                if dx.max(0.).hypot(dy.max(0.)) <= radius {
                    pixel = [255, r, g, b];
                }
            }
            data.extend(pixel);
        }
    }
    ksni::Icon { width: side, height: side, data }
}

impl ksni::Tray for Icon {
    fn id(&self) -> String {
        "toolshed".into()
    }

    fn title(&self) -> String {
        "Toolshed".into()
    }

    fn icon_name(&self) -> String {
        "toolshed".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![picture(24), picture(48)]
    }

    fn activate(&mut self, _: i32, _: i32) {
        self.ask(Request::default());
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: &str, icon: &str, act: Box<dyn Fn(&mut Self) + Send>| MenuItem::from(StandardItem { label: label.replace('_', "__"), icon_name: icon.into(), activate: act, ..Default::default() });
        let mut items = vec![
            item(&tr("Open"), "toolshed", Box::new(|this| this.ask(Request::default()))),
            item(&tr("Quick Launcher"), "search", Box::new(|this| this.ask(Request::quick()))),
            MenuItem::Separator,
        ];
        let recent: Vec<&'static Tool> = self.recent.iter().filter_map(|id| find(id)).collect();
        items.extend(recent.iter().map(|tool| {
            let tool = *tool;
            item(&tr(tool.name), "", Box::new(move |this| this.ask(Request::open(Some(tool), &[]))))
        }));
        if !recent.is_empty() {
            items.push(MenuItem::Separator);
        }
        items.push(item(&tr("Quit"), "application-exit", Box::new(|this| _ = this.quit.try_send(()))));
        items
    }
}
