use std::collections::HashMap;

use rustlink_protocol::PhoneNotification;
use tokio::sync::OnceCell;
use zbus::Connection;
use zbus::zvariant::Value;

use crate::icon_cache::decode_png_base64;

const NOTIFY_DEST: &str = "org.freedesktop.Notifications";
const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFY_IFACE: &str = "org.freedesktop.Notifications";

static SESSION_BUS: OnceCell<Connection> = OnceCell::const_new();

async fn session_bus() -> Option<&'static Connection> {
    SESSION_BUS
        .get_or_try_init(|| async { Connection::session().await })
        .await
        .ok()
}

/// Escapes Pango/XML markup characters (`&`, `<`, `>`) required by
/// `org.freedesktop.Notifications` daemons such as GNOME Shell so notifications
/// containing URLs, ampersands, or emoticons are never silently dropped.
fn escape_pango_markup(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

fn build_image_data_hint(width: u32, height: u32, rgba: Vec<u8>) -> Option<Value<'static>> {
    let w = i32::try_from(width).ok()?;
    let h = i32::try_from(height).ok()?;
    let rowstride = i32::try_from(width.saturating_mul(4)).ok()?;
    Some(Value::from((w, h, rowstride, true, 8_i32, 4_i32, rgba)))
}

/// Sends a native Linux desktop notification (`org.freedesktop.Notifications`)
/// mirroring a newly posted phone notification, including its decoded Android
/// app icon via the Freedesktop `image-data` hint.
pub(crate) async fn show_desktop_notification(notif: &PhoneNotification) {
    let Some(conn) = session_bus().await else {
        tracing::warn!("failed to connect to session D-Bus for desktop notification");
        return;
    };

    let Ok(proxy) = zbus::Proxy::new(conn, NOTIFY_DEST, NOTIFY_PATH, NOTIFY_IFACE).await else {
        tracing::warn!("failed to build org.freedesktop.Notifications D-Bus proxy");
        return;
    };

    let summary = if notif.is_locked {
        format!("{} (Locked)", notif.app_name)
    } else if notif.title.is_empty() || notif.title.eq_ignore_ascii_case(&notif.app_name) {
        notif.app_name.clone()
    } else {
        format!("{} · {}", notif.app_name, notif.title)
    };

    let raw_body = if notif.is_locked {
        if notif.body.is_empty() {
            "Content hidden".to_owned()
        } else {
            notif.body.clone()
        }
    } else {
        notif.body.clone()
    };
    let body = escape_pango_markup(&raw_body);

    let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
    hints.insert("urgency", Value::from(1_u8));
    hints.insert("category", Value::from("im.received"));

    // Attach the Android app's actual RGBA icon via the standard Freedesktop
    // `image-data` hint `(iiibiiay)` so GNOME, KDE, COSMIC, dunst, and mako
    // render the same icon the phone displays.
    let attached_icon = if let Some(icon) =
        notif.app_icon_png.as_deref().and_then(decode_png_base64)
        && let Some(val) = build_image_data_hint(icon.width, icon.height, icon.rgba)
    {
        hints.insert("image-data", val);
        true
    } else {
        false
    };

    let actions: Vec<&str> = Vec::new();
    let app_name = "RustLink";
    let replaces_id: u32 = 0;
    let app_icon = "phone";
    let expire_timeout: i32 = -1;

    let res: Result<u32, _> = proxy
        .call(
            "Notify",
            &(
                app_name,
                replaces_id,
                app_icon,
                summary.as_str(),
                body.as_str(),
                &actions,
                &hints,
                expire_timeout,
            ),
        )
        .await;

    if let Err(err) = res {
        tracing::warn!(%err, app = %notif.app_name, "desktop notification with icon hint failed; retrying without image-data");
        if attached_icon {
            hints.remove("image-data");
            if let Err(retry_err) = proxy
                .call::<_, _, u32>(
                    "Notify",
                    &(
                        app_name,
                        replaces_id,
                        app_icon,
                        summary.as_str(),
                        body.as_str(),
                        &actions,
                        &hints,
                        expire_timeout,
                    ),
                )
                .await
            {
                tracing::warn!(%retry_err, app = %notif.app_name, "fallback desktop notification failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_pango_markup_characters() {
        assert_eq!(
            escape_pango_markup("Tom & Jerry <3 > all"),
            "Tom &amp; Jerry &lt;3 &gt; all"
        );
    }

    #[test]
    fn builds_freedesktop_spec_image_data_signature() {
        let hint = build_image_data_hint(2, 2, vec![255; 16]);
        assert!(hint.is_some());
        if let Some(val) = hint {
            assert_eq!(val.value_signature().to_string(), "(iiibiiay)");
        }
    }
}
