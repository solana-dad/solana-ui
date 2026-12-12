//! Port of raze-charts `src/engine/interaction/registry.ts`.
//!
//! Priority-ordered view of the registered interaction handlers.

use std::collections::HashSet;
use std::sync::LazyLock;

use super::handlers::INTERACTION_HANDLERS;
use super::types::InteractionHandler;

/// Sort handlers by priority and reject duplicate ids from merged registrations.
pub fn order_handlers(list: &[InteractionHandler]) -> Result<Vec<InteractionHandler>, String> {
    let mut ids = HashSet::new();
    for handler in list {
        if !ids.insert(handler.id) {
            return Err(format!("[raze-charts] interaction handler \"{}\" is registered twice", handler.id));
        }
    }
    let mut ordered = list.to_vec();
    // A stable sort, as Array.prototype.sort is: equal priorities keep their list order.
    ordered.sort_by_key(|handler| handler.priority);
    Ok(ordered)
}

/// The registered handlers in the order they run.
pub static HANDLERS: LazyLock<Vec<InteractionHandler>> = LazyLock::new(|| {
    order_handlers(INTERACTION_HANDLERS).unwrap_or_else(|message| panic!("{message}"))
});

/// Run handlers by priority until one returns a truthy (`Some`) result, and return it.
pub fn first_handled<T>(run: impl FnMut(&InteractionHandler) -> Option<T>) -> Option<T> {
    HANDLERS.iter().find_map(run)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handlers_run_in_the_frozen_gesture_priority_order() {
        let ids: Vec<&str> = HANDLERS.iter().map(|handler| handler.id).collect();
        assert_eq!(ids.join(","), "drawing-draft,trading,drawing-edit,price-axis,time-axis,viewport");
    }

    #[test]
    fn handlers_sort_by_priority_and_duplicate_ids_are_rejected() {
        let ordered = order_handlers(&[InteractionHandler::new("b", 2), InteractionHandler::new("a", 1)]).unwrap();
        assert_eq!(ordered.iter().map(|handler| handler.id).collect::<Vec<_>>().join(","), "a,b");
        let mut merged = INTERACTION_HANDLERS.to_vec();
        merged.push(InteractionHandler::new("viewport", 1));
        let error = order_handlers(&merged).unwrap_err();
        assert!(error.contains("registered twice"), "{error}");
    }
}
