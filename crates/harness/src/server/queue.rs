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
                    // 6.07: a faulted item read is unknown state, never "zero queued items".
                    let built = rows
                        .into_iter()
                        .map(|(provider_id, depth)| {
                            // Items in drain order, so the operator can
                            // cancel one with DELETE /api/queue/:id.
                            let items: Vec<Value> = self
                                .controller
                                .queue
                                .items(&provider_id)?
                                .iter()
                                .map(crate::provider_queue::item_view)
                                .collect();
                            Ok(json!({"provider_id": provider_id, "depth": depth, "items": items}))
                        })
                        .collect::<Result<Vec<Value>, String>>();
                    match built {
                        Ok(items) => ok(json!(items)),
                        Err(err) => (500, json!({"error": err}).to_string()),
                    }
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
