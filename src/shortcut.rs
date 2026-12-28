//! A global shortcut for the quick launcher, asked for through the desktop portal.

use anyhow::{Context, Result};
use ashpd::desktop::CreateSessionOptions;
use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
use futures_lite::StreamExt;

use crate::instance::Request;

const ID: &str = "quick-launcher";

/// Binds the shortcut and passes presses on until it is dropped. `on_bound` gets the keys that were set.
pub async fn run(requests: async_channel::Sender<Request>, on_bound: impl FnOnce(String)) -> Result<()> {
    let connection = ashpd::zbus::Connection::session().await.context("There is no session bus")?;
    // Tells the portal which app this is. It only works once Toolshed is installed, and isn't needed when the desktop started it.
    if let Ok(id) = "toolshed".parse() {
        let _ = ashpd::register_host_app_with_connection(connection.clone(), id).await;
    }
    let portal = GlobalShortcuts::with_connection(connection).await.context("This desktop has no global shortcuts portal")?;
    let session = portal.create_session(CreateSessionOptions::default()).await.context("The desktop refused a shortcut")?;
    let mut presses = portal.receive_activated().await?;
    let wanted = NewShortcut::new(ID, "Open the Toolshed quick launcher").preferred_trigger("CTRL+ALT+T");
    let bound = portal.bind_shortcuts(&session, &[wanted], None, Default::default()).await?.response().context("The shortcut was not allowed")?;
    let keys = bound.shortcuts().iter().find(|shortcut| shortcut.id() == ID).map(|shortcut| shortcut.trigger_description().to_string());
    on_bound(keys.unwrap_or_default());
    while let Some(press) = presses.next().await {
        if press.shortcut_id() == ID {
            let token = press.options().get("activation_token").and_then(|token| String::try_from(token.clone()).ok());
            if requests.send(Request::quick().with_token(token)).await.is_err() {
                break;
            }
        }
    }
    anyhow::bail!("The desktop closed the shortcut")
}
