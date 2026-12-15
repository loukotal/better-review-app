//! Per-PR view of the sidecar's durable GitHub queue.
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{ApiResult, uuid};
use crate::state::{PrView, State};
use crate::types::{OutboxOperation, OutboxReceipt};

#[derive(Default, Deserialize)]
pub struct Snapshot {
    revision: u64,
    pub operations: Vec<OutboxOperation>,
}

#[derive(Default)]
pub struct Outbox {
    pub snapshot: Snapshot,
    pub open: bool,
    pub retrying: Option<String>,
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

    fn retry(&self) -> Option<Value> {
        self.can_retry().then(|| {
            json!({
                "kind": "retry", "requestId": uuid(),
                "operationId": self.command.operation_id, "expectedRevision": self.revision,
            })
        })
    }
}

impl Snapshot {
    pub fn find(&self, id: &str) -> Option<&OutboxOperation> {
        self.operations
            .iter()
            .find(|op| op.command.operation_id == id)
    }

    pub fn outcome(&self, id: &str) -> Option<ApiResult<()>> {
        let op = self.find(id)?;
        match op.status.as_str() {
            "synced" => Some(Ok(())),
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
        self.snapshot = snapshot;
        true
    }
}

impl PrView {
    pub fn update_outbox(&mut self, result: ApiResult<Snapshot>) -> bool {
        if !self.outbox.apply(result) {
            return false;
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
        let Some(pr) = self.pr.as_mut() else { return };
        if pr.outbox.retrying.is_some() {
            return;
        }
        let Some(control) = pr
            .outbox
            .snapshot
            .find(&id)
            .and_then(OutboxOperation::retry)
        else {
            return;
        };
        let Some(scope) = pr.scope_json() else { return };
        pr.outbox.retrying = Some(id);
        self.bg_pr(
            "githubOutbox.control",
            move |api| {
                let receipt = api.mutate::<OutboxReceipt>("githubOutbox.control", control);
                (receipt, api.query("githubOutbox.snapshot", scope))
            },
            |pr, (receipt, snapshot), _| {
                pr.outbox.retrying = None;
                pr.update_outbox(snapshot);
                let error = match receipt {
                    Err(e) => Some(e),
                    Ok(r) if r.outcome == "rejected" => Some(
                        r.error
                            .map(|e| e.message)
                            .unwrap_or_else(|| "Retry rejected".into()),
                    ),
                    _ => None,
                };
                if let Some(e) = error {
                    pr.notice = Some((false, e));
                }
                true
            },
        );
        self.after_write();
    }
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
