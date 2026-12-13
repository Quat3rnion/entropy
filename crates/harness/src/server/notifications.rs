use super::*;

/// 6.04: the inbox is paged. A request without a limit reads one bounded page,
/// newest first; the controller never streams the whole history for a page view.
const DEFAULT_NOTIFICATION_PAGE: usize = 100;

impl Api {
    pub(super) fn handle_notifications(
        &self,
        operation: crate::server::routes::Notifications,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Notifications::*;
        let routes::Call { parts, path, .. } = *call;
        match operation {
            ForegroundCreate | ForegroundInbox | ForegroundMutes | ForegroundDelete
            | PushCreate | PushGet | PushBind | PushMutes | PushDelete | PushInbox => {
                self.push_registration(operation, call)
            }
            GetNotifications => {
                let unread_only = query_param(path, "unread")
                    .map(|value| value == "1" || value == "true")
                    .unwrap_or(false);
                // 6.04: an exact count comes back as a number, never as downloaded rows.
                if let Some(flag) = query_param(path, "count") {
                    if flag != "1" && flag != "true" {
                        return bad("The count flag must be 1 or true.");
                    }
                    return match self.controller.notifications.count(unread_only) {
                        Ok(count) => ok(json!({"count": count})),
                        Err(err) => bad(&err),
                    };
                }
                let limit = match query_param(path, "limit") {
                    None => DEFAULT_NOTIFICATION_PAGE,
                    Some(raw) => match raw.parse::<usize>() {
                        Ok(n) if (1..=1000).contains(&n) => n,
                        _ => return bad("The limit must be a whole number from 1 to 1000."),
                    },
                };
                // 6.04: the continuation is exclusive — the last loaded (at, id).
                let before = match query_param(path, "cursor") {
                    None => None,
                    Some(raw) => match crate::notifications::NotificationCursor::parse(&raw) {
                        Some(cursor) => Some(cursor),
                        None => return bad("The cursor must be the last row's at|id pair."),
                    },
                };
                match self
                    .controller
                    .notifications
                    .list_page(unread_only, limit, before)
                {
                    Ok(notices) => ok(json!(notices)),
                    Err(err) => bad(&err),
                }
            }
            PostNotificationsIdRead => {
                let id = &parts[2];
                match self.controller.notifications.mark_read(id) {
                    Ok(()) => ok(json!({"id": id, "read": true})),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
