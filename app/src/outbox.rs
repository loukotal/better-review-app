//! Per-PR view of the sidecar's durable GitHub queue.
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{ApiResult, uuid};
use crate::state::{PrView, State};
use crate::types::{OutboxOperation, OutboxReceipt};

#[derive(Default, Deserialize)]
pub struct Snapshot {
    pub revision: u64,
    pub operations: Vec<OutboxOperation>,
}

#[derive(Default)]
pub struct Outbox {
    pub snapshot: Snapshot,
    pub open: bool,
    pub busy: bool,
    pub confirm_all: bool,
    pub unavailable: bool,
}

impl OutboxOperation {
    pub fn active(&self) -> bool {
        self.archived_at.is_none() && !matches!(self.status.as_str(), "synced" | "cancelled")
    }

    pub fn can_retry(&self) -> bool {
        let stale = self
            .error
            .as_ref()
            .is_some_and(|e| e.code == "head-changed");
        self.active()
            && self.status == "retry-failed"
            && (!stale || self.command.action.kind == "inline-comment")
    }

    pub fn can_cancel(&self) -> bool {
        self.active() && matches!(self.status.as_str(), "queued" | "retry-failed")
    }

    fn control(&self, kind: &str) -> Value {
        json!({
            "kind": kind, "requestId": uuid(),
            "operationId": self.command.operation_id, "expectedRevision": self.revision,
        })
    }

    fn retry(&self) -> Option<Value> {
        self.can_retry().then(|| self.control("retry"))
    }
}

impl Snapshot {
    fn cancellations(&self, id: Option<&str>) -> Vec<Value> {
        // The server returns FIFO order and wakes its worker after each control.
        // Leave the blocking item in place until the rest have been cancelled.
        self.operations
            .iter()
            .rev()
            .filter(|op| op.can_cancel() && id.is_none_or(|id| id == op.command.operation_id))
            .map(|op| op.control("cancel"))
            .collect()
    }

    pub fn find(&self, id: &str) -> Option<&OutboxOperation> {
        self.operations
            .iter()
            .find(|op| op.command.operation_id == id)
    }

    pub fn outcome(&self, id: &str) -> Option<ApiResult<()>> {
        let op = self.find(id)?;
        match op.status.as_str() {
            "synced" => Some(Ok(())),
            "cancelled" => Some(Err("Cancelled".into())),
            "queued" | "inflight" => None,
            "uncertain" => Some(Err(
                "Delivery uncertain. Check GitHub before posting again.".into(),
            )),
            _ => Some(Err(op
                .error
                .as_ref()
                .map(|e| e.message.clone())
                .unwrap_or_else(|| "GitHub write failed".into()))),
        }
    }
}

impl Outbox {
    fn apply(&mut self, result: ApiResult<Snapshot>) -> bool {
        let changed = self.unavailable != result.is_err();
        self.unavailable = result.is_err();
        let Ok(snapshot) = result else { return changed };
        if snapshot.revision <= self.snapshot.revision {
            return changed;
        }
        self.confirm_all = false;
        self.snapshot = snapshot;
        true
    }
}

impl PrView {
    pub fn update_outbox(&mut self, result: ApiResult<Snapshot>) -> bool {
        if !self.outbox.apply(result) {
            return false;
        }
        let before = self.pending.len();
        self.pending.retain(|pc| {
            !self
                .outbox
                .snapshot
                .find(&pc.op)
                .is_some_and(|op| op.status == "cancelled")
        });
        if self.pending.len() != before {
            self.sync_annotations();
        }
        for pc in &mut self.pending {
            let Some(op) = self.outbox.snapshot.find(&pc.op) else {
                continue;
            };
            match op.status.as_str() {
                "synced" => {
                    pc.sent_at.get_or_insert_with(std::time::Instant::now);
                    pc.error = None;
                }
                "queued" | "inflight" => pc.error = None,
                _ => pc.error = self.outbox.snapshot.outcome(&pc.op).and_then(Result::err),
            }
        }
        true
    }
}

impl State {
    pub fn refresh_outbox(&self) {
        let Some(scope) = self.pr.as_ref().and_then(PrView::scope_json) else {
            return;
        };
        self.bg_pr(
            "outbox",
            move |api| api.query("githubOutbox.snapshot", scope),
            |pr, result, _| pr.update_outbox(result),
        );
    }

    pub fn retry_outbox(&mut self, id: String) {
        let Some(pr) = self.pr.as_ref() else { return };
        if let Some(control) = pr
            .outbox
            .snapshot
            .find(&id)
            .and_then(OutboxOperation::retry)
        {
            self.control_outbox(vec![control]);
        }
    }

    pub fn cancel_outbox(&mut self, id: Option<&str>, revision: u64) {
        let Some(pr) = self.pr.as_ref() else { return };
        let queue = &pr.outbox;
        if queue.unavailable
            || queue.snapshot.revision != revision
            || (id.is_none() && !queue.confirm_all)
        {
            return;
        }
        self.control_outbox(queue.snapshot.cancellations(id));
    }

    fn control_outbox(&mut self, controls: Vec<Value>) {
        let Some(pr) = self.pr.as_mut() else { return };
        if pr.outbox.busy || controls.is_empty() || self.api.is_none() {
            return;
        }
        let Some(scope) = pr.scope_json() else { return };
        pr.outbox.busy = true;
        pr.outbox.confirm_all = false;
        self.bg_pr(
            "githubOutbox.control",
            move |api| {
                let result = run_controls(controls, |control| {
                    api.mutate("githubOutbox.control", control)
                });
                (result, api.query("githubOutbox.snapshot", scope))
            },
            |pr, (result, snapshot), _| {
                pr.outbox.busy = false;
                pr.update_outbox(snapshot);
                if let Err(e) = result {
                    pr.notice = Some((false, e));
                }
                true
            },
        );
        self.after_write();
    }
}

fn run_controls(
    controls: Vec<Value>,
    mut send: impl FnMut(Value) -> ApiResult<OutboxReceipt>,
) -> ApiResult<()> {
    // Stop on the first failure so we don't release writes behind a blocked item.
    for control in controls {
        let receipt = send(control)?;
        if !matches!(receipt.outcome.as_str(), "applied" | "duplicate") {
            return Err(receipt
                .error
                .map(|e| e.message)
                .unwrap_or_else(|| "Outbox change rejected".into()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(revision: u64) -> Snapshot {
        serde_json::from_value(json!({
            "revision": revision,
            "operations": [
                {"command":{"operationId":"old","action":{"kind":"approve"}}, "revision":7,
                 "attempts":2, "status":"retry-failed","error":{"code":"network","message":"Offline"}},
                {"command":{"operationId":"new","action":{"kind":"reply","body":"ok"}}, "revision":2,
                 "attempts":1, "status":"synced"}
            ]
        })).unwrap()
    }

    #[test]
    fn delivery_is_per_operation_and_retry_uses_the_operation_revision() {
        let snapshot = snapshot(10);
        assert_eq!(snapshot.outcome("old"), Some(Err("Offline".into())));
        assert_eq!(snapshot.outcome("new"), Some(Ok(())));
        assert_eq!(snapshot.outcome("unknown"), None);
        let retry = snapshot.find("old").unwrap().retry().unwrap();
        assert_eq!(retry["expectedRevision"], 7);
        assert_eq!(retry["operationId"], "old");
        assert_eq!(retry["kind"], "retry");
        assert_eq!(retry["requestId"].as_str().unwrap().len(), 36);
        assert!(!snapshot.find("new").unwrap().active());
    }

    #[test]
    fn only_proven_failures_can_retry() {
        let mut op = snapshot(10).operations.remove(0);
        for status in ["uncertain", "queued", "inflight", "synced", "cancelled"] {
            op.status = status.into();
            assert!(op.retry().is_none());
        }
        op.status = "retry-failed".into();
        op.error.as_mut().unwrap().code = "head-changed".into();
        assert!(!op.can_retry());
        op.command.action.kind = "inline-comment".into();
        assert!(op.can_retry());
        op.archived_at = Some("2026-01-01".into());
        assert!(!op.active() && !op.can_retry());
    }

    #[test]
    fn cancel_only_unsent_items_and_stop_before_unblocking_on_error() {
        let mut queue = snapshot(10);
        for status in ["queued", "inflight", "uncertain", "cancelled", "queued"] {
            let mut op = queue.operations[0].clone();
            op.command.operation_id = format!("item-{}", queue.operations.len());
            op.status = status.into();
            queue.operations.push(op);
        }
        let controls = queue.cancellations(None);
        assert_eq!(
            controls
                .iter()
                .map(|c| c["operationId"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["item-6", "item-2", "old"]
        );
        assert_eq!(controls[0]["kind"], "cancel");
        assert_eq!(controls[0]["expectedRevision"], 7);
        assert_ne!(controls[0]["requestId"], controls[1]["requestId"]);
        assert_eq!(queue.cancellations(Some("old")).len(), 1);
        assert!(queue.cancellations(Some("item-3")).is_empty());
        queue.operations[0].archived_at = Some("today".into());
        assert!(queue.cancellations(Some("old")).is_empty());
        let mut sent = 0;
        let result = run_controls(controls, |_| {
            sent += 1;
            Ok(OutboxReceipt {
                outcome: if sent == 1 { "applied" } else { "rejected" }.into(),
                ..Default::default()
            })
        });
        assert!(result.is_err());
        assert_eq!(sent, 2);
    }

    #[test]
    fn stale_or_failed_refresh_preserves_the_latest_queue() {
        let mut queue = Outbox::default();
        assert!(queue.apply(Ok(snapshot(10))));
        assert!(!queue.apply(Ok(snapshot(9))));
        assert!(queue.apply(Err("offline".into())));
        assert!(queue.unavailable);
        assert_eq!(queue.snapshot.revision, 10);
        assert!(queue.apply(Ok(snapshot(10))));
        assert!(!queue.unavailable);
    }
}
