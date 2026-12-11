use super::*;

impl Api {
    pub(super) fn handle_boards(
        &self,
        operation: crate::server::routes::Boards,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Boards::*;
        let routes::Call { parts, body, .. } = *call;
        match operation {
            GetBoards => match self.controller.boards.list() {
                Ok(boards) => ok(json!(boards)),
                Err(err) => bad(&err),
            },
            PostBoards => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.boards.create(
                    payload["slug"].as_str().unwrap_or(""),
                    payload["name"].as_str().unwrap_or(""),
                ) {
                    Ok(board) => (201, serde_json::to_string(&board).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            GetBoardsCurrent => match self.controller.boards.current() {
                Ok(board) => ok(json!(board)),
                Err(err) => bad(&err),
            },
            PostBoardsSlugCurrent => {
                let slug = &parts[2];
                match self.controller.boards.set_current(slug) {
                    Ok(()) => ok(json!({"slug": slug, "current": true})),
                    Err(err) => bad(&err),
                }
            }
            PostBoardsSlugTenant => {
                let slug = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                match self
                    .controller
                    .boards
                    .set_tenant(slug, payload["tenant"].as_str())
                {
                    Ok(board) => ok(json!(board)),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
