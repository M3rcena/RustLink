use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use rustlink_protocol::PhoneNotification;
use tokio::sync::OnceCell;
use zbus::Connection;
use zbus::zvariant::Value;

use crate::icon_cache::decode_png_base64;

const NOTIFY_DEST: &str = "org.freedesktop.Notifications";
const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFY_IFACE: &str = "org.freedesktop.Notifications";

/// Suppresses identical content re-posts (e.g. group summary + child or MIUI
/// re-broadcasts with different keys) within this window.
const CONTENT_DEDUP_WINDOW: Duration = Duration::from_secs(15);
const MAX_TRACKED_NOTIFICATIONS: usize = 128;

static SESSION_BUS: OnceCell<Connection> = OnceCell::const_new();

#[derive(Debug, Clone)]
struct ShownNotification {
    dbus_id: u32,
    app_name: String,
    title: String,
    body: String,
    is_locked: bool,
    shown_at: Instant,
}

static SHOWN_NOTIFICATIONS: LazyLock<Mutex<HashMap<String, ShownNotification>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

async fn session_bus() -> Option<&'static Connection> {
    SESSION_BUS
        .get_or_try_init(|| async { Connection::session().await })
        .await
        .ok()
}

/// Clears a dismissed/removed phone notification from the deduplication cache
/// so future notifications with the same key alert normally.
pub(crate) fn forget_notification(id: &str) {
    if let Ok(mut map) = SHOWN_NOTIFICATIONS.lock() {
        map.remove(id);
    }
}

/// Checks whether this phone notification is a duplicate spam re-post.
/// Returns `None` if it should be suppressed, or `Some(replaces_id)` to display
/// (updating in-place if the same notification ID changed text).
fn check_dedup_and_replaces_id(notif: &PhoneNotification) -> Option<u32> {
    let now = Instant::now();
    let Ok(mut map) = SHOWN_NOTIFICATIONS.lock() else {
        return Some(0);
    };

    // Prune stale entries when the map grows.
    if map.len() > MAX_TRACKED_NOTIFICATIONS {
        map.retain(|_, v| now.duration_since(v.shown_at) < Duration::from_secs(3600));
    }

    if let Some(prev) = map.get(&notif.id) {
        if prev.title == notif.title && prev.body == notif.body && prev.is_locked == notif.is_locked
        {
            return None;
        }
        return Some(prev.dbus_id);
    }

    // Also suppress identical (app, title, body) alerts under a different key
    // within a short window (e.g. Android group summary + child arriving together).
    let duplicate_content = map.values().any(|prev| {
        now.duration_since(prev.shown_at) < CONTENT_DEDUP_WINDOW
            && prev.app_name == notif.app_name
            && prev.title == notif.title
            && prev.body == notif.body
            && prev.is_locked == notif.is_locked
    });
    if duplicate_content {
        return None;
    }

    Some(0)
}

fn record_shown_notification(notif: &PhoneNotification, dbus_id: u32) {
    if let Ok(mut map) = SHOWN_NOTIFICATIONS.lock() {
        map.insert(
            notif.id.clone(),
            ShownNotification {
                dbus_id,
                app_name: notif.app_name.clone(),
                title: notif.title.clone(),
                body: notif.body.clone(),
                is_locked: notif.is_locked,
                shown_at: Instant::now(),
            },
        );
    }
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
/// mirroring a newly posted phone notification, deduplicating repeated Android
/// re-posts and updating existing notifications in-place via `replaces_id`.
pub(crate) async fn show_desktop_notification(notif: &PhoneNotification) {
    let Some(replaces_id) = check_dedup_and_replaces_id(notif) else {
        return;
    };

    // Reserve the slot immediately before awaiting D-Bus so concurrent bursts
    // arriving within milliseconds of each other never double-fire.
    record_shown_notification(notif, replaces_id);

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

    match res {
        Ok(returned_id) => {
            record_shown_notification(notif, returned_id);
        }
        Err(err) => {
            tracing::warn!(%err, app = %notif.app_name, "desktop notification with icon hint failed; retrying without image-data");
            if attached_icon {
                hints.remove("image-data");
                match proxy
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
                    Ok(returned_id) => record_shown_notification(notif, returned_id),
                    Err(retry_err) => {
                        tracing::warn!(%retry_err, app = %notif.app_name, "fallback desktop notification failed");
                    }
                }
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

    #[test]
    fn deduplicates_identical_notifications_and_replaces_updates() {
        let n1 = PhoneNotification {
            id: "dedup-test-1".to_owned(),
            package_name: "com.whatsapp".to_owned(),
            app_name: "WhatsApp".to_owned(),
            title: "Alex".to_owned(),
            body: "Hello!".to_owned(),
            timestamp_ms: 1000,
            dismissable: true,
            app_icon_png: None,
            is_locked: false,
            can_reply: false,
            can_mark_read: false,
        };
        assert_eq!(check_dedup_and_replaces_id(&n1), Some(0));
        record_shown_notification(&n1, 42);

        // Exact repeat of same ID + content is suppressed.
        assert_eq!(check_dedup_and_replaces_id(&n1), None);

        // Updated content for same ID replaces the existing D-Bus notification.
        let mut n1_updated = n1.clone();
        n1_updated.body = "Are you there?".to_owned();
        assert_eq!(check_dedup_and_replaces_id(&n1_updated), Some(42));

        // Same content under a different key within window is suppressed.
        let mut n2 = n1.clone();
        n2.id = "dedup-test-2".to_owned();
        assert_eq!(check_dedup_and_replaces_id(&n2), None);

        forget_notification(&n1.id);
    }
}
