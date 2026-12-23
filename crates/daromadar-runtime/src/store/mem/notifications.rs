//! The notification half of `NotificationStore` on [`MemControlStore`] (spec 13 §6.5, §12, §13): the insert with
//! its dedupe, the owner's list and the read marks. Questions are module `questions`'.
//!
//! The trust label (`trust`, `source_taint`), the title and the options of a row never change after its insert:
//! no method here writes them (spec 14 INV-12). The methods are inherent and crate-private, with the trait's
//! signatures; the `impl NotificationStore for MemControlStore` that delegates to them lands with the contract
//! cases.

use daromadar_types::{ActorId, EpochMs, NotificationId, WorkspaceId};

use super::control::{MemControlStore, notification_row};
use crate::store::error::{StoreError, StoreResult};
use crate::store::{
    Created, Cursor, NewNotification, NotificationFilter, NotificationKind, NotificationRecord,
    Page, PageReq, ReadState,
};

/// The keyset position of a row in the owner's list: newest first by `(created_at_ms, notification_id)` (index
/// `notifications_list`).
fn list_key(n: &NotificationRecord) -> (i64, uuid::Uuid) {
    (n.created_at_ms, n.notification_id.as_uuid())
}

#[allow(
    dead_code,
    reason = "the NotificationStore impl that delegates to these lands with the contract cases (M2 plan, P06b decision)"
)]
impl MemControlStore {
    /// `NotificationStore::insert_notification` (spec 13 §12, §13). The row is checked like an `Emit` row (its
    /// `CHECK`s first, so a question is refused: only `record_question` writes one). A row with the same
    /// `source_call_id` → `Existing` with the stored row unchanged; a second `memory_review` of a run → `Existing`
    /// after `read_state = unread`, `read_at_ms = NULL` on the stored row. Any other key clash → `AlreadyExists`.
    pub(crate) async fn insert_notification(
        &self,
        n: NewNotification,
    ) -> StoreResult<Created<NotificationRecord>> {
        let mut st = self.state();
        let by_call = n.source_call_id.and_then(|call| {
            st.notifications
                .values()
                .find(|o| o.source_call_id == Some(call))
                .map(|o| (o.notification_id, false))
        });
        let review = (n.kind == NotificationKind::MemoryReview && n.run_id.is_some())
            .then(|| {
                st.notifications.values().find(|o| {
                    o.kind == NotificationKind::MemoryReview
                        && (o.workspace_id, o.run_id) == (n.workspace_id, n.run_id)
                })
            })
            .flatten()
            .map(|o| (o.notification_id, true));
        let dedupe = by_call.or(review);
        match (notification_row(&st, &[], n), dedupe) {
            (Ok(row), _) => {
                st.notifications.insert(row.notification_id, row.clone());
                Ok(Created::Created(row))
            }
            (Err(StoreError::AlreadyExists { .. }), Some((id, unread_again))) => {
                let row = st.notifications.get_mut(&id).ok_or(StoreError::NotFound {
                    entity: "notification",
                })?;
                if unread_again {
                    row.read_state = ReadState::Unread;
                    row.read_at_ms = None;
                }
                Ok(Created::Existing(row.clone()))
            }
            (Err(err), _) => Err(err),
        }
    }

    /// `NotificationStore::list_notifications`: the rows of `ws` addressed to `actor` that pass `f`, newest first,
    /// keyset `(created_at_ms, notification_id)` after `page.after`; `next` is the last row's position when more
    /// rows follow.
    pub(crate) async fn list_notifications(
        &self,
        ws: WorkspaceId,
        actor: ActorId,
        f: NotificationFilter,
        page: PageReq,
    ) -> StoreResult<Page<NotificationRecord>> {
        let st = self.state();
        let after = page.after.map(|c| (c.sort_key, c.id));
        let mut rows: Vec<&NotificationRecord> = st
            .notifications
            .values()
            .filter(|n| {
                n.workspace_id == ws
                    && n.recipient_actor_id == actor
                    && f.run.is_none_or(|run| n.run_id == Some(run))
                    && (!f.unread_only || n.read_state == ReadState::Unread)
                    && (f.kinds.is_empty() || f.kinds.contains(&n.kind))
                    && after.is_none_or(|a| list_key(n) < a)
            })
            .collect();
        rows.sort_by_key(|n| std::cmp::Reverse(list_key(n)));
        let limit = usize::try_from(page.effective_limit()).unwrap_or(usize::MAX);
        let more = rows.len() > limit;
        rows.truncate(limit);
        let next = rows.last().filter(|_| more).map(|n| Cursor {
            sort_key: n.created_at_ms,
            id: n.notification_id.as_uuid(),
        });
        Ok(Page {
            items: rows.into_iter().cloned().collect(),
            next,
        })
    }

    /// `NotificationStore::mark_notifications`: sets `read_state` on the listed rows of `ws` addressed to `actor`
    /// (`read_at_ms = now` when a row is first marked read or dismissed, NULL when marked unread again) and returns
    /// how many rows changed; other ids, and rows already in that state, are left alone.
    pub(crate) async fn mark_notifications(
        &self,
        ws: WorkspaceId,
        actor: ActorId,
        ids: Vec<NotificationId>,
        state: ReadState,
        now: EpochMs,
    ) -> StoreResult<u32> {
        let mut st = self.state();
        let mut changed = 0u32;
        for id in ids {
            let Some(row) = st
                .notifications
                .get_mut(&id)
                .filter(|n| n.workspace_id == ws && n.recipient_actor_id == actor)
            else {
                continue;
            };
            if row.read_state == state {
                continue;
            }
            row.read_state = state;
            row.read_at_ms = match state {
                ReadState::Unread => None,
                ReadState::Read | ReadState::Dismissed => row.read_at_ms.or(Some(now)),
            };
            changed = changed.saturating_add(1);
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests;
