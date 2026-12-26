use std::collections::HashMap;

use rustlink_protocol::PhoneNotification;
use zbus::Connection;
use zbus::zvariant::Value;

use crate::icon_cache::decode_png_base64;

const NOTIFY_DEST: &str = "org.freedesktop.Notifications";
const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFY_IFACE: &str = "org.freedesktop.Notifications";

/// Sends a native Linux desktop notification (`org.freedesktop.Notifications`)
/// mirroring a newly posted phone notification, including its decoded Android
/// app icon via the Freedesktop `image-data` hint.
pub(crate) async fn show_desktop_notification(notif: &PhoneNotification) {
    let Ok(conn) = Connection::session().await else {
        return;
    };

    let Ok(proxy) = zbus::Proxy::new(&conn, NOTIFY_DEST, NOTIFY_PATH, NOTIFY_IFACE).await else {
        return;
    };

    let summary = if notif.is_locked {
        format!("{} (Locked)", notif.app_name)
    } else if notif.title.is_empty() || notif.title.eq_ignore_ascii_case(&notif.app_name) {
        notif.app_name.clone()
    } else {
        format!("{} · {}", notif.app_name, notif.title)
    };

    let body = if notif.is_locked {
        if notif.body.is_empty() {
            "Content hidden".to_owned()
        } else {
            notif.body.clone()
        }
    } else {
        notif.body.clone()
    };

    let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
    hints.insert("desktop-entry", Value::from("rustlink"));
    hints.insert("category", Value::from("device"));

    // Attach the Android app's actual RGBA icon via the standard Freedesktop
    // `image-data` hint `(iiibiiay)` so GNOME, KDE, COSMIC, dunst, and mako
    // render the same icon the phone displays.
    let decoded_icon = notif.app_icon_png.as_deref().and_then(decode_png_base64);
    if let Some(icon) = decoded_icon
        && let (Ok(w), Ok(h), Ok(rowstride)) = (
            i32::try_from(icon.width),
            i32::try_from(icon.height),
            i32::try_from(icon.width.saturating_mul(4)),
        )
    {
        let image_data = (w, h, rowstride, true, 8_i32, 4_i32, icon.rgba);
        hints.insert("image-data", Value::from(image_data));
    }

    let actions: Vec<&str> = Vec::new();
    let app_name = "RustLink";
    let replaces_id: u32 = 0;
    let app_icon = "phone";
    let expire_timeout: i32 = -1;

    let _: Result<u32, _> = proxy
        .call(
            "Notify",
            &(
                app_name,
                replaces_id,
                app_icon,
                summary.as_str(),
                body.as_str(),
                actions,
                hints,
                expire_timeout,
            ),
        )
        .await;
}
