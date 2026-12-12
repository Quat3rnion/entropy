use super::*;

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
                match self.controller.notifications.list(unread_only) {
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
