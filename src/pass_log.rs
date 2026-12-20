//! Recording model-repair outcomes for a pass.

use crate::model::Time;
use crate::repair::Report;
use crate::store::Store;

/// Logs the model repair attempt of `report` (which began at `began` and returned at `end`),
/// counts it and keeps it for the page; what to add to the report line when the store could not
/// log it.
pub(crate) fn log_repair(
    store: &dyn Store,
    report: &Report,
    url: &str,
    began: Time,
    end: Time,
) -> String {
    let Some(r) = &report.record else {
        return String::new();
    };
    let r = crate::repair_log::RepairRecord {
        at: end,
        seconds: end.saturating_sub(began).max(0) as u64,
        url: url.to_string(),
        ..r.clone()
    };
    match crate::repair_log::note(store, &r) {
        Ok(()) => String::new(),
        Err(e) => format!("; the repair log could not keep it: {e}"),
    }
}
