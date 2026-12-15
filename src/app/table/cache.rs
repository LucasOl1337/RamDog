//! Stateful row-cache protocol, private to `table`.
//!
//! Hover protects row order across incoming snapshots while still dropping exited or
//! filtered-out processes and updating live numbers. Leaving hover applies the deferred
//! order once.

use crate::categories::Category;
use std::collections::{HashMap, HashSet};

use super::{MemBreakdown, Row};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowCacheAction {
    Rebuild,
    ReconcileSnapshot,
    Reuse,
}

#[derive(Default)]
pub(super) struct RowCache {
    rows: Option<Vec<Row>>,
    key: u64,
    snapshot_dirty: bool,
    rows_dirty: bool,
    shown_count: usize,
    order_frozen: bool,
}

impl RowCache {
    pub(super) fn snapshot_changed(&mut self) {
        self.snapshot_dirty = true;
    }

    pub(super) fn invalidate(&mut self) {
        self.rows_dirty = true;
    }

    pub(super) fn thaw(&mut self) {
        self.order_frozen = false;
    }

    pub(super) fn clear(&mut self) {
        self.rows = None;
        self.invalidate();
        self.thaw();
    }

    pub(super) fn shown_count(&self) -> usize {
        self.shown_count
    }

    pub(super) fn order_frozen(&self) -> bool {
        self.order_frozen
    }

    pub(super) fn action(&self, key: u64, hovering: bool) -> RowCacheAction {
        if self.rows.is_none() || self.rows_dirty || key != self.key {
            RowCacheAction::Rebuild
        } else if self.snapshot_dirty {
            // Empty list has no order to protect; avoid freezing an initial empty table.
            if hovering && self.rows.as_ref().is_some_and(|r| !r.is_empty()) {
                RowCacheAction::ReconcileSnapshot
            } else {
                RowCacheAction::Rebuild
            }
        } else if self.order_frozen && !hovering {
            RowCacheAction::Rebuild
        } else {
            RowCacheAction::Reuse
        }
    }

    pub(super) fn rows(&self) -> &[Row] {
        self.rows.as_deref().unwrap_or(&[])
    }

    pub(super) fn rebuilt(&mut self, key: u64, rows: Vec<Row>, shown_count: usize) {
        self.rows = Some(rows);
        self.key = key;
        self.shown_count = shown_count;
        self.snapshot_dirty = false;
        self.rows_dirty = false;
        self.order_frozen = false;
    }

    /// Keep row order, drop dead/filtered processes, and reduce app groups whose
    /// surviving members dropped to 1 (promoting to a single top-level row without
    /// duplicating an expanded depth-1 row) or 0.
    pub(super) fn reconcile<'a>(
        &mut self,
        keep: &HashSet<u32>,
        shown_count: usize,
        breakdown: MemBreakdown,
        categories: &HashMap<Category, (u64, usize)>,
        group_pids: impl Fn(usize) -> Option<&'a [u32]>,
    ) {
        let rows = self.rows.take().expect("reconcile requires cached rows");
        let mut collapsed_singles: HashSet<u32> = HashSet::new();
        for r in &rows {
            if let Row::AppHeader { gi } = *r {
                if let Some([pid]) = group_pids(gi) {
                    collapsed_singles.insert(*pid);
                }
            }
        }
        self.rows = Some(
            rows.into_iter()
                .flat_map(|r| match r {
                    Row::Proc { pid, .. } if !keep.contains(&pid) => Vec::new(),
                    Row::Proc { pid, depth: 1, .. } if collapsed_singles.contains(&pid) => {
                        Vec::new()
                    }
                    Row::AppHeader { gi } => match group_pids(gi) {
                        Some([pid]) => vec![Row::Proc {
                            pid: *pid,
                            depth: 0,
                            has_children: false,
                            expanded: false,
                            dim: false,
                        }],
                        Some(pids) if pids.len() > 1 => vec![Row::AppHeader { gi }],
                        _ => Vec::new(),
                    },
                    Row::CatHeader { cat, collapsed, .. } => {
                        let (total, count) = categories.get(&cat).copied().unwrap_or_default();
                        if count == 0 {
                            Vec::new()
                        } else {
                            vec![Row::CatHeader {
                                cat,
                                collapsed,
                                total,
                                count,
                            }]
                        }
                    }
                    Row::System { kind, .. } => vec![Row::System {
                        kind,
                        bytes: breakdown.system_bytes(kind),
                    }],
                    other => vec![other],
                })
                .collect(),
        );
        self.shown_count = shown_count;
        self.order_frozen = true;
        self.snapshot_dirty = false;
    }
}
