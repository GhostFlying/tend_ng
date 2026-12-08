use crate::{Config, Server, Store, SyncScope};
use anyhow::Result;
use std::{
    sync::{
        Arc,
        mpsc::{self, SyncSender},
    },
    thread,
};

pub fn start(config: Arc<Config>, mut store: Store, server: Arc<Server>) -> SyncSender<()> {
    let (send, receive) = mpsc::sync_channel(0);
    thread::spawn(move || {
        while receive.recv().is_ok() {
            match store.reconciliation_tasks() {
                Ok(tasks) => {
                    for id in tasks {
                        if let Err(error) = task(&config, &mut store, &server, &id) {
                            eprintln!("Reconcile Task {id}: {error:#}");
                        }
                    }
                }
                Err(error) => eprintln!("List Tasks for reconciliation: {error:#}"),
            }
        }
    });
    send
}

pub fn task(config: &Config, store: &mut Store, server: &Server, id: &str) -> Result<()> {
    let commentary_end = store.commentary_bound()?;
    let scope = SyncScope::Task(id, commentary_end);
    let (receipts_end, records_end) = store.reconcile_bounds(id)?;
    let usage_end = store.reconcile_token_usage_end(id)?;
    let mut after = 0;
    while after < receipts_end {
        let page = store.reconcile_receipts(id, after, receipts_end)?;
        let Some(&(last, _)) = page.last() else { break };
        server.exchange(
            config,
            store,
            scope,
            page.into_iter().map(|(_, receipt)| receipt).collect(),
            Vec::new(),
            Vec::new(),
        )?;
        after = last;
    }
    let mut after = 0;
    while after < records_end {
        let page = store.reconcile_records(id, after, records_end)?;
        if page.is_empty() {
            break;
        }
        let (positions, records): (Vec<_>, Vec<_>) = page.into_iter().unzip();
        let reply = server.exchange(config, store, scope, Vec::new(), records, Vec::new())?;
        // The transport can send a shorter prefix than the count page.
        after = positions[reply.sent_records - 1];
    }
    let mut after = 0;
    while after < usage_end {
        let page = store.reconcile_token_usage(id, after, usage_end)?;
        let Some(&(last, _)) = page.last() else { break };
        server.exchange(
            config,
            store,
            scope,
            Vec::new(),
            Vec::new(),
            page.into_iter().map(|(_, usage)| usage).collect(),
        )?;
        after = last;
    }
    if !store.commentary(Some(id), commentary_end)?.is_empty() {
        while server
            .exchange(config, store, scope, Vec::new(), Vec::new(), Vec::new())?
            .more_commentary
        {}
    }
    let through = store.preparation_bound(id)?;
    let mut after = 0;
    while after < through {
        let reply = server.exchange(
            config,
            store,
            SyncScope::Preparation(id, after, through),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )?;
        let Some(last) = reply.preparation_through else {
            break;
        };
        after = last;
    }
    Ok(())
}
