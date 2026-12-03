use crate::http::Request;
use crate::{api_error, json_response, store::Store};
use std::{sync::mpsc, thread};

pub const STATS_PATH: &str = "/api/v1/workspace-retention/stats";

pub fn serve(store: Store) -> mpsc::SyncSender<Request> {
    // Explicit statistics requests can read a large snapshot. They never
    // tie up the ordinary HTTP loop or create an unbounded work queue.
    let (tx, rx) = mpsc::sync_channel::<Request>(2);
    thread::spawn(move || {
        for request in rx {
            let (status, body) = store
                .retention_stats()
                .map(|body| (200, body))
                .unwrap_or_else(|error| {
                    eprintln!("Read workspace retention statistics: {error:#}");
                    api_error(500, "Server could not read workspace statistics")
                });
            if let Ok(response) = json_response(status, &body) {
                let _ = request.respond(response);
            }
        }
    });
    tx
}
