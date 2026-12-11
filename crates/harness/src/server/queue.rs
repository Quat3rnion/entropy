use super::*;

impl Api {
    pub(super) fn handle_queue(
        &self,
        operation: crate::server::routes::Queue,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Queue::*;
        let routes::Call { parts, .. } = *call;
        match operation {
            GetQueue => match self.controller.queue.depths() {
                Ok(rows) => {
                    let items: Vec<Value> = rows
                        .into_iter()
                        .map(|(provider_id, depth)| {
                            // Items in drain order, so the operator can
                            // cancel one with DELETE /api/queue/:id.
                            let items: Vec<Value> = self
                                .controller
                                .queue
                                .items(&provider_id)
                                .unwrap_or_default()
                                .iter()
                                .map(crate::provider_queue::item_view)
                                .collect();
                            json!({"provider_id": provider_id, "depth": depth, "items": items})
                        })
                        .collect();
                    ok(json!(items))
                }
                Err(err) => bad(&err.to_string()),
            },
            PostQueueDrain => match self.controller.drain_provider_queues() {
                Ok(report) => ok(report),
                Err(err) => bad(&err),
            },
            DeleteQueueId => {
                let id = &parts[2];
                match self.controller.cancel_queue_item(id) {
                    Ok(removed) => ok(json!({"id": id, "removed": removed})),
                    Err(err) => bad(&err.to_string()),
                }
            }
        }
    }
}
